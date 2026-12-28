//! What is left once pipes, ducts and the building are known: the points
//! under a ceiling that are on none of them. Lights, hangers and trays are
//! found there.

use crate::elements::Element;
use crate::error::Result;
use crate::fit::Cache;
use crate::geom::{add, V3};
use crate::gpu::{self, card};
use crate::ingest::IngestOptions;
use crate::label::Surfaces;
use crate::lines::{Cloud, Loose, Strand};
use crate::merge::for_each_tile;
use crate::progress::Progress;
use crate::thin::{ThinIndex, ThinRecord};
use crate::tile::{TileKey, TILE_SIZE_M};
use std::collections::HashMap;
use std::sync::atomic::Ordering::Relaxed;

/// Points this close to a surface belong to it.
const ON_SURFACE: f64 = 0.022;
/// Points of the neighboring tiles used to search a tile.
const MARGIN: f64 = 0.5;

/// Points on no element, by tile. There can be very many, so they stay as
/// small as they are stored.
pub(crate) type Free = HashMap<TileKey, Vec<ThinRecord>>;

/// Points between two heights that are on no element.
pub(crate) fn free_points(
    cache: &Cache,
    index: &ThinIndex,
    elements: &[Element],
    heights: [f64; 2],
    progress: &Progress,
) -> Result<Free> {
    let surfaces = Surfaces::of(elements);
    let tiles = index
        .tiles
        .iter()
        .filter(|t| {
            let low = t.key.corner()[2];
            low < heights[1] && low + TILE_SIZE_M > heights[0]
        })
        .map(|t| t.key)
        .collect();
    let found = for_each_tile(tiles, progress, |key| {
        progress.working_at(*key);
        let Some(records) = cache.get(*key)? else {
            return Ok((*key, vec![]));
        };
        let low = key.corner()[2];
        let free = surfaces.free(*key, ON_SURFACE);
        let mine = |r: &&ThinRecord| {
            let p = r.offset();
            (heights[0]..heights[1]).contains(&(low + p[2])) && free(p)
        };
        let mut list: Vec<ThinRecord> = records.iter().filter(mine).copied().collect();
        list.shrink_to_fit();
        Ok((*key, list))
    })?;
    Ok(found.into_iter().filter(|(_, p)| !p.is_empty()).collect())
}

/// Strands in all tiles. One that goes through several is there in parts that
/// overlap. `main` is one of the level directions of the building.
pub(crate) fn strands(
    free: &Free,
    main: V3,
    options: &IngestOptions,
    progress: &Progress,
) -> Result<Vec<Strand>> {
    let mut keys: Vec<TileKey> = free.keys().copied().collect();
    keys.sort_unstable();
    if let Some(card) = card(options) {
        let done = progress.tiles_done.load(Relaxed);
        match gpu::strands::strands(card, free, &keys, MARGIN, main, progress) {
            Err(e) if !progress.stopping() => {
                progress.note(format!("{e}. The processor goes on alone"));
                progress.tiles_done.store(done, Relaxed);
            }
            found => return found,
        }
    }
    let found = for_each_tile(keys, progress, |key| {
        progress.working_at(*key);
        let mut points = vec![];
        for i in 0..27 {
            let step = [i / 9 - 1, i / 3 % 3 - 1, i % 3 - 1];
            let next = TileKey {
                x: key.x + step[0],
                y: key.y + step[1],
                z: key.z + step[2],
            };
            let shift = step.map(|s| s as f32 * TILE_SIZE_M as f32 + MARGIN as f32);
            for p in free.get(&next).into_iter().flatten() {
                let at = p.offset();
                let q = [0, 1, 2].map(|i| at[i] as f32 + shift[i]);
                if q.iter()
                    .all(|v| (0.0..(TILE_SIZE_M + 2.0 * MARGIN) as f32).contains(v))
                {
                    points.push(Loose { p: q, n: p.way() });
                }
            }
        }
        let mut cloud = Cloud::new(points, TILE_SIZE_M + 2.0 * MARGIN);
        cloud.drop_surfaces();
        let corner = key.corner().map(|v| v - MARGIN);
        let mut out = cloud.strands();
        for s in &mut out {
            (s.start, s.end) = (add(s.start, corner), add(s.end, corner));
        }
        Ok(out)
    })?;
    Ok(found.into_iter().flatten().collect())
}
