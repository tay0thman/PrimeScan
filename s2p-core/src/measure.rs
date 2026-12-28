//! Hands the points of the full scan to everything long that they are near.

use crate::error::Result;
use crate::geom::V3;
use crate::lamps::Glow;
use crate::manifest::{Manifest, WorkFolder};
use crate::merge::for_each_tile;
use crate::progress::Progress;
use crate::tile::{PointRecord, TileKey, TileReader};
use std::collections::HashMap;
use std::sync::Mutex;

/// Something along a line that is measured on the full scan.
pub(crate) trait Probe: Send {
    /// Places along the line, close to each other.
    fn places(&self, step: f64) -> Vec<V3>;
    /// Farthest from the line that a point counts.
    fn reach(&self) -> f64;
    /// The same without any points yet.
    fn empty(&self) -> Self;
    fn add(&mut self, p: V3, r: &PointRecord);
    /// Adds what another one has collected.
    fn merge(&mut self, other: &Self);
}

/// Collects the points of the full scan near each probe. White points are
/// collected on the way, if asked for.
pub(crate) fn measure<T: Probe>(
    work: &WorkFolder,
    manifest: &Manifest,
    probes: &mut [T],
    glow: Option<&Glow>,
    threads: &rayon::ThreadPool,
    progress: &Progress,
) -> Result<()> {
    /// Cells in which the probes are listed: 10 per tile edge.
    const CELL: f64 = 0.4;
    const CELLS: usize = 10;
    let mut near: HashMap<TileKey, Vec<(usize, u32)>> = HashMap::new();
    for (n, probe) in probes.iter().enumerate() {
        let reach = probe.reach();
        let mut last = [i64::MIN; 6];
        for p in probe.places(0.1) {
            let lo = p.map(|v| ((v - reach - 0.05) / CELL).floor() as i64);
            let hi = p.map(|v| ((v + reach + 0.05) / CELL).floor() as i64);
            let range = [lo[0], lo[1], lo[2], hi[0], hi[1], hi[2]];
            if range == last {
                continue;
            }
            last = range;
            for x in lo[0]..=hi[0] {
                for y in lo[1]..=hi[1] {
                    for z in lo[2]..=hi[2] {
                        let c = [x, y, z];
                        let [kx, ky, kz] = c.map(|v| v.div_euclid(CELLS as i64) as i32);
                        let [i, j, l] = c.map(|v| v.rem_euclid(CELLS as i64) as usize);
                        let key = TileKey {
                            x: kx,
                            y: ky,
                            z: kz,
                        };
                        let cell = (i * CELLS + j) * CELLS + l;
                        near.entry(key).or_default().push((cell, n as u32));
                    }
                }
            }
        }
    }
    let shared: Vec<Mutex<&mut T>> = probes.iter_mut().map(Mutex::new).collect();
    threads.install(|| {
        for_each_tile(manifest.tiles.iter().collect(), progress, |tile| {
            progress.working_at(tile.key);
            let mut sheet = glow.and_then(|g| g.sheet(tile.key));
            let list = near.get(&tile.key).map_or(&[][..], |l| l);
            if list.is_empty() && sheet.is_none() {
                return Ok(());
            }
            let mut cells: Vec<Vec<u32>> = vec![vec![]; CELLS * CELLS * CELLS];
            // Own sums for this tile, added to the shared ones at the end.
            let mut own: HashMap<u32, usize> = HashMap::new();
            let mut sums: Vec<(u32, T)> = vec![];
            for &(cell, n) in list {
                let i = *own.entry(n).or_insert_with(|| {
                    let probe = shared[n as usize].lock();
                    sums.push((n, probe.unwrap_or_else(|e| e.into_inner()).empty()));
                    sums.len() - 1
                }) as u32;
                if !cells[cell].contains(&i) {
                    cells[cell].push(i);
                }
            }
            let mut reader = TileReader::open(&work.tile_path(tile.key))?;
            while let Some(chunk) = reader.next_chunk()? {
                for raw in chunk {
                    let r = PointRecord::from_bytes(raw);
                    if let (Some(g), Some(s)) = (glow, &mut sheet) {
                        g.add(s, &r);
                    }
                    let [i, j, l] = r.pos.map(|v| usize::from(v) / (40_000 / CELLS));
                    let list = &cells[(i * CELLS + j) * CELLS + l];
                    if !list.is_empty() {
                        let p = r.position(tile.key);
                        for &i in list {
                            sums[i as usize].1.add(p, &r);
                        }
                    }
                }
            }
            if let (Some(g), Some(s)) = (glow, sheet) {
                g.done(s);
            }
            for (n, own) in sums {
                let mut probe = shared[n as usize].lock().unwrap_or_else(|e| e.into_inner());
                probe.merge(&own);
            }
            Ok(())
        })
    })?;
    Ok(())
}
