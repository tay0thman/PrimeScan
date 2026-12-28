//! The limit box: only what lies inside it is shown. Nothing is deleted.

use glam::{DVec2, DVec3};
use s2p_core::region::Region;

/// A side can not be pushed closer than this to the opposite one.
const SMALLEST_M: f64 = 0.1;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LimitBox {
    pub center: DVec3,
    /// Half the length, width and height.
    pub half: DVec3,
    /// Turned counterclockwise about the vertical, in radians.
    pub turn: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Side {
    axis: usize,
    positive: bool,
}

impl Side {
    pub const ALL: [Side; 6] = [
        Side::new(0, false),
        Side::new(0, true),
        Side::new(1, false),
        Side::new(1, true),
        Side::new(2, false),
        Side::new(2, true),
    ];

    const fn new(axis: usize, positive: bool) -> Self {
        Self { axis, positive }
    }
}

impl From<Region> for LimitBox {
    fn from(r: Region) -> Self {
        Self {
            center: DVec3::from_array(r.center),
            half: DVec3::from_array(r.half),
            turn: r.turn,
        }
    }
}

impl LimitBox {
    pub fn around(lo: DVec3, hi: DVec3) -> Self {
        Self {
            center: (lo + hi) / 2.0,
            half: ((hi - lo) / 2.0).max(DVec3::splat(SMALLEST_M / 2.0)),
            turn: 0.0,
        }
    }

    /// The same for the engine.
    pub fn region(&self) -> Region {
        Region {
            center: self.center.to_array(),
            half: self.half.to_array(),
            turn: self.turn,
        }
    }

    fn axes(&self) -> [DVec3; 3] {
        let (s, c) = self.turn.sin_cos();
        [DVec3::new(c, s, 0.0), DVec3::new(-s, c, 0.0), DVec3::Z]
    }

    pub fn contains(&self, p: DVec3) -> bool {
        let d = p - self.center;
        self.axes()
            .iter()
            .zip(self.half.to_array())
            .all(|(a, h)| d.dot(*a).abs() <= h)
    }

    /// Whether an upright box, not turned, shares any space with this one.
    pub fn touches(&self, lo: DVec3, hi: DVec3) -> bool {
        let half = (hi - lo) / 2.0;
        let d = (lo + hi) / 2.0 - self.center;
        let axes = self.axes();
        let reach = |direction: DVec3| -> f64 {
            axes.iter()
                .zip(self.half.to_array())
                .map(|(a, h)| a.dot(direction).abs() * h)
                .sum()
        };
        // Two boxes are apart if they are apart along a side of either one.
        [DVec3::X, DVec3::Y, axes[0], axes[1], DVec3::Z]
            .iter()
            .all(|a| d.dot(*a).abs() <= reach(*a) + half.dot(a.abs()))
    }

    /// Lowest and highest coordinates of the turned box.
    pub fn bounds(&self) -> (DVec3, DVec3) {
        let [x, y, z] = self.axes();
        let reach = x.abs() * self.half.x + y.abs() * self.half.y + z * self.half.z;
        (self.center - reach, self.center + reach)
    }

    pub fn edges(&self) -> [[DVec3; 2]; 12] {
        let axes = self.axes();
        std::array::from_fn(|i| {
            // Four edges along each axis, one per pair of signs.
            let along = i / 4;
            let sign = |bit: usize| if i >> bit & 1 == 0 { -1.0 } else { 1.0 };
            let (u, v) = ((along + 1) % 3, (along + 2) % 3);
            let middle =
                self.center + axes[u] * self.half[u] * sign(0) + axes[v] * self.half[v] * sign(1);
            let reach = axes[along] * self.half[along];
            [middle - reach, middle + reach]
        })
    }

    /// Points out of the box.
    pub fn normal(&self, side: Side) -> DVec3 {
        self.axes()[side.axis] * if side.positive { 1.0 } else { -1.0 }
    }

    pub fn middle_of(&self, side: Side) -> DVec3 {
        self.center + self.normal(side) * self.half[side.axis]
    }

    /// The box with one side moved outward; the opposite side stays.
    pub fn pushed(&self, side: Side, by: f64, longest: f64) -> Self {
        let size = 2.0 * self.half[side.axis];
        let by = (size + by).clamp(SMALLEST_M, longest.max(size)) - size;
        let mut out = *self;
        out.half[side.axis] += by / 2.0;
        out.center += self.normal(side) * (by / 2.0);
        out
    }

    /// Cosine and sine of the turn, for the graphics card.
    pub fn heading(&self) -> DVec2 {
        DVec2::from_angle(self.turn)
    }
}

/// How far along a line the mouse is: the place on `point + t * direction`
/// that is closest to the line of sight. `None` if that can not be told,
/// because one looks along the line or the place is behind the viewer.
pub fn place_on_line(point: DVec3, direction: DVec3, eye: DVec3, sight: DVec3) -> Option<f64> {
    let across = direction.dot(sight);
    let square = 1.0 - across * across;
    if square < 0.01 {
        return None;
    }
    let to = point - eye;
    let t = (across * to.dot(sight) - to.dot(direction)) / square;
    ((to + direction * t).dot(sight) > 0.0).then_some(t)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f64::consts::FRAC_PI_6;

    fn turned() -> LimitBox {
        LimitBox {
            center: DVec3::new(10.0, 20.0, 3.0),
            half: DVec3::new(4.0, 1.0, 1.5),
            turn: FRAC_PI_6,
        }
    }

    #[test]
    fn a_pushed_side_moves_alone() {
        let b = turned();
        for side in Side::ALL {
            for by in [0.7, -0.7] {
                let p = b.pushed(side, by, 100.0);
                for other in Side::ALL {
                    let moved = (p.middle_of(other) - b.middle_of(other)).dot(b.normal(other));
                    let want = if other == side { by } else { 0.0 };
                    assert!((moved - want).abs() < 1e-9, "{side:?} {other:?} {moved}");
                }
            }
            // Never inside out, never endless.
            let thin = b.pushed(side, -50.0, 100.0);
            assert!((thin.half[side.axis] * 2.0 - SMALLEST_M).abs() < 1e-9);
            assert_eq!(b.pushed(side, 1e6, 100.0).half[side.axis], 50.0);
        }
    }

    #[test]
    fn touching_agrees_with_the_points_inside() {
        let b = turned();
        let (lo, hi) = b.bounds();
        let mut both = [0, 0];
        for i in 0..14 * 14 * 6 {
            let corner = DVec3::new(
                f64::from(i % 14) + 3.0,
                f64::from(i / 14 % 14) + 13.0,
                f64::from(i / 196) * 1.4 - 1.0,
            );
            let end = corner + DVec3::new(1.0, 1.0, 1.4);
            let inside = (0..21 * 21 * 21).any(|k| {
                let f = DVec3::new(
                    f64::from(k % 21),
                    f64::from(k / 21 % 21),
                    f64::from(k / 441),
                ) / 20.0;
                b.contains(corner + (end - corner) * f)
            });
            if inside {
                assert!(b.touches(corner, end), "{corner}");
                assert!(corner.cmple(hi).all() && end.cmpge(lo).all());
            }
            both[usize::from(b.touches(corner, end))] += 1;
        }
        // It has to say no often enough to be of use.
        assert!(both[0] > 800 && both[1] > 60, "{both:?}");
        assert!(!b.touches(b.center + DVec3::Z * 1.6, b.center + DVec3::Z * 3.0));
    }

    #[test]
    fn edges_and_middles_lie_on_the_box() {
        let b = turned();
        for p in b.edges().into_iter().flatten() {
            let grown = |by: f64| LimitBox {
                half: b.half + by,
                ..b
            };
            assert!(grown(1e-9).contains(p) && !grown(-1e-9).contains(p));
        }
        let length: f64 = b.edges().iter().map(|[p, q]| p.distance(*q)).sum();
        assert!((length - 4.0 * 13.0).abs() < 1e-9);
    }

    #[test]
    fn the_mouse_finds_its_place_on_a_line() {
        let eye = DVec3::new(0.0, -10.0, 0.0);
        let on_line = DVec3::new(3.0, 0.0, 0.0);
        let sight = (on_line - eye).normalize();
        let t = place_on_line(DVec3::X, DVec3::X, eye, sight);
        assert!(t.is_some_and(|t| (t - 2.0).abs() < 1e-9));
        assert!(place_on_line(DVec3::X, DVec3::X, eye, DVec3::X).is_none());
        // Lines of sight that part from the line meet it behind the viewer.
        let away = DVec3::new(0.5, -1.0, 0.0).normalize();
        assert!(place_on_line(DVec3::X, DVec3::X, eye, away).is_none());
    }
}
