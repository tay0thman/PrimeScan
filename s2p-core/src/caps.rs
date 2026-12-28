//! What widens at the top of a column: a cone, a thicker part of the slab, or
//! both.

use crate::elements::Slab;
use crate::error::Result;
use crate::faces::{dot2, left};
use crate::fit::Cache;
use crate::outline::meet;
use crate::route::dots;

/// The cone at the top of a round column.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Cone {
    /// Height where the shaft ends.
    pub base: f64,
    /// Radius at the top.
    pub radius: f64,
    pub points: u64,
}

/// Looks for a cone around a shaft, somewhere from `low` up to `high`.
pub(crate) fn cone(
    cache: &Cache,
    at: [f64; 2],
    shaft: f64,
    low: f64,
    high: f64,
) -> Result<Option<Cone>> {
    const REACH: f64 = 1.8;
    let (lo, hi) = (
        [at[0] - REACH, at[1] - REACH, low],
        [at[0] + REACH, at[1] + REACH, high],
    );
    let mut sloped: Vec<Sloped> = vec![];
    for d in dots(cache, lo, hi)? {
        let out = [d.p[0] - at[0], d.p[1] - at[1]];
        let r = out[0].hypot(out[1]);
        if r < 0.8 * shaft || r > REACH || d.n == [0.0; 3] {
            continue;
        }
        let e = out.map(|v| v / r);
        let n = [d.n[0], d.n[1]];
        let (away, beside) = (dot2(n, e), dot2(n, left(e)));
        let up = d.n[2] * away.signum();
        // Faces away from the column and down.
        if beside.abs() < 0.2 && away.abs() > 0.2 && up < -0.2 {
            let turn = out[1].atan2(out[0]).rem_euclid(std::f64::consts::TAU);
            sloped.push(Sloped {
                r,
                z: d.p[2],
                rise: -up / away.abs(),
                sector: (turn / std::f64::consts::TAU * 24.0) as u32 % 24,
            });
        }
    }
    Ok(fit_cone(&sloped, shaft, low, high))
}

/// A point on something that gets wider upward.
#[derive(Clone, Copy, Debug)]
struct Sloped {
    r: f64,
    z: f64,
    /// Growth of the radius with height, by its direction.
    rise: f64,
    sector: u32,
}

fn fit_cone(points: &[Sloped], shaft: f64, low: f64, high: f64) -> Option<Cone> {
    const LEAST: usize = 120;
    const BAND: f64 = 0.02;
    if points.len() < LEAST {
        return None;
    }
    // Each point with its slope gives the radius halfway up.
    let mid = (low + high) / 2.0;
    let mut votes = std::collections::HashMap::<[i32; 2], usize>::new();
    let cell = |p: &Sloped| {
        let at = p.r + (mid - p.z) * p.rise;
        [
            (at / 0.04).round() as i32,
            (p.rise.atan() / 0.08).round() as i32,
        ]
    };
    for p in points {
        *votes.entry(cell(p)).or_default() += 1;
    }
    let (best, _) = votes
        .into_iter()
        .max_by(|a, b| a.1.cmp(&b.1).then(b.0.cmp(&a.0)))?;
    let near = |p: &&Sloped| {
        let c = cell(p);
        (c[0] - best[0]).abs() <= 1 && (c[1] - best[1]).abs() <= 1
    };
    let mut own: Vec<Sloped> = points.iter().filter(near).copied().collect();
    let (mut a, mut b) = (0.0, 0.0);
    for _ in 0..4 {
        if own.len() < LEAST {
            return None;
        }
        // Radius over height.
        let n = own.len() as f64;
        let (r, z) = (
            own.iter().map(|p| p.r).sum::<f64>() / n,
            own.iter().map(|p| p.z).sum::<f64>() / n,
        );
        let spread: f64 = own.iter().map(|p| (p.z - z).powi(2)).sum();
        let both: f64 = own.iter().map(|p| (p.z - z) * (p.r - r)).sum();
        if spread < 1e-6 * n {
            return None;
        }
        b = both / spread;
        a = r - b * z;
        // Across the surface, not along the radius.
        let across = (1.0 + b * b).sqrt();
        own = (points.iter())
            .filter(|p| ((p.r - a - b * p.z) / across).abs() < BAND)
            .copied()
            .collect();
    }
    let sectors = own.iter().fold(0u32, |s, p| s | 1 << p.sector).count_ones();
    let (base, radius) = ((shaft - a) / b, a + b * high);
    let real = b > 0.15
        && sectors >= 7
        && base > low - 0.05
        && high - base > 0.08
        && radius < 2.5
        && radius > shaft + 0.04;
    real.then_some(Cone {
        base,
        radius,
        points: own.len() as u64,
    })
}

/// Moves the edges of a cap plate to where the scan shows them, and gives back
/// the corners that the coarse grid of the outline has cut off.
pub(crate) fn sharpen(cache: &Cache, slab: &mut Slab) -> Result<()> {
    const NEAR: f64 = 0.12;
    let (lo, hi) = slab.bounds();
    let (bottom, top) = (slab.top - slab.thickness, slab.top);
    let lo = [lo[0] - NEAR, lo[1] - NEAR, bottom - 0.02];
    let hi = [hi[0] + NEAR, hi[1] + NEAR, top - 0.01];
    let all = dots(cache, lo, hi)?;
    let upright: Vec<([f64; 2], [f64; 2])> = (all.iter())
        .filter(|d| d.p[2] > bottom + 0.01 && d.n != [0.0; 3] && d.n[2].abs() < 0.25)
        .map(|d| ([d.p[0], d.p[1]], [d.n[0], d.n[1]]))
        .collect();
    let under: Vec<[f64; 2]> = (all.iter())
        .filter(|d| (d.p[2] - bottom).abs() < 0.02 && d.n[2].abs() > 0.9)
        .map(|d| [d.p[0], d.p[1]])
        .collect();
    let n = slab.outline.len();
    let mut lines = vec![];
    // Whether its face was seen, and whether its place is known at all.
    let (mut seen, mut placed) = (vec![], vec![]);
    for i in 0..n {
        let (a, b) = (slab.outline[i], slab.outline[(i + 1) % n]);
        let d = [b[0] - a[0], b[1] - a[1]];
        let long = d[0].hypot(d[1]);
        let dir = d.map(|v| v / long.max(1e-9));
        let mut off: Vec<f64> = upright
            .iter()
            .filter_map(|(p, normal)| {
                let q = [p[0] - a[0], p[1] - a[1]];
                let (t, s) = (dot2(q, dir), dot2(q, left(dir)));
                let on = t > 0.0 && t < long && s.abs() < NEAR;
                (on && dot2(*normal, left(dir)).abs() > 0.9).then_some(s)
            })
            .collect();
        let mut at = a;
        seen.push(off.len() >= 12);
        let place = if off.len() >= 12 {
            let mid = off.len() / 2;
            let (_, s, _) = off.select_nth_unstable_by(mid, f64::total_cmp);
            Some(*s)
        } else {
            rim(&under, a, dir, long, NEAR)
        };
        if let Some(s) = place {
            at = [0, 1].map(|k| a[k] + left(dir)[k] * s);
        }
        placed.push(place.is_some());
        lines.push((at, dir));
    }
    let is_cut = |i: usize| {
        let (before, after) = ((i + n - 1) % n, (i + 1) % n);
        !seen[i]
            && placed[before]
            && placed[after]
            && dot2(lines[before].1, lines[after].1).abs() < 0.1
            && meet(&lines[before], &lines[after])
                .is_some_and(|c| reaches(&under, [slab.outline[i], c, slab.outline[after]]))
    };
    let kept: Vec<usize> = (0..n).filter(|i| !is_cut(*i)).collect();
    let m = kept.len();
    let corners: Option<Vec<[f64; 2]>> = (0..m)
        .map(|k| {
            let (before, i) = (kept[(k + m - 1) % m], kept[k]);
            let p = meet(&lines[before], &lines[i])?;
            let was = slab.outline[i];
            let is_new = (before + 1) % n != i;
            (is_new || (p[0] - was[0]).hypot(p[1] - was[1]) < 2.5 * NEAR).then_some(p)
        })
        .collect();
    if let Some(c) = corners {
        slab.outline = c;
    }
    Ok(())
}

/// How far inside of an edge the underside ends, if its points show that.
fn rim(under: &[[f64; 2]], a: [f64; 2], dir: [f64; 2], long: f64, near: f64) -> Option<f64> {
    const LEAST: usize = 100;
    let mut inside: Vec<f64> = (under.iter())
        .filter_map(|p| {
            let q = [p[0] - a[0], p[1] - a[1]];
            let (t, s) = (dot2(q, dir), dot2(q, left(dir)));
            (t > 0.1 * long && t < 0.9 * long && s.abs() < near).then_some(s)
        })
        .collect();
    if inside.len() < LEAST {
        return None;
    }
    // A few stray points can be farther out.
    let k = inside.len() / 50;
    let (_, s, _) = inside.select_nth_unstable_by(k, f64::total_cmp);
    // Else it goes on beyond the edge.
    (*s > 0.02 - near).then_some(*s)
}

/// Whether the underside goes into a cut corner. `corner` has the ends of the
/// cut and what it cuts off between them.
fn reaches(under: &[[f64; 2]], corner: [[f64; 2]; 3]) -> bool {
    const LONGEST: f64 = 0.6;
    /// Points of the thinned copy are about this far apart.
    const APART: f64 = 0.01;
    const LEAST: f64 = 0.15;
    let [a, c, b] = corner;
    let minus = |p: [f64; 2], q: [f64; 2]| [p[0] - q[0], p[1] - q[1]];
    let (u, v) = (minus(a, c), minus(b, c));
    let twice = u[0] * v[1] - u[1] * v[0];
    let long = minus(a, b);
    if twice.abs() < 1e-4 || long[0].hypot(long[1]) > LONGEST {
        return false;
    }
    // Only the outer half, since the edge of the grid is not exact.
    let inside = under.iter().filter(|p| {
        let q = minus(**p, c);
        let s = (q[0] * v[1] - q[1] * v[0]) / twice;
        let t = (u[0] * q[1] - u[1] * q[0]) / twice;
        s >= 0.0 && t >= 0.0 && s + t <= 0.7
    });
    let area = twice.abs() / 2.0 * 0.7 * 0.7;
    inside.count() as f64 * APART * APART > LEAST * area
}

/// The shape that most plates have, relative to their columns. `None` if fewer
/// than three agree.
pub(crate) fn common_shape(plates: &[([f64; 2], &Slab)]) -> Option<Vec<[f64; 2]>> {
    const AGREE: usize = 3;
    let shapes: Vec<Vec<[f64; 2]>> = plates.iter().map(|(at, s)| around(*at, s)).collect();
    let same = |a: &[[f64; 2]]| shapes.iter().filter_map(move |b| matched(a, b)).collect();
    let groups = shapes.iter().map(|a| -> Vec<Vec<[f64; 2]>> { same(a) });
    let best = groups
        .max_by_key(|g| g.len())
        .filter(|g| g.len() >= AGREE)?;
    let n = best.len() as f64;
    let mean = |k: usize| [0, 1].map(|i| best.iter().map(|s| s[k][i]).sum::<f64>() / n);
    Some((0..best.first()?.len()).map(mean).collect())
}

pub(crate) fn around(at: [f64; 2], s: &Slab) -> Vec<[f64; 2]> {
    let corners = s.outline.iter();
    corners.map(|p| [p[0] - at[0], p[1] - at[1]]).collect()
}

/// The corners of `b` in the order of those of `a`, if they are the same but
/// for a few centimeters.
pub(crate) fn matched(a: &[[f64; 2]], b: &[[f64; 2]]) -> Option<Vec<[f64; 2]>> {
    const CLOSE: f64 = 0.05;
    if a.len() != b.len() {
        return None;
    }
    let far = |p: &[f64; 2], q: &[f64; 2]| (p[0] - q[0]).hypot(p[1] - q[1]);
    let first = a.first()?;
    let from = b.iter().position(|q| far(first, q) < CLOSE)?;
    let turned: Vec<[f64; 2]> = b.iter().cycle().skip(from).take(b.len()).copied().collect();
    a.iter()
        .zip(&turned)
        .all(|(p, q)| far(p, q) < CLOSE)
        .then_some(turned)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn a_corner_is_given_back_where_the_underside_shows_it() {
        let mut under = vec![];
        for i in 0..40 {
            for k in 0..40 {
                under.push([f64::from(i) * 0.01, f64::from(k) * 0.01]);
            }
        }
        let cut = [[0.3, 0.0], [0.0, 0.0], [0.0, 0.3]];
        assert!(reaches(&under, cut));
        // Really cut, or not seen.
        under.retain(|p| p[0] + p[1] > 0.29);
        assert!(!reaches(&under, cut));
        assert!(!reaches(&[], cut));
    }

    #[test]
    fn an_edge_is_where_the_underside_ends() {
        let mut under = vec![];
        for i in 0..100 {
            for k in 0..40 {
                under.push([f64::from(i) * 0.01, f64::from(k) * 0.01 + 0.06]);
            }
        }
        under.push([0.5, 0.01]);
        let s = rim(&under, [0.0, 0.0], [1.0, 0.0], 1.0, 0.12).unwrap();
        assert!((s - 0.06).abs() < 0.011, "{s}");
        assert!(rim(&under, [0.0, 0.3], [1.0, 0.0], 1.0, 0.12).is_none());
        assert!(rim(&under[..80], [0.0, 0.0], [1.0, 0.0], 1.0, 0.12).is_none());
    }

    #[test]
    fn a_cone_starts_where_it_is_as_thin_as_the_shaft() {
        // 45 degrees, from 0.3 at 3.0 to 0.9 at 3.6. Half of it is seen.
        let mut points = vec![];
        for i in 0..60 {
            for sector in 0..12 {
                let z = 3.005 + f64::from(i) * 0.01;
                points.push(Sloped {
                    r: z - 2.7,
                    z,
                    rise: 1.0,
                    sector,
                });
            }
        }
        // Something else that is sloped.
        for i in 0..100 {
            points.push(Sloped {
                r: 1.2,
                z: 3.0 + f64::from(i) * 0.005,
                rise: 0.4,
                sector: 3,
            });
        }
        let c = fit_cone(&points, 0.3, 2.9, 3.6).unwrap();
        assert!((c.base - 3.0).abs() < 0.005, "{c:?}");
        assert!((c.radius - 0.9).abs() < 0.005, "{c:?}");
        assert!(fit_cone(&points[720..], 0.3, 2.9, 3.6).is_none());
    }
}
