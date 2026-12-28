//! Re-reads finished tiles and compares them with the manifest.

use crate::error::{Error, Result};
use crate::manifest::{Labels, Manifest, Tile, WorkFolder};
use crate::merge::CollectFirstRealError;
use crate::progress::Progress;
use crate::tile::{record_hash, PointRecord, TileReader, TILE_UNITS};
use rayon::prelude::*;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// Reads every stored point. Returns the manifest if everything matches.
pub fn verify(work: &Path, progress: &Progress) -> Result<Manifest> {
    let work = WorkFolder::existing(work)?;
    let manifest = work
        .load()?
        .ok_or_else(|| Error::WorkFolder("the work folder has no manifest".into()))?;
    if !manifest.complete {
        return Err(Error::WorkFolder(
            "ingest has not finished in this folder; run it again to continue".into(),
        ));
    }
    if manifest.labels == Labels::InProgress {
        return Err(Error::WorkFolder(
            "labeling was interrupted in this folder; run s2p label again".into(),
        ));
    }
    progress
        .tiles_total
        .store(manifest.tiles.len() as u64, Relaxed);

    let per_scan: Vec<AtomicU64> = manifest.scans.iter().map(|_| AtomicU64::new(0)).collect();
    manifest
        .tiles
        .par_iter()
        .map(|t| {
            for (total, n) in per_scan.iter().zip(verify_tile(&work, t, per_scan.len())?) {
                total.fetch_add(n, Relaxed);
            }
            progress.add_tile();
            Ok(())
        })
        .collect::<Vec<_>>()
        .into_iter()
        .collect_first_real_error()?;

    for scan in &manifest.scans {
        let i = usize::from(scan.index);
        let stored = per_scan[i].load(Relaxed);
        let expected = scan.result.map(|r| r.kept);
        if expected != Some(stored) {
            return Err(Error::Corrupt(format!(
                "scan {} has {stored} stored points, expected {}",
                i + 1,
                expected.unwrap_or(0)
            )));
        }
    }
    Ok(manifest)
}

/// Returns the number of points per scan in the tile.
fn verify_tile(work: &WorkFolder, tile: &Tile, scans: usize) -> Result<Vec<u64>> {
    let name = tile.key.file_name();
    let bad = |why: &str| Error::Corrupt(format!("tile {name} {why}"));
    let mut reader = TileReader::open(&work.tile_path(tile.key))?;
    let h = reader.header;
    if Tile::from(&h) != *tile {
        return Err(bad("does not match the manifest"));
    }
    let mut counts = vec![0u64; scans];
    let mut checksum = 0u64;
    while let Some(chunk) = reader.next_chunk()? {
        for raw in chunk {
            checksum = checksum.wrapping_add(record_hash(tile.key, raw));
            let r = PointRecord::from_bytes(raw);
            if r.pos.iter().any(|&v| i64::from(v) >= TILE_UNITS) {
                return Err(bad("holds a point outside its bounds"));
            }
            match counts.get_mut(usize::from(r.scan)) {
                Some(n) => *n += 1,
                None => return Err(bad("holds a point of an unknown scan")),
            }
        }
    }
    if checksum != tile.checksum {
        return Err(bad("holds altered points"));
    }
    Ok(counts)
}
