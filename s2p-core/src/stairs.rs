//! Stairs: treads one above the other at even steps, and the landings where
//! they end. What a tread hides is told by the edges of the steps.

use crate::elements::{Element, Fit, Shape, Size};
use crate::fit::{is_backward, METHOD};
use crate::geom::{add, dot, mul, sub, V3};
use crate::hung::Scene;
use crate::items::ItemType;
use crate::near::Near;
use std::collections::HashMap;

/// Edge of the cells in which treads are collected.
const CELL: f64 = 0.05;
/// Rise and run of a step.
const RISE: [f64; 2] = [0.1, 0.235];
const RUN: [f64; 2] = [0.19, 0.42];
/// Deeper ones are landings.
const DEEPEST: f64 = 0.55;
/// Width of a flight.
const WIDE: [f64; 2] = [0.5, 6.0];
/// Fewer steps are something else.
const LEAST: usize = 3;
/// Thickness of a tread of which only the top is seen.
const PLATE: f64 = 0.04;

/// A level surface: its place along the two main directions, and its height.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Patch {
    pub lo: [f64; 2],
    pub hi: [f64; 2],
    pub z: f64,
    /// Share of the rectangle that is there.
    pub full: f64,
}

/// Steps going up along a direction: axis 0 or 1, and its sign.
#[derive(Clone, Debug)]
struct Flight {
    k: usize,
    sign: f64,
    /// Front edge and top of the first step.
    front: f64,
    z: f64,
    rise: f64,
    run: f64,
    /// Sides, along the other axis.
    side: [f64; 2],
    steps: usize,
    /// Steps of which a tread or an edge was seen.
    seen: Vec<bool>,
    closed: bool,
    patches: Vec<usize>,
}

/// Directions seen from above that the search follows.
pub(crate) struct Frame {
    pub axes: [V3; 2],
}

impl Frame {
    pub fn local(&self, p: V3) -> [f64; 2] {
        self.axes.map(|a| dot(a, p))
    }

    pub fn world(&self, q: [f64; 2], z: f64) -> V3 {
        let p = add(mul(self.axes[0], q[0]), mul(self.axes[1], q[1]));
        [p[0], p[1], z]
    }

    /// Calls `each` with points in a box along the directions: distances and
    /// height.
    fn points(&self, near: &Near, lo: [f64; 3], hi: [f64; 3], mut each: impl FnMut([f64; 3], f64)) {
        let mut a = [f64::INFINITY; 2];
        let mut b = [f64::NEG_INFINITY; 2];
        for c in 0..4 {
            let q = [[lo[0], hi[0]][c % 2], [lo[1], hi[1]][c / 2]];
            let p = self.world(q, 0.0);
            for i in 0..2 {
                a[i] = a[i].min(p[i]);
                b[i] = b[i].max(p[i]);
            }
        }
        near.in_box([a[0], a[1], lo[2]], [b[0], b[1], hi[2]], |p, n| {
            let q = self.local(p);
            let q = [q[0], q[1], p[2]];
            if (0..3).all(|i| q[i] >= lo[i] && q[i] <= hi[i]) {
                each(q, f64::from(n[2]).abs());
            }
        });
    }
}

/// Stairs between two heights.
pub(crate) fn stairs(
    near: &Near,
    scene: &Scene,
    frame: &Frame,
    patches: &[Patch],
    heights: [f64; 2],
) -> Vec<Element> {
    let mut flights: Vec<Flight> = vec![];
    let mut used = vec![false; patches.len()];
    while let Some(f) = longest(patches, &used) {
        for i in &f.patches {
            used[*i] = true;
        }
        if let Some(mut f) = grown(near, frame, f, patches, heights) {
            // The ground is not its first step.
            if f.steps > 2 && f.is_level_before(near, frame, f.z) {
                f.shorten();
            }
            // The same steps, one side of the rail or the other.
            let twin = flights.iter().any(|o| {
                o.k == f.k
                    && (o.z - f.z).abs() < 2.0 * f.rise
                    && (o.front - f.front).abs() < 2.0 * f.run
                    && o.side[0] < f.side[1]
                    && f.side[0] < o.side[1]
            });
            if !twin {
                flights.push(f);
            }
        }
    }
    let mut out = vec![];
    let starts = |f: &Flight| starts_on(near, scene, frame, f, &flights, heights[0]);
    for f in flights.iter().filter(|f| starts(f)) {
        let landing = landing(near, frame, f, patches);
        out.push(flight(scene, frame, f));
        if let Some(e) = landing.map(|l| plate(scene, frame, &l)) {
            out.push(e);
        }
    }
    out
}

/// Level surfaces of the size of a step or more.
pub(crate) fn patches(near: &Near, frame: &Frame, [low, high]: [f64; 2]) -> Vec<Patch> {
    /// Rougher or sloped ones are something else.
    const LEVEL: f32 = 0.95;
    let mut cells: HashMap<[i32; 2], Vec<(f64, u32)>> = HashMap::new();
    for (p, n) in near.all() {
        if n[2].abs() < LEVEL || p[2] < low + 0.06 || p[2] > high {
            continue;
        }
        let c = frame.local(p).map(|v| (v / CELL).floor() as i32);
        let list = cells.entry(c).or_default();
        match list
            .iter_mut()
            .find(|q| (q.0 / f64::from(q.1) - p[2]).abs() < 0.015)
        {
            Some(q) => *q = (q.0 + p[2], q.1 + 1),
            None => list.push((p[2], 1)),
        }
    }
    let mut open_cells: HashMap<[i32; 2], Vec<Option<f64>>> = cells
        .into_iter()
        .map(|(c, l)| {
            let flat = l.iter().filter(|q| q.1 >= 3);
            (c, flat.map(|q| Some(q.0 / f64::from(q.1))).collect())
        })
        .collect();
    let mut keys: Vec<[i32; 2]> = open_cells.keys().copied().collect();
    keys.sort_unstable();
    let mut out = vec![];
    for first in keys {
        for i in 0..open_cells[&first].len() {
            let Some(z) = open_cells.get_mut(&first).and_then(|l| l[i].take()) else {
                continue;
            };
            let mut own = vec![(first, z)];
            let mut k = 0;
            while k < own.len() {
                let (c, z) = own[k];
                k += 1;
                for d in [[1, 0], [0, 1], [-1, 0], [0, -1]] {
                    let next = [c[0] + d[0], c[1] + d[1]];
                    for q in open_cells.get_mut(&next).into_iter().flatten() {
                        if q.is_some_and(|v| (v - z).abs() < 0.012) {
                            own.extend(q.take().map(|v| (next, v)));
                        }
                    }
                }
            }
            out.extend(patch(&own));
        }
    }
    out
}

/// The rectangle around most of the cells.
fn patch(own: &[([i32; 2], f64)]) -> Option<Patch> {
    if own.len() < 8 {
        return None;
    }
    let mut lo = [0.0; 2];
    let mut hi = [0.0; 2];
    for i in 0..2 {
        let mut rows: HashMap<i32, usize> = HashMap::new();
        for (c, _) in own {
            *rows.entry(c[i]).or_default() += 1;
        }
        let most = rows.values().max().copied().unwrap_or(0);
        let full = || rows.iter().filter(|(_, n)| 4 * **n > most).map(|r| *r.0);
        lo[i] = f64::from(full().min()?) * CELL;
        hi[i] = f64::from(full().max()? + 1) * CELL;
    }
    let mut z: Vec<f64> = own.iter().map(|c| c.1).collect();
    z.sort_by(f64::total_cmp);
    let area = (hi[0] - lo[0]) * (hi[1] - lo[1]);
    Some(Patch {
        lo,
        hi,
        z: z[z.len() / 2],
        full: own.len() as f64 * CELL * CELL / area,
    })
}

/// Whether the second patch can be the next step after the first one, going up
/// along a direction. Returns rise and run.
fn step(a: &Patch, b: &Patch, k: usize, sign: f64) -> Option<(f64, f64)> {
    let rise = b.z - a.z;
    let front = |p: &Patch| if sign > 0.0 { p.lo[k] } else { -p.hi[k] };
    let back = |p: &Patch| if sign > 0.0 { p.hi[k] } else { -p.lo[k] };
    // One of them may be hidden in part.
    let run = front(b) - front(a);
    let run = if (RUN[0]..RUN[1]).contains(&run) {
        run
    } else {
        back(b) - back(a)
    };
    let o = 1 - k;
    let over = a.hi[o].min(b.hi[o]) - a.lo[o].max(b.lo[o]);
    let wide = |p: &Patch| p.hi[o] - p.lo[o];
    let deep = |p: &Patch| p.hi[k] - p.lo[k];
    let fits = (RISE[0]..RISE[1]).contains(&rise)
        && (RUN[0]..RUN[1]).contains(&run)
        && over > 0.5 * wide(a).min(wide(b))
        && over > 0.3
        && deep(a) < DEEPEST
        && a.full > 0.4;
    fits.then_some((rise, run))
}

/// The longest chain of unused patches at even steps.
fn longest(patches: &[Patch], used: &[bool]) -> Option<Flight> {
    let mut order: Vec<usize> = (0..patches.len()).filter(|i| !used[*i]).collect();
    order.sort_by(|a, b| patches[*a].z.total_cmp(&patches[*b].z));
    let mut best: Option<(Vec<usize>, usize, f64)> = None;
    for k in 0..2 {
        for sign in [1.0, -1.0] {
            // The best chain that ends at each patch.
            let mut chains: HashMap<usize, (Vec<usize>, f64, f64)> = HashMap::new();
            for (n, &i) in order.iter().enumerate() {
                let p = &patches[i];
                let from = order.partition_point(|j| patches[*j].z < p.z - RISE[1]);
                let mut top: Option<(Vec<usize>, f64, f64)> = None;
                for &j in &order[from..n] {
                    let Some((rise, run)) = step(&patches[j], p, k, sign) else {
                        continue;
                    };
                    let mut list = vec![j];
                    if let Some((c, r, s)) = chains.get(&j) {
                        if (r - rise).abs() < 0.025 && (s - run).abs() < 0.075 {
                            list.clone_from(c);
                        }
                    }
                    if top.as_ref().is_none_or(|t| list.len() + 1 > t.0.len()) {
                        list.push(i);
                        top = Some((list, rise, run));
                    }
                }
                if let Some(t) = top {
                    chains.insert(i, t);
                }
            }
            for (c, ..) in order.iter().filter_map(|i| chains.get(i)) {
                if best.as_ref().is_none_or(|b| c.len() > b.0.len()) {
                    best = Some((c.clone(), k, sign));
                }
            }
        }
    }
    let (mut chain, k, sign) = best.filter(|b| b.0.len() >= LEAST)?;
    // The last one can be a landing.
    let last = &patches[chain[chain.len() - 1]];
    if last.hi[k] - last.lo[k] > DEEPEST {
        chain.pop();
    }
    let own: Vec<&Patch> = chain.iter().map(|i| &patches[*i]).collect();
    let n = own.len() as f64;
    // Evenly spaced heights and edges, by least squares.
    let mean = (n - 1.0) / 2.0;
    let spread: f64 = (0..own.len()).map(|i| (i as f64 - mean).powi(2)).sum();
    let line = |f: &dyn Fn(&Patch) -> f64| {
        let m = own.iter().map(|p| f(p)).sum::<f64>() / n;
        let all = own.iter().enumerate();
        let s = all
            .map(|(i, p)| (i as f64 - mean) * (f(p) - m))
            .sum::<f64>()
            / spread;
        (m - s * mean, s)
    };
    let (z, rise) = line(&|p| p.z);
    let (_, by_front) = line(&|p| if sign > 0.0 { p.lo[k] } else { -p.hi[k] });
    let (_, by_back) = line(&|p| if sign > 0.0 { p.hi[k] } else { -p.lo[k] });
    let run = if (by_front - by_back).abs() < 0.02 {
        (by_front + by_back) / 2.0
    } else {
        by_front.max(by_back)
    };
    let mid = |mut v: Vec<f64>| {
        v.sort_by(f64::total_cmp);
        v[v.len() / 2]
    };
    let fronts = own.iter().enumerate().map(|(i, p)| {
        let front = if sign > 0.0 { p.lo[k] } else { -p.hi[k] };
        front - i as f64 * run
    });
    let o = 1 - k;
    // Of hidden treads, only a part of the width is there.
    let mut lo: Vec<f64> = own.iter().map(|p| p.lo[o]).collect();
    let mut hi: Vec<f64> = own.iter().map(|p| p.hi[o]).collect();
    lo.sort_by(f64::total_cmp);
    hi.sort_by(|a, b| b.total_cmp(a));
    let part = own.len() / 4;
    Some(Flight {
        k,
        sign,
        front: mid(fronts.collect()),
        z,
        rise,
        run,
        side: [lo[part], hi[part]],
        steps: own.len(),
        seen: vec![true; own.len()],
        closed: false,
        patches: chain,
    })
}

impl Flight {
    fn at(&self, along: f64) -> f64 {
        self.sign * along
    }

    /// The lowest and highest corner of a box between distances from the
    /// front of a step, heights from its top, and both sides.
    fn around(&self, step: f64, along: [f64; 2], up: [f64; 2]) -> ([f64; 3], [f64; 3]) {
        let front = self.front + step * self.run;
        let z = self.z + step * self.rise;
        let (a, b) = (self.at(front + along[0]), self.at(front + along[1]));
        let (mut lo, mut hi) = ([0.0; 3], [0.0; 3]);
        (lo[self.k], hi[self.k]) = (a.min(b), a.max(b));
        (lo[1 - self.k], hi[1 - self.k]) = (self.side[0], self.side[1]);
        (lo[2], hi[2]) = (z + up[0], z + up[1]);
        (lo, hi)
    }

    /// Follows the edges of the steps closely, and their whole width.
    fn settle(&mut self, near: &Near, frame: &Frame) {
        const WIDTH: f64 = 0.05;
        let o = 1 - self.k;
        let mut fronts = vec![];
        let mut tops = vec![];
        let mut sides: [Vec<f64>; 2] = [vec![], vec![]];
        for k in 0..self.steps {
            let step = k as f64;
            let (mut lo, mut hi) = self.around(step, [-0.1, self.run + 0.02], [-0.02, 0.02]);
            (lo[o], hi[o]) = (lo[o] - 1.0, hi[o] + 1.0);
            let mut own: Vec<[f64; 3]> = vec![];
            frame.points(near, lo, hi, |q, up| {
                if up > 0.9 {
                    own.push([self.at(q[self.k]), q[o], q[2]]);
                }
            });
            let mut on: HashMap<i32, u32> = HashMap::new();
            for q in &own {
                *on.entry((q[1] / WIDTH).floor() as i32).or_default() += 1;
            }
            // From the middle outward, over what a post hides.
            let there = |c: i32| on.get(&c).is_some_and(|n| *n >= 3);
            let mut reach = self.side.map(|v| (v / WIDTH).floor() as i32);
            for (r, s) in reach.iter_mut().zip([-1, 1]) {
                while let Some(d) = (1..=4).find(|d| there(*r + s * d)) {
                    *r += s * d;
                }
            }
            own.retain(|q| {
                let c = (q[1] / WIDTH).floor() as i32;
                (reach[0]..=reach[1]).contains(&c)
            });
            if own.len() < 25 {
                continue;
            }
            let q = |i: usize, s: f64| {
                let mut v: Vec<f64> = own.iter().map(|p| p[i]).collect();
                v.sort_by(f64::total_cmp);
                v[((v.len() - 1) as f64 * s).round() as usize]
            };
            fronts.push((step, q(0, 0.02)));
            tops.push((step, q(2, 0.5)));
            sides[0].push(q(1, 0.005));
            sides[1].push(-q(1, 0.995));
        }
        if fronts.len() < LEAST {
            return;
        }
        if let (Some((a, run)), Some((z, rise))) = (robust(&fronts), robust(&tops)) {
            if (run - self.run).abs() < 0.08 && (rise - self.rise).abs() < 0.02 {
                (self.front, self.run) = (a, run);
                (self.z, self.rise) = (z, rise);
            }
        }
        // A part of the width can be hidden on most of the steps.
        for (i, v) in sides.iter_mut().enumerate() {
            v.sort_by(f64::total_cmp);
            let s = v[v.len() / 4];
            self.side[i] = if i == 0 { s } else { -s };
        }
    }

    /// Whether there is level ground at a height in front of the first step.
    fn is_level_before(&self, near: &Near, frame: &Frame, z: f64) -> bool {
        const WIDTH: f64 = 0.1;
        let up = z - self.z;
        let (lo, hi) = self.around(0.0, [-0.8, -0.2], [up - 0.06, up + 0.06]);
        let count = [0, 1].map(|i| ((hi[i] - lo[i]) / WIDTH).ceil().max(1.0) as usize);
        let mut on = vec![false; count[0] * count[1]];
        frame.points(near, lo, hi, |q, up| {
            let c = [0, 1].map(|i| (((q[i] - lo[i]) / WIDTH) as usize).min(count[i] - 1));
            on[c[0] * count[1] + c[1]] |= up > 0.9;
        });
        2 * on.iter().filter(|v| **v).count() > on.len()
    }

    /// Takes the first step away.
    fn shorten(&mut self) {
        self.front += self.run;
        self.z += self.rise;
        self.steps -= 1;
        self.seen.remove(0);
    }

    /// Share of the width with points in such a box.
    fn covered(&self, near: &Near, frame: &Frame, step: f64, along: [f64; 2], up: [f64; 2]) -> f64 {
        const WIDTH: f64 = 0.05;
        let (lo, hi) = self.around(step, along, up);
        let o = 1 - self.k;
        let n = ((hi[o] - lo[o]) / WIDTH).ceil().max(1.0) as usize;
        let mut on = vec![false; n];
        frame.points(near, lo, hi, |q, _| {
            on[(((q[o] - lo[o]) / WIDTH) as usize).min(n - 1)] = true;
        });
        on.iter().filter(|v| **v).count() as f64 / n as f64
    }
}

/// Adds the steps of which only the edges are seen, up and down.
fn grown(
    near: &Near,
    frame: &Frame,
    mut f: Flight,
    patches: &[Patch],
    [low, high]: [f64; 2],
) -> Option<Flight> {
    let wide = f.side[1] - f.side[0];
    if !(WIDE[0]..WIDE[1]).contains(&wide) {
        return None;
    }
    // Room to walk: a rack or a shelf has something else right above.
    let free = (0..f.steps)
        .filter(|k| f.covered(near, frame, *k as f64, [0.05, f.run - 0.02], [0.3, 0.9]) < 0.35)
        .count();
    if 3 * free < 2 * f.steps {
        return None;
    }
    let edge = |f: &Flight, step: f64| {
        f.covered(near, frame, step, [-0.035, 0.06], [-0.055, 0.012]) > 0.45
    };
    f.settle(near, frame);
    // Down to the floor.
    while f.z - f.rise > low + 0.06 {
        let below = (1..=3).find(|k| edge(&f, -f64::from(*k)));
        let left = ((f.z - low) / f.rise - 1.0).round();
        let even = ((f.z - low) - (left + 1.0) * f.rise).abs() < 0.03;
        let n = match below {
            Some(k) => k,
            // Something stands in front of the last ones.
            None if even && (1.0..=2.0).contains(&left) => left as i32,
            None => break,
        };
        for k in (1..=n).rev() {
            f.seen.insert(0, below == Some(k));
        }
        // The nearest one that shows is the first of the inserted ones.
        f.front -= f64::from(n) * f.run;
        f.z -= f64::from(n) * f.rise;
        f.steps += n as usize;
    }
    // Up to a landing, or as far as edges show.
    loop {
        let n = f.steps as f64;
        let z = f.z + n * f.rise;
        if z > high || is_landing(near, frame, &f, n, patches) {
            break;
        }
        let Some(k) = (0..2).find(|k| edge(&f, n + f64::from(*k))) else {
            break;
        };
        if k == 1 && is_landing(near, frame, &f, n + 1.0, patches) {
            f.seen.push(false);
            f.steps += 1;
            break;
        }
        for i in 0..=k {
            f.seen.push(i == k);
        }
        f.steps += k as usize + 1;
    }
    f.settle(near, frame);
    let backs = (1..f.steps)
        .filter(|k| {
            let up = [0.05 - f.rise, -0.06];
            f.covered(near, frame, *k as f64, [-0.012, 0.05], up) > 0.4
        })
        .count();
    f.closed = 2 * backs >= f.steps - 1;
    // Nobody could walk up something that steep, or that flat.
    let slope = f.rise / f.run;
    (0.35..1.05).contains(&slope).then_some(f)
}

/// Whether a wide level surface lies where a step would be.
fn is_landing(near: &Near, frame: &Frame, f: &Flight, step: f64, patches: &[Patch]) -> bool {
    top_of(f, step, patches).is_some() || scattered(near, frame, f, step).is_some()
}

/// A landing at eye level is only seen in spots, as the look goes along it.
fn scattered(near: &Near, frame: &Frame, f: &Flight, step: f64) -> Option<Patch> {
    const WIDTH: f64 = 0.1;
    let (mut lo, mut hi) = f.around(step, [0.0, 4.0], [-0.014, 0.012]);
    let o = 1 - f.k;
    // Not what goes up along the sides.
    (lo[o], hi[o]) = (lo[o] + 0.06, hi[o] - 0.06);
    let mut on: HashMap<[i32; 2], u32> = HashMap::new();
    frame.points(near, lo, hi, |q, _| {
        let c = [f.at(q[f.k]) - f.front - step * f.run, q[o] - lo[o]];
        *on.entry(c.map(|v| (v / WIDTH) as i32)).or_default() += 1;
    });
    on.retain(|_, n| *n >= 2);
    // Without gaps along the way up.
    let mut far = 0;
    while (1..=8).any(|k| on.keys().any(|c| c[0] == far + k)) {
        far += 1;
    }
    let own = || on.keys().filter(|c| c[0] <= far);
    let long = f64::from(far + 1) * WIDTH;
    // Beyond where the next step would hide it.
    let beyond = || own().filter(|c| f64::from(c[0]) * WIDTH > f.run + 0.05);
    let across = beyond().map(|c| c[1]).max()? - beyond().map(|c| c[1]).min()? + 1;
    let wide = f64::from(across) * WIDTH > 0.5 * (hi[o] - lo[o]);
    let fits = long > 0.65 && wide && beyond().count() >= 8;
    fits.then(|| {
        let ends = [0.0, long].map(|d| f.at(f.front + step * f.run + d));
        let (mut a, mut b) = ([0.0; 2], [0.0; 2]);
        (a[f.k], b[f.k]) = (ends[0].min(ends[1]), ends[0].max(ends[1]));
        (a[o], b[o]) = (f.side[0], f.side[1]);
        Patch {
            lo: a,
            hi: b,
            z: f.z + step * f.rise,
            full: 0.3,
        }
    })
}

/// Value at 0 and slope of a line that a few wrong points do not move.
fn robust(points: &[(f64, f64)]) -> Option<(f64, f64)> {
    let mid = |mut v: Vec<f64>| {
        v.sort_by(f64::total_cmp);
        v.get(v.len() / 2).copied()
    };
    let all = points.iter().enumerate();
    let slopes = all.flat_map(|(i, a)| {
        let later = points[i + 1..].iter();
        later.map(move |b| (b.1 - a.1) / (b.0 - a.0))
    });
    let slope = mid(slopes.collect())?;
    let from = points.iter().map(|p| p.1 - slope * p.0);
    Some((mid(from.collect())?, slope))
}

fn top_of<'a>(f: &Flight, step: f64, patches: &'a [Patch]) -> Option<&'a Patch> {
    let z = f.z + step * f.rise;
    let front = f.front + step * f.run;
    let o = 1 - f.k;
    patches.iter().find(|p| {
        let (a, b) = (f.at(p.lo[f.k]), f.at(p.hi[f.k]));
        let (a, b) = (a.min(b), a.max(b));
        let over = p.hi[o].min(f.side[1]) - p.lo[o].max(f.side[0]);
        (p.z - z).abs() < 0.035
            && a < front + 0.35
            && b > front + 0.55
            && over > 0.4 * (f.side[1] - f.side[0])
            && p.full > 0.3
    })
}

/// A landing: its rectangle, top and thickness, and whether the top is seen.
struct Landing {
    lo: [f64; 2],
    hi: [f64; 2],
    top: f64,
    thickness: f64,
    seen: bool,
}

/// Whether one can get to its first step: from a floor, a landing or another
/// flight. Boxes on a shelf are steps to nowhere.
fn starts_on(
    near: &Near,
    scene: &Scene,
    frame: &Frame,
    f: &Flight,
    all: &[Flight],
    floor: f64,
) -> bool {
    let base = f.z - f.rise;
    // The lowest steps can be hidden, or a mat taken for one.
    if (base - floor).abs() < 0.8 * f.rise {
        return true;
    }
    let place = |f: &Flight, along: f64, z: f64| {
        let mut q = [0.0; 2];
        q[f.k] = f.at(along);
        q[1 - f.k] = (f.side[0] + f.side[1]) / 2.0;
        frame.world(q, z)
    };
    let no_floor = |e: usize| scene.others[e].class != ItemType::Floor;
    let before = [0.3, 0.6, 0.9].map(|d| place(f, f.front - d, base));
    if before
        .iter()
        .any(|p| scene.surfaces.nearest(*p, 0.1, no_floor).is_some())
    {
        return true;
    }
    let first = place(f, f.front, base);
    let goes_on = all.iter().any(|g| {
        let n = g.steps as f64;
        let d = sub(place(g, g.front + n * g.run, g.z + n * g.rise), first);
        // Past the landing between them.
        d[2].abs() < 0.45 && d[0].hypot(d[1]) < 3.0 && !std::ptr::eq(f, g)
    });
    if goes_on {
        return true;
    }
    // Ground that is no floor, such as a ramp.
    f.is_level_before(near, frame, base)
}

/// Where a flight ends at the top. From below, only the lower side of the
/// landing shows.
fn landing(near: &Near, frame: &Frame, f: &Flight, patches: &[Patch]) -> Option<Landing> {
    let n = f.steps as f64;
    let top = f.z + n * f.rise;
    let o = 1 - f.k;
    let front = f.front + n * f.run;
    let under = patches
        .iter()
        .filter(|p| {
            let (a, b) = (f.at(p.lo[f.k]), f.at(p.hi[f.k]));
            let (a, b) = (a.min(b), a.max(b));
            let over = p.hi[o].min(f.side[1]) - p.lo[o].max(f.side[0]);
            (0.03..0.45).contains(&(top - p.z))
                && (a - front).abs() < 0.3
                && b - a > 0.5
                && over > 0.5 * (f.side[1] - f.side[0])
                && p.full > 0.35
        })
        .max_by(|a, b| a.z.total_cmp(&b.z));
    let spots = scattered(near, frame, f, n);
    let seen = top_of(f, n, patches).or(spots.as_ref());
    let p = seen.or(under)?;
    let thickness = match (seen, under) {
        (_, Some(u)) => top - u.z,
        // Down to where its edge ends.
        (Some(_), None) => {
            let deep = (1..=8).take_while(|k| {
                let z = -0.05 * f64::from(*k);
                f.covered(near, frame, n, [-0.05, 0.08], [z, z + 0.05]) > 0.3
            });
            (deep.count() as f64 * 0.05).clamp(0.05, 0.4)
        }
        _ => 0.1,
    };
    Some(Landing {
        lo: p.lo,
        hi: p.hi,
        top: seen.map_or(top, |s| s.z),
        thickness,
        seen: seen.is_some(),
    })
}

fn element(scene: &Scene, kind: &str, shape: Shape, at: V3) -> Element {
    Element {
        detail: None,
        id: String::new(),
        class: ItemType::Stair,
        class_confidence: None,
        level: scene.level(at),
        host: None,
        connects: vec![],
        kind: Some(kind.into()),
        shape,
        parts: vec![],
        size: None,
        observed_faces: None,
        fit: None,
        unseen: vec![],
        method: METHOD.into(),
        review: None,
    }
}

/// A box across the way up, from side to side.
fn across(frame: &Frame, f: &Flight, along: [f64; 2], top: f64, thick: f64) -> Shape {
    let mut a = [0.0; 2];
    let mut b = [0.0; 2];
    let middle = f.at((along[0] + along[1]) / 2.0);
    (a[f.k], b[f.k]) = (middle, middle);
    (a[1 - f.k], b[1 - f.k]) = (f.side[0], f.side[1]);
    let z = top - thick / 2.0;
    let (start, end) = (frame.world(a, z), frame.world(b, z));
    let (start, end) = if is_backward(start, end) {
        (end, start)
    } else {
        (start, end)
    };
    Shape::Box {
        start,
        end,
        width: along[1] - along[0],
        height: thick,
        up: [0.0, 0.0, 1.0],
    }
}

fn flight(scene: &Scene, frame: &Frame, f: &Flight) -> Element {
    let mut steps = (0..f.steps).map(|k| {
        let front = f.front + k as f64 * f.run;
        let top = f.z + k as f64 * f.rise;
        let thick = if f.closed { f.rise } else { PLATE };
        across(frame, f, [front, front + f.run], top, thick)
    });
    let first = steps.next();
    let parts: Vec<Shape> = steps.collect();
    let shown = f.seen.iter().filter(|s| **s).count() as f64 / f.steps as f64;
    let at = first.as_ref().map_or([0.0; 3], |s| s.ends().0);
    let first = first.unwrap_or_else(|| across(frame, f, [0.0, 0.3], f.z, PLATE));
    let round = |v: f64| (v * 100.0).round() / 100.0;
    let many = (f.steps as f64 / 6.0).min(1.0);
    Element {
        parts,
        class_confidence: Some(round((0.55 + 0.25 * many + 0.15 * shown).min(0.95))),
        size: Some(Size {
            rise: Some(f.rise),
            run: Some(f.run),
            ..Size::default()
        }),
        fit: Some(Fit {
            rms: 0.004,
            inliers: 0,
            arc_deg: None,
            confidence: round(0.5 + 0.45 * shown),
        }),
        ..element(scene, "flight", first, at)
    }
}

fn plate(scene: &Scene, frame: &Frame, l: &Landing) -> Element {
    let corner = |x: usize, y: usize| {
        let p = frame.world([[l.lo[0], l.hi[0]][x], [l.lo[1], l.hi[1]][y]], l.top);
        [p[0], p[1]]
    };
    let mut outline = vec![corner(0, 0), corner(1, 0), corner(1, 1), corner(0, 1)];
    if crate::elements::area(&outline) < 0.0 {
        outline.reverse();
    }
    let slab = crate::elements::Slab {
        outline,
        holes: vec![],
        top: l.top,
        thickness: l.thickness,
        relief: None,
        under: None,
    };
    let middle = [0, 1].map(|i| (l.lo[i] + l.hi[i]) / 2.0);
    let at = frame.world(middle, l.top);
    let faces = if l.seen { ["top"] } else { ["bottom"] };
    Element {
        class_confidence: Some(0.8),
        observed_faces: Some(faces.map(Into::into).to_vec()),
        fit: Some(Fit {
            rms: 0.004,
            inliers: 0,
            arc_deg: None,
            confidence: if l.seen { 0.85 } else { 0.72 },
        }),
        ..element(scene, "landing", Shape::Slab(slab), at)
    }
}
