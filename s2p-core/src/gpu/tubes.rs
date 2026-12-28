//! The search for round surfaces on the graphics card, see `tubes.wgsl`.

use super::grid::{Form, Grid};
use super::Card;
use crate::cylinder::Cylinder;
use crate::error::Result;
use crate::fit::Cache;
use crate::geom::{add, V3};
use crate::progress::Progress;
use crate::tile::{TileKey, TILE_SIZE_M};
use crate::tubes::{Tube, MAX_SPREAD_M};
use bytemuck::{Pod, Zeroable};

/// Space for results of a batch.
const CANDIDATES: u32 = 4 << 20;
const GUESSES: u32 = 2 << 20;
const TUBES: u32 = 1 << 18;
/// Blocks in a batch at most, and wrong pieces that each remembers.
const BLOCKS: u64 = 256;
const LISTED: u64 = 8192;
/// Edge of the places that share one guess, for one wave after the other.
const WAVES: [u32; 8] = [8, 5, 4, 3, 2, 2, 2, 1];

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Job {
    blocks: u32,
    n: u32,
    cells: u32,
    space: u32,
    rim: u32,
    core: u32,
    guesses: u32,
    tubes: u32,
    lo: f32,
    cell: f32,
    pad: [f32; 2],
    main: [[f32; 4]; 3],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Row {
    origin: [f32; 3],
    from: f32,
    axis: [f32; 3],
    to: f32,
    radius: f32,
    block: u32,
    good: u32,
    cell: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
struct Counts {
    candidates: u32,
    active: u32,
    guesses: u32,
    tubes: u32,
    waiting: u32,
    lost: u32,
}

struct Buffers {
    job: wgpu::Buffer,
    counts: wgpu::Buffer,
    list: wgpu::Buffer,
    guesses: wgpu::Buffer,
    places: wgpu::Buffer,
    used: wgpu::Buffer,
    tubes: wgpu::Buffer,
    starts: wgpu::Buffer,
    wrong: wgpu::Buffer,
    waves: Vec<wgpu::Buffer>,
}

/// Steps of the search, and what each uses.
const STEPS: [(&str, &[u32], bool); 9] = [
    ("find_curved", &[0, 1, 2, 3, 4], false),
    ("start_guesses", &[3, 4, 9], false),
    ("guess", &[0, 1, 2, 3, 4, 5], false),
    ("start_wave", &[0, 3, 9], false),
    ("compete", &[0, 3, 5, 6], true),
    ("choose", &[0, 3, 4, 5, 6], true),
    ("start_follow", &[3, 9], false),
    ("follow", &[0, 1, 2, 3, 4, 5, 7, 8, 10], false),
    ("settle", &[0, 1, 3, 5, 7, 8, 10], false),
];

/// Pieces of pipe in all tiles, in the coordinates of the tiles.
pub(crate) fn tubes(
    card: &Card,
    cache: &Cache,
    keys: &[TileKey],
    margin: f64,
    main: &[V3],
    progress: &Progress,
) -> Result<Vec<Tube>> {
    let form = Form {
        margin,
        cell: 0.05,
        rough: MAX_SPREAD_M,
        ordered: true,
    };
    let _alone = card.alone();
    let mut grid = Grid::new(card, form, keys, cache);
    let kernels = card.steps(
        "tubes",
        include_str!("tubes.wgsl"),
        STEPS.iter().map(|s| s.0),
    );
    let core = (TILE_SIZE_M / form.cell).round() as u32;
    let batches = grid.batches(keys, cache);
    let most = batches.iter().map(Vec::len).max().unwrap_or(1) as u64;
    let copied = wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::COPY_SRC;
    let one = |n: u32| u64::from(n);
    let b = Buffers {
        job: card.uniform("job", size_of::<Job>() as u64),
        counts: card.storage("counts", size_of::<Counts>() as u64, copied),
        list: card.storage("list", one(CANDIDATES) * 4, copied),
        guesses: card.storage("guesses", one(GUESSES) * 48, copied),
        places: card.storage("places", most * one(core).pow(3) * 4, copied),
        used: card.storage("used", one(grid.space()) / 8, copied),
        tubes: card.storage("tubes", one(TUBES) * size_of::<Row>() as u64, copied),
        starts: card.storage("starts", 32, copied | wgpu::BufferUsages::INDIRECT),
        wrong: card.storage("wrong", (BLOCKS + most * LISTED) * 4, copied),
        waves: WAVES
            .iter()
            .enumerate()
            .map(|(i, size)| {
                let wave = card.uniform("wave", 16);
                let value = [i as u32, *size, 0, 0];
                card.queue
                    .write_buffer(&wave, 0, bytemuck::cast_slice(&value));
                wave
            })
            .collect(),
    };
    let all = [
        &b.job,
        &grid.first,
        &grid.points,
        &b.counts,
        &b.list,
        &b.guesses,
        &b.places,
        &b.used,
        &b.tubes,
        &b.starts,
        &b.wrong,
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
    let waves: Vec<Vec<Option<wgpu::BindGroup>>> = b
        .waves
        .iter()
        .map(|w| {
            let with = |(kernel, step): (&wgpu::ComputePipeline, (_, _, bool))| {
                step.2.then(|| card.bind(kernel, 1, &[(0, w)]))
            };
            kernels.iter().zip(STEPS).map(with).collect()
        })
        .collect();
    let head = card.results("counts", size_of::<Counts>() as u64);
    let rows = card.results("tubes", one(TUBES) * size_of::<Row>() as u64);

    let mut out = vec![];
    for batch in batches {
        if progress.stopping() {
            return Err(crate::error::Error::Stopped);
        }
        progress.working_at(batch[0]);
        grid.sort(&batch, cache)?;
        let mut job = Job {
            blocks: batch.len() as u32,
            n: form.n(),
            cells: form.cells(),
            space: grid.space(),
            rim: (margin / form.cell).round() as u32,
            core,
            guesses: GUESSES,
            tubes: TUBES,
            lo: -margin as f32,
            cell: form.cell as f32,
            pad: [0.0; 2],
            main: [[0.0, 0.0, 1.0, 0.0]; 3],
        };
        for (to, from) in job.main.iter_mut().zip(main) {
            (0..3).for_each(|i| to[i] = from[i] as f32);
        }
        card.queue.write_buffer(&b.job, 0, bytemuck::bytes_of(&job));
        let mut encoder = card.device.create_command_encoder(&Default::default());
        encoder.clear_buffer(&b.counts, 0, None);
        encoder.clear_buffer(&b.used, 0, None);
        encoder.clear_buffer(&b.wrong, 0, Some(BLOCKS * 4));
        {
            let mut pass = encoder.begin_compute_pass(&Default::default());
            pass.set_pipeline(&kernels[0]);
            pass.set_bind_group(0, &groups[0], &[]);
            let [x, y] = super::rows((job.blocks * core.pow(3)).div_ceil(64));
            pass.dispatch_workgroups(x, y, 1);
            pass.set_pipeline(&kernels[1]);
            pass.set_bind_group(0, &groups[1], &[]);
            pass.dispatch_workgroups(1, 1, 1);
            pass.set_pipeline(&kernels[2]);
            pass.set_bind_group(0, &groups[2], &[]);
            pass.dispatch_workgroups_indirect(&b.starts, 0);
        }
        card.queue.submit([encoder.finish()]);
        for (wave, size) in waves.iter().zip(WAVES) {
            let mut encoder = card.device.create_command_encoder(&Default::default());
            let along = u64::from(core.div_ceil(size));
            let bytes = u64::from(job.blocks) * along.pow(3) * 4;
            encoder.clear_buffer(&b.places, 0, Some(bytes));
            {
                let mut pass = encoder.begin_compute_pass(&Default::default());
                for k in 3..kernels.len() {
                    pass.set_pipeline(&kernels[k]);
                    pass.set_bind_group(0, &groups[k], &[]);
                    if let Some(w) = &wave[k] {
                        pass.set_bind_group(1, w, &[]);
                    }
                    match STEPS[k].0 {
                        "follow" => pass.dispatch_workgroups_indirect(&b.starts, 16),
                        "start_wave" | "start_follow" => pass.dispatch_workgroups(1, 1, 1),
                        _ => pass.dispatch_workgroups_indirect(&b.starts, 0),
                    }
                }
            }
            card.queue.submit([encoder.finish()]);
        }
        let mut encoder = card.device.create_command_encoder(&Default::default());
        encoder.copy_buffer_to_buffer(&b.counts, 0, &head, 0, size_of::<Counts>() as u64);
        card.queue.submit([encoder.finish()]);
        let counts = card.read(&head, size_of::<Counts>() as u64)?;
        let counts: Counts = *bytemuck::from_bytes(&counts);
        let bytes = u64::from(counts.tubes.min(TUBES)) * size_of::<Row>() as u64;
        if bytes > 0 {
            let mut encoder = card.device.create_command_encoder(&Default::default());
            encoder.copy_buffer_to_buffer(&b.tubes, 0, &rows, 0, bytes);
            card.queue.submit([encoder.finish()]);
        }
        let found = card.read(&rows, bytes)?;
        let mut found: Vec<Row> = bytemuck::pod_collect_to_vec(&found);
        found.retain(|r| r.good == 1);
        // Which one is written first is a matter of luck.
        found.sort_by_key(|r| (r.block, r.cell));
        out.extend(found.iter().map(|r| {
            let at = r.origin.map(f64::from);
            let corner = batch[r.block as usize].corner();
            Tube {
                line: Cylinder::new(add(at, corner), r.axis.map(f64::from), r.radius.into()),
                from: r.from.into(),
                to: r.to.into(),
            }
        }));
        batch.iter().for_each(|_| progress.add_tile());
    }
    Ok(out)
}
