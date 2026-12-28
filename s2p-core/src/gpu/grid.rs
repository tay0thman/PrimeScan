//! Hands thinned tiles to the graphics card and sorts their points into cells.

use super::{rows, Card};
use crate::error::Result;
use crate::fit::Cache;
use crate::thin::RECORD_BYTES;
use crate::tile::{TileKey, TILE_SIZE_M, UNITS_PER_M};
use bytemuck::{Pod, Zeroable};
use rayon::prelude::*;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

/// Memory for thinned tiles, which are needed by all of their neighbors.
const POOL_BYTES: u64 = 512 << 20;
/// Most cells in a batch.
const MOST_CELLS: u32 = 100 << 20;
/// How many numbers one thread adds up, as in the shader.
const FAN: u32 = 1024;
/// Most points in a batch, and how many are expected to fit in there.
const SPACE: u32 = 24 << 20;
const AIM: u64 = 15 << 20;
/// Records handled by one group.
const PART: u32 = 2048;

/// Where points come from: 12 bytes each, as in a thinned tile.
pub(crate) trait Source: Sync {
    fn count(&self, key: TileKey) -> u64;
    fn bytes(&self, key: TileKey) -> Result<Option<Vec<u8>>>;
}

impl Source for Cache<'_> {
    fn count(&self, key: TileKey) -> u64 {
        self.records(key)
    }

    fn bytes(&self, key: TileKey) -> Result<Option<Vec<u8>>> {
        self.stored(key)
    }
}

/// What a block looks like: a tile with some space around it.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Form {
    pub margin: f64,
    pub cell: f64,
    /// Points on rougher surfaces than this get no direction.
    pub rough: f64,
    /// Whether points are in the same order in every run.
    pub ordered: bool,
}

impl Form {
    /// Cells along the edge.
    pub fn n(&self) -> u32 {
        ((TILE_SIZE_M + 2.0 * self.margin) / self.cell - 1e-6).ceil() as u32
    }

    pub fn cells(&self) -> u32 {
        self.n().pow(3)
    }
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Job {
    blocks: u32,
    n: u32,
    cells: u32,
    space: u32,
    margin: i32,
    tile: i32,
    cell: i32,
    rough: u32,
}

/// Sorted points of the last batch, on the card.
pub(crate) struct Grid<'a> {
    card: &'a Card,
    pub form: Form,
    /// First point of each cell, for one block after the other.
    pub first: wgpu::Buffer,
    pub points: wgpu::Buffer,
    next: wgpu::Buffer,
    sums: wgpu::Buffer,
    job: wgpu::Buffer,
    pool: wgpu::Buffer,
    /// Where tiles are in the pool: first record and their number.
    kept: HashMap<TileKey, (u32, u32)>,
    cursor: u32,
    kernels: Arc<[wgpu::ComputePipeline]>,
    /// Points there is space for, and records in the pool.
    space: u32,
    pooled: u32,
}

/// Steps of sorting, and what each uses.
const STEPS: [(&str, &[u32]); 8] = [
    ("count", &[0, 1, 2, 3]),
    ("add_cells", &[0, 3, 6]),
    ("add_sums", &[0, 6]),
    ("start_sums", &[0, 6]),
    ("share_sums", &[0, 6]),
    ("share_cells", &[0, 3, 4, 6]),
    ("hand_out", &[0, 1, 2, 4, 5]),
    ("in_order", &[0, 3, 5]),
];

impl<'a> Grid<'a> {
    /// For blocks around these tiles.
    pub fn new(card: &'a Card, form: Form, keys: &[TileKey], from: &impl Source) -> Self {
        let kernels = card.steps(
            "grid",
            concat!(include_str!("grid.wgsl"), include_str!("sums.wgsl")),
            STEPS.iter().map(|s| s.0),
        );
        // Not more than there is.
        let blocks = keys.len().min((MOST_CELLS / form.cells()) as usize) as u64;
        let near: HashSet<TileKey> = keys.iter().flat_map(|k| around(*k)).map(|n| n.0).collect();
        let records: u64 = near.iter().map(|k| from.count(*k)).sum();
        let pooled = records.clamp(1, POOL_BYTES / RECORD_BYTES as u64) as u32;
        let space = (8 * records).clamp(1, u64::from(SPACE)) as u32;
        let copied = wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::COPY_SRC;
        let cells = blocks.max(1) * u64::from(form.cells()) * 4;
        Self {
            card,
            form,
            first: card.storage("first", cells + 4, copied),
            points: card.storage("points", u64::from(space) * 16, copied),
            next: card.storage("next", cells + 4, copied),
            sums: card.storage("sums", sum_bytes(cells / 4), copied),
            job: card.uniform("job", size_of::<Job>() as u64),
            pool: card.storage("pool", u64::from(pooled) * RECORD_BYTES as u64, copied),
            kept: HashMap::new(),
            cursor: 0,
            kernels,
            space,
            pooled,
        }
    }

    /// Points there is space for in a batch.
    pub fn space(&self) -> u32 {
        self.space
    }

    /// Splits tiles into batches that fit into the memory.
    pub fn batches(&self, keys: &[TileKey], from: &impl Source) -> Vec<Vec<TileKey>> {
        let most = (MOST_CELLS / self.form.cells()).clamp(1, 256) as usize;
        let edge = self.form.margin / TILE_SIZE_M;
        let expected = |key: &TileKey| {
            let near = around(*key).map(|(k, step)| {
                let share = step.iter().filter(|s| **s != 0).map(|_| edge);
                from.count(k) as f64 * share.product::<f64>()
            });
            near.sum::<f64>() as u64
        };
        let mut out: Vec<Vec<TileKey>> = vec![];
        let mut sum = 0;
        for key in keys {
            let own = expected(key);
            match out.last_mut() {
                Some(last) if last.len() < most && sum + own < AIM => {
                    last.push(*key);
                    sum += own;
                }
                _ => {
                    out.push(vec![*key]);
                    sum = own;
                }
            }
        }
        out
    }

    /// Reads the tiles a batch needs, unless they are on the card already.
    fn load(&mut self, keys: &[TileKey], from: &impl Source) -> Result<()> {
        let needed: HashSet<TileKey> = keys
            .iter()
            .flat_map(|k| around(*k).map(|n| n.0))
            .filter(|k| from.count(*k) > 0)
            .collect();
        let missing = |s: &Self| {
            let list = needed.iter().filter(|k| !s.kept.contains_key(k));
            let mut list: Vec<TileKey> = list.copied().collect();
            list.sort_unstable();
            list
        };
        let space = self.pooled;
        let list = missing(self);
        let new: u64 = list.iter().map(|k| from.count(*k)).sum();
        // Those that lie in the way are written over. If any of them is needed,
        // start again with an empty pool.
        let end = u64::from(self.cursor) + new;
        let clash = |s: &Self| {
            let (a, b) = if end <= u64::from(space) {
                (u64::from(s.cursor), end)
            } else {
                (0, new)
            };
            let in_way =
                |at: &(u32, u32)| u64::from(at.0) < b && u64::from(at.0) + u64::from(at.1) > a;
            s.kept
                .iter()
                .any(|(k, at)| needed.contains(k) && in_way(at))
        };
        let list = if clash(self) {
            self.kept.clear();
            self.cursor = 0;
            missing(self)
        } else {
            if end > u64::from(space) {
                self.cursor = 0;
            }
            list
        };
        let tiles: Vec<Option<Vec<u8>>> = list
            .par_iter()
            .map(|k| from.bytes(*k))
            .collect::<Result<_>>()?;
        for (key, bytes) in list.iter().zip(tiles) {
            let bytes = bytes.unwrap_or_default();
            let n = (bytes.len() / RECORD_BYTES) as u32;
            if u64::from(self.cursor) + u64::from(n) > u64::from(space) {
                return Err(crate::error::Error::Input(
                    "too many points in one place for the graphics card".into(),
                ));
            }
            let (a, b) = (self.cursor, self.cursor + n);
            self.kept.retain(|_, at| at.0 >= b || at.0 + at.1 <= a);
            if n > 0 {
                let offset = u64::from(a) * RECORD_BYTES as u64;
                self.card.queue.write_buffer(&self.pool, offset, &bytes);
            }
            self.kept.insert(*key, (a, n));
            self.cursor = b;
        }
        Ok(())
    }

    /// The first point of each block, and the end of the last one. Waits for
    /// the sorting.
    pub fn begins(&self, blocks: usize) -> Result<Vec<u32>> {
        let cells = u64::from(self.form.cells()) * 4;
        let bytes = (blocks as u64 + 1) * 4;
        let read = self.card.results("begins", bytes);
        let mut encoder = self.card.device.create_command_encoder(&Default::default());
        for k in 0..=blocks as u64 {
            encoder.copy_buffer_to_buffer(&self.first, k * cells, &read, k * 4, 4);
        }
        self.card.queue.submit([encoder.finish()]);
        let list: Vec<u32> = bytemuck::pod_collect_to_vec(&self.card.read(&read, bytes)?);
        Ok(list.into_iter().map(|v| v.min(self.space)).collect())
    }

    /// Starts to sort the points of these blocks.
    pub fn sort(&mut self, keys: &[TileKey], from: &impl Source) -> Result<()> {
        self.load(keys, from)?;
        let mut parts: Vec<[u32; 4]> = vec![];
        for (block, key) in keys.iter().enumerate() {
            for (k, step) in around(*key) {
                let Some(&(first, count)) = self.kept.get(&k) else {
                    continue;
                };
                let [x, y, z] = step.map(|s| (s + 1) as u32);
                let place = x | y << 2 | z << 4;
                for at in (0..count).step_by(PART as usize) {
                    parts.push([first + at, PART.min(count - at), block as u32, place]);
                }
            }
        }
        if parts.is_empty() {
            parts.push([0; 4]);
        }
        let form = &self.form;
        let cells = keys.len() as u32 * form.cells();
        let units = |m: f64| (m * UNITS_PER_M).round() as i32;
        let job = Job {
            blocks: keys.len() as u32,
            n: form.n(),
            cells: form.cells(),
            space: self.space,
            margin: units(form.margin),
            tile: units(TILE_SIZE_M),
            cell: units(form.cell),
            rough: units(form.rough) as u32,
        };
        let Card { device, queue, .. } = self.card;
        queue.write_buffer(&self.job, 0, bytemuck::bytes_of(&job));
        let list = self.card.storage(
            "parts",
            size_of_val(&parts[..]) as u64,
            wgpu::BufferUsages::COPY_DST,
        );
        queue.write_buffer(&list, 0, bytemuck::cast_slice(&parts));
        let all = [
            &self.job,
            &self.pool,
            &list,
            &self.first,
            &self.next,
            &self.points,
            &self.sums,
        ];
        let sums = sum_groups(cells);
        let groups = [
            rows(parts.len() as u32),
            sums[0],
            sums[1],
            sums[2],
            sums[3],
            sums[4],
            rows(parts.len() as u32),
            rows(if form.ordered { cells.div_ceil(64) } else { 0 }),
        ];
        let mut encoder = device.create_command_encoder(&Default::default());
        encoder.clear_buffer(&self.first, 0, Some((u64::from(cells) + 1) * 4));
        {
            let mut pass = encoder.begin_compute_pass(&Default::default());
            for ((kernel, (_, uses)), [x, y]) in self.kernels.iter().zip(STEPS).zip(groups) {
                let buffers: Vec<(u32, &wgpu::Buffer)> =
                    uses.iter().map(|&i| (i, all[i as usize])).collect();
                pass.set_pipeline(kernel);
                pass.set_bind_group(0, &self.card.bind(kernel, 0, &buffers), &[]);
                pass.dispatch_workgroups(x, y, 1);
            }
        }
        queue.submit([encoder.finish()]);
        Ok(())
    }
}

/// Groups to start for the steps in `sums.wgsl`.
pub(crate) fn sum_groups(cells: u32) -> [[u32; 2]; 5] {
    let small = (cells + 1).div_ceil(FAN);
    let [a, b] = [small.div_ceil(64), small.div_ceil(FAN).div_ceil(64)];
    [[a, 1], [b, 1], [1, 1], [b, 1], [a, 1]]
}

/// Memory that those steps need on the way.
pub(crate) fn sum_bytes(cells: u64) -> u64 {
    cells * 4 / u64::from(FAN) * 2 + 64
}

/// A tile and its neighbors, with the steps to them.
fn around(key: TileKey) -> impl Iterator<Item = (TileKey, [i32; 3])> {
    (0..27).map(move |i| {
        let step = [i / 9 - 1, i / 3 % 3 - 1, i % 3 - 1];
        let next = TileKey {
            x: key.x + step[0],
            y: key.y + step[1],
            z: key.z + step[2],
        };
        (next, step)
    })
}
