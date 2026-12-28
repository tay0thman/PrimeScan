//! Curves between the ends of round runs, and how well the scan follows them.

use crate::cylinder::{fade, SIDES};
use crate::error::Result;
use crate::fit::Cache;
use crate::geom::{across, add, cross, dot, length, mul, sub, unit, V3};
use crate::thin::within;
use crate::tile::{TileKey, UNITS_PER_M};
use std::f64::consts::{PI, TAU};

/// A thinned point and the direction of its surface, zero if unknown.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Dot {
    pub p: V3,
    pub n: V3,
}

/// Thinned points in an upright box.
pub(crate) fn dots(cache: &Cache, lo: V3, hi: V3) -> Result<Vec<Dot>> {
    let (a, b) = (TileKey::at(lo), TileKey::at(hi));
    let mut out = vec![];
    for x in a.x..=b.x {
        for y in a.y..=b.y {
            for z in a.z..=b.z {
                let key = TileKey { x, y, z };
                let Some(records) = cache.get(key)? else {
                    continue;
                };
                let corner = key.corner();
                for r in within(&records, sub(lo, corner), sub(hi, corner)) {
                    let p = [0, 1, 2].map(|i| corner[i] + f64::from(r.pos[i]) / UNITS_PER_M);
                    if (0..3).all(|i| p[i] >= lo[i] && p[i] <= hi[i]) {
                        let n = r.normal().unwrap_or([0.0; 3]);
                        out.push(Dot { p, n });
                    }
                }
            }
        }
    }
    Ok(out)
}

/// A straight or evenly bent part of a route.
#[derive(Clone, Copy, Debug)]
enum Part {
    Line {
        from: V3,
        along: V3,
        long: f64,
    },
    Arc {
        center: V3,
        /// From the center to the start, and the direction there.
        out: V3,
        along: V3,
        radius: f64,
        turn: f64,
    },
}

/// Where a point lies relative to a route.
struct Beside {
    t: f64,
    rho: f64,
    /// Away from the route, and along it.
    out: V3,
    along: V3,
}

/// A bend between two straight parts.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Elbow {
    pub start: V3,
    pub corner: V3,
    pub end: V3,
}

/// The centerline between two ends, and the radius along it.
#[derive(Clone, Debug)]
pub(crate) struct Route {
    /// Each with the distance at which it starts.
    parts: Vec<(f64, Part)>,
    pub long: f64,
    radii: [f64; 2],
    pub elbows: Vec<Elbow>,
}

/// What the scan says about a route.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Support {
    /// Points on it, less those where it should be hollow.
    pub score: f64,
    /// Share of the length with points around it.
    pub covered: f64,
}

impl Route {
    /// Through `corners`, rounded with the given radius. `None` if the bends
    /// do not fit between them.
    pub fn through(corners: &[V3], bend: f64, radii: [f64; 2]) -> Option<Self> {
        const SLACK: f64 = 1e-6;
        let mut parts = vec![];
        let mut elbows = vec![];
        let mut at = *corners.first()?;
        let mut t = 0.0;
        for w in corners.windows(3) {
            let (u, v) = (unit(sub(w[1], w[0])), unit(sub(w[2], w[1])));
            let turn = dot(u, v).clamp(-1.0, 1.0).acos();
            if turn < 0.02 {
                continue;
            }
            let cut = bend * (turn / 2.0).tan();
            let start = sub(w[1], mul(u, cut));
            let end = add(w[1], mul(v, cut));
            let straight = dot(sub(start, at), u);
            if straight < -SLACK || cut > length(sub(w[2], w[1])) + SLACK || !cut.is_finite() {
                return None;
            }
            if straight > SLACK {
                parts.push((
                    t,
                    Part::Line {
                        from: at,
                        along: u,
                        long: straight,
                    },
                ));
                t += straight;
            }
            let inward = unit(sub(v, mul(u, dot(u, v))));
            parts.push((
                t,
                Part::Arc {
                    center: add(start, mul(inward, bend)),
                    out: mul(inward, -1.0),
                    along: u,
                    radius: bend,
                    turn,
                },
            ));
            elbows.push(Elbow {
                start,
                corner: w[1],
                end,
            });
            t += bend * turn;
            at = end;
        }
        let last = sub(*corners.last()?, at);
        let long = length(last);
        if long > SLACK {
            parts.push((
                t,
                Part::Line {
                    from: at,
                    along: unit(last),
                    long,
                },
            ));
            t += long;
        }
        (t > SLACK).then_some(Self {
            parts,
            long: t,
            radii,
            elbows,
        })
    }

    /// Distance along the route of the place next to a point on it.
    pub fn distance(&self, p: V3) -> f64 {
        // Points where two parts meet can miss both by a rounding error.
        let near = self.beside(p).filter(|b| b.rho < 1e-3).map(|b| b.t);
        near.unwrap_or_else(|| {
            let starts = self.parts.iter().map(|(t, part)| {
                let at = match *part {
                    Part::Line { from, .. } => from,
                    Part::Arc {
                        center,
                        out,
                        radius,
                        ..
                    } => add(center, mul(out, radius)),
                };
                (length(sub(at, p)), *t)
            });
            let best = starts.min_by(|a, b| a.0.total_cmp(&b.0));
            best.filter(|b| b.0 < 1e-3).map_or(self.long, |b| b.1)
        })
    }

    fn radius(&self, t: f64) -> f64 {
        let k = (t / self.long).clamp(0.0, 1.0);
        self.radii[0] * (1.0 - k) + self.radii[1] * k
    }

    fn beside(&self, p: V3) -> Option<Beside> {
        let mut best: Option<Beside> = None;
        for (t0, part) in &self.parts {
            let (t, q, along) = match *part {
                Part::Line { from, along, long } => {
                    let t = dot(sub(p, from), along);
                    if !(0.0..=long).contains(&t) {
                        continue;
                    }
                    (t, add(from, mul(along, t)), along)
                }
                Part::Arc {
                    center,
                    out,
                    along,
                    radius,
                    turn,
                } => {
                    let d = sub(p, center);
                    let (x, y) = (dot(d, out), dot(d, along));
                    let angle = y.atan2(x);
                    if !(0.0..=turn).contains(&angle) {
                        continue;
                    }
                    let (sin, cos) = angle.sin_cos();
                    let q = add(center, mul(add(mul(out, cos), mul(along, sin)), radius));
                    let along = sub(mul(along, cos), mul(out, sin));
                    (radius * angle, q, along)
                }
            };
            let away = sub(p, q);
            let rho = length(away);
            if best.as_ref().is_none_or(|b| rho < b.rho) {
                best = Some(Beside {
                    t: t0 + t,
                    rho,
                    out: mul(away, 1.0 / rho.max(1e-9)),
                    along,
                });
            }
        }
        best
    }

    /// Places along the route that count as one.
    fn step(&self) -> f64 {
        (0.4 * self.radii[0].max(self.radii[1])).clamp(0.02, 0.08)
    }

    /// Compares the route with the points around it. The second result tells
    /// for each step whether there are points around it.
    pub fn support(&self, dots: &[Dot]) -> (Support, Vec<bool>) {
        /// Cosine of the largest difference in direction.
        const COS: f64 = 0.85;
        #[derive(Clone, Copy, Default)]
        struct Step {
            sides: u32,
            on: u32,
            inside: u32,
        }
        let n = (self.long / self.step()).ceil().max(1.0) as usize;
        let mut steps = vec![Step::default(); n];
        let mut score = 0.0;
        for d in dots {
            let Some(b) = self.beside(d.p) else {
                continue;
            };
            let r = self.radius(b.t);
            let (low, high) = slack(r);
            let off = b.rho - r;
            if off > high {
                continue;
            }
            let i = ((b.t / self.long * n as f64) as usize).min(n - 1);
            if off < -low {
                if off < -2.0 * low {
                    steps[i].inside += 1;
                    score -= 1.0;
                }
                continue;
            }
            if d.n != [0.0; 3] && dot(d.n, b.out).abs() < COS {
                continue;
            }
            let (e1, e2) = across(b.along);
            let turn = dot(b.out, e2).atan2(dot(b.out, e1)) / TAU;
            let k = ((turn.rem_euclid(1.0) * SIDES as f64) as usize).min(SIDES - 1);
            steps[i].sides |= 1 << k;
            steps[i].on += 1;
            score += fade(off, if off < 0.0 { low } else { high });
        }
        let good: Vec<bool> = steps
            .iter()
            .map(|s| s.sides.count_ones() >= 3 && s.on >= 4 && 3 * s.inside <= s.on)
            .collect();
        let covered = good.iter().filter(|g| **g).count() as f64 / n as f64;
        let support = Support { score, covered };
        (support, good)
    }
}

/// How far inside and outside of the surface points still belong to it. Large
/// ducts have lumps; elbows of thin pipes are often thicker than the pipe.
fn slack(radius: f64) -> (f64, f64) {
    let even = (0.06 * radius).clamp(0.007, 0.018);
    let thick = if radius < 0.06 { 0.3 * radius } else { 0.0 };
    (even, even.max(thick))
}

/// A free end: where it is, and the direction in which it points away.
#[derive(Clone, Copy, Debug)]
pub(crate) struct End {
    pub at: V3,
    pub out: V3,
    pub radius: f64,
}

impl End {
    fn ahead(&self, t: f64) -> V3 {
        add(self.at, mul(self.out, t))
    }
}

/// Bends looked for, as multiples of the diameter. At half of it, the inside
/// of an elbow would shrink to a point.
const BENDS: [f64; 9] = [0.55, 0.75, 1.0, 1.25, 1.5, 2.0, 3.0, 4.5, 7.0];

/// Where two lines ahead of two ends come closest: the distances from the
/// ends, and between the lines.
pub(crate) fn meeting(a: &End, b: &End) -> Option<(f64, f64, f64)> {
    let c = cross(a.out, b.out);
    let c2 = dot(c, c);
    if c2 < 0.01 {
        return None;
    }
    let d = sub(b.at, a.at);
    let s = dot(cross(d, b.out), c) / c2;
    let t = dot(cross(d, a.out), c) / c2;
    Some((s, t, dot(d, c).abs() / c2.sqrt()))
}

/// How far a run may be cut back where a bend starts. Runs often reach a
/// little into the bend.
fn cut_back(radius: f64) -> f64 {
    0.05 + radius
}

/// The route with one bend that fits best.
pub(crate) fn one_bend(a: &End, b: &End, dots: &[Dot]) -> Option<(Route, Support)> {
    let (s, t, _) = meeting(a, b)?;
    let corner = mul(add(a.ahead(s), b.ahead(t)), 0.5);
    let back = cut_back(a.radius.max(b.radius));
    let radii = [a.radius, b.radius];
    let turn = PI - dot(a.out, b.out).clamp(-1.0, 1.0).acos();
    let routes = BENDS.iter().filter_map(|k| {
        let bend = k * 2.0 * a.radius.max(b.radius);
        let cut = bend * (turn / 2.0).tan();
        if cut > s + back || cut > t + back {
            return None;
        }
        // Every route covers the same stretch, or longer ones would win.
        let from = a.ahead(-back);
        let to = b.ahead(-back);
        let route = Route::through(&[from, corner, to], bend, radii)?;
        let support = route.support(dots).0;
        Some((route, support))
    });
    let best = routes.max_by(|x, y| x.1.score.total_cmp(&y.1.score))?;
    Some(best)
}

/// The route with two bends that fits best.
pub(crate) fn two_bends(a: &End, b: &End, dots: &[Dot]) -> Option<(Route, Support)> {
    /// Places tried along each line at first.
    const TRIES: usize = 9;
    let apart = sub(b.at, a.at);
    let radius = a.radius.max(b.radius);
    let back = cut_back(radius);
    let radii = [a.radius, b.radius];
    let (from, to) = (a.ahead(-back), b.ahead(-back));
    let reach = [dot(apart, a.out), -dot(apart, b.out)].map(|v| v.max(0.0) + back);
    let route = |s: f64, t: f64, k: f64| {
        let corners = [from, a.ahead(s), b.ahead(t), to];
        if s < 0.05 - back || t < 0.05 - back || length(sub(corners[2], corners[1])) < 0.02 {
            return None;
        }
        // No bend turns back.
        let middle = unit(sub(corners[2], corners[1]));
        if dot(middle, a.out) < 0.1 || dot(middle, b.out) > -0.1 {
            return None;
        }
        Route::through(&corners, k * 2.0 * radius, radii)
    };
    // Few points are enough to find the place.
    let some: Vec<Dot> = {
        let step = dots.len().div_ceil(2500).max(1);
        dots.iter().step_by(step).copied().collect()
    };
    let mut best: Option<(f64, [f64; 3])> = None;
    let attempt = |s: f64, t: f64, k: f64, best: &mut Option<(f64, [f64; 3])>| {
        if let Some(r) = route(s, t, k) {
            let score = r.support(&some).0.score;
            if best.is_none_or(|b| score > b.0) {
                *best = Some((score, [s, t, k]));
            }
        }
    };
    for i in 0..TRIES {
        for j in 0..TRIES {
            let place = |i: usize, reach: f64| -back + reach * (i as f64 + 0.5) / TRIES as f64;
            for k in [0.55, 1.0, 1.5] {
                attempt(
                    place(i, reach[0] + back),
                    place(j, reach[1] + back),
                    k,
                    &mut best,
                );
            }
        }
    }
    let mut step = reach[0].max(reach[1]) / TRIES as f64;
    while step > 0.004 {
        let (before, [s, t, k]) = best?;
        for (i, j) in [
            (1.0, 0.0),
            (-1.0, 0.0),
            (0.0, 1.0),
            (0.0, -1.0),
            (1.0, 1.0),
            (-1.0, -1.0),
            (1.0, -1.0),
            (-1.0, 1.0),
        ] {
            attempt(s + i * step, t + j * step, k, &mut best);
        }
        for f in [0.8, 1.25] {
            attempt(s, t, (k * f).clamp(BENDS[0], 7.0), &mut best);
        }
        if best.is_none_or(|b| b.0 <= before) {
            step /= 2.0;
        }
    }
    let (_, [s, t, k]) = best?;
    let route = route(s, t, k)?;
    let support = route.support(dots).0;
    Some((route, support))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::rng::Rng;

    /// Points on the underside of a route, as seen from below.
    fn scanned(route: &Route, radius: f64) -> Vec<Dot> {
        let mut rng = Rng::new(5);
        let mut out = vec![];
        for (_, part) in &route.parts {
            let long = match *part {
                Part::Line { long, .. } => long,
                Part::Arc { radius, turn, .. } => radius * turn,
            };
            for i in 0..(long / 0.01).ceil() as usize {
                let t = i as f64 * 0.01;
                let (q, along) = match *part {
                    Part::Line { from, along, .. } => (add(from, mul(along, t)), along),
                    Part::Arc {
                        center,
                        out,
                        along,
                        radius,
                        ..
                    } => {
                        let (sin, cos) = (t / radius).sin_cos();
                        let away = add(mul(out, cos), mul(along, sin));
                        (
                            add(center, mul(away, radius)),
                            sub(mul(along, cos), mul(out, sin)),
                        )
                    }
                };
                let (e1, e2) = across(along);
                for k in 0..(TAU * radius / 0.01) as usize {
                    let (sin, cos) = (k as f64 * 0.01 / radius).sin_cos();
                    let n = add(mul(e1, cos), mul(e2, sin));
                    if n[2] < 0.3 {
                        let noise = 0.002 * (rng.unit() - 0.5);
                        out.push(Dot {
                            p: add(q, mul(n, radius + noise)),
                            n,
                        });
                    }
                }
            }
        }
        out
    }

    #[test]
    fn elbows_are_found_with_their_bend() {
        for (radius, k) in [(0.2, 1.0), (0.05, 1.5), (0.15, 0.75)] {
            let bend = k * 2.0 * radius;
            let corners = [[-3.0, 0.0, 3.0], [0.0; 3], [0.0, 3.0, 3.0]];
            let corners = [corners[0], [0.0, 0.0, 3.0], corners[2]];
            let real = Route::through(&corners, bend, [radius; 2]).unwrap();
            let dots = scanned(&real, radius);
            let a = End {
                at: [-bend - 0.1, 0.0, 3.0],
                out: [1.0, 0.0, 0.0],
                radius,
            };
            let b = End {
                at: [0.0, bend + 0.05, 3.0],
                out: [0.0, -1.0, 0.0],
                radius,
            };
            let (route, support) = one_bend(&a, &b, &dots).unwrap();
            assert!(support.covered > 0.95, "{support:?}");
            let e = route.elbows[0];
            assert!(length(sub(e.start, real.elbows[0].start)) < 1e-6, "{e:?}");
            // The same without points: nothing speaks for it.
            assert_eq!(one_bend(&a, &b, &[]).unwrap().1.covered, 0.0);
        }
    }

    #[test]
    fn offsets_are_found() {
        let radius = 0.2;
        let corners = [
            [-3.0, 0.0, 3.0],
            [0.0, 0.0, 3.0],
            [0.7, 0.1, 3.35],
            [4.0, 0.1, 3.35],
        ];
        let real = Route::through(&corners, 0.4, [radius; 2]).unwrap();
        let dots = scanned(&real, radius);
        let a = End {
            at: [-0.4, 0.0, 3.0],
            out: [1.0, 0.0, 0.0],
            radius,
        };
        let b = End {
            at: [1.2, 0.1, 3.35],
            out: [-1.0, 0.0, 0.0],
            radius,
        };
        let (route, support) = two_bends(&a, &b, &dots).unwrap();
        assert!(support.covered > 0.95, "{support:?}");
        for (got, want) in route.elbows.iter().zip(&real.elbows) {
            assert!(length(sub(got.corner, want.corner)) < 0.05, "{got:?}");
        }
    }

    #[test]
    fn bends_that_do_not_fit_are_no_route() {
        let corners = [[0.0; 3], [1.0, 0.0, 0.0], [1.0, 1.0, 0.0]];
        assert!(Route::through(&corners, 0.9, [0.1; 2]).is_some());
        assert!(Route::through(&corners, 1.1, [0.1; 2]).is_none());
        let straight = Route::through(&corners[..2], 1.0, [0.1; 2]).unwrap();
        assert!((straight.long - 1.0).abs() < 1e-9 && straight.elbows.is_empty());
    }
}
