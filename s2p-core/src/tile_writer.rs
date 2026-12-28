//! Writes tile files: points grouped by item type, shuffled inside each group.

use crate::error::{Context, Error, Result};
use crate::items::{ItemType, MAX_ITEM_TYPES};
use crate::manifest::write;
use crate::rng::{mix, Rng};
use crate::tile::{
    record_hash, PointRecord, RawRecord, TileHeader, TileKey, HEADER_BYTES, RECORD_BYTES,
};
use std::fs::{self, File};
use std::io::{BufWriter, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::{Condvar, Mutex, PoisonError};

/// A record with its item code behind it.
type Tagged = [u8; RECORD_BYTES + 1];

/// The points of one tile, wherever they come from.
pub(crate) trait TilePoints {
    fn key(&self) -> TileKey;
    /// Expected number of points and checksum.
    fn expected(&self) -> (u64, u64);
    /// Passes every record to `each` in a fixed order. May be called again.
    fn replay(&self, each: &mut dyn FnMut(&[RawRecord])) -> Result<()>;
    /// Fills in the item code of each record; `codes` arrives as zeros.
    fn classify(&self, records: &[RawRecord], codes: &mut [u8]);
}

/// Writes the tile next to `path` and moves it into place when complete.
pub(crate) fn write_tile(
    path: &Path,
    points: &impl TilePoints,
    pool: &MemoryPool,
    part_limit: u64,
) -> Result<TileHeader> {
    let what = || "cannot write tile".to_string();
    let (count, checksum) = points.expected();
    let tmp = path.with_extension("tmp");
    let mut out = GroupWriter {
        out: BufWriter::with_capacity(1 << 18, File::create(&tmp).context(what)?),
        header: TileHeader {
            key: points.key(),
            count: 0,
            checksum: 0,
            min: [u16::MAX; 3],
            max: [0; 3],
            items: [0; MAX_ITEM_TYPES],
        },
    };
    // The header stays blank until the end, so a partial tile is recognisable.
    write(&mut out.out, &[0; HEADER_BYTES], "cannot write tile")?;

    let tagged_bytes = |n: u64| n * size_of::<Tagged>() as u64;
    if tagged_bytes(count) <= part_limit {
        write_whole(points, count, pool, &mut out)?;
    } else {
        write_in_parts(points, pool, part_limit, &mut out)?;
    }

    let GroupWriter { mut out, header } = out;
    if header.count != count || header.checksum != checksum {
        return Err(Error::Corrupt(format!(
            "points of tile {} changed on disk while they were being copied",
            header.key.file_name()
        )));
    }
    out.seek(SeekFrom::Start(0)).context(what)?;
    write(&mut out, &header.to_bytes(), "cannot write tile")?;
    out.flush().context(what)?;
    drop(out);
    fs::rename(&tmp, path).context(what)?;
    Ok(header)
}

fn seed(key: TileKey) -> u64 {
    mix(u64::from(key.x as u32) | (u64::from(key.y as u32) << 32)) ^ mix(u64::from(key.z as u32))
}

/// Usual case: shuffle the whole tile in memory, then write type by type.
fn write_whole(
    points: &impl TilePoints,
    count: u64,
    pool: &MemoryPool,
    out: &mut GroupWriter,
) -> Result<()> {
    let _reserved = pool.take(count * size_of::<Tagged>() as u64);
    let mut all: Vec<Tagged> = Vec::with_capacity(count as usize);
    let mut present = [false; MAX_ITEM_TYPES];
    replay_tagged(points, &mut |tagged| {
        present[usize::from(tagged[RECORD_BYTES])] = true;
        all.push(*tagged);
    })?;
    Rng::new(seed(points.key())).shuffle(&mut all);
    for code in (0..MAX_ITEM_TYPES).filter(|&c| present[c]) {
        for t in all.iter().filter(|t| usize::from(t[RECORD_BYTES]) == code) {
            out.push(code, t)?;
        }
    }
    Ok(())
}

/// For a tile too big for memory. Each point goes to a part picked at random,
/// so the parts of a group in sequence are still one fair shuffle.
fn write_in_parts(
    points: &impl TilePoints,
    pool: &MemoryPool,
    part_limit: u64,
    out: &mut GroupWriter,
) -> Result<()> {
    let mut per_item = [0u64; MAX_ITEM_TYPES];
    replay_tagged(points, &mut |t| per_item[usize::from(t[RECORD_BYTES])] += 1)?;
    let seed = seed(points.key());
    for (code, &n) in per_item.iter().enumerate().filter(|(_, &n)| n > 0) {
        let parts = (n * size_of::<Tagged>() as u64).div_ceil(part_limit).max(1);
        let part_of = |i: u64| mix(seed ^ i) % parts;
        for part in 0..parts {
            let size = (0..n).filter(|&i| part_of(i) == part).count();
            let _reserved = pool.take((size * size_of::<Tagged>()) as u64);
            let mut chosen: Vec<Tagged> = Vec::with_capacity(size);
            let mut index = 0u64;
            replay_tagged(points, &mut |t| {
                if usize::from(t[RECORD_BYTES]) == code {
                    if part_of(index) == part {
                        chosen.push(*t);
                    }
                    index += 1;
                }
            })?;
            Rng::stream(seed, code as u64, part).shuffle(&mut chosen);
            for t in &chosen {
                out.push(code, t)?;
            }
        }
    }
    Ok(())
}

fn replay_tagged(points: &impl TilePoints, each: &mut dyn FnMut(&Tagged)) -> Result<()> {
    let mut codes = Vec::new();
    points.replay(&mut |records| {
        codes.clear();
        codes.resize(records.len(), 0);
        points.classify(records, &mut codes);
        for (r, &code) in records.iter().zip(&codes) {
            let mut t = [0u8; RECORD_BYTES + 1];
            t[..RECORD_BYTES].copy_from_slice(r);
            t[RECORD_BYTES] = code;
            each(&t);
        }
    })
}

struct GroupWriter {
    out: BufWriter<File>,
    header: TileHeader,
}

impl GroupWriter {
    #[inline]
    fn push(&mut self, code: usize, t: &Tagged) -> Result<()> {
        let mut r: RawRecord = [0; RECORD_BYTES];
        r.copy_from_slice(&t[..RECORD_BYTES]);
        let h = &mut self.header;
        h.checksum = h.checksum.wrapping_add(record_hash(h.key, &r));
        h.count += 1;
        h.items[code] += 1;
        for (axis, v) in PointRecord::from_bytes(&r).pos.into_iter().enumerate() {
            h.min[axis] = h.min[axis].min(v);
            h.max[axis] = h.max[axis].max(v);
        }
        write(&mut self.out, &r, "cannot write tile")
    }
}

/// Points per item type, leaving out types without any.
pub(crate) fn item_counts(
    items: &[u64; MAX_ITEM_TYPES],
) -> std::collections::BTreeMap<ItemType, u64> {
    ItemType::ALL
        .into_iter()
        .map(|t| (t, items[t.code()]))
        .filter(|(_, n)| *n > 0)
        .collect()
}

/// Lets threads take turns so that together they stay within a memory limit.
pub(crate) struct MemoryPool {
    free: Mutex<u64>,
    changed: Condvar,
    size: u64,
}

pub(crate) struct Reserved<'a> {
    pool: &'a MemoryPool,
    amount: u64,
}

impl MemoryPool {
    pub fn new(size: u64) -> Self {
        Self {
            free: Mutex::new(size),
            changed: Condvar::new(),
            size,
        }
    }

    /// Largest piece a tile should be handled in. Several must fit at once,
    /// or the threads just queue up.
    pub fn part_limit(&self) -> u64 {
        (self.size / 4).max(size_of::<Tagged>() as u64)
    }

    pub fn take(&self, amount: u64) -> Reserved<'_> {
        let amount = amount.min(self.size);
        // The guarded value is a plain number, valid even if a thread panicked.
        let mut free = self.free.lock().unwrap_or_else(PoisonError::into_inner);
        while *free < amount {
            free = self
                .changed
                .wait(free)
                .unwrap_or_else(PoisonError::into_inner);
        }
        *free -= amount;
        Reserved { pool: self, amount }
    }
}

impl Drop for Reserved<'_> {
    fn drop(&mut self) {
        *self
            .pool
            .free
            .lock()
            .unwrap_or_else(PoisonError::into_inner) += self.amount;
        self.pool.changed.notify_all();
    }
}
