//! Triangles of fitted elements, only for drawing on the screen.

use crate::curved::Curved;
use crate::elements::{Element, Relief, Shape, Slab};
use crate::geom::{cross, dot, unit, V3};
use crate::items::ItemType;
use earcut::Earcut;
use std::collections::HashMap;

type P2 = [f64; 2];

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Mesh {
    pub points: Vec<V3>,
    /// Counterclockwise seen from outside.
    pub faces: Vec<[u32; 3]>,
}

/// Sides of a slab to include.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Sides {
    top: bool,
    bottom: bool,
    edge: bool,
}

/// Windows and doors by the id of their wall.
pub fn openings_by_wall(elements: &[Element]) -> HashMap<&str, Vec<&Element>> {
    let mut out: HashMap<&str, Vec<&Element>> = HashMap::new();
    for e in elements {
        if let Some(host) = &e.host {
            out.entry(host).or_default().push(e);
        }
    }
    out
}

/// Windows and doors with what a detailed model cuts out of their walls.
pub fn cuts(elements: &[Element]) -> Vec<Element> {
    let all = elements.iter().filter(|e| e.host.is_some());
    all.map(|e| {
        let cut = e.detail.as_ref().and_then(|d| d.cut.clone());
        Element {
            shape: cut.unwrap_or_else(|| e.shape.clone()),
            detail: None,
            ..e.clone()
        }
    })
    .collect()
}

/// An element with its detail. `None` if it has none.
pub fn detailed_mesh(e: &Element) -> Option<Mesh> {
    e.detail.as_ref()?;
    let mut out = Builder::default();
    for s in e.detailed_bodies() {
        out.known.clear();
        out.body(s, &[]);
    }
    Some(out.mesh)
}

/// Windows and doors of a wall, from the start along it and up from its center
/// line.
pub(crate) fn openings_in(wall: &Shape, openings: &[&Element]) -> Vec<[P2; 2]> {
    let Shape::Box {
        start,
        end,
        height,
        up,
        ..
    } = wall
    else {
        return vec![];
    };
    let run = [0, 1, 2].map(|i| end[i] - start[i]);
    let axis = unit(run);
    let long = dot(run, run).sqrt();
    let up = cross(axis, unit(cross(*up, axis)));
    let half = height / 2.0;
    let place = |o: &&Element| {
        let Shape::Box {
            start: a,
            end: b,
            height: h,
            ..
        } = &o.shape
        else {
            return None;
        };
        let from = |p: &V3, d: V3| dot([0, 1, 2].map(|i| p[i] - start[i]), d);
        let (a, b, mid) = (from(a, axis), from(b, axis), from(a, up));
        let near = |v: f64, ends: [f64; 2]| {
            let to = |e: f64| (v - e).abs() < 0.002;
            let end = ends.into_iter().find(|e| to(*e));
            end.unwrap_or(v.clamp(ends[0], ends[1]))
        };
        let t = [a.min(b), a.max(b)].map(|v| near(v, [0.0, long]));
        let v = [mid - h / 2.0, mid + h / 2.0].map(|v| near(v, [-half, half]));
        (t[1] > t[0] && v[1] > v[0]).then_some([t, v])
    };
    openings.iter().filter_map(place).collect()
}

/// The slab over a room, seen from below. Its body belongs to the floor above.
pub(crate) fn is_underside(e: &Element) -> bool {
    e.class == ItemType::Ceiling && e.kind.as_deref().is_some_and(|k| k != "suspended")
}

/// An element as a closed body. Only the underside of a slab is a surface.
fn mesh(e: &Element, openings: &[&Element]) -> Mesh {
    let mut out = Builder::default();
    match &e.shape {
        Shape::Slab(s) => {
            let body = !is_underside(e);
            let sides = Sides {
                top: body,
                bottom: true,
                edge: body,
            };
            out.slab(s, sides);
        }
        shape => out.body(shape, openings),
    }
    for p in &e.parts {
        // Each part is a body of its own, even where it touches another.
        out.known.clear();
        out.body(p, &[]);
    }
    out.mesh
}

/// The same for the screen, but `None` for simple shapes, which are drawn
/// directly.
pub fn screen_mesh(e: &Element, openings: &[&Element]) -> Option<Mesh> {
    let mut out = Builder::default();
    match &e.shape {
        Shape::Slab(_) => return Some(mesh(e, openings)),
        Shape::Box { .. } if !openings.is_empty() => out.panel(&e.shape, openings),
        shape if e.is_fitting() || !e.parts.is_empty() => out.body(shape, openings),
        _ => return None,
    }
    for p in &e.parts {
        out.body(p, &[]);
    }
    Some(out.mesh)
}

#[derive(Default)]
struct Builder {
    mesh: Mesh,
    known: HashMap<[i64; 3], u32>,
}

impl Builder {
    fn point(&mut self, p: V3) -> u32 {
        // Closer than this is the same corner.
        let key = p.map(|v| (v * 1e5).round() as i64);
        *self.known.entry(key).or_insert_with(|| {
            self.mesh.points.push(p);
            self.mesh.points.len() as u32 - 1
        })
    }

    /// A flat face with corners in order. `out` points away from the body.
    fn face(&mut self, corners: &[V3], out: V3) {
        let sub = |a: V3, b: V3| [0, 1, 2].map(|i| a[i] - b[i]);
        let normal = (1..corners.len().max(2) - 1).fold([0.0; 3], |sum, i| {
            let n = cross(sub(corners[i], corners[0]), sub(corners[i + 1], corners[0]));
            [0, 1, 2].map(|k| sum[k] + n[k])
        });
        let turned = dot(normal, out) < 0.0;
        let ids: Vec<u32> = corners.iter().map(|c| self.point(*c)).collect();
        for i in 1..ids.len().max(2) - 1 {
            let (a, b, c) = (ids[0], ids[i], ids[i + 1]);
            if a != b && b != c && a != c {
                (self.mesh.faces).push(if turned { [a, c, b] } else { [a, b, c] });
            }
        }
    }

    fn body(&mut self, shape: &Shape, openings: &[&Element]) {
        match shape {
            Shape::Slab(s) => {
                let all = Sides {
                    top: true,
                    bottom: true,
                    edge: true,
                };
                self.slab(s, all);
            }
            Shape::Cylinder { start, end, radius } => self.cylinder(*start, *end, *radius),
            Shape::Box { .. } => self.panel(shape, openings),
            Shape::Bend { .. } | Shape::Taper { .. } => self.curved(shape),
            Shape::Profile { .. } => self.profile(shape),
        }
    }

    fn profile(&mut self, shape: &Shape) {
        let Shape::Profile {
            start,
            end,
            up,
            outline,
            holes,
        } = shape
        else {
            return;
        };
        let axis = unit([0, 1, 2].map(|i| end[i] - start[i]));
        let side = unit(cross(*up, axis));
        let up = cross(axis, side);
        let at = |from: &V3, p: &P2| [0, 1, 2].map(|k| from[k] + side[k] * p[0] + up[k] * p[1]);
        let rings: Vec<&Vec<P2>> = std::iter::once(outline).chain(holes).collect();
        for piece in pieces(&rings, None) {
            for (from, out) in [(start, axis.map(|v| -v)), (end, axis)] {
                let corners: Vec<V3> = piece.iter().map(|p| at(from, p)).collect();
                self.face(&corners, out);
            }
        }
        for ring in rings {
            for (a, b) in ring.iter().zip(ring.iter().cycle().skip(1)) {
                let (x, y) = (b[1] - a[1], a[0] - b[0]);
                let out = [0, 1, 2].map(|k| side[k] * x + up[k] * y);
                self.face(&[at(start, a), at(start, b), at(end, b), at(end, a)], out);
            }
        }
    }

    fn curved(&mut self, shape: &Shape) {
        let Some(c) = Curved::new(shape) else {
            return;
        };
        let rings = c.rings();
        let middle = |ring: &[V3]| {
            let sum = |k: usize| ring.iter().map(|p| p[k]).sum::<f64>();
            [0, 1, 2].map(|k| sum(k) / ring.len() as f64)
        };
        for w in rings.windows(2) {
            let (a, b) = (&w[0], &w[1]);
            let center = middle(&[middle(a), middle(b)]);
            for i in 0..a.len() {
                let j = (i + 1) % a.len();
                let quad = [a[i], a[j], b[j], b[i]];
                let out = [0, 1, 2].map(|k| middle(&quad)[k] - center[k]);
                // Not flat where the section changes.
                self.face(&quad[..3], out);
                self.face(&[quad[0], quad[2], quad[3]], out);
            }
        }
        let ends = [rings.first(), rings.last()];
        for (ring, out) in ends.into_iter().zip(c.ends()) {
            self.face(ring.map_or(&[], |r| r.as_slice()), out);
        }
    }

    fn cylinder(&mut self, start: V3, end: V3, radius: f64) {
        let sides = match radius {
            r if r < 0.05 => 12,
            r if r < 0.3 => 24,
            _ => 36,
        };
        let axis = unit([0, 1, 2].map(|i| end[i] - start[i]));
        let hint = if axis[2].abs() > 0.9 {
            [1.0, 0.0, 0.0]
        } else {
            [0.0, 0.0, 1.0]
        };
        let side = unit(cross(hint, axis));
        let up = cross(axis, side);
        let around: Vec<V3> = (0..sides)
            .map(|i| {
                let (s, c) = (f64::from(i) / f64::from(sides) * std::f64::consts::TAU).sin_cos();
                [0, 1, 2].map(|k| side[k] * c + up[k] * s)
            })
            .collect();
        let at = |base: V3, d: V3| [0, 1, 2].map(|k| base[k] + d[k] * radius);
        for (i, a) in around.iter().enumerate() {
            let b = around[(i + 1) % around.len()];
            let quad = [at(start, *a), at(start, b), at(end, b), at(end, *a)];
            self.face(&quad, *a);
        }
        for (base, out) in [(start, axis.map(|v| -v)), (end, axis)] {
            let ring: Vec<V3> = around.iter().map(|d| at(base, *d)).collect();
            self.face(&ring, out);
        }
    }

    /// A box, or a wall with holes for its windows and doors.
    fn panel(&mut self, shape: &Shape, openings: &[&Element]) {
        let Shape::Box {
            start,
            end,
            width,
            height,
            up,
        } = shape
        else {
            return;
        };
        let run = [0, 1, 2].map(|i| end[i] - start[i]);
        let axis = unit(run);
        let long = dot(run, run).sqrt();
        let side = unit(cross(*up, axis));
        let up = cross(axis, side);
        let half = height / 2.0;
        let holes = openings_in(shape, openings);
        let cuts = |i: usize, ends: [f64; 2]| {
            let inner = holes.iter().flat_map(|h| h[i]);
            let mut all: Vec<f64> = ends.into_iter().chain(inner).collect();
            all.sort_by(f64::total_cmp);
            all.dedup_by(|a, b| (*a - *b).abs() < 1e-6);
            all
        };
        let (ts, vs) = (cuts(0, [0.0, long]), cuts(1, [-half, half]));
        let solid = |i: usize, j: usize| {
            if i + 1 >= ts.len() || j + 1 >= vs.len() {
                return false;
            }
            let mid = [(ts[i] + ts[i + 1]) / 2.0, (vs[j] + vs[j + 1]) / 2.0];
            !holes
                .iter()
                .any(|h| (0..2).all(|k| h[k][0] < mid[k] && mid[k] < h[k][1]))
        };
        let at = |t: f64, v: f64, s: f64| {
            let across = s * width / 2.0;
            [0, 1, 2].map(|k| start[k] + axis[k] * t + up[k] * v + side[k] * across)
        };
        let back = |d: V3| d.map(|v| -v);
        for i in 0..ts.len() - 1 {
            for j in 0..vs.len() - 1 {
                if !solid(i, j) {
                    continue;
                }
                let ([t0, t1], [v0, v1]) = ([ts[i], ts[i + 1]], [vs[j], vs[j + 1]]);
                for (s, out) in [(1.0, side), (-1.0, back(side))] {
                    let quad = [at(t0, v0, s), at(t1, v0, s), at(t1, v1, s), at(t0, v1, s)];
                    self.face(&quad, out);
                }
                let across = |a: P2, b: P2| {
                    [
                        at(a[0], a[1], -1.0),
                        at(b[0], b[1], -1.0),
                        at(b[0], b[1], 1.0),
                        at(a[0], a[1], 1.0),
                    ]
                };
                if i == 0 || !solid(i - 1, j) {
                    self.face(&across([t0, v0], [t0, v1]), back(axis));
                }
                if !solid(i + 1, j) {
                    self.face(&across([t1, v0], [t1, v1]), axis);
                }
                if j == 0 || !solid(i, j - 1) {
                    self.face(&across([t0, v0], [t1, v0]), back(up));
                }
                if !solid(i, j + 1) {
                    self.face(&across([t0, v1], [t1, v1]), up);
                }
            }
        }
    }

    fn slab(&mut self, slab: &Slab, sides: Sides) {
        let top = |p: P2| [p[0], p[1], slab.top_at(p)];
        let bottom = |p: P2| [p[0], p[1], slab.bottom_at(p)];
        let rings: Vec<&Vec<P2>> = std::iter::once(&slab.outline).chain(&slab.holes).collect();
        for piece in pieces(&rings, slab.relief.as_ref()) {
            if sides.top {
                let corners: Vec<V3> = piece.iter().map(|p| top(*p)).collect();
                self.face(&corners, [0.0, 0.0, 1.0]);
            }
            if sides.bottom {
                let corners: Vec<V3> = piece.iter().map(|p| bottom(*p)).collect();
                self.face(&corners, [0.0, 0.0, -1.0]);
            }
        }
        if !sides.edge {
            return;
        }
        for ring in rings {
            for (a, b) in ring.iter().zip(ring.iter().cycle().skip(1)) {
                let out = [b[1] - a[1], a[0] - b[0], 0.0];
                let stops = stops(*a, *b, slab.relief.as_ref());
                for w in stops.windows(2) {
                    let quad = [bottom(w[0]), bottom(w[1]), top(w[1]), top(w[0])];
                    self.face(&quad, out);
                }
            }
        }
    }
}

/// Convex pieces that fill an outline with holes. With a relief, none crosses
/// a line of its grid.
fn pieces(rings: &[&Vec<P2>], relief: Option<&Relief>) -> Vec<Vec<P2>> {
    let all: Vec<P2> = rings.iter().flat_map(|r| r.iter().copied()).collect();
    let mut starts: Vec<u32> = vec![];
    let mut n = 0;
    for r in rings {
        if n > 0 {
            starts.push(n);
        }
        n += r.len() as u32;
    }
    // Small numbers keep all digits.
    let Some(base) = all.first().copied() else {
        return vec![];
    };
    let near = all.iter().map(|p| [p[0] - base[0], p[1] - base[1]]);
    let mut corners: Vec<u32> = vec![];
    Earcut::new().earcut(near, &starts, &mut corners);
    let triangles = corners
        .as_chunks::<3>()
        .0
        .iter()
        .map(|t| t.map(|i| all[i as usize]).to_vec());
    let Some(r) = relief else {
        return triangles.collect();
    };
    triangles
        .flat_map(|t| split(&t, 0, r.origin[0], r.step))
        .flat_map(|t| split(&t, 1, r.origin[1], r.step))
        .collect()
}

/// Cuts a convex shape at evenly spaced lines across an axis.
fn split(shape: &[P2], axis: usize, origin: f64, step: f64) -> Vec<Vec<P2>> {
    let place = |p: &P2| (p[axis] - origin) / step;
    let lo = shape.iter().map(place).fold(f64::INFINITY, f64::min);
    let hi = shape.iter().map(place).fold(f64::NEG_INFINITY, f64::max);
    let (first, last) = (lo.floor() as i64, hi.ceil() as i64);
    if last - first <= 1 {
        return vec![shape.to_vec()];
    }
    let mut rest = shape.to_vec();
    let mut out = vec![];
    for k in first + 1..=last {
        let line = origin + k as f64 * step;
        out.push(half(&rest, axis, line, true));
        rest = half(&rest, axis, line, false);
    }
    out.retain(|p| p.len() >= 3 && crate::elements::area(p).abs() > 1e-9);
    out
}

/// The part of a convex shape on one side of a line.
fn half(shape: &[P2], axis: usize, line: f64, below: bool) -> Vec<P2> {
    let inside = |p: &P2| {
        if below {
            p[axis] <= line
        } else {
            p[axis] >= line
        }
    };
    let mut out = vec![];
    for (a, b) in shape.iter().zip(shape.iter().cycle().skip(1)) {
        if inside(a) {
            out.push(*a);
        }
        if (a[axis] < line && b[axis] > line) || (a[axis] > line && b[axis] < line) {
            out.push(crossing(*a, *b, axis, line));
        }
    }
    out
}

/// The same point for both directions, so that neighbors share it.
fn crossing(a: P2, b: P2, axis: usize, line: f64) -> P2 {
    let (a, b) = if a[axis] < b[axis] { (a, b) } else { (b, a) };
    let t = (line - a[axis]) / (b[axis] - a[axis]);
    let other = 1 - axis;
    let mut p = [line; 2];
    p[other] = a[other] + t * (b[other] - a[other]);
    p
}

/// Both ends of an edge and where it crosses lines of the grid.
fn stops(a: P2, b: P2, relief: Option<&Relief>) -> Vec<P2> {
    let mut out = vec![a, b];
    if let Some(r) = relief {
        for axis in 0..2 {
            let place = |v: f64| (v - r.origin[axis]) / r.step;
            let (lo, hi) = (a[axis].min(b[axis]), a[axis].max(b[axis]));
            for k in place(lo).floor() as i64..=place(hi).ceil() as i64 {
                let line = r.origin[axis] + k as f64 * r.step;
                if lo < line && line < hi {
                    out.push(crossing(a, b, axis, line));
                }
            }
        }
        let far = |p: &P2| (p[0] - a[0]).hypot(p[1] - a[1]);
        out.sort_by(|p, q| far(p).total_cmp(&far(q)));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Positive for a closed body with all faces turned outward.
    fn volume(m: &Mesh) -> f64 {
        let p = |i: u32| m.points[i as usize];
        let six = m
            .faces
            .iter()
            .map(|f| dot(p(f[0]), cross(p(f[1]), p(f[2]))));
        six.sum::<f64>() / 6.0
    }

    /// Every edge has one face on each side.
    fn is_closed(m: &Mesh) -> bool {
        let mut edges: HashMap<(u32, u32), i32> = HashMap::new();
        for f in &m.faces {
            for (a, b) in [(f[0], f[1]), (f[1], f[2]), (f[2], f[0])] {
                *edges.entry((a.min(b), a.max(b))).or_default() += if a < b { 1 } else { -1 };
            }
        }
        edges.values().all(|n| *n == 0)
    }

    fn element(class: ItemType, shape: Shape) -> Element {
        Element {
            detail: None,
            id: "x".into(),
            class,
            class_confidence: None,
            level: "L1".into(),
            host: None,
            kind: None,
            connects: vec![],
            parts: vec![],
            shape,
            size: None,
            observed_faces: None,
            fit: None,
            unseen: vec![],
            review: None,
            method: "test".into(),
        }
    }

    fn panel(from: f64, to: f64, low: f64, high: f64) -> Shape {
        // Slanted in plan.
        let at = |t: f64| [5.0 + 0.6 * t, 2.0 + 0.8 * t, (low + high) / 2.0];
        Shape::Box {
            start: at(from),
            end: at(to),
            width: 0.2,
            height: high - low,
            up: [0.0, 0.0, 1.0],
        }
    }

    #[test]
    fn walls_have_holes_for_doors_and_windows() {
        let wall = element(ItemType::Wall, panel(0.0, 6.0, 1.0, 4.0));
        let door = element(ItemType::Door, panel(1.0, 2.0, 1.0, 3.1));
        let window = element(ItemType::Window, panel(3.0, 5.0, 2.0, 3.0));
        let whole = mesh(&wall, &[]);
        assert_eq!(whole.faces.len(), 12);
        assert!((volume(&whole) - 3.6).abs() < 1e-9);
        let cut = mesh(&wall, &[&door, &window]);
        assert!(is_closed(&whole) && is_closed(&cut));
        assert!((volume(&cut) - 0.2 * (18.0 - 2.1 - 2.0)).abs() < 1e-9);
        assert_eq!(screen_mesh(&wall, &[]), None);
        assert_eq!(screen_mesh(&wall, &[&door, &window]), Some(cut));
    }

    #[test]
    fn slabs_follow_their_relief_around_holes() {
        let mut slab = Slab {
            outline: vec![[0.3, 0.0], [10.0, 0.4], [9.0, 8.0], [5.0, 6.0], [0.0, 7.5]],
            holes: vec![vec![[4.0, 2.0], [4.0, 3.5], [6.2, 3.0]]],
            top: 3.0,
            thickness: 0.25,
            relief: None,
            under: None,
        };
        let floor = |s: &Slab| mesh(&element(ItemType::Floor, Shape::Slab(s.clone())), &[]);
        let flat = floor(&slab);
        assert!(is_closed(&flat));
        assert!((volume(&flat) - 0.25 * slab.area()).abs() < 1e-9);

        slab.relief = Some(Relief {
            origin: [0.5, 0.5],
            step: 1.0,
            columns: 10,
            mm: (0..80).map(|i| (i % 7 != 0).then_some(i - 40)).collect(),
        });
        let uneven = floor(&slab);
        assert!((volume(&uneven) - 0.25 * slab.area()).abs() < 1e-6);
        let near = |p: &V3| (p[2] - slab.top_at([p[0], p[1]])).abs();
        let on_top = |p: &V3| near(p).min((near(p) - 0.25).abs()) < 1e-9;
        assert!(uneven.points.iter().all(on_top));
        assert!(uneven.faces.len() > 200);

        // Both sides measured.
        slab.under = slab.relief.clone().map(|r| Relief {
            mm: r.mm.iter().map(|v| v.map(|v| v / 2 - 10)).collect(),
            ..r
        });
        let both = floor(&slab);
        assert!(is_closed(&both));
        assert!((volume(&both) - volume(&uneven)).abs() > 1e-3);
        let place = |p: &V3| [p[0], p[1]];
        let side = |p: &V3| {
            let (a, b) = (slab.top_at(place(p)), slab.bottom_at(place(p)));
            (p[2] - a).abs().min((p[2] - b).abs()) < 1e-9
        };
        assert!(both.points.iter().all(side));
    }

    #[test]
    fn pipes_are_closed() {
        let pipe = Shape::Cylinder {
            start: [1.0, 2.0, 3.0],
            end: [4.0, 2.0, 7.0],
            radius: 0.1,
        };
        let m = mesh(&element(ItemType::Pipe, pipe), &[]);
        assert!(is_closed(&m));
        let round = std::f64::consts::PI * 0.01 * 5.0;
        assert!((volume(&m) / round - 1.0).abs() < 0.02);
    }
}
