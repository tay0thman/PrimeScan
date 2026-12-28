//! Fitting cylinders to points.

use crate::geom::{across, add, dot, length, mul, sub, unit, V3};

/// Directions around the axis are counted in this many sectors.
pub(crate) const SIDES: usize = 24;

/// An endless cylinder. Positions along it are measured from `origin`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Cylinder {
    pub origin: V3,
    pub axis: V3,
    pub radius: f64,
    side: V3,
    up: V3,
}

/// Where a point lies relative to a cylinder.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Place {
    /// Along the axis.
    pub t: f64,
    /// Distance from the axis.
    pub rho: f64,
    /// Direction from the axis, as cosine and sine.
    pub cos: f64,
    pub sin: f64,
}

impl Place {
    pub fn sector(&self) -> usize {
        let turn = self.sin.atan2(self.cos) / std::f64::consts::TAU;
        ((turn.rem_euclid(1.0) * SIDES as f64) as usize).min(SIDES - 1)
    }
}

impl Cylinder {
    pub fn new(origin: V3, axis: V3, radius: f64) -> Self {
        let axis = unit(axis);
        let (side, up) = across(axis);
        Self {
            origin,
            axis,
            radius,
            side,
            up,
        }
    }

    #[inline]
    pub fn place(&self, p: V3) -> Place {
        let d = sub(p, self.origin);
        let (x, y) = (dot(d, self.side), dot(d, self.up));
        let rho = x.hypot(y).max(1e-9);
        Place {
            t: dot(d, self.axis),
            rho,
            cos: x / rho,
            sin: y / rho,
        }
    }

    /// Direction away from the axis at a place.
    #[inline]
    pub fn outward(&self, at: &Place) -> V3 {
        add(mul(self.side, at.cos), mul(self.up, at.sin))
    }

    pub fn point(&self, t: f64) -> V3 {
        add(self.origin, mul(self.axis, t))
    }

    /// Distance of a point from the axis.
    pub fn off_axis(&self, p: V3) -> f64 {
        let d = sub(p, self.origin);
        length(sub(d, mul(self.axis, dot(d, self.axis))))
    }

    /// The same line with its origin next to `t`.
    pub fn moved_to(mut self, t: f64) -> Self {
        self.origin = self.point(t);
        self
    }

    /// Moved sideways by x and y, and turned by dx and dy per meter.
    pub fn shifted(&self, [x, y, dx, dy]: [f64; 4]) -> Self {
        let shift = |a: f64, b: f64| add(mul(self.side, a), mul(self.up, b));
        Self::new(
            add(self.origin, shift(x, y)),
            add(self.axis, shift(dx, dy)),
            self.radius,
        )
    }
}

/// Sums for a least-squares correction of a cylinder that is nearly right.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Correction {
    a: [[f64; 5]; 5],
    b: [f64; 5],
    weight: f64,
}

impl Correction {
    /// `off` is the distance of the point from the surface, outward positive.
    #[inline]
    pub fn add(&mut self, at: &Place, off: f64, weight: f64) {
        let row = [at.cos, at.sin, at.t * at.cos, at.t * at.sin, 1.0];
        for i in 0..5 {
            for j in i..5 {
                self.a[i][j] += weight * row[i] * row[j];
            }
            self.b[i] += weight * row[i] * off;
        }
        self.weight += weight;
    }

    /// `None` if the points do not determine a cylinder.
    pub fn apply(&self, c: &Cylinder) -> Option<Cylinder> {
        let [x, y, dx, dy, r] = self.solve()?;
        let mut new = c.shifted([x, y, dx, dy]);
        new.radius += r;
        (new.radius > 0.001).then_some(new)
    }

    /// Offsets x and y, their change per meter, and the change in radius.
    pub fn solve(&self) -> Option<[f64; 5]> {
        /// A short piece says little about the direction. This many meters of
        /// length are needed to change it freely.
        const LEVER_M: f64 = 0.02;
        let mut a = self.a;
        for i in 0..5 {
            for j in 0..i {
                a[i][j] = a[j][i];
            }
        }
        for i in [2, 3] {
            a[i][i] += self.weight * LEVER_M * LEVER_M;
        }
        for i in [0, 1, 4] {
            a[i][i] += self.weight * 1e-6;
        }
        solve(a, self.b).filter(|x| x.iter().all(|v| v.is_finite()))
    }
}

/// Solves `a x = b` by elimination.
pub(crate) fn solve<const N: usize>(mut a: [[f64; N]; N], mut b: [f64; N]) -> Option<[f64; N]> {
    for i in 0..N {
        let pivot = (i..N).max_by(|&p, &q| a[p][i].abs().total_cmp(&a[q][i].abs()))?;
        if a[pivot][i].abs() < 1e-14 {
            return None;
        }
        a.swap(i, pivot);
        b.swap(i, pivot);
        for k in i + 1..N {
            let f = a[k][i] / a[i][i];
            for j in i..N {
                a[k][j] -= f * a[i][j];
            }
            b[k] -= f * b[i];
        }
    }
    let mut x = [0.0; N];
    for i in (0..N).rev() {
        let known: f64 = (i + 1..N).map(|j| a[i][j] * x[j]).sum();
        x[i] = (b[i] - known) / a[i][i];
    }
    Some(x)
}

/// Weight that fades to nothing at `limit` (Tukey's biweight).
#[inline]
pub(crate) fn fade(off: f64, limit: f64) -> f64 {
    let x = off / limit;
    if x.abs() < 1.0 {
        (1.0 - x * x).powi(2)
    } else {
        0.0
    }
}

/// Longest unbroken arc in a set of sectors, in sectors. One missing sector
/// does not break it.
pub(crate) fn longest_arc(sectors: u32) -> u32 {
    let full = (1u32 << SIDES) - 1;
    let around = |s: u32, k: u32| ((s << k) | (s >> (SIDES as u32 - k))) & full;
    let filled = sectors | (around(sectors, 1) & around(sectors, SIDES as u32 - 1));
    if filled == full {
        return SIDES as u32;
    }
    let mut run = filled;
    let mut n = 0;
    while run != 0 {
        run &= around(run, 1);
        n += 1;
    }
    n
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::rng::Rng;

    #[test]
    fn a_nearly_right_cylinder_is_corrected() {
        let truth = Cylinder::new([1.0, 2.0, 3.0], [1.0, 0.02, -0.01], 0.05);
        let mut rng = Rng::new(5);
        // The lower half of 3 m of pipe, with scanner noise.
        let points: Vec<V3> = (0..4000)
            .map(|_| {
                let (s, c) = (-std::f64::consts::PI * rng.unit()).sin_cos();
                let at = Place {
                    t: rng.unit() * 3.0,
                    rho: 0.0,
                    cos: c,
                    sin: s,
                };
                let r = truth.radius + 0.0015 * rng.normal();
                add(truth.point(at.t), mul(truth.outward(&at), r))
            })
            .collect();
        let mut c = Cylinder::new([1.0, 2.004, 2.995], [1.0, 0.018, -0.012], 0.055);
        for _ in 0..4 {
            let mut sums = Correction::default();
            for p in &points {
                let at = c.place(*p);
                sums.add(&at, at.rho - c.radius, 1.0);
            }
            c = sums.apply(&c).unwrap();
        }
        assert!((c.radius - truth.radius).abs() < 0.0002, "{c:?}");
        for t in [0.0, 1.5, 3.0] {
            assert!(c.off_axis(truth.point(t)) < 0.0003, "{c:?}");
        }
    }

    #[test]
    fn arcs_go_around_the_start() {
        assert_eq!(longest_arc(0), 0);
        assert_eq!(longest_arc(0b111), 3);
        assert_eq!(longest_arc(0b1011), 4);
        assert_eq!(longest_arc((1 << 23) | 0b11), 3);
        assert_eq!(longest_arc((1 << 24) - 1), 24);
        assert_eq!(longest_arc(0b1001), 1);
    }
}
