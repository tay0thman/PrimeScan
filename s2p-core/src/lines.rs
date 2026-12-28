//! Finds long thin things of any section in the points that are left: lights,
//! rails of cable trays, channels, rods and conduits.
//!
//! From a point, the direction with points all along it is followed for as
//! long as it goes on. What goes along with it on all of its length is its
//! section.

use crate::geom::{add, cross, dot, length, mul, sub, unit, V3};

/// Edge of the cells that points are sorted into.
const CELL: f64 = 0.05;
/// Points this close to a line are on it, at first.
const TUBE: f64 = 0.022;
/// Longest stretch without points.
const GAP: f64 = 0.1;
/// Steps along a line in which points are counted.
const STEP: f64 = 0.02;
/// Half the size of the largest section, for most things and for trays.
const WIDE: [f64; 2] = [0.2, 0.55];
/// Cells along the edges of a section.
const FINES: usize = 40;

/// A point that is on no element, and where its surface faces, or zero.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Loose {
    pub p: [f32; 3],
    pub n: [f32; 3],
}

/// A straight piece with the same section all along.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Strand {
    pub start: V3,
    pub end: V3,
    /// Size across: level, and up or along y for upright ones.
    pub size: [f64; 2],
    /// Share of the length with points.
    pub covered: f64,
    /// Points right next to it, as a share of its own.
    pub clutter: f64,
    pub points: usize,
}

impl Strand {
    pub fn length(&self) -> f64 {
        length(sub(self.end, self.start))
    }

    pub fn axis(&self) -> V3 {
        unit(sub(self.end, self.start))
    }
}

/// The two directions across a line in which its section is measured: level,
/// and up. For upright lines, about along x and y.
pub(crate) fn frame(axis: V3) -> (V3, V3) {
    let side = if axis[2].abs() > 0.9 {
        let x = [1.0, 0.0, 0.0];
        unit(sub(x, mul(axis, dot(x, axis))))
    } else {
        unit(cross([0.0, 0.0, 1.0], axis))
    };
    (side, cross(axis, side))
}

/// Loose points of a cube, sorted into cells.
pub(crate) struct Cloud {
    points: Vec<Loose>,
    first: Vec<u32>,
    cells: usize,
    used: Vec<bool>,
}

/// What was found from one point.
enum Found {
    Strand(Strand, Vec<u32>),
    /// Nothing, and these points need not be tried again.
    Nothing(Vec<u32>),
    /// Too wide to be seen whole.
    Wide(Vec<u32>),
}

/// A line with the part of it that has points.
#[derive(Clone, Copy)]
struct Track {
    p: V3,
    d: V3,
    from: f64,
    to: f64,
}

impl Cloud {
    /// Points from 0 to `size` in all directions.
    pub fn new(mut points: Vec<Loose>, size: f64) -> Self {
        let cells = (size / CELL).ceil() as usize + 1;
        let cell = |p: &Loose| {
            let [x, y, z] = p.p.map(|v| ((f64::from(v) / CELL) as usize).min(cells - 1));
            (x * cells + y) * cells + z
        };
        points.sort_by_cached_key(cell);
        let mut first = vec![0u32; cells * cells * cells + 1];
        for p in &points {
            first[cell(p) + 1] += 1;
        }
        for i in 1..first.len() {
            first[i] += first[i - 1];
        }
        let used = vec![false; points.len()];
        Self {
            points,
            first,
            cells,
            used,
        }
    }

    fn at(&self, i: u32) -> V3 {
        self.points[i as usize].p.map(f64::from)
    }

    fn in_cell(&self, c: [i64; 3]) -> std::ops::Range<u32> {
        let n = self.cells as i64;
        if c.iter().any(|v| *v < 0 || *v >= n) {
            return 0..0;
        }
        let k = ((c[0] * n + c[1]) * n + c[2]) as usize;
        self.first[k]..self.first[k + 1]
    }

    /// Free points in a cube around a place.
    fn around(&self, p: V3, reach: f64) -> Vec<u32> {
        let lo = p.map(|v| ((v - reach) / CELL).floor() as i64);
        let hi = p.map(|v| ((v + reach) / CELL).floor() as i64);
        let mut out = vec![];
        for x in lo[0]..=hi[0] {
            for y in lo[1]..=hi[1] {
                for z in lo[2]..=hi[2] {
                    out.extend(self.in_cell([x, y, z]).filter(|i| !self.used[*i as usize]));
                }
            }
        }
        out
    }

    /// Free points closer than `reach` to a line between two places on it,
    /// each with its place along the line and how far off it is.
    fn along(&self, t: &Track, from: f64, to: f64, reach: f64) -> Vec<(u32, f64, V3)> {
        // Slices of cells across the direction it mostly goes in.
        let main = (0..3).fold(0, |m, i| if t.d[i].abs() > t.d[m].abs() { i } else { m });
        let rest = [(main + 1) % 3, (main + 2) % 3];
        let slope = rest.map(|i| t.d[i] / t.d[main]);
        let wide = rest.map(|i| {
            // Half the section of the tube with a plane across `main`.
            reach
                * (1.0 + (t.d[i] / t.d[main]).powi(2))
                    .sqrt()
                    .min(1.0 / t.d[main].abs())
        });
        let ends = [from, to].map(|s| t.p[main] + t.d[main] * s);
        let cell = |v: f64| (v / CELL).floor() as i64;
        let last = self.cells as i64 - 1;
        let (lo, hi) = (ends[0].min(ends[1]) - reach, ends[0].max(ends[1]) + reach);
        let mut out = vec![];
        for a in cell(lo).max(0)..=cell(hi).min(last) {
            let mid = (a as f64 + 0.5) * CELL - t.p[main];
            let range = [0, 1].map(|k| {
                let c = t.p[rest[k]] + slope[k] * mid;
                let w = wide[k] + slope[k].abs() * CELL / 2.0;
                cell(c - w).max(0)..=cell(c + w).min(last)
            });
            for b in range[0].clone() {
                for c in range[1].clone() {
                    let mut at = [a; 3];
                    (at[rest[0]], at[rest[1]]) = (b, c);
                    for i in self.in_cell(at).filter(|i| !self.used[*i as usize]) {
                        let d = sub(self.at(i), t.p);
                        let s = dot(d, t.d);
                        let o = sub(d, mul(t.d, s));
                        if s >= from && s <= to && dot(o, o) < reach * reach {
                            out.push((i, s, o));
                        }
                    }
                }
            }
        }
        out
    }

    /// Leaves out the inner parts of flat surfaces: whatever it is, it is not
    /// thin.
    pub fn drop_surfaces(&mut self) {
        /// Ring in which the surface has to go on in all directions.
        const RING: [f64; 2] = [0.065, 0.105];
        let flat: Vec<u32> = (0..self.points.len() as u32)
            .filter(|&i| {
                let n = self.points[i as usize].n.map(f64::from);
                if n == [0.0; 3] {
                    return false;
                }
                let p = self.at(i);
                let (a, b) = crate::geom::across(n);
                let (mut sectors, mut on, mut off) = (0u8, 0, 0);
                for j in self.around(p, RING[1]) {
                    let d = sub(self.at(j), p);
                    let (x, y, z) = (dot(d, a), dot(d, b), dot(d, n).abs());
                    let r = x.hypot(y);
                    if r > RING[1] || z > 0.02 {
                        continue;
                    }
                    if z > 0.0055 {
                        off += 1;
                        continue;
                    }
                    on += 1;
                    if r > RING[0] {
                        let turn = (y.atan2(x) / std::f64::consts::TAU).rem_euclid(1.0);
                        sectors |= 1 << ((turn * 8.0) as u8).min(7);
                    }
                }
                sectors == 255 && on > 8 * off
            })
            .collect();
        for i in flat {
            self.used[i as usize] = true;
        }
    }

    /// All strands, long ones first, so that short ones do not cut them.
    pub fn strands(&mut self) -> Vec<Strand> {
        // Least length, and one of how many points is tried.
        const PASSES: [(f64, usize); 3] = [(1.0, 6), (0.4, 3), (0.12, 1)];
        let mut out = vec![];
        // How far a line through a point can go. It only gets shorter.
        let mut reach = vec![f32::INFINITY; self.points.len()];
        for (least, skip) in PASSES {
            let mut tried = self.used.clone();
            for i in 0..self.points.len() {
                // In no particular order, but always the same.
                let i = (i * 7919) % self.points.len().max(1);
                let short = f64::from(reach[i]) < 0.8 * least;
                if !i.is_multiple_of(skip) || short || tried[i] || self.used[i] {
                    continue;
                }
                let Some(track) = self.track(i as u32) else {
                    reach[i] = 0.0;
                    continue;
                };
                reach[i] = (track.to - track.from) as f32;
                if f64::from(reach[i]) < 0.8 * least {
                    continue;
                }
                let found = match self.section(track, least, WIDE[0]) {
                    // Only trays are that wide, and those are long.
                    Some(Found::Wide(own)) if least < 1.0 => Some(Found::Nothing(own)),
                    Some(Found::Wide(_)) => self.section(track, least, WIDE[1]),
                    other => other,
                };
                let own = match found {
                    Some(Found::Strand(s, own)) => {
                        out.push(s);
                        for i in own {
                            self.used[i as usize] = true;
                        }
                        continue;
                    }
                    Some(Found::Nothing(own) | Found::Wide(own)) => own,
                    None => vec![],
                };
                let on = self.along(&track, track.from, track.to, 0.015);
                for i in own.into_iter().chain(on.iter().map(|p| p.0)) {
                    tried[i as usize] = true;
                }
            }
        }
        out
    }

    fn track(&self, i: u32) -> Option<Track> {
        let p = self.at(i);
        self.follow(p, self.direction(p)?)
    }

    /// Direction in which most of the way has points on both sides.
    fn direction(&self, p: V3) -> Option<V3> {
        const FAR: f64 = 0.16;
        const TRIES: usize = 40;
        const HALF: usize = 8;
        let near: Vec<V3> = self
            .around(p, FAR)
            .into_iter()
            .map(|i| sub(self.at(i), p))
            .filter(|d| dot(*d, *d) < FAR * FAR)
            .collect();
        let ends: Vec<&V3> = near.iter().filter(|d| length(**d) > 0.7 * FAR).collect();
        let sample = near.len().div_ceil(300);
        let score = |d: V3| {
            let mut bins = 0u32;
            let mut off = 0.0;
            let mut n = 0.0f64;
            for q in near.iter().step_by(sample) {
                let t = dot(*q, d);
                let o = sub(*q, mul(d, t));
                let o2 = dot(o, o);
                if o2 < 0.015 * 0.015 {
                    let k = ((t / FAR + 1.0) * HALF as f64) as usize;
                    bins |= 1 << k.min(2 * HALF - 1);
                    off += o2;
                    n += 1.0;
                }
            }
            let sides = [bins & 0xff, bins >> 8].map(u32::count_ones);
            (bins.count_ones() as f64 - 3e4 * off / n.max(1.0), sides)
        };
        let best = ends
            .iter()
            .step_by(ends.len().div_ceil(TRIES).max(1))
            .map(|d| unit(**d))
            .map(|d| (score(d), d))
            .max_by(|a, b| a.0 .0.total_cmp(&b.0 .0))?;
        // At the end of a line, one side is enough.
        let [a, b] = best.0 .1;
        (a.max(b) >= 7 && a.min(b) >= 5 || a.max(b) == 8).then_some(best.1)
    }

    /// Follows a line for as long as there are points on it.
    fn follow(&self, p: V3, d: V3) -> Option<Track> {
        const MORE: f64 = 0.3;
        let mut t = Track {
            p,
            d,
            from: -0.16,
            to: 0.16,
        };
        for _ in 0..40 {
            let near = self.along(&t, t.from - MORE, t.to + MORE, TUBE);
            let start = t.from - MORE;
            let bins = ((t.to + MORE - start) / STEP).ceil() as usize;
            let mut seen = vec![false; bins];
            for (_, s, _) in &near {
                seen[(((s - start) / STEP) as usize).min(bins - 1)] = true;
            }
            let zero = ((-start) / STEP) as usize;
            let free = (GAP / STEP) as usize;
            let go = |mut steps: Box<dyn Iterator<Item = usize>>| {
                let (mut last, mut empty) = (zero, 0);
                for k in &mut steps {
                    if seen[k] {
                        (last, empty) = (k, 0);
                    } else {
                        empty += 1;
                        if empty > free {
                            break;
                        }
                    }
                }
                last
            };
            let hi = go(Box::new(zero.min(bins - 1)..bins));
            let lo = go(Box::new((0..zero.min(bins)).rev()));
            let (from, to) = (start + lo as f64 * STEP, start + (hi + 1) as f64 * STEP);
            let grown = (t.from - from).max(to - t.to);
            // Fit again to what is on it now.
            let on: Vec<(f64, V3)> = near
                .iter()
                .filter(|(_, s, _)| *s >= from && *s <= to)
                .map(|(_, s, o)| (*s, *o))
                .collect();
            let fit = fitted(&t, &on)?;
            // Turned away from where it began: a surface, or a bend.
            if dot(fit.d, d) < 0.95 {
                return None;
            }
            let moved = dot(sub(t.p, fit.p), fit.d);
            t = Track {
                from: from + moved,
                to: to + moved,
                ..fit
            };
            if grown < STEP / 2.0 {
                break;
            }
        }
        Some(t)
    }

    /// What goes along with a line, and how large it is across.
    fn section(&self, mut t: Track, least: f64, wide: f64) -> Option<Found> {
        let fine = 2.0 * wide / FINES as f64;
        for turn in 0..3 {
            let near = self.along(&t, t.from, t.to, wide * 1.3);
            let (side, up) = frame(t.d);
            let long = t.to - t.from;
            let step = 0.04f64.max(long / 127.0);
            let cell = |o: &V3| {
                let [x, y] = [dot(*o, side), dot(*o, up)].map(|v| (v + wide) / fine);
                let inside = |v: f64| v >= 1.0 && v < FINES as f64 - 1.0;
                (inside(x) && inside(y)).then_some(x as usize * FINES + y as usize)
            };
            let mut steps = vec![0u128; FINES * FINES];
            let mut on_line = 0u128;
            for (_, s, o) in &near {
                let bit = 1u128 << (((s - t.from) / step) as u32).min(127);
                if let Some(c) = cell(o) {
                    steps[c] |= bit;
                }
                if dot(*o, *o) < TUBE * TUBE {
                    on_line |= bit;
                }
            }
            let need = f64::from(on_line.count_ones());
            let lasting: Vec<bool> = (0..FINES * FINES)
                .map(|c| {
                    let (x, y) = (c / FINES, c % FINES);
                    if f64::from(steps[c].count_ones()) < 0.12 * need
                        || x == 0
                        || y == 0
                        || x == FINES - 1
                        || y == FINES - 1
                    {
                        return false;
                    }
                    let mut all = 0;
                    for x in x - 1..=x + 1 {
                        for y in y - 1..=y + 1 {
                            all |= steps[x * FINES + y];
                        }
                    }
                    f64::from(all.count_ones()) >= 0.55 * need
                })
                .collect();
            // Everything that hangs together around the line.
            let mut own = vec![false; FINES * FINES];
            let mut next: Vec<usize> = vec![];
            for (c, l) in lasting.iter().enumerate() {
                let at = [c / FINES, c % FINES].map(|v| (v as f64 + 0.5) * fine - wide);
                if *l && at[0].hypot(at[1]) < TUBE + fine / 2.0 {
                    own[c] = true;
                    next.push(c);
                }
            }
            while let Some(c) = next.pop() {
                let (x, y) = (c / FINES, c % FINES);
                for x in x.max(1) - 1..=(x + 1).min(FINES - 1) {
                    for y in y.max(1) - 1..=(y + 1).min(FINES - 1) {
                        let c = x * FINES + y;
                        if lasting[c] && !own[c] {
                            own[c] = true;
                            next.push(c);
                        }
                    }
                }
            }
            let mut mine = vec![];
            let mut beside = 0usize;
            for (i, s, o) in &near {
                match cell(o) {
                    Some(c) if own[c] => mine.push((*i, *s, *o)),
                    Some(c) => {
                        let (x, y) = (c / FINES, c % FINES);
                        let close = (x - 1..=x + 1)
                            .flat_map(|x| (y - 1..=y + 1).map(move |y| x * FINES + y))
                            .any(|c| own[c]);
                        beside += usize::from(close);
                    }
                    None => {}
                }
            }
            if mine.len() < 8 {
                return None;
            }
            let spread = |axis: V3| {
                let mut v: Vec<f64> = mine.iter().map(|(_, _, o)| dot(*o, axis)).collect();
                v.sort_by(f64::total_cmp);
                let at = |q: f64| v[((v.len() - 1) as f64 * q) as usize];
                (at(0.03), at(0.97))
            };
            let (x, y) = (spread(side), spread(up));
            let size = [x.1 - x.0, y.1 - y.0];
            let ids = || mine.iter().map(|m| m.0).collect();
            // Cut off at the edge.
            let edge = wide - 2.0 * fine;
            if x.0 < -edge || x.1 > edge || y.0 < -edge || y.1 > edge {
                return Some(Found::Wide(ids()));
            }
            // A line of its own through the middle of the section.
            let along = middles(&mine, t.from, t.to);
            let fit = fitted(&t, &along).unwrap_or(t);
            let moved = dot(sub(t.p, fit.p), fit.d);
            if turn < 2 {
                t = Track {
                    from: t.from + moved,
                    to: t.to + moved,
                    ..fit
                };
                continue;
            }
            // Where its points begin and end.
            let mut s: Vec<f64> = mine.iter().map(|m| m.1).collect();
            s.sort_by(f64::total_cmp);
            let (from, to) = longest(&s)?;
            let long = to - from;
            let middle = add(mul(side, (x.0 + x.1) / 2.0), mul(up, (y.0 + y.1) / 2.0));
            let bins = (long / STEP).ceil().max(1.0) as usize;
            let mut seen = vec![false; bins];
            for v in s.iter().filter(|v| (from..to).contains(*v)) {
                seen[(((v - from) / STEP) as usize).min(bins - 1)] = true;
            }
            let covered = seen.iter().filter(|s| **s).count() as f64 / bins as f64;
            if long < least || long < 2.5 * size[0].max(size[1]) || covered < 0.6 {
                return Some(Found::Nothing(ids()));
            }
            let at = |s: f64| add(add(t.p, middle), mul(t.d, s));
            let strand = Strand {
                start: at(from),
                end: at(to),
                size,
                covered,
                clutter: beside as f64 / mine.len() as f64,
                points: mine.len(),
            };
            // With what is right next to it, or that would be found again.
            let own = near.iter().filter(|(_, s, o)| {
                let [px, py] = [dot(*o, side), dot(*o, up)];
                let within = |v: f64, (a, b): (f64, f64)| v > a - 0.012 && v < b + 0.012;
                *s >= from - 0.02 && *s <= to + 0.02 && within(px, x) && within(py, y)
            });
            return Some(Found::Strand(strand, own.map(|m| m.0).collect()));
        }
        None
    }
}

/// The longest part without a gap in sorted places.
fn longest(s: &[f64]) -> Option<(f64, f64)> {
    let mut best: Option<(f64, f64)> = None;
    let mut from = *s.first()?;
    for (i, v) in s.iter().enumerate() {
        let next = s.get(i + 1);
        if next.is_none_or(|n| n - v > 1.5 * GAP) {
            if best.is_none_or(|(a, b)| v - from > b - a) {
                best = Some((from, *v));
            }
            from = next.copied().unwrap_or(0.0);
        }
    }
    best
}

/// Middle of the points in each step along a line, between their extremes.
fn middles(points: &[(u32, f64, V3)], from: f64, to: f64) -> Vec<(f64, V3)> {
    const LONG: f64 = 0.1;
    let n = ((to - from) / LONG).ceil().max(1.0) as usize;
    let mut sums = vec![([0.0; 3], 0.0, 0.0); n];
    for (_, s, o) in points {
        let k = (((s - from) / LONG).max(0.0) as usize).min(n - 1);
        let e = &mut sums[k];
        *e = (add(e.0, *o), e.1 + s, e.2 + 1.0);
    }
    let full = sums.into_iter().filter(|e| e.2 > 0.0);
    full.map(|(o, s, n)| (s / n, mul(o, 1.0 / n))).collect()
}

/// The line moved and turned to the places along it.
fn fitted(t: &Track, on: &[(f64, V3)]) -> Option<Track> {
    let n = on.len() as f64;
    if n < 2.0 {
        return None;
    }
    let s = on.iter().map(|p| p.0).sum::<f64>() / n;
    let o = mul(on.iter().fold([0.0; 3], |a, p| add(a, p.1)), 1.0 / n);
    let ss = on.iter().map(|p| (p.0 - s).powi(2)).sum::<f64>();
    if ss < 1e-6 {
        return None;
    }
    let so = on
        .iter()
        .fold([0.0; 3], |a, p| add(a, mul(sub(p.1, o), p.0 - s)));
    Some(Track {
        p: add(add(t.p, mul(t.d, s)), o),
        d: unit(add(t.d, mul(so, 1.0 / ss))),
        from: t.from,
        to: t.to,
    })
}
