//! Joins pieces of pipe into straight runs, and measures those on all points.

use crate::cylinder::{fade, longest_arc, Correction, Cylinder, Place, SIDES};
use crate::geom::{add, dot, length, mul, sub, unit, V3};
use crate::measure::Probe;
use crate::profile::{Profile, BEYOND};
use crate::tile::PointRecord;
use crate::tubes::{Tube, SLICE};
use std::collections::HashMap;

/// Longest stretch without points that a run may bridge, as behind a duct.
const MAX_GAP: f64 = 1.5;
/// A straight run may leave the measured center by this much before it is
/// split, as where a pipe sags or bends slightly at a joint.
const MAX_BOW: f64 = 0.01;
/// How far a run may be continued beyond the pieces that were found.
const EXTRA: f64 = 4.0;
/// Points this far from the expected surface are used to measure it.
const REACH: f64 = 0.012;
/// Points this far outside are looked at.
const NEAR: f64 = BEYOND;
/// Largest distance of the average of a bin from the surface.
const ON: f64 = 0.005;
/// Points at least this far inside show that there is no pipe.
const INSIDE: f64 = 0.015;

/// Groups pieces that lie on one line and have the same size, also across
/// gaps, and returns one straight tube for each.
pub(crate) fn join(pieces: &[Tube]) -> Vec<Tube> {
    // Pieces are listed in every cell of 1 m they pass or point at.
    let mut cells: HashMap<[i32; 3], Vec<usize>> = HashMap::new();
    for (i, p) in pieces.iter().enumerate() {
        let (from, to) = (p.from - MAX_GAP / 2.0, p.to + MAX_GAP / 2.0);
        let n = ((to - from) / 0.5).ceil() as usize;
        let mut last = None;
        for k in 0..=n {
            let t = from + (to - from) * k as f64 / n as f64;
            let cell = p.line.point(t).map(|v| v.floor() as i32);
            if last != Some(cell) {
                cells.entry(cell).or_default().push(i);
                last = Some(cell);
            }
        }
    }
    let mut group: Vec<usize> = (0..pieces.len()).collect();
    fn root(group: &mut [usize], mut i: usize) -> usize {
        while group[i] != i {
            group[i] = group[group[i]];
            i = group[i];
        }
        i
    }
    for (i, p) in pieces.iter().enumerate() {
        let n = ((p.length() + MAX_GAP) / 0.5).ceil() as usize;
        for k in 0..=n {
            let t = p.from - MAX_GAP / 2.0 + (p.length() + MAX_GAP) * k as f64 / n as f64;
            let [x, y, z] = p.line.point(t).map(|v| v.floor() as i32);
            for c in 0..27 {
                let cell = [x + c / 9 - 1, y + c / 3 % 3 - 1, z + c % 3 - 1];
                for &j in cells.get(&cell).map_or(&[][..], |v| v) {
                    if j <= i {
                        continue;
                    }
                    let (a, b) = (root(&mut group, i), root(&mut group, j));
                    if a != b && same_pipe(p, &pieces[j]) {
                        group[a.max(b)] = a.min(b);
                    }
                }
            }
        }
    }
    let mut groups: HashMap<usize, Vec<Tube>> = HashMap::new();
    for (i, p) in pieces.iter().enumerate() {
        groups.entry(root(&mut group, i)).or_default().push(*p);
    }
    let mut order: Vec<usize> = groups.keys().copied().collect();
    order.sort_unstable();
    let mut runs = vec![];
    for g in order {
        if let Some(members) = groups.remove(&g) {
            straighten(members, &mut runs);
        }
    }
    runs
}

fn same_pipe(a: &Tube, b: &Tube) -> bool {
    let (long, short) = if a.length() >= b.length() {
        (a, b)
    } else {
        (b, a)
    };
    let radius = long.line.radius.max(short.line.radius);
    if (long.line.radius - short.line.radius).abs() > (0.05 * radius).max(0.003) {
        return false;
    }
    // Short pieces do not know their direction well.
    let angle = 0.015 + 0.006 / short.length().max(0.1);
    if dot(long.line.axis, short.line.axis).abs() < angle.cos() {
        return false;
    }
    let ends = short.ends().map(|p| long.line.place(p).t);
    let (lo, hi) = (ends[0].min(ends[1]), ends[0].max(ends[1]));
    let gap = (lo - long.to).max(long.from - hi).max(0.0);
    if gap > MAX_GAP || gap > 2.0 * short.length() {
        return false;
    }
    // Compare them where they meet. Farther away, a sag would look like an
    // offset.
    let (a, b) = (lo.max(long.from), hi.min(long.to));
    let meet = long.line.point((a + b) / 2.0);
    let there = short.line.place(meet).t;
    long.line.off_axis(short.line.point(there)) < 0.008 + 0.004 * gap
}

/// One straight tube for the pieces, or several if they follow a bend.
fn straighten(mut pieces: Vec<Tube>, out: &mut Vec<Tube>) {
    let Some(&longest) = pieces
        .iter()
        .max_by(|a, b| a.length().total_cmp(&b.length()))
    else {
        return;
    };
    let ends = |p: &Tube| p.ends().map(|e| longest.line.place(e).t);
    let middle = |p: &Tube| ends(p).iter().sum::<f64>();
    pieces.sort_by(|a, b| middle(a).total_cmp(&middle(b)));
    let (line, bow) = through(&pieces, &longest.line);
    // Pieces found on their own can be a little off, so be patient here. The
    // measured run is checked again.
    if bow <= 2.0 * MAX_BOW || pieces.len() == 1 {
        let t = pieces
            .iter()
            .flat_map(|p| p.ends())
            .map(|e| line.place(e).t);
        let (from, to) = t.fold((f64::INFINITY, f64::NEG_INFINITY), |(a, b), t| {
            (a.min(t), b.max(t))
        });
        out.push(Tube { line, from, to });
        return;
    }
    let cost = |k: &usize| {
        let (a, b) = pieces.split_at(*k);
        through(a, &longest.line).1.max(through(b, &longest.line).1)
    };
    let k = (1..pieces.len())
        .min_by(|a, b| cost(a).total_cmp(&cost(b)))
        .unwrap_or(1);
    let rest = pieces.split_off(k);
    straighten(pieces, out);
    straighten(rest, out);
}

/// The line through the ends of the pieces, and the largest distance to it.
fn through(pieces: &[Tube], start: &Cylinder) -> (Cylinder, f64) {
    let total: f64 = pieces.iter().map(Tube::length).sum();
    let radius = pieces
        .iter()
        .map(|p| p.line.radius * p.length())
        .sum::<f64>()
        / total;
    let mut line = *start;
    for _ in 0..2 {
        // Lines through x(t) and y(t), each end weighted by its piece.
        let ends = pieces
            .iter()
            .flat_map(|p| p.ends().map(|e| (e, p.length())));
        let at: Vec<(Place, f64)> = ends.map(|(e, w)| (line.place(e), w)).collect();
        let sum = |f: &dyn Fn(&Place) -> f64| {
            at.iter().map(|(p, w)| f(p) * w).sum::<f64>() / (2.0 * total)
        };
        let t = sum(&|p| p.t);
        let tt = sum(&|p| (p.t - t).powi(2)).max(1e-9);
        let fit = |f: &dyn Fn(&Place) -> f64| {
            let mean = sum(f);
            (mean, sum(&|p| (p.t - t) * f(p)) / tt)
        };
        let (x, dx) = fit(&|p| p.rho * p.cos);
        let (y, dy) = fit(&|p| p.rho * p.sin);
        line = line.moved_to(t).shifted([x, y, dx, dy]);
    }
    line.radius = radius;
    let ends = pieces.iter().flat_map(Tube::ends);
    (line, ends.map(|e| line.off_axis(e)).fold(0.0, f64::max))
}

/// Points of one sector of one slice.
#[derive(Clone, Copy, Debug, Default)]
struct Bin {
    count: u32,
    /// Sum of the distances from the expected surface, and of their squares.
    /// Whole numbers, so that the order of the points does not matter.
    off: i32,
    off2: u64,
}

impl Bin {
    /// Distances are counted in steps of 0.01 mm.
    const UNIT: f64 = 0.000_01;

    fn add(&mut self, off: f64) {
        let steps = (off / Self::UNIT).round() as i32;
        self.count += 1;
        self.off += steps;
        self.off2 += u64::from(steps.unsigned_abs()).pow(2);
    }

    fn sum(&self) -> f64 {
        f64::from(self.off) * Self::UNIT
    }

    fn mean(&self) -> f64 {
        self.sum() / f64::from(self.count)
    }

    fn squares(&self) -> f64 {
        self.off2 as f64 * Self::UNIT * Self::UNIT
    }
}

/// A run with everything the full scan says about its surface.
#[derive(Clone, Debug)]
pub(crate) struct Measured {
    pub tube: Tube,
    first: f64,
    /// Slices that were found, without those before and after.
    core: [usize; 2],
    bins: Vec<[Bin; SIDES]>,
    inside: Vec<u32>,
    /// One for every `PART` slices of the core.
    around: Vec<Profile>,
}

/// Slices that are checked together for flat surfaces: 1 m.
const PART: usize = 20;

/// A measured straight run, in the coordinates of the tiles.
#[derive(Clone, Debug)]
pub(crate) struct Run {
    pub start: V3,
    pub end: V3,
    pub radius: f64,
    pub rms: f64,
    /// Typical distance of the averages of the sides from a circle.
    pub shape: f64,
    pub points: u64,
    pub arc_deg: f64,
    /// Share of the length with points on it.
    pub covered: f64,
    pub unseen: Vec<[f64; 2]>,
}

impl Run {
    pub fn length(&self) -> f64 {
        length(sub(self.end, self.start))
    }

    pub fn axis(&self) -> V3 {
        unit(sub(self.end, self.start))
    }

    /// Removes the end that lies in another run on nearly the same line.
    pub fn cut_off(&mut self, other: &Self) {
        const SAME: f64 = 0.998;
        let (axis, long) = (self.axis(), self.length());
        if dot(axis, other.axis()).abs() < SAME {
            return;
        }
        let place = |p: V3| dot(sub(p, self.start), axis);
        let ends = [place(other.start), place(other.end)];
        let (lo, hi) = (ends[0].min(ends[1]), ends[0].max(ends[1]));
        let (a, b) = (lo.max(0.0), hi.min(long));
        if b <= a {
            return;
        }
        // Distance between the lines in the middle of the overlap.
        let p = add(self.start, mul(axis, (a + b) / 2.0));
        let d = sub(p, other.start);
        let off = sub(d, mul(other.axis(), dot(d, other.axis())));
        if length(off) > self.radius.max(other.radius) {
            return;
        }
        let [from, to] = match (lo <= 0.0, hi >= long) {
            (true, false) => [hi, long],
            (false, true) => [0.0, lo],
            // All of it, or a part in the middle.
            _ => return,
        };
        let start = self.start;
        self.start = add(start, mul(axis, from));
        self.end = add(start, mul(axis, to));
        self.points = (self.points as f64 * (to - from) / long) as u64;
        let clip = |v: f64| v.clamp(from, to) - from;
        let unseen = self.unseen.iter().map(|g| g.map(clip));
        self.unseen = unseen.filter(|g| g[1] > g[0]).collect();
    }
}

impl Measured {
    pub fn new(tube: Tube) -> Self {
        // Some space at the ends, which are only roughly known.
        let core = ((tube.length() / SLICE).ceil() as usize + 4).max(1);
        let extra = (tube.length().min(EXTRA) / SLICE) as usize;
        let first = tube.from - (2 + extra) as f64 * SLICE;
        let n = core + 2 * extra;
        Self {
            tube,
            first,
            core: [extra, extra + core],
            bins: vec![[Bin::default(); SIDES]; n],
            inside: vec![0; n],
            around: vec![Profile::new(tube.line.radius); core.div_ceil(PART)],
        }
    }

    /// Where measuring starts and ends along the tube.
    fn range(&self) -> [f64; 2] {
        [self.first, self.first + self.bins.len() as f64 * SLICE]
    }

    /// The straight runs that the points support.
    pub fn runs(&self) -> Vec<Run> {
        // Something flat may touch a pipe here and there, but not everywhere.
        let flat = self
            .around
            .iter()
            .filter(|p| p.is_flat_sided() || p.is_bump());
        let flat = 2 * flat.count() >= self.around.len();
        let [a, b] = self.core;
        let mut parts = vec![];
        self.split(a, b, 0, &mut parts);
        if let Some(first) = parts.first_mut() {
            self.extend(first, false);
        }
        if let Some(last) = parts.last_mut() {
            self.extend(last, true);
        }
        let runs = parts
            .iter()
            .flat_map(|(line, a, b)| self.finish(line, *a, *b));
        runs.filter(|r| !flat || r.arc_deg >= all_round(r.radius))
            .collect()
    }

    /// Continues a straight part for as long as the points support it.
    fn extend(&self, part: &mut (Line, usize, usize), up: bool) {
        /// Slices looked at before the line is fitted again.
        const STEP: usize = 20;
        /// Slices without points that may be passed.
        const GAP: usize = 10;
        let (line, a, b) = *part;
        let sides: Vec<u32> = (a..b)
            .map(|i| self.slice(&line, i).0.count_ones())
            .collect();
        let mut seen: Vec<u32> = sides.into_iter().filter(|&n| n >= 3).collect();
        seen.sort_unstable();
        let Some(&usual) = seen.get(seen.len() / 2) else {
            return;
        };
        let least = (3 * usual / 4).max(4);
        loop {
            let (line, a, b) = *part;
            let (mut last, mut empty) = (0, 0);
            for step in 1..=STEP {
                let i = if up {
                    Some(b + step - 1)
                } else {
                    a.checked_sub(step)
                };
                let Some(i) = i.filter(|&i| i < self.bins.len()) else {
                    break;
                };
                let (sides, on) = self.slice(&line, i);
                if sides.count_ones() >= least && self.inside[i] < on / 3 + 1 {
                    (last, empty) = (step, 0);
                } else {
                    empty += 1;
                    if empty > GAP {
                        break;
                    }
                }
            }
            let (a, b) = if up { (a, b + last) } else { (a - last, b) };
            let Some(line) = self.fit(a, b).filter(|_| last > 0) else {
                return;
            };
            if self.bend(&line, a, b).is_some() {
                return;
            }
            *part = (line, a, b);
        }
    }

    /// The sides of a slice with points on the surface, and their number.
    fn slice(&self, line: &Line, i: usize) -> (u32, u32) {
        let (mut sides, mut on) = (0u32, 0);
        for (_, k, mut at, bin) in self.places(i, i + 1) {
            at.t -= line.mid;
            let off = bin.mean() - line.off(&at);
            if off.abs() < ON {
                sides |= 1 << k;
                on += bin.count;
            }
        }
        (sides, on)
    }

    fn split(&self, a: usize, b: usize, depth: usize, out: &mut Vec<(Line, usize, usize)>) {
        let Some(line) = self.fit(a, b) else {
            return;
        };
        if depth < 6 {
            if let Some(k) = self.bend(&line, a, b) {
                self.split(a, k, depth + 1, out);
                self.split(k, b, depth + 1, out);
                return;
            }
        }
        out.push((line, a, b));
    }

    /// Bins of the slices as places on the expected surface.
    fn places(&self, a: usize, b: usize) -> impl Iterator<Item = (usize, usize, Place, &Bin)> {
        let turn = std::f64::consts::TAU / SIDES as f64;
        (a..b).flat_map(move |i| {
            let t = self.first + (i as f64 + 0.5) * SLICE;
            self.bins[i].iter().enumerate().filter_map(move |(k, bin)| {
                let (sin, cos) = ((k as f64 + 0.5) * turn).sin_cos();
                let rho = self.tube.line.radius;
                (bin.count > 0).then_some((i, k, Place { t, rho, cos, sin }, bin))
            })
        })
    }

    /// Correction of the expected line for part of the slices, as offsets
    /// x, y, dx, dy and radius around the middle of the part.
    fn fit(&self, a: usize, b: usize) -> Option<Line> {
        let mid = self.first + (a + b) as f64 / 2.0 * SLICE;
        let mut line = Line {
            mid,
            ..Line::default()
        };
        for limit in [0.012, 0.007, 0.005, 0.005] {
            let mut sums = Correction::default();
            for (_, _, mut at, bin) in self.places(a, b) {
                at.t -= mid;
                let off = bin.mean() - line.off(&at);
                // More points help only until errors they share dominate.
                let weight = f64::from(bin.count.min(25)).sqrt();
                sums.add(&at, off, weight * fade(off, limit));
            }
            let x = sums.solve()?;
            for (l, x) in line.x.iter_mut().zip(x) {
                *l += x;
            }
        }
        line.x.iter().all(|v| v.is_finite()).then_some(line)
    }

    /// Where to split if the center does not follow a straight line.
    fn bend(&self, line: &Line, a: usize, b: usize) -> Option<usize> {
        /// Slices that are averaged for one center.
        const PART: usize = 8;
        let parts = (b - a) / PART;
        if parts < 4 {
            return None;
        }
        let centers: Vec<Option<[f64; 2]>> = (0..parts)
            .map(|k| {
                let from = a + k * PART;
                self.center(line, from, from + PART)
            })
            .collect();
        let off = |c: &[f64; 2]| c[0].hypot(c[1]);
        let strays = centers.iter().flatten().filter(|c| off(c) > MAX_BOW);
        // One bad spot is dirt or a joint. Several are a bend.
        if strays.count() < 2 {
            return None;
        }
        // Squared distances to the best line on each side of a split.
        let cost = |part: &[Option<[f64; 2]>]| {
            let n = part.iter().flatten().count() as f64;
            if n < 3.0 {
                return 0.0;
            }
            (0..2)
                .map(|i| {
                    let v = part.iter().enumerate();
                    let v = v.filter_map(|(k, c)| c.map(|c| (k as f64, c[i])));
                    let (mut s, mut t, mut st, mut tt, mut ss) = (0.0, 0.0, 0.0, 0.0, 0.0);
                    for (k, c) in v {
                        (s, t) = (s + c, t + k);
                        (st, tt, ss) = (st + c * k, tt + k * k, ss + c * c);
                    }
                    let (vt, vst) = (tt - t * t / n, st - s * t / n);
                    ss - s * s / n - vst * vst / vt.max(1e-12)
                })
                .sum::<f64>()
        };
        let whole = cost(&centers);
        let costs = (2..parts - 1).map(|k| (cost(&centers[..k]) + cost(&centers[k..]), k));
        let (least, k) = costs.min_by(|x, y| x.0.total_cmp(&y.0))?;
        (least < 0.5 * whole).then_some(a + k * PART)
    }

    /// Offset of the center from the line in a few slices.
    fn center(&self, line: &Line, a: usize, b: usize) -> Option<[f64; 2]> {
        let (mut m, mut v) = ([0.0; 3], [0.0; 2]);
        let mut sides = 0u32;
        for (_, k, mut at, bin) in self.places(a, b) {
            at.t -= line.mid;
            let off = bin.mean() - line.off(&at);
            let w = fade(off, REACH);
            m[0] += w * at.cos * at.cos;
            m[1] += w * at.cos * at.sin;
            m[2] += w * at.sin * at.sin;
            v[0] += w * at.cos * off;
            v[1] += w * at.sin * off;
            sides |= 1 << k;
        }
        if longest_arc(sides) < 6 {
            return None;
        }
        let det = m[0] * m[2] - m[1] * m[1];
        (det > 1e-6).then(|| {
            [
                (m[2] * v[0] - m[1] * v[1]) / det,
                (m[0] * v[1] - m[1] * v[0]) / det,
            ]
        })
    }

    fn finish(&self, line: &Line, a: usize, b: usize) -> Option<Run> {
        let n = b - a;
        let (sides, on): (Vec<u32>, Vec<u32>) = (a..b).map(|i| self.slice(line, i)).unzip();
        let good: Vec<bool> = (0..n)
            .map(|i| sides[i].count_ones() >= 3 && self.inside[a + i] < on[i] / 3 + 1)
            .collect();
        let first = good.iter().position(|g| *g)?;
        let last = good.iter().rposition(|g| *g)?;
        let seen = good[first..=last].iter().filter(|g| **g).count();

        let (mut off2, mut points) = (0.0, 0u64);
        let mut offs = [(0.0, 0.0f64); SIDES];
        for (i, k, mut at, bin) in self.places(a, b) {
            if good[i - a] && sides[i - a] >> k & 1 == 1 {
                at.t -= line.mid;
                let (n, e) = (f64::from(bin.count), line.off(&at));
                off2 += bin.squares() - 2.0 * e * bin.sum() + n * e * e;
                points += u64::from(bin.count);
                let o = &mut offs[k];
                (o.0, o.1) = (o.0 + bin.mean() - e, o.1 + 1.0);
            }
        }
        // Sides that show up in many slices.
        let often = |k: usize| {
            (0..n)
                .filter(|&i| good[i] && sides[i] >> k & 1 == 1)
                .count()
        };
        let arc = (0..SIDES)
            .filter(|&k| 4 * often(k) >= seen)
            .fold(0u32, |all, k| all | 1 << k);

        let arc_sides = offs.iter().enumerate().filter(|(k, _)| arc >> k & 1 == 1);
        let shape = arc_sides
            .map(|(_, o)| (o.0 / o.1.max(1.0)).powi(2))
            .sum::<f64>()
            / f64::from(arc.count_ones().max(1));

        let mut unseen: Vec<[f64; 2]> = vec![];
        let mut i = first;
        while i <= last {
            let from = i;
            while !good[i] {
                i += 1;
            }
            // Shorter ones are hangers and couplings.
            if i - from >= 4 {
                unseen.push([from, i].map(|k| (k - first) as f64 * SLICE));
            }
            i += 1;
        }
        let c = line.apply(&self.tube.line);
        let at = |i: usize| self.first + (a + i) as f64 * SLICE - line.mid;
        Some(Run {
            start: c.point(at(first)),
            end: c.point(at(last + 1)),
            radius: c.radius,
            rms: (off2.max(0.0) / points.max(1) as f64).sqrt(),
            shape: shape.sqrt(),
            points,
            arc_deg: f64::from(longest_arc(arc)) * 360.0 / SIDES as f64,
            covered: seen as f64 / (last + 1 - first) as f64,
            unseen,
        })
    }
}

impl Probe for Measured {
    fn places(&self, step: f64) -> Vec<V3> {
        let [from, to] = self.range();
        let steps = ((to - from) / step).ceil() as usize;
        (0..=steps)
            .map(|k| self.tube.line.point(from + k as f64 * step))
            .collect()
    }

    fn reach(&self) -> f64 {
        self.tube.line.radius + NEAR
    }

    fn empty(&self) -> Self {
        Self::new(self.tube)
    }

    /// Counts a point of the full scan if it is near the surface.
    #[inline]
    fn add(&mut self, p: V3, _: &PointRecord) {
        let c = &self.tube.line;
        let at = c.place(p);
        let off = at.rho - c.radius;
        if off > NEAR {
            return;
        }
        let i = ((at.t - self.first) / SLICE).floor();
        if i < 0.0 || i >= self.bins.len() as f64 {
            return;
        }
        let i = i as usize;
        if i >= self.core[0] && i < self.core[1] {
            self.around[(i - self.core[0]) / PART].add(&at, off);
        }
        if off > REACH {
            return;
        }
        if off > -REACH {
            self.bins[i][at.sector()].add(off);
        } else if off < -INSIDE {
            self.inside[i] += 1;
        }
    }

    fn merge(&mut self, other: &Self) {
        for (a, b) in self
            .bins
            .iter_mut()
            .flatten()
            .zip(other.bins.iter().flatten())
        {
            a.count += b.count;
            a.off += b.off;
            a.off2 += b.off2;
        }
        for (a, b) in self.inside.iter_mut().zip(&other.inside) {
            *a += b;
        }
        for (a, b) in self.around.iter_mut().zip(&other.around) {
            a.merge(b);
        }
    }
}

/// Degrees of a circle that flat surfaces cannot make up: three sides of
/// something, and what looks round where they touch it.
fn all_round(radius: f64) -> f64 {
    195.0 + 2.0 * (1.0 - ON / radius).max(0.0).acos().to_degrees()
}

/// A small correction of a line: offsets at `mid`, their change per meter, and
/// the radius.
#[derive(Clone, Copy, Debug, Default)]
struct Line {
    mid: f64,
    x: [f64; 5],
}

impl Line {
    /// Distance of the corrected from the expected surface. `t` is measured
    /// from `mid`.
    fn off(&self, at: &Place) -> f64 {
        let [x, y, dx, dy, r] = self.x;
        (x + dx * at.t) * at.cos + (y + dy * at.t) * at.sin + r
    }

    fn apply(&self, c: &Cylinder) -> Cylinder {
        let [x, y, dx, dy, r] = self.x;
        let mut moved = c.moved_to(self.mid).shifted([x, y, dx, dy]);
        moved.radius += r;
        moved
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn tube(start: V3, end: V3, radius: f64) -> Tube {
        let line = Cylinder::new(start, sub(end, start), radius);
        Tube {
            line,
            from: 0.0,
            to: length(sub(end, start)),
        }
    }

    #[test]
    fn pieces_of_a_sagging_pipe_become_one() {
        // Pieces of 4.6 m that overlap, with a sag of 6 mm between hangers.
        let sag = |x: f64| 3.0 + 0.006 * (x * 0.8).sin();
        let pieces: Vec<Tube> = (0..5)
            .map(|i| {
                let (a, b) = (4.0 * f64::from(i) - 0.3, 4.0 * f64::from(i) + 4.3);
                let wide = 0.041 + 0.001 * f64::from(i % 2);
                tube([a, 1.0, sag(a)], [b, 1.0, sag(b)], wide)
            })
            .collect();
        let runs = join(&pieces);
        assert_eq!(runs.len(), 1);
        assert!((runs[0].length() - 20.6).abs() < 0.01);
    }

    #[test]
    fn other_pipes_stay_apart() {
        let pieces = [
            tube([0.0, 0.0, 3.0], [4.0, 0.0, 3.0], 0.03),
            // Next to it, thicker, farther along, and around a corner.
            tube([3.8, 0.07, 3.0], [8.0, 0.07, 3.0], 0.03),
            tube([4.1, 0.0, 3.0], [8.0, 0.0, 3.0], 0.045),
            tube([-6.0, 0.0, 3.0], [-3.0, 0.0, 3.0], 0.03),
            tube([4.0, 0.0, 3.0], [4.0, 0.0, 6.0], 0.03),
        ];
        assert_eq!(join(&pieces).len(), 5);
    }

    #[test]
    fn overlaps_are_cut_off() {
        let run = |from: f64, to: f64, y: f64| Run {
            start: [from, y, 0.0],
            end: [to, y, 0.0],
            radius: 0.05,
            rms: 0.002,
            shape: 0.0005,
            points: 1000,
            arc_deg: 180.0,
            covered: 1.0,
            unseen: vec![[0.5, 1.5], [3.0, 3.5]],
        };
        let mut a = run(0.0, 4.0, 0.0);
        a.cut_off(&run(-5.0, 1.0, 0.004));
        assert!((a.start[0] - 1.0).abs() < 1e-9 && a.end[0] == 4.0);
        assert_eq!(a.points, 750);
        let unseen: Vec<f64> = a.unseen.iter().flatten().copied().collect();
        for (got, want) in unseen.iter().zip([0.0, 0.5, 2.0, 2.5]) {
            assert!((got - want).abs() < 1e-9, "{unseen:?}");
        }
        a.cut_off(&run(3.0, 9.0, 0.004));
        assert!((a.length() - 2.0).abs() < 1e-9);
        // A pipe next to it changes nothing.
        a.cut_off(&run(2.0, 9.0, 0.11));
        assert!((a.length() - 2.0).abs() < 1e-9);
    }
}
