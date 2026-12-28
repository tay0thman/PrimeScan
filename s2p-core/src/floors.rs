//! Finds the floors of a building in its thinned copy.
//!
//! The building is seen from above as a grid of 20 cm cells. Each cell lists//! the horizontal surfaces in it by height. Neighboring cells at about the same
//! height form sheets: a floor, a ceiling, a desk. A floor is a height where
//! sheets that face up, with room to stand and something overhead, cover the
//! most area.
//!
//! Which way a sheet faces comes from the scanner positions. Unified scans
//! have none, or meaningless ones. Then it follows from the free space: there
//! is a room above a floor, and below a ceiling.

use crate::error::Result;
use crate::ingest::IngestOptions;
use crate::manifest::WorkFolder;
use crate::merge::for_each_tile;
use crate::progress::Progress;
use crate::thin::{read_thin, ThinIndex, ThinRecord, ThinTile};
use crate::tile::{TILE_SIZE_M, TILE_UNITS, UNITS_PER_M};
use crate::tile_writer::MemoryPool;
use rayon::prelude::*;
use std::collections::BTreeMap;
use std::sync::atomic::Ordering::Relaxed;

const CELL_M: f64 = 0.2;
/// Cells along the edge of a tile.
const CELLS: usize = 20;
const CELL_UNITS: usize = TILE_UNITS as usize / CELLS;
const CELL_AREA: f64 = CELL_M * CELL_M;

/// Surfaces up to 10 degrees off level count as horizontal: cosine of 10.
const LEVEL_COSINE: f64 = 0.985;
/// Fewer points in a cell are taken for noise.
const MIN_POINTS: usize = 3;
/// Largest step in height inside one surface.
const STEP_M: f32 = 0.03;
/// Surfaces closer than this are one surface measured twice.
const SAME_M: f32 = 0.08;
/// Least height of a room.
const ROOM_M: f32 = 2.0;
/// Least height from one floor to the next.
const MIN_STORY_M: f64 = 2.2;
/// Half the height range that counts towards one floor.
const WINDOW_M: f64 = 0.05;
/// A sheet needs this many cells that are surrounded by it. Rules out pipes,
/// steps and beams, however long.
const MIN_INNER_CELLS: u32 = 25;
/// Least area of a floor, and its least share of the largest floor.
const MIN_AREA_M2: f64 = 10.0;
const MIN_SHARE: f64 = 0.05;
const MAX_NOT_USED: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Floor {
    /// Relative to the origin shift.
    pub z: f64,
    /// Height of the most common ceiling above it.
    pub ceiling: Option<f64>,
    pub area_m2: f64,
    /// The highest floor, mostly without anything above it.
    pub is_roof: bool,
}

/// A large horizontal surface that was not taken for a floor.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NotUsed {
    pub z: f64,
    pub area_m2: f64,
    pub why: Why,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Why {
    /// Too close to the floor with this index.
    NearFloor(usize),
    /// Nothing above it, as outdoors.
    Uncovered,
    /// Another floor below it, but no ceiling in between.
    Floating,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Found {
    /// From low to high.
    pub floors: Vec<Floor>,
    pub not_used: Vec<NotUsed>,
    /// False if the scan has no scanner positions, or they make no sense.
    pub scanners_used: bool,
}

pub(crate) fn find_floors(
    work: &WorkFolder,
    index: &ThinIndex,
    options: &IngestOptions,
    progress: &Progress,
) -> Result<Found> {
    let pool = MemoryPool::new(options.max_ram / 2);
    let threads = options.thread_pool()?;
    progress
        .tiles_total
        .store(index.tiles.len() as u64, Relaxed);
    progress.tiles_done.store(0, Relaxed);

    // Tiles above each other together make up the cells.
    let mut columns: BTreeMap<(i32, i32), Vec<&ThinTile>> = BTreeMap::new();
    for t in &index.tiles {
        columns.entry((t.key.x, t.key.y)).or_default().push(t);
    }
    threads.install(|| {
        let blocks = for_each_tile(columns.into_iter().collect(), progress, |(at, tiles)| {
            tiles
                .iter()
                .take(1)
                .for_each(|t| progress.working_at(t.key));
            let mut raw = RawBlock::default();
            for tile in tiles {
                let _reserved = pool.take(tile.count * 2 * size_of::<ThinRecord>() as u64);
                raw.add(tile.key.z, &read_thin(work, tile)?);
            }
            Ok((*at, raw))
        })?;
        Ok(decide(&blocks))
    })
}

fn decide(blocks: &[((i32, i32), RawBlock)]) -> Found {
    let any_side = blocks.iter().any(|(_, b)| b.any_side);
    if any_side {
        let map = Map::new(blocks, true);
        if map.sides_make_sense() {
            return map.floors(true);
        }
    }
    Map::new(blocks, false).floors(false)
}

/// Which way a surface faces.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Side {
    Unknown,
    Up,
    Down,
}

/// The points of a block of cells that lie on horizontal surfaces.
#[derive(Default)]
struct RawBlock {
    points: Vec<RawPoint>,
    /// Highest points per cell. The lowest of them counts, so a few stray
    /// points do not matter.
    tops: Vec<[f32; 4]>,
    any_side: bool,
}

#[derive(Clone, Copy, Debug)]
struct RawPoint {
    cell: u16,
    side: Side,
    z: f32,
}

impl RawBlock {
    fn add(&mut self, tile_z: i32, records: &[ThinRecord]) {
        self.tops.resize(CELLS * CELLS, [f32::NEG_INFINITY; 4]);
        let base = f64::from(tile_z) * TILE_SIZE_M;
        for r in records {
            let [cx, cy] = [r.pos[0], r.pos[1]].map(|v| usize::from(v) / CELL_UNITS);
            let cell = cx * CELLS + cy;
            let z = (base + f64::from(r.pos[2]) / UNITS_PER_M) as f32;
            self.add_top(cell, z);
            let Some(n) = r.normal().filter(|n| n[2].abs() >= LEVEL_COSINE) else {
                continue;
            };
            let side = match (r.side_known(), n[2] > 0.0) {
                (false, _) => Side::Unknown,
                (true, true) => Side::Up,
                (true, false) => Side::Down,
            };
            self.any_side |= side != Side::Unknown;
            let cell = cell as u16;
            self.points.push(RawPoint { cell, side, z });
        }
    }

    fn add_top(&mut self, cell: usize, z: f32) {
        let top = &mut self.tops[cell];
        if z > top[3] {
            top[3] = z;
            top.sort_by(|a, b| b.total_cmp(a));
        }
    }

    /// Joins the points into one surface per cell and height.
    fn surfaces(&self, use_sides: bool) -> Vec<Surface> {
        let mut points = self.points.clone();
        if !use_sides {
            points.iter_mut().for_each(|p| p.side = Side::Unknown);
        }
        points.sort_unstable_by(|a, b| {
            (a.cell, a.side)
                .cmp(&(b.cell, b.side))
                .then(a.z.total_cmp(&b.z))
        });
        let same = |a: &RawPoint, b: &RawPoint| {
            (a.cell, a.side) == (b.cell, b.side) && b.z - a.z <= STEP_M
        };
        let mut out: Vec<Surface> = points
            .chunk_by(same)
            .filter(|c| c.len() >= MIN_POINTS)
            .map(|c| Surface {
                cell: c[0].cell,
                side: c[0].side,
                z: (c.iter().map(|p| f64::from(p.z)).sum::<f64>() / c.len() as f64) as f32,
            })
            .collect();
        out.sort_unstable_by(|a, b| a.cell.cmp(&b.cell).then(a.z.total_cmp(&b.z)));
        out
    }
}

/// A horizontal surface in one cell.
#[derive(Clone, Copy, Debug)]
struct Surface {
    cell: u16,
    side: Side,
    z: f32,
}

/// All surfaces of the building.
struct Map {
    surfaces: Vec<Surface>,
    /// For each surface, the sheet it belongs to.
    sheet: Vec<u32>,
    sheets: Vec<Sheet>,
    blocks: Vec<Block>,
}

struct Block {
    /// Start of each cell in `Map::surfaces`, and the end of the last one.
    starts: Vec<u32>,
    /// Highest point in or right next to each cell.
    tops: Vec<f32>,
}

#[derive(Clone, Copy, Debug, Default)]
struct Sheet {
    inner: u32,
    /// Cells where the free space around says it faces up, and down.
    up: u32,
    down: u32,
}

type Blocks = BTreeMap<(i32, i32), usize>;

/// Block and cell of a position in the grid of all cells.
fn find_cell(known: &Blocks, x: i32, y: i32) -> Option<(usize, usize)> {
    let n = CELLS as i32;
    let block = known.get(&(x.div_euclid(n), y.div_euclid(n)))?;
    let cell = x.rem_euclid(n) * n + y.rem_euclid(n);
    Some((*block, cell as usize))
}

const AROUND: [(i32, i32); 8] = [
    (-1, -1),
    (-1, 0),
    (-1, 1),
    (0, -1),
    (0, 1),
    (1, -1),
    (1, 0),
    (1, 1),
];

impl Map {
    fn new(raw: &[((i32, i32), RawBlock)], use_sides: bool) -> Self {
        let known: Blocks = raw
            .iter()
            .enumerate()
            .map(|(i, (at, _))| (*at, i))
            .collect();
        let per_block: Vec<Vec<Surface>> =
            raw.par_iter().map(|(_, b)| b.surfaces(use_sides)).collect();
        let mut surfaces = Vec::with_capacity(per_block.iter().map(Vec::len).sum());
        let mut blocks = Vec::with_capacity(raw.len());
        for (((bx, by), _), list) in raw.iter().zip(per_block) {
            let mut starts = vec![0u32; CELLS * CELLS + 1];
            for s in &list {
                starts[usize::from(s.cell) + 1] += 1;
            }
            let mut sum = surfaces.len() as u32;
            for s in &mut starts {
                sum += *s;
                *s = sum;
            }
            surfaces.extend(list);
            let top = |x: i32, y: i32| {
                let (b, c) = find_cell(&known, x, y)?;
                raw[b].1.tops.get(c).map(|t| t[3])
            };
            let tops = (0..CELLS * CELLS).map(|cell| {
                let x = bx * CELLS as i32 + (cell / CELLS) as i32;
                let y = by * CELLS as i32 + (cell % CELLS) as i32;
                let near = AROUND.iter().chain(&[(0, 0)]);
                near.filter_map(|(dx, dy)| top(x + dx, y + dy))
                    .fold(f32::NEG_INFINITY, f32::max)
            });
            blocks.push(Block {
                starts,
                tops: tops.collect(),
            });
        }
        let mut map = Self {
            sheet: (0..surfaces.len() as u32).collect(),
            sheets: vec![Sheet::default(); surfaces.len()],
            surfaces,
            blocks,
        };
        map.join(raw, &known);
        map.look_at_space();
        map
    }

    fn cell(&self, block: usize, cell: usize) -> std::ops::Range<usize> {
        let s = &self.blocks[block].starts;
        s[cell] as usize..s[cell + 1] as usize
    }

    /// Joins surfaces of neighboring cells into sheets.
    fn join(&mut self, raw: &[((i32, i32), RawBlock)], known: &Blocks) {
        /// Of 8 cells around; allows for a gap in the scan.
        const SURROUNDED: usize = 6;
        let mut inner = vec![false; self.surfaces.len()];
        for (block, ((bx, by), _)) in raw.iter().enumerate() {
            for cell in 0..CELLS * CELLS {
                let own = self.cell(block, cell);
                if own.is_empty() {
                    continue;
                }
                let x = bx * CELLS as i32 + (cell / CELLS) as i32;
                let y = by * CELLS as i32 + (cell % CELLS) as i32;
                let around = AROUND.map(|(dx, dy)| find_cell(known, x + dx, y + dy));
                for i in own {
                    let s = self.surfaces[i];
                    let mut touching = 0;
                    for (b, c) in around.iter().flatten() {
                        let next = self.cell(*b, *c).find(|&k| {
                            let t = self.surfaces[k];
                            t.side == s.side && (t.z - s.z).abs() <= STEP_M
                        });
                        if let Some(k) = next {
                            touching += 1;
                            union(&mut self.sheet, i as u32, k as u32);
                        }
                    }
                    inner[i] = touching >= SURROUNDED;
                }
            }
        }
        for i in 0..self.sheet.len() {
            let root = root(&mut self.sheet, i as u32);
            self.sheet[i] = root;
            self.sheets[root as usize].inner += u32::from(inner[i]);
        }
    }

    /// Judges from the free space in each cell which way its sheets face.
    fn look_at_space(&mut self) {
        for block in 0..self.blocks.len() {
            for cell in 0..CELLS * CELLS {
                for i in self.cell(block, cell) {
                    let (above, below) = (
                        self.next_above(block, cell, i),
                        self.next_below(block, cell, i),
                    );
                    let z = self.surfaces[i].z;
                    let room_above = above.map(|k| self.surfaces[k].z - z >= ROOM_M);
                    let room_below = below.map(|k| z - self.surfaces[k].z >= ROOM_M);
                    let sheet = &mut self.sheets[self.sheet[i] as usize];
                    match (room_above, room_below) {
                        (Some(true), None | Some(false)) | (None, Some(false)) => sheet.up += 1,
                        (None | Some(false), Some(true)) => sheet.down += 1,
                        _ => {}
                    }
                }
            }
        }
    }

    fn next_above(&self, block: usize, cell: usize, i: usize) -> Option<usize> {
        let z = self.surfaces[i].z;
        let mut rest = i + 1..self.cell(block, cell).end;
        rest.find(|&k| self.surfaces[k].z - z > SAME_M)
    }

    fn next_below(&self, block: usize, cell: usize, i: usize) -> Option<usize> {
        let z = self.surfaces[i].z;
        let mut rest = (self.cell(block, cell).start..i).rev();
        rest.find(|&k| z - self.surfaces[k].z > SAME_M)
    }

    /// Whether the scanner positions agree with the free space. Unified scans
    /// often carry a position that no scanner ever had, which is still right
    /// for about half of the surfaces.
    fn sides_make_sense(&self) -> bool {
        const LEAST: f64 = 0.8;

        let (mut agree, mut differ) = (0u64, 0u64);
        for (i, s) in self.surfaces.iter().enumerate() {
            let sheet = &self.sheets[self.sheet[i] as usize];
            if self.sheet[i] as usize != i || sheet.inner < MIN_INNER_CELLS {
                continue;
            }
            let (up, down) = (u64::from(sheet.up), u64::from(sheet.down));
            match s.side {
                Side::Up => (agree, differ) = (agree + up, differ + down),
                Side::Down => (agree, differ) = (agree + down, differ + up),
                Side::Unknown => {}
            }
        }
        agree as f64 >= LEAST * (agree + differ) as f64
    }

    fn side(&self, i: usize) -> Side {
        let sheet = &self.sheets[self.sheet[i] as usize];
        match self.surfaces[i].side {
            Side::Unknown if sheet.up > sheet.down => Side::Up,
            Side::Unknown if sheet.down > sheet.up => Side::Down,
            side => side,
        }
    }

    /// Cells one can stand in, and those under furniture on the same floor.
    fn standing(&self) -> Vec<Spot> {
        #[derive(Clone, Copy, Default)]
        struct Tally {
            /// Cells with room to stand, and with something low above them.
            free: u32,
            blocked: u32,
            /// Cells with another floor right below, and with an underside.
            floating: u32,
            slab: u32,
        }
        let mut tally = vec![Tally::default(); self.sheets.len()];
        let mut found: Vec<(u32, Spot)> = Vec::new();
        for block in 0..self.blocks.len() {
            for cell in 0..CELLS * CELLS {
                for i in self.cell(block, cell) {
                    let sheet = self.sheet[i];
                    let side = self.side(i);
                    if self.sheets[sheet as usize].inner < MIN_INNER_CELLS || side == Side::Down {
                        continue;
                    }
                    let tally = &mut tally[sheet as usize];
                    let z = self.surfaces[i].z;
                    let mut spot = Spot {
                        z: f64::from(z),
                        up: side == Side::Up,
                        covered: false,
                        blocked: false,
                        floating: false,
                        ceiling: None,
                    };
                    if let Some(k) = self.next_below(block, cell, i) {
                        let room = z - self.surfaces[k].z >= ROOM_M;
                        spot.floating = self.side(k) == Side::Up;
                        tally.floating += u32::from(spot.floating);
                        tally.slab += u32::from(!room && self.side(k) == Side::Down);
                    }
                    match self
                        .next_above(block, cell, i)
                        .map(|k| (self.surfaces[k].z, self.side(k)))
                    {
                        Some((above, _)) if above - z < ROOM_M => spot.blocked = true,
                        // Under a surface that faces up lies its own slab, so
                        // this is a mirror image or something was not seen.
                        Some((_, Side::Up)) => {}
                        Some((above, _)) => {
                            spot.covered = spot.up;
                            spot.ceiling = Some(f64::from(above));
                        }
                        None => {
                            spot.covered = spot.up && self.blocks[block].tops[cell] - z >= ROOM_M
                        }
                    }
                    tally.free += u32::from(spot.covered);
                    tally.blocked += u32::from(spot.blocked);
                    found.push((sheet, spot));
                }
            }
        }
        found
            .into_iter()
            .filter_map(|(sheet, mut spot)| {
                let t = tally[sheet as usize];
                // A real floor above a room has an underside, though it may
                // not be seen everywhere. Tops of shelves have none, nor do
                // mirror images of the story above.
                spot.floating &= t.floating > t.slab;
                if spot.blocked {
                    // Under furniture, if the rest of this floor is free.
                    spot.covered = spot.up && t.free > t.blocked;
                    return spot.covered.then_some(spot);
                }
                Some(spot)
            })
            .collect()
    }

    fn floors(&self, scanners_used: bool) -> Found {
        let mut spots = self.standing();
        spots.sort_unstable_by(|a, b| a.z.total_cmp(&b.z));
        let (floors, not_used) = choose(&spots);
        Found {
            floors,
            not_used,
            scanners_used,
        }
    }
}

/// A cell of a horizontal surface with room to stand.
#[derive(Clone, Copy, Debug)]
struct Spot {
    z: f64,
    /// There is something overhead.
    covered: bool,
    up: bool,
    /// Too low to stand, such as under a desk.
    blocked: bool,
    /// There is another floor below, but no ceiling in between.
    floating: bool,
    ceiling: Option<f64>,
}

/// Picks the floors, largest first. `spots` must be sorted by height.
fn choose(spots: &[Spot]) -> (Vec<Floor>, Vec<NotUsed>) {
    let heights =
        |test: fn(&&Spot) -> bool| -> Vec<f64> { spots.iter().filter(test).map(|s| s.z).collect() };
    let covered = heights(|s| s.covered && !s.floating);
    let open = heights(|s| s.up && !s.covered && !s.floating);

    let far = |z: f64, floors: &[(f64, f64)], from: f64| {
        floors.iter().all(|(f, _)| (f - z).abs() >= from)
    };
    let mut floors: Vec<(f64, f64)> = Vec::new();
    let mut least = MIN_AREA_M2;
    while let Some((z, area)) = peak(&covered, |z| far(z, &floors, MIN_STORY_M)) {
        if area < least {
            break;
        }
        floors.push((z, area));
        least = least.max(area * MIN_SHARE);
    }
    // A roof is the one floor without anything above it.
    let highest = floors.iter().map(|f| f.0).fold(f64::NEG_INFINITY, f64::max);
    if let Some((z, area)) = peak(&open, |z| z >= highest + MIN_STORY_M) {
        if area >= least {
            floors.push((z, area));
        }
    }
    if floors.is_empty() {
        // Not enough to tell up from down, such as a single surface.
        let all = heights(|_| true);
        floors.extend(peak(&all, |_| true).filter(|(_, area)| *area >= least));
    }
    floors.sort_by(|a, b| a.0.total_cmp(&b.0));

    let area_at = |heights: &[f64], z: f64| {
        let near = heights.iter().filter(|h| (*h - z).abs() <= WINDOW_M);
        near.count() as f64 * CELL_AREA
    };
    let mut not_used: Vec<NotUsed> = Vec::new();
    let all = heights(|s| s.up);
    while not_used.len() < MAX_NOT_USED {
        // Just below a floor is the underside of its slab.
        let slab = |z: f64| floors.iter().any(|(f, _)| (0.0..0.6).contains(&(f - z)));
        let free = |z: f64| {
            far(z, &floors, 2.5 * WINDOW_M)
                && !slab(z)
                && not_used.iter().all(|n| (n.z - z).abs() >= 4.0 * WINDOW_M)
        };
        let Some((z, area_m2)) = peak(&all, free).filter(|(_, area)| *area >= least) else {
            break;
        };
        let near = floors.iter().position(|(f, _)| (f - z).abs() < MIN_STORY_M);
        let floating = area_m2 - area_at(&covered, z) - area_at(&open, z);
        let why = match near {
            _ if floating > area_m2 / 2.0 => Why::Floating,
            Some(i) if area_at(&open, z) < area_m2 / 2.0 => Why::NearFloor(i),
            _ => Why::Uncovered,
        };
        not_used.push(NotUsed { z, area_m2, why });
    }
    not_used.sort_by(|a, b| a.z.total_cmp(&b.z));

    let floors: Vec<Floor> = floors
        .iter()
        .map(|&(z, area_m2)| {
            // Parts of a roof can lie under equipment.
            let open = area_at(&open, z);
            let highest = floors.iter().all(|f| f.0 <= z);
            let is_roof = highest && floors.len() > 1 && open >= area_m2;
            Floor {
                z,
                area_m2: if is_roof { area_m2.max(open) } else { area_m2 },
                ceiling: ceiling(spots, z).filter(|_| !is_roof),
                is_roof,
            }
        })
        .collect();
    (floors, not_used)
}

/// The height with the most area around it, and that area. Only heights
/// allowed by `free` count. `heights` must be sorted.
fn peak(heights: &[f64], free: impl Fn(f64) -> bool) -> Option<(f64, f64)> {
    let heights: Vec<f64> = heights.iter().copied().filter(|&z| free(z)).collect();
    let (mut first, mut best) = (0, 0..0);
    for end in 1..=heights.len() {
        while heights[end - 1] - heights[first] > 2.0 * WINDOW_M {
            first += 1;
        }
        if end - first > best.len() {
            best = first..end;
        }
    }
    let area = best.len() as f64 * CELL_AREA;
    let middle = heights.get(best.start + best.len() / 2)?;
    Some((*middle, area))
}

/// The most common ceiling height over a floor.
fn ceiling(spots: &[Spot], floor: f64) -> Option<f64> {
    /// Share of the floor that must have that ceiling.
    const LEAST: f64 = 0.1;
    let on_floor = || spots.iter().filter(|s| (s.z - floor).abs() <= WINDOW_M);
    let mut heights: Vec<f64> = on_floor().filter_map(|s| s.ceiling).collect();
    heights.sort_by(f64::total_cmp);
    let (z, area) = peak(&heights, |_| true)?;
    (area >= LEAST * CELL_AREA * on_floor().count() as f64).then_some(z)
}

fn root(parent: &mut [u32], mut i: u32) -> u32 {
    while parent[i as usize] != i {
        let up = parent[parent[i as usize] as usize];
        parent[i as usize] = up;
        i = up;
    }
    i
}

fn union(parent: &mut [u32], a: u32, b: u32) {
    let (a, b) = (root(parent, a), root(parent, b));
    // The lower number wins, so the result does not depend on the order.
    parent[a.max(b) as usize] = a.min(b);
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    /// Cells at a height, as many as cover an area.
    fn spots(z: f64, area: f64, ceiling: Option<f64>) -> Vec<Spot> {
        let n = (area / CELL_AREA).round() as usize;
        vec![
            Spot {
                z,
                covered: ceiling.is_some(),
                up: true,
                blocked: false,
                floating: false,
                ceiling
            };
            n
        ]
    }

    fn pick(parts: &[(f64, f64, Option<f64>)]) -> (Vec<Floor>, Vec<NotUsed>) {
        let mut all: Vec<Spot> = parts.iter().flat_map(|&(z, a, c)| spots(z, a, c)).collect();
        all.sort_by(|a, b| a.z.total_cmp(&b.z));
        choose(&all)
    }

    fn heights(f: &[Floor]) -> Vec<f64> {
        f.iter().map(|f| f.z).collect()
    }

    #[test]
    fn desks_and_landings_are_not_floors() {
        let (floors, not_used) = pick(&[
            (0.0, 300.0, Some(2.7)),
            (0.74, 90.0, Some(2.7)),
            (2.0, 4.0, Some(4.5)),
            (4.0, 280.0, Some(6.7)),
        ]);
        assert_eq!(heights(&floors), [0.0, 4.0]);
        assert_eq!(floors[0].ceiling, Some(2.7));
        assert!((floors[0].area_m2 - 300.0).abs() < 0.1);
        assert_eq!(not_used.len(), 1);
        assert_eq!(not_used[0].why, Why::NearFloor(0));
    }

    #[test]
    fn the_ground_outside_is_not_a_floor_but_a_roof_is() {
        let (floors, not_used) = pick(&[
            (-0.4, 2000.0, None),
            (0.0, 300.0, Some(2.7)),
            (4.0, 300.0, Some(6.7)),
            (7.2, 290.0, None),
        ]);
        assert_eq!(heights(&floors), [0.0, 4.0, 7.2]);
        assert_eq!(floors[2].ceiling, None);
        assert!(floors[2].is_roof && !floors[1].is_roof);
        // It lies less than a slab below the floor, so it is not worth a note.
        assert!(not_used.is_empty());
        // Below the building, with nothing near it.
        let (floors, not_used) = pick(&[(-5.0, 2000.0, None), (0.0, 300.0, Some(2.7))]);
        assert_eq!(heights(&floors), [0.0]);
        assert_eq!(not_used[0].why, Why::Uncovered);
    }

    #[test]
    fn a_roof_with_equipment_counts_in_full() {
        let (floors, _) = pick(&[
            (0.0, 300.0, Some(2.7)),
            (4.0, 270.0, None),
            (4.0, 30.0, Some(7.0)),
        ]);
        assert_eq!(heights(&floors), [0.0, 4.0]);
        assert!(floors[1].is_roof && (floors[1].area_m2 - 270.0).abs() < 0.1);
        assert_eq!(floors[1].ceiling, None);
    }

    #[test]
    fn an_uneven_floor_is_one_floor() {
        let parts: Vec<_> = (0..40)
            .map(|i| (f64::from(i) * 0.002 - 0.04, 10.0, Some(3.0)))
            .collect();
        let (floors, not_used) = pick(&parts);
        assert_eq!(floors.len(), 1);
        assert!(floors[0].z.abs() < 0.005, "{floors:?}");
        assert!(not_used.is_empty());
    }

    #[test]
    fn nothing_and_almost_nothing_have_no_floors() {
        assert!(pick(&[]).0.is_empty());
        assert!(pick(&[(0.0, 5.0, Some(2.7))]).0.is_empty());
        // A single surface, seen without anything else.
        assert_eq!(heights(&pick(&[(1.5, 50.0, None)]).0), [1.5]);
    }
}
