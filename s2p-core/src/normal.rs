//! Surface directions from groups of nearby points.

type V3 = [f64; 3];

/// A plane fitted to points.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Plane {
    /// Unit length; the sign has no meaning yet.
    pub normal: V3,
    /// Typical distance of the points from the plane (root mean square).
    pub spread: f64,
}

/// Running sums over points, enough to fit a plane.
#[derive(Clone, Copy, Debug, Default)]
pub struct Sums {
    n: f64,
    s: V3,
    /// xx, xy, xz, yy, yz, zz
    m: [f64; 6],
}

impl Sums {
    #[inline]
    pub fn add(&mut self, p: V3) {
        let [x, y, z] = p;
        self.n += 1.0;
        for (s, v) in self.s.iter_mut().zip(p) {
            *s += v;
        }
        for (m, v) in self
            .m
            .iter_mut()
            .zip([x * x, x * y, x * z, y * y, y * z, z * z])
        {
            *m += v;
        }
    }

    /// `None` if the points lie on a line or in one spot.
    pub fn plane(&self) -> Option<Plane> {
        /// Below this, points form a line and any plane through it fits.
        const MIN_WIDTH_RATIO: f64 = 0.01;
        if self.n < 3.0 {
            return None;
        }
        let c = self.s.map(|v| v / self.n);
        let [xx, xy, xz, yy, yz, zz] = self.m.map(|v| v / self.n);
        let (values, vectors) = eigen([
            [xx - c[0] * c[0], xy - c[0] * c[1], xz - c[0] * c[2]],
            [xy - c[0] * c[1], yy - c[1] * c[1], yz - c[1] * c[2]],
            [xz - c[0] * c[2], yz - c[1] * c[2], zz - c[2] * c[2]],
        ]);
        let mut order = [0, 1, 2];
        order.sort_by(|&a, &b| values[a].total_cmp(&values[b]));
        let [least, middle, most] = order.map(|i| values[i]);
        if most <= 0.0 || middle < MIN_WIDTH_RATIO * most {
            return None;
        }
        Some(Plane {
            normal: [0, 1, 2].map(|row| vectors[row][order[0]]),
            spread: least.max(0.0).sqrt(),
        })
    }
}

/// Eigenvalues and eigenvectors (in columns) of a symmetric matrix, by Jacobi
/// rotations.
pub(crate) fn eigen(mut a: [V3; 3]) -> (V3, [V3; 3]) {
    let mut v = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
    let size = a[0][0] + a[1][1] + a[2][2];
    for _ in 0..12 {
        let off = a[0][1].abs() + a[0][2].abs() + a[1][2].abs();
        if off <= 1e-12 * size {
            break;
        }
        for (p, q) in [(0, 1), (0, 2), (1, 2)] {
            if a[p][q].abs() <= 1e-15 * size {
                continue;
            }
            let theta = (a[q][q] - a[p][p]) / (2.0 * a[p][q]);
            let t = theta.signum() / (theta.abs() + (theta * theta + 1.0).sqrt());
            let c = 1.0 / (t * t + 1.0).sqrt();
            let s = t * c;
            for row in &mut a {
                (row[p], row[q]) = (c * row[p] - s * row[q], s * row[p] + c * row[q]);
            }
            let (rp, rq) = (a[p], a[q]);
            for k in 0..3 {
                a[p][k] = c * rp[k] - s * rq[k];
                a[q][k] = s * rp[k] + c * rq[k];
            }
            for row in &mut v {
                (row[p], row[q]) = (c * row[p] - s * row[q], s * row[p] + c * row[q]);
            }
        }
    }
    ([a[0][0], a[1][1], a[2][2]], v)
}

const FULL: f64 = i16::MAX as f64;

/// Packs a direction of any length into 4 bytes, to about 0.003 degrees.
pub fn pack(d: V3) -> [i16; 2] {
    let sum = d[0].abs() + d[1].abs() + d[2].abs();
    if sum.is_nan() || sum <= 0.0 {
        return [0, 0];
    }
    let (x, y) = (d[0] / sum, d[1] / sum);
    // The lower half is folded over the upper one.
    let (x, y) = if d[2] < 0.0 {
        (
            (1.0 - y.abs()).copysign(d[0]),
            (1.0 - x.abs()).copysign(d[1]),
        )
    } else {
        (x, y)
    };
    [(x * FULL).round() as i16, (y * FULL).round() as i16]
}

/// Unit direction from its packed form.
pub fn unpack(p: [i16; 2]) -> V3 {
    let [x, y] = p.map(|v| f64::from(v) / FULL);
    let z = 1.0 - x.abs() - y.abs();
    let d = if z < 0.0 {
        [(1.0 - y.abs()).copysign(x), (1.0 - x.abs()).copysign(y), z]
    } else {
        [x, y, z]
    };
    let length = (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt();
    d.map(|v| v / length)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::rng::Rng;

    fn dot(a: V3, b: V3) -> f64 {
        a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
    }

    fn direction(rng: &mut Rng) -> V3 {
        loop {
            let d = [0; 3].map(|_| rng.unit() * 2.0 - 1.0);
            let l = dot(d, d).sqrt();
            if (0.1..=1.0).contains(&l) {
                return d.map(|v| v / l);
            }
        }
    }

    #[test]
    fn directions_survive_packing() {
        let mut rng = Rng::new(3);
        let axes = [
            [0.0, 0.0, 1.0],
            [0.0, 0.0, -1.0],
            [1.0, 0.0, 0.0],
            [0.0, -1.0, 0.0],
        ];
        let random = (0..10_000).map(|_| direction(&mut rng));
        for d in axes.into_iter().chain(random.collect::<Vec<_>>()) {
            let e = unpack(pack(d));
            assert!(dot(d, e) > 1.0 - 2e-9, "{d:?} {e:?}");
        }
        assert!(unpack(pack([0.0; 3])).iter().all(|v| v.is_finite()));
    }

    #[test]
    fn planes_are_found_in_any_direction() {
        let mut rng = Rng::new(4);
        for _ in 0..500 {
            let n = direction(&mut rng);
            let other = direction(&mut rng);
            let k = dot(n, other);
            let u = [0, 1, 2].map(|i| other[i] - k * n[i]);
            let l = dot(u, u).sqrt();
            if l < 0.1 {
                continue;
            }
            let u = u.map(|v| v / l);
            let w = [
                n[1] * u[2] - n[2] * u[1],
                n[2] * u[0] - n[0] * u[2],
                n[0] * u[1] - n[1] * u[0],
            ];
            let mut sums = Sums::default();
            for _ in 0..200 {
                let (a, b) = (rng.unit() * 0.05, rng.unit() * 0.05);
                let off = rng.normal() * 0.001;
                sums.add([0, 1, 2].map(|i| 3.0 + a * u[i] + b * w[i] + off * n[i]));
            }
            let p = sums.plane().unwrap();
            assert!(dot(p.normal, n).abs() > 0.999, "{n:?} {p:?}");
            assert!((0.0007..0.0013).contains(&p.spread), "{p:?}");
        }
    }

    #[test]
    fn a_line_or_a_spot_has_no_plane() {
        let mut line = Sums::default();
        let mut spot = Sums::default();
        for i in 0..20 {
            line.add([f64::from(i) * 0.01, 1.0, 2.0]);
            spot.add([1.0, 1.0, 1.0]);
        }
        assert_eq!(line.plane(), None);
        assert_eq!(spot.plane(), None);
        assert_eq!(Sums::default().plane(), None);
    }
}
