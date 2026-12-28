//! Puts strands from all tiles together and measures them on the full scan:
//! round or square, how thick, and how bright.

use crate::geom::{add, dot, length, mul, sub, unit, V3};
use crate::lines::{frame, Strand};
use crate::measure::Probe;
use crate::rng::mix;
use crate::tile::PointRecord;
use std::collections::HashMap;

/// Longest stretch without points inside a bar.
const GAP: f64 = 0.12;
/// Farthest that parts of a bar may be from a straight line.
const BOW: f64 = 0.012;
/// Bars are measured in parts of this length.
const PART: f64 = 0.5;
/// Points kept of each part.
const KEEP: usize = 500;
/// Largest section that is checked for being round.
const ROUND: f64 = 0.26;
/// Degrees of a circle below which its size is hard to tell.
const LITTLE: f64 = 170.0;

/// A straight thing with the same section all along.
#[derive(Clone, Debug)]
pub(crate) struct Bar {
    pub start: V3,
    pub end: V3,
    /// Level, and up; or about along x and y for upright ones.
    pub size: [f64; 2],
    /// Its radius if a circle follows the points better than a box.
    pub radius: Option<f64>,
    /// Typical distance of the points from that section.
    pub rms: f64,
    /// Degrees of the circle that are seen.
    pub arc_deg: f64,
    /// Sides with points: left, right, lower and upper.
    pub sides: [bool; 4],
    pub points: u64,
    /// Share of its points that are white, as on a lit lamp.
    pub bright: f64,
    pub clutter: f64,
    /// Points across it, for a closer look.
    pub across: Vec<[f32; 2]>,
    /// Its typical color.
    pub rgb: [u8; 3],
    /// Points a little farther out on either side, by those on it.
    pub outside: [f64; 2],
}

impl Bar {
    pub fn length(&self) -> f64 {
        length(sub(self.end, self.start))
    }

    pub fn axis(&self) -> V3 {
        unit(sub(self.end, self.start))
    }

    pub fn thick(&self) -> f64 {
        self.size[0].max(self.size[1])
    }

    /// The same as a box that ends where the points end, and not at the faces
    /// where most of them are. For things like lights, of which one face has
    /// far more points than the others.
    pub fn snug(&self) -> Self {
        const STRAY: f64 = 0.015;
        let ends = [0, 1].map(|i| {
            let mut v: Vec<f64> = self.across.iter().map(|p| f64::from(p[i])).collect();
            v.sort_by(f64::total_cmp);
            match v.is_empty() {
                true => [-self.size[i] / 2.0, self.size[i] / 2.0],
                false => [part_of(&v, STRAY), part_of(&v, 1.0 - STRAY)],
            }
        });
        let (side, up) = frame(self.axis());
        let off = ends.map(|[a, b]| (a + b) / 2.0);
        let to = add(mul(side, off[0]), mul(up, off[1]));
        Self {
            start: add(self.start, to),
            end: add(self.end, to),
            size: ends.map(|[a, b]| (b - a).max(0.002)),
            radius: None,
            across: (self.across.iter())
                .map(|p| [0, 1].map(|i| (f64::from(p[i]) - off[i]) as f32))
                .collect(),
            ..self.clone()
        }
    }

    /// The same without what lies across it on one side. Conduits on a channel
    /// go along its width, and make a short one look wider than it is. The
    /// side without them tells how wide it really is. `None` if it is not
    /// clearly narrower there.
    pub fn uncrossed(&self) -> Option<Self> {
        const LEAST: usize = 40;
        /// Points next to a face, which stray, count for it.
        const NEAR: f64 = 0.003;
        let points: Vec<[f64; 2]> = self.across.iter().map(|p| p.map(f64::from)).collect();
        let on = |up: bool| {
            let own = points.iter().filter(|p| (p[1] > 0.0) == up);
            let x: Vec<f64> = own.map(|p| p[0]).collect();
            (x.len() >= LEAST).then(|| (faces(x), up))
        };
        let both = [on(false), on(true)].into_iter().flatten();
        let wide = |f: &((f64, f64), bool)| f.0 .1 - f.0 .0;
        let ((from, to), upper) = both.min_by(|a, b| wide(a).total_cmp(&wide(b)))?;
        if to - from > self.size[0] - 0.004 {
            return None;
        }
        let own = |p: &&[f64; 2]| p[0] > from - NEAR && p[0] < to + NEAR;
        let sorted = |mut v: Vec<f64>| {
            v.sort_by(f64::total_cmp);
            v
        };
        let mine = sorted(points.iter().filter(own).map(|p| p[1]).collect());
        // What sticks out begins at the face that it lies on.
        let beside = |p: &&[f64; 2]| p[0] < from - 2.0 * NEAR || p[0] > to + 2.0 * NEAR;
        let across = sorted(points.iter().filter(beside).map(|p| p[1]).collect());
        if mine.len() < LEAST || across.len() < 8 {
            return None;
        }
        let (low, high) = if upper {
            (part_of(&across, 0.95), part_of(&mine, 0.98))
        } else {
            (part_of(&mine, 0.02), part_of(&across, 0.05))
        };
        let (side, up) = frame(self.axis());
        let off = [(from + to) / 2.0, (low + high) / 2.0];
        let by = add(mul(side, off[0]), mul(up, off[1]));
        Some(Self {
            start: add(self.start, by),
            end: add(self.end, by),
            size: [to - from, (high - low).max(0.002)],
            radius: None,
            across: (points.iter().filter(own))
                .map(|p| [0, 1].map(|i| (p[i] - off[i]) as f32))
                .collect(),
            ..self.clone()
        })
    }
}

/// Strands that go on as each other, as one. Those that lie inside of a larger
/// one are left out.
pub(crate) fn join(mut strands: Vec<Strand>) -> Vec<Strand> {
    strands.sort_by(|a, b| b.length().total_cmp(&a.length()));
    let near = Near::new(&strands);
    let mut group: Vec<usize> = (0..strands.len()).collect();
    fn root(group: &mut [usize], mut i: usize) -> usize {
        while group[i] != i {
            group[i] = group[group[i]];
            i = group[i];
        }
        i
    }
    let mut inside = vec![false; strands.len()];
    for i in 0..strands.len() {
        for j in near.of(&strands[i]) {
            // Longer ones come first.
            if j <= i || inside[j] {
                continue;
            }
            if goes_on(&strands[i], &strands[j]) {
                let (a, b) = (root(&mut group, i), root(&mut group, j));
                group[a.max(b)] = a.min(b);
            } else if !inside[i] && lies_in(&strands[j], &strands[i]) {
                inside[j] = true;
            }
        }
    }
    let mut groups: HashMap<usize, Vec<Strand>> = HashMap::new();
    for (i, s) in strands.iter().enumerate() {
        if !inside[i] {
            groups.entry(root(&mut group, i)).or_default().push(*s);
        }
    }
    let mut order: Vec<usize> = groups.keys().copied().collect();
    order.sort_unstable();
    let mut out = vec![];
    for g in order {
        straighten(groups.remove(&g).unwrap_or_default(), &mut out);
    }
    // Together, they may hide more.
    out.sort_by(|a, b| b.length().total_cmp(&a.length()));
    let near = Near::new(&out);
    let kept: Vec<bool> = (0..out.len())
        .map(|j| !near.of(&out[j]).any(|i| i < j && lies_in(&out[j], &out[i])))
        .collect();
    let mut kept = kept.into_iter();
    out.retain(|_| kept.next().unwrap_or(true));
    out
}

/// Strands by the cells of 1 m that they pass.
struct Near(HashMap<[i32; 3], Vec<usize>>);

impl Near {
    fn cells(s: &Strand) -> Vec<[i32; 3]> {
        let n = (s.length() / 0.4).ceil().max(1.0) as usize;
        let at = |k: usize| add(s.start, mul(sub(s.end, s.start), k as f64 / n as f64));
        let mut out: Vec<[i32; 3]> = (0..=n).map(|k| at(k).map(|v| v.floor() as i32)).collect();
        out.sort_unstable();
        out.dedup();
        out
    }

    fn new(strands: &[Strand]) -> Self {
        let mut cells: HashMap<[i32; 3], Vec<usize>> = HashMap::new();
        for (i, s) in strands.iter().enumerate() {
            for c in Self::cells(s) {
                cells.entry(c).or_default().push(i);
            }
        }
        Self(cells)
    }

    /// Itself and others in the cells around it, each once and in order.
    fn of(&self, s: &Strand) -> impl Iterator<Item = usize> {
        let mut out: Vec<usize> = vec![];
        for [x, y, z] in Self::cells(s) {
            for c in 0..27 {
                let c = [x + c / 9 - 1, y + c / 3 % 3 - 1, z + c % 3 - 1];
                out.extend(self.0.get(&c).into_iter().flatten());
            }
        }
        out.sort_unstable();
        out.dedup();
        out.into_iter()
    }
}

/// Places of the ends of `b` along `a`, and the overlap or the gap below 0.
fn overlap(a: &Strand, b: &Strand) -> ([f64; 2], f64) {
    let (axis, long) = (a.axis(), a.length());
    let t = [b.start, b.end].map(|p| dot(sub(p, a.start), axis));
    let (lo, hi) = (t[0].min(t[1]), t[0].max(t[1]));
    ([lo, hi], hi.min(long) - lo.max(0.0))
}

/// Whether two strands are parts of one bar.
fn goes_on(a: &Strand, b: &Strand) -> bool {
    let turn = 0.012 + 0.012 / b.length().max(0.12);
    if dot(a.axis(), b.axis()).abs() < turn.cos() {
        return false;
    }
    let differ = [0, 1].map(|i| (a.size[i] - b.size[i]).abs());
    let most = a.size[0].max(a.size[1]).max(b.size[0]).max(b.size[1]);
    if differ.iter().any(|d| *d > (0.3 * most).max(0.014)) {
        return false;
    }
    let ([lo, hi], over) = overlap(a, b);
    if over < -GAP {
        return false;
    }
    let meet = (lo.max(0.0) + hi.min(a.length())) / 2.0;
    let p = add(a.start, mul(a.axis(), meet));
    let d = sub(p, b.start);
    let off = sub(d, mul(b.axis(), dot(d, b.axis())));
    length(off) < 0.012 + 0.5 * differ[0].max(differ[1])
}

/// Whether `b` is a part of the surface of `a`.
fn lies_in(b: &Strand, a: &Strand) -> bool {
    let axis = a.axis();
    let (side, up) = frame(axis);
    [b.start, b.end].iter().all(|p| {
        let d = sub(*p, a.start);
        let (t, x, y) = (dot(d, axis), dot(d, side), dot(d, up));
        t > -0.05
            && t < a.length() + 0.05
            && x.abs() < a.size[0] / 2.0 + 0.012
            && y.abs() < a.size[1] / 2.0 + 0.012
    })
}

/// One straight strand for the parts, or several if they follow a bend.
fn straighten(mut parts: Vec<Strand>, out: &mut Vec<Strand>) {
    let Some(first) = parts.first().copied() else {
        return;
    };
    let axis = first.axis();
    let middle = |s: &Strand| dot(add(s.start, s.end), axis);
    parts.sort_by(|a, b| middle(a).total_cmp(&middle(b)));
    let (whole, bow) = through(&parts, axis);
    if bow <= BOW || parts.len() == 1 {
        out.push(whole);
        return;
    }
    let cost = |k: &usize| {
        let (a, b) = parts.split_at(*k);
        through(a, axis).1.max(through(b, axis).1)
    };
    let k = (1..parts.len())
        .min_by(|a, b| cost(a).total_cmp(&cost(b)))
        .unwrap_or(1);
    let rest = parts.split_off(k);
    let before = out.len();
    straighten(parts, out);
    let half = out.len();
    straighten(rest, out);
    if half > before && out.len() > half {
        cut_overlap(out, half);
    }
}

/// Ends the strand before `k` and starts the one there halfway where both are.
fn cut_overlap(strands: &mut [Strand], k: usize) {
    let (a, b) = (strands[k - 1], strands[k]);
    let axis = a.axis();
    let place = |p: V3| dot(sub(p, a.start), axis);
    let ends = [place(b.start), place(b.end)];
    let (lo, hi) = (ends[0].min(ends[1]), ends[0].max(ends[1]));
    let over = a.length() - lo;
    if over <= 0.0 || lo <= 0.0 || hi <= a.length() {
        return;
    }
    let cut = |s: &mut Strand, from: f64, to: f64| {
        let (start, axis) = (s.start, s.axis());
        s.start = add(start, mul(axis, from));
        s.end = add(start, mul(axis, to));
    };
    let (la, lb) = (a.length(), b.length());
    cut(&mut strands[k - 1], 0.0, la - over / 2.0);
    if ends[0] < ends[1] {
        cut(&mut strands[k], (over / 2.0).min(lb / 2.0), lb);
    } else {
        cut(&mut strands[k], 0.0, lb - (over / 2.0).min(lb / 2.0));
    }
}

/// The strand through the ends of the parts, and the largest distance to it.
fn through(parts: &[Strand], axis: V3) -> (Strand, f64) {
    let ends = || {
        parts
            .iter()
            .flat_map(|s| [(s.start, s.length()), (s.end, s.length())])
    };
    let total: f64 = ends().map(|e| e.1).sum();
    let center = mul(
        ends().fold([0.0; 3], |a, (p, w)| add(a, mul(p, w))),
        1.0 / total,
    );
    let (mut tt, mut to) = (0.0, [0.0; 3]);
    for (p, w) in ends() {
        let d = sub(p, center);
        let t = dot(d, axis);
        tt += w * t * t;
        to = add(to, mul(sub(d, mul(axis, t)), w * t));
    }
    let axis = unit(add(axis, mul(to, 1.0 / tt.max(1e-9))));
    let place = |p: V3| dot(sub(p, center), axis);
    let off = |p: V3| length(sub(sub(p, center), mul(axis, place(p))));
    let (mut lo, mut hi) = (f64::INFINITY, f64::NEG_INFINITY);
    for (p, _) in ends() {
        (lo, hi) = (lo.min(place(p)), hi.max(place(p)));
    }
    let sum = |f: &dyn Fn(&Strand) -> f64| {
        parts.iter().map(|s| f(s) * s.length()).sum::<f64>() / (total / 2.0)
    };
    let whole = Strand {
        start: add(center, mul(axis, lo)),
        end: add(center, mul(axis, hi)),
        size: [sum(&|s| s.size[0]), sum(&|s| s.size[1])],
        covered: sum(&|s| s.covered),
        clutter: sum(&|s| s.clutter),
        points: parts.iter().map(|s| s.points).sum(),
    };
    (whole, ends().map(|(p, _)| off(p)).fold(0.0, f64::max))
}

/// A point near a bar: along it and across.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Sample {
    /// In no particular order, but always the same for a point.
    order: u64,
    pub t: f32,
    pub at: [f32; 2],
    pub rgb: [u8; 3],
}

/// A bar with some of the points of the full scan around it, spread evenly.
#[derive(Clone, Debug)]
pub(crate) struct Sampled {
    strand: Strand,
    axis: V3,
    across: (V3, V3),
    long: f64,
    parts: Vec<Vec<Sample>>,
    points: u64,
    /// Points a little farther out on either side.
    outside: [u64; 2],
}

/// Points beside the first guess of the section that are looked at.
const BESIDE: f64 = 0.014;
/// How far beside wide things it has to be empty, for them to be on their own.
const APART: f64 = 0.07;

impl Sampled {
    pub fn size(&self) -> [f64; 2] {
        self.strand.size
    }

    pub fn length(&self) -> f64 {
        self.long
    }

    /// Points by their place along the strand, in equal parts.
    pub fn parts(&self) -> &[Vec<Sample>] {
        &self.parts
    }

    pub fn part_length(&self) -> f64 {
        self.long / self.parts.len() as f64
    }

    /// The place this far along the strand and off its line.
    pub fn place(&self, along: f64, off: [f64; 2]) -> V3 {
        let (side, up) = self.across;
        let p = add(self.strand.start, mul(self.axis, along));
        add(p, add(mul(side, off[0]), mul(up, off[1])))
    }

    /// Wide ones need more points to show what they are.
    fn keep(&self) -> usize {
        KEEP * (self.strand.size[0] / 0.15).clamp(1.0, 6.0) as usize
    }

    pub fn new(strand: Strand) -> Self {
        let (axis, long) = (strand.axis(), strand.length());
        Self {
            strand,
            axis,
            across: frame(axis),
            long,
            parts: vec![vec![]; (long / PART).round().max(1.0) as usize],
            points: 0,
            outside: [0; 2],
        }
    }

    fn part(&self, t: f64) -> usize {
        let k = t / self.long * self.parts.len() as f64;
        (k.max(0.0) as usize).min(self.parts.len() - 1)
    }

    /// Keeps the points that come first.
    fn thin_out(part: &mut Vec<Sample>, keep: usize, most: usize) {
        if part.len() > most {
            part.select_nth_unstable_by_key(keep, |s| s.order);
            part.truncate(keep);
        }
    }

    /// Brings the points in an order that does not depend on the threads.
    pub fn settled(mut self) -> Self {
        let keep = self.keep();
        for p in &mut self.parts {
            Self::thin_out(p, keep, keep);
            p.sort_unstable_by_key(|s| s.order);
        }
        self
    }

    /// The bar that explains the points best. They have to be settled.
    pub fn bar(&self) -> Option<Bar> {
        self.bar_as(None)
    }

    /// The same, but surely round or surely not if that is known.
    pub fn bar_as(&self, round: Option<bool>) -> Option<Bar> {
        match self.core() {
            Some(core) => core.bar_of_all(round),
            None => self.bar_of_all(round),
        }
    }

    /// Only the points of a thin thing, if there are others that a scanner
    /// sees behind its edges. They would make it several times as thick.
    fn core(&self) -> Option<Self> {
        const THIN: f64 = 0.02;
        /// Points that belong to it at least.
        const MOST: f64 = 0.75;
        // In short slices, as something thicker at one end, such as the
        // channel that a rod holds, may have more points than all the rest.
        const SLICE: f64 = 0.1;
        let middle = |mut v: Vec<f64>| {
            v.sort_by(f64::total_cmp);
            if v.is_empty() {
                0.0
            } else {
                part_of(&v, 0.5)
            }
        };
        let off =
            |s: &Sample, c: &[f64; 2]| (f64::from(s.at[0]) - c[0]).hypot(f64::from(s.at[1]) - c[1]);
        let slices = |p: &[Sample]| -> Vec<Vec<Sample>> {
            let mut all: HashMap<i32, Vec<Sample>> = HashMap::new();
            for s in p {
                all.entry((f64::from(s.t) / SLICE).floor() as i32)
                    .or_default()
                    .push(*s);
            }
            all.into_values().filter(|s| s.len() >= 5).collect()
        };
        let (mut centers, mut reaches) = (vec![], vec![]);
        for p in &self.parts {
            let each = slices(p);
            let mean =
                |s: &Vec<Sample>, i: usize| middle(s.iter().map(|s| f64::from(s.at[i])).collect());
            let c = [0, 1].map(|i| middle(each.iter().map(|s| mean(s, i)).collect()));
            for s in &each {
                let mut far: Vec<f64> = s.iter().map(|s| off(s, &c)).collect();
                far.sort_by(f64::total_cmp);
                reaches.push(part_of(&far, MOST));
            }
            centers.push(c);
        }
        if reaches.len() < 3 {
            return None;
        }
        let limit = 1.4 * middle(reaches) + 0.002;
        let all = self.parts.iter().zip(&centers);
        let beyond = all
            .clone()
            .flat_map(|(p, c)| p.iter().filter(|s| off(s, c) >= limit))
            .count();
        let n = all.map(|(p, _)| p.len()).sum::<usize>();
        if limit > THIN || beyond * 100 < n {
            return None;
        }
        let mut out = self.clone();
        for (p, c) in out.parts.iter_mut().zip(&centers) {
            p.retain(|s| off(s, c) < limit);
        }
        Some(out)
    }

    fn bar_of_all(&self, round: Option<bool>) -> Option<Bar> {
        let all = || self.parts.iter().flatten();
        let n = all().count();
        if n < 12 {
            return None;
        }
        let white = all().filter(|s| s.rgb.iter().all(|c| *c >= 225)).count() as f64 / n as f64;
        let square = Square::fit(&self.parts)?;
        let large = square.size[0].max(square.size[1]);
        let mut circle = (large < ROUND).then(|| Circle::fit(&self.parts, self.strand.size));
        let mut limit = square.rms;
        // Right under a slab, stray points fill the space up to it.
        let [w, h] = square.size;
        let above = |p: &&[f32; 2]| f64::from(p[1]) > 0.9 * w - h / 2.0;
        let stray = square.points.iter().filter(above).count() as f64;
        if w < 0.06 && h > 1.15 * w && stray < 0.2 * square.points.len() as f64 {
            let cut: Vec<Vec<Sample>> = (self.parts.iter().zip(&square.centers))
                .map(|(p, c)| {
                    let top = c.map_or(f64::INFINITY, |c| c[1] - h / 2.0 + w);
                    let low = p.iter().filter(|s| f64::from(s.at[1]) < top);
                    low.copied().collect()
                })
                .collect();
            limit = Square::fit(&cut)?.rms;
            circle = Some(Circle::fit(&cut, [w, w]));
        }
        let better = |c: &Circle| round.unwrap_or(c.rms < limit);
        let circle = circle.flatten().filter(better);
        let centers = circle.as_ref().map_or(&square.centers, |c| &c.centers);
        let (start, end) = self.line(centers)?;
        let radius = circle.as_ref().map(|c| c.radius);
        Some(Bar {
            start,
            end,
            size: radius.map_or(square.size, |r| [2.0 * r; 2]),
            radius,
            rms: circle.as_ref().map_or(square.rms, |c| c.rms),
            arc_deg: circle.as_ref().map_or(0.0, |c| c.arc_deg),
            sides: square.sides,
            points: self.points,
            bright: white,
            clutter: self.strand.clutter,
            across: square.points,
            rgb: typical(all().map(|s| s.rgb)),
            outside: self.outside.map(|n| n as f64 / self.points.max(1) as f64),
        })
    }

    /// The same for a large round one, of which often only one side is seen.
    /// `None` if the points do not say that it is round.
    pub fn large_round(&self) -> Option<Bar> {
        let square = Square::fit(&self.parts)?;
        let each: Vec<Option<[f64; 3]>> = self.parts.iter().map(|p| around(p)).collect();
        let mut radii: Vec<f64> = each.iter().flatten().map(|c| c[2]).collect();
        if 2 * radii.len() < self.parts.len() {
            return None;
        }
        radii.sort_by(f64::total_cmp);
        let circle = Circle::at(&self.parts, &each, part_of(&radii, 0.5))?;
        let (start, end) = self.line(&circle.centers)?;
        (circle.arc_deg >= 90.0 && circle.rms < 0.0085).then(|| Bar {
            start,
            end,
            size: [2.0 * circle.radius; 2],
            radius: Some(circle.radius),
            rms: circle.rms,
            arc_deg: circle.arc_deg,
            sides: square.sides,
            points: self.points,
            bright: 0.0,
            clutter: self.strand.clutter,
            across: square.points,
            rgb: typical(self.parts.iter().flatten().map(|s| s.rgb)),
            outside: [0.0; 2],
        })
    }

    /// Ends of the line through the centers of the parts.
    fn line(&self, centers: &[Option<[f64; 2]>]) -> Option<(V3, V3)> {
        let long = self.long / self.parts.len() as f64;
        let known: Vec<(f64, [f64; 2])> = (centers.iter().enumerate())
            .filter_map(|(k, c)| Some(((k as f64 + 0.5) * long, (*c)?)))
            .collect();
        let n = known.len() as f64;
        if known.is_empty() {
            return None;
        }
        let t = known.iter().map(|c| c.0).sum::<f64>() / n;
        let tt = known.iter().map(|c| (c.0 - t).powi(2)).sum::<f64>();
        let line = [0, 1].map(|i| {
            let mean = known.iter().map(|c| c.1[i]).sum::<f64>() / n;
            let slope = known.iter().map(|c| (c.0 - t) * c.1[i]).sum::<f64>();
            (mean, if tt > 1e-6 { slope / tt } else { 0.0 })
        });
        // First and last place with about as many points as elsewhere.
        const STEP: f64 = 0.01;
        let first = -0.05;
        let mut steps = vec![0u32; ((self.long + 0.1) / STEP).ceil() as usize + 1];
        for s in self.parts.iter().flatten() {
            let k = ((f64::from(s.t) - first) / STEP).max(0.0) as usize;
            if let Some(n) = steps.get_mut(k) {
                *n += 1;
            }
        }
        let mut sorted: Vec<u32> = steps.iter().copied().filter(|n| *n > 0).collect();
        sorted.sort_unstable();
        let usual = f64::from(sorted[sorted.len() / 2]);
        let enough = |n: &u32| f64::from(*n) >= (0.25 * usual).max(1.0);
        let from = first + steps.iter().position(enough)? as f64 * STEP;
        let to = first + (steps.iter().rposition(enough)? + 1) as f64 * STEP;
        let (side, up) = self.across;
        let at = |s: f64| {
            let off = |(mean, slope): (f64, f64)| mean + slope * (s - t);
            let p = add(self.strand.start, mul(self.axis, s));
            add(p, add(mul(side, off(line[0])), mul(up, off(line[1]))))
        };
        (to - from > 0.05).then(|| (at(from), at(to)))
    }
}

impl Probe for Sampled {
    fn places(&self, step: f64) -> Vec<V3> {
        let n = ((self.long + 0.1) / step).ceil() as usize;
        (0..=n)
            .map(|k| add(self.strand.start, mul(self.axis, k as f64 * step - 0.05)))
            .collect()
    }

    fn reach(&self) -> f64 {
        self.strand.size[0].hypot(self.strand.size[1]) / 2.0 + APART
    }

    fn empty(&self) -> Self {
        Self::new(self.strand)
    }

    fn add(&mut self, p: V3, r: &PointRecord) {
        let d = sub(p, self.strand.start);
        let t = dot(d, self.axis);
        if t < -0.05 || t > self.long + 0.05 {
            return;
        }
        let at = [dot(d, self.across.0), dot(d, self.across.1)];
        let size = self.strand.size;
        let beside = at[0].abs() - size[0] / 2.0;
        if (0.02..APART).contains(&beside) && at[1].abs() < size[1] / 2.0 {
            self.outside[usize::from(at[0] > 0.0)] += 1;
        }
        if (0..2).any(|i| at[i].abs() > size[i] / 2.0 + BESIDE) {
            return;
        }
        let seed = p
            .iter()
            .fold(u64::from(r.scan), |h, v| mix(h ^ v.to_bits()));
        let k = self.part(t);
        self.points += 1;
        self.parts[k].push(Sample {
            order: seed,
            t: t as f32,
            at: at.map(|v| v as f32),
            rgb: r.rgb,
        });
        let keep = self.keep();
        Self::thin_out(&mut self.parts[k], keep, 4 * keep);
    }

    fn merge(&mut self, other: &Self) {
        self.points += other.points;
        (0..2).for_each(|i| self.outside[i] += other.outside[i]);
        let keep = self.keep();
        for (a, b) in self.parts.iter_mut().zip(&other.parts) {
            a.extend(b);
            Self::thin_out(a, keep, 4 * keep);
        }
    }
}

fn part_of(sorted: &[f64], q: f64) -> f64 {
    sorted[((sorted.len() - 1) as f64 * q).round() as usize]
}

/// The middle one of many colors, by channel. No color if there is none.
pub(crate) fn typical(colors: impl Iterator<Item = [u8; 3]>) -> [u8; 3] {
    let mut count = [[0u32; 256]; 3];
    let mut n = 0;
    for c in colors {
        n += 1;
        (0..3).for_each(|i| count[i][usize::from(c[i])] += 1);
    }
    count.map(|c| {
        let mut left = n / 2;
        let middle = c.iter().position(|k| {
            let here = *k > left;
            left = left.saturating_sub(*k);
            here
        });
        middle.unwrap_or(0) as u8
    })
}

/// A box that follows the points across a bar.
struct Square {
    size: [f64; 2],
    centers: Vec<Option<[f64; 2]>>,
    rms: f64,
    sides: [bool; 4],
    /// All points, relative to the center of their part.
    points: Vec<[f32; 2]>,
}

impl Square {
    fn fit(parts: &[Vec<Sample>]) -> Option<Self> {
        // Parts are lined up first, as nothing is quite straight.
        let centers: Vec<Option<[f64; 2]>> = parts
            .iter()
            .map(|p| {
                (p.len() >= 12).then(|| {
                    [0, 1].map(|i| {
                        let mut v: Vec<f64> = p.iter().map(|s| f64::from(s.at[i])).collect();
                        v.sort_by(f64::total_cmp);
                        (part_of(&v, 0.04) + part_of(&v, 0.96)) / 2.0
                    })
                })
            })
            .collect();
        let points: Vec<[f64; 2]> = (parts.iter().zip(&centers))
            .filter_map(|(p, c)| c.map(|c| (p, c)))
            .flat_map(|(p, c)| {
                p.iter()
                    .map(move |s| [0, 1].map(|i| f64::from(s.at[i]) - c[i]))
            })
            .collect();
        if points.is_empty() {
            return None;
        }
        let edges = [0, 1].map(|i| faces(points.iter().map(|p| p[i]).collect()));
        let half = edges.map(|(a, b)| (b - a) / 2.0);
        let middle = edges.map(|(a, b)| (a + b) / 2.0);
        let mut near = [0usize; 4];
        let mut sum = 0.0;
        for p in &points {
            let q = [0, 1].map(|i| p[i] - middle[i]);
            let off = [0, 1].map(|i| q[i].abs() - half[i]);
            let d = if off[0] < 0.0 && off[1] < 0.0 {
                -off[0].max(off[1])
            } else {
                off[0].max(0.0).hypot(off[1].max(0.0))
            };
            sum += d.min(0.012).powi(2);
            for i in 0..2 {
                if off[i].abs() < 0.004 && q[1 - i].abs() < 0.7 * half[1 - i] {
                    near[2 * i + usize::from(q[i] > 0.0)] += 1;
                }
            }
        }
        let n = points.len();
        Some(Self {
            size: half.map(|h| (2.0 * h).max(0.002)),
            centers: (centers.into_iter())
                .map(|c| c.map(|c| [c[0] + middle[0], c[1] + middle[1]]))
                .collect(),
            rms: (sum / n as f64).sqrt(),
            sides: near.map(|k| 25 * k > n),
            points: (points.iter())
                .map(|p| [0, 1].map(|i| (p[i] - middle[i]) as f32))
                .collect(),
        })
    }
}

/// Where the two outer faces are: the outermost places where points pile up,
/// or else where they end.
fn faces(mut v: Vec<f64>) -> (f64, f64) {
    const STEP: f64 = 0.002;
    v.sort_by(f64::total_cmp);
    let (lo, hi) = (part_of(&v, 0.03), part_of(&v, 0.97));
    let n = ((hi - lo) / STEP).ceil() as usize + 5;
    let first = lo - 2.0 * STEP;
    let mut bins = vec![0f64; n];
    for x in &v {
        let k = (x - first) / STEP;
        if k >= 0.0 && (k as usize) < n {
            bins[k as usize] += 1.0;
        }
    }
    let smooth: Vec<f64> = (0..n)
        .map(|k| bins[k] + (bins[k.max(1) - 1] + bins[(k + 1).min(n - 1)]) / 2.0)
        .collect();
    let most = smooth.iter().copied().fold(0.0, f64::max);
    // The first peak within a centimeter of the end.
    let reach = 6.min(n / 2);
    let peak = |at: &dyn Fn(usize) -> usize| {
        let best = (0..reach).max_by(|a, b| smooth[at(*a)].total_cmp(&smooth[at(*b)]))?;
        let inner = smooth[at(reach.min(n - 1))];
        (smooth[at(best)] > (0.3 * most).max(1.3 * inner))
            .then(|| first + (at(best) as f64 + 0.5) * STEP)
    };
    (
        peak(&|k| k).unwrap_or(lo),
        peak(&|k| n - 1 - k).unwrap_or(hi),
    )
}

/// A circle that follows the points across a bar.
struct Circle {
    radius: f64,
    centers: Vec<Option<[f64; 2]>>,
    rms: f64,
    arc_deg: f64,
}

impl Circle {
    fn fit(parts: &[Vec<Sample>], size: [f64; 2]) -> Option<Self> {
        let start = (size[0].max(size[1]) / 2.0).max(0.004);
        let each: Vec<Option<[f64; 3]>> = parts
            .iter()
            .map(|p| circle(p, [0.0, 0.0, start], true))
            .collect();
        let mut radii: Vec<f64> = each.iter().flatten().map(|c| c[2]).collect();
        if radii.is_empty() {
            return None;
        }
        radii.sort_by(f64::total_cmp);
        let first = Self::at(parts, &each, part_of(&radii, 0.5))?;
        if first.arc_deg > LITTLE {
            return Some(first);
        }
        Some(match first.pooled(parts) {
            Some(better) if better.rms < 1.02 * first.rms => better,
            _ => first,
        })
    }

    /// Where little of a circle shows, a part alone says too little about how
    /// large it is. Fits all parts together, starting from this circle.
    fn pooled(&self, parts: &[Vec<Sample>]) -> Option<Self> {
        let known = parts
            .iter()
            .zip(&self.centers)
            .filter_map(|(p, c)| Some((p, (*c)?)));
        let points: Vec<[f64; 2]> = known
            .flat_map(|(p, c)| {
                p.iter()
                    .map(move |s| [0, 1].map(|i| f64::from(s.at[i]) - c[i]))
            })
            .collect();
        if points.len() < 60 {
            return None;
        }
        // The middle of what shows stays where it is while the radius changes.
        let n = points.len() as f64;
        let mean = [0, 1].map(|i| points.iter().map(|p| p[i]).sum::<f64>() / n);
        let far = mean[0].hypot(mean[1]).max(1e-6);
        let out = mean.map(|v| v / far);
        let fit = |times: f64| {
            let radius = self.radius * times;
            let back = radius - self.radius;
            let mut c = [-out[0] * back, -out[1] * back, radius];
            for limit in [
                0.012, 0.01, 0.008, 0.007, 0.006, 0.006, 0.006, 0.006, 0.006, 0.006,
            ] {
                let (mut a, mut b) = ([[0.0; 3]; 3], [0.0; 3]);
                for p in &points {
                    let d = [p[0] - c[0], p[1] - c[1]];
                    let rho = d[0].hypot(d[1]).max(1e-6);
                    let off = rho - c[2];
                    let w = crate::cylinder::fade(off, limit);
                    let g = [d[0] / rho, d[1] / rho, 1.0];
                    for i in 0..3 {
                        b[i] += w * g[i] * off;
                        for k in 0..3 {
                            a[i][k] += w * g[i] * g[k];
                        }
                    }
                }
                for (i, row) in a.iter_mut().enumerate() {
                    row[i] += 1e-5 * n;
                }
                let step = crate::cylinder::solve(a, b)?;
                for i in 0..3 {
                    c[i] += step[i].clamp(-0.01, 0.01);
                }
            }
            let good = c.iter().all(|v| v.is_finite())
                && (0.004..ROUND / 2.0).contains(&c[2])
                && (0.6..2.2).contains(&(c[2] / self.radius));
            let off = |p: &[f64; 2]| ((p[0] - c[0]).hypot(p[1] - c[1]) - c[2]).abs().min(0.012);
            good.then(|| (points.iter().map(|p| off(p).powi(2)).sum::<f64>(), c))
        };
        let all = [1.0, 1.35, 1.8].into_iter().filter_map(fit);
        let (_, best) = all.min_by(|a, b| a.0.total_cmp(&b.0))?;
        let each: Vec<Option<[f64; 3]>> = (self.centers.iter())
            .map(|c| c.map(|c| [c[0] + best[0], c[1] + best[1], best[2]]))
            .collect();
        Self::at(parts, &each, best[2])
    }

    /// With the same radius everywhere, starting from a circle for each part.
    fn at(parts: &[Vec<Sample>], each: &[Option<[f64; 3]>], radius: f64) -> Option<Self> {
        let mut sectors = [0u32; 24];
        let (mut sum, mut n) = (0.0, 0u32);
        let centers: Vec<Option<[f64; 2]>> = (parts.iter().zip(each))
            .map(|(p, c)| {
                let guess = c.map_or([0.0, 0.0, radius], |c| [c[0], c[1], radius]);
                let c = circle(p, guess, false)?;
                for s in p {
                    let d = [0, 1].map(|i| f64::from(s.at[i]) - c[i]);
                    let off = d[0].hypot(d[1]) - radius;
                    sum += off.abs().min(0.012).powi(2);
                    n += 1;
                    if off.abs() < 0.006 {
                        let turn = (d[1].atan2(d[0]) / std::f64::consts::TAU).rem_euclid(1.0);
                        sectors[((turn * 24.0) as usize).min(23)] += 1;
                    }
                }
                Some([c[0], c[1]])
            })
            .collect();
        let least = n / 24 / 4;
        let seen = sectors.iter().enumerate();
        let bits = seen.fold(0u32, |b, (k, s)| b | u32::from(*s > least) << k);
        (n > 0).then(|| Self {
            radius,
            centers,
            rms: (sum / f64::from(n)).sqrt(),
            arc_deg: f64::from(crate::cylinder::longest_arc(bits)) * 15.0,
        })
    }
}

/// The circle that most of the points are on, for large ones. Others may be
/// inside or next to it.
fn around(points: &[Sample]) -> Option<[f64; 3]> {
    const NEAR: f64 = 0.007;
    let n = points.len();
    if n < 60 {
        return None;
    }
    let off = |c: &[f64; 3], s: &Sample| {
        (f64::from(s.at[0]) - c[0]).hypot(f64::from(s.at[1]) - c[1]) - c[2]
    };
    let mut best = (0, [0.0; 3]);
    for k in 0..300 {
        // The order of the points is random already.
        let three =
            [k * 7, k * 11 + n / 3, k * 13 + 2 * n / 3].map(|k| points[k % n].at.map(f64::from));
        let Some(c) = circle_through(three).filter(|c| (0.04..1.5).contains(&c[2])) else {
            continue;
        };
        let on = points
            .iter()
            .step_by(n.div_ceil(400))
            .filter(|s| off(&c, s).abs() < NEAR)
            .count();
        if on > best.0 {
            best = (on, c);
        }
    }
    let on = points
        .iter()
        .filter(|s| off(&best.1, s).abs() < NEAR)
        .count();
    (on * 2 > n).then(|| circle(points, best.1, true)).flatten()
}

/// Center and radius of the circle through three points.
fn circle_through([a, b, c]: [[f64; 2]; 3]) -> Option<[f64; 3]> {
    let [bx, by, cx, cy] = [b[0] - a[0], b[1] - a[1], c[0] - a[0], c[1] - a[1]];
    let d = 2.0 * (bx * cy - by * cx);
    if d.abs() < 1e-7 {
        return None;
    }
    let [bb, cc] = [bx * bx + by * by, cx * cx + cy * cy];
    let (x, y) = ((cy * bb - by * cc) / d, (bx * cc - cx * bb) / d);
    Some([a[0] + x, a[1] + y, x.hypot(y)])
}

/// Center and radius of the circle through the points, from a first guess.
fn circle(points: &[Sample], guess: [f64; 3], free: bool) -> Option<[f64; 3]> {
    let radii = 0.003..=(1.2 * guess[2]).max(0.05);
    if points.len() < 12 {
        return None;
    }
    let mut c = guess;
    // Stray points beside thin things are common, so it ends strict.
    for limit in [0.02, 0.014, 0.01, 0.007, 0.005, 0.004, 0.004] {
        let mut a = [[0.0; 3]; 3];
        let mut b = [0.0; 3];
        for s in points {
            let d = [0, 1].map(|i| f64::from(s.at[i]) - c[i]);
            let rho = d[0].hypot(d[1]).max(1e-6);
            let off = rho - c[2];
            let w = crate::cylinder::fade(off, limit);
            let g = [d[0] / rho, d[1] / rho, if free { 1.0 } else { 0.0 }];
            for i in 0..3 {
                b[i] += w * g[i] * off;
                for k in 0..3 {
                    a[i][k] += w * g[i] * g[k];
                }
            }
        }
        // Without points all around, it should not run away.
        let hold = 0.01 * points.len() as f64;
        for (i, row) in a.iter_mut().enumerate() {
            row[i] += if i == 2 && !free { 1.0 } else { hold };
        }
        let step = crate::cylinder::solve(a, b)?;
        for i in 0..3 {
            c[i] += step[i].clamp(-0.01, 0.01);
        }
        c[2] = c[2].clamp(*radii.start(), *radii.end());
    }
    c.iter().all(|v| v.is_finite()).then_some(c)
}
