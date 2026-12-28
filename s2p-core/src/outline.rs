//! Areas on a grid seen from above, and clean outlines around them.

use crate::elements::area;
use crate::faces::{dot2, left};
use crate::walls::Wall;

/// Cells in rows along x.
#[derive(Clone, Debug)]
pub(crate) struct Area {
    pub low: [i32; 2],
    pub size: [usize; 2],
    pub on: Vec<bool>,
}

const AROUND: [[i32; 2]; 4] = [[1, 0], [0, 1], [-1, 0], [0, -1]];

impl Area {
    /// Room for these cells and some more on each side.
    pub fn around(cells: impl Iterator<Item = [i32; 2]>, more: i32) -> Option<Self> {
        let mut span: Option<([i32; 2], [i32; 2])> = None;
        for c in cells {
            let (lo, hi) = span.get_or_insert((c, c));
            for i in 0..2 {
                lo[i] = lo[i].min(c[i]);
                hi[i] = hi[i].max(c[i]);
            }
        }
        let (lo, hi) = span?;
        let size = [0, 1].map(|i| (hi[i] - lo[i] + 1 + 2 * more) as usize);
        Some(Self {
            low: lo.map(|v| v - more),
            size,
            on: vec![false; size[0] * size[1]],
        })
    }

    pub fn empty(&self) -> Self {
        Self {
            on: vec![false; self.on.len()],
            ..*self
        }
    }

    pub fn index(&self, c: [i32; 2]) -> Option<usize> {
        let d = [c[0] - self.low[0], c[1] - self.low[1]];
        let inside = (0..2).all(|i| d[i] >= 0 && (d[i] as usize) < self.size[i]);
        inside.then(|| d[1] as usize * self.size[0] + d[0] as usize)
    }

    pub fn cell(&self, i: usize) -> [i32; 2] {
        [
            self.low[0] + (i % self.size[0]) as i32,
            self.low[1] + (i / self.size[0]) as i32,
        ]
    }

    pub fn has(&self, c: [i32; 2]) -> bool {
        self.index(c).is_some_and(|i| self.on[i])
    }

    pub fn set(&mut self, c: [i32; 2]) {
        if let Some(i) = self.index(c) {
            self.on[i] = true;
        }
    }

    pub fn count(&self) -> usize {
        self.on.iter().filter(|v| **v).count()
    }

    pub fn cells(&self) -> impl Iterator<Item = [i32; 2]> + '_ {
        let on = self.on.iter().enumerate().filter(|(_, v)| **v);
        on.map(|(i, _)| self.cell(i))
    }

    /// Makes room for these cells and some more on each side.
    pub fn enlarge(&mut self, cells: impl Iterator<Item = [i32; 2]>, more: i32) {
        let far = [0, 1].map(|i| self.low[i] + self.size[i] as i32 - 1);
        let mut outside = cells.filter(|c| self.index(*c).is_none()).peekable();
        if outside.peek().is_none() {
            return;
        }
        // The space there was, and around what is new.
        let new = outside.flat_map(|[x, y]| [[x - more, y - more], [x + more, y + more]]);
        if let Some(mut larger) = Self::around(new.chain([self.low, far]), 0) {
            self.cells().for_each(|c| larger.set(c));
            *self = larger;
        }
    }

    /// Grows into neighboring cells, step by step, but not into walls.
    pub fn grown(&self, steps: usize, walls: &Self) -> Self {
        let mut out = self.clone();
        let mut edge: Vec<usize> = (0..self.on.len()).filter(|i| self.on[*i]).collect();
        for _ in 0..steps {
            let mut next = vec![];
            for i in edge {
                let c = self.cell(i);
                for d in AROUND {
                    let Some(j) = self.index([c[0] + d[0], c[1] + d[1]]) else {
                        continue;
                    };
                    if !out.on[j] && !walls.on[j] {
                        out.on[j] = true;
                        next.push(j);
                    }
                }
            }
            edge = next;
        }
        out
    }

    /// Takes the outer cells away, except along walls.
    pub fn shrunk(&self, steps: usize, walls: &Self) -> Self {
        let mut out = self.clone();
        for _ in 0..steps {
            let gone: Vec<usize> = (0..out.on.len())
                .filter(|i| out.on[*i])
                .filter(|i| {
                    let c = self.cell(*i);
                    AROUND.iter().any(|d| {
                        let n = [c[0] + d[0], c[1] + d[1]];
                        !out.has(n) && !walls.has(n)
                    })
                })
                .collect();
            for i in gone {
                out.on[i] = false;
            }
        }
        out
    }

    /// Connected areas of cells that are on, or off.
    pub fn parts(&self, on: bool) -> Vec<Vec<usize>> {
        let mut done = vec![false; self.on.len()];
        let mut out = vec![];
        for start in 0..self.on.len() {
            if done[start] || self.on[start] != on {
                continue;
            }
            done[start] = true;
            let mut part = vec![start];
            let mut k = 0;
            while let Some(&i) = part.get(k) {
                k += 1;
                let c = self.cell(i);
                for d in AROUND {
                    if let Some(j) = self.index([c[0] + d[0], c[1] + d[1]]) {
                        if !done[j] && self.on[j] == on {
                            done[j] = true;
                            part.push(j);
                        }
                    }
                }
            }
            out.push(part);
        }
        out
    }

    /// Fills holes up to a number of cells.
    pub fn fill(&mut self, most: usize) {
        self.fill_if(|part| part.len() <= most);
    }

    pub fn fill_if(&mut self, test: impl Fn(&[usize]) -> bool) {
        for part in self.parts(false) {
            let border = part.iter().any(|i| {
                let (x, y) = (i % self.size[0], i / self.size[0]);
                x == 0 || y == 0 || x + 1 == self.size[0] || y + 1 == self.size[1]
            });
            if !border && test(&part) {
                for i in part {
                    self.on[i] = true;
                }
            }
        }
    }

    /// Lines around it: counterclockwise outside, clockwise around holes. In
    /// cells.
    fn loops(&self) -> Vec<Vec<[i32; 2]>> {
        use std::collections::BTreeMap;
        // Steps with the area to their left, by start.
        let mut steps: BTreeMap<[i32; 2], Vec<[i32; 2]>> = BTreeMap::new();
        for [x, y] in self.cells() {
            for (d, from, to) in [
                ([0, -1], [x, y], [x + 1, y]),
                ([1, 0], [x + 1, y], [x + 1, y + 1]),
                ([0, 1], [x + 1, y + 1], [x, y + 1]),
                ([-1, 0], [x, y + 1], [x, y]),
            ] {
                if !self.has([x + d[0], y + d[1]]) {
                    steps.entry(from).or_default().push(to);
                }
            }
        }
        let mut out = vec![];
        while let Some((&start, _)) = steps.iter().next() {
            let mut line = vec![start];
            let mut at = start;
            let mut dir = [0, 0];
            while let Some(next) = steps.get_mut(&at) {
                // Where areas touch at a corner, stay with the own one: turn
                // left.
                let turn = |to: &[i32; 2]| {
                    let d = [to[0] - at[0], to[1] - at[1]];
                    dir[0] * d[1] - dir[1] * d[0]
                };
                let best = (0..next.len()).max_by_key(|i| turn(&next[*i]));
                let to = next.swap_remove(best.unwrap_or(0));
                if next.is_empty() {
                    steps.remove(&at);
                }
                dir = [to[0] - at[0], to[1] - at[1]];
                at = to;
                if at == start {
                    break;
                }
                line.push(at);
            }
            out.push(line);
        }
        out
    }
}

/// Which line along a wall an outline follows.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Along {
    /// The face it reaches first.
    Face,
    Center,
}

/// Corners of a closed line.
type Ring = Vec<[f64; 2]>;

/// Outline of an area and of its holes, with straight edges along the walls.
pub(crate) fn outlines(
    a: &Area,
    cell: f64,
    walls: &[Wall],
    along: Along,
) -> Option<(Ring, Vec<Ring>)> {
    let main = main_direction(walls);
    let mut outer: Option<Ring> = None;
    let mut holes = vec![];
    for line in a.loops() {
        let line: Vec<[f64; 2]> = line
            .iter()
            .map(|p| p.map(|v| f64::from(v) * cell))
            .collect();
        let clean = straight(&line, walls, along, main);
        let size = area(&clean);
        if size > 0.0 {
            if outer.as_ref().is_none_or(|o| area(o) < size) {
                outer = Some(clean);
            }
        } else if size < 0.0 {
            holes.push(clean);
        }
    }
    Some((outer?, holes))
}

/// Direction of most walls, from 0 to a quarter turn.
fn main_direction(walls: &[Wall]) -> Option<f64> {
    // Four times the angle, so that all four directions count as one.
    let (mut x, mut y) = (0.0, 0.0);
    for w in walls {
        let a = w.axis();
        let turn = 4.0 * a[1].atan2(a[0]);
        x += w.long() * turn.cos();
        y += w.long() * turn.sin();
    }
    (x.hypot(y) > 1.0).then(|| y.atan2(x) / 4.0)
}

/// A point and a direction.
pub(crate) type Line = ([f64; 2], [f64; 2]);

fn straight(line: &[[f64; 2]], walls: &[Wall], along: Along, main: Option<f64>) -> Vec<[f64; 2]> {
    /// Steps of the grid are no corners.
    const STEP: f64 = 0.13;
    let corners = simplified(line, STEP);
    let plain: Vec<[f64; 2]> = corners.iter().map(|i| line[*i]).collect();
    if corners.len() < 3 {
        return plain;
    }
    let n = corners.len();
    let mut lines: Vec<(Line, [f64; 2])> = vec![];
    for k in 0..n {
        let (i, j) = (corners[k], corners[(k + 1) % n]);
        let l = edge(line, i, j, walls, along, main);
        // Pieces of one edge.
        if let Some((last, _)) = lines.last() {
            if same_line(last, &l) {
                continue;
            }
        }
        lines.push((l, line[i]));
    }
    while lines.len() > 3 && same_line(&lines[0].0, &lines[lines.len() - 1].0) {
        lines.remove(0);
    }
    let mut out: Vec<[f64; 2]> = vec![];
    for k in 0..lines.len() {
        let (this, corner) = &lines[k];
        let (before, _) = &lines[(k + lines.len() - 1) % lines.len()];
        out.extend(corner_of(before, this, *corner));
    }
    tidy(&mut out);
    let (was, is) = (area(&plain), area(&out));
    let ok = is * was > 0.0 && (is - was).abs() < 0.12 * was.abs() + 0.5 && is_simple(&out);
    if ok {
        out
    } else {
        plain
    }
}

/// Drops corners that are there twice, and where the edge goes out and back on
/// itself. No solid has such a side.
fn tidy(p: &mut Vec<[f64; 2]>) {
    const LEAST: f64 = 2e-3;
    let mut k = 0;
    let mut kept = 0;
    // Until all of them have been looked at since the last change.
    while p.len() > 3 && kept < p.len() {
        let n = p.len();
        k %= n;
        let (a, tip, b) = (p[(k + n - 1) % n], p[k], p[(k + 1) % n]);
        let out = [a, b].map(|q| [q[0] - tip[0], q[1] - tip[1]]);
        let long = out.map(|d| d[0].hypot(d[1]));
        let least = long[0].min(long[1]);
        let apart = dot2(left(out[0]), out[1]).abs() / long[0].max(long[1]);
        let back = dot2(out[0], out[1]) > 0.0 && apart < LEAST;
        if long[1] < LEAST || least >= LEAST && back {
            p.remove(k);
            // Its neighbors have changed.
            k += p.len() - 1;
            kept = 0;
        } else {
            k += 1;
            kept += 1;
        }
    }
}

fn same_line(a: &Line, b: &Line) -> bool {
    let d = [b.0[0] - a.0[0], b.0[1] - a.0[1]];
    dot2(a.1, b.1) > 0.9995 && dot2(d, left(a.1)).abs() < 0.05
}

/// Where two lines cross. `None` if they are nearly parallel.
pub(crate) fn meet(a: &Line, b: &Line) -> Option<[f64; 2]> {
    let sin = dot2(left(a.1), b.1);
    let d = [b.0[0] - a.0[0], b.0[1] - a.0[1]];
    let t = -dot2(d, left(a.1)) / sin;
    (sin.abs() > 0.2).then(|| [0, 1].map(|i| b.0[i] + b.1[i] * t))
}

/// Where two edges meet, or both ends of the step between them.
fn corner_of(a: &Line, b: &Line, near: [f64; 2]) -> Vec<[f64; 2]> {
    const FAR: f64 = 0.6;
    if let Some(p) = meet(a, b) {
        if (p[0] - near[0]).hypot(p[1] - near[1]) < FAR {
            return vec![p];
        }
    }
    let foot = |l: &Line| {
        let t = dot2([near[0] - l.0[0], near[1] - l.0[1]], l.1);
        [0, 1].map(|i| l.0[i] + l.1[i] * t)
    };
    let (p, q) = (foot(a), foot(b));
    if (p[0] - q[0]).hypot(p[1] - q[1]) < 1e-3 {
        vec![p]
    } else {
        vec![p, q]
    }
}

/// The line of the edge between two corners: that of a wall if there is one.
fn edge(
    line: &[[f64; 2]],
    i: usize,
    j: usize,
    walls: &[Wall],
    along: Along,
    main: Option<f64>,
) -> Line {
    const NEAR: f64 = 0.3;
    let (a, b) = (line[i], line[j]);
    let d = [b[0] - a[0], b[1] - a[1]];
    let long = d[0].hypot(d[1]);
    let mut dir = d.map(|v| v / long);
    let count = (j + line.len() - i) % line.len();
    let mean = |of: &dyn Fn([f64; 2]) -> f64| {
        let sum: f64 = (0..=count).map(|k| of(line[(i + k) % line.len()])).sum();
        sum / (count + 1) as f64
    };
    let mid = [mean(&|p| p[0]), mean(&|p| p[1])];
    let wall = walls
        .iter()
        .filter(|w| dot2(w.axis(), dir).abs() > 0.985)
        .filter_map(|w| {
            let [t, off] = w.place(mid);
            let reach = (-NEAR..w.long() + NEAR).contains(&t);
            let gap = off.abs() - w.thick / 2.0;
            (reach && gap < NEAR && long > 0.25).then_some((gap.max(0.0), off, w))
        })
        .min_by(|a, b| a.0.total_cmp(&b.0));
    if let Some((_, _, w)) = wall {
        let axis = w.axis();
        let sign = dot2(axis, dir).signum();
        let dir = axis.map(|v| v * sign);
        // The area lies to the left.
        let off = match along {
            Along::Face => w.thick / 2.0,
            Along::Center => 0.0,
        };
        let l = left(dir);
        return ([0, 1].map(|i| w.start[i] + l[i] * off), dir);
    }
    if let Some(main) = main {
        let quarter = std::f64::consts::FRAC_PI_2;
        let own = dir[1].atan2(dir[0]);
        let turns = ((own - main) / quarter).round();
        let square = main + turns * quarter;
        // Short edges do not know their direction.
        if (own - square).abs() * long < 0.2 && (own - square).abs() < 0.3 {
            dir = [square.cos(), square.sin()];
        }
    }
    (mid, dir)
}

/// Indices of the corners of a closed line that matter.
fn simplified(line: &[[f64; 2]], most: f64) -> Vec<usize> {
    let far = |from: [f64; 2]| {
        let d = |i: &usize| (line[*i][0] - from[0]).hypot(line[*i][1] - from[1]);
        (0..line.len()).max_by(|a, b| d(a).total_cmp(&d(b)))
    };
    let Some(first) = line.first().and_then(|p| far(*p)) else {
        return vec![];
    };
    let Some(second) = far(line[first]) else {
        return vec![];
    };
    let (a, b) = (first.min(second), first.max(second));
    let n = line.len();
    let mut keep = vec![a, b];
    let mut open = vec![(a, b), (b, a + n)];
    while let Some((i, j)) = open.pop() {
        let (p, q) = (line[i % n], line[j % n]);
        let d = [q[0] - p[0], q[1] - p[1]];
        let l = d[0].hypot(d[1]).max(1e-9);
        let off = |k: usize| {
            let r = line[k % n];
            ((r[0] - p[0]) * d[1] - (r[1] - p[1]) * d[0]).abs() / l
        };
        let worst = (i + 1..j).max_by(|a, b| off(*a).total_cmp(&off(*b)));
        if let Some(k) = worst.filter(|k| off(*k) > most) {
            keep.push(k % n);
            open.push((i, k));
            open.push((k, j));
        }
    }
    keep.sort_unstable();
    keep.dedup();
    keep
}

/// Whether no two edges cross.
fn is_simple(p: &[[f64; 2]]) -> bool {
    let n = p.len();
    let side = |a: [f64; 2], b: [f64; 2], c: [f64; 2]| {
        (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])
    };
    for i in 0..n {
        let (a, b) = (p[i], p[(i + 1) % n]);
        for j in i + 2..n {
            if (j + 1) % n == i {
                continue;
            }
            let (c, d) = (p[j], p[(j + 1) % n]);
            if side(a, b, c) * side(a, b, d) < 0.0 && side(c, d, a) * side(c, d, b) < 0.0 {
                return false;
            }
        }
    }
    true
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn wall(start: [f64; 2], end: [f64; 2]) -> Wall {
        Wall {
            start,
            end,
            thick: 0.2,
            seen: [true; 2],
            bottom: 0.0,
            top: 3.0,
            hidden: vec![],
            rms: 0.0,
            cells: 0,
            joined: [true; 2],
        }
    }

    #[test]
    fn no_corner_is_there_twice_and_no_edge_goes_back() {
        let square = [[0.0, 0.0], [4.0, 0.0], [4.0, 3.0], [0.0, 3.0]];
        let mut p = square.to_vec();
        p.insert(3, [4.0, 3.0]);
        p.insert(2, [4.0, 0.0001]);
        // Out and back, by less than a millimeter.
        p.splice(1..1, [[2.0, 0.0], [2.0003, -1.5], [2.0006, 0.0]]);
        p.push([0.0, 0.0005]);
        tidy(&mut p);
        assert!((area(&p) - 12.0).abs() < 0.01, "{p:?}");
        for i in 0..p.len() {
            let (a, b) = (p[i], p[(i + 1) % p.len()]);
            assert!((a[0] - b[0]).hypot(a[1] - b[1]) > 1.9e-3, "{p:?}");
            assert!(a[1] > -0.01 && b[1] > -0.01, "{p:?}");
        }
        let mut same = square.to_vec();
        tidy(&mut same);
        assert_eq!(same, square);
    }

    #[test]
    fn follows_the_walls_around_a_room() {
        // A room of 5.03 x 3.98 m on a grid of 10 cm, with a column in it.
        let mut a = Area::around([[0, 0], [49, 39]].into_iter(), 3).unwrap();
        for x in 0..50 {
            for y in 0..40 {
                if !(20..25).contains(&x) || !(10..15).contains(&y) {
                    a.set([x, y]);
                }
            }
        }
        let c = [[-0.11, -0.12], [5.12, -0.12], [5.12, 4.06], [-0.11, 4.06]];
        let walls: Vec<Wall> = (0..4).map(|i| wall(c[i], c[(i + 1) % 4])).collect();
        let (outer, holes) = outlines(&a, 0.1, &walls, Along::Face).unwrap();
        assert_eq!((outer.len(), holes.len()), (4, 1));
        assert!((area(&outer) - 5.03 * 3.98).abs() < 1e-6, "{outer:?}");
        assert!((area(&holes[0]) + 0.25).abs() < 1e-6, "{holes:?}");
        a.fill(25);
        assert_eq!(a.count(), 2000);
    }

    #[test]
    fn keeps_a_slanted_edge() {
        let mut a = Area::around([[0, 0], [99, 99]].into_iter(), 1).unwrap();
        for x in 0..100 {
            for y in 0..100 {
                if x + 2 * y < 200 {
                    a.set([x, y]);
                }
            }
        }
        let (outer, _) = outlines(&a, 0.1, &[], Along::Face).unwrap();
        assert!(outer.len() <= 5, "{outer:?}");
        assert!((area(&outer) - 75.0).abs() < 1.5, "{}", area(&outer));
    }
}
