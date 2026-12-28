//! Unpacks LZF, the compression of PCD files, without holding all of it.

use std::io::{BufReader, Error, ErrorKind, Read, Result, Write};

/// How far back a repeat can reach.
const REACH: usize = 1 << 13;
const FLUSH: usize = 1 << 20;

/// Unpacks everything from `from`, which has to give exactly `size` bytes.
pub(super) fn unpack(from: impl Read, to: &mut impl Write, size: u64) -> Result<()> {
    let damaged = || Error::new(ErrorKind::InvalidData, "the compressed points are damaged");
    let mut bytes = BufReader::with_capacity(1 << 20, from).bytes();
    let mut out: Vec<u8> = Vec::with_capacity(FLUSH + 512);
    let mut written = 0u64;
    while let Some(first) = bytes.next() {
        let first = usize::from(first?);
        let mut next = || bytes.next().unwrap_or_else(|| Err(damaged()));
        if first < 32 {
            for _ in 0..=first {
                out.push(next()?);
            }
        } else {
            let mut length = first >> 5;
            if length == 7 {
                length += usize::from(next()?);
            }
            let back = ((first & 31) << 8 | usize::from(next()?)) + 1;
            let start = out.len().checked_sub(back).ok_or_else(damaged)?;
            // One by one, as a repeat can overlap itself.
            for i in start..start + length + 2 {
                out.push(out[i]);
            }
        }
        if out.len() >= FLUSH {
            let ready = out.len() - REACH;
            to.write_all(&out[..ready])?;
            written += ready as u64;
            out.drain(..ready);
            if written > size {
                return Err(damaged());
            }
        }
    }
    to.write_all(&out)?;
    written += out.len() as u64;
    if written == size {
        Ok(())
    } else {
        Err(damaged())
    }
}

/// Packs so simply that `unpack` can be tested: repeats of what came exactly
/// `back` bytes before, and the rest as it is.
#[cfg(test)]
pub(super) fn pack(data: &[u8], back: usize) -> Vec<u8> {
    let mut out = Vec::new();
    let mut plain: Vec<u8> = Vec::new();
    let flush = |plain: &mut Vec<u8>, out: &mut Vec<u8>| {
        for part in plain.chunks(32) {
            out.push(part.len() as u8 - 1);
            out.extend_from_slice(part);
        }
        plain.clear();
    };
    let mut i = 0;
    while i < data.len() {
        let same = |k: usize| i >= back && i + k < data.len() && data[i + k] == data[i + k - back];
        let length = (0..264).take_while(|k| same(*k)).count();
        if length < 3 {
            plain.push(data[i]);
            i += 1;
            continue;
        }
        flush(&mut plain, &mut out);
        let (l, b) = (length - 2, back - 1);
        if l < 7 {
            out.push((l << 5 | b >> 8) as u8);
        } else {
            out.push((7 << 5 | b >> 8) as u8);
            out.push((l - 7) as u8);
        }
        out.push(b as u8);
        i += length;
    }
    flush(&mut plain, &mut out);
    out
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn what_was_packed_comes_back() {
        // Longer than what is held at a time, with long and short repeats.
        let data: Vec<u8> = (0..3_000_000u32)
            .map(|i| {
                if i % 1000 < 900 {
                    (i / 3000) as u8
                } else {
                    ((i * 7919) >> 5) as u8
                }
            })
            .collect();
        for back in [1, 4, 8192] {
            let packed = pack(&data, back);
            let mut out = Vec::new();
            unpack(&packed[..], &mut out, data.len() as u64).unwrap();
            assert!(out == data, "{back}");
            assert!(unpack(&packed[..], &mut Vec::new(), 5).is_err());
            let cut = &packed[..packed.len() / 2];
            assert!(unpack(cut, &mut Vec::new(), data.len() as u64).is_err());
        }
        // A repeat of something before the start.
        assert!(unpack(&[0x20, 0x05][..], &mut Vec::new(), 3).is_err());
    }
}
