//! Bodies that bend, or change from one section to another along their way.

use crate::elements::{Section, Shape};
use crate::geom::{add, cross, dot, length, mul, sub, unit, V3};
use std::f64::consts::TAU;

/// An evenly bent centerline.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Arc {
    pub center: V3,
    /// From the center to the start, and the direction there.
    pub out: V3,
    pub along: V3,
    pub radius: f64,
    pub turn: f64,
}

impl Arc {
    /// Touches both lines that meet in `corner`. `None` if they are one line,
    /// or turn back.
    pub fn new(start: V3, corner: V3, end: V3) -> Option<Self> {
        let (a, b) = (sub(corner, start), sub(end, corner));
        let (u, v) = (unit(a), unit(b));
        let turn = dot(u, v).clamp(-1.0, 1.0).acos();
        let cut = (length(a) + length(b)) / 2.0;
        let radius = cut / (turn / 2.0).tan();
        let usable = turn > 1e-3 && turn < 3.1 && radius.is_finite() && radius > 0.0;
        let inward = unit(sub(v, mul(u, dot(u, v))));
        usable.then(|| Self {
            center: add(start, mul(inward, radius)),
            out: mul(inward, -1.0),
            along: u,
            radius,
            turn,
        })
    }

    pub fn length(&self) -> f64 {
        self.radius * self.turn
    }
}

#[derive(Clone, Copy, Debug)]
enum Way {
    Bend(Arc),
    /// Straight, with sections square to `axis`.
    Taper {
        run: V3,
        axis: V3,
    },
}

/// A bend or a taper, ready to be measured or drawn.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Curved {
    start: V3,
    way: Way,
    /// Across the start.
    side: V3,
    up: V3,
    sections: [Section; 2],
}

impl Curved {
    pub fn new(shape: &Shape) -> Option<Self> {
        let (start, way, axis, sections) = match shape {
            Shape::Bend {
                start,
                corner,
                end,
                section,
            } => {
                let arc = Arc::new(*start, *corner, *end)?;
                (*start, Way::Bend(arc), arc.along, [*section; 2])
            }
            Shape::Taper {
                start,
                end,
                axis,
                from,
                to,
            } => {
                let axis = unit(*axis);
                let run = sub(*end, *start);
                (*start, Way::Taper { run, axis }, axis, [*from, *to])
            }
            _ => return None,
        };
        let hint = sections.iter().find_map(|s| match s {
            Section::Rect { up, .. } => Some(*up),
            Section::Round { .. } => None,
        });
        let hint = hint.unwrap_or(if axis[2].abs() > 0.9 {
            [1.0, 0.0, 0.0]
        } else {
            [0.0, 0.0, 1.0]
        });
        let side = unit(cross(hint, axis));
        Some(Self {
            start,
            way,
            side,
            up: cross(axis, side),
            sections,
        })
    }

    pub fn length(&self) -> f64 {
        match self.way {
            Way::Bend(arc) => arc.length(),
            Way::Taper { run, .. } => length(run),
        }
    }

    /// Center and the directions along, to the side and up, at a share of the
    /// length from 0 to 1.
    fn frame(&self, k: f64) -> (V3, [V3; 3]) {
        match self.way {
            Way::Taper { run, axis } => (add(self.start, mul(run, k)), [axis, self.side, self.up]),
            Way::Bend(arc) => {
                let (sin, cos) = (arc.turn * k).sin_cos();
                let out = add(mul(arc.out, cos), mul(arc.along, sin));
                let along = sub(mul(arc.along, cos), mul(arc.out, sin));
                let turned = |d: V3| {
                    let (a, b) = (dot(d, arc.along), dot(d, arc.out));
                    let rest = sub(d, add(mul(arc.along, a), mul(arc.out, b)));
                    add(rest, add(mul(along, a), mul(out, b)))
                };
                let at = add(arc.center, mul(out, arc.radius));
                (at, [along, turned(self.side), turned(self.up)])
            }
        }
    }

    /// Half the width and half the height at a share of the length.
    fn half(&self, k: f64) -> [f64; 2] {
        let [a, b] = self.sections.map(|s| s.half());
        [0, 1].map(|i| a[i] * (1.0 - k) + b[i] * k)
    }

    /// How round it is there: 1 for a circle, 0 for a rectangle.
    fn round(&self, k: f64) -> f64 {
        let [a, b] = self.sections.map(|s| match s {
            Section::Round { .. } => 1.0,
            Section::Rect { .. } => 0.0,
        });
        a * (1.0 - k) + b * k
    }

    /// Distance to the outer surface, not counting the ends.
    pub fn distance(&self, p: V3) -> f64 {
        let k = match self.way {
            Way::Taper { run, axis } => dot(sub(p, self.start), axis) / dot(run, axis),
            Way::Bend(arc) => {
                let d = sub(p, arc.center);
                dot(d, arc.along).atan2(dot(d, arc.out)) / arc.turn
            }
        };
        if !(-0.02..=1.02).contains(&k) {
            return f64::INFINITY;
        }
        let k = k.clamp(0.0, 1.0);
        let (at, [_, side, up]) = self.frame(k);
        let d = sub(p, at);
        let (x, y) = (dot(d, side), dot(d, up));
        let half = self.half(k);
        let circle = || (x.hypot(y) - (half[0] + half[1]) / 2.0).abs();
        let rect = || {
            let (dx, dy) = (x.abs() - half[0], y.abs() - half[1]);
            if dx <= 0.0 && dy <= 0.0 {
                -dx.max(dy)
            } else {
                dx.max(0.0).hypot(dy.max(0.0))
            }
        };
        match self.round(k) {
            1.0.. => circle(),
            0.0 => rect(),
            _ => circle().min(rect()),
        }
    }

    /// Corners around it, square to its way, for each step. The number of
    /// corners is a multiple of eight, so that rectangles get theirs.
    pub fn rings(&self) -> Vec<Vec<V3>> {
        /// Largest turn of one step, in radians.
        const STEP: f64 = 0.14;
        let most = self.sections.map(|s| s.half()).concat();
        let sides = match most.into_iter().fold(0.0, f64::max) {
            r if r < 0.05 => 16,
            r if r < 0.3 => 24,
            _ => 40,
        };
        let steps = match self.way {
            Way::Bend(arc) => (arc.turn / STEP).ceil().max(1.0) as usize,
            Way::Taper { .. } => 1,
        };
        (0..=steps)
            .map(|i| {
                let k = i as f64 / steps as f64;
                let (at, [_, side, up]) = self.frame(k);
                let (half, round) = (self.half(k), self.round(k));
                (0..sides)
                    .map(|j| {
                        let (sin, cos) = (f64::from(j) / f64::from(sides) * TAU).sin_cos();
                        // On a rectangle instead of a circle.
                        let far = 1.0 / sin.abs().max(cos.abs());
                        let far = round + (1.0 - round) * far;
                        let (x, y) = (half[0] * cos * far, half[1] * sin * far);
                        add(at, add(mul(side, x), mul(up, y)))
                    })
                    .collect()
            })
            .collect()
    }

    pub fn sections(&self) -> [Section; 2] {
        self.sections
    }

    /// The corners at both ends, or the places on a circle halfway between
    /// its sides, from the upper right one on to the left.
    pub fn around(&self) -> [[V3; 4]; 2] {
        [0, 1].map(|k| {
            let (at, [_, side, up]) = self.frame(k as f64);
            let mut half = self.sections[k].half();
            if self.sections[k].is_round() {
                half = half.map(|v| v * std::f64::consts::FRAC_1_SQRT_2);
            }
            [[1.0, 1.0], [-1.0, 1.0], [-1.0, -1.0], [1.0, -1.0]].map(|[x, y]| {
                let off = add(mul(side, x * half[0]), mul(up, y * half[1]));
                add(at, off)
            })
        })
    }

    /// Directions out of both ends.
    pub fn ends(&self) -> [V3; 2] {
        [mul(self.frame(0.0).1[0], -1.0), self.frame(1.0).1[0]]
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn a_bend_touches_both_runs() {
        let shape = Shape::Bend {
            start: [-0.3, 0.0, 3.0],
            corner: [0.0, 0.0, 3.0],
            end: [0.0, 0.3, 3.0],
            section: Section::Round { radius: 0.1 },
        };
        let c = Curved::new(&shape).unwrap();
        assert!((c.length() - 0.3 * TAU / 4.0).abs() < 1e-9);
        let (at, [along, ..]) = c.frame(1.0);
        assert!(length(sub(at, [0.0, 0.3, 3.0])) < 1e-9);
        assert!(length(sub(along, [0.0, 1.0, 0.0])) < 1e-9);
        // On the outside of the bend, halfway.
        let out = 0.4 / 2f64.sqrt();
        assert!(c.distance([-0.3 + out, 0.3 - out, 3.0]).abs() < 1e-9);
        assert!((c.distance([-0.3, 0.0, 3.15]) - 0.05).abs() < 1e-9);
        assert_eq!(c.distance([-1.0, 0.0, 3.1]), f64::INFINITY);
    }

    #[test]
    fn a_taper_goes_from_round_to_rectangular() {
        let shape = Shape::Taper {
            start: [0.0, 0.0, 0.0],
            end: [0.0, 0.0, 1.0],
            axis: [0.0, 0.0, 1.0],
            from: Section::Round { radius: 0.2 },
            to: Section::Rect {
                width: 1.0,
                height: 0.8,
                up: [0.0, 1.0, 0.0],
            },
        };
        let c = Curved::new(&shape).unwrap();
        let rings = c.rings();
        assert!(rings[0]
            .iter()
            .all(|p| (p[0].hypot(p[1]) - 0.2).abs() < 1e-9));
        let corner = |p: &V3| (p[0].abs() - 0.5).abs() < 1e-9 && (p[1].abs() - 0.4).abs() < 1e-9;
        assert_eq!(rings[1].iter().filter(|p| corner(p)).count(), 4);
        assert!(c.distance([0.5, 0.1, 1.0]) < 1e-9);
        assert!(c.distance([0.2, 0.0, 0.0]) < 1e-9);
    }
}
