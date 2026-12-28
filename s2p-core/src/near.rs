//! Loose points sorted into cells, to look around a place or along a line.

use crate::geom::{add, dot, length, mul, sub, unit, V3};
use crate::rest::Free;
use crate::tile::UNITS_PER_M;
use rayon::prelude::*;
use std::collections::HashMap;

const CELL: f64 = 0.1;
/// The same in the steps in which places are stored.
const STEPS: i32 = (CELL * UNITS_PER_M + 0.5) as i32;

/// A point, kept small.
#[derive(Clone, Copy)]
struct Spot {
    at: [i32; 3],
    way: [f32; 3],
}

impl Spot {
    fn cell(&self) -> [i32; 3] {
        self.at.map(|v| v.div_euclid(STEPS))
    }

    fn place(&self) -> V3 {
        self.at.map(|v| f64::from(v) / UNITS_PER_M)
    }
}

/// Points on no element, with where their surfaces face, or zero.
pub(crate) struct Near {
    points: Vec<Spot>,
    /// First point and number of points of each cell.
    cells: HashMap<[i32; 3], (u32, u32)>,
}

fn cell(p: V3) -> [i32; 3] {
    p.map(|v| (v / CELL).floor() as i32)
}

impl Near {
    pub fn new(free: &Free) -> Self {
        let mut points = Vec::with_capacity(free.values().map(Vec::len).sum());
        for (key, list) in free {
            let corner = key.corner();
            points.extend(list.iter().map(|q| Spot {
                at: add(corner, q.offset()).map(|v| (v * UNITS_PER_M).round() as i32),
                way: q.way(),
            }));
        }
        // The order must not depend on how the points came.
        points.par_sort_unstable_by_key(|s| (s.cell(), s.at));
        let mut cells: HashMap<[i32; 3], (u32, u32)> = HashMap::new();
        for (i, s) in points.iter().enumerate() {
            cells.entry(s.cell()).or_insert((i as u32, 0)).1 += 1;
        }
        Self { points, cells }
    }

    /// All points, with where their surfaces face.
    pub fn all(&self) -> impl Iterator<Item = (V3, [f32; 3])> + '_ {
        self.points.iter().map(|s| (s.place(), s.way))
    }

    /// The place of every point.
    pub fn places(&self) -> impl IndexedParallelIterator<Item = V3> + '_ {
        self.points.par_iter().map(Spot::place)
    }

    fn visit(&self, c: [i32; 3], each: &mut impl FnMut(V3, [f32; 3])) {
        if let Some(&(first, n)) = self.cells.get(&c) {
            for p in &self.points[first as usize..(first + n) as usize] {
                each(p.place(), p.way);
            }
        }
    }

    /// Points in an upright box, and maybe some around it.
    pub fn in_box(&self, lo: V3, hi: V3, mut each: impl FnMut(V3, [f32; 3])) {
        let (a, b) = (cell(lo), cell(hi));
        for x in a[0]..=b[0] {
            for y in a[1]..=b[1] {
                for z in a[2]..=b[2] {
                    self.visit([x, y, z], &mut each);
                }
            }
        }
    }

    /// Every point closer than `reach` to a line, and some that are farther.
    pub fn along(&self, start: V3, end: V3, reach: f64, mut each: impl FnMut(V3, [f32; 3])) {
        let run = sub(end, start);
        let long = length(run);
        let axis = unit(run);
        let far = reach + CELL * 0.87;
        let lo = cell([0, 1, 2].map(|i| start[i].min(end[i]) - reach));
        let hi = cell([0, 1, 2].map(|i| start[i].max(end[i]) + reach));
        // By steps along it, as the box around a slanted line is large.
        let mut done: std::collections::HashSet<[i32; 3]> = std::collections::HashSet::new();
        let n = (long / CELL).ceil() as usize;
        let around = (far / CELL).ceil() as i32;
        for k in 0..=n {
            let p = add(start, mul(axis, (k as f64 * CELL).min(long)));
            let c = cell(p);
            for i in 0..(2 * around + 1).pow(3) {
                let w = 2 * around + 1;
                let q = [
                    c[0] + i / w / w - around,
                    c[1] + i / w % w - around,
                    c[2] + i % w - around,
                ];
                if (0..3).any(|i| q[i] < lo[i] || q[i] > hi[i]) || !done.insert(q) {
                    continue;
                }
                let middle = q.map(|v| (f64::from(v) + 0.5) * CELL);
                let d = sub(middle, start);
                let t = dot(d, axis).clamp(0.0, long);
                if length(sub(d, mul(axis, t))) < far {
                    self.visit(q, &mut each);
                }
            }
        }
    }
}
