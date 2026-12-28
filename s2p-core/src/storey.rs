//! What one story of the building looks like from above: upright surfaces in
//! small cells, and the level surfaces over and under each place.

use crate::error::Result;
use crate::fit::Cache;
use crate::merge::for_each_tile;
use crate::progress::Progress;
use crate::thin::ThinIndex;
use crate::tile::{TileKey, TILE_SIZE_M, TILE_UNITS, UNITS_PER_M};
use std::collections::{BTreeMap, HashMap};

/// Edge of a cell of upright surface, seen from above.
pub(crate) const CELL: f64 = 0.025;
/// Cells along the edge of a tile.
const CELLS: usize = 160;
const CELL_UNITS: usize = TILE_UNITS as usize / CELLS;
/// Heights are told apart in steps of this size.
pub(crate) const RISE: f64 = 0.1;
/// Edge of a cell of level surface.
pub(crate) const PLATE: f64 = 0.1;
const PLATES: usize = 40;
const PLATE_UNITS: usize = TILE_UNITS as usize / PLATES;
/// Surfaces rougher than this are something else.
const MAX_SPREAD: f64 = 0.006;
/// Upright and level: limits for the vertical part of the direction.
const UPRIGHT: f64 = 0.12;
const LEVEL: f64 = 0.97;

/// Heights that belong to a story.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Heights {
    pub floor: f64,
    pub top: f64,
}

/// The upright surface in one cell.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Upright {
    /// Average position.
    pub at: [f64; 2],
    /// Direction across the surface, turned to the upper half plane, and how
    /// uniform it is, from 0 to 1.
    pub normal: [f64; 2],
    pub uniform: f32,
    /// Heights with points, in steps of `RISE` from the floor.
    pub rises: u128,
    /// Highest point.
    pub top: f32,
}

/// A level surface in one cell.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Plate {
    pub z: f32,
    pub points: u16,
}

#[derive(Default)]
pub(crate) struct Storey {
    pub upright: HashMap<[i32; 2], Upright>,
    /// From low to high.
    pub plates: HashMap<[i32; 2], Vec<Plate>>,
}

pub(crate) fn cell_at(p: [f64; 2]) -> [i32; 2] {
    p.map(|v| (v / CELL).floor() as i32)
}

pub(crate) fn plate_at(p: [f64; 2]) -> [i32; 2] {
    p.map(|v| (v / PLATE).floor() as i32)
}

#[derive(Clone, Copy, Default)]
struct Sums {
    n: u32,
    at: [f32; 2],
    /// Doubled angles, so that both sides of a surface count as the same.
    turn: [f32; 2],
    rises: u128,
    top: f32,
}

type Part = (Vec<([i32; 2], Upright)>, Vec<([i32; 2], Vec<Plate>)>);

impl Storey {
    pub fn read(
        cache: &Cache,
        index: &ThinIndex,
        heights: Heights,
        progress: &Progress,
    ) -> Result<Self> {
        let mut stacks: BTreeMap<[i32; 2], Vec<TileKey>> = BTreeMap::new();
        for t in &index.tiles {
            let low = t.key.corner()[2];
            if low < heights.top && low + TILE_SIZE_M > heights.floor - 0.3 {
                stacks.entry([t.key.x, t.key.y]).or_default().push(t.key);
            }
        }
        let parts = for_each_tile(stacks.into_iter().collect(), progress, |(at, keys)| {
            keys.iter().take(1).for_each(|k| progress.working_at(*k));
            read_stack(cache, *at, keys, heights)
        })?;
        let mut out = Self::default();
        for (upright, plates) in parts {
            out.upright.extend(upright);
            out.plates.extend(plates);
        }
        Ok(out)
    }

    /// Lowest level surface with room to stand under it, around a place. The
    /// top of the story if there is none.
    pub fn ceiling(&self, p: [f64; 2], around: f64, h: Heights) -> f64 {
        const ROOM: f64 = 2.0;
        let mut found = vec![];
        let [cx, cy] = plate_at(p);
        let reach = (around / PLATE).ceil() as i32;
        for x in cx - reach..=cx + reach {
            for y in cy - reach..=cy + reach {
                let above = self.plates.get(&[x, y]).and_then(|l| {
                    let mut z = l.iter().map(|q| f64::from(q.z));
                    z.find(|z| *z > h.floor + ROOM)
                });
                found.extend(above);
            }
        }
        found.sort_unstable_by(f64::total_cmp);
        found.get(found.len() / 2).copied().unwrap_or(h.top)
    }

    /// Typical height of the level surfaces around a place between two heights.
    pub fn typical_above(&self, p: [f64; 2], around: f64, [low, high]: [f64; 2]) -> Option<f64> {
        const LEAST: usize = 30;
        let [cx, cy] = plate_at(p);
        let reach = (around / PLATE).ceil() as i32;
        let cells =
            (cx - reach..=cx + reach).flat_map(|x| (cy - reach..=cy + reach).map(move |y| [x, y]));
        let mut found: Vec<f64> = cells
            .filter_map(|c| self.plates.get(&c))
            .flatten()
            .map(|q| f64::from(q.z))
            .filter(|z| (low..high).contains(z))
            .collect();
        found.sort_unstable_by(f64::total_cmp);
        (found.len() >= LEAST).then(|| found[found.len() / 2])
    }

    /// The top of something upright. Right below a ceiling surfaces have no
    /// clear direction, so the last bit is missing.
    pub fn snapped(&self, top: f64, p: [f64; 2], around: f64, h: Heights) -> f64 {
        let ceiling = self.ceiling(p, around, h);
        if (0.0..0.15).contains(&(ceiling - top)) {
            ceiling
        } else {
            top
        }
    }

    /// Whether anything level is seen near a place between two heights.
    pub fn has_plate(&self, p: [f64; 2], low: f64, high: f64) -> bool {
        let plates = self.plates.get(&plate_at(p));
        plates.is_some_and(|l| l.iter().any(|q| (low..high).contains(&f64::from(q.z))))
    }
}

fn read_stack(cache: &Cache, at: [i32; 2], keys: &[TileKey], heights: Heights) -> Result<Part> {
    /// Fewer heights are clutter.
    const MIN_RISES: u32 = 3;
    const MIN_POINTS: u32 = 5;
    /// Largest step inside one level surface.
    const STEP: f32 = 0.02;
    const MIN_LEVEL: usize = 4;
    let mut sums = vec![Sums::default(); CELLS * CELLS];
    let mut level: Vec<(u16, f32)> = vec![];
    for key in keys {
        let Some(records) = cache.get(*key)? else {
            continue;
        };
        let base = key.corner()[2];
        for r in records.iter() {
            let Some(n) = r.normal().filter(|_| r.spread() < MAX_SPREAD) else {
                continue;
            };
            let z = base + f64::from(r.pos[2]) / UNITS_PER_M;
            if z < heights.floor - 0.3 || z >= heights.top {
                continue;
            }
            if n[2].abs() > LEVEL {
                let [x, y] = [r.pos[0], r.pos[1]].map(|v| usize::from(v) / PLATE_UNITS);
                level.push(((x * PLATES + y) as u16, z as f32));
                continue;
            }
            let rise = ((z - heights.floor) / RISE).floor();
            if n[2].abs() > UPRIGHT || !(0.0..128.0).contains(&rise) {
                continue;
            }
            let [x, y] = [r.pos[0], r.pos[1]].map(|v| usize::from(v) / CELL_UNITS);
            let s = &mut sums[x * CELLS + y];
            s.n += 1;
            for i in 0..2 {
                s.at[i] += f32::from(r.pos[i]);
            }
            let [a, b] = [n[0] as f32, n[1] as f32];
            s.turn[0] += a * a - b * b;
            s.turn[1] += 2.0 * a * b;
            if s.rises == 0 || z as f32 > s.top {
                s.top = z as f32;
            }
            s.rises |= 1 << rise as u32;
        }
    }
    let corner = [0, 1].map(|i| f64::from(at[i]) * TILE_SIZE_M);
    let own = |i: usize, along: usize| {
        let (x, y) = ((i / along) as i32, (i % along) as i32);
        [at[0] * along as i32 + x, at[1] * along as i32 + y]
    };
    let mut upright = vec![];
    for (i, s) in sums.iter().enumerate() {
        if s.n < MIN_POINTS || s.rises.count_ones() < MIN_RISES {
            continue;
        }
        let n = f64::from(s.n);
        let (sin, cos) = (0.5 * f64::from(s.turn[1]).atan2(f64::from(s.turn[0]))).sin_cos();
        upright.push((
            own(i, CELLS),
            Upright {
                at: [0, 1].map(|k| corner[k] + f64::from(s.at[k]) / n / UNITS_PER_M),
                normal: [cos, sin],
                uniform: s.turn[0].hypot(s.turn[1]) / s.n as f32,
                rises: s.rises,
                top: s.top,
            },
        ));
    }
    level.sort_unstable_by(|a, b| a.0.cmp(&b.0).then(a.1.total_cmp(&b.1)));
    let mut plates: Vec<([i32; 2], Vec<Plate>)> = vec![];
    for c in level.chunk_by(|a, b| a.0 == b.0 && b.1 - a.1 < STEP) {
        if c.len() < MIN_LEVEL {
            continue;
        }
        let plate = Plate {
            z: c.iter().map(|p| p.1).sum::<f32>() / c.len() as f32,
            points: c.len().min(usize::from(u16::MAX)) as u16,
        };
        let cell = own(usize::from(c[0].0), PLATES);
        match plates.last_mut() {
            Some((at, list)) if *at == cell => list.push(plate),
            _ => plates.push((cell, vec![plate])),
        }
    }
    Ok((upright, plates))
}
