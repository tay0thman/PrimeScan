//! The search for the sides of boxes on the graphics card, see `flats.wgsl`.

use super::grid::{sum_bytes, sum_groups, Form, Grid};
use super::{rows, Card};
use crate::boxes::{left_of, Stretch, SLICE};
use crate::error::{Error, Result};
use crate::fit::Cache;
use crate::geom::{dot, V3};
use crate::progress::Progress;
use crate::tile::{TileKey, TILE_SIZE_M};
use bytemuck::{Pod, Zeroable};
use rayon::prelude::*;

/// Places across on all cuts of a pass, cells, and stretches.
const ENTRIES: u32 = 48 << 20;
const MOST_CELLS: u32 = 32 << 20;
const ROWS: u32 = 1 << 20;
/// Points handled by one group.
const PART: u32 = 4096;
/// As in the shader.
const DEGREES: usize = 90;
const STEP: f64 = 0.02;
const HIGH: u32 = 320;
const LOWEST: i32 = -60;

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Job {
    blocks: u32,
    cells: u32,
    space: u32,
    total: u32,
    slices: u32,
    entries: u32,
    most: u32,
    level: f32,
    upright: f32,
    aside: f32,
    above: f32,
    thick: f32,
    main: [f32; 2],
    pad: [u32; 2],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Cut {
    axis: [f32; 2],
    before: f32,
    step: i32,
    block: u32,
    cell: u32,
    slice: u32,
    slices: u32,
    wide: u32,
    pad: [u32; 3],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Row {
    slice: u32,
    root: u32,
    from: u32,
    to: u32,
    off: f32,
    ends: [f32; 2],
    pad: u32,
}

/// Steps of the search, and what each uses.
const STEPS: [(&str, &[u32]); 10] = [
    ("look_around", &[0, 1, 2, 12]),
    ("count", &[0, 2, 3, 4, 5]),
    ("add_cells", &[0, 5, 7]),
    ("add_sums", &[0, 7]),
    ("start_sums", &[0, 7]),
    ("share_sums", &[0, 7]),
    ("share_cells", &[0, 5, 6, 7]),
    ("hand_out", &[0, 2, 3, 4, 6, 8, 11]),
    ("find_nodes", &[0, 5, 6, 8, 9]),
    ("find_flats", &[0, 3, 5, 6, 8, 9, 10, 11]),
];

/// Which surfaces matter, and how far around a tile.
pub(crate) struct Surfaces {
    /// Least vertical part of the direction of a level surface.
    pub level: f64,
    /// Largest one of an upright surface.
    pub upright: f64,
    pub rough: f64,
    pub aside: f64,
    pub above: f64,
}

/// One slice of a tile.
pub(crate) struct Slice {
    pub key: TileKey,
    /// Direction the slice is square to, and which one it is.
    pub axis: V3,
    pub number: i64,
    pub level: Vec<Stretch>,
    pub upright: Vec<Stretch>,
}

/// A cut that has no place in a pass yet.
struct Open {
    block: usize,
    axis: V3,
    first: i64,
    slices: u32,
    step: i32,
    wide: u32,
    /// Most points it can have.
    points: u64,
}

/// Slices with flat stretches of both kinds, in all tiles. `directions` says
/// how the ducts of a tile may go, from the number of upright points for each
/// degree away from `main`.
pub(crate) fn flats(
    card: &Card,
    cache: &Cache,
    keys: &[TileKey],
    sides: &Surfaces,
    main: V3,
    directions: impl Fn(&[u32; DEGREES]) -> Vec<f64>,
    progress: &Progress,
) -> Result<Vec<Slice>> {
    let form = Form {
        margin: sides.aside.max(sides.above),
        cell: 0.5,
        rough: sides.rough,
        ordered: false,
    };
    let _alone = card.alone();
    let mut grid = Grid::new(card, form, keys, cache);
    let kernels = card.steps(
        "flats",
        concat!(include_str!("flats.wgsl"), include_str!("sums.wgsl")),
        STEPS.iter().map(|s| s.0),
    );
    let batches = grid.batches(keys, cache);
    let copied = wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::COPY_SRC;
    let store = |name: &str, bytes: u64| card.storage(name, bytes, copied);
    let job = card.uniform("job", size_of::<Job>() as u64);
    let cells = u64::from(MOST_CELLS);
    let first = store("first", cells * 4 + 4);
    let next = store("next", cells * 4 + 4);
    let sums = store("sums", sum_bytes(cells));
    let offs = store("offs", u64::from(ENTRIES) * 4);
    let joined = store("joined", u64::from(ENTRIES) * 4);
    let row_bytes = size_of::<Row>() as u64;
    let found = store("rows", u64::from(ROWS) * row_bytes);
    let counts = store("counts", 16);
    let turn_bytes = (DEGREES as u64 + 2) * 4;
    let most = batches.iter().map(Vec::len).max().unwrap_or(1) as u64;
    let turns = store("turns", most * turn_bytes);
    let turns_read = card.results("turns", most * turn_bytes);
    let counts_read = card.results("counts", 16);
    let rows_read = card.results("rows", u64::from(ROWS) * row_bytes);

    let mut out = vec![];
    for batch in batches {
        if progress.stopping() {
            return Err(Error::Stopped);
        }
        progress.working_at(batch[0]);
        grid.sort(&batch, cache)?;
        let run = |cuts: &[Cut], walks: &[[u32; 4]], total: u32, slices: u32| -> Result<()> {
            let value = Job {
                blocks: batch.len() as u32,
                cells: form.cells(),
                space: grid.space(),
                total,
                slices,
                entries: ENTRIES,
                most: ROWS,
                level: sides.level as f32,
                upright: sides.upright as f32,
                aside: sides.aside as f32,
                above: sides.above as f32,
                thick: SLICE as f32,
                main: [main[0] as f32, main[1] as f32],
                pad: [0; 2],
            };
            card.queue.write_buffer(&job, 0, bytemuck::bytes_of(&value));
            let list = store("cuts", size_of_val(cuts) as u64);
            card.queue
                .write_buffer(&list, 0, bytemuck::cast_slice(cuts));
            let parts = store("walks", size_of_val(walks) as u64);
            card.queue
                .write_buffer(&parts, 0, bytemuck::cast_slice(walks));
            let all = [
                &job,
                &grid.first,
                &grid.points,
                &list,
                &parts,
                &first,
                &next,
                &sums,
                &offs,
                &joined,
                &found,
                &counts,
                &turns,
            ];
            let [a, b, c, d, e] = sum_groups(total);
            let walk = rows(walks.len() as u32);
            let groups = [
                rows(grid.space().div_ceil(64)),
                walk,
                a,
                b,
                c,
                d,
                e,
                walk,
                rows(total.div_ceil(64)),
                rows((2 * slices).div_ceil(16)),
            ];
            let steps = if cuts.is_empty() {
                0..1
            } else {
                1..STEPS.len()
            };
            let mut encoder = card.device.create_command_encoder(&Default::default());
            if cuts.is_empty() {
                encoder.clear_buffer(&turns, 0, None);
            } else {
                encoder.clear_buffer(&first, 0, Some((u64::from(total) + 1) * 4));
                encoder.clear_buffer(&counts, 0, None);
            }
            {
                let mut pass = encoder.begin_compute_pass(&Default::default());
                for k in steps {
                    let uses = STEPS[k].1;
                    let buffers: Vec<(u32, &wgpu::Buffer)> =
                        uses.iter().map(|&i| (i, all[i as usize])).collect();
                    pass.set_pipeline(&kernels[k]);
                    pass.set_bind_group(0, &card.bind(&kernels[k], 0, &buffers), &[]);
                    let [x, y] = groups[k];
                    pass.dispatch_workgroups(x, y, 1);
                }
            }
            if cuts.is_empty() {
                let bytes = batch.len() as u64 * turn_bytes;
                encoder.copy_buffer_to_buffer(&turns, 0, &turns_read, 0, bytes);
            } else {
                encoder.copy_buffer_to_buffer(&counts, 0, &counts_read, 0, 16);
            }
            card.queue.submit([encoder.finish()]);
            Ok(())
        };
        run(&[], &[[0; 4]], 0, 0)?;
        let bytes = card.read(&turns_read, batch.len() as u64 * turn_bytes)?;
        let seen: Vec<u32> = bytemuck::pod_collect_to_vec(&bytes);
        // Where the points of each block begin.
        let begins = grid.begins(batch.len())?;
        let mut open: Vec<Open> = vec![];
        for (block, seen) in seen.as_chunks::<{ DEGREES + 2 }>().0.iter().enumerate() {
            let mut degrees = [0u32; DEGREES];
            degrees.copy_from_slice(&seen[2..]);
            if seen[0] < 30 || seen[1] < 30 {
                continue;
            }
            for turn in directions(&degrees) {
                let (sin, cos) = turn.sin_cos();
                let near = (turn - main[1].atan2(main[0])).to_degrees();
                let upright = (0..DEGREES).filter(|d| {
                    let off = (*d as f64 + 0.5 - near).rem_euclid(90.0);
                    off.min(90.0 - off) < 18.0
                });
                let upright: u64 = upright.map(|d| u64::from(degrees[d])).sum();
                for axis in [[cos, sin, 0.0], [-sin, cos, 0.0]] {
                    let points = u64::from(seen[0]) + upright;
                    open.push(Open::new(block, axis, batch[block], sides.aside, points));
                }
            }
        }
        let mut left = open.as_slice();
        while !left.is_empty() {
            // As many as fit.
            let (mut points, mut total) = (0u64, 0u32);
            let fits = left.iter().take_while(|o| {
                points += o.points;
                total += o.cells();
                points <= u64::from(ENTRIES) && total <= MOST_CELLS
            });
            let n = fits.count().max(1);
            let (own, rest) = left.split_at(n);
            left = rest;
            let (mut cuts, mut walks) = (vec![], vec![]);
            let (mut total, mut slices) = (0, 0);
            for (k, o) in own.iter().enumerate() {
                cuts.push(o.cut(batch[o.block], total, slices));
                total += o.cells();
                slices += o.slices;
                let (from, end) = (begins[o.block], begins[o.block + 1]);
                for at in (from..end).step_by(PART as usize) {
                    walks.push([k as u32, at, PART.min(end - at), 0]);
                }
            }
            run(&cuts, &walks, total, slices)?;
            let bytes = card.read(&counts_read, 16)?;
            let [n, lost]: [u32; 2] = bytemuck::pod_read_unaligned(&bytes[..8]);
            if lost > 0 {
                return Err(Error::Input(
                    "too many surfaces in one place for the graphics card".into(),
                ));
            }
            if n == 0 {
                continue;
            }
            let bytes = u64::from(n) * row_bytes;
            let mut encoder = card.device.create_command_encoder(&Default::default());
            encoder.copy_buffer_to_buffer(&found, 0, &rows_read, 0, bytes);
            card.queue.submit([encoder.finish()]);
            let mut list: Vec<Row> = bytemuck::pod_collect_to_vec(&card.read(&rows_read, bytes)?);
            list.par_sort_unstable_by_key(|r| (r.slice, r.root));
            let same = |a: &Row, b: &Row| a.slice / 2 == b.slice / 2;
            let new: Vec<Slice> = list
                .par_chunk_by(same)
                .filter_map(|list| {
                    let slice = list[0].slice / 2;
                    let k = cuts.partition_point(|c| c.slice <= slice) - 1;
                    let o = &own[k];
                    let first = [o.step, LOWEST];
                    let of = |kind: u32| -> Vec<Stretch> {
                        let own = list.iter().filter(|r| r.slice % 2 == kind);
                        own.map(|r| r.stretch(first[kind as usize])).collect()
                    };
                    let (level, upright) = (of(0), of(1));
                    (!level.is_empty() && !upright.is_empty()).then(|| Slice {
                        key: batch[o.block],
                        axis: o.axis,
                        number: o.first + i64::from(slice - cuts[k].slice),
                        level,
                        upright,
                    })
                })
                .collect();
            out.extend(new);
        }
        batch.iter().for_each(|_| progress.add_tile());
    }
    Ok(out)
}

impl Row {
    fn stretch(&self, first: i32) -> Stretch {
        let place = |k: u32| f64::from(k as i32 + first) * STEP;
        Stretch {
            from: place(self.from),
            to: place(self.to),
            off: self.off.into(),
            ends: self.ends.map(f64::from),
        }
    }
}

impl Open {
    fn new(block: usize, axis: V3, key: TileKey, aside: f64, points: u64) -> Self {
        let side = left_of(axis);
        // Lowest and highest place of a block along a direction.
        let range = |d: V3| {
            let ends = [0, 1].map(|i| [-aside * d[i], (TILE_SIZE_M + aside) * d[i]]);
            let low = ends.iter().map(|e| e[0].min(e[1])).sum::<f64>();
            let high = ends.iter().map(|e| e[0].max(e[1])).sum::<f64>();
            [low, high]
        };
        let along = range(axis).map(|v| ((v + dot(key.corner(), axis)) / SLICE).floor() as i64);
        let across = range(side).map(|v| (v / STEP).floor() as i32);
        Self {
            block,
            axis,
            first: along[0],
            slices: (along[1] - along[0] + 1) as u32,
            step: across[0],
            wide: (across[1] - across[0] + 1) as u32,
            points,
        }
    }

    fn cells(&self) -> u32 {
        self.slices * (self.wide + HIGH)
    }

    fn cut(&self, key: TileKey, cell: u32, slice: u32) -> Cut {
        let before = dot(key.corner(), self.axis) - self.first as f64 * SLICE;
        Cut {
            axis: [self.axis[0] as f32, self.axis[1] as f32],
            before: before as f32,
            step: self.step,
            block: self.block as u32,
            cell,
            slice,
            slices: self.slices,
            wide: self.wide,
            pad: [0; 3],
        }
    }
}
