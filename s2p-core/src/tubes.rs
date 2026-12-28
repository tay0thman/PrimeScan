//! Finds straight pieces of round pipe in one thinned tile.
//!
//! Around every spot where the surface curves, the directions of the points
//! give the axis and the radius of a possible pipe. It is then followed in
//! both directions for as long as the scan supports it.

use crate::cylinder::{fade, longest_arc, Correction, Cylinder, Place, SIDES};
use crate::geom::{across, add, cross, dot, mul, sub, unit, V3};
use crate::normal::eigen;
use crate::profile::{Profile, BEYOND};
use crate::rng::Rng;

/// Radii looked for. Wider than what is reported, so that a pipe is not cut
/// off by a first guess that is slightly wrong.
pub(crate) const RADII: [f64; 2] = [0.018, 0.34];
/// Edge of the cells that points are sorted into.
const CELL: f64 = 0.05;
/// Distance from the surface at which a point still belongs to it.
const NEAR: f64 = 0.006;
/// Pipes are followed in steps of this length.
pub(crate) const SLICE: f64 = 0.05;
/// Longest stretch without points inside one tile, as behind a hanger.
const MAX_GAP: f64 = 0.3;
/// How far the averages of the sides may lie from a circle, typically. The
/// noise of single points does not matter.
const MAX_SHAPE_M: f64 = 0.0018;

/// A straight piece of pipe between two distances along its axis.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Tube {
    pub line: Cylinder,
    pub from: f64,
    pub to: f64,
}

impl Tube {
    pub fn length(&self) -> f64 {
        self.to - self.from
    }

    pub fn ends(&self) -> [V3; 2] {
        [self.line.point(self.from), self.line.point(self.to)]
    }

    /// Whether a guess is a part of this one.
    fn includes(&self, guess: &Cylinder) -> bool {
        let at = self.line.place(guess.origin);
        at.t > self.from
            && at.t < self.to
            && at.rho < 0.015
            && (guess.radius / self.line.radius - 1.0).abs() < 0.2
            && dot(guess.axis, self.line.axis).abs() > 0.98
    }
}

/// A thinned point: position relative to the block, and direction.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Spot {
    pub p: [f32; 3],
    /// Zero if unknown.
    pub n: [f32; 3],
}

/// Surroundings that deviate more from a plane do not give a direction: they
/// are an edge, or a thin pipe with few points on it.
pub(crate) const MAX_SPREAD_M: f64 = 0.005;

impl Spot {
    fn at(&self) -> V3 {
        self.p.map(f64::from)
    }

    fn direction(&self) -> Option<V3> {
        (self.n != [0.0; 3]).then(|| self.n.map(f64::from))
    }
}

/// The points of a cube with some space around it, sorted into cells.
pub(crate) struct Block {
    spots: Vec<Spot>,
    /// First spot of every cell, and the end of the last one.
    first: Vec<u32>,
    /// Lowest corner, and cells along each edge.
    lo: f64,
    n: usize,
    /// Part of the block in which searches start.
    core: f64,
    /// Directions most pipes follow.
    main: Vec<V3>,
}

/// What a slice of a pipe looks like in the scan.
#[derive(Clone, Copy, Debug, Default)]
struct Slice {
    sides: u32,
    on: u32,
    inside: u32,
}

impl Slice {
    /// Points on enough sides, and nothing where the pipe should be.
    fn holds(&self) -> bool {
        self.sides.count_ones() >= 3 && self.on >= 4 && 3 * self.inside <= self.on
    }
}

impl Block {
    /// A cube from 0 to `core` with `margin` around it.
    pub fn new(spots: Vec<Spot>, core: f64, margin: f64, main: Vec<V3>) -> Self {
        let lo = -margin;
        let n = ((core + 2.0 * margin) / CELL).ceil() as usize;
        let cell = |s: &Spot| {
            let c =
                s.p.map(|v| (((f64::from(v) - lo) / CELL) as usize).min(n - 1));
            (c[0] * n + c[1]) * n + c[2]
        };
        let mut first = vec![0u32; n * n * n + 1];
        for s in &spots {
            first[cell(s) + 1] += 1;
        }
        for i in 1..first.len() {
            first[i] += first[i - 1];
        }
        let mut next = first.clone();
        let mut sorted = spots.clone();
        for s in &spots {
            let c = cell(s);
            sorted[next[c] as usize] = *s;
            next[c] += 1;
        }
        Self {
            spots: sorted,
            first,
            lo,
            n,
            core,
            main,
        }
    }

    fn cell_spots(&self, c: usize) -> std::ops::Range<usize> {
        self.first[c] as usize..self.first[c + 1] as usize
    }

    /// Calls `each` for all points of the cells that touch the given box.
    fn within(&self, lo: V3, hi: V3, mut each: impl FnMut(usize, &Spot)) {
        let last = self.n as f64 - 1.0;
        let cell = |v: f64| ((v - self.lo) / CELL).floor();
        let (a, b) = (lo.map(cell), hi.map(cell));
        if (0..3).any(|i| b[i] < 0.0 || a[i] > last) {
            return;
        }
        let a = a.map(|v| v.max(0.0) as usize);
        let b = b.map(|v| v.min(last) as usize);
        for x in a[0]..=b[0] {
            for y in a[1]..=b[1] {
                let row = (x * self.n + y) * self.n;
                // Cells along z are neighbors in memory.
                let range = self.first[row + a[2]] as usize..self.first[row + b[2] + 1] as usize;
                for i in range {
                    each(i, &self.spots[i]);
                }
            }
        }
    }

    /// Calls `each` for the points up to `beyond` outside a stretch of pipe,
    /// and for those inside it.
    fn along(
        &self,
        c: &Cylinder,
        from: f64,
        to: f64,
        beyond: f64,
        mut each: impl FnMut(usize, &Spot, Place),
    ) {
        const PART: f64 = 0.2;
        let reach = c.radius + beyond;
        let parts = ((to - from) / PART).ceil().max(1.0) as usize;
        let step = (to - from) / parts as f64;
        for k in 0..parts {
            let (t0, t1) = (from + k as f64 * step, from + (k + 1) as f64 * step);
            let (a, b) = (c.point(t0), c.point(t1));
            // How far a disc square to the axis reaches along each direction.
            let wide = c.axis.map(|v| reach * (1.0 - v * v).max(0.0).sqrt());
            let lo = [0, 1, 2].map(|i| a[i].min(b[i]) - wide[i]);
            let hi = [0, 1, 2].map(|i| a[i].max(b[i]) + wide[i]);
            self.within(lo, hi, |i, s| {
                let at = c.place(s.at());
                if at.rho < reach && at.t >= t0 && at.t < t1 {
                    each(i, s, at);
                }
            });
        }
    }

    /// All pieces of pipe that touch the core of the block.
    pub fn tubes(&self) -> Vec<Tube> {
        let mut used = vec![false; self.spots.len()];
        let mut guesses = self.guesses();
        guesses.sort_by(|a, b| b.0.total_cmp(&a.0));
        let mut found = vec![];
        // Corners and beams give the same wrong guess all along their length.
        let mut wrong: Vec<Tube> = vec![];
        for (_, cell, guess) in guesses {
            let mine = self.cell_spots(cell);
            let free = mine.clone().filter(|&i| !used[i]).count();
            if 2 * free < mine.len() || wrong.iter().any(|w| w.includes(&guess)) {
                continue;
            }
            let Some(tube) = self.follow(guess) else {
                continue;
            };
            if !self.check(&tube) {
                wrong.push(tube);
                continue;
            }
            self.along(&tube.line, tube.from, tube.to, 0.008, |i, _, _| {
                used[i] = true;
            });
            found.push(tube);
        }
        found
    }

    /// A possible pipe for every cell where the surface curves, with a score.
    fn guesses(&self) -> Vec<(f64, usize, Cylinder)> {
        let n = self.n;
        // Sums of direction times direction per cell.
        let turns: Vec<[f32; 6]> = (0..n * n * n)
            .map(|c| {
                let mut m = [0.0f32; 6];
                for s in &self.spots[self.cell_spots(c)] {
                    let [x, y, z] = s.n;
                    for (m, v) in m.iter_mut().zip([x * x, x * y, x * z, y * y, y * z, z * z]) {
                        *m += v;
                    }
                }
                m
            })
            .collect();
        let rim = (-self.lo / CELL).round() as usize;
        let core = rim..(rim + (self.core / CELL).round() as usize).min(n - 1);
        let mut guesses = vec![];
        let mut picked = vec![];
        for x in core.clone() {
            for y in core.clone() {
                for z in core.clone() {
                    let cell = (x * n + y) * n + z;
                    if self.cell_spots(cell).len() < 3 {
                        continue;
                    }
                    let mut m = [0.0f32; 6];
                    for i in x - 1..=x + 1 {
                        for j in y - 1..=y + 1 {
                            for k in z - 1..=z + 1 {
                                let t = &turns[(i * n + j) * n + k];
                                m.iter_mut().zip(t).for_each(|(m, t)| *m += t);
                            }
                        }
                    }
                    let mine = &self.spots[self.cell_spots(cell)];
                    let vague = mine.iter().filter(|s| s.direction().is_none()).count();
                    if !curved(m) && 2 * vague < mine.len() {
                        continue;
                    }
                    let mut best: Option<(f64, Cylinder)> = None;
                    for reach in [1, 2] {
                        self.pick([x, y, z], reach, &mut picked);
                        let guess = local_guess(&picked, &self.main, cell as u64);
                        if let Some(g) = guess {
                            if best.is_none_or(|b| g.0 > b.0) {
                                best = Some(g);
                            }
                        }
                    }
                    if let Some((score, guess)) = best {
                        guesses.push((score, cell, guess));
                    }
                }
            }
        }
        guesses
    }

    /// An even selection of the points around a cell.
    fn pick(&self, [x, y, z]: [usize; 3], reach: usize, out: &mut Vec<Spot>) {
        const MOST: usize = 160;
        out.clear();
        let n = self.n;
        let range = |v: usize| v.saturating_sub(reach)..(v + reach + 1).min(n);
        let rows = range(x).flat_map(|i| range(y).map(move |j| (i * n + j) * n));
        let (a, b) = (range(z).start, range(z).end);
        let rows = rows.map(|r| self.first[r + a] as usize..self.first[r + b] as usize);
        let total: usize = rows.clone().map(|r| r.len()).sum();
        let step = total.div_ceil(MOST).max(1);
        let mut skip = 0;
        for r in rows {
            let len = r.len();
            out.extend(r.skip(skip).step_by(step).map(|i| self.spots[i]));
            // Continue the same rhythm in the next row.
            skip = if skip >= len {
                skip - len
            } else {
                (step - (len - skip) % step) % step
            };
        }
    }

    /// Follows a guess along its axis and improves it on the way.
    fn follow(&self, guess: Cylinder) -> Option<Tube> {
        let (mut c, mut from, mut to) = (guess, -0.08, 0.08);
        for round in 0..10 {
            for step in 0..3 {
                // Start tolerant, then keep to the surface.
                let near = if round == 0 && step == 0 { 0.009 } else { NEAR };
                let mut sums = Correction::default();
                let mut count = 0;
                self.along(&c, from, to, near, |_, s, at| {
                    let off = at.rho - c.radius;
                    let fits = fits(s, c.outward(&at));
                    if off.abs() < near && fits {
                        sums.add(&at, off, fade(off, near));
                        count += 1;
                    }
                });
                if count < 15 {
                    return None;
                }
                c = sums.apply(&c)?;
                if c.radius < RADII[0] || c.radius > RADII[1] {
                    return None;
                }
            }
            // Most guesses are corners and edges. Do not follow those.
            if round == 0 && self.is_flat_sided(&c, from, to) {
                return None;
            }
            let more = (to - from).max(0.2);
            let (a, b) = self.supported(&c, from - more, to + more, (from + to) / 2.0)?;
            let grown = (from - a).max(b - to);
            // Keep the origin in the middle, where the fit is most stable.
            let mid = (a + b) / 2.0;
            c = c.moved_to(mid);
            (from, to) = (a - mid, b - mid);
            if grown < SLICE / 2.0 {
                break;
            }
        }
        Some(Tube { line: c, from, to })
    }

    fn slices(&self, c: &Cylinder, from: f64, n: usize) -> Vec<Slice> {
        let mut slices = vec![Slice::default(); n];
        self.along(c, from, from + n as f64 * SLICE, NEAR, |_, s, at| {
            let i = (((at.t - from) / SLICE) as usize).min(n - 1);
            let off = at.rho - c.radius;
            if off.abs() < NEAR {
                let fits = fits(s, c.outward(&at));
                if fits {
                    slices[i].on += 1;
                    slices[i].sides |= 1 << at.sector();
                }
            } else if off < -2.0 * NEAR {
                slices[i].inside += 1;
            }
        });
        slices
    }

    /// The stretch around `middle` that looks like this pipe.
    fn supported(&self, c: &Cylinder, from: f64, to: f64, middle: f64) -> Option<(f64, f64)> {
        let n = ((to - from) / SLICE).round().max(1.0) as usize;
        let slices = self.slices(c, from, n);
        let gap = (MAX_GAP / SLICE) as usize;
        let start = (((middle - from) / SLICE) as usize).min(n - 1);
        // The first slice may just be behind a hanger.
        let near = |i: &usize| i.abs_diff(start) <= 2 && slices[*i].holds();
        let start = (0..n).filter(near).min_by_key(|i| i.abs_diff(start))?;
        let reach = |slices: &mut dyn Iterator<Item = &Slice>| {
            let (mut last, mut empty) = (0, 0);
            for (i, s) in slices.enumerate() {
                if s.holds() {
                    (last, empty) = (i, 0);
                } else {
                    empty += 1;
                    if empty > gap {
                        break;
                    }
                }
            }
            last
        };
        let up = reach(&mut slices[start..].iter());
        let down = reach(&mut slices[..=start].iter().rev());
        let at = |i: usize| from + i as f64 * SLICE;
        Some((at(start - down), at(start + up + 1)))
    }

    fn is_flat_sided(&self, c: &Cylinder, from: f64, to: f64) -> bool {
        let mut profile = Profile::new(c.radius);
        self.along(c, from, to, BEYOND, |_, _, at| {
            profile.add(&at, at.rho - c.radius);
        });
        profile.is_flat_sided()
    }

    /// Whether the whole piece is convincing.
    fn check(&self, &Tube { line: c, from, to }: &Tube) -> bool {
        /// Longer pieces need less of the circle.
        const LONG: f64 = 1.0;
        let c = &c;
        let n = ((to - from) / SLICE).round().max(1.0) as usize;
        if n < 3 {
            return false;
        }
        let slices = self.slices(c, from, n);
        let good: Vec<&Slice> = slices.iter().filter(|s| s.holds()).collect();
        if 2 * good.len() < n {
            return false;
        }
        // Sides that show up in many slices, not just here and there.
        let often = |i: usize| good.iter().filter(|s| s.sides >> i & 1 == 1).count();
        let sides = (0..SIDES)
            .filter(|&i| 3 * often(i) >= good.len())
            .fold(0u32, |all, i| all | 1 << i);
        let arc = longest_arc(sides);
        let least = if to - from >= LONG { 5 } else { 6 };
        if arc < least {
            return false;
        }
        // On a pipe, the direction turns as much as the position does. On flat
        // pieces that happen to touch the circle, it does not turn.
        let (mut turn2, mut count) = (0.0, 0.0f64);
        let mut offs = [(0.0, 0.0f64); SIDES];
        self.along(c, from, to, NEAR, |_, s, at| {
            let off = at.rho - c.radius;
            if off.abs() < NEAR && fits(s, c.outward(&at)) {
                let o = &mut offs[at.sector()];
                (o.0, o.1) = (o.0 + off, o.1 + 1.0);
                if let Some(d) = s.direction() {
                    turn2 += 1.0 - dot(d, c.outward(&at)).powi(2).min(1.0);
                    count += 1.0;
                }
            }
        });
        if self.is_flat_sided(c, from, to) {
            return false;
        }
        let shape = offs
            .iter()
            .enumerate()
            .filter(|(i, _)| sides >> i & 1 == 1)
            .map(|(_, o)| (o.0 / o.1.max(1.0)).powi(2))
            .sum::<f64>()
            / f64::from(sides.count_ones().max(1));
        shape.sqrt() < MAX_SHAPE_M && (turn2 / count.max(1.0)).sqrt() < 0.2
    }
}

/// Whether directions with these sums differ enough to be a curved surface.
fn curved(m: [f32; 6]) -> bool {
    /// About 6 degrees around the average.
    const LEAST: f64 = 0.01;
    let [xx, xy, xz, yy, yz, zz] = m.map(f64::from);
    let sum = xx + yy + zz;
    if sum < 12.0 {
        return false;
    }
    // Sum of the products of two eigenvalues: at least the largest times the
    // second, where the largest is at least a third of the sum.
    let pairs = xx * yy - xy * xy + xx * zz - xz * xz + yy * zz - yz * yz;
    pairs > LEAST * sum * sum
}

/// The pipe that fits best to a few points, with a score. `main` holds the
/// directions most pipes in the building follow.
fn local_guess(spots: &[Spot], main: &[V3], seed: u64) -> Option<(f64, Cylinder)> {
    let count = spots.len() as f64;
    if spots.len() < 12 {
        return None;
    }
    let mut center = [0.0; 3];
    for s in spots {
        center = add(center, s.at());
    }
    let center = mul(center, 1.0 / count);
    let (mut turns, mut spread) = ([[0.0; 3]; 3], [[0.0; 3]; 3]);
    let mut known = 0;
    for s in spots {
        let d = sub(s.at(), center);
        known += usize::from(s.direction().is_some());
        for i in 0..3 {
            for j in 0..3 {
                turns[i][j] += f64::from(s.n[i]) * f64::from(s.n[j]);
                spread[i][j] += d[i] * d[j];
            }
        }
    }
    let mut rng = Rng::new(seed);
    let mut best: Option<(f64, Cylinder)> = None;
    let mut attempt = |axis: V3, tries: usize, rng: &mut Rng| {
        if let Some(g) = try_axis(spots, center, axis, tries, rng) {
            if best.is_none_or(|b| g.0 > b.0) {
                best = Some(g);
            }
        }
    };
    let column = |v: &[V3; 3], k: usize| [0, 1, 2].map(|row| v[row][k]);
    if known >= 12 {
        // On a pipe, all directions are square to the axis.
        let (values, vectors) = eigen(turns);
        let least = (0..3).min_by(|&a, &b| values[a].total_cmp(&values[b]))?;
        attempt(column(&vectors, least), 24, &mut rng);
        // Other surfaces nearby can spoil that. Two points of the pipe are
        // enough to get it back.
        for _ in 0..8 {
            let mut any = || spots[rng.below(spots.len() as u64) as usize].direction();
            let (Some(a), Some(b)) = (any(), any()) else {
                continue;
            };
            let axis = cross(a, b);
            if dot(axis, axis) > 0.15 {
                attempt(unit(axis), 8, &mut rng);
            }
        }
    }
    if 2 * known < spots.len() {
        // A thin pipe with few points: it is longer than wide.
        let (values, vectors) = eigen(spread);
        let most = (0..3).max_by(|&a, &b| values[a].total_cmp(&values[b]))?;
        attempt(column(&vectors, most), 24, &mut rng);
        for &axis in main {
            attempt(axis, 16, &mut rng);
        }
    }
    best
}

/// A point in the plane square to an axis.
#[derive(Clone, Copy)]
struct Flat {
    x: f64,
    y: f64,
    /// Direction in that plane, if known.
    turn: Option<[f64; 2]>,
}

/// Center and radius of a circle through two points along their directions, or
/// else through three points.
fn circle(a: Flat, b: Flat, c: Flat) -> Option<[f64; 3]> {
    let (dx, dy) = (b.x - a.x, b.y - a.y);
    if let (Some([ax, ay]), Some([bx, by])) = (a.turn, b.turn) {
        // Lines along the two directions meet in the center.
        let det = ax * by - ay * bx;
        if det.abs() < 0.2 {
            return None;
        }
        let s = (dx * by - dy * bx) / det;
        let t = (dx * ay - dy * ax) / det;
        let r = (s.abs() + t.abs()) / 2.0;
        let same = (s.abs() - t.abs()).abs() < 0.004 + 0.06 * r;
        return same.then_some([a.x + s * ax, a.y + s * ay, r]);
    }
    let (ex, ey) = (c.x - a.x, c.y - a.y);
    let det = 2.0 * (dx * ey - dy * ex);
    // Too close to a line, or to each other.
    if det.abs() < 0.0004 {
        return None;
    }
    let (d2, e2) = (dx * dx + dy * dy, ex * ex + ey * ey);
    let (x, y) = ((ey * d2 - dy * e2) / det, (dx * e2 - ex * d2) / det);
    Some([a.x + x, a.y + y, x.hypot(y)])
}

/// The best circle among points seen along `axis`.
fn try_axis(
    spots: &[Spot],
    center: V3,
    axis: V3,
    tries: usize,
    rng: &mut Rng,
) -> Option<(f64, Cylinder)> {
    const NEAR: f64 = 0.004;
    let (side, up) = across(axis);
    let flat: Vec<Flat> = spots
        .iter()
        .filter_map(|s| {
            let turn = match s.direction() {
                Some(n) if dot(n, axis).abs() > 0.35 => return None,
                Some(n) => {
                    let (a, b) = (dot(n, side), dot(n, up));
                    let l = a.hypot(b);
                    Some([a / l, b / l])
                }
                None => None,
            };
            let d = sub(s.at(), center);
            Some(Flat {
                x: dot(d, side),
                y: dot(d, up),
                turn,
            })
        })
        .collect();
    if flat.len() < 12 {
        return None;
    }
    let mut best: Option<(f64, [f64; 3])> = None;
    for _ in 0..tries {
        let mut any = || flat[rng.below(flat.len() as u64) as usize];
        let Some([cx, cy, r]) = circle(any(), any(), any()) else {
            continue;
        };
        if r < RADII[0] || r > RADII[1] {
            continue;
        }
        let (mut on, mut inside, mut sides) = (0u32, 0u32, 0u32);
        for f in &flat {
            let (u, v) = (f.x - cx, f.y - cy);
            let rho = u.hypot(v).max(1e-9);
            if (rho - r).abs() < NEAR {
                let fits = |[a, b]: [f64; 2]| (u * a + v * b).abs() > 0.92 * rho;
                if f.turn.is_none_or(fits) {
                    on += 1;
                    let turn = v.atan2(u) / std::f64::consts::TAU;
                    let k = (turn.rem_euclid(1.0) * SIDES as f64) as usize;
                    sides |= 1 << k.min(SIDES - 1);
                }
            } else if rho < r - 2.0 * NEAR {
                inside += 1;
            }
        }
        let arc = longest_arc(sides);
        if on < 10 || arc < 3 || 4 * inside > on {
            continue;
        }
        let score = f64::from(arc.min(12)) + 6.0 * f64::from(on) / flat.len() as f64
            - 6.0 * f64::from(inside) / f64::from(on);
        if best.is_none_or(|b| score > b.0) {
            best = Some((score, [cx, cy, r]));
        }
    }
    let (score, [x, y, r]) = best?;
    let origin = add(center, add(mul(side, x), mul(up, y)));
    Some((score, Cylinder::new(origin, axis, r)))
}

/// Whether the surface at a point may face `outward` there.
fn fits(s: &Spot, outward: V3) -> bool {
    /// Cosine of the largest difference: 25 degrees.
    const COS: f64 = 0.906;
    s.direction().is_none_or(|n| dot(n, outward).abs() > COS)
}
