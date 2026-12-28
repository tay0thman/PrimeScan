//! Combines the per-scan files into finished tiles.

use crate::error::{Context, Error, Result};
use crate::manifest::{Tile, WorkFolder};
use crate::progress::Progress;
use crate::spill::{Block, SpillFile};
use crate::tile::{RawRecord, TileKey, TileReader};
use crate::tile_writer::{write_tile, MemoryPool, TilePoints};
use rayon::prelude::*;
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::sync::atomic::Ordering::Relaxed;

/// Everything needed to write one tile.
struct Job<'a> {
    key: TileKey,
    count: u64,
    checksum: u64,
    /// In scan order, then in the order the scan was read.
    blocks: Vec<(&'a SpillFile, Block)>,
}

impl TilePoints for Job<'_> {
    fn key(&self) -> TileKey {
        self.key
    }

    fn expected(&self) -> (u64, u64) {
        (self.count, self.checksum)
    }

    fn replay(&self, each: &mut dyn FnMut(&[RawRecord])) -> Result<()> {
        let mut bytes = Vec::new();
        for (spill, block) in &self.blocks {
            bytes.clear();
            spill.read_block(block, &mut bytes)?;
            each(bytes.as_chunks().0);
        }
        Ok(())
    }

    /// Nothing is known about the points yet.
    fn classify(&self, _: &[RawRecord], _: &mut [u8]) {}
}

/// Writes all tiles and returns them sorted by key. Tiles that already exist
/// and match are kept.
pub fn merge(
    work: &WorkFolder,
    spills: &[SpillFile],
    memory: u64,
    progress: &Progress,
) -> Result<Vec<Tile>> {
    let mut jobs: BTreeMap<TileKey, Job> = BTreeMap::new();
    for spill in spills {
        for b in &spill.blocks {
            let job = jobs.entry(b.key).or_insert_with(|| Job {
                key: b.key,
                count: 0,
                checksum: 0,
                blocks: Vec::new(),
            });
            job.count += u64::from(b.count);
            job.checksum = job.checksum.wrapping_add(b.checksum);
            job.blocks.push((spill, *b));
        }
    }
    fs::create_dir_all(work.tiles_dir()).context(|| "cannot create tiles folder".into())?;
    remove_strays(work, &jobs)?;

    progress.tiles_total.store(jobs.len() as u64, Relaxed);
    let pool = MemoryPool::new(memory);
    for_each_tile(jobs.into_values().collect(), progress, |job| {
        if let Some(tile) = existing_tile(work, job) {
            return Ok(tile);
        }
        let path = work.tile_path(job.key);
        write_tile(&path, job, &pool, pool.part_limit()).map(|h| Tile::from(&h))
    })
}

/// Runs a job per tile in parallel and stops early if one fails.
pub(crate) fn for_each_tile<J: Send, T: Send>(
    jobs: Vec<J>,
    progress: &Progress,
    run: impl Fn(&J) -> Result<T> + Sync,
) -> Result<Vec<T>> {
    jobs.into_par_iter()
        .map(|job| {
            if progress.stopping() {
                return Err(Error::Stopped);
            }
            let result = run(&job);
            match &result {
                Ok(_) => progress.add_tile(),
                Err(_) => progress.stop(),
            }
            result
        })
        .collect::<Vec<_>>()
        .into_iter()
        .collect_first_real_error()
}

/// Removes leftovers in the tiles folder that this run will not write.
fn remove_strays(work: &WorkFolder, jobs: &BTreeMap<TileKey, Job>) -> Result<()> {
    let what = || "cannot tidy tiles folder".to_string();
    let wanted: HashSet<String> = jobs.keys().map(TileKey::file_name).collect();
    for entry in fs::read_dir(work.tiles_dir()).context(what)? {
        let entry = entry.context(what)?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let ours = name.starts_with("t_") && (name.ends_with(".s2ptile") || name.ends_with(".tmp"));
        if ours && !wanted.contains(&name) {
            fs::remove_file(entry.path()).context(what)?;
        }
    }
    Ok(())
}

fn existing_tile(work: &WorkFolder, job: &Job) -> Option<Tile> {
    let h = TileReader::open(&work.tile_path(job.key)).ok()?.header;
    let same = h.key == job.key && h.count == job.count && h.checksum == job.checksum;
    same.then(|| Tile::from(&h))
}

/// Collects results, preferring the failure that made the others stop.
pub(crate) trait CollectFirstRealError<T> {
    fn collect_first_real_error(self) -> Result<Vec<T>>;
}

impl<T, I: Iterator<Item = Result<T>>> CollectFirstRealError<T> for I {
    fn collect_first_real_error(self) -> Result<Vec<T>> {
        let mut out = Vec::new();
        let mut stopped = false;
        for item in self {
            match item {
                Ok(v) => out.push(v),
                Err(Error::Stopped) => stopped = true,
                Err(e) => return Err(e),
            }
        }
        if stopped {
            Err(Error::Stopped)
        } else {
            Ok(out)
        }
    }
}
