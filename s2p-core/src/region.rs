//! A box that limits what is analyzed. It can be turned about the vertical.

use crate::elements::{Element, Shape};
use crate::geom::V3;
use crate::tile::{TileKey, TILE_SIZE_M};

/// Relative to the origin shift of the scan, like everything inside.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Region {
    pub center: V3,
    /// Half the length, width and height.
    pub half: V3,
    /// Counterclockwise about the vertical, in radians.
    pub turn: f64,
}

/// As x, y and z of the center, length, width, height, and the angle in degrees.
impl std::fmt::Display for Region {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        let ([x, y, z], [l, w, h]) = (self.center, self.half.map(|v| 2.0 * v));
        write!(f, "{x},{y},{z},{l},{w},{h},{}", self.turn.to_degrees())
    }
}

impl std::str::FromStr for Region {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, String> {
        let bad = || "write x,y,z,length,width,height or add an angle in degrees".to_owned();
        let v: Result<Vec<f64>, _> = text.split(',').map(|p| p.trim().parse()).collect();
        let v = v.map_err(|_| bad())?;
        let (x, y, z, l, w, h, turn) = match v[..] {
            [x, y, z, l, w, h] => (x, y, z, l, w, h, 0.0),
            [x, y, z, l, w, h, turn] => (x, y, z, l, w, h, turn),
            _ => return Err(bad()),
        };
        let region = Self {
            center: [x, y, z],
            half: [l / 2.0, w / 2.0, h / 2.0],
            turn: f64::to_radians(turn),
        };
        region.is_usable().then_some(region).ok_or_else(bad)
    }
}

impl Region {
    /// Coordinates along the edges of the box, from its center.
    pub fn local(&self, p: V3) -> V3 {
        let (sin, cos) = self.turn.sin_cos();
        let d = [0, 1, 2].map(|i| p[i] - self.center[i]);
        [d[0] * cos + d[1] * sin, d[1] * cos - d[0] * sin, d[2]]
    }

    /// The place of local coordinates.
    pub fn world(&self, q: V3) -> V3 {
        let (sin, cos) = self.turn.sin_cos();
        [
            self.center[0] + q[0] * cos - q[1] * sin,
            self.center[1] + q[0] * sin + q[1] * cos,
            self.center[2] + q[2],
        ]
    }

    /// A box with the same turn, from one corner to the other in local
    /// coordinates.
    pub fn part(&self, from: V3, to: V3) -> Self {
        Self {
            center: self.world([0, 1, 2].map(|i| (from[i] + to[i]) / 2.0)),
            half: [0, 1, 2].map(|i| (to[i] - from[i]) / 2.0),
            turn: self.turn,
        }
    }

    pub fn contains(&self, p: V3) -> bool {
        let q = self.local(p);
        (0..3).all(|i| q[i].abs() <= self.half[i])
    }

    /// Lowest and highest corner of an upright box around it.
    pub fn bounds(&self) -> (V3, V3) {
        let (sin, cos) = self.turn.sin_cos();
        let (s, c) = (sin.abs(), cos.abs());
        let [x, y, z] = self.half;
        let reach = [x * c + y * s, x * s + y * c, z];
        (
            [0, 1, 2].map(|i| self.center[i] - reach[i]),
            [0, 1, 2].map(|i| self.center[i] + reach[i]),
        )
    }

    /// Whether the middle of an element is inside.
    pub fn has(&self, e: &Element) -> bool {
        self.contains(middle(&e.shape))
    }

    pub fn is_usable(&self) -> bool {
        let all = self.center.iter().chain(&self.half);
        all.chain([&self.turn]).all(|v| v.is_finite()) && self.half.iter().all(|v| *v > 0.0)
    }

    pub(crate) fn touches(&self, key: TileKey) -> bool {
        let (lo, hi) = self.bounds();
        let corner = key.corner();
        if (0..3).any(|i| lo[i] > corner[i] + TILE_SIZE_M || hi[i] < corner[i]) {
            return false;
        }
        // The same from the side of the box.
        let half = TILE_SIZE_M / 2.0;
        let q = self.local(corner.map(|v| v + half));
        let (sin, cos) = self.turn.sin_cos();
        let reach = half * (sin.abs() + cos.abs());
        (0..2).all(|i| q[i].abs() <= self.half[i] + reach)
    }

    /// Whether a tile is inside as a whole.
    pub(crate) fn covers(&self, key: TileKey) -> bool {
        let corner = key.corner();
        (0..8).all(|k| {
            let end = |i: usize| corner[i] + f64::from((k >> i) & 1) * TILE_SIZE_M;
            self.contains([end(0), end(1), end(2)])
        })
    }
}

/// The middle of a run, or of the box around a slab.
pub(crate) fn middle(shape: &Shape) -> V3 {
    let (a, b) = shape.ends();
    [0, 1, 2].map(|i| (a[i] + b[i]) / 2.0)
}

/// Whether two elements are the same thing: the middle of `new` lies in `old`.
pub(crate) fn repeats(old: &Element, new: &Element) -> bool {
    old.class == new.class && overlaps(&old.shape, &new.shape)
}

/// Whether the middle of `new` lies in `old`.
pub(crate) fn overlaps(old: &Shape, new: &Shape) -> bool {
    let m = middle(new);
    if let (Shape::Slab(a), Shape::Slab(b)) = (old, new) {
        return (a.top_at([m[0], m[1]]) - b.top_at([m[0], m[1]])).abs() < 0.05
            && a.covers([m[0], m[1]]);
    }
    let reach = match *old {
        Shape::Slab(_) => return false,
        Shape::Cylinder { radius, .. } => 0.5 * radius,
        Shape::Box { width, height, .. } => 0.25 * width.min(height),
        // Short, so this is only true for the very same.
        Shape::Bend { .. } | Shape::Taper { .. } | Shape::Profile { .. } => 0.25 * old.reach(),
    };
    let (a, b) = old.ends();
    let run = [0, 1, 2].map(|i| b[i] - a[i]);
    let d = [0, 1, 2].map(|i| m[i] - a[i]);
    let long: f64 = run.iter().map(|v| v * v).sum();
    let t = (0..3).map(|i| d[i] * run[i]).sum::<f64>() / long.max(1e-12);
    let off = (0..3)
        .map(|i| (d[i] - t * run[i]).powi(2))
        .sum::<f64>()
        .sqrt();
    (0.0..1.0).contains(&t) && off < reach.max(0.02)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn turned_box() {
        let r = Region {
            center: [10.0, 10.0, 2.0],
            half: [6.0, 1.0, 2.0],
            turn: std::f64::consts::FRAC_PI_4,
        };
        assert!(r.contains([13.0, 13.0, 1.0]));
        assert!(!r.contains([13.0, 7.0, 1.0]));
        assert!(!r.contains([13.0, 13.0, 4.1]));
        let key = |x, y| TileKey { x, y, z: 0 };
        assert!(r.touches(key(3, 3)));
        // In the box around it, but not in the box itself.
        assert!(!r.touches(key(3, 1)));
        assert!(!r.covers(key(3, 3)));
        let all = Region {
            half: [9.0; 3],
            turn: 0.0,
            ..r
        };
        assert!(all.covers(key(2, 2)));
        let (lo, hi) = r.bounds();
        assert!((hi[0] - lo[0] - 2.0 * 7.0 / 2f64.sqrt()).abs() < 1e-9);
    }
}
