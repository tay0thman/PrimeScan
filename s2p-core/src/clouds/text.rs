//! Points as text, one in each line: PTS, PTX, plain text, and the text forms
//! of PLY and PCD.

use super::{read_at, Body, Cloud, Kind, Part, Raw};
use crate::error::{Error, Result};
use crate::geom::V3;
use crate::manifest::Pose;
use rayon::prelude::*;
use std::fs::{self, File};
use std::path::Path;

/// Bytes that are read at once.
const PIECE: u64 = 2 << 20;
/// A longer line is no point.
const LONGEST_LINE: usize = 1 << 16;
const MOST_FIELDS: usize = 24;

/// What stands between the numbers of a line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Between {
    /// Any number of blanks and tabs.
    Blanks,
    /// Exactly one of these.
    One(u8),
}

/// Lines of text, and which number in them is what.
#[derive(Clone, Debug)]
pub(crate) struct Lines {
    pub start: u64,
    pub end: u64,
    pub xyz: [usize; 3],
    pub rgb: Option<[usize; 3]>,
    /// Red, green and blue as one number.
    pub packed_rgb: Option<usize>,
    pub intensity: Option<usize>,
    pub between: Between,
    /// Whether numbers have a comma where others have a point.
    pub decimal_comma: bool,
    /// Whether 0 0 0 stands for a shot that did not come back.
    pub zero_is_none: bool,
}

impl Lines {
    pub fn pieces(&self) -> u64 {
        (self.end - self.start).div_ceil(PIECE)
    }

    /// Goes through the lines that begin in a piece.
    pub fn read(
        &self,
        file: &mut File,
        piece: u64,
        few: Option<usize>,
        each: &mut impl FnMut(Raw),
    ) -> Result<()> {
        let mut to = (self.start + (piece + 1) * PIECE).min(self.end);
        if let Some(few) = few {
            to = to.min(self.start + piece * PIECE + few as u64 * 128);
        }
        let text = lines_in(file, self.start, self.end, self.start + piece * PIECE, to)?;
        for line in text.split(|b| *b == b'\n') {
            if let Some(p) = self.point(line) {
                each(p);
            }
        }
        Ok(())
    }

    /// The point of a line. None if the line is empty, a remark, or the number
    /// of points to come.
    fn point(&self, line: &[u8]) -> Option<Raw> {
        let line = line.trim_ascii();
        if line.is_empty() || line[0] == b'#' || line.starts_with(b"//") {
            return None;
        }
        let mut f = [&[] as &[u8]; MOST_FIELDS];
        let n = split(line, self.between, &mut f);
        if n < 3 {
            let alone = n == 1 && line.iter().all(u8::is_ascii_digit);
            return (!alone).then_some(Raw::BROKEN);
        }
        let number = |i: usize| (i < n).then(|| parse(f[i], self.decimal_comma)).flatten();
        let color = |c: [usize; 3]| c.map(|i| number(i).unwrap_or(0.0) as f32);
        let [Some(x), Some(y), Some(z)] = self.xyz.map(number) else {
            return Some(Raw::BROKEN);
        };
        let rgb = match (self.rgb, self.packed_rgb) {
            (Some(c), _) => color(c),
            (None, Some(i)) => (i < n)
                .then(|| unpack_rgb(f[i]))
                .flatten()
                .unwrap_or_default(),
            _ => [0.0; 3],
        };
        Some(Raw {
            at: [x, y, z],
            rgb,
            intensity: self.intensity.and_then(number).unwrap_or(0.0) as f32,
            valid: !(self.zero_is_none && [x, y, z] == [0.0; 3]),
            broken: false,
        })
    }
}

/// The lines that begin from `from` on and before `to`, whole.
fn lines_in(file: &mut File, start: u64, end: u64, from: u64, to: u64) -> Result<Vec<u8>> {
    // One byte earlier, to see whether a line begins right here.
    let before = u64::from(from > start);
    let mut text = vec![0; (to - (from - before)) as usize];
    read_at(file, &mut text, from - before)?;
    let mut at = to;
    while at < end && text.last() != Some(&b'\n') {
        let mut more = [0; 256];
        let more = &mut more[..(end - at).min(256) as usize];
        read_at(file, more, at)?;
        at += more.len() as u64;
        let line_end = more.iter().position(|b| *b == b'\n');
        text.extend_from_slice(&more[..line_end.map_or(more.len(), |i| i + 1)]);
        if line_end.is_some() {
            break;
        }
        if text.len() as u64 > to - from + LONGEST_LINE as u64 {
            return Err(Error::Input(
                "the lines of this file are too long for points".into(),
            ));
        }
    }
    if before > 0 {
        // The line that was already going on belongs to the piece before.
        let first = text.iter().position(|b| *b == b'\n');
        text.drain(..first.map_or(text.len(), |i| i + 1));
    }
    Ok(text)
}

fn split<'a>(line: &'a [u8], between: Between, out: &mut [&'a [u8]; MOST_FIELDS]) -> usize {
    let mut n = 0;
    let mut add = |f: &'a [u8]| {
        if n < MOST_FIELDS {
            out[n] = f;
            n += 1;
        }
    };
    match between {
        Between::Blanks => line
            .split(u8::is_ascii_whitespace)
            .filter(|f| !f.is_empty())
            .for_each(&mut add),
        Between::One(c) => line
            .split(|b| *b == c)
            .map(|f| f.trim_ascii())
            .for_each(&mut add),
    }
    n
}

fn parse(field: &[u8], decimal_comma: bool) -> Option<f64> {
    let field = field.strip_prefix(b"\"").unwrap_or(field);
    let field = field.strip_suffix(b"\"").unwrap_or(field);
    if decimal_comma && field.contains(&b',') {
        let text = std::str::from_utf8(field).ok()?;
        return text.replace(',', ".").parse().ok();
    }
    std::str::from_utf8(field).ok()?.parse().ok()
}

/// Colors that PCD files have as one number: whole, or its bits read as those
/// of a float.
fn unpack_rgb(field: &[u8]) -> Option<[f32; 3]> {
    let text = std::str::from_utf8(field).ok()?;
    let bits = match text.parse::<u32>() {
        Ok(v) => v,
        Err(_) => text.parse::<f32>().ok()?.to_bits(),
    };
    let [b, g, r, _] = bits.to_le_bytes();
    Some([r, g, b].map(f32::from))
}

/// Place after the next `count` lines from `from` on. None if there are fewer.
pub(super) fn skip_lines(path: &Path, from: u64, count: u64) -> Result<Option<u64>> {
    if count == 0 {
        return Ok(Some(from));
    }
    let open = || File::open(path).map_err(|_| Error::Input("cannot open the scan file".into()));
    let end = open()?
        .metadata()
        .map_err(|_| Error::Input("cannot read the scan file's size".into()))?
        .len();
    let ahead = rayon::current_num_threads().max(1) as u64;
    let (mut at, mut left) = (from, count);
    while at < end {
        let pieces: Vec<u64> = (0..ahead)
            .map(|k| at + k * PIECE)
            .filter(|p| *p < end)
            .collect();
        let read = |p: &u64| -> Result<Vec<u8>> {
            let mut text = vec![0; PIECE.min(end - p) as usize];
            read_at(&mut open()?, &mut text, *p)?;
            Ok(text)
        };
        let counted: Result<Vec<u64>> = pieces
            .par_iter()
            .map(|p| Ok(read(p)?.iter().map(|b| u64::from(*b == b'\n')).sum()))
            .collect();
        for (p, n) in pieces.iter().zip(counted?) {
            if n >= left {
                let text = read(p)?;
                let ends = text.iter().enumerate().filter(|(_, b)| **b == b'\n');
                let last = ends.map(|(i, _)| i as u64).nth(left as usize - 1);
                return Ok(last.map(|i| p + i + 1));
            }
            left -= n;
        }
        at += ahead * PIECE;
    }
    // The last line may have no end.
    Ok((left == 1).then_some(end))
}

pub(super) fn open(path: &Path, kind: Kind) -> Result<Cloud> {
    let parts = if kind == Kind::Ptx {
        ptx_parts(path)?
    } else {
        vec![plain(path)?]
    };
    let columns = parts.first().map_or(0, |p: &Part| {
        3 + 3 * usize::from(p.has_color) + usize::from(p.has_intensity)
    });
    Ok(Cloud {
        kind,
        path: path.to_owned(),
        // PTX files are in meters by definition.
        meters: (kind == Kind::Ptx).then_some([1.0; 2]),
        storage: format!("xyz, text, {columns} numbers for each point"),
        parts,
        packed: None,
    })
}

/// A file with nothing but points, perhaps after a line with their number or
/// with names.
fn plain(path: &Path) -> Result<Part> {
    let bad = || Error::Input("no points can be recognized in this text file".into());
    let mut file = File::open(path).map_err(|_| Error::Input("cannot open the file".into()))?;
    let end = fs::metadata(path)
        .map_err(|_| Error::Input("cannot read the scan file's size".into()))?
        .len();
    let head = lines_in(&mut file, 0, end, 0, end.min(1 << 16))?;
    let mut start = 0;
    // A mark that some programs put in front of text.
    let skip = if head.starts_with(&[0xEF, 0xBB, 0xBF]) {
        3
    } else {
        0
    };
    let mut stated = None;
    let mut names = None;
    for line in head[skip..].split_inclusive(|b| *b == b'\n') {
        let text = line.trim_ascii();
        let remark = text.strip_prefix(b"//").or(text.strip_prefix(b"#"));
        let number = std::str::from_utf8(text)
            .ok()
            .and_then(|t| t.parse::<u64>().ok());
        let words = remark.unwrap_or(text).trim_ascii();
        let is_names = words.iter().any(u8::is_ascii_alphabetic) && !is_numbers(words);
        if is_names {
            names = Some(words.to_vec());
        } else if number.is_some() && start == 0 {
            stated = number;
        } else if !(text.is_empty() || remark.is_some()) {
            break;
        }
        start += line.len();
    }
    let start = (start + skip) as u64;
    if start >= end {
        return Err(bad());
    }
    // Lines from all over the file show what the columns are.
    const PLACES: u64 = 16;
    let mut some: Vec<Vec<u8>> = Vec::new();
    for k in 0..PLACES {
        let from = start + (end - start) / PLACES * k;
        let to = (from + (16 << 10)).min(end);
        let text = lines_in(&mut file, start, end, from, to)?;
        some.extend(text.split(|b| *b == b'\n').map(|l| l.trim_ascii().to_vec()));
    }
    some.retain(|l| !l.is_empty() && l[0] != b'#' && !l.starts_with(b"//"));
    let (lines, white) = columns(&some, names.as_deref()).ok_or_else(bad)?;
    let lines = Lines {
        start,
        end,
        ..lines
    };
    let bytes: usize = some.iter().map(|l| l.len() + 1).sum();
    let about = (end - start) as f64 / (bytes as f64 / some.len().max(1) as f64);
    Ok(Part {
        name: None,
        points: stated.unwrap_or(about.ceil() as u64),
        stated: stated.is_some(),
        turn: None,
        pose: None,
        has_color: lines.rgb.is_some(),
        has_intensity: lines.intensity.is_some(),
        warnings: vec![],
        body: Body::Lines(lines),
        white,
        range: None,
    })
}

fn is_numbers(line: &[u8]) -> bool {
    let is_break = |b: &u8| b.is_ascii_whitespace() || matches!(b, b',' | b';');
    let mut fields = line.split(is_break).filter(|f| !f.is_empty());
    fields.all(|f| parse(f, false).is_some())
}

/// Finds out from some lines what stands where. Also returns the value of
/// white if it is sure.
fn columns(some: &[Vec<u8>], names: Option<&[u8]>) -> Option<(Lines, Option<f32>)> {
    let has = |c: u8| some.iter().filter(|l| l.contains(&c)).count() * 2 > some.len();
    let (between, decimal_comma) = if has(b';') {
        (Between::One(b';'), has(b','))
    } else if has(b',') {
        // "1,5 2,5 3,5" has commas in its numbers, "1.5, 2.5, 3.5" between them.
        let in_numbers = has(b' ') && !has(b'.') || has(b'\t') && !has(b'.');
        let after_blank = some.iter().any(|l| l.windows(2).any(|w| w == b", "));
        match in_numbers && !after_blank {
            true => (Between::Blanks, true),
            false => (Between::One(b','), false),
        }
    } else {
        (Between::Blanks, false)
    };
    let mut fields = [&[] as &[u8]; MOST_FIELDS];
    // How many numbers most of them have.
    let mut count = [0; MOST_FIELDS + 1];
    for l in some {
        count[split(l, between, &mut fields)] += 1;
    }
    let n = (0..=MOST_FIELDS).max_by_key(|n| count[*n])?;
    let mut table: Vec<Vec<(f64, bool)>> = vec![vec![]; n];
    for l in some {
        if split(l, between, &mut fields) != n {
            continue;
        }
        let row: Option<Vec<f64>> = fields[..n]
            .iter()
            .map(|f| parse(f, decimal_comma))
            .collect();
        for (i, v) in row.into_iter().flatten().enumerate() {
            table[i].push((v, fields[i].iter().all(u8::is_ascii_digit)));
        }
    }
    let rows = table.first().map_or(0, Vec::len);
    if n < 3 || rows * 2 < some.len().max(1) {
        return None;
    }
    let is_byte = |i: usize| table[i].iter().all(|(v, whole)| *whole && *v <= 255.0);
    let is_share = |i: usize| table[i].iter().all(|(v, _)| (0.0..=1.0).contains(v));
    let is_part = |i: usize| table[i].iter().all(|(v, _)| (-1.0..=1.0).contains(v));
    let bytes = |i: usize| i + 3 <= n && (i..i + 3).all(is_byte);
    let shares = |i: usize| {
        let lit = |i: usize| table[i].iter().any(|(v, _)| *v > 0.0);
        i + 3 <= n && (i..i + 3).all(is_share) && (i..i + 3).any(lit)
    };
    let named = names.and_then(|names| by_name(names, n));
    let (xyz, rgb, intensity) = named.unwrap_or_else(|| {
        // The usual orders are X Y Z, then the intensity, then the color. With
        // the color first, the number after it is the intensity, unless a
        // direction follows.
        let (rgb, intensity) = if bytes(4) {
            (Some([4, 5, 6]), Some(3))
        } else if bytes(3) || n == 6 && shares(3) {
            let more = n == 7 || n == 8 || n > 9;
            let direction = n >= 9 && (6..9).all(is_part);
            (Some([3, 4, 5]), (more && !direction).then_some(6))
        } else if n == 7 && shares(4) {
            (Some([4, 5, 6]), Some(3))
        } else if n == 6 && (3..6).all(is_part) {
            (None, None)
        } else {
            (None, (n > 3).then_some(3))
        };
        ([0, 1, 2], rgb, intensity)
    });
    let white = rgb.and_then(|c| c.iter().all(|i| is_byte(*i)).then_some(255.0));
    let lines = Lines {
        start: 0,
        end: 0,
        xyz,
        rgb,
        packed_rgb: None,
        intensity,
        between,
        decimal_comma,
        zero_is_none: false,
    };
    Some((lines, white))
}

type Named = ([usize; 3], Option<[usize; 3]>, Option<usize>);

/// Columns from the line with their names, if it has as many as there are.
fn by_name(names: &[u8], n: usize) -> Option<Named> {
    let text = String::from_utf8_lossy(names).to_lowercase();
    let words: Vec<String> = text
        .split(|c: char| c.is_whitespace() || matches!(c, ',' | ';'))
        .map(|w| w.trim_matches('"'))
        // "x[m]" and "x(m)" are x.
        .map(|w| w.split(['[', '(']).next().unwrap_or(w).to_owned())
        .filter(|w| !w.is_empty())
        .collect();
    if words.len() != n {
        return None;
    }
    let find = |any: &[&str]| words.iter().position(|w| any.contains(&w.as_str()));
    let xyz = [
        find(&["x", "easting", "east", "e"])?,
        find(&["y", "northing", "north", "n"])?,
        find(&["z", "elevation", "elev", "height", "h"])?,
    ];
    let color = [
        find(&["r", "red"]),
        find(&["g", "green"]),
        find(&["b", "blue"]),
    ];
    let intensity = words.iter().position(|w| is_intensity(w));
    let rgb = match color {
        [Some(r), Some(g), Some(b)] => Some([r, g, b]),
        _ => None,
    };
    Some((xyz, rgb, intensity))
}

/// Whether a column or property of this name holds how much came back.
pub(super) fn is_intensity(name: &str) -> bool {
    let name = name.to_lowercase();
    let name = name.trim_start_matches("scalar_");
    matches!(
        name,
        "i" | "int" | "intensity" | "intensities" | "reflectance" | "reflectivity"
    )
}

/// The scans of a PTX file. Each has ten lines about itself, then a point for
/// every direction the scanner looked in.
fn ptx_parts(path: &Path) -> Result<Vec<Part>> {
    let end = fs::metadata(path)
        .map_err(|_| Error::Input("cannot read the scan file's size".into()))?
        .len();
    let mut file = File::open(path).map_err(|_| Error::Input("cannot open the file".into()))?;
    let mut parts: Vec<Part> = Vec::new();
    let mut at = 0;
    while at < end {
        let which = parts.len() + 1;
        let bad = || Error::Input(format!("scan {which} of the PTX file has no usable start"));
        let head = lines_in(&mut file, 0, end, at, (at + 4096).min(end))?;
        if head.iter().all(u8::is_ascii_whitespace) {
            break;
        }
        let mut length = 0;
        let mut rows: Vec<Vec<f64>> = Vec::new();
        for line in head.split_inclusive(|b| *b == b'\n').take(10) {
            length += line.len() as u64;
            let mut fields = [&[] as &[u8]; MOST_FIELDS];
            let n = split(line.trim_ascii(), Between::Blanks, &mut fields);
            let row: Option<Vec<f64>> = fields[..n].iter().map(|f| parse(f, false)).collect();
            rows.push(
                row.filter(|r| r.iter().all(|v| v.is_finite()))
                    .ok_or_else(bad)?,
            );
        }
        let widths: Vec<usize> = rows.iter().map(Vec::len).collect();
        if widths != [1, 1, 3, 3, 3, 3, 4, 4, 4, 4] {
            return Err(bad());
        }
        let points = rows[0][0] as u64 * rows[1][0] as u64;
        let start = at + length;
        let Some(stop) = skip_lines(path, start, points)? else {
            return Err(Error::Input(format!(
                "the PTX file ends too early: scan {which} states {points} points"
            )));
        };
        if points > 0 {
            let first = lines_in(&mut file, start, end, start, (start + 1024).min(stop))?;
            let mut fields = [&[] as &[u8]; MOST_FIELDS];
            let line = first.split(|b| *b == b'\n').next().unwrap_or_default();
            let n = split(line.trim_ascii(), Between::Blanks, &mut fields);
            if !(3..=MOST_FIELDS).contains(&n) {
                return Err(bad());
            }
            let v3 = |r: &[f64]| [r[0], r[1], r[2]];
            let columns = [v3(&rows[6]), v3(&rows[7]), v3(&rows[8])];
            parts.push(ptx_part(
                which,
                points,
                columns,
                v3(&rows[9]),
                v3(&rows[2]),
                n,
                start,
                stop,
            ));
        }
        at = stop;
    }
    Ok(parts)
}

#[allow(clippy::too_many_arguments)]
fn ptx_part(
    which: usize,
    points: u64,
    columns: [V3; 3],
    shift: V3,
    stood: V3,
    numbers: usize,
    start: u64,
    end: u64,
) -> Part {
    const NONE: [V3; 3] = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
    let mut warnings = Vec::new();
    let rotation = quaternion(&columns);
    if rotation.is_none() {
        warnings.push("the matrix of this scan is not a plain rotation".into());
    }
    let is_moved = columns != NONE || shift != [0.0; 3];
    Part {
        name: Some(format!("Scan {which}")),
        points,
        stated: true,
        turn: is_moved.then_some((columns, shift)),
        // The points of a scan that has been moved are seen from its origin.
        pose: Some(Pose {
            translation: if is_moved { shift } else { stood },
            rotation: rotation.unwrap_or([1.0, 0.0, 0.0, 0.0]),
        }),
        has_color: numbers >= 7,
        has_intensity: numbers >= 4,
        warnings,
        body: Body::Lines(Lines {
            start,
            end,
            xyz: [0, 1, 2],
            rgb: (numbers >= 7).then_some([4, 5, 6]),
            packed_rgb: None,
            intensity: (numbers >= 4).then_some(3),
            between: Between::Blanks,
            decimal_comma: false,
            zero_is_none: true,
        }),
        white: None,
        range: Some([0.0, 1.0]),
    }
}

/// Rotation as w, x, y, z of a matrix whose columns are given. None if it does
/// more than turn.
fn quaternion(c: &[V3; 3]) -> Option<[f64; 4]> {
    let dot = |a: &V3, b: &V3| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
    for i in 0..3 {
        for k in i..3 {
            let expected = f64::from(u8::from(i == k));
            if (dot(&c[i], &c[k]) - expected).abs() > 1e-3 {
                return None;
            }
        }
    }
    // m(row, column)
    let m = |r: usize, k: usize| c[k][r];
    let trace = m(0, 0) + m(1, 1) + m(2, 2);
    let q = if trace > 0.0 {
        let s = (trace + 1.0).sqrt() * 2.0;
        [
            s / 4.0,
            (m(2, 1) - m(1, 2)) / s,
            (m(0, 2) - m(2, 0)) / s,
            (m(1, 0) - m(0, 1)) / s,
        ]
    } else {
        let i = (0..3).max_by(|a, b| m(*a, *a).total_cmp(&m(*b, *b)))?;
        let (j, k) = ((i + 1) % 3, (i + 2) % 3);
        let s = (1.0 + m(i, i) - m(j, j) - m(k, k)).max(0.0).sqrt() * 2.0;
        if s < 1e-9 {
            return None;
        }
        let mut q = [0.0; 4];
        q[0] = (m(k, j) - m(j, k)) / s;
        q[1 + i] = s / 4.0;
        q[1 + j] = (m(j, i) + m(i, j)) / s;
        q[1 + k] = (m(k, i) + m(i, k)) / s;
        q
    };
    let norm = q.iter().map(|v| v * v).sum::<f64>().sqrt();
    // A mirror image is no turn.
    let is_turn = (norm - 1.0).abs() < 1e-2;
    is_turn.then(|| q.map(|v| v / norm))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn found(text: &str, names: Option<&str>) -> Option<(Lines, Option<f32>)> {
        let some: Vec<Vec<u8>> = text.lines().map(|l| l.as_bytes().to_vec()).collect();
        columns(&some, names.map(str::as_bytes))
    }

    fn what(text: &str, names: Option<&str>) -> (Option<[usize; 3]>, Option<usize>) {
        let (l, _) = found(text, names).unwrap();
        assert_eq!(l.xyz, [0, 1, 2]);
        (l.rgb, l.intensity)
    }

    #[test]
    fn columns_are_told_by_what_is_in_them() {
        assert_eq!(what("1.5 2 3\n4 5 6.25", None), (None, None));
        assert_eq!(what("1 2 3 -1200\n4 5 6 77", None), (None, Some(3)));
        // Intensity first, as in PTS files, and color first.
        let pts = "1 2 3 -1200 10 20 30\n4 5 6 77 200 210 220";
        assert_eq!(what(pts, None), (Some([4, 5, 6]), Some(3)));
        let low = "1 2 3 12 10 20 30\n4 5 6 77 200 210 220";
        assert_eq!(what(low, None), (Some([4, 5, 6]), Some(3)));
        let last = "1 2 3 10 20 30 0.25\n4 5 6 200 210 220 0.5";
        assert_eq!(what(last, None), (Some([3, 4, 5]), Some(6)));
        assert_eq!(what("1 2 3 10 20 30\n4 5 6 9 9 9", None).0, Some([3, 4, 5]));
        assert_eq!(
            what("1 2 3 0.1 0.2 0.3\n4 5 6 1 1 0", None).0,
            Some([3, 4, 5])
        );
        // A direction is no color.
        assert_eq!(what("1 2 3 0.1 -0.2 0.3\n4 5 6 1 0 0", None), (None, None));
        let all = "1 2 3 10 20 30 0.1 -0.2 0.3\n4 5 6 9 9 9 1 0 0";
        assert_eq!(what(all, None), (Some([3, 4, 5]), None));
        assert!(found("a b c\nd e f", None).is_none());
    }

    #[test]
    fn names_count_more_than_a_guess() {
        let text = "7,1,2,3,9,8,7\n8,4,5,6,1,2,3";
        let (l, white) = found(text, Some("Intensity,X[m],Y[m],Z[m],R,G,B")).unwrap();
        assert_eq!(
            (l.xyz, l.rgb, l.intensity),
            ([1, 2, 3], Some([4, 5, 6]), Some(0))
        );
        assert_eq!((l.between, white), (Between::One(b','), Some(255.0)));
    }

    #[test]
    fn commas_can_be_in_numbers_and_between_them() {
        let point = |text: &str| {
            let (l, _) = found(text, None).unwrap();
            l.point(text.lines().next().unwrap().as_bytes()).unwrap().at
        };
        assert_eq!(point("1,5 2,5 -3,5\n1,5 2,5 3,5"), [1.5, 2.5, -3.5]);
        assert_eq!(point("1,5;2,5;-3,5\n1,5;2,5;3,5"), [1.5, 2.5, -3.5]);
        assert_eq!(point("1.5, 2.5, -3.5\n1, 2, 3"), [1.5, 2.5, -3.5]);
        assert_eq!(point("1.5,2.5,-3.5\n1,2,3"), [1.5, 2.5, -3.5]);
        assert_eq!(point("1.5\t2.5\t-3.5\n1\t2\t3"), [1.5, 2.5, -3.5]);
    }

    #[test]
    fn matrices_become_rotations() {
        let (s, c) = 0.7f64.sin_cos();
        let turn = [[c, s, 0.0], [-s, c, 0.0], [0.0, 0.0, 1.0]];
        let q = quaternion(&turn).unwrap();
        assert!((q[0] - 0.35f64.cos()).abs() < 1e-12 && (q[3] - 0.35f64.sin()).abs() < 1e-12);
        let over = [[-1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, -1.0]];
        assert_eq!(
            quaternion(&over).unwrap().map(f64::abs),
            [0.0, 0.0, 1.0, 0.0]
        );
        let mirror = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, -1.0]];
        assert_eq!(quaternion(&mirror), None);
        assert_eq!(quaternion(&turn.map(|v| v.map(|x| 2.0 * x))), None);
    }
}
