//! Fitted elements: shapes for drawing, and finding the one under the mouse.

use crate::layers::Layers;
use crate::scene::Scene;
use glam::{DVec3, Vec3};
use s2p_core::elements::{Element, Shape};
use s2p_core::items::ItemType;
use s2p_core::mesh::{cuts, detailed_mesh, openings_by_wall, screen_mesh};

/// An element ready for drawing.
#[derive(Clone, Debug)]
pub enum Body {
    Solid(Solid),
    Mesh(Triangles),
}

/// For slabs, and walls with openings. Relative to the origin of the scene.
#[derive(Clone, Debug, Default)]
pub struct Triangles {
    pub corners: Vec<[Vec3; 3]>,
    lo: Vec3,
    hi: Vec3,
}

impl Triangles {
    fn new(corners: Vec<[Vec3; 3]>) -> Self {
        let all = || corners.iter().flatten().copied();
        Self {
            lo: all().fold(Vec3::INFINITY, Vec3::min),
            hi: all().fold(Vec3::NEG_INFINITY, Vec3::max),
            corners,
        }
    }

    /// Distance along a ray to the nearest triangle.
    pub fn hit(&self, from: DVec3, dir: DVec3) -> Option<f64> {
        // The box around everything first, because most rays miss.
        let (a, b) = (
            (self.lo.as_dvec3() - 0.01 - from) / dir,
            (self.hi.as_dvec3() + 0.01 - from) / dir,
        );
        if a.min(b).max_element().max(0.0) > a.max(b).min_element() {
            return None;
        }
        let one = |t: &[Vec3; 3]| {
            let [a, b, c] = t.map(Vec3::as_dvec3);
            let (u, v) = (b - a, c - a);
            let p = dir.cross(v);
            let det = u.dot(p);
            let s = (from - a) / det;
            let q = s.cross(u);
            let (x, y, t) = (s.dot(p), dir.dot(q), v.dot(q));
            (det.abs() > 1e-14 && x >= 0.0 && y >= 0.0 && x + y <= 1.0 && t >= 0.0).then_some(t)
        };
        self.corners.iter().filter_map(one).min_by(f64::total_cmp)
    }
}

impl Body {
    pub fn hit(&self, from: DVec3, dir: DVec3) -> Option<f64> {
        match self {
            Body::Solid(s) => s.hit(from, dir),
            Body::Mesh(m) => m.hit(from, dir),
        }
    }
}

/// All elements of a scene, in their order. With `detailed`, those that have a
/// detail look like it.
pub fn bodies(elements: &[Element], detailed: bool) -> Vec<Body> {
    let wider = if detailed { cuts(elements) } else { vec![] };
    let openings = openings_by_wall(if detailed { &wider } else { elements });
    let body = |e: &Element| {
        let known = openings.get(e.id.as_str());
        let known = known.map_or(&[][..], |v| v.as_slice());
        let detail = if detailed { detailed_mesh(e) } else { None };
        match detail.or_else(|| screen_mesh(e, known)) {
            None => Body::Solid(Solid::new(&e.shape)),
            Some(m) => {
                let at = |i: u32| DVec3::from_array(m.points[i as usize]).as_vec3();
                Body::Mesh(Triangles::new(m.faces.iter().map(|f| f.map(at)).collect()))
            }
        }
    };
    elements.iter().map(body).collect()
}

/// Large surfaces, which are behind nearly everything.
pub fn is_background(e: &Element) -> bool {
    use ItemType::{Ceiling, Floor, Wall};
    [Floor, Ceiling, Wall].contains(&e.class)
}

/// A straight run with its cross-section.
#[derive(Clone, Copy, Debug)]
pub struct Solid {
    pub start: DVec3,
    pub run: DVec3,
    /// Half-size vectors across the run; both have the radius for a cylinder.
    pub side: DVec3,
    pub up: DVec3,
    pub round: bool,
}

impl Solid {
    pub fn new(shape: &Shape) -> Self {
        let (start, end) = shape.ends();
        let (start, end) = (DVec3::from_array(start), DVec3::from_array(end));
        let run = end - start;
        let axis = run.normalize();
        let (hint, half_side, half_up, round) = match *shape {
            Shape::Cylinder { radius, .. } => {
                let hint = if axis.z.abs() > 0.9 {
                    DVec3::X
                } else {
                    DVec3::Z
                };
                (hint, radius, radius, true)
            }
            Shape::Box {
                width, height, up, ..
            } => (DVec3::from_array(up), width / 2.0, height / 2.0, false),
            // Drawn as meshes. This is roughly the space they take.
            Shape::Bend { .. } | Shape::Taper { .. } | Shape::Profile { .. } => {
                let hint = if axis.z.abs() > 0.9 {
                    DVec3::X
                } else {
                    DVec3::Z
                };
                (hint, shape.reach(), shape.reach(), true)
            }
            Shape::Slab(ref s) => return Self::around(s.bounds(), s.top, s.thickness),
        };
        let side = hint.cross(axis).normalize();
        Self {
            start,
            run,
            side: side * half_side,
            up: axis.cross(side) * half_up,
            round,
        }
    }

    fn around((lo, hi): ([f64; 2], [f64; 2]), top: f64, thickness: f64) -> Self {
        let half = (hi[1] - lo[1]) / 2.0;
        Self {
            start: DVec3::new(lo[0], lo[1] + half, top - thickness / 2.0),
            run: DVec3::X * (hi[0] - lo[0]),
            side: DVec3::Y * half,
            up: DVec3::Z * (thickness / 2.0),
            round: false,
        }
    }

    /// Distance along a ray to the outer surface or an end cap.
    pub fn hit(&self, from: DVec3, dir: DVec3) -> Option<f64> {
        // In these coordinates the solid runs from 0 to 1 and its
        // cross-section is the unit circle or the square from -1 to 1.
        let local = |v: DVec3| {
            DVec3::new(
                v.dot(self.side) / self.side.length_squared(),
                v.dot(self.up) / self.up.length_squared(),
                v.dot(self.run) / self.run.length_squared(),
            )
        };
        let (o, d) = (local(from - self.start), local(dir));
        let (mut enter, mut leave) = (0.0f64, f64::INFINITY);
        let mut between = |o: f64, d: f64, lo: f64, hi: f64| {
            if d.abs() < 1e-12 {
                if o < lo || o > hi {
                    leave = -1.0;
                }
            } else {
                let (a, b) = ((lo - o) / d, (hi - o) / d);
                enter = enter.max(a.min(b));
                leave = leave.min(a.max(b));
            }
        };
        between(o.z, d.z, 0.0, 1.0);
        if self.round {
            let a = d.x * d.x + d.y * d.y;
            let b = o.x * d.x + o.y * d.y;
            let c = o.x * o.x + o.y * o.y - 1.0;
            if a < 1e-18 {
                if c > 0.0 {
                    return None;
                }
            } else {
                let q = b * b - a * c;
                if q < 0.0 {
                    return None;
                }
                enter = enter.max((-b - q.sqrt()) / a);
                leave = leave.min((-b + q.sqrt()) / a);
            }
        } else {
            between(o.x, d.x, -1.0, 1.0);
            between(o.y, d.y, -1.0, 1.0);
        }
        (enter <= leave).then_some(enter)
    }
}

/// Whether the layers show an element.
pub fn is_shown(e: &Element, scene: &Scene, layers: &Layers) -> bool {
    if !layers.item(e.class).model {
        return false;
    }
    let level = scene.levels.iter().position(|l| l.id == e.level);
    level.is_none_or(|i| layers.levels.get(i).copied().unwrap_or(true))
}

/// The visible element a ray meets first, and how far away it is. Ghosts are
/// only met if nothing solid is behind them. `bodies` are those of the scene.
pub fn pick(
    scene: &Scene,
    bodies: &[Body],
    layers: &Layers,
    from: DVec3,
    dir: DVec3,
) -> Option<(usize, f64)> {
    let file = scene.elements.as_ref()?;
    file.elements
        .iter()
        .zip(bodies)
        .enumerate()
        .filter(|(_, (e, _))| is_shown(e, scene, layers))
        .filter_map(|(i, (_, b))| Some((i, b.hit(from, dir)?)))
        .filter(|(_, t)| {
            let p = from + dir * *t;
            layers.slice.is_none_or(|[lo, hi]| (lo..=hi).contains(&p.z))
                && layers.limit.is_none_or(|b| b.contains(p))
        })
        .min_by(|a, b| {
            let ghost = |i: usize| layers.item(file.elements[i].class).ghost;
            ghost(a.0).cmp(&ghost(b.0)).then(a.1.total_cmp(&b.1))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rays_meet_pipes_and_ducts() {
        let pipe = Solid::new(&Shape::Cylinder {
            start: [0.0, 5.0, 3.0],
            end: [10.0, 5.0, 3.0],
            radius: 0.5,
        });
        let near =
            |a: Option<f64>, b: f64| assert!(a.is_some_and(|a| (a - b).abs() < 1e-9), "{a:?}");
        near(pipe.hit(DVec3::new(4.0, 0.0, 3.0), DVec3::Y), 4.5);
        near(pipe.hit(DVec3::new(-2.0, 5.2, 3.0), DVec3::X), 2.0);
        assert!(pipe.hit(DVec3::new(4.0, 0.0, 3.6), DVec3::Y).is_none());
        assert!(pipe.hit(DVec3::new(11.0, 0.0, 3.0), DVec3::Y).is_none());
        // Behind the viewer.
        assert!(pipe.hit(DVec3::new(4.0, 9.0, 3.0), DVec3::Y).is_none());

        let duct = Solid::new(&Shape::Box {
            start: [0.0, 0.0, 3.0],
            end: [0.0, 10.0, 3.0],
            width: 1.0,
            height: 0.4,
            up: [0.0, 0.0, 1.0],
        });
        near(duct.hit(DVec3::new(0.4, 5.0, 0.0), DVec3::Z), 2.8);
        near(duct.hit(DVec3::new(-3.0, 5.0, 3.1), DVec3::X), 2.5);
        assert!(duct.hit(DVec3::new(0.6, 5.0, 0.0), DVec3::Z).is_none());
    }

    #[test]
    fn rays_go_through_open_doors() {
        let panel = |class, from: f64, to: f64, high: f64| Element {
            detail: None,
            id: format!("{from}"),
            class,
            class_confidence: None,
            level: "L1".into(),
            host: (class == ItemType::Door).then(|| "0".into()),
            kind: None,
            connects: vec![],
            parts: vec![],
            shape: Shape::Box {
                start: [from, 0.0, high / 2.0],
                end: [to, 0.0, high / 2.0],
                width: 0.2,
                height: high,
                up: [0.0, 0.0, 1.0],
            },
            size: None,
            observed_faces: None,
            fit: None,
            unseen: vec![],
            method: "test".into(),
            review: None,
        };
        let wall = panel(ItemType::Wall, 0.0, 5.0, 3.0);
        let door = panel(ItemType::Door, 2.0, 3.0, 2.1);
        let bodies = bodies(&[wall, door], false);
        let hit = |i: usize, x, z| bodies[i].hit(DVec3::new(x, -4.0, z), DVec3::Y);
        assert!(hit(0, 1.0, 1.0).is_some_and(|t| (t - 3.9).abs() < 1e-6));
        assert!(hit(0, 2.5, 1.0).is_none() && hit(1, 2.5, 1.0).is_some());
        assert!(hit(0, 2.5, 2.5).is_some());
        assert!(hit(0, 5.5, 1.0).is_none());
    }
}
