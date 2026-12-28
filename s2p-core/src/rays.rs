//! Ray casting against simple solids, for generated scans in which objects
//! hide each other.

use crate::elements::Shape;
use crate::geom::{across, add, cross, dot, length, mul, sub, unit, V3};
use crate::rng::Rng;

#[derive(Clone, Copy, Debug)]
pub(crate) enum Solid {
    /// Half sizes along three unit directions square to each other.
    Block { center: V3, axes: [V3; 3], half: V3 },
    /// Closed cylinder.
    Tube {
        start: V3,
        axis: V3,
        length: f64,
        radius: f64,
    },
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Item {
    pub solid: Solid,
    pub rgb: [u8; 3],
    pub intensity: u16,
    /// Height of dents and bumps, as in pipe insulation.
    pub uneven_m: f64,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Hit {
    pub distance: f64,
    /// Outward direction of the surface.
    pub normal: V3,
    pub item: usize,
}

impl Solid {
    /// An upright box from its lowest to its highest corner.
    pub fn block(lo: V3, hi: V3) -> Self {
        Solid::Block {
            center: mul(add(lo, hi), 0.5),
            axes: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
            half: mul(sub(hi, lo), 0.5),
        }
    }

    /// A box around the line from `start` to `end`.
    pub fn bar(start: V3, end: V3, width: f64, height: f64) -> Self {
        let run = sub(end, start);
        let axis = unit(run);
        let (side, up) = across(axis);
        Solid::Block {
            center: mul(add(start, end), 0.5),
            axes: [axis, side, up],
            half: [length(run) / 2.0, width / 2.0, height / 2.0],
        }
    }

    /// The same block as an element has it, along the first of its directions.
    pub fn shape(&self) -> Option<Shape> {
        let Solid::Block { center, axes, half } = self else {
            return None;
        };
        let to = mul(axes[0], half[0]);
        Some(Shape::Box {
            start: sub(*center, to),
            end: add(*center, to),
            width: 2.0 * half[1],
            height: 2.0 * half[2],
            up: axes[2],
        })
    }

    pub fn tube(start: V3, end: V3, radius: f64) -> Self {
        let run = sub(end, start);
        Solid::Tube {
            start,
            axis: unit(run),
            length: length(run),
            radius,
        }
    }

    /// Lowest and highest corner of the upright box around it.
    pub fn bounds(&self) -> (V3, V3) {
        let (center, reach) = match *self {
            Solid::Block { center, axes, half } => (
                center,
                [0, 1, 2].map(|i| (0..3).map(|k| axes[k][i].abs() * half[k]).sum()),
            ),
            Solid::Tube {
                start,
                axis,
                length,
                radius,
            } => (
                add(start, mul(axis, length / 2.0)),
                axis.map(|a| a.abs() * length / 2.0 + radius * (1.0 - a * a).max(0.0).sqrt()),
            ),
        };
        (sub(center, reach), add(center, reach))
    }

    /// Distance to where the ray enters, and the direction of the surface.
    fn enter(&self, from: V3, ray: V3) -> Option<(f64, V3)> {
        match *self {
            Solid::Block { center, axes, half } => {
                let d = sub(center, from);
                let (mut near, mut far) = (f64::NEG_INFINITY, f64::INFINITY);
                let mut normal = [0.0; 3];
                for (axis, half) in axes.into_iter().zip(half) {
                    let (e, f) = (dot(axis, d), dot(axis, ray));
                    if f.abs() < 1e-12 {
                        if e.abs() > half {
                            return None;
                        }
                        continue;
                    }
                    let (a, b) = ((e - half) / f, (e + half) / f);
                    let (a, b) = if a < b { (a, b) } else { (b, a) };
                    if a > near {
                        near = a;
                        normal = mul(axis, -f.signum());
                    }
                    far = far.min(b);
                }
                (near <= far && near > 0.0).then_some((near, normal))
            }
            Solid::Tube {
                start,
                axis,
                length,
                radius,
            } => {
                let d = sub(from, start);
                let (dz, rz) = (dot(d, axis), dot(ray, axis));
                let (dp, rp) = (sub(d, mul(axis, dz)), sub(ray, mul(axis, rz)));
                let a = dot(rp, rp);
                let c = dot(dp, dp) - radius * radius;
                if a > 1e-12 {
                    let b = dot(dp, rp);
                    let root = b * b - a * c;
                    if root < 0.0 {
                        return None;
                    }
                    let t = (-b - root.sqrt()) / a;
                    let z = dz + t * rz;
                    if t > 0.0 && (0.0..=length).contains(&z) {
                        return Some((t, mul(add(dp, mul(rp, t)), 1.0 / radius)));
                    }
                }
                if rz.abs() < 1e-12 {
                    return None;
                }
                let (z, facing) = if rz > 0.0 { (0.0, -1.0) } else { (length, 1.0) };
                let t = (z - dz) / rz;
                let p = add(dp, mul(rp, t));
                (t > 0.0 && dot(p, p) <= radius * radius).then_some((t, mul(axis, facing)))
            }
        }
    }
}

/// Solids sorted into cells, so a ray only meets those near its path.
#[derive(Default)]
pub(crate) struct Scene {
    pub items: Vec<Item>,
    lo: V3,
    size: [usize; 3],
    cells: Vec<Vec<u32>>,
}

const CELL: f64 = 0.4;

impl Scene {
    /// `lo` to `hi` is the space rays travel in.
    pub fn new(items: Vec<Item>, lo: V3, hi: V3) -> Self {
        let size = [0, 1, 2].map(|i| ((hi[i] - lo[i]) / CELL).ceil().max(1.0) as usize);
        let mut cells = vec![Vec::new(); size[0] * size[1] * size[2]];
        for (n, item) in items.iter().enumerate() {
            let (a, b) = item.solid.bounds();
            let cell = |v: f64, i: usize| {
                (((v - lo[i]) / CELL).floor().max(0.0) as usize).min(size[i] - 1)
            };
            let from = [0, 1, 2].map(|i| cell(a[i] - 1e-6, i));
            let to = [0, 1, 2].map(|i| cell(b[i] + 1e-6, i));
            for x in from[0]..=to[0] {
                for y in from[1]..=to[1] {
                    for z in from[2]..=to[2] {
                        cells[(x * size[1] + y) * size[2] + z].push(n as u32);
                    }
                }
            }
        }
        Self {
            items,
            lo,
            size,
            cells,
        }
    }

    /// The first surface that a ray of unit length direction meets.
    pub fn cast(&self, from: V3, ray: V3) -> Option<Hit> {
        let at = [0, 1, 2].map(|i| (from[i] - self.lo[i]) / CELL);
        let mut cell = at.map(|v| v.floor() as i64);
        // Distance to the next cell border along each axis, and between them.
        let mut next = [f64::INFINITY; 3];
        let mut step = [f64::INFINITY; 3];
        for i in 0..3 {
            if ray[i].abs() > 1e-12 {
                step[i] = CELL / ray[i].abs();
                let ahead = if ray[i] > 0.0 {
                    1.0 - at[i].fract()
                } else {
                    at[i].fract()
                };
                next[i] = ahead * step[i];
            }
        }
        let mut best: Option<Hit> = None;
        loop {
            if (0..3).any(|i| cell[i] < 0 || cell[i] >= self.size[i] as i64) {
                return best;
            }
            let [x, y, z] = cell.map(|v| v as usize);
            for &n in &self.cells[(x * self.size[1] + y) * self.size[2] + z] {
                if let Some((distance, normal)) = self.items[n as usize].solid.enter(from, ray) {
                    if best.is_none_or(|b| distance < b.distance) {
                        best = Some(Hit {
                            distance,
                            normal,
                            item: n as usize,
                        });
                    }
                }
            }
            let i = (0..3).min_by(|&a, &b| next[a].total_cmp(&next[b]))?;
            // Nothing in later cells can be closer.
            if best.is_some_and(|b| b.distance <= next[i]) {
                return best;
            }
            next[i] += step[i];
            cell[i] += if ray[i] > 0.0 { 1 } else { -1 };
        }
    }

    /// Whether a point on a surface can be seen from a scanner.
    pub fn sees(&self, scanner: V3, p: V3, normal: V3) -> bool {
        /// Flatter views return hardly any points.
        const MIN_SLANT: f64 = 0.1;
        let to = sub(p, scanner);
        let far = length(to);
        let ray = mul(to, 1.0 / far);
        dot(ray, normal) < -MIN_SLANT
            && self
                .cast(scanner, ray)
                .is_some_and(|h| h.distance > far - 0.003)
    }

    /// One laser shot in a random direction, as a scanner on a tripod turns:
    /// evenly around, and evenly from 60 degrees below to straight up.
    pub fn shoot(&self, scanner: V3, noise_m: f64, rng: &mut Rng) -> Option<(V3, Hit)> {
        /// Half the width of the beam at the scanner, and its spread.
        const BEAM_M: f64 = 0.001;
        const BEAM_RAD: f64 = 0.000_15;
        /// Farther apart, the scanner tells two surfaces from each other.
        const SPLIT_M: f64 = 0.6;
        let turn = rng.unit() * std::f64::consts::TAU;
        let tilt = (rng.unit() * 150.0 - 60.0).to_radians();
        let ray = [tilt.cos() * turn.cos(), tilt.cos() * turn.sin(), tilt.sin()];
        let hit = self.cast(scanner, ray)?;
        let slant = -dot(hit.normal, ray);
        // Steep views lose returns.
        if slant < 0.17 && rng.unit() > slant / 0.17 {
            return None;
        }
        let mut distance = hit.distance;
        // The beam is wider than a line. Where its edge meets something else,
        // the scanner reports a distance in between.
        let (side, up) = across(ray);
        let (s, c) = (rng.unit() * std::f64::consts::TAU).sin_cos();
        let off = add(mul(side, c), mul(up, s));
        let edge = unit(add(ray, mul(off, BEAM_RAD + BEAM_M / distance)));
        if let Some(other) = self.cast(scanner, edge) {
            let gap = other.distance - distance;
            if other.item != hit.item && gap.abs() < SPLIT_M {
                distance += gap * rng.unit() * 0.5;
            }
        }
        distance += rng.normal() * noise_m;
        let p = add(scanner, mul(ray, distance));
        let uneven = self.items[hit.item].uneven_m;
        // Dents of about 10 to 20 cm, at the same places for every scan.
        let dents = (p[0] * 31.0 + p[2] * 17.0).sin() * (p[1] * 37.0 - p[2] * 23.0).sin();
        Some((add(p, mul(hit.normal, uneven * dents)), hit))
    }
}

/// A small error in where a scan ended up when the scans were joined.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Misfit {
    shift: V3,
    turn: V3,
}

impl Misfit {
    /// Rough scans are also joined less well.
    pub fn new(noise_m: f64, rng: &mut Rng) -> Self {
        /// Typical error of the position as part of the noise, and of the
        /// direction per meter of noise.
        const SHIFT: f64 = 0.5;
        const TURN: f64 = 0.05;
        Self {
            shift: [0; 3].map(|_| rng.normal() * SHIFT * noise_m),
            turn: [0; 3].map(|_| rng.normal() * TURN * noise_m),
        }
    }

    pub fn apply(&self, scanner: V3, p: V3) -> V3 {
        add(add(p, self.shift), cross(self.turn, sub(p, scanner)))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn item(solid: Solid) -> Item {
        Item {
            solid,
            rgb: [0; 3],
            intensity: 0,
            uneven_m: 0.0,
        }
    }

    #[test]
    fn rays_meet_the_nearest_surface() {
        let items = vec![
            item(Solid::block([4.0, -1.0, -1.0], [5.0, 1.0, 1.0])),
            item(Solid::tube([2.0, -1.0, 0.0], [2.0, 1.0, 0.0], 0.25)),
        ];
        let s = Scene::new(items, [-3.0; 3], [6.0; 3]);
        let hit = s.cast([0.0; 3], [1.0, 0.0, 0.0]).unwrap();
        assert!((hit.distance - 1.75).abs() < 1e-9, "{hit:?}");
        assert!((hit.normal[0] + 1.0).abs() < 1e-9);
        // Just past the pipe.
        let ray = unit([4.0, 0.0, 0.6]);
        let hit = s.cast([0.0; 3], ray).unwrap();
        assert!((hit.distance * ray[0] - 4.0).abs() < 1e-9, "{hit:?}");
        assert!(s.cast([0.0; 3], [-1.0, 0.0, 0.0]).is_none());
        assert!(s.sees([0.0; 3], [1.75, 0.0, 0.0], [-1.0, 0.0, 0.0]));
        assert!(!s.sees([0.0; 3], [4.0, 0.0, 0.0], [-1.0, 0.0, 0.0]));
        // The end cap, seen along the pipe.
        let hit = s.cast([2.1, 3.0, 0.0], [0.0, -1.0, 0.0]).unwrap();
        assert!((hit.distance - 2.0).abs() < 1e-9, "{hit:?}");
    }

    #[test]
    fn bounds_hold_slanted_shapes() {
        let (lo, hi) = Solid::tube([0.0; 3], [3.0, 4.0, 0.0], 0.5).bounds();
        for (got, want) in lo
            .into_iter()
            .chain(hi)
            .zip([-0.4, -0.3, -0.5, 3.4, 4.3, 0.5])
        {
            assert!((got - want).abs() < 1e-9, "{lo:?} {hi:?}");
        }
    }
}
