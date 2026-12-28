//! Tile grid, the 12-byte point record and the tile file format.
//!
//! A tile is a 4 m cube. Each point stores its offset inside the tile as three
//! `u16` counts of 0.1 mm, so the tile key and the record together give the
//! full position.
//!
//! Tile file, little-endian:
//!
//! | Bytes | Content |
//! |---|---|
//! | 0..8 | magic `S2PTILE3` |
//! | 8..12 | record size (`u32`, 12) |
//! | 12..24 | tile key x, y, z (`i32`) |
//! | 24..32 | point count (`u64`) |
//! | 32..40 | checksum: wrapping sum of [`record_hash`] |
//! | 40..52 | lowest and highest stored x, y, z (`u16`) |
//! | 52..64 | zero |
//! | 64..256 | points per item type (48 x `u32`), indexed by [`ItemType::code`] |
//! | 256.. | records |
//!
//! Tiles with the magic `S2PTILE2` are read too. They have 24 x `u64` instead.
//!
//! Records are grouped by item type in code order, so one type can be read
//! without the rest. Within a group they are in random order, so the first N
//! are a fair sample of it: a viewer can draw a coarse version of any type by
//! reading only the start of its group.

use crate::error::{Context, Error, Result};
use crate::items::{ItemType, MAX_ITEM_TYPES};
use crate::rng::mix;
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::time::SystemTime;

/// Stored units per meter (0.1 mm).
pub const UNITS_PER_M: f64 = 10_000.0;
/// Tile edge in stored units.
pub const TILE_UNITS: i64 = 40_000;
/// Tile edge in meters.
pub const TILE_SIZE_M: f64 = TILE_UNITS as f64 / UNITS_PER_M;
/// Points further than this from the origin are rejected as scanner errors.
pub const MAX_RANGE_M: f64 = 100_000.0;

pub const RECORD_BYTES: usize = 12;
pub const HEADER_BYTES: usize = 256;
const ITEMS_AT: usize = 64;
const MAGIC: &[u8; 8] = b"S2PTILE3";
const MAGIC_2: &[u8; 8] = b"S2PTILE2";
const ITEM_TYPES_2: usize = 24;

/// One stored point.
pub type RawRecord = [u8; RECORD_BYTES];

#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
pub struct TileKey {
    pub x: i32,
    pub y: i32,
    pub z: i32,
}

impl TileKey {
    pub fn file_name(&self) -> String {
        format!("t_{}_{}_{}.s2ptile", self.x, self.y, self.z)
    }

    /// The tile that holds a place, given relative to the origin shift.
    pub fn at(p: [f64; 3]) -> Self {
        let [x, y, z] = p.map(|v| (v / TILE_SIZE_M).floor() as i32);
        Self { x, y, z }
    }

    /// Lowest corner of the tile, relative to the origin shift.
    pub fn corner(&self) -> [f64; 3] {
        [self.x, self.y, self.z].map(|v| f64::from(v) * TILE_SIZE_M)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PointRecord {
    /// Offset inside the tile, in 0.1 mm.
    pub pos: [u16; 3],
    /// Index of the scan the point came from.
    pub scan: u16,
    pub rgb: [u8; 3],
    pub intensity: u8,
}

impl PointRecord {
    #[inline]
    pub fn to_bytes(self) -> RawRecord {
        let [x, y, z] = self.pos.map(u16::to_le_bytes);
        let s = self.scan.to_le_bytes();
        let [r, g, b] = self.rgb;
        [
            x[0],
            x[1],
            y[0],
            y[1],
            z[0],
            z[1],
            s[0],
            s[1],
            r,
            g,
            b,
            self.intensity,
        ]
    }

    #[inline]
    pub fn from_bytes(b: &RawRecord) -> Self {
        Self {
            pos: [
                u16::from_le_bytes([b[0], b[1]]),
                u16::from_le_bytes([b[2], b[3]]),
                u16::from_le_bytes([b[4], b[5]]),
            ],
            scan: u16::from_le_bytes([b[6], b[7]]),
            rgb: [b[8], b[9], b[10]],
            intensity: b[11],
        }
    }

    /// Position relative to the origin shift, in meters.
    pub fn position(&self, key: TileKey) -> [f64; 3] {
        let c = key.corner();
        [0, 1, 2].map(|i| c[i] + f64::from(self.pos[i]) / UNITS_PER_M)
    }
}

/// Finds the tile and in-tile offset of a position relative to the origin
/// shift. Returns `None` if it is not a number or absurdly far away.
#[inline]
pub fn locate(local: [f64; 3]) -> Option<(TileKey, [u16; 3])> {
    let mut key = [0i32; 3];
    let mut pos = [0u16; 3];
    for i in 0..3 {
        if !local[i].is_finite() || local[i].abs() > MAX_RANGE_M {
            return None;
        }
        // Round first, then split: a point can never land outside its tile.
        let units = (local[i] * UNITS_PER_M).round() as i64;
        key[i] = units.div_euclid(TILE_UNITS) as i32;
        pos[i] = units.rem_euclid(TILE_UNITS) as u16;
    }
    let [x, y, z] = key;
    Some((TileKey { x, y, z }, pos))
}

/// Fingerprint of a record in its tile. Summed over many records it reveals
/// lost, duplicated, altered or misplaced points regardless of their order.
#[inline]
pub fn record_hash(key: TileKey, r: &RawRecord) -> u64 {
    let lo = u64::from_le_bytes([r[0], r[1], r[2], r[3], r[4], r[5], r[6], r[7]]);
    let hi = u64::from(u32::from_le_bytes([r[8], r[9], r[10], r[11]]));
    let k = (key.x as u32 as u64) ^ ((key.y as u32 as u64) << 21) ^ ((key.z as u32 as u64) << 42);
    mix(mix(lo ^ k.wrapping_mul(0x9E37_79B9_7F4A_7C15)) ^ hi)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TileHeader {
    pub key: TileKey,
    pub count: u64,
    pub checksum: u64,
    pub min: [u16; 3],
    pub max: [u16; 3],
    /// Points per item type, indexed by code.
    pub items: [u64; MAX_ITEM_TYPES],
}

impl TileHeader {
    /// Position of the first record of a type, counted in records.
    pub fn group_start(&self, item: ItemType) -> u64 {
        self.items[..item.code()].iter().sum()
    }

    pub fn to_bytes(self) -> [u8; HEADER_BYTES] {
        let mut b = [0u8; HEADER_BYTES];
        b[0..8].copy_from_slice(MAGIC);
        b[8..12].copy_from_slice(&(RECORD_BYTES as u32).to_le_bytes());
        b[12..16].copy_from_slice(&self.key.x.to_le_bytes());
        b[16..20].copy_from_slice(&self.key.y.to_le_bytes());
        b[20..24].copy_from_slice(&self.key.z.to_le_bytes());
        b[24..32].copy_from_slice(&self.count.to_le_bytes());
        b[32..40].copy_from_slice(&self.checksum.to_le_bytes());
        for i in 0..3 {
            b[40 + 2 * i..42 + 2 * i].copy_from_slice(&self.min[i].to_le_bytes());
            b[46 + 2 * i..48 + 2 * i].copy_from_slice(&self.max[i].to_le_bytes());
        }
        for (i, n) in self.items.iter().enumerate() {
            let at = ITEMS_AT + 4 * i;
            // Billions of points in 4 m cannot happen. If they do, the sum
            // will not match and the tile is refused.
            let n = u32::try_from(*n).unwrap_or(u32::MAX);
            b[at..at + 4].copy_from_slice(&n.to_le_bytes());
        }
        b
    }

    /// `None` if this is not a finished tile written by this version.
    pub fn from_bytes(b: &[u8; HEADER_BYTES]) -> Option<Self> {
        let u16_at = |i: usize| u16::from_le_bytes([b[i], b[i + 1]]);
        let u32_at = |i: usize| u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
        let u64_at = |i: usize| u64::from(u32_at(i)) | (u64::from(u32_at(i + 4)) << 32);
        if u32_at(8) != RECORD_BYTES as u32 {
            return None;
        }
        let count = u64_at(24);
        let items: [u64; MAX_ITEM_TYPES] = match &b[0..8] {
            m if m == MAGIC => std::array::from_fn(|i| u64::from(u32_at(ITEMS_AT + 4 * i))),
            m if m == MAGIC_2 => std::array::from_fn(|i| match i {
                0..ITEM_TYPES_2 => u64_at(ITEMS_AT + 8 * i),
                _ => 0,
            }),
            _ => return None,
        };
        let sum = items.iter().try_fold(0u64, |s, &n| s.checked_add(n));
        if sum != Some(count) {
            return None;
        }
        Some(Self {
            key: TileKey {
                x: u32_at(12) as i32,
                y: u32_at(16) as i32,
                z: u32_at(20) as i32,
            },
            count,

            checksum: u64_at(32),
            min: [u16_at(40), u16_at(42), u16_at(44)],
            max: [u16_at(46), u16_at(48), u16_at(50)],
            items,
        })
    }

    pub fn file_bytes(&self) -> u64 {
        HEADER_BYTES as u64 + self.count * RECORD_BYTES as u64
    }
}

/// Reads a tile front to back in bounded chunks.
pub struct TileReader {
    file: File,
    pub header: TileHeader,
    /// When this version of the tile was written. A tile that is written
    /// again can have the same header, but its points are in a new order.
    pub written: SystemTime,

    left: u64,
    buffer: Vec<u8>,
}

impl TileReader {
    const CHUNK_RECORDS: u64 = 65_536;

    pub fn open(path: &Path) -> Result<Self> {
        let name = || path.file_name().unwrap_or_default().to_string_lossy();
        let mut file = File::open(path).context(|| format!("cannot open tile {}", name()))?;
        let meta = file
            .metadata()
            .context(|| format!("cannot read size of tile {}", name()))?;
        let size = meta.len();
        let written = meta
            .modified()
            .context(|| format!("cannot read date of tile {}", name()))?;

        let mut head = [0u8; HEADER_BYTES];
        file.read_exact(&mut head)
            .context(|| format!("cannot read header of tile {}", name()))?;
        let header = TileHeader::from_bytes(&head)
            .ok_or_else(|| Error::Corrupt(format!("{} is not a finished tile", name())))?;
        if size != header.file_bytes() {
            return Err(Error::Corrupt(format!(
                "tile {} is {size} bytes, expected {}",
                name(),
                header.file_bytes()
            )));
        }
        Ok(Self {
            file,
            header,
            written,
            left: header.count,

            buffer: Vec::new(),
        })
    }

    /// Reads up to `count` records of one type, starting `skip` into its group.
    pub fn read_group(&mut self, item: ItemType, skip: u64, count: u64) -> Result<Vec<u8>> {
        let what = || format!("cannot read tile {}", self.header.key.file_name());
        let available = self.header.items[item.code()].saturating_sub(skip);
        let first = self.header.group_start(item) + skip;
        let at = HEADER_BYTES as u64 + first * RECORD_BYTES as u64;
        let mut bytes = vec![0u8; count.min(available) as usize * RECORD_BYTES];
        self.file.seek(SeekFrom::Start(at)).context(what)?;
        self.file.read_exact(&mut bytes).context(what)?;
        Ok(bytes)
    }

    /// Next chunk of records, or `None` at the end. Not to be mixed with
    /// `read_group`, which moves the position in the file.
    pub fn next_chunk(&mut self) -> Result<Option<&[RawRecord]>> {
        if self.left == 0 {
            return Ok(None);
        }
        let n = self.left.min(Self::CHUNK_RECORDS);
        self.buffer.resize(n as usize * RECORD_BYTES, 0);
        self.file
            .read_exact(&mut self.buffer)
            .context(|| format!("cannot read tile {}", self.header.key.file_name()))?;
        self.left -= n;
        Ok(Some(self.buffer.as_chunks().0))
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn record_bytes_round_trip() {
        let r = PointRecord {
            pos: [0, 39_999, 256],
            scan: 65_535,
            rgb: [1, 2, 3],
            intensity: 200,
        };
        assert_eq!(PointRecord::from_bytes(&r.to_bytes()), r);
    }

    #[test]
    fn header_round_trip() {
        let h = TileHeader {
            key: TileKey {
                x: -3,
                y: 0,
                z: i32::MAX,
            },
            count: 600,
            checksum: 0xDEAD_BEEF_0123_4567,
            min: [1, 2, 3],
            max: [4, 5, 39_999],
            items: std::array::from_fn(|i| if i < 3 { 100 * (i as u64 + 1) } else { 0 }),
        };
        assert_eq!(h.group_start(ItemType::Duct), 300);
        assert_eq!(h.group_start(ItemType::Floor), 600);

        assert_eq!(TileHeader::from_bytes(&h.to_bytes()), Some(h));
        // The same, as earlier versions wrote it.
        let mut old = h.to_bytes();
        old[..8].copy_from_slice(MAGIC_2);
        for (i, n) in h.items.iter().take(ITEM_TYPES_2).enumerate() {
            let at = ITEMS_AT + 8 * i;
            old[at..at + 8].copy_from_slice(&n.to_le_bytes());
        }
        assert_eq!(TileHeader::from_bytes(&old), Some(h));
        // More points of a type than fit.
        let mut many = h;
        many.items[5] = u64::from(u32::MAX) + 5;
        many.count += many.items[5];
        assert_eq!(TileHeader::from_bytes(&many.to_bytes()), None);
        assert_eq!(TileHeader::from_bytes(&[0; HEADER_BYTES]), None);
    }

    #[test]
    fn tile_edges_and_negatives() {
        let at = |v: f64| {
            let (k, p) = locate([v, 0.0, 0.0]).unwrap();
            (k.x, p[0])
        };
        assert_eq!(at(0.0), (0, 0));
        assert_eq!(at(3.9999), (0, 39_999));
        assert_eq!(at(4.0), (1, 0));
        // Rounds up into the next tile instead of overflowing this one.
        assert_eq!(at(3.999_97), (1, 0));
        assert_eq!(at(-0.0001), (-1, 39_999));
        assert_eq!(at(-0.000_04), (0, 0));
        assert_eq!(at(-4.0), (-1, 0));
        assert_eq!(at(-4.0001), (-2, 39_999));
    }

    #[test]
    fn positions_survive_within_half_a_unit() {
        for v in [0.0, 1.234_56, -987.654_321, 99_999.999_9, -0.000_05] {
            let p = [v, -v, v / 3.0];
            let (key, pos) = locate(p).unwrap();
            let r = PointRecord {
                pos,
                scan: 0,
                rgb: [0; 3],
                intensity: 0,
            };
            let q = r.position(key);
            for i in 0..3 {
                assert!((p[i] - q[i]).abs() <= 0.000_050_01, "{p:?} became {q:?}");
            }
        }
    }

    #[test]
    fn bad_positions_are_refused() {
        for v in [f64::NAN, f64::INFINITY, -1e30, 100_000.1] {
            assert!(locate([0.0, v, 0.0]).is_none());
        }
    }

    #[test]
    fn hash_notices_every_field_and_the_tile() {
        let key = TileKey { x: 1, y: 2, z: 3 };
        let base = [7u8; RECORD_BYTES];
        let h = record_hash(key, &base);
        for i in 0..RECORD_BYTES {
            let mut r = base;
            r[i] ^= 1;
            assert_ne!(record_hash(key, &r), h);
        }
        assert_ne!(record_hash(TileKey { x: 2, y: 1, z: 3 }, &base), h);
    }
}
