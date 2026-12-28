//! Points as records of fixed length: PLY, PCD and what LAS files hold.

use super::text::{is_intensity, skip_lines, Between, Lines};
use super::{lzf, read_at, Body, Cloud, Kind, Part, Raw};
use crate::error::{Context, Error, Result};
use crate::manifest::Pose;
use std::fs::{self, File};
use std::io::{BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

/// Points that are read at once.
pub(super) const PIECE: u64 = 1 << 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Num {
    I8,
    U8,
    I16,
    U16,
    I32,
    U32,
    F32,
    F64,
}

impl Num {
    fn size(self) -> usize {
        match self {
            Num::I8 | Num::U8 => 1,
            Num::I16 | Num::U16 => 2,
            Num::I32 | Num::U32 | Num::F32 => 4,
            Num::F64 => 8,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Num::F32 => "32-bit float",
            Num::F64 => "64-bit float",
            _ => "integer",
        }
    }

    /// The value of white if colors are stored like this.
    fn white(self) -> Option<f32> {
        (self == Num::U8).then_some(255.0)
    }
}

/// A number in a record.
#[derive(Clone, Copy, Debug)]
pub(super) struct Field {
    pub at: usize,
    pub num: Num,
}

impl Field {
    #[inline]
    fn get(self, record: &[u8], big: bool) -> f64 {
        fn part<const N: usize>(record: &[u8], at: usize, big: bool) -> [u8; N] {
            let mut b = [0; N];
            if let Some(from) = record.get(at..at + N) {
                b.copy_from_slice(from);
            }
            if big {
                b.reverse();
            }
            b
        }
        let at = self.at;
        match self.num {
            Num::I8 => f64::from(part::<1>(record, at, big)[0] as i8),
            Num::U8 => f64::from(part::<1>(record, at, big)[0]),
            Num::I16 => f64::from(i16::from_le_bytes(part(record, at, big))),
            Num::U16 => f64::from(u16::from_le_bytes(part(record, at, big))),
            Num::I32 => f64::from(i32::from_le_bytes(part(record, at, big))),
            Num::U32 => f64::from(u32::from_le_bytes(part(record, at, big))),
            Num::F32 => f64::from(f32::from_le_bytes(part(record, at, big))),
            Num::F64 => f64::from_le_bytes(part(record, at, big)),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) enum Rgb {
    Three([Field; 3]),
    /// Blue, green and red bytes, one after the other.
    Packed(usize),
}

/// What is where in a record.
#[derive(Clone, Debug)]
pub(super) struct Layout {
    pub xyz: [Field; 3],
    /// Position = number x scale + offset.
    pub scale: [f64; 3],
    pub offset: [f64; 3],
    pub rgb: Option<Rgb>,
    pub intensity: Option<Field>,
    /// Byte and bits that mark a point as deleted.
    pub deleted: Option<(usize, u8)>,
    pub big: bool,
    pub length: usize,
}

impl Layout {
    #[inline]
    pub fn point(&self, record: &[u8]) -> Raw {
        let n = |f: Field| f.get(record, self.big);
        let raw = self.xyz.map(n);
        let rgb = match self.rgb {
            Some(Rgb::Three(c)) => c.map(|f| n(f) as f32),
            Some(Rgb::Packed(at)) => match record.get(at..at + 4) {
                Some(&[b, g, r, _]) if !self.big => [r, g, b].map(f32::from),
                Some(&[_, r, g, b]) => [r, g, b].map(f32::from),
                _ => [0.0; 3],
            },
            None => [0.0; 3],
        };
        let is_deleted = |(at, bits): (usize, u8)| record.get(at).is_some_and(|b| b & bits != 0);
        Raw {
            at: [0, 1, 2].map(|i| raw[i] * self.scale[i] + self.offset[i]),
            rgb,
            intensity: self.intensity.map_or(0.0, |f| n(f) as f32),
            valid: !self.deleted.is_some_and(is_deleted),
            broken: false,
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Records {
    pub(super) start: u64,
    pub(super) count: u64,
    pub(super) layout: Layout,
    /// Place and size of each number, if all of the first come before all of
    /// the second. Empty if the numbers of a point are together.
    pub(super) columns: Vec<(usize, usize)>,
}

impl Records {
    pub fn pieces(&self) -> u64 {
        self.count.div_ceil(PIECE)
    }

    pub fn read(
        &self,
        file: &mut File,
        piece: u64,
        few: Option<usize>,
        each: &mut impl FnMut(Raw),
    ) -> Result<()> {
        let first = piece * PIECE;
        let mut n = PIECE.min(self.count - first) as usize;
        n = few.map_or(n, |few| n.min(few));
        let length = self.layout.length;
        let mut bytes = vec![0; n * length];
        if self.columns.is_empty() {
            read_at(file, &mut bytes, self.start + first * length as u64)?;
        }
        for &(at, size) in &self.columns {
            let mut column = vec![0; n * size];
            let place = self.start + at as u64 * self.count + first * size as u64;
            read_at(file, &mut column, place)?;
            for (record, v) in bytes
                .chunks_exact_mut(length)
                .zip(column.chunks_exact(size))
            {
                record[at..at + size].copy_from_slice(v);
            }
        }
        bytes
            .chunks_exact(length)
            .for_each(|r| each(self.layout.point(r)));
        Ok(())
    }
}

/// Fails if a file is too short for its points.
pub(super) fn check_length(path: &Path, start: u64, count: u64, length: usize) -> Result<()> {
    let there = fs::metadata(path)
        .context(|| "cannot read the scan file's size".into())?
        .len();
    let held = there.saturating_sub(start) / length.max(1) as u64;
    if held < count {
        return Err(Error::Input(format!(
            "the file states {count} points but holds {held}"
        )));
    }
    Ok(())
}

/// The first lines of a file, until one of them is `last`. Also returns where
/// the next one begins.
fn header(path: &Path, is_last: impl Fn(&str) -> bool) -> Result<(Vec<String>, u64)> {
    const LONGEST: u64 = 1 << 20;
    let bad = || Error::Input("the start of this file is damaged".into());
    let mut start = Vec::new();
    File::open(path)
        .and_then(|f| f.take(LONGEST).read_to_end(&mut start))
        .context(|| "cannot open the scan file".into())?;
    let mut lines = Vec::new();
    let mut at = 0;
    for line in start.split_inclusive(|b| *b == b'\n') {
        at += line.len() as u64;
        let line = String::from_utf8_lossy(line).trim().to_owned();
        let done = is_last(&line);
        lines.push(line);
        if done {
            return Ok((lines, at));
        }
    }
    Err(bad())
}

/// A named number of each point.
struct Column {
    name: String,
    field: Field,
}

fn field(columns: &[Column], names: &[&str]) -> Option<Field> {
    let is_it = |c: &&Column| names.iter().any(|n| c.name.eq_ignore_ascii_case(n));
    columns.iter().find(is_it).map(|c| c.field)
}

fn three(columns: &[Column], names: [&[&str]; 3]) -> Option<[Field; 3]> {
    let [Some(a), Some(b), Some(c)] = names.map(|n| field(columns, n)) else {
        return None;
    };
    Some([a, b, c])
}

/// Layout of PLY and PCD records.
fn layout(columns: &[Column], big: bool, length: usize) -> Result<Layout> {
    let Some(xyz) = three(columns, [&["x"], &["y"], &["z"]]) else {
        return Err(Error::Input(
            "the points of this file have no x, y and z".into(),
        ));
    };
    let rgb = three(
        columns,
        [
            &["red", "r", "diffuse_red"],
            &["green", "g", "diffuse_green"],
            &["blue", "b", "diffuse_blue"],
        ],
    );
    let packed = field(columns, &["rgb", "rgba"]).filter(|f| f.num.size() == 4);
    let intensity = columns.iter().find(|c| is_intensity(&c.name));
    Ok(Layout {
        xyz,
        scale: [1.0; 3],
        offset: [0.0; 3],
        rgb: rgb.map(Rgb::Three).or(packed.map(|f| Rgb::Packed(f.at))),
        intensity: intensity.map(|c| c.field),
        deleted: None,
        big,
        length,
    })
}

/// A file with a single scan.
fn cloud(path: &Path, kind: Kind, storage: String, body: Body, points: u64) -> Cloud {
    let (color, white, intensity, byte) = match &body {
        Body::Records(r) => {
            let white = match r.layout.rgb {
                Some(Rgb::Three([f, ..])) => f.num.white(),
                Some(Rgb::Packed(_)) => Some(255.0),
                None => None,
            };
            let byte = r.layout.intensity.is_some_and(|f| f.num == Num::U8);
            (
                r.layout.rgb.is_some(),
                white,
                r.layout.intensity.is_some(),
                byte,
            )
        }
        Body::Lines(l) => {
            let packed = l.packed_rgb.map(|_| 255.0);
            (
                l.rgb.is_some() || packed.is_some(),
                packed,
                l.intensity.is_some(),
                false,
            )
        }
        Body::Laz(_) => (false, None, false, false),
    };
    Cloud {
        kind,
        path: path.to_owned(),
        meters: None,
        storage,
        parts: vec![Part {
            name: None,
            points,
            stated: true,
            turn: None,
            pose: None,
            has_color: color,
            has_intensity: intensity,
            warnings: vec![],
            body,
            white,
            range: byte.then_some([0.0, 255.0]),
        }],
        packed: None,
    }
}

/// The same columns, one number after the other in a line of text.
fn as_lines(columns: &[Column], layout: &Layout, start: u64, end: u64) -> Lines {
    let place = |f: Field| columns.iter().position(|c| c.field.at == f.at).unwrap_or(0);
    Lines {
        start,
        end,
        xyz: layout.xyz.map(place),
        rgb: match layout.rgb {
            Some(Rgb::Three(c)) => Some(c.map(place)),
            _ => None,
        },
        packed_rgb: match layout.rgb {
            Some(Rgb::Packed(at)) => columns.iter().position(|c| c.field.at == at),
            _ => None,
        },
        intensity: layout.intensity.map(place),
        between: Between::Blanks,
        decimal_comma: false,
        zero_is_none: false,
    }
}

fn lines_end(path: &Path, start: u64, count: u64) -> Result<u64> {
    skip_lines(path, start, count)?
        .ok_or_else(|| Error::Input(format!("the file ends too early: it states {count} points")))
}

pub(super) fn open_ply(path: &Path) -> Result<Cloud> {
    let bad = |what: &str| Error::Input(format!("this PLY file cannot be read: {what}"));
    let (lines, mut start) = header(path, |l| l == "end_header")?;
    let mut format = "";
    // Number of points, and of the lines and bytes before them.
    let mut count = None;
    let (mut lines_before, mut bytes_before) = (0, 0);
    let mut columns: Vec<Column> = Vec::new();
    let mut length = 0;
    // Name, number and length of the element that is being described.
    let mut element: (String, u64, Option<usize>) = (String::new(), 0, Some(0));
    for line in &lines {
        let words: Vec<&str> = line.split_whitespace().collect();
        match words[..] {
            ["format", f, _] => format = f,
            ["element", name, n] => {
                let n: u64 = n.parse().map_err(|_| bad("a number is damaged"))?;
                if count.is_none() && !element.0.is_empty() {
                    lines_before += element.1;
                    let size = element.2;
                    bytes_before += match (size, format) {
                        (Some(size), _) => element.1 * size as u64,
                        (None, "ascii") => 0,
                        (None, _) => return Err(bad("lists come before its points")),
                    };
                }
                if name == "vertex" {
                    count = Some(n);
                }
                element = (name.to_owned(), n, Some(0));
            }
            ["property", "list", ..] => element.2 = None,
            ["property", kind, name] => {
                let num = match kind {
                    "char" | "int8" => Num::I8,
                    "uchar" | "uint8" => Num::U8,
                    "short" | "int16" => Num::I16,
                    "ushort" | "uint16" => Num::U16,
                    "int" | "int32" => Num::I32,
                    "uint" | "uint32" => Num::U32,
                    "float" | "float32" => Num::F32,
                    "double" | "float64" => Num::F64,
                    _ => return Err(bad("it has an unknown type of number")),
                };
                if element.0 == "vertex" {
                    let field = Field { at: length, num };
                    columns.push(Column {
                        name: name.to_owned(),
                        field,
                    });
                    length += num.size();
                }
                element.2 = element.2.map(|l| l + num.size());
            }
            _ => {}
        }
        // Later elements do not matter.
        if count.is_some() && element.0 == "vertex" && element.2.is_none() {
            return Err(bad("its points have lists"));
        }
    }
    let count = count.ok_or_else(|| bad("it has no points"))?;
    let big = match format {
        "ascii" | "binary_little_endian" => false,
        "binary_big_endian" => true,
        _ => return Err(bad("its format is unknown")),
    };
    let layout = layout(&columns, big, length)?;
    let number = layout.xyz[0].num.name();
    if format == "ascii" {
        start = lines_end(path, start, lines_before)?;
        let end = lines_end(path, start, count)?;
        let body = Body::Lines(as_lines(&columns, &layout, start, end));
        return Ok(cloud(path, Kind::Ply, "xyz, text".into(), body, count));
    }
    start += bytes_before;
    check_length(path, start, count, length)?;
    let body = Body::Records(Records {
        start,
        count,
        layout,
        columns: vec![],
    });
    Ok(cloud(
        path,
        Kind::Ply,
        format!("xyz, {number}"),
        body,
        count,
    ))
}

/// Points of a PCD file that are compressed all together.
#[derive(Clone, Debug)]
pub(super) struct Packed {
    start: u64,
    size: u32,
    unpacked: u32,
}

impl Packed {
    /// Writes the points out as they were, and returns where.
    pub fn write(&self, from: &Path, folder: &Path) -> Result<PathBuf> {
        let to = folder.join("unpacked.tmp");
        // Left from an earlier run: only whole ones have the right length.
        if fs::metadata(&to).is_ok_and(|m| m.len() == u64::from(self.unpacked)) {
            return Ok(to);
        }
        let part = folder.join("unpacking.tmp");
        let what = || "cannot unpack the points".to_owned();
        let mut file = File::open(from).context(what)?;
        file.seek(SeekFrom::Start(self.start)).context(what)?;
        let packed = file.take(u64::from(self.size));
        let mut out = BufWriter::new(File::create(&part).context(what)?);
        lzf::unpack(packed, &mut out, u64::from(self.unpacked)).context(what)?;
        out.flush().context(what)?;
        drop(out);
        fs::rename(&part, &to).context(what)?;
        Ok(to)
    }
}

pub(super) fn open_pcd(path: &Path) -> Result<Cloud> {
    let bad = |what: &str| Error::Input(format!("this PCD file cannot be read: {what}"));
    let (lines, start) = header(path, |l| l.starts_with("DATA "))?;
    let words = |key: &str| -> Vec<&str> {
        let line = lines
            .iter()
            .find(|l| l.split_whitespace().next() == Some(key));
        line.map_or(vec![], |l| l.split_whitespace().skip(1).collect())
    };
    let whole = |key: &str| -> Result<Vec<usize>> {
        let all: std::result::Result<_, _> = words(key).iter().map(|w| w.parse()).collect();
        all.map_err(|_| bad("a number is damaged"))
    };
    let names = match words("FIELDS") {
        n if n.is_empty() => words("COLUMNS"),
        n => n,
    };
    let (sizes, types) = (whole("SIZE")?, words("TYPE"));
    let mut counts = whole("COUNT")?;
    if counts.is_empty() {
        counts = vec![1; names.len()];
    }
    if names.is_empty() || [sizes.len(), types.len(), counts.len()] != [names.len(); 3] {
        return Err(bad("its fields are not described well"));
    }
    let points = match whole("POINTS")?[..] {
        [n] => n,
        _ => whole("WIDTH")?.iter().product::<usize>() * whole("HEIGHT")?.iter().product::<usize>(),
    } as u64;
    let mut columns = Vec::new();
    // Place and size of each number.
    let mut all = Vec::new();
    let mut length = 0;
    for (((name, size), kind), count) in names.iter().zip(&sizes).zip(&types).zip(&counts) {
        let num = match (*kind, size) {
            ("F", 4) => Num::F32,
            ("F", 8) => Num::F64,
            ("I", 1) => Num::I8,
            ("I", 2) => Num::I16,
            ("I", 4) => Num::I32,
            ("U", 1) => Num::U8,
            ("U", 2) => Num::U16,
            ("U", 4) => Num::U32,
            // Not needed for anything here.
            (_, 8) => Num::F64,
            _ => return Err(bad("it has an unknown type of number")),
        };
        for k in 0..*count {
            let name = if k == 0 { *name } else { "" };
            columns.push(Column {
                name: name.to_owned(),
                field: Field {
                    at: length + k * size,
                    num,
                },
            });
        }
        all.push((length, size * count));
        length += size * count;
    }
    let layout = layout(&columns, false, length)?;
    let number = layout.xyz[0].num.name();
    let mut packed = None;
    let (storage, body) = match words("DATA")[..] {
        ["ascii"] => {
            let end = lines_end(path, start, points)?;
            let lines = as_lines(&columns, &layout, start, end);
            ("xyz, text".to_owned(), Body::Lines(lines))
        }
        ["binary"] => {
            check_length(path, start, points, length)?;
            let records = Records {
                start,
                count: points,
                layout,
                columns: vec![],
            };
            (format!("xyz, {number}"), Body::Records(records))
        }
        ["binary_compressed"] => {
            let mut sizes = [0; 8];
            let mut file = File::open(path).context(|| "cannot open the scan file".into())?;
            read_at(&mut file, &mut sizes, start)?;
            let [a, b, c, d, e, f, g, h] = sizes;
            let (size, unpacked) = (
                u32::from_le_bytes([a, b, c, d]),
                u32::from_le_bytes([e, f, g, h]),
            );
            if u64::from(unpacked) != points * length as u64 {
                return Err(bad("the number of its points does not fit its size"));
            }
            check_length(path, start + 8, u64::from(size), 1)?;
            packed = Some(Packed {
                start: start + 8,
                size,
                unpacked,
            });
            // Only what is needed is read later.
            let used: Vec<usize> = [
                Some(layout.xyz[0].at),
                Some(layout.xyz[1].at),
                Some(layout.xyz[2].at),
            ]
            .into_iter()
            .chain([layout.intensity.map(|f| f.at)])
            .chain(match layout.rgb {
                Some(Rgb::Three(c)) => c.map(|f| Some(f.at)).to_vec(),
                Some(Rgb::Packed(at)) => vec![Some(at)],
                None => vec![],
            })
            .flatten()
            .collect();
            let holds =
                |(at, size): &(usize, usize)| used.iter().any(|u| (*at..at + size).contains(u));
            all.retain(holds);
            let records = Records {
                start: 0,
                count: points,
                layout,
                columns: all,
            };
            (format!("xyz, {number}, compressed"), Body::Records(records))
        }
        _ => return Err(bad("the way its points are stored is unknown")),
    };
    let mut cloud = cloud(path, Kind::Pcd, storage, body, points);
    cloud.packed = packed;
    // Seven zeros and a one say nothing.
    let view: Vec<f64> = words("VIEWPOINT")
        .iter()
        .filter_map(|w| w.parse().ok())
        .collect();
    if let ([x, y, z, w, a, b, c], Some(part)) = (&view[..], cloud.parts.first_mut()) {
        let norm = (w * w + a * a + b * b + c * c).sqrt();
        if [x, y, z].iter().any(|v| **v != 0.0) && norm > 1e-6 && norm.is_finite() {
            part.pose = Some(Pose {
                translation: [*x, *y, *z],
                rotation: [*w, *a, *b, *c].map(|v| v / norm),
            });
        }
    }
    Ok(cloud)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn numbers_are_read_either_way_round() {
        let f = |num| Field { at: 1, num };
        let little = [9, 0x34, 0x12, 0, 0, 0, 0, 0, 0];
        let big = [9, 0x12, 0x34, 0, 0, 0, 0, 0, 0];
        assert_eq!(f(Num::U16).get(&little, false), 4660.0);
        assert_eq!(f(Num::U16).get(&big, true), 4660.0);
        let mut b = vec![9];
        b.extend((-2.5f64).to_be_bytes());
        assert_eq!(f(Num::F64).get(&b, true), -2.5);
        assert_eq!(f(Num::I8).get(&[0, 0xFF], false), -1.0);
        // Too short is no reason to stop.
        assert_eq!(f(Num::F64).get(&[1, 2], false), 0.0);
    }
}
