//! Straight upright faces of a story, traced from cell to cell.

use crate::storey::{cell_at, Storey, Upright, CELL, RISE};
use std::collections::HashSet;

/// Length of the pieces a face is described in.
pub(crate) const PIECE: f64 = 0.05;

/// A straight upright face, seen from above as a line.
#[derive(Clone, Debug)]
pub(crate) struct Face {
    /// Middle of the line.
    pub at: [f64; 2],
    pub axis: [f64; 2],
    /// Along the axis from `at`.
    pub from: f64,
    pub to: f64,
    /// Heights with points for each piece, from `from` on.
    pub rises: Vec<u128>,
    /// Highest point of each piece, or minus infinity.
    pub tops: Vec<f32>,
    pub rms: f64,
    pub cells: usize,
}

pub(crate) fn left(axis: [f64; 2]) -> [f64; 2] {
    [-axis[1], axis[0]]
}

pub(crate) fn dot2(a: [f64; 2], b: [f64; 2]) -> f64 {
    a[0] * b[0] + a[1] * b[1]
}

impl Face {
    pub fn long(&self) -> f64 {
        self.to - self.from
    }

    pub fn point(&self, t: f64) -> [f64; 2] {
        [0, 1].map(|i| self.at[i] + self.axis[i] * t)
    }

    /// Place along and to the left of the line.
    pub fn place(&self, p: [f64; 2]) -> [f64; 2] {
        let d = [p[0] - self.at[0], p[1] - self.at[1]];
        [dot2(d, self.axis), dot2(d, left(self.axis))]
    }

    /// Typical height of the upper end.
    pub fn top(&self) -> f64 {
        let mut tops: Vec<f32> = self
            .tops
            .iter()
            .copied()
            .filter(|t| t.is_finite())
            .collect();
        tops.sort_unstable_by(f32::total_cmp);
        f64::from(tops.get(tops.len() / 2).copied().unwrap_or(0.0))
    }

    /// Typical height of the upper end above the floor, and the share of the
    /// length with points below `low`.
    pub fn reach(&self, low: f64) -> (f64, f64) {
        let mut tops: Vec<u32> = self.rises.iter().map(|r| 128 - r.leading_zeros()).collect();
        tops.sort_unstable();
        let top = tops.get(tops.len() * 3 / 5).copied().unwrap_or(0);
        let below = (1u128 << (low / RISE) as u32) - 1;
        let deep = self.rises.iter().filter(|r| **r & below != 0).count();
        let share = deep as f64 / self.rises.len().max(1) as f64;
        (f64::from(top) * RISE, share)
    }

    /// Share of the area up to `high` that has points.
    pub fn filled(&self, high: f64) -> f64 {
        let rows = ((high / RISE).round() as u32).clamp(1, 127);
        let mask = (1u128 << rows) - 1;
        let full: u32 = self.rises.iter().map(|r| (r & mask).count_ones()).sum();
        f64::from(full) / (rows as usize * self.rises.len().max(1)) as f64
    }
}

/// A line through cells, fitted as they are added.
#[derive(Clone, Copy, Default)]
struct Line {
    n: f64,
    sum: [f64; 2],
    square: [f64; 3],
}

impl Line {
    fn add(&mut self, p: [f64; 2]) {
        self.n += 1.0;
        for i in 0..2 {
            self.sum[i] += p[i];
        }
        self.square[0] += p[0] * p[0];
        self.square[1] += p[0] * p[1];
        self.square[2] += p[1] * p[1];
    }

    /// Middle, direction and mean distance.
    fn fit(&self) -> ([f64; 2], [f64; 2], f64) {
        let m = self.sum.map(|v| v / self.n);
        let xx = self.square[0] / self.n - m[0] * m[0];
        let xy = self.square[1] / self.n - m[0] * m[1];
        let yy = self.square[2] / self.n - m[1] * m[1];
        let turn = 0.5 * (2.0 * xy).atan2(xx - yy);
        let axis = [turn.cos(), turn.sin()];
        let off = xx * axis[1] * axis[1] - 2.0 * xy * axis[0] * axis[1] + yy * axis[0] * axis[0];
        (m, axis, off.max(0.0).sqrt())
    }
}

/// Distance of a cell from its line, and the turn of its surface.
const CLOSE: f64 = 0.012;
const ALIKE: f64 = 0.985;
/// Gaps up to this length are bridged while tracing.
const GAP: f64 = 0.3;
const MIN_LONG: f64 = 0.12;

/// Traces all faces, the tallest first.
pub(crate) fn trace(storey: &Storey) -> Vec<Face> {
    /// Heights a cell needs to start a face, and how uniform it has to be.
    const START_RISES: u32 = 12;
    const UNIFORM: f32 = 0.85;
    let mut seeds: Vec<([i32; 2], u32)> = storey
        .upright
        .iter()
        .filter(|(_, u)| u.uniform > UNIFORM && u.rises.count_ones() >= START_RISES)
        .map(|(c, u)| (*c, u.rises.count_ones()))
        .collect();
    seeds.sort_unstable_by_key(|(c, n)| (std::cmp::Reverse(*n), *c));
    let mut used: HashSet<[i32; 2]> = HashSet::new();
    let mut out = vec![];
    for (seed, _) in seeds {
        if used.contains(&seed) {
            continue;
        }
        let Some(cells) = grow(storey, seed, &used) else {
            used.insert(seed);
            continue;
        };
        used.insert(seed);
        used.extend(cells.iter().copied());
        out.extend(describe(storey, &cells));
    }
    out
}

/// Cells along a line that starts in `seed`.
fn grow(storey: &Storey, seed: [i32; 2], used: &HashSet<[i32; 2]>) -> Option<Vec<[i32; 2]>> {
    let start = storey.upright.get(&seed)?;
    let axis = [-start.normal[1], start.normal[0]];
    // Relative to the start, to keep the numbers small.
    let base = start.at;
    let mut line = Line::default();
    line.add([0.0; 2]);
    let mut cells = vec![seed];
    let mut taken: HashSet<[i32; 2]> = HashSet::from([seed]);
    let (mut mid, mut dir) = ([0.0; 2], axis);
    let mut ends = [0.0f64; 2];
    let mut open = [true; 2];
    while open[0] || open[1] {
        for (k, sign) in [-1.0, 1.0].into_iter().enumerate() {
            if !open[k] {
                continue;
            }
            // One step ahead; both ends take turns so the line stays centered.
            let mut found = false;
            let mut ahead = CELL;
            while ahead <= GAP && !found {
                let t = ends[k] + sign * ahead;
                let p = [0, 1].map(|i| base[i] + mid[i] + dir[i] * (t - dot2(mid, dir)));
                let [cx, cy] = cell_at(p);
                for (dx, dy) in (-1..=1).flat_map(|x| (-1..=1).map(move |y| (x, y))) {
                    let c = [cx + dx, cy + dy];
                    let Some(u) = storey.upright.get(&c) else {
                        continue;
                    };
                    if taken.contains(&c) || used.contains(&c) {
                        continue;
                    }
                    let q = [u.at[0] - base[0], u.at[1] - base[1]];
                    let d = [q[0] - mid[0], q[1] - mid[1]];
                    // Close to the start the direction is not known well yet.
                    let loose = if cells.len() < 12 { 0.004 } else { 0.0 };
                    if dot2(d, left(dir)).abs() > CLOSE + loose || !is_along(u, dir) {
                        continue;
                    }
                    taken.insert(c);
                    cells.push(c);
                    line.add(q);
                    found = true;
                    let at = dot2(q, dir);
                    ends[k] = if sign > 0.0 {
                        ends[k].max(at)
                    } else {
                        ends[k].min(at)
                    };
                }
                ahead += CELL;
            }
            open[k] = found;
            if found && cells.len() >= 6 {
                let (m, a, _) = line.fit();
                let same = if dot2(a, dir) < 0.0 { -1.0 } else { 1.0 };
                mid = m;
                dir = a.map(|v| v * same);
            }
        }
    }
    (ends[1] - ends[0] >= MIN_LONG && cells.len() >= 5).then_some(cells)
}

fn is_along(u: &Upright, dir: [f64; 2]) -> bool {
    // Corners show two directions at once.
    u.uniform < 0.6 || dot2(u.normal, left(dir)).abs() > ALIKE
}

/// Turns traced cells into a face.
fn describe(storey: &Storey, cells: &[[i32; 2]]) -> Option<Face> {
    let found: Vec<&Upright> = cells.iter().filter_map(|c| storey.upright.get(c)).collect();
    let base = found.first()?.at;
    let mut line = Line::default();
    for u in found.iter().filter(|u| u.uniform > 0.6) {
        line.add([u.at[0] - base[0], u.at[1] - base[1]]);
    }
    if line.n < 4.0 {
        return None;
    }
    let (mid, mut axis, rms) = line.fit();
    // Always from low to high coordinates.
    let main = if axis[0].abs() >= axis[1].abs() {
        axis[0]
    } else {
        axis[1]
    };
    if main < 0.0 {
        axis = axis.map(|v| -v);
    }
    let at = [base[0] + mid[0], base[1] + mid[1]];
    let place = |u: &Upright| dot2([u.at[0] - at[0], u.at[1] - at[1]], axis);
    let from = found.iter().map(|u| place(u)).fold(f64::MAX, f64::min) - CELL / 2.0;
    let to = found.iter().map(|u| place(u)).fold(f64::MIN, f64::max) + CELL / 2.0;
    let mut face = Face {
        at,
        axis,
        from,
        to,
        rises: vec![0; ((to - from) / PIECE).ceil().max(1.0) as usize],
        tops: vec![],
        rms,
        cells: found.len(),
    };
    face.tops = vec![f32::NEG_INFINITY; face.rises.len()];
    let last = face.rises.len() - 1;
    for u in found {
        let i = (((place(u) - from) / PIECE) as usize).min(last);
        face.rises[i] |= u.rises;
        face.tops[i] = face.tops[i].max(u.top);
    }
    Some(face)
}
