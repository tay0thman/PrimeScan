//! Stage 2: a thinned copy of the tiles with one point per cubic centimeter
//! and the direction its surface faces.
//!
//! Every surface then has about the same number of points per area, however
//! close the scanner stood, and there are few enough of them to search. Later
//! steps look for shapes here and then measure them on the full tiles.
//!
//! Thin tile file, little-endian:
//!
//! | Bytes | Content |
//! |---|---|
//! | 0..8 | magic `S2PTHIN1` |
//! | 8..12 | record size (`u32`, 12) |
//! | 12..24 | tile key x, y, z (`i32`) |
//! | 24..32 | number of records (`u64`) |
//! | 32..40 | checksum of the full tile it was made from |
//! | 40..48 | records near the edge of the tile, stored first; only while running |
//! | 48.. | records |

use crate::error::{Context, Error, Result};
use crate::geom::V3;
use crate::ingest::IngestOptions;
use crate::manifest::{hex, write, write_json, Manifest, Tile, WorkFolder};
use crate::merge::for_each_tile;
use crate::normal::{pack, unpack, Sums};
use crate::progress::{count, Progress};
use crate::rng::mix;
use crate::tile::{PointRecord, TileKey, TileReader, TILE_SIZE_M, TILE_UNITS, UNITS_PER_M};
use crate::tile_writer::MemoryPool;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering::Relaxed;

const MAGIC: &[u8; 8] = b"S2PTHIN1";
pub(crate) const RECORD_BYTES: usize = 12;
const HEADER_BYTES: usize = 48;
/// Edge of a cell in stored units, and in meters.
const CELL_UNITS: u32 = 100;
pub const CELL_M: f64 = CELL_UNITS as f64 / UNITS_PER_M;
/// Cells along the edge of a tile.
const CELLS: u32 = TILE_UNITS as u32 / CELL_UNITS;

/// Neighborhoods tried in turn, and the points each needs. The small one
/// follows pipes of 2 inches; the others are for sparse parts of a scan.
const TRIES: [(f64, usize); 3] = [(0.025, 8), (0.05, 8), (0.1, 5)];
/// Points this close to another tile are needed for its directions.
const RIM_UNITS: u16 = 1_000;

/// One point of the thinned copy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ThinRecord {
    /// Average of the points in the cell, as an offset in the tile in 0.1 mm.
    pub pos: [u16; 3],
    direction: [i16; 2],
    /// Distance of the surroundings from a plane in 0.1 mm, or `NO_NORMAL`.
    spread: u8,
    /// Highest bit: the side the scanner was on is known. Rest: number of
    /// points, up to 127.
    seen: u8,
}

const NO_NORMAL: u8 = 255;
const SIDE_KNOWN: u8 = 128;

impl ThinRecord {
    pub(crate) fn to_bytes(self) -> [u8; RECORD_BYTES] {
        let [x, y, z] = self.pos.map(u16::to_le_bytes);
        let [a, b] = self.direction.map(i16::to_le_bytes);
        [
            x[0],
            x[1],
            y[0],
            y[1],
            z[0],
            z[1],
            a[0],
            a[1],
            b[0],
            b[1],
            self.spread,
            self.seen,
        ]
    }

    fn from_bytes(b: &[u8; RECORD_BYTES]) -> Self {
        let u = |i: usize| u16::from_le_bytes([b[i], b[i + 1]]);
        Self {
            pos: [u(0), u(2), u(4)],
            direction: [u(6) as i16, u(8) as i16],
            spread: b[10],
            seen: b[11],
        }
    }

    /// Unit direction the surface faces, or `None` where the surroundings are
    /// too sparse or form a line. Points to the scanner if
    /// [`side_known`](Self::side_known), else to either side.
    pub fn normal(&self) -> Option<[f64; 3]> {
        (self.spread != NO_NORMAL).then(|| unpack(self.direction))
    }

    /// The same, or zero.
    pub(crate) fn way(&self) -> [f32; 3] {
        self.normal().map_or([0.0; 3], |n| n.map(|v| v as f32))
    }

    pub fn side_known(&self) -> bool {
        self.seen & SIDE_KNOWN != 0
    }

    /// How far the surroundings deviate from a plane, in meters.
    pub fn spread(&self) -> f64 {
        f64::from(self.spread) / UNITS_PER_M
    }

    /// Number of points averaged, at most 127.
    pub fn points(&self) -> u8 {
        self.seen & !SIDE_KNOWN
    }

    /// Offset inside the tile, in meters.
    pub(crate) fn offset(&self) -> [f64; 3] {
        self.pos.map(|v| f64::from(v) / UNITS_PER_M)
    }

    fn cell(&self) -> u32 {
        cell_of(self.pos)
    }

    fn near_edge(&self) -> bool {
        let far = TILE_UNITS as u16 - RIM_UNITS;
        self.pos.iter().any(|&v| v < RIM_UNITS || v >= far)
    }
}

#[inline]
fn cell_of(pos: [u16; 3]) -> u32 {
    let [x, y, z] = pos.map(|v| u32::from(v) / CELL_UNITS);
    (x * CELLS + y) * CELLS + z
}

/// Records of a tile in an upright box, and maybe some right around it. Heights
/// are not looked at. The box is relative to the corner of the tile.
pub(crate) fn within(
    records: &[ThinRecord],
    lo: V3,
    hi: V3,
) -> impl Iterator<Item = &ThinRecord> + '_ {
    let cell = |v: f64| (v / CELL_M).floor().clamp(-1.0, f64::from(CELLS)) as i64;
    let ([x0, y0], [x1, y1]) = ([lo[0], lo[1]].map(cell), [hi[0], hi[1]].map(cell));
    let column = |r: &ThinRecord| i64::from(r.cell() / CELLS);
    let all = i64::from(CELLS);
    // In the order they are stored, one strip along y after the other.
    (x0.max(0)..=x1.min(all - 1)).flat_map(move |x| {
        let (a, b) = (x * all + y0.max(0), x * all + y1.min(all - 1));
        let from = records.partition_point(|r| column(r) < a);
        let to = from + records[from..].partition_point(|r| column(r) <= b);
        &records[from..to]
    })
}

/// `thin/thin.json`: written when the thinned copy is complete.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ThinIndex {
    pub format_version: u32,
    pub cell_m: f64,
    pub tiles: Vec<ThinTile>,
}

const FORMAT_VERSION: u32 = 1;
const INDEX: &str = "thin.json";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ThinTile {
    pub key: TileKey,
    pub count: u64,
    /// Checksum of the full tile. It does not depend on the order of the
    /// points, so labeling leaves the thinned copy valid.
    #[serde(with = "hex")]
    pub source: u64,
}

impl ThinIndex {
    pub fn points(&self) -> u64 {
        self.tiles.iter().map(|t| t.count).sum()
    }

    /// The finished thinned copy of these tiles, if there is one.
    pub fn load(work: &WorkFolder, manifest: &Manifest) -> Option<Self> {
        let text = fs::read(work.thin_dir().join(INDEX)).ok()?;
        let index: Self = serde_json::from_slice(&text).ok()?;
        let same = |(a, b): (&ThinTile, &Tile)| a.key == b.key && a.source == b.checksum;
        let current = index.format_version == FORMAT_VERSION
            && index.cell_m == CELL_M
            && index.tiles.len() == manifest.tiles.len()
            && index.tiles.iter().zip(&manifest.tiles).all(same);
        current.then_some(index)
    }
}

pub fn thin_path(work: &WorkFolder, key: TileKey) -> PathBuf {
    let TileKey { x, y, z } = key;
    work.thin_dir().join(format!("t_{x}_{y}_{z}.s2pthin"))
}

/// Makes the thinned copy, unless it is there already.
pub fn thin(work: &Path, options: &IngestOptions, progress: &Progress) -> Result<ThinIndex> {
    let work = WorkFolder::existing(work)?;
    let manifest = work.load_complete()?;
    if let Some(index) = ThinIndex::load(&work, &manifest) {
        progress.note("The scan was prepared before");
        return Ok(index);
    }
    work.remove_thin()?;
    fs::create_dir_all(work.thin_dir()).context(|| "cannot create thin folder".into())?;

    let pool = MemoryPool::new(options.max_ram / 4 * 3);
    let threads = options.thread_pool()?;
    let tiles = &manifest.tiles;
    progress.note(format!(
        "Thinning {} points in {} parts of the scan",
        count(tiles.iter().map(|t| t.count).sum()),
        count(tiles.len() as u64)
    ));
    // Every tile is handled twice: averaging, then directions.
    progress.tiles_total.store(2 * tiles.len() as u64, Relaxed);

    let scanners: Vec<Option<[f64; 3]>> = manifest
        .scans
        .iter()
        .map(|s| {
            let at = s.pose?.translation;
            Some([0, 1, 2].map(|i| at[i] - manifest.origin_shift[i]))
        })
        .collect();
    let counts = threads.install(|| {
        for_each_tile(tiles.iter().collect(), progress, |tile| {
            progress.working_at(tile.key);
            average(&work, tile, &scanners, &pool)
        })
    })?;
    progress.note("Finding out which way each surface faces");
    let known: HashMap<TileKey, Head> = counts.into_iter().map(|h| (h.key, h)).collect();
    threads.install(|| {
        for_each_tile(tiles.iter().collect(), progress, |tile| {
            progress.working_at(tile.key);
            directions(&work, tile.key, &known, &pool)
        })
    })?;
    let index = ThinIndex {
        format_version: FORMAT_VERSION,
        cell_m: CELL_M,
        tiles: tiles
            .iter()
            .map(|t| ThinTile {
                key: t.key,
                count: known.get(&t.key).map_or(0, |h| h.count),
                source: t.checksum,
            })
            .collect(),
    };
    for tile in tiles {
        let path = averages_path(&work, tile.key);
        fs::remove_file(path).context(|| "cannot tidy thin folder".into())?;
    }
    write_json(&work.thin_dir().join(INDEX), &index)?;
    Ok(index)
}

#[derive(Clone, Copy, Debug)]
struct Head {
    key: TileKey,
    count: u64,
    source: u64,
    rim: u64,
}

impl Head {
    fn to_bytes(self) -> [u8; HEADER_BYTES] {
        let mut b = [0u8; HEADER_BYTES];
        b[..8].copy_from_slice(MAGIC);
        b[8..12].copy_from_slice(&(RECORD_BYTES as u32).to_le_bytes());
        b[12..16].copy_from_slice(&self.key.x.to_le_bytes());
        b[16..20].copy_from_slice(&self.key.y.to_le_bytes());
        b[20..24].copy_from_slice(&self.key.z.to_le_bytes());
        b[24..32].copy_from_slice(&self.count.to_le_bytes());
        b[32..40].copy_from_slice(&self.source.to_le_bytes());
        b[40..48].copy_from_slice(&self.rim.to_le_bytes());
        b
    }

    fn from_bytes(b: &[u8; HEADER_BYTES]) -> Option<Self> {
        let u32_at = |i: usize| u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
        let u64_at = |i: usize| u64::from(u32_at(i)) | (u64::from(u32_at(i + 4)) << 32);
        let ours = &b[..8] == MAGIC && u32_at(8) == RECORD_BYTES as u32;
        ours.then(|| Self {
            key: TileKey {
                x: u32_at(12) as i32,
                y: u32_at(16) as i32,
                z: u32_at(20) as i32,
            },
            count: u64_at(24),
            source: u64_at(32),
            rim: u64_at(40),
        })
    }
}

fn averages_path(work: &WorkFolder, key: TileKey) -> PathBuf {
    thin_path(work, key).with_extension("tmp")
}

fn write_records(path: &Path, head: Head, parts: [&[ThinRecord]; 2]) -> Result<()> {
    const WHAT: &str = "cannot write thinned tile";
    let file = File::create(path).context(|| WHAT.into())?;
    let mut out = BufWriter::with_capacity(1 << 18, file);
    write(&mut out, &head.to_bytes(), WHAT)?;
    for r in parts.into_iter().flatten() {
        write(&mut out, &r.to_bytes(), WHAT)?;
    }
    out.flush().context(|| WHAT.into())
}

/// Reads a thinned tile, or only the records near its edges.
fn read_records(path: &Path, key: TileKey, only_rim: bool) -> Result<Vec<ThinRecord>> {
    let bytes = read_bytes(path, key, only_rim)?;
    let records = bytes.as_chunks::<RECORD_BYTES>().0;
    Ok(records.iter().map(ThinRecord::from_bytes).collect())
}

/// The same as it is stored, 12 bytes for each record.
fn read_bytes(path: &Path, key: TileKey, only_rim: bool) -> Result<Vec<u8>> {
    let what = || "cannot read thinned tile".to_string();
    let damaged =
        || Error::Corrupt("a thinned tile is not complete; delete the thin folder".into());
    let mut file = File::open(path).context(what)?;
    let size = file.metadata().context(what)?.len();
    let mut head = [0u8; HEADER_BYTES];
    file.read_exact(&mut head).context(what)?;
    let head = Head::from_bytes(&head).ok_or_else(damaged)?;
    let bytes = head.count.checked_mul(RECORD_BYTES as u64);
    if head.key != key
        || head.rim > head.count
        || bytes.and_then(|b| b.checked_add(HEADER_BYTES as u64)) != Some(size)
    {
        return Err(damaged());
    }
    let n = if only_rim { head.rim } else { head.count };
    let mut bytes = vec![0u8; n as usize * RECORD_BYTES];
    file.read_exact(&mut bytes).context(what)?;
    Ok(bytes)
}

/// All points of a finished thinned tile, ordered by position.
pub fn read_thin(work: &WorkFolder, tile: &ThinTile) -> Result<Vec<ThinRecord>> {
    read_records(&thin_path(work, tile.key), tile.key, false)
}

/// A finished thinned tile as it is stored.
pub(crate) fn read_thin_bytes(work: &WorkFolder, tile: &ThinTile) -> Result<Vec<u8>> {
    read_bytes(&thin_path(work, tile.key), tile.key, false)
}

/// Sums over the points of one cell.
#[derive(Clone, Copy, Default)]
struct Cell {
    /// Cell number + 1; 0 marks a free slot.
    tag: u32,
    count: u32,
    /// Sum of offsets inside the cell. Whole numbers, so the result does not
    /// depend on the order of the points.
    pos: [u32; 3],
    /// Sum of directions to the scanner.
    view: [i32; 3],
}

/// Length of a direction to the scanner in `Cell::view`.
const VIEW_LENGTH: f32 = 127.0;
/// More points do not change the average, and the sums could overflow.
const MAX_PER_CELL: u32 = 1 << 24;

/// The cells of a tile, or of a slice of it, by cell number.
struct Cells {
    slots: Vec<Cell>,
    used: usize,
}

impl Cells {
    const FIRST: usize = 1 << 14;
    /// 200 square meters of surface in one 4 m cube is already a lot. Beyond
    /// that a tile is handled in slices.
    const MOST: usize = 1 << 22;
    const MOST_USED: usize = Self::MOST / 2;
    /// While growing, the old and the new slots exist together.
    const MOST_BYTES: u64 = (Self::MOST + Self::MOST / 2) as u64 * size_of::<Cell>() as u64;

    fn new() -> Self {
        Self {
            slots: vec![Cell::default(); Self::FIRST],
            used: 0,
        }
    }

    /// Memory needed at most for a number of points.
    fn bytes_for(points: u64) -> u64 {
        let slots = (points * 4).max(Self::FIRST as u64).saturating_mul(2);
        (slots * size_of::<Cell>() as u64).min(Self::MOST_BYTES)
    }

    /// `None` if there is no room left for another cell.
    #[inline]
    fn get(&mut self, cell: u32) -> Option<&mut Cell> {
        if self.used * 2 >= self.slots.len() {
            if self.used >= Self::MOST_USED {
                return None;
            }
            self.grow();
        }
        let tag = cell + 1;
        let at = Self::find(&self.slots, tag);
        let slot = &mut self.slots[at];
        if slot.tag == 0 {
            slot.tag = tag;
            self.used += 1;
        }
        Some(slot)
    }

    #[inline]
    fn find(slots: &[Cell], tag: u32) -> usize {
        let mask = slots.len() - 1;
        let mut at = mix(u64::from(tag)) as usize & mask;
        while slots[at].tag != 0 && slots[at].tag != tag {
            at = (at + 1) & mask;
        }
        at
    }

    fn grow(&mut self) {
        let mut slots = vec![Cell::default(); self.slots.len() * 2];
        for c in self.slots.iter().filter(|c| c.tag != 0) {
            let at = Self::find(&slots, c.tag);
            slots[at] = *c;
        }
        self.slots = slots;
    }

    /// Appends the averages, ordered by cell.
    fn finish(self, out: &mut Vec<ThinRecord>) {
        let first = out.len();
        for c in self.slots.iter().filter(|c| c.tag != 0) {
            let cell = c.tag - 1;
            let low = [cell / CELLS / CELLS, cell / CELLS % CELLS, cell % CELLS];
            let mean = |i: usize| (low[i] * CELL_UNITS + (c.pos[i] + c.count / 2) / c.count) as u16;
            let side = c.view != [0; 3];
            out.push(ThinRecord {
                pos: [mean(0), mean(1), mean(2)],
                direction: pack(c.view.map(f64::from)),
                spread: NO_NORMAL,
                seen: c.count.min(127) as u8 | if side { SIDE_KNOWN } else { 0 },
            });
        }
        out[first..].sort_unstable_by_key(ThinRecord::cell);
    }
}

/// First pass: averages the points of each cell.
fn average(
    work: &WorkFolder,
    tile: &Tile,
    scanners: &[Option<[f64; 3]>],
    pool: &MemoryPool,
) -> Result<Head> {
    let corner = tile.key.corner();
    let scanners: Vec<Option<[f32; 3]>> = scanners
        .iter()
        .map(|s| s.map(|s| [0, 1, 2].map(|i| ((s[i] - corner[i]) * UNITS_PER_M) as f32)))
        .collect();
    let path = work.tile_path(tile.key);
    let _reserved = pool.take(Cells::bytes_for(tile.count));

    let mut slices = 1;
    let mut records = Vec::new();
    while !average_in_slices(&path, tile, &scanners, slices, &mut records)? {
        slices *= 2;
    }
    let (rim, inner): (Vec<_>, Vec<_>) = records.into_iter().partition(ThinRecord::near_edge);
    let head = Head {
        key: tile.key,
        count: (rim.len() + inner.len()) as u64,
        source: tile.checksum,
        rim: rim.len() as u64,
    };
    write_records(&averages_path(work, tile.key), head, [&rim, &inner])?;
    Ok(head)
}

/// Returns false if a slice had too many cells.
fn average_in_slices(
    path: &Path,
    tile: &Tile,
    scanners: &[Option<[f32; 3]>],
    slices: u32,
    out: &mut Vec<ThinRecord>,
) -> Result<bool> {
    out.clear();
    for slice in 0..slices.min(CELLS) {
        let edge = |s: u32| (s * CELLS).div_ceil(slices.min(CELLS)) * CELL_UNITS;
        let range = edge(slice)..edge(slice + 1);
        let mut cells = Cells::new();
        let mut reader = TileReader::open(path)?;
        if (reader.header.count, reader.header.checksum) != (tile.count, tile.checksum) {
            return Err(Error::Corrupt(format!(
                "tile {} does not match the manifest",
                tile.key.file_name()
            )));
        }
        while let Some(chunk) = reader.next_chunk()? {
            for r in chunk {
                let r = PointRecord::from_bytes(r);
                if slices > 1 && !range.contains(&u32::from(r.pos[0])) {
                    continue;
                }
                let Some(c) = cells.get(cell_of(r.pos)) else {
                    return Ok(false);
                };
                if c.count >= MAX_PER_CELL {
                    continue;
                }
                c.count += 1;
                for (sum, v) in c.pos.iter_mut().zip(r.pos) {
                    *sum += u32::from(v) % CELL_UNITS;
                }
                if let Some(Some(s)) = scanners.get(usize::from(r.scan)) {
                    let d = [0, 1, 2].map(|i| s[i] - f32::from(r.pos[i]));
                    let length = (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt();
                    if length > 1.0 {
                        for (sum, v) in c.view.iter_mut().zip(d) {
                            *sum += (v / length * VIEW_LENGTH).round() as i32;
                        }
                    }
                }
            }
        }
        cells.finish(out);
    }
    Ok(true)
}

/// Points sorted into cubes, to find those around a place quickly.
struct Grid {
    /// Start of each cube in `points`, and the end of the last one.
    starts: Vec<u32>,
    points: Vec<[f32; 3]>,
}

const CUBE_M: f64 = TRIES[0].0;
const RIM_M: f64 = RIM_UNITS as f64 / UNITS_PER_M;
/// Cubes along the edge of a tile and its surroundings.
const CUBES: usize = ((TILE_SIZE_M + 2.0 * RIM_M) / CUBE_M + 0.5) as usize;
const GRID_BYTES: u64 = (CUBES * CUBES * CUBES * 4) as u64;

fn cube(v: f64) -> usize {
    (((v + RIM_M) / CUBE_M) as usize).min(CUBES - 1)
}

impl Grid {
    fn new(points: &[[f32; 3]]) -> Self {
        let place = |p: &[f32; 3]| {
            let [x, y, z] = p.map(|v| cube(f64::from(v)));
            (x * CUBES + y) * CUBES + z
        };
        let mut starts = vec![0u32; CUBES * CUBES * CUBES + 1];
        for p in points {
            starts[place(p) + 1] += 1;
        }
        let mut sum = 0;
        for s in &mut starts {
            sum += *s;
            *s = sum;
        }
        let mut next = starts.clone();
        let mut sorted = vec![[0f32; 3]; points.len()];
        for p in points {
            let at = &mut next[place(p)];
            sorted[*at as usize] = *p;
            *at += 1;
        }
        Self {
            starts,
            points: sorted,
        }
    }

    /// Calls `each` with the offset of every point within `radius` of `p`.
    fn around(&self, p: [f64; 3], radius: f64, mut each: impl FnMut([f64; 3])) {
        let lo = p.map(|v| cube((v - radius).max(-RIM_M)));
        let hi = p.map(|v| cube(v + radius));
        for x in lo[0]..=hi[0] {
            for y in lo[1]..=hi[1] {
                let row = (x * CUBES + y) * CUBES;
                let first = self.starts[row + lo[2]] as usize;
                let end = self.starts[row + hi[2] + 1] as usize;
                for q in &self.points[first..end] {
                    let d = [0, 1, 2].map(|i| f64::from(q[i]) - p[i]);
                    if d[0] * d[0] + d[1] * d[1] + d[2] * d[2] <= radius * radius {
                        each(d);
                    }
                }
            }
        }
    }
}

/// Second pass: finds the direction of the surface around each point.
fn directions(
    work: &WorkFolder,
    key: TileKey,
    known: &HashMap<TileKey, Head>,
    pool: &MemoryPool,
) -> Result<()> {
    let near: Vec<&Head> = neighbors(key).filter_map(|k| known.get(&k)).collect();
    let own = known.get(&key).map_or(0, |h| h.count);
    let total = own + near.iter().map(|h| h.rim).sum::<u64>();
    let per_point = 2 * size_of::<ThinRecord>() + 2 * size_of::<[f32; 3]>();
    let _reserved = pool.take(2 * GRID_BYTES + total * per_point as u64);

    let mut records = read_records(&averages_path(work, key), key, false)?;
    records.sort_unstable_by_key(ThinRecord::cell);
    let mut points: Vec<[f32; 3]> = Vec::with_capacity(total as usize);
    points.extend(records.iter().map(|r| r.offset().map(|v| v as f32)));
    for head in near {
        let step = [head.key.x - key.x, head.key.y - key.y, head.key.z - key.z]
            .map(|v| f64::from(v) * TILE_SIZE_M);
        let inside = |p: &[f64; 3]| {
            p.iter()
                .all(|&v| (-RIM_M..TILE_SIZE_M + RIM_M).contains(&v))
        };
        let rim = read_records(&averages_path(work, head.key), head.key, true)?;
        let moved = rim.iter().map(|r| {
            let p = r.offset();
            [0, 1, 2].map(|i| p[i] + step[i])
        });
        points.extend(moved.filter(inside).map(|p| p.map(|v| v as f32)));
    }
    let grid = Grid::new(&points);
    drop(points);

    for r in &mut records {
        let p = r.offset();
        let mut plane = None;
        for (radius, enough) in TRIES {
            let mut sums = Sums::default();
            let mut n = 0;
            grid.around(p, radius, |d| {
                sums.add(d);
                n += 1;
            });
            if n >= enough {
                plane = sums.plane();
                break;
            }
        }
        let Some(plane) = plane else {
            continue;
        };
        let view = unpack(r.direction);
        let toward: f64 = (0..3).map(|i| view[i] * plane.normal[i]).sum();
        let sign = if r.side_known() && toward < 0.0 {
            -1.0
        } else {
            1.0
        };
        r.direction = pack(plane.normal.map(|v| v * sign));
        r.spread = (plane.spread * UNITS_PER_M).min(254.0) as u8;
    }
    let head = Head {
        key,
        count: records.len() as u64,
        source: known.get(&key).map_or(0, |h| h.source),
        rim: 0,
    };
    write_records(&thin_path(work, key), head, [&records, &[]])
}

fn neighbors(key: TileKey) -> impl Iterator<Item = TileKey> {
    (0..27).filter(|&i| i != 13).map(move |i| TileKey {
        x: key.x + i / 9 - 1,
        y: key.y + i / 3 % 3 - 1,
        z: key.z + i % 3 - 1,
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::rng::Rng;

    #[test]
    fn records_survive_a_round_trip() {
        let r = ThinRecord {
            pos: [0, 39_999, 12_345],
            direction: [-32_767, 5],
            spread: 17,
            seen: SIDE_KNOWN | 100,
        };
        let back = ThinRecord::from_bytes(&r.to_bytes());
        assert_eq!(back, r);
        assert!(back.side_known() && back.points() == 100);
        assert!((back.spread() - 0.0017).abs() < 1e-12);
    }

    #[test]
    fn the_grid_finds_exactly_the_points_in_reach() {
        let mut rng = Rng::new(9);
        let points: Vec<[f32; 3]> = (0..20_000)
            .map(|_| [0; 3].map(|_| (rng.unit() * 4.19 - 0.095) as f32))
            .collect();
        let grid = Grid::new(&points);
        for _ in 0..200 {
            let p = [0; 3].map(|_| rng.unit() * 4.0);
            for radius in [0.025, 0.1] {
                let mut found = 0;
                grid.around(p, radius, |_| found += 1);
                let near = |q: &&[f32; 3]| {
                    (0..3)
                        .map(|i| (f64::from(q[i]) - p[i]).powi(2))
                        .sum::<f64>()
                        <= radius * radius
                };
                assert_eq!(found, points.iter().filter(near).count());
            }
        }
    }

    #[test]
    fn a_crowded_table_refuses_instead_of_growing() {
        let mut cells = Cells::new();
        let mut refused = false;
        for i in 0..Cells::MOST as u32 {
            match cells.get(i) {
                Some(c) => c.count += 1,
                None => {
                    refused = true;
                    break;
                }
            }
        }
        assert!(refused && cells.used == Cells::MOST_USED);
        assert!(cells.slots.len() <= Cells::MOST);
        let mut out = Vec::new();
        cells.finish(&mut out);
        assert_eq!(out.len(), Cells::MOST_USED);
        assert!(out.is_sorted_by_key(ThinRecord::cell));
    }

    #[test]
    fn a_tile_has_26_neighbors() {
        let key = TileKey { x: 5, y: -1, z: 0 };
        let all: std::collections::HashSet<_> = neighbors(key).collect();
        assert_eq!(all.len(), 26);
        assert!(!all.contains(&key));
    }
}
