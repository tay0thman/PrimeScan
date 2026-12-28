//! Finds the outlines of level boxes, such as ducts, in slices of the thinned
//! scan, and chains outlines that continue each other.
//!
//! A slice is a thin piece of the building cut square to a direction. A duct
//! shows there as a flat stretch, its top or underside, with an upright one at
//! one end or both.

use crate::geom::{dot, mul, sub, V3};
use std::collections::HashMap;

/// Thickness of a slice.
pub(crate) const SLICE: f64 = 0.4;
/// Largest width and height of a duct, and the smallest of either.
pub(crate) const MAX_WIDTH: f64 = 2.6;
pub(crate) const MAX_HEIGHT: f64 = 1.7;
pub const MIN_SIZE: f64 = 0.125;
/// Insulation has round corners: the flat parts end this far from the corner.
const MAX_CORNER: f64 = 0.11;
/// The same as a share of the smaller side. A pipe would need more.
const CORNER_SHARE: f64 = 0.27;

/// Sides of a box, from low to high places across. Left and right are seen
/// along the run.
pub(crate) const RIGHT: usize = 0;
pub(crate) const LEFT: usize = 1;
pub(crate) const BOTTOM: usize = 2;
pub(crate) const TOP: usize = 3;

/// A stretch of surface in a slice, along `at` with a nearly constant `off`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Stretch {
    pub from: f64,
    pub to: f64,
    /// Typical position across, and those at both ends.
    pub off: f64,
    pub ends: [f64; 2],
}

impl Stretch {
    fn long(&self) -> f64 {
        self.to - self.from
    }
}

/// Joins points, given as position along and across, to stretches.
pub(crate) fn stretches(points: &mut [[f32; 2]]) -> Vec<Stretch> {
    const STEP: f32 = 0.02;
    /// Steps without points that may be bridged, as behind a hanger.
    const REACH: i32 = 5;
    /// Largest change across between neighbors.
    const RISE: f32 = 0.012;
    /// Largest change across in all, or it is not flat.
    const FLAT: f32 = 0.045;
    const MIN_LONG: f64 = 0.06;
    const MIN_FILLED: f64 = 0.4;

    struct Node {
        step: i32,
        off: f32,
        group: usize,
    }
    let step = |p: &[f32; 2]| (p[0] / STEP).floor() as i32;
    points.sort_unstable_by(|a, b| step(a).cmp(&step(b)).then(a[1].total_cmp(&b[1])));
    let mut nodes: Vec<Node> = vec![];
    let mut i = 0;
    while i < points.len() {
        let at = step(&points[i]);
        let (mut sum, mut n) = (0.0f32, 0u32);
        let mut last = points[i][1];
        while i < points.len() && step(&points[i]) == at && points[i][1] - last < 0.01 {
            last = points[i][1];
            sum += last;
            n += 1;
            i += 1;
        }
        // Fewer are stray points between two surfaces.
        if n >= 3 {
            nodes.push(Node {
                step: at,
                off: sum / n as f32,
                group: nodes.len(),
            });
        }
    }
    fn root(nodes: &mut [Node], mut i: usize) -> usize {
        while nodes[i].group != i {
            nodes[i].group = nodes[nodes[i].group].group;
            i = nodes[i].group;
        }
        i
    }
    for i in 0..nodes.len() {
        // The nearest continuation is enough; the rest follows from there.
        let mut found = None;
        for j in i + 1..nodes.len() {
            let ahead = nodes[j].step - nodes[i].step;
            if ahead > REACH || found.is_some_and(|s| ahead > s) {
                break;
            }
            if ahead > 0 && (nodes[j].off - nodes[i].off).abs() < RISE {
                found = Some(ahead);
                let (a, b) = (root(&mut nodes, i), root(&mut nodes, j));
                nodes[a.max(b)].group = a.min(b);
            }
        }
    }
    let mut groups: HashMap<usize, Vec<usize>> = HashMap::new();
    for i in 0..nodes.len() {
        let g = root(&mut nodes, i);
        groups.entry(g).or_default().push(i);
    }
    let mut order: Vec<usize> = groups.keys().copied().collect();
    order.sort_unstable();
    let mut out = vec![];
    for g in order {
        let list = &groups[&g];
        let (first, last) = (list[0], list[list.len() - 1]);
        let steps = (nodes[last].step - nodes[first].step + 1) as f64;
        let from = f64::from(nodes[first].step) * f64::from(STEP);
        let to = from + steps * f64::from(STEP);
        let mut offs: Vec<f32> = list.iter().map(|&i| nodes[i].off).collect();
        let mean = |part: &[f32]| f64::from(part.iter().sum::<f32>()) / part.len() as f64;
        let near = offs.len().min(4);
        let ends = [mean(&offs[..near]), mean(&offs[offs.len() - near..])];
        offs.sort_unstable_by(f32::total_cmp);
        let flat = offs[offs.len() - 1] - offs[0] < FLAT;
        if flat && to - from >= MIN_LONG && list.len() as f64 >= MIN_FILLED * steps {
            out.push(Stretch {
                from,
                to,
                off: f64::from(offs[offs.len() / 2]),
                ends,
            });
        }
    }
    out
}

/// The outline of a box in one slice, along both axes of the slice.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Outline {
    /// Low and high along the slice, bottom and top.
    pub edges: [f64; 4],
    /// Which of them were seen as a surface. The others are where the seen
    /// ones end.
    pub seen: [bool; 4],
}

/// Boxes in a slice, from its level and its upright stretches.
pub(crate) fn outlines(level: &[Stretch], upright: &[Stretch]) -> Vec<Outline> {
    let mut out = vec![];
    for h in level {
        if h.long() < MIN_SIZE / 2.0 || h.long() > MAX_WIDTH {
            continue;
        }
        // As the underside, with sides that go up; then as the top.
        for up in [1.0, -1.0] {
            // The side at one end: `out` is -1 for the low end.
            let side = |end: f64, z: f64, out: f64| -> Option<&Stretch> {
                upright
                    .iter()
                    .filter(|v| {
                        let beyond = (v.off - end) * out;
                        let start = if up > 0.0 { v.from - z } else { z - v.to };
                        let small = h.long().min(v.long());
                        let corner = MAX_CORNER.min(CORNER_SHARE * small + 0.03);
                        // A round corner takes the same from both; else the
                        // side belongs to something next to it.
                        (-0.03..corner).contains(&beyond)
                            && (-0.025..corner).contains(&start)
                            && (beyond - start).abs() < 0.035
                    })
                    .max_by(|a, b| a.long().total_cmp(&b.long()))
            };
            let near = side(h.from, h.ends[0], -1.0);
            let far = side(h.to, h.ends[1], 1.0);
            let sides = [near, far];
            if near.is_none() && far.is_none() {
                continue;
            }
            // Where the sides end, away from the level stretch.
            let open = |v: &Stretch| if up > 0.0 { v.to } else { v.from };
            let end = sides.into_iter().flatten().map(open).reduce(|a, b| {
                if (b - a) * up > 0.0 {
                    b
                } else {
                    a
                }
            });
            let Some(end) = end else { continue };
            let l = near.map_or(h.from, |v| v.off);
            let r = far.map_or(h.to, |v| v.off);
            // The opposite side, if the scan shows it.
            let other = level.iter().find(|o| {
                let gap = (o.off - end) * up;
                let shared = o.to.min(r) - o.from.max(l);
                (-0.02..MAX_CORNER).contains(&gap)
                    && shared > 0.5 * (r - l)
                    && o.from > l - 0.05
                    && o.to < r + 0.05
            });
            let end = other.map_or(end, |o| o.off);
            let (bottom, top) = if up > 0.0 { (h.off, end) } else { (end, h.off) };
            let sized = (MIN_SIZE..MAX_WIDTH).contains(&(r - l))
                && (MIN_SIZE..MAX_HEIGHT).contains(&(top - bottom));
            if !sized {
                continue;
            }

            let mut seen = [near.is_some(), far.is_some(), false, false];
            (seen[BOTTOM], seen[TOP]) = if up > 0.0 {
                (true, other.is_some())
            } else {
                (other.is_some(), true)
            };
            out.push(Outline {
                edges: [l, r, bottom, top],
                seen,
            });
        }
    }
    out
}

/// An outline in the building.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Piece {
    /// On the centerline, in the middle of the slice.
    pub center: V3,
    /// Level direction of the run.
    pub axis: V3,
    /// Half the width and half the height.
    pub half: [f64; 2],
    pub seen: [bool; 4],
}

/// To the left of a level direction.
pub(crate) fn left_of(axis: V3) -> V3 {
    [-axis[1], axis[0], 0.0]
}

impl Piece {
    /// The place along a line, and the edges as seen from it. Positive is to
    /// the left.
    pub fn edges(&self, at: V3, axis: V3) -> (f64, [f64; 4]) {
        let d = sub(self.center, at);
        let (y, z) = (dot(d, left_of(axis)), d[2]);
        let [w, h] = self.half;
        (dot(d, axis), [y - w, y + w, z - h, z + h])
    }

    fn turned(mut self) -> Self {
        self.axis = mul(self.axis, -1.0);
        self.seen.swap(LEFT, RIGHT);
        self
    }
}

/// Whether two outlines belong to the same straight box.
fn continues(a: &Piece, b: &Piece) -> bool {
    /// Largest distance along between the middles of the slices.
    const FAR: f64 = 1.3;
    let same = dot(a.axis, b.axis);
    if same.abs() < 0.9986 {
        return false;
    }
    let b = if same < 0.0 { b.turned() } else { *b };
    let (t, eb) = b.edges(a.center, a.axis);
    if t.abs() > FAR {
        return false;
    }
    let (_, ea) = a.edges(a.center, a.axis);
    let close = 0.014 + 0.012 * t.abs();
    let mut both = [false; 4];
    for i in 0..4 {
        if a.seen[i] && b.seen[i] {
            if (ea[i] - eb[i]).abs() > close {
                return false;
            }
            both[i] = true;
        }
    }
    if (both[LEFT] || both[RIGHT]) && (both[BOTTOM] || both[TOP]) {
        return true;
    }
    (0..4).all(|i| (ea[i] - eb[i]).abs() < 0.04)
}

/// Groups outlines that continue each other.
pub(crate) fn chain(pieces: &[Piece]) -> Vec<Vec<Piece>> {
    const CELL: f64 = 1.3;
    let cell = |p: &Piece| p.center.map(|v| (v / CELL).floor() as i32);
    let mut cells: HashMap<[i32; 3], Vec<usize>> = HashMap::new();
    for (i, p) in pieces.iter().enumerate() {
        cells.entry(cell(p)).or_default().push(i);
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
        let [x, y, z] = cell(p);
        for c in 0..27 {
            let near = [x + c / 9 - 1, y + c / 3 % 3 - 1, z + c % 3 - 1];
            for &j in cells.get(&near).map_or(&[][..], |v| v) {
                if j > i && continues(p, &pieces[j]) {
                    let (a, b) = (root(&mut group, i), root(&mut group, j));
                    group[a.max(b)] = a.min(b);
                }
            }
        }
    }
    let mut groups: HashMap<usize, Vec<Piece>> = HashMap::new();
    for (i, p) in pieces.iter().enumerate() {
        groups.entry(root(&mut group, i)).or_default().push(*p);
    }
    let mut order: Vec<usize> = groups.keys().copied().collect();
    order.sort_unstable();
    let mut out = vec![];
    for g in order {
        if let Some(list) = groups.remove(&g) {
            straighten(list, 0, &mut out);
        }
    }
    out
}

/// Turns a chain into straight ones of constant size.
fn straighten(mut list: Vec<Piece>, depth: usize, out: &mut Vec<Vec<Piece>>) {
    /// An edge may leave its usual place by this much.
    const STRAY: f64 = 0.025;
    const DEEPEST: usize = 8;
    let first = list[0];
    for p in &mut list {
        if dot(p.axis, first.axis) < 0.0 {
            *p = p.turned();
        }
    }
    let place = |p: &Piece| p.edges(first.center, first.axis);
    list.sort_by(|a, b| place(a).0.total_cmp(&place(b).0));
    let at: Vec<(f64, [f64; 4])> = list.iter().map(place).collect();
    let slopes = slopes(&list, &at);
    let mut split = None;
    for i in 0..4 {
        let seen: Vec<(f64, f64)> = list
            .iter()
            .zip(&at)
            .filter(|(p, _)| p.seen[i])
            .map(|(_, (t, e))| (*t, e[i] - slopes[i / 2] * t))
            .collect();
        let usual = middle(seen.iter().map(|s| s.1));
        let strays = seen.iter().filter(|s| (s.1 - usual).abs() > STRAY);
        if strays.count() < 2 || depth > DEEPEST {
            continue;
        }
        // The place where both parts are most constant.
        let cost = |part: &[(f64, f64)]| {
            let usual = middle(part.iter().map(|s| s.1));
            part.iter().map(|s| (s.1 - usual).abs()).sum::<f64>()
        };
        let best = (1..seen.len())
            .map(|k| (cost(&seen[..k]) + cost(&seen[k..]), k))
            .min_by(|a, b| a.0.total_cmp(&b.0));
        if let Some((_, k)) = best {
            split = Some((seen[k - 1].0 + seen[k].0) / 2.0);
            break;
        }
    }
    let k = split.map_or(0, |t| at.partition_point(|a| a.0 < t));
    if k == 0 || k == list.len() {
        out.push(list);
        return;
    }
    let rest = list.split_off(k);
    straighten(list, depth + 1, out);
    straighten(rest, depth + 1, out);
}

/// How much the edges move per meter along the run, sideways and upward.
pub(crate) fn slopes(list: &[Piece], at: &[(f64, [f64; 4])]) -> [f64; 2] {
    /// A chain is never this far off the direction of its slices.
    const MOST: f64 = 0.05;
    const PLACES: usize = 60;
    let long = match (at.first(), at.last()) {
        (Some(a), Some(b)) => b.0 - a.0,
        _ => 0.0,
    };
    let step = list.len().div_ceil(PLACES);
    [[LEFT, RIGHT], [BOTTOM, TOP]].map(|sides| {
        let mut all = vec![];
        for i in sides {
            let seen: Vec<(f64, f64)> = (0..list.len())
                .step_by(step)
                .filter(|&k| list[k].seen[i])
                .map(|k| (at[k].0, at[k].1[i]))
                .collect();
            for (k, a) in seen.iter().enumerate() {
                let far = seen[k..].iter().filter(|b| b.0 - a.0 > long / 3.0 + 0.5);
                all.extend(far.map(|b| (b.1 - a.1) / (b.0 - a.0)));
            }
        }
        middle(all.into_iter()).clamp(-MOST, MOST)
    })
}

/// The middle value, or 0 if there is none.
pub(crate) fn middle(values: impl Iterator<Item = f64>) -> f64 {
    quantile(values, 0.5)
}

pub(crate) fn quantile(values: impl Iterator<Item = f64>, share: f64) -> f64 {
    let mut v: Vec<f64> = values.collect();
    v.sort_by(f64::total_cmp);
    let i = (v.len().saturating_sub(1) as f64 * share).round() as usize;
    v.get(i).copied().unwrap_or(0.0)
}
