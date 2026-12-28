//! What one can stand on: the floor, steps, landings and platforms.

use crate::elements::{Element, Level, Shape};
use crate::geom::{add, mul, sub, unit, V3};
use crate::hung::Scene;
use crate::items::ItemType;
use crate::stairs::{Frame, Patch};
use crate::tile::{TileKey, TILE_SIZE_M};
use std::collections::HashMap;

const CELL: f64 = 0.1;

pub(crate) struct Ground {
    /// Heights of what lies over the floor, by cell.
    raised: HashMap<[i32; 2], Vec<f32>>,
    /// Heights of the floor, by cell, where it is known.
    floor: HashMap<[i32; 2], f32>,
    level: f64,
}

fn cell(p: [f64; 2]) -> [i32; 2] {
    p.map(|v| (v / CELL).floor() as i32)
}

impl Ground {
    pub fn new(
        scene: &Scene,
        level: &Level,
        stairs: &[Element],
        frame: &Frame,
        patches: &[Patch],
    ) -> Self {
        let mut raised: HashMap<[i32; 2], Vec<f32>> = HashMap::new();
        let mut put = |p: [f64; 2], z: f64| raised.entry(cell(p)).or_default().push(z as f32);
        for s in stairs.iter().flat_map(Element::bodies) {
            match s {
                Shape::Box {
                    start,
                    end,
                    width,
                    height,
                    ..
                } => {
                    let run = sub(*end, *start);
                    let axis = unit(run);
                    let side = [-axis[1], axis[0], 0.0];
                    let long = crate::geom::length(run);
                    for (t, x) in grid([-0.1, long + 0.1], [-width / 2.0, width / 2.0]) {
                        let p = add(*start, add(mul(axis, t), mul(side, x)));
                        put([p[0], p[1]], start[2] + height / 2.0);
                    }
                }
                Shape::Slab(s) => {
                    let (lo, hi) = s.bounds();
                    for (x, y) in grid([lo[0], hi[0]], [lo[1], hi[1]]) {
                        if s.covers([x, y]) {
                            put([x, y], s.top);
                        }
                    }
                }
                _ => (),
            }
        }
        // Platforms that no stair was found to.
        for p in patches {
            let size = [0, 1].map(|i| p.hi[i] - p.lo[i]);
            if size.iter().all(|v| *v > 0.8) && size[0] * size[1] > 1.2 && p.full > 0.5 {
                for (a, b) in grid([p.lo[0], p.hi[0]], [p.lo[1], p.hi[1]]) {
                    let q = frame.world([a, b], p.z);
                    put([q[0], q[1]], p.z);
                }
            }
        }
        let mut floor = HashMap::new();
        let near = |e: &&Element| e.class == ItemType::Floor;
        for s in scene.others.iter().filter(near).flat_map(Element::bodies) {
            let Shape::Slab(s) = s else {
                continue;
            };
            let (lo, hi) = s.bounds();
            for (x, y) in grid([lo[0], hi[0]], [lo[1], hi[1]]) {
                let z = s.top_at([x, y]);
                if (z - level.z_floor).abs() < 1.2 && s.covers([x, y]) {
                    floor.insert(cell([x, y]), z as f32);
                }
            }
        }
        Self {
            raised,
            floor,
            level: level.z_floor,
        }
    }

    /// Heights of the floor by cells along x in the area of a tile, NaN where
    /// there is none. None if there is none at all.
    pub fn under_tile(&self, key: TileKey) -> Option<Vec<f32>> {
        let n = (TILE_SIZE_M / CELL).round() as usize;
        let corner = key.corner();
        let at = |i: usize| {
            let c = [i / n, i % n].map(|v| (v as f64 + 0.5) * CELL);
            let c = cell([corner[0] + c[0], corner[1] + c[1]]);
            self.floor.get(&c).copied().unwrap_or(f32::NAN)
        };
        let all: Vec<f32> = (0..n * n).map(at).collect();
        all.iter().any(|z| !z.is_nan()).then_some(all)
    }

    pub fn floor(&self, p: V3) -> f64 {
        let z = self.floor.get(&cell([p[0], p[1]]));
        z.map_or(self.level, |z| f64::from(*z))
    }

    /// Heights of a place over everything below that one can stand on, the
    /// floor first.
    pub fn over(&self, p: V3) -> impl Iterator<Item = f64> + '_ {
        let raised = self.raised.get(&cell([p[0], p[1]]));
        let raised = raised.into_iter().flatten().map(|z| f64::from(*z));
        std::iter::once(self.floor(p))
            .chain(raised)
            .map(move |z| p[2] - z)
    }

    /// The same, also over what is right beside it: a railing stands at the
    /// edge of what it guards, or just outside.
    pub fn beside(&self, p: V3) -> impl Iterator<Item = f64> + '_ {
        const ASIDE: f64 = 0.15;
        let around = [
            [0.0, 0.0],
            [ASIDE, 0.0],
            [-ASIDE, 0.0],
            [0.0, ASIDE],
            [0.0, -ASIDE],
        ];
        around
            .into_iter()
            .flat_map(move |[x, y]| self.over([p[0] + x, p[1] + y, p[2]]))
    }
}

/// Places in a rectangle, closer to each other than the cells.
fn grid(a: [f64; 2], b: [f64; 2]) -> impl Iterator<Item = (f64, f64)> {
    let steps = |r: [f64; 2]| ((r[1] - r[0]) / (0.7 * CELL)).ceil().max(1.0) as usize;
    let (n, m) = (steps(a), steps(b));
    let at = |r: [f64; 2], k: usize, n: usize| r[0] + (r[1] - r[0]) * (k as f64 + 0.5) / n as f64;
    (0..n).flat_map(move |i| (0..m).map(move |k| (at(a, i, n), at(b, k, m))))
}
