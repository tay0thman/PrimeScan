//! Connects round runs: straight joints, reducers, elbows, offsets and tees.
//!
//! Each free end is tried with the ends around it. A joint counts as seen when
//! the scan follows it. What only makes sense, but was not seen, is kept
//! apart, so that it can be marked as inferred.

use crate::curved::Curved;
use crate::elements::{Element, Section, Shape};
use crate::error::Result;
use crate::fit::Cache;
use crate::geom::{add, cross, dot, length, mul, sub, unit, V3};
use crate::inline::{unit_between, Unit};
use crate::items::ItemType;
use crate::route::{dots, meeting, one_bend, two_bends, Dot, Elbow, End, Route};
use crate::runs::Run;
use rayon::prelude::*;
use std::collections::HashMap;

/// Share of a joint with points around it that counts as seen.
const SEEN: f64 = 0.55;
/// Runs may miss each other by this much and a share of the diameter.
const MISS: [f64; 2] = [0.015, 0.05];

/// Thinner ducts have no boxes in their line.
const UNIT_OD: f64 = 0.18;

/// A run with its type.
#[derive(Clone, Debug)]
pub(crate) struct Round {
    pub run: Run,
    pub class: ItemType,
    pub sure: f64,
    /// Too short or too vague to be kept unless something connects to it.
    pub weak: bool,
}

/// What lies between two runs.
#[derive(Clone, Debug)]
pub(crate) enum Part {
    Elbow(Elbow),
    /// From one size to another.
    Taper {
        start: V3,
        end: V3,
        axis: V3,
        radii: [f64; 2],
    },
    /// One goes on as the other, at a slight angle.
    Seam,
    /// A box in the line of a duct.
    Unit(Unit),
    /// The end of the first run meets the side of the second one.
    Tee,
    /// Goes into a rectangular duct of the list, maybe with a transition.
    Into(usize, Option<Shape>),
}

#[derive(Clone, Debug)]
pub(crate) struct Fitting {
    /// Places of the runs in the list, main run last for tees.
    pub runs: [usize; 2],
    pub part: Part,
    /// Whether the scan shows it. If not, it is inferred.
    pub seen: bool,
}

/// All runs with their fittings.
#[derive(Clone, Debug, Default)]
pub(crate) struct Network {
    pub rounds: Vec<Round>,
    pub fittings: Vec<Fitting>,
}

/// Connects the ends of the runs. `rects` are the rectangular ducts.
pub(crate) fn connect(cache: &Cache, rounds: Vec<Round>, rects: &[Element]) -> Result<Network> {
    let mut rounds = split_at_mains(rounds);
    while join_straight(cache, &mut rounds)? {}
    let mut joints = bends(cache, &rounds, rects)?;
    let used: Vec<[bool; 2]> = {
        let mut used = vec![[false; 2]; rounds.len()];
        for j in &joints {
            for (r, e) in j.ends {
                used[r][e] = true;
            }
        }
        used
    };
    let tees = tees(cache, &rounds, &used, rects)?;
    drop_loose(&mut rounds, &mut joints);
    Ok(build(rounds, joints, tees))
}

/// A run and one of its ends: 0 is the start.
type Tip = (usize, usize);

fn end_of(run: &Run, end: usize) -> End {
    let axis = run.axis();
    let (at, out) = if end == 0 {
        (run.start, mul(axis, -1.0))
    } else {
        (run.end, axis)
    };
    End {
        at,
        out,
        radius: run.radius,
    }
}

impl Run {
    /// Moves an end along the run, or slightly beside it. `seen` tells whether
    /// a new stretch has points on it.
    fn move_end(&mut self, end: usize, to: V3, seen: bool) {
        let (axis, before) = (self.axis(), self.length());
        let more = if end == 0 {
            dot(sub(self.start, to), axis)
        } else {
            dot(sub(to, self.end), axis)
        };
        if end == 0 {
            self.start = to;
            for g in self.unseen.iter_mut().flatten() {
                *g += more;
            }
        } else {
            self.end = to;
        }
        let long = self.length();
        // Shorter ones are not worth a mark.
        if !seen && more > 0.2 {
            if end == 0 {
                self.unseen.insert(0, [0.0, more]);
            } else {
                self.unseen.push([before, long]);
            }
        }
        for g in self.unseen.iter_mut().flatten() {
            *g = g.clamp(0.0, long);
        }
        self.unseen.retain(|g| g[1] - g[0] > 1e-6);
        self.unseen.sort_by(|a, b| a[0].total_cmp(&b[0]));
    }

    /// The part between two distances from the start.
    fn part(&self, from: f64, to: f64) -> Self {
        let (axis, long) = (self.axis(), self.length());
        let clip = |v: f64| v.clamp(from, to) - from;
        // Shorter rests are not worth a mark.
        let unseen = self.unseen.iter().map(|g| g.map(clip));
        Self {
            start: add(self.start, mul(axis, from)),
            end: add(self.start, mul(axis, to)),
            points: (self.points as f64 * (to - from) / long) as u64,
            unseen: unseen.filter(|g| g[1] - g[0] > 0.1).collect(),
            ..self.clone()
        }
    }

    /// Where a line crosses this run: the distance along the line from `at`,
    /// along the run, and how far apart they are there.
    fn crossed(&self, at: V3, along: V3) -> Option<(f64, f64, f64)> {
        let axis = self.axis();
        let c = cross(along, axis);
        let c2 = dot(c, c);
        // Less than about 25 degrees is not a branch.
        if c2 < 0.18 {
            return None;
        }
        let d = sub(self.start, at);
        let s = dot(cross(d, axis), c) / c2;
        let t = dot(cross(d, along), c) / c2;
        Some((s, t, dot(d, c).abs() / c2.sqrt()))
    }
}

/// Branches on both sides of a thicker run look like one run through it.
fn split_at_mains(rounds: Vec<Round>) -> Vec<Round> {
    let mains: Vec<Run> = rounds.iter().map(|r| r.run.clone()).collect();
    let mut out = vec![];
    for r in rounds {
        let mut rest = vec![r.run.clone()];
        for m in &mains {
            if m.radius < 1.08 * r.run.radius {
                continue;
            }
            rest = rest.into_iter().flat_map(|p| split_at(p, m)).collect();
        }
        out.extend(rest.into_iter().map(|run| Round { run, ..r.clone() }));
    }
    out
}

fn split_at(run: Run, main: &Run) -> Vec<Run> {
    let long = run.length();
    let Some((s, t, off)) = main.crossed(run.start, run.axis()) else {
        return vec![run];
    };
    let hidden = |s: f64| {
        run.unseen
            .iter()
            .any(|g| s > g[0] - 0.02 && s < g[1] + 0.02)
    };
    let through = off < 0.5 * main.radius && t > 0.0 && t < main.length();
    if !through || s < 0.0 || s > long || (main.radius > 0.1 && !hidden(s)) {
        return vec![run];
    }
    let sides = [(0.0, s - main.radius), (s + main.radius, long)];
    sides
        .into_iter()
        .filter(|(a, b)| b - a > 0.1)
        .map(|(a, b)| run.part(a, b))
        .collect()
}

/// Pairs of ends that are close and point at each other.
fn pairs(rounds: &[Round]) -> Vec<(Tip, Tip)> {
    const CELL: f64 = 5.0;
    let tips: Vec<(Tip, End)> = rounds
        .iter()
        .enumerate()
        .flat_map(|(i, r)| [0, 1].map(|e| ((i, e), end_of(&r.run, e))))
        .collect();
    let cell = |p: V3| p.map(|v| (v / CELL).floor() as i32);
    let mut near: HashMap<[i32; 3], Vec<usize>> = HashMap::new();
    for (k, (_, e)) in tips.iter().enumerate() {
        near.entry(cell(e.at)).or_default().push(k);
    }
    let mut out: Vec<(Tip, Tip)> = (0..tips.len())
        .into_par_iter()
        .flat_map_iter(|k| {
            let ((i, _), a) = &tips[k];
            let [x, y, z] = cell(a.at);
            let around = (0..27).map(move |c| [x + c / 9 - 1, y + c / 3 % 3 - 1, z + c % 3 - 1]);
            let mut found = vec![];
            for l in around.filter_map(|c| near.get(&c)).flatten() {
                let ((j, _), b) = &tips[*l];
                if *l <= k || i == j {
                    continue;
                }
                let od = 2.0 * a.radius.max(b.radius);
                let d = sub(b.at, a.at);
                let ahead = -(0.1 + od);
                let faces = dot(d, a.out) > ahead && dot(d, b.out) < -ahead;
                let ratio = a.radius.min(b.radius) / a.radius.max(b.radius);
                if faces && ratio > 0.3 && length(d) < (1.2 + 7.0 * od).min(CELL) {
                    found.push((tips[k].0, tips[*l].0));
                }
            }
            found
        })
        .collect();
    out.sort_unstable();
    out
}

fn dots_around(cache: &Cache, places: &[V3], radius: f64) -> Result<Vec<Dot>> {
    let far = radius + 0.12;
    let edge = |pick: fn(f64, f64) -> f64, start: f64| {
        [0, 1, 2].map(|i| places.iter().map(|p| p[i]).fold(start, pick))
    };
    let lo = edge(f64::min, f64::INFINITY).map(|v| v - far);
    let hi = edge(f64::max, f64::NEG_INFINITY).map(|v| v + far);
    dots(cache, lo, hi)
}

/// Whether two ends lie on one line, and the distance between them.
fn in_line(a: &End, b: &End) -> Option<f64> {
    const COS: f64 = 0.9986;
    let d = sub(b.at, a.at);
    let gap = dot(d, a.out);
    let off = length(sub(d, mul(a.out, gap)));
    let od = 2.0 * a.radius.max(b.radius);
    let step = (a.radius - b.radius).abs();
    (dot(a.out, b.out) < -COS && off < MISS[0] + MISS[1] * od + step).then_some(gap)
}

fn same_size(a: &End, b: &End) -> bool {
    let most = a.radius.max(b.radius);
    (a.radius - b.radius).abs() < (0.06 * most).max(0.004)
}

/// Whether a thicker run crosses between two ends: then both are branches.
fn is_crossed(rounds: &[Round], pair: (Tip, Tip), a: &End, b: &End) -> bool {
    let d = sub(b.at, a.at);
    let long = length(d);
    if long < 1e-6 {
        return false;
    }
    let (along, r) = (mul(d, 1.0 / long), a.radius.max(b.radius));
    rounds.iter().enumerate().any(|(k, m)| {
        k != pair.0 .0
            && k != pair.1 .0
            && m.run.radius > 1.08 * r
            && m.run.crossed(a.at, along).is_some_and(|(s, t, off)| {
                let within = |v: f64, long: f64| v > -0.05 && v < long + 0.05;
                off < 0.6 * m.run.radius && within(s, long) && within(t, m.run.length())
            })
    })
}

/// Turns runs on one line into one. Returns whether there were any.
fn join_straight(cache: &Cache, rounds: &mut Vec<Round>) -> Result<bool> {
    /// Gaps up to this long are bridged without seeing anything there.
    const BLIND: f64 = 1.5;
    let found: Vec<(f64, Tip, Tip, bool)> = pairs(rounds)
        .into_par_iter()
        .map(|(p, q)| {
            let (a, b) = (end_of(&rounds[p.0].run, p.1), end_of(&rounds[q.0].run, q.1));
            let Some(gap) = in_line(&a, &b).filter(|g| *g > -0.3) else {
                return Ok(None);
            };
            if !same_size(&a, &b) || is_crossed(rounds, (p, q), &a, &b) {
                return Ok(None);
            }
            // The line from the far end of one to the far end of the other
            // has to run through both.
            let far = [(p, &rounds[p.0].run), (q, &rounds[q.0].run)].map(|(t, r)| {
                if t.1 == 0 {
                    r.end
                } else {
                    r.start
                }
            });
            let (axis, bow) = (unit(sub(far[1], far[0])), (0.06 * a.radius).max(0.012));
            let off = |e: V3| {
                let d = sub(e, far[0]);
                length(sub(d, mul(axis, dot(d, axis))))
            };
            if off(a.at) > bow || off(b.at) > bow {
                return Ok(None);
            }
            let seen = match Route::through(&[a.at, b.at], 1.0, [a.radius, b.radius]) {
                Some(route) if gap > 0.1 => {
                    let dots = dots_around(cache, &[a.at, b.at], a.radius.max(0.75))?;
                    let seen = route.support(&dots).0.covered >= SEEN;
                    let wide = gap > 0.25 && 2.0 * a.radius > UNIT_OD;
                    if !seen && wide && unit_between(&a, &b, &dots).is_some() {
                        return Ok(None);
                    }
                    seen
                }
                _ => true,
            };
            Ok((seen || gap < BLIND).then_some((gap, p, q, seen)))
        })
        .collect::<Result<Vec<_>>>()?
        .into_iter()
        .flatten()
        .collect();
    let mut found = found;
    found.sort_by(|a, b| (!a.3).cmp(&!b.3).then(a.0.total_cmp(&b.0)));
    let mut touched = vec![false; rounds.len()];
    let mut gone = vec![false; rounds.len()];
    for (_, p, q, seen) in found {
        if touched[p.0] || touched[q.0] {
            continue;
        }
        (touched[p.0], touched[q.0]) = (true, true);
        let (long, short) = if rounds[p.0].run.length() >= rounds[q.0].run.length() {
            (p, q)
        } else {
            (q, p)
        };
        let other = rounds[short.0].clone();
        gone[short.0] = true;
        merge(&mut rounds[long.0], long.1, &other, short.1, seen);
    }
    let any = gone.contains(&true);
    let mut k = 0;
    rounds.retain(|_| {
        k += 1;
        !gone[k - 1]
    });
    Ok(any)
}

/// Adds `other`, whose end `f` faces the end `e` of `r`.
fn merge(r: &mut Round, e: usize, other: &Round, f: usize, seen: bool) {
    let (a, b) = (&r.run, &other.run);
    let (la, lb) = (a.length(), b.length());
    let gap = dot(sub(end_of(b, f).at, end_of(a, e).at), end_of(a, e).out).max(0.0);
    // Stretches as distances from the far end of `r`.
    let mut unseen: Vec<[f64; 2]> = a
        .unseen
        .iter()
        .map(|g| if e == 1 { *g } else { [la - g[1], la - g[0]] })
        .collect();
    if !seen && gap > 0.2 {
        unseen.push([la, la + gap]);
    }
    unseen.extend(b.unseen.iter().map(|g| {
        let [s, t] = if f == 0 { *g } else { [lb - g[1], lb - g[0]] };
        [la + gap + s, la + gap + t]
    }));
    let start = if e == 1 { a.start } else { a.end };
    let end = if f == 0 { b.end } else { b.start };
    let share = |x: f64, y: f64| (x * la + y * lb) / (la + lb);
    let run = Run {
        start,
        end,
        radius: share(a.radius, b.radius),
        rms: share(a.rms, b.rms),
        shape: share(a.shape, b.shape),
        points: a.points + b.points,
        arc_deg: share(a.arc_deg, b.arc_deg),
        covered: share(a.covered, b.covered) * (la + lb) / (la + lb + gap),
        unseen,
    };
    r.run = run;
    // A weak piece says little about the type.
    if r.weak || (!other.weak && other.sure * lb > r.sure * la) {
        (r.class, r.sure) = (other.class, other.sure);
    }
    r.weak &= other.weak;
}

/// A connection of two ends.
#[derive(Clone, Debug)]
struct Joint {
    ends: [Tip; 2],
    kind: Kind,
    seen: bool,
    value: f64,
}

#[derive(Clone, Debug)]
enum Kind {
    /// Both go on to this point.
    Seam(V3),
    Taper,
    Unit(Unit),
    /// The elbows, and for each whether it is seen; then whether the stretch
    /// at either end and between them is.
    Bent(Vec<(Elbow, bool)>, [bool; 3]),
}

/// Bends that are common in buildings, in degrees.
const ANGLES: [f64; 6] = [22.5, 30.0, 45.0, 60.0, 75.0, 90.0];

/// Elbows, offsets, reducers and joints at a slight angle, each end once.
fn bends(cache: &Cache, rounds: &[Round], rects: &[Element]) -> Result<Vec<Joint>> {
    let mut found: Vec<Joint> = pairs(rounds)
        .into_par_iter()
        .map(|(p, q)| -> Result<Option<Joint>> {
            let (a, b) = (end_of(&rounds[p.0].run, p.1), end_of(&rounds[q.0].run, q.1));
            let sure = !rounds[p.0].weak && !rounds[q.0].weak;
            let found = if in_line(&a, &b).is_some() {
                if is_crossed(rounds, (p, q), &a, &b) {
                    return Ok(None);
                }
                straight(cache, &a, &b, rects)?
            } else if same_size(&a, &b) {
                bent(cache, &a, &b, sure)?
            } else {
                None
            };
            Ok(found.map(|(kind, seen, value)| Joint {
                ends: [p, q],
                kind,
                seen,
                value,
            }))
        })
        .collect::<Result<Vec<_>>>()?
        .into_iter()
        .flatten()
        .collect();
    // What is seen comes first. Vague pieces between two others often are
    // parts of a bend.
    let sure = |j: &Joint| j.ends.iter().all(|(r, _)| !rounds[*r].weak);
    found.sort_by(|a, b| {
        let key = |j: &Joint| (j.seen, sure(j), j.value);
        let ((s, c, v), (t, d, w)) = (key(a), key(b));
        (t, d)
            .cmp(&(s, c))
            .then(w.total_cmp(&v))
            .then(a.ends.cmp(&b.ends))
    });
    let mut used = vec![[false; 2]; rounds.len()];
    found.retain(|j| {
        let [(i, e), (k, f)] = j.ends;
        let free = !used[i][e] && !used[k][f];
        if free {
            (used[i][e], used[k][f]) = (true, true);
        }
        free
    });
    Ok(found)
}

type Found = Option<(Kind, bool, f64)>;

/// A reducer, or a joint of two runs that differ slightly in direction.
fn straight(cache: &Cache, a: &End, b: &End, rects: &[Element]) -> Result<Found> {
    let gap = dot(sub(b.at, a.at), a.out);
    let od = 2.0 * a.radius.max(b.radius);
    let same = same_size(a, b);
    if gap < -0.3 || gap > 4.0 {
        return Ok(None);
    }
    let covered = match Route::through(&[a.at, b.at], 1.0, [a.radius, b.radius]) {
        Some(route) if gap > 0.1 => {
            let dots = dots_around(cache, &[a.at, b.at], od / 2.0)?;
            route.support(&dots).0.covered
        }
        _ => 1.0,
    };
    let seen = covered >= SEEN;
    if gap > 0.25 && od > UNIT_OD && !seen {
        let dots = dots_around(cache, &[a.at, b.at], 0.75)?;
        let known = |u: &Unit| {
            let (s, e) = u.body.ends();
            (0..=8).any(|i| {
                let k = f64::from(i) / 8.0;
                let p = add(s, mul(sub(e, s), k));
                let inside = |d: &Element| near_box(p, &d.shape, u.body.reach());
                rects.iter().any(inside)
            })
        };
        // Not again if it was found as a duct of its own.
        if let Some(unit) = unit_between(a, b, &dots).filter(|u| !known(u)) {
            return Ok(Some((Kind::Unit(unit), true, 1.0 - 0.1 * gap / od)));
        }
    }
    let blind = if same { 1.0 } else { 0.3 + 1.5 * od };
    if !seen && gap > blind {
        return Ok(None);
    }
    let kind = if same {
        Kind::Seam(mul(add(a.at, b.at), 0.5))
    } else {
        Kind::Taper
    };
    Ok(Some((kind, seen, 1.0 - 0.1 * gap.max(0.0) / od)))
}

/// An elbow or an offset between two ends.
fn bent(cache: &Cache, a: &End, b: &End, sure: bool) -> Result<Found> {
    let od = a.radius + b.radius;
    let turn = 180.0 - dot(a.out, b.out).clamp(-1.0, 1.0).acos().to_degrees();
    if turn > 100.0 {
        return Ok(None);
    }
    let back = 0.05 + a.radius.max(b.radius);
    let far = 0.6 + 4.0 * od;
    let meets = meeting(a, b).filter(|(s, t, miss)| {
        *miss < MISS[0] + MISS[1] * od && s.min(*t) > -back && s.max(*t) < far
    });
    let corner = meets.map(|(s, _, _)| add(a.at, mul(a.out, s)));
    let places = [Some(a.at), Some(b.at), corner];
    let places: Vec<V3> = places.into_iter().flatten().collect();
    let dots = dots_around(cache, &places, od / 2.0 + back)?;

    // How much of the route between two distances is seen.
    let share = |route: &Route, good: &[bool], from: f64, to: f64| {
        let n = good.len();
        let step = |t: f64| ((t / route.long * n as f64) as usize).min(n - 1);
        let part = &good[step(from)..=step(to).max(step(from))];
        part.iter().filter(|g| **g).count() as f64 / part.len() as f64
    };
    let judge = |route: Route| {
        let good = route.support(&dots).1;
        let along = |e: &Elbow| {
            // Distance along the route to where the elbow starts and ends.
            let place = |p: V3| route.distance(p);
            (place(e.start), place(e.end))
        };
        let at: Vec<(f64, f64)> = route.elbows.iter().map(along).collect();
        let (first, last) = (at.first()?.0, at.last()?.1);
        let (from, to) = (first.min(back), last.max(route.long - back));
        let all = share(&route, &good, from, to);
        let elbows: Vec<(Elbow, bool)> = route
            .elbows
            .iter()
            .zip(&at)
            .map(|(e, (s, t))| (*e, share(&route, &good, *s, *t) >= 0.5))
            .collect();
        let between = at
            .windows(2)
            .all(|w| share(&route, &good, w[0].1, w[1].0) >= 0.5);
        let ends = [
            share(&route, &good, from.min(first), first) >= 0.5,
            between,
            share(&route, &good, last, to.max(last)) >= 0.5,
        ];
        let long = (to - from).max(0.0);
        Some((Kind::Bent(elbows, ends), all, all - 0.04 * long / od))
    };

    if let Some((s, t, _)) = meets {
        if turn < 6.0 {
            // Too little for an elbow: both just go on to the same place.
            let at = mul(add(add(a.at, mul(a.out, s)), add(b.at, mul(b.out, t))), 0.5);
            let short = s.max(t) < 0.3 + od;
            return Ok(short.then_some((Kind::Seam(at), true, 0.8)));
        }
        let best = one_bend(a, b, &dots).and_then(|(route, _)| judge(route));
        if let Some((kind, all, value)) = best {
            if all >= SEEN {
                return Ok(Some((kind, true, value)));
            }
            let common = ANGLES.iter().any(|v| (v - turn).abs() < 4.0);
            let short = s.max(t) < 0.2 + 2.2 * od && s.min(t) > -0.6 * od;
            let real = dots.is_empty() || all > 0.1 || s.max(t) < 0.1 + 1.5 * od;
            if sure && common && short && real {
                return Ok(Some((kind, false, value)));
            }
        }
    }
    let apart = length(sub(b.at, a.at));
    if turn < 100.0 && apart < 0.6 + 6.0 * od {
        let best = two_bends(a, b, &dots).and_then(|(route, _)| judge(route));
        if let Some((kind, all, value)) = best {
            // Nothing but the points speaks for it, so there have to be many.
            if all >= 0.75 {
                return Ok(Some((kind, true, value - 0.05)));
            }
        }
    }
    Ok(None)
}

/// An end that meets the side of something.
#[derive(Clone, Copy, Debug)]
struct Side {
    tip: Tip,
    main: Main,
    /// Where the branch ends.
    to: V3,
    seen: bool,
}

/// What a branch meets.
#[derive(Clone, Copy, Debug)]
enum Main {
    Run(usize),
    /// A rectangular duct, and the middle and section of its end if that is
    /// where the branch goes in.
    Duct(usize, Option<(V3, Section)>),
}

/// Whether one can branch off the other. What meets the side of a duct is a
/// duct too, unless it is as thin as a pipe.
fn may_branch(branch: &Round, main: &Round) -> bool {
    use ItemType::{Duct, Pipe};
    match (branch.class, main.class) {
        (Duct, Duct) | (Pipe, Pipe) => true,
        (Pipe, Duct) => branch.run.radius > 0.045 && branch.sure < 0.88,
        _ => false,
    }
}

fn tees(
    cache: &Cache,
    rounds: &[Round],
    used: &[[bool; 2]],
    rects: &[Element],
) -> Result<Vec<Side>> {
    let tips: Vec<Tip> = (0..rounds.len())
        .flat_map(|i| [(i, 0), (i, 1)])
        .filter(|(i, e)| !used[*i][*e] && !rounds[*i].weak)
        .collect();
    let sides: Vec<Option<Side>> = tips
        .into_par_iter()
        .map(|tip| {
            let round = &rounds[tip.0];
            let end = end_of(&round.run, tip.1);
            let od = 2.0 * end.radius;
            // From the end to the surface, less than nothing if inside.
            let mut best: Option<(f64, Side)> = None;
            for (k, m) in rounds.iter().enumerate() {
                let r = m.run.radius;
                if k == tip.0 || m.weak || !may_branch(round, m) || end.radius > 1.06 * r {
                    continue;
                }
                let Some((s, t, off)) = m.run.crossed(end.at, end.out) else {
                    continue;
                };
                let gap = s - r;
                let beside = t > -0.5 * od && t < m.run.length() + 0.5 * od;
                let most = if round.class == m.class {
                    0.6 + 1.5 * od
                } else {
                    0.15 + 0.5 * od
                };
                if !beside || off > 0.35 * r + 0.01 || gap < -2.0 * r - 0.1 || gap > most {
                    continue;
                }
                // Far enough in for its whole rim to be inside the main.
                let deep = (r * r - end.radius.min(r).powi(2)).max(0.0).sqrt();
                let side = Side {
                    tip,
                    main: Main::Run(k),
                    to: add(end.at, mul(end.out, s - deep)),
                    seen: true,
                };
                if best.as_ref().is_none_or(|b| gap < b.0) {
                    best = Some((gap, side));
                }
            }
            let duct = round.class == ItemType::Duct;
            if duct || (end.radius > 0.045 && round.sure < 0.88) {
                for (k, d) in rects.iter().enumerate() {
                    if let Some((gap, face)) = into_box(&end, &d.shape) {
                        let most = match face {
                            Some(_) => 1.0 + 1.5 * od,
                            None if duct => 0.6 + 1.5 * od,
                            None => 0.15 + 0.5 * od,
                        };
                        if gap < most && best.as_ref().is_none_or(|b| gap < b.0) {
                            let to = add(end.at, mul(end.out, gap));
                            let side = Side {
                                tip,
                                main: Main::Duct(k, face),
                                to,
                                seen: true,
                            };
                            best = Some((gap, side));
                        }
                    }
                }
            }
            let Some((gap, mut side)) = best else {
                return Ok(None);
            };
            if let Main::Duct(_, Some(_)) = side.main {
                if let Some(taper) = side.transition(&end) {
                    let (a, b) = taper.ends();
                    let dots = dots_around(cache, &[a, b], taper.reach())?;
                    side.seen = filled(&taper, &dots) >= SEEN;
                }
            } else if gap > 0.1 {
                let edge = add(end.at, mul(end.out, gap));
                let dots = dots_around(cache, &[end.at, edge], end.radius)?;
                let route = Route::through(&[end.at, edge], 1.0, [end.radius; 2]);
                side.seen = route.is_some_and(|r| r.support(&dots).0.covered >= SEEN);
            }
            // Boots are wider than the branch, so they do not count as seen.
            Ok((side.seen || gap < 0.15 + od).then_some(side))
        })
        .collect::<Result<_>>()?;
    Ok(sides.into_iter().flatten().collect())
}

impl Side {
    /// The piece from a round end to the end of a rectangular duct.
    fn transition(&self, tip: &End) -> Option<Shape> {
        let Main::Duct(_, Some((face, section))) = self.main else {
            return None;
        };
        let taper = Shape::Taper {
            start: tip.at,
            end: face,
            axis: tip.out,
            from: Section::Round { radius: tip.radius },
            to: section,
        };
        (dot(sub(face, tip.at), tip.out) > 0.03).then_some(taper)
    }
}

/// Share of the length of a transition that has points on its surface.
fn filled(shape: &Shape, dots: &[Dot]) -> f64 {
    const PARTS: usize = 8;
    /// Sheet metal goes over in planes and cones, not quite as drawn.
    const NEAR: f64 = 0.04;
    let Some(c) = Curved::new(shape) else {
        return 0.0;
    };
    let (a, b) = shape.ends();
    let run = sub(b, a);
    let mut on = [0u32; PARTS];
    for d in dots {
        if c.distance(d.p) < NEAR {
            let k = dot(sub(d.p, a), run) / dot(run, run);
            on[((k * PARTS as f64).max(0.0) as usize).min(PARTS - 1)] += 1;
        }
    }
    on.iter().filter(|n| **n >= 6).count() as f64 / PARTS as f64
}

/// Whether the centerline of a box passes a point within a distance.
fn near_box(p: V3, shape: &Shape, most: f64) -> bool {
    let (start, end) = shape.ends();
    let run = sub(end, start);
    let k = (dot(sub(p, start), run) / dot(run, run)).clamp(0.0, 1.0);
    length(sub(p, add(start, mul(run, k)))) < most
}

/// Distance from an end to the face of a box ahead of it. Also the middle and
/// the section of the box if it goes in at one of its ends.
fn into_box(end: &End, shape: &Shape) -> Option<(f64, Option<(V3, Section)>)> {
    let Shape::Box {
        start,
        end: far,
        width,
        height,
        up,
    } = *shape
    else {
        return None;
    };
    let run = sub(far, start);
    let (axis, long) = (unit(run), length(run));
    let side = unit(cross(up, axis));
    let up = cross(axis, side);
    let d = sub(end.at, start);
    // Per direction: position, change per meter, and the range of the box.
    let slabs = [
        (dot(d, axis), dot(end.out, axis), 0.0, long),
        (dot(d, side), dot(end.out, side), -width / 2.0, width / 2.0),
        (dot(d, up), dot(end.out, up), -height / 2.0, height / 2.0),
    ];
    let (mut from, mut to) = (f64::NEG_INFINITY, f64::INFINITY);
    for (p, v, lo, hi) in slabs {
        if v.abs() < 1e-9 {
            if p < lo || p > hi {
                return None;
            }
            continue;
        }
        let (a, b) = ((lo - p) / v, (hi - p) / v);
        from = from.max(a.min(b));
        to = to.min(a.max(b));
    }
    if from > to || from < -0.3 {
        return None;
    }
    let along = dot(end.out, axis);
    let face = if along > 0.0 { start } else { far };
    let d = sub(face, end.at);
    let off = length(sub(d, mul(end.out, dot(d, end.out))));
    let straight = along.abs() > 0.97 && off < 0.3 * width.min(height);
    let section = Section::Rect { width, height, up };
    Some((from, straight.then_some((face, section))))
}

/// Leaves out weak runs that nothing seen connects to a sure one.
fn drop_loose(rounds: &mut [Round], joints: &mut Vec<Joint>) {
    let mut kept: Vec<bool> = rounds.iter().map(|r| !r.weak).collect();
    loop {
        let before = kept.iter().filter(|k| **k).count();
        for j in joints.iter().filter(|j| j.seen) {
            let [(a, _), (b, _)] = j.ends;
            if kept[a] || kept[b] {
                (kept[a], kept[b]) = (true, true);
            }
        }
        if kept.iter().filter(|k| **k).count() == before {
            break;
        }
    }
    joints.retain(|j| j.ends.iter().all(|(r, _)| kept[*r]));
    for (r, k) in rounds.iter_mut().zip(kept) {
        // From here on, weak ones are those to leave out.
        r.weak = !k;
    }
}

/// One type for everything that is connected end to end.
fn agree(rounds: &mut [Round], joints: &[Joint]) {
    let mut group: Vec<usize> = (0..rounds.len()).collect();
    fn root(group: &[usize], mut i: usize) -> usize {
        while group[i] != i {
            i = group[i];
        }
        i
    }
    for j in joints.iter().filter(|j| j.seen) {
        let (a, b) = (root(&group, j.ends[0].0), root(&group, j.ends[1].0));
        group[a.max(b)] = a.min(b);
    }
    let mut votes: HashMap<usize, HashMap<ItemType, (f64, f64)>> = HashMap::new();
    for (i, r) in rounds.iter().enumerate() {
        let vote = votes.entry(root(&group, i)).or_default();
        let v = vote.entry(r.class).or_default();
        // Weak runs came without a type of their own.
        v.0 += r.run.length() * (r.sure - 0.4).max(0.0);
        v.1 = v.1.max(r.sure);
    }
    for (i, r) in rounds.iter_mut().enumerate() {
        let Some(vote) = votes.get(&root(&group, i)) else {
            continue;
        };
        let best = vote
            .iter()
            .max_by(|a, b| a.1 .0.total_cmp(&b.1 .0).then(b.0.cmp(a.0)));
        if let Some((class, (_, sure))) = best {
            if *class != r.class || r.sure < 0.4 {
                (r.class, r.sure) = (*class, sure.min(0.75));
            }
        }
    }
}

fn build(mut rounds: Vec<Round>, joints: Vec<Joint>, sides: Vec<Side>) -> Network {
    for s in sides.iter().filter(|s| s.seen) {
        let main = match s.main {
            Main::Run(m) => rounds[m].class,
            Main::Duct(..) => ItemType::Duct,
        };
        let r = &mut rounds[s.tip.0];
        if main == ItemType::Duct && r.class == ItemType::Pipe {
            (r.class, r.sure) = (ItemType::Duct, 0.9);
        }
    }
    agree(&mut rounds, &joints);
    let mut fittings = vec![];
    for j in joints {
        let [(a, e), (b, f)] = j.ends;
        match j.kind {
            Kind::Seam(at) => {
                rounds[a].run.move_end(e, at, j.seen);
                rounds[b].run.move_end(f, at, j.seen);
                fittings.push(Fitting {
                    runs: [a, b],
                    part: Part::Seam,
                    seen: j.seen,
                });
            }
            Kind::Taper => {
                let (p, q) = (end_of(&rounds[a].run, e), end_of(&rounds[b].run, f));
                let gap = dot(sub(q.at, p.at), p.out);
                // Ends that touch or overlap leave some room for it.
                let least = (2.0 * (p.radius - q.radius).abs()).max(0.05);
                let more = ((least - gap) / 2.0).max(0.0);
                let start = sub(p.at, mul(p.out, more));
                let end = sub(q.at, mul(q.out, more));
                rounds[a].run.move_end(e, start, true);
                rounds[b].run.move_end(f, end, true);
                fittings.push(Fitting {
                    runs: [a, b],
                    part: Part::Taper {
                        start,
                        end,
                        axis: p.out,
                        radii: [p.radius, q.radius],
                    },
                    seen: j.seen,
                });
            }
            Kind::Unit(unit) => fittings.push(Fitting {
                runs: [a, b],
                part: Part::Unit(unit),
                seen: true,
            }),
            Kind::Bent(elbows, seen) => {
                let (Some(first), Some(last)) = (elbows.first(), elbows.last()) else {
                    continue;
                };
                rounds[a].run.move_end(e, first.0.start, seen[0]);
                rounds[b].run.move_end(f, last.0.end, seen[2]);
                let mut before = a;
                for (k, (elbow, shown)) in elbows.iter().enumerate() {
                    let next = elbows.get(k + 1).map(|n| n.0.start);
                    let long = next.map_or(0.0, |n| length(sub(n, elbow.end)));
                    let mut after = b;
                    if let Some(n) = next.filter(|_| long > 0.02) {
                        let run = Run {
                            start: elbow.end,
                            end: n,
                            points: 0,
                            unseen: if seen[1] { vec![] } else { vec![[0.0, long]] },
                            ..rounds[a].run.clone()
                        };
                        after = rounds.len();
                        let new = Round {
                            run,
                            weak: false,
                            ..rounds[a].clone()
                        };
                        rounds.push(new);
                    }
                    fittings.push(Fitting {
                        runs: [before, after],
                        part: Part::Elbow(*elbow),
                        seen: *shown,
                    });
                    before = after;
                }
            }
        }
    }
    for s in sides {
        let (i, e) = s.tip;
        let taper = s.transition(&end_of(&rounds[i].run, e));
        if taper.is_none() {
            rounds[i].run.move_end(e, s.to, s.seen);
        }
        let (main, part) = match s.main {
            Main::Run(main) => (main, Part::Tee),
            Main::Duct(d, _) => (i, Part::Into(d, taper)),
        };
        fittings.push(Fitting {
            runs: [i, main],
            part,
            seen: s.seen,
        });
    }
    // Leave out what was too vague, and count the rest again. Runs that bends
    // have used up are gone too.
    let mut place = vec![usize::MAX; rounds.len()];
    let mut kept: Vec<Round> = vec![];
    for (i, r) in rounds.into_iter().enumerate() {
        if !r.weak && r.run.length() > 0.004 {
            place[i] = kept.len();
            kept.push(r);
        }
    }
    fittings.retain(|f| f.runs.iter().all(|r| place[*r] != usize::MAX));
    for f in &mut fittings {
        f.runs = f.runs.map(|r| place[r]);
    }
    Network {
        rounds: kept,
        fittings,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn round(start: V3, end: V3, radius: f64) -> Round {
        Round {
            run: Run {
                start,
                end,
                radius,
                rms: 0.001,
                shape: 0.0,
                points: 1000,
                arc_deg: 200.0,
                covered: 1.0,
                unseen: vec![],
            },
            class: ItemType::Duct,
            sure: 0.8,
            weak: false,
        }
    }

    #[test]
    fn branches_through_a_main_are_split() {
        let main = round([0.0, 0.0, 3.0], [10.0, 0.0, 3.0], 0.2);
        let mut both = round([4.0, -2.0, 3.0], [4.0, 2.0, 3.0], 0.1);
        both.run.unseen = vec![[1.75, 2.25]];
        let got = split_at_mains(vec![main.clone(), both.clone()]);
        assert_eq!(got.len(), 3);
        assert!((got[1].run.end[1] + 0.2).abs() < 1e-9);
        assert!((got[2].run.start[1] - 0.2).abs() < 1e-9);
        assert!(got[1..].iter().all(|r| r.run.unseen.is_empty()));
        // It passes below, or is thicker itself.
        both.run.start[2] = 2.5;
        both.run.end[2] = 2.5;
        assert_eq!(split_at_mains(vec![main, both]).len(), 2);
    }

    #[test]
    fn runs_on_a_line_become_one() {
        let mut a = round([0.0, 0.0, 3.0], [4.0, 0.0, 3.0], 0.1);
        a.run.unseen = vec![[1.0, 2.0]];
        let mut b = round([8.0, 0.0, 3.0], [5.0, 0.0, 3.0], 0.1);
        b.run.unseen = vec![[0.0, 0.5]];
        for (first, second, e, f) in [(&a, &b, 1, 1), (&b, &a, 1, 1)] {
            let mut r = first.clone();
            merge(&mut r, e, second, f, false);
            assert!((r.run.length() - 8.0).abs() < 1e-9);
            let from_zero = |r: &Run| -> Vec<[f64; 2]> {
                let mut u = r.unseen.clone();
                if r.start[0] > 1.0 {
                    u = u.iter().rev().map(|g| [8.0 - g[1], 8.0 - g[0]]).collect();
                }
                u
            };
            let got = from_zero(&r.run);
            let want = [[1.0, 2.0], [4.0, 5.0], [7.5, 8.0]];
            for (g, w) in got.iter().flatten().zip(want.iter().flatten()) {
                assert!((g - w).abs() < 1e-9, "{got:?}");
            }
            assert_eq!(got.len(), 3);
        }
    }

    #[test]
    fn ends_move_with_what_is_unseen() {
        let mut r = round([1.0, 0.0, 0.0], [3.0, 0.0, 0.0], 0.1).run;
        r.unseen = vec![[0.5, 1.0]];
        r.move_end(0, [0.0; 3], false);
        assert_eq!(r.unseen, [[0.0, 1.0], [1.5, 2.0]]);
        r.move_end(1, [1.8, 0.0, 0.0], true);
        let last = r.unseen[1];
        assert!((last[0] - 1.5).abs() < 1e-9 && (last[1] - 1.8).abs() < 1e-9);
    }

    #[test]
    fn an_end_finds_the_face_of_a_box() {
        let shape = Shape::Box {
            start: [0.0, 0.0, 3.0],
            end: [10.0, 0.0, 3.0],
            width: 1.0,
            height: 0.4,
            up: [0.0, 0.0, 1.0],
        };
        let at = |at: V3, out: V3| {
            let radius = 0.1;
            into_box(&End { at, out, radius }, &shape).map(|(gap, _)| gap)
        };
        let near = at([5.0, -0.9, 3.0], [0.0, 1.0, 0.0]);
        assert!(near.is_some_and(|d| (d - 0.4).abs() < 1e-9));
        assert!(at([5.0, -0.9, 3.5], [0.0, 1.0, 0.0]).is_none());
        assert!(at([5.0, -0.9, 3.0], [0.0, -1.0, 0.0]).is_none());
        let below = at([5.0, 0.2, 2.0], [0.0, 0.0, 1.0]);
        assert!(below.is_some_and(|d| (d - 0.8).abs() < 1e-9));
    }
}
