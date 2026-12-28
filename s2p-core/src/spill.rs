//! Temporary per-scan files.
//!
//! While a scan is decoded, its points are grouped by tile and appended to one
//! file as blocks. The block list goes at the end, and the file only gets its
//! final name once complete, so an interrupted scan is simply redone.
//!
//! One file per scan keeps writes sequential and avoids thousands of open
//! tile files.

use crate::error::{Context, Error, Result};
use crate::manifest::{finish_file, write};
use crate::tile::{record_hash, PointRecord, TileKey, RECORD_BYTES};
use std::collections::HashMap;
use std::fs::{self, File};
use std::hash::{BuildHasherDefault, Hasher};
use std::io::{BufWriter, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

const MAGIC: &[u8; 8] = b"S2PSPIL1";
const BLOCK_BYTES: usize = 8192 * RECORD_BYTES;
const INDEX_ENTRY_BYTES: usize = 32;
const TRAILER_BYTES: usize = 24;
const WRITE_BUFFER: usize = 1 << 20;

/// A run of records of one tile inside a spill file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Block {
    pub key: TileKey,
    pub offset: u64,
    pub count: u32,
    pub checksum: u64,
}

/// Cheap hash for tile keys; the default one shows up in profiles because it
/// runs for almost every point.
#[derive(Default)]
struct KeyHasher(u64);

impl Hasher for KeyHasher {
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.write_i32(i32::from(b));
        }
    }

    fn write_i32(&mut self, v: i32) {
        self.0 = (self.0.rotate_left(23) ^ u64::from(v as u32)).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    }

    fn finish(&self) -> u64 {
        self.0 ^ (self.0 >> 32)
    }
}

#[derive(Default)]
struct Pending {
    bytes: Vec<u8>,
    checksum: u64,
}

pub struct SpillWriter {
    out: BufWriter<File>,
    path: PathBuf,
    tmp: PathBuf,
    offset: u64,
    blocks: Vec<Block>,
    slots: HashMap<TileKey, usize, BuildHasherDefault<KeyHasher>>,
    pending: Vec<(TileKey, Pending)>,
    last: Option<(TileKey, usize)>,
    buffered: usize,
    budget: usize,
    checksum: u64,
}

impl SpillWriter {
    /// `budget` limits the memory used for points waiting to be written.
    pub fn create(path: &Path, budget: usize) -> Result<Self> {
        let tmp = path.with_extension("tmp");
        let file = File::create(&tmp).context(|| "cannot create temporary scan file".into())?;
        Ok(Self {
            out: BufWriter::with_capacity(WRITE_BUFFER, file),
            path: path.to_owned(),
            tmp,
            offset: 0,
            blocks: Vec::new(),
            slots: HashMap::default(),
            pending: Vec::new(),
            last: None,
            buffered: 0,
            // Below this, blocks get so small that seeking dominates.
            budget: budget.max(4 * BLOCK_BYTES),
            checksum: 0,
        })
    }

    #[inline]
    pub fn push(&mut self, key: TileKey, record: PointRecord) -> Result<()> {
        let slot = match self.last {
            Some((k, slot)) if k == key => slot,
            _ => {
                let pending = &mut self.pending;
                let slot = *self.slots.entry(key).or_insert_with(|| {
                    pending.push((key, Pending::default()));
                    pending.len() - 1
                });
                self.last = Some((key, slot));
                slot
            }
        };
        let bytes = record.to_bytes();
        let hash = record_hash(key, &bytes);
        let p = &mut self.pending[slot].1;
        p.bytes.extend_from_slice(&bytes);
        p.checksum = p.checksum.wrapping_add(hash);
        self.buffered += RECORD_BYTES;

        if p.bytes.len() >= BLOCK_BYTES {
            self.flush_slot(slot)?;
        } else if self.buffered >= self.budget {
            self.flush_all()?;
        }
        Ok(())
    }

    fn flush_slot(&mut self, slot: usize) -> Result<()> {
        let (key, p) = &mut self.pending[slot];
        if p.bytes.is_empty() {
            return Ok(());
        }
        write(&mut self.out, &p.bytes, "cannot write temporary scan file")?;
        self.blocks.push(Block {
            key: *key,
            offset: self.offset,
            count: (p.bytes.len() / RECORD_BYTES) as u32,
            checksum: p.checksum,
        });
        self.offset += p.bytes.len() as u64;
        self.buffered -= p.bytes.len();
        self.checksum = self.checksum.wrapping_add(p.checksum);
        p.bytes.clear();
        p.checksum = 0;
        Ok(())
    }

    /// Writes everything out and gives the memory back.
    fn flush_all(&mut self) -> Result<()> {
        for slot in 0..self.pending.len() {
            self.flush_slot(slot)?;
        }
        self.pending.clear();
        self.slots.clear();
        self.last = None;
        Ok(())
    }

    /// Completes the file. Returns its size and the checksum of all records.
    pub fn finish(mut self) -> Result<(u64, u64)> {
        let what = "cannot write temporary scan file";
        self.flush_all()?;
        for b in &self.blocks {
            let mut e = [0u8; INDEX_ENTRY_BYTES];
            e[0..4].copy_from_slice(&b.key.x.to_le_bytes());
            e[4..8].copy_from_slice(&b.key.y.to_le_bytes());
            e[8..12].copy_from_slice(&b.key.z.to_le_bytes());
            e[12..16].copy_from_slice(&b.count.to_le_bytes());
            e[16..24].copy_from_slice(&b.offset.to_le_bytes());
            e[24..32].copy_from_slice(&b.checksum.to_le_bytes());
            write(&mut self.out, &e, what)?;
        }
        write(&mut self.out, &self.offset.to_le_bytes(), what)?;
        write(
            &mut self.out,
            &(self.blocks.len() as u64).to_le_bytes(),
            what,
        )?;
        write(&mut self.out, MAGIC, what)?;
        finish_file(self.out, || what.into())?;
        fs::rename(&self.tmp, &self.path).context(|| what.into())?;
        let size =
            self.offset + (self.blocks.len() * INDEX_ENTRY_BYTES) as u64 + TRAILER_BYTES as u64;
        Ok((size, self.checksum))
    }
}

/// A finished spill file, readable from several threads at once.
#[derive(Debug)]
pub struct SpillFile {
    file: File,
    pub blocks: Vec<Block>,
}

impl SpillFile {
    pub fn open(path: &Path) -> Result<Self> {
        let what = || "cannot read temporary scan file".to_string();
        let damaged = || Error::Corrupt("a temporary scan file is incomplete".into());
        let mut file = File::open(path).context(what)?;
        let size = file.metadata().context(what)?.len();
        if size < TRAILER_BYTES as u64 {
            return Err(damaged());
        }
        file.seek(SeekFrom::End(-(TRAILER_BYTES as i64)))
            .context(what)?;
        let mut t = [0u8; TRAILER_BYTES];
        file.read_exact(&mut t).context(what)?;
        let index_at = le_u64(&t[0..8]);
        let count = le_u64(&t[8..16]);
        let index_bytes = count.checked_mul(INDEX_ENTRY_BYTES as u64);
        let expected = index_bytes
            .and_then(|n| n.checked_add(index_at))
            .and_then(|n| n.checked_add(TRAILER_BYTES as u64));
        if &t[16..24] != MAGIC || expected != Some(size) {
            return Err(damaged());
        }
        file.seek(SeekFrom::Start(index_at)).context(what)?;
        let mut index = vec![0u8; index_bytes.unwrap_or(0) as usize];
        file.read_exact(&mut index).context(what)?;
        let entries: &[[u8; INDEX_ENTRY_BYTES]] = index.as_chunks().0;
        let blocks = entries
            .iter()
            .map(|e| Block {
                key: TileKey {
                    x: le_u32(&e[0..4]) as i32,
                    y: le_u32(&e[4..8]) as i32,
                    z: le_u32(&e[8..12]) as i32,
                },
                count: le_u32(&e[12..16]),
                offset: le_u64(&e[16..24]),
                checksum: le_u64(&e[24..32]),
            })
            .collect();
        Ok(Self { file, blocks })
    }

    /// Appends the records of a block to `into`.
    pub fn read_block(&self, block: &Block, into: &mut Vec<u8>) -> Result<()> {
        let start = into.len();
        into.resize(start + block.count as usize * RECORD_BYTES, 0);
        read_exact_at(&self.file, &mut into[start..], block.offset)
            .context(|| "cannot read temporary scan file".into())
    }
}

fn le_u32(b: &[u8]) -> u32 {
    b.iter().rev().fold(0, |v, &x| (v << 8) | u32::from(x))
}

fn le_u64(b: &[u8]) -> u64 {
    b.iter().rev().fold(0, |v, &x| (v << 8) | u64::from(x))
}

/// Reads at a position without moving a shared file cursor.
#[cfg(windows)]
fn read_exact_at(file: &File, mut buf: &mut [u8], mut offset: u64) -> std::io::Result<()> {
    use std::os::windows::fs::FileExt;
    while !buf.is_empty() {
        let n = file.seek_read(buf, offset)?;
        if n == 0 {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
        buf = &mut buf[n..];
        offset += n as u64;
    }
    Ok(())
}

#[cfg(unix)]
fn read_exact_at(file: &File, buf: &mut [u8], offset: u64) -> std::io::Result<()> {
    std::os::unix::fs::FileExt::read_exact_at(file, buf, offset)
}
