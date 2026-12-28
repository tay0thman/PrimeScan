//! The search for long thin things on the graphics card, see `strands.wgsl`.

use super::grid::{Form, Grid, Source};
use super::Card;
use crate::error::{Error, Result};
use crate::geom::{add, V3};
use crate::lines::Strand;
use crate::progress::Progress;
use crate::rest::Free;
use crate::thin::RECORD_BYTES;
use crate::tile::TileKey;
use bytemuck::{Pod, Zeroable};

const CANDIDATES: u32 = 2 << 20;
const STRANDS: u32 = 1 << 19;
/// Rounds of the search, long strands first so that short ones do not cut
/// them: least length, one of how many points is tried, and which ones.
const ROUNDS: [(f32, u32, &[u32]); 3] = [
    (1.0, 12, &[0, 6]),
    (0.4, 6, &[0, 3]),
    (0.12, 8, &[0, 5, 2, 7, 4, 1, 6, 3]),
];
/// Edge of the places that share one candidate, for one wave after the other.
const WAVES: [u32; 12] = [2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 3];
const LEAST_PLACE: u32 = 2;

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Job {
    blocks: u32,
    n: u32,
    cells: u32,
    space: u32,
    candidates: u32,
    strands: u32,
    lo: f32,
    cell: f32,
    main: [f32; 2],
    pad: [u32; 2],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Pass {
    least: f32,
    skip: u32,
    turn: u32,
    size: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Row {
    start: [f32; 3],
    covered: f32,
    end: [f32; 3],
    clutter: f32,
    size: [f32; 2],
    points: u32,
    block: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
struct Counts {
    points: u32,
    candidates: u32,
    chosen: u32,
    strands: u32,
    lost: u32,
    looked: u32,
    left: u32,
    pad: u32,
}

/// Steps of the search, and what each uses. The last value says whether it
/// needs to know the round.
const STEPS: [(&str, &[u32], bool); 12] = [
    ("start_points", &[0, 1, 3, 11], false),
    ("drop_surfaces", &[0, 1, 2, 3, 4, 6], false),
    ("start_round", &[3], false),
    ("select_points", &[2, 3, 4, 5, 6, 7], true),
    ("start_tracks", &[3, 7, 11], false),
    ("find_tracks", &[0, 1, 2, 3, 5, 6, 7, 8, 12], true),
    ("start_wave", &[0, 3, 11], false),
    ("compete", &[0, 3, 8, 9], true),
    ("choose", &[0, 3, 7, 8, 9], true),
    ("start_sections", &[3, 11], false),
    ("look_across", &[0, 1, 2, 3, 4, 5, 7, 8, 10, 12], true),
    ("settle", &[0, 3, 4, 5, 8], true),
];

impl Source for Free {
    fn count(&self, key: TileKey) -> u64 {
        self.get(&key).map_or(0, |p| p.len() as u64)
    }

    fn bytes(&self, key: TileKey) -> Result<Option<Vec<u8>>> {
        let Some(points) = self.get(&key) else {
            return Ok(None);
        };
        let mut out = Vec::with_capacity(points.len() * RECORD_BYTES);
        for p in points {
            // How rough it is there and how many points it stands for do not
            // matter.
            let mut bytes = p.to_bytes();
            let known = p.normal().is_some();
            bytes[RECORD_BYTES - 2..].copy_from_slice(&[if known { 0 } else { 255 }, 1]);
            out.extend(bytes);
        }
        Ok(Some(out))
    }
}

/// Strands in all tiles, in the coordinates of the tiles. One that goes
/// through several is there in parts that overlap.
pub(crate) fn strands(
    card: &Card,
    free: &Free,
    keys: &[TileKey],
    margin: f64,
    main: V3,
    progress: &Progress,
) -> Result<Vec<Strand>> {
    let form = Form {
        margin,
        cell: 0.0625,
        rough: 0.0255,
        ordered: true,
    };
    let _alone = card.alone();
    let mut grid = Grid::new(card, form, keys, free);
    let kernels = card.steps(
        "strands",
        include_str!("strands.wgsl"),
        STEPS.iter().map(|s| s.0),
    );
    let batches = grid.batches(keys, free);
    let most = batches.iter().map(Vec::len).max().unwrap_or(1) as u64;
    let copied = wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::COPY_SRC;
    let space = u64::from(grid.space());
    let store = |name: &str, bytes: u64| card.storage(name, bytes, copied);
    let counted = size_of::<Counts>() as u64;
    let job = card.uniform("job", size_of::<Job>() as u64);
    let counts = store("counts", counted);
    let used = store("used", space / 8 + 4);
    let marks = store("marks", space / 8 + 4);
    let tried = store("tried", space / 8 + 4);
    let reach = store("reach", space * 4);
    let list = store("list", (space / 6 + 1).max(u64::from(CANDIDATES)) * 4);
    let candidates = store("candidates", u64::from(CANDIDATES) * 48);
    let along = u64::from(form.n().div_ceil(LEAST_PLACE));
    let places = store("places", most * along.pow(3) * 4);
    let found = store("strands", u64::from(STRANDS) * size_of::<Row>() as u64);
    let starts = card.storage("starts", 48, copied | wgpu::BufferUsages::INDIRECT);
    let all = [
        &job,
        &grid.first,
        &grid.points,
        &counts,
        &used,
        &tried,
        &reach,
        &list,
        &candidates,
        &places,
        &found,
        &starts,
        &marks,
    ];
    let groups: Vec<wgpu::BindGroup> = kernels
        .iter()
        .zip(STEPS)
        .map(|(kernel, (_, uses, _))| {
            let buffers: Vec<(u32, &wgpu::Buffer)> =
                uses.iter().map(|&i| (i, all[i as usize])).collect();
            card.bind(kernel, 0, &buffers)
        })
        .collect();
    let pass = |least: f32, skip: u32, turn: u32, size: u32| {
        let value = Pass {
            least,
            skip,
            turn,
            size,
        };
        let buffer = card.uniform("pass", 16);
        card.queue
            .write_buffer(&buffer, 0, bytemuck::bytes_of(&value));
        let with = |(kernel, step): (&wgpu::ComputePipeline, (_, _, bool))| {
            step.2.then(|| card.bind(kernel, 1, &[(0, &buffer)]))
        };
        kernels.iter().zip(STEPS).map(with).collect::<Vec<_>>()
    };
    let head = card.results("counts", counted);
    let rows_read = card.results("strands", u64::from(STRANDS) * size_of::<Row>() as u64);
    type Groups = Vec<Option<wgpu::BindGroup>>;
    // For each round, whether a new pass begins, and what its waves need.
    let mut rounds: Vec<(bool, Groups, Vec<Groups>)> = vec![];
    for (least, skip, turns) in ROUNDS {
        for (k, turn) in turns.iter().enumerate() {
            let waves = WAVES.map(|size| pass(least, skip, *turn, size));
            rounds.push((k == 0, pass(least, skip, *turn, 1), waves.into()));
        }
    }

    let mut out = vec![];
    for batch in batches {
        if progress.stopping() {
            return Err(Error::Stopped);
        }
        progress.working_at(batch[0]);
        grid.sort(&batch, free)?;
        let value = Job {
            blocks: batch.len() as u32,
            n: form.n(),
            cells: form.cells(),
            space: grid.space(),
            candidates: CANDIDATES,
            strands: STRANDS,
            lo: -margin as f32,
            cell: form.cell as f32,
            main: [main[0] as f32, main[1] as f32],
            pad: [0; 2],
        };
        card.queue.write_buffer(&job, 0, bytemuck::bytes_of(&value));
        let step = |pass: &mut wgpu::ComputePass, name: &str, groups_1: Option<&Groups>| {
            let Some(k) = STEPS.iter().position(|s| s.0 == name) else {
                return;
            };
            pass.set_pipeline(&kernels[k]);
            pass.set_bind_group(0, &groups[k], &[]);
            if let Some(g) = groups_1.and_then(|g| g[k].as_ref()) {
                pass.set_bind_group(1, g, &[]);
            }
            match name {
                "drop_surfaces" | "select_points" => pass.dispatch_workgroups_indirect(&starts, 0),
                "find_tracks" | "compete" | "choose" | "settle" => {
                    pass.dispatch_workgroups_indirect(&starts, 16);
                }
                "look_across" => pass.dispatch_workgroups_indirect(&starts, 32),
                _ => pass.dispatch_workgroups(1, 1, 1),
            }
        };
        let mut encoder = card.device.create_command_encoder(&Default::default());
        encoder.clear_buffer(&counts, 0, None);
        encoder.clear_buffer(&used, 0, None);
        {
            let mut pass = encoder.begin_compute_pass(&Default::default());
            step(&mut pass, "start_points", None);
            step(&mut pass, "drop_surfaces", None);
        }
        card.queue.submit([encoder.finish()]);
        for (new, round, waves) in &rounds {
            let mut encoder = card.device.create_command_encoder(&Default::default());
            if *new {
                encoder.clear_buffer(&tried, 0, None);
            }
            encoder.copy_buffer_to_buffer(&used, 0, &marks, 0, used.size());
            {
                let mut pass = encoder.begin_compute_pass(&Default::default());
                for name in [
                    "start_round",
                    "select_points",
                    "start_tracks",
                    "find_tracks",
                ] {
                    step(&mut pass, name, Some(round));
                }
            }
            card.queue.submit([encoder.finish()]);
            for (wave, size) in waves.iter().zip(WAVES) {
                let mut encoder = card.device.create_command_encoder(&Default::default());
                let along = u64::from(form.n().div_ceil(size));
                let bytes = batch.len() as u64 * along.pow(3) * 4;
                encoder.clear_buffer(&places, 0, Some(bytes));
                encoder.copy_buffer_to_buffer(&used, 0, &marks, 0, used.size());
                {
                    let mut pass = encoder.begin_compute_pass(&Default::default());
                    let names = [
                        "start_wave",
                        "compete",
                        "choose",
                        "start_sections",
                        "look_across",
                        "settle",
                    ];
                    for name in names {
                        step(&mut pass, name, Some(wave));
                    }
                }
                card.queue.submit([encoder.finish()]);
            }
        }
        let mut encoder = card.device.create_command_encoder(&Default::default());
        encoder.copy_buffer_to_buffer(&counts, 0, &head, 0, counted);
        card.queue.submit([encoder.finish()]);
        let n: Counts = *bytemuck::from_bytes(&card.read(&head, counted)?);
        let bytes = u64::from(n.strands.min(STRANDS)) * size_of::<Row>() as u64;
        if bytes > 0 {
            let mut encoder = card.device.create_command_encoder(&Default::default());
            encoder.copy_buffer_to_buffer(&found, 0, &rows_read, 0, bytes);
            card.queue.submit([encoder.finish()]);
        }
        let mut list: Vec<Row> = bytemuck::pod_collect_to_vec(&card.read(&rows_read, bytes)?);
        // Which one is written first is a matter of luck.
        list.sort_by_key(|r| (r.block, r.start.map(f32::to_bits), r.end.map(f32::to_bits)));
        out.extend(list.iter().map(|r| {
            let corner = batch[r.block as usize].corner();
            Strand {
                start: add(r.start.map(f64::from), corner),
                end: add(r.end.map(f64::from), corner),
                size: r.size.map(f64::from),
                covered: r.covered.into(),
                clutter: r.clutter.into(),
                points: r.points as usize,
            }
        }));
        batch.iter().for_each(|_| progress.add_tile());
    }
    Ok(out)
}
