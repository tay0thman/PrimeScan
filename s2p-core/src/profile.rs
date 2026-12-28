//! The cross-section of a possible pipe, summed over its length.
//!
//! In a corner of a room, or on the edge of a duct, a circle can touch both
//! surfaces so well that noise hides the difference. What gives it away is
//! what comes next to it: the surfaces go straight on, while a pipe curves
//! away.

use crate::cylinder::Place;
use std::f64::consts::TAU;

/// Rings of this width, the first one centered on the surface.
const RING: f64 = 0.004;
const RINGS: usize = 11;
/// Farthest point outside the surface that is counted.
pub(crate) const BEYOND: f64 = RING * (RINGS as f64 - 0.5);

/// Points around a circle, by direction and by distance outside of it.
#[derive(Clone, Debug)]
pub(crate) struct Profile {
    radius: f64,
    /// One entry per sector, about 1 cm wide.
    counts: Vec<[u32; RINGS]>,
}

impl Profile {
    pub fn new(radius: f64) -> Self {
        const WIDE: f64 = 0.01;
        let sectors = (TAU * radius / WIDE) as usize;
        Self {
            radius,
            counts: vec![[0; RINGS]; sectors.clamp(48, 144)],
        }
    }

    /// Angle of one sector.
    fn turn(&self) -> f64 {
        TAU / self.counts.len() as f64
    }

    /// `off` is the distance outside the surface.
    #[inline]
    pub fn add(&mut self, at: &Place, off: f64) {
        let ring = (off / RING).round();
        if ring >= -1.0 && ring < RINGS as f64 {
            let n = self.counts.len();
            let turn = (at.sin.atan2(at.cos) / TAU).rem_euclid(1.0);
            let k = ((turn * n as f64) as usize).min(n - 1);
            self.counts[k][ring.max(0.0) as usize] += 1;
        }
    }

    pub fn merge(&mut self, other: &Self) {
        for (a, b) in self.counts.iter_mut().zip(other.counts.iter()) {
            for (a, b) in a.iter_mut().zip(b) {
                *a += b;
            }
        }
    }

    /// Points on the surface in each sector.
    fn on(&self, k: usize) -> f64 {
        let c = &self.counts[k];
        f64::from(c[0] + c[1])
    }

    /// Whether the surface goes straight on where it leaves the circle in
    /// sector `k`, turning up (`way` = 1) or down (-1), at most slightly
    /// bent outward.
    fn straight_on(&self, k: usize, way: i64) -> bool {
        /// Outward bend, in radians.
        const BENDS: [f64; 3] = [0.0, 0.14, 0.28];
        /// Part of the density where it leaves that counts as going on.
        const GOES_ON: f64 = 0.35;
        /// Farther than this from the circle, noise of a pipe is rare.
        const FIRST: usize = 2;
        let (radius, wide) = (self.radius, self.turn());
        let n = self.counts.len() as i64;
        let sector = |step: i64| (k as i64 + way * step).rem_euclid(n) as usize;
        // Points on the circle just before that place.
        let dense = (0..3).map(|i| self.on(sector(-i))).sum::<f64>() / 3.0;
        BENDS.iter().any(|bend| {
            // Distance of the line from the circle in a direction `turn` away
            // from where it leaves.
            let off = |turn: f64| radius * (bend.cos() / (turn + bend).cos() - 1.0);
            let (mut yes, mut no) = (0, 0);
            for step in 1..=n / 5 {
                let turn = step as f64 * wide;
                // Range of distances that the line has inside this sector.
                let (lo, hi) = (off(turn - wide / 2.0), off(turn + wide / 2.0));
                if turn + bend > 1.3 || hi > BEYOND - RING {
                    break;
                }
                let first = ((lo - RING) / RING).round().max(0.0) as usize;
                let last = (((hi + RING) / RING).round() as usize).min(RINGS - 1);
                if last < FIRST + 1 {
                    continue;
                }
                let rings = &self.counts[sector(step)][first.max(FIRST)..=last];
                let seen = f64::from(rings.iter().sum::<u32>());
                if seen > 2.0 && seen > GOES_ON * dense {
                    yes += 1;
                } else {
                    no += 1;
                }
            }
            // Another object may cross the line, but only in one place.
            yes >= 2 && no <= yes / 4
        })
    }

    /// Whether flat surfaces explain most of the visible arc. A flat surface
    /// that touches a circle follows it for a while, and then goes on where a
    /// pipe curves away.
    pub fn is_flat_sided(&self) -> bool {
        /// Arc that no corner or edge looks like, in degrees.
        const ROUND: f64 = 100.0;
        /// Flat and round are the same within this distance.
        const SAME: f64 = 0.006;
        let (n, wide) = (self.counts.len(), self.turn());
        let arc = self.arc();
        let explained = ((1.0 - SAME / self.radius).acos() / wide).round() as i64;
        let mut left = arc.clone();
        let mut flat = false;
        for k in (0..n).filter(|&k| arc[k]) {
            for way in [-1, 1] {
                if self.straight_on(k, way) {
                    flat = true;
                    for step in -explained..=explained {
                        left[(k as i64 + step).rem_euclid(n as i64) as usize] = false;
                    }
                }
            }
        }
        let left = left.iter().filter(|l| **l).count() as f64 * wide;
        flat && left.to_degrees() < ROUND
    }

    /// Whether this is a bump on a flat surface, which goes on at the same
    /// height on both sides.
    pub fn is_bump(&self) -> bool {
        /// Part of the density on the arc that counts as going on.
        const GOES_ON: f64 = 0.5;
        const STEP: f64 = 0.003;
        let (radius, wide) = (self.radius, self.turn());
        let n = self.counts.len();
        let arc = self.arc();
        let mut on: Vec<f64> = (0..n).filter(|&k| arc[k]).map(|k| self.on(k)).collect();
        on.sort_by(f64::total_cmp);
        let Some(dense) = on.get(on.len() / 2) else {
            return false;
        };
        // Points expected on each step along a line.
        let expected = dense / (radius * wide) * STEP;
        // The surface starts on the circle, `half` away from the middle.
        let goes_on = |middle: f64, half: f64, way: f64| {
            let (height, side) = (radius * half.cos(), radius * half.sin());
            let cells = (0..40).filter_map(|i| {
                let along = side + f64::from(i) * STEP;
                let ring = ((height.hypot(along) - radius) / RING).round() as usize;
                let turn = (middle + way * along.atan2(height)).rem_euclid(TAU);
                // The sector it is in, and the next one on the nearer side.
                let k = turn / wide;
                let next = if k.fract() < 0.5 { n - 1 } else { 1 };
                let k = (k as usize).min(n - 1);
                (ring >= 2 && ring + 1 < RINGS).then_some((k, (k + next) % n, ring))
            });
            let cells: Vec<(usize, usize, usize)> = cells.collect();
            let there = cells.iter().filter(|&&(k, l, r)| {
                let near = |k: usize| self.counts[k][(r - 1).max(2)..=r + 1].iter().sum::<u32>();
                f64::from(near(k) + near(l)) > GOES_ON * expected
            });
            cells.len() >= 6 && 8 * there.count() >= 7 * cells.len()
        };
        (0..n).any(|k| {
            let middle = (k as f64 + 0.5) * wide;
            arc[k]
                && (3..=17).any(|half| {
                    let half = (7.5 * f64::from(half)).to_radians();
                    goes_on(middle, half, 1.0) && goes_on(middle, half, -1.0)
                })
        })
    }

    /// Sectors with points on the circle.
    fn arc(&self) -> Vec<bool> {
        let on: Vec<f64> = (0..self.counts.len()).map(|k| self.on(k)).collect();
        let most = on.iter().copied().fold(0.0, f64::max);
        on.iter().map(|&n| n > 0.2 * most).collect()
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::rng::Rng;

    /// Profile of points around a circle in the origin.
    fn profile(radius: f64, points: impl Iterator<Item = [f64; 2]>) -> Profile {
        let mut p = Profile::new(radius);
        for [x, y] in points {
            let rho = x.hypot(y);
            let at = Place {
                t: 0.0,
                rho,
                cos: x / rho,
                sin: y / rho,
            };
            p.add(&at, rho - radius);
        }
        p
    }

    fn noise(rng: &mut Rng) -> f64 {
        0.003 * rng.normal()
    }

    #[test]
    fn corners_and_edges_are_flat_sided() {
        for radius in [0.03, 0.05, 0.12, 0.25] {
            let mut rng = Rng::new(3);
            // Two walls that touch the circle and go on for 30 cm.
            let walls = (0..40_000).map(|i| {
                let along = -radius + (radius + 0.3) * rng.unit();
                let off = -radius + noise(&mut rng);
                if i % 2 == 0 {
                    [along, off]
                } else {
                    [off, along]
                }
            });
            assert!(profile(radius, walls).is_flat_sided(), "{radius}");
        }
    }

    #[test]
    fn bumps_on_a_floor_are_not_pipes() {
        for (radius, height) in [(0.05, 0.02), (0.07, 0.04), (0.06, 0.0), (0.15, 0.1)] {
            let mut rng = Rng::new(5);
            let half = f64::acos(height / radius);
            let floor = (0..60_000).filter_map(|i| {
                let turn = half * (2.0 * rng.unit() - 1.0);
                let r = radius + noise(&mut rng);
                let x = 0.6 * rng.unit() - 0.3;
                if i % 3 == 0 {
                    return Some([r * turn.sin(), r * turn.cos()]);
                }
                (x.abs() > radius * half.sin()).then(|| [x, height + noise(&mut rng)])
            });
            assert!(profile(radius, floor).is_bump(), "{radius} {height}");
        }
    }

    #[test]
    fn a_pipe_may_touch_a_wall() {
        let mut rng = Rng::new(6);
        let radius = 0.13;
        let points = (0..60_000).map(|i| {
            if i % 3 == 0 {
                [radius + noise(&mut rng), 0.5 * rng.unit()]
            } else {
                let (s, c) = (std::f64::consts::PI * (1.2 * rng.unit() - 1.2)).sin_cos();
                let r = radius + noise(&mut rng);
                [r * c, r * s]
            }
        });
        let p = profile(radius, points);
        assert!(!p.is_flat_sided() && !p.is_bump());
    }

    #[test]
    fn pipes_are_not_even_close_to_other_things() {
        for radius in [0.028, 0.05, 0.12, 0.25] {
            let mut rng = Rng::new(4);
            let mut round = |x: f64, from: f64, to: f64| -> Vec<[f64; 2]> {
                (0..20_000)
                    .map(|_| {
                        let (s, c) = (from + (to - from) * rng.unit()).to_radians().sin_cos();
                        let r = radius + noise(&mut rng);
                        [x + r * c, r * s]
                    })
                    .collect()
            };
            let alone = round(0.0, -180.0, 0.0);
            let p = profile(radius, alone.into_iter());
            assert!(!p.is_flat_sided() && !p.is_bump(), "alone {radius}");
            // In a row of pipes that nearly touch, seen from below.
            let mut row = round(0.0, -165.0, -15.0);
            row.extend(round(2.0 * radius + 0.004, -165.0, -15.0));
            row.extend(round(-2.0 * radius - 0.004, -165.0, -15.0));
            let p = profile(radius, row.into_iter());
            assert!(!p.is_flat_sided() && !p.is_bump(), "row {radius}");
            // Strapped to a ceiling.
            let mut strapped = round(0.0, -170.0, -10.0);
            strapped.extend((0..40_000).filter_map(|_| {
                let x = 0.6 * rng.unit() - 0.3;
                (x.abs() > radius).then(|| [x, radius + noise(&mut rng)])
            }));
            let p = profile(radius, strapped.into_iter());
            assert!(!p.is_flat_sided() && !p.is_bump(), "strapped {radius}");
        }
    }
}
