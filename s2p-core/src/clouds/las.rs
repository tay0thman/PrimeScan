//! LAS and LAZ, the formats of aerial and mobile scanning. LAZ is the same with
//! compressed points, which the `laz` crate unpacks.

use super::records::{check_length, Field, Layout, Num, Records, Rgb, PIECE};
use super::{read_at, Batch, Body, Cloud, Kind, Part, Place, Raw, Unit};
use crate::error::{Context, Error, Result};
use laz::{LasZipDecompressor, LazVlr, ParLasZipDecompressor};
use rayon::prelude::*;
use std::fs::{self, File};
use std::io::{BufReader, Seek, SeekFrom};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::Path;

fn number<const N: usize>(b: &[u8], at: usize) -> [u8; N] {
    let mut out = [0; N];
    if let Some(from) = b.get(at..at + N) {
        out.copy_from_slice(from);
    }
    out
}

fn u16_at(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes(number(b, at))
}

fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(number(b, at))
}

fn u64_at(b: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(number(b, at))
}

fn f64_at(b: &[u8], at: usize) -> f64 {
    f64::from_le_bytes(number(b, at))
}

/// Additional data at the start or end of a file.
struct Extra {
    user: String,
    id: u16,
    data: Vec<u8>,
}

pub(super) fn open(path: &Path, kind: Kind) -> Result<Cloud> {
    let bad = |what: &str| Error::Input(format!("this {kind} file cannot be read: {what}"));
    let there = fs::metadata(path)
        .context(|| "cannot read the scan file's size".into())?
        .len();
    let mut file = File::open(path).context(|| "cannot open the scan file".into())?;
    let mut head = vec![0; there.min(375) as usize];
    read_at(&mut file, &mut head, 0)?;
    if head.len() < 227 {
        return Err(bad("it is too short"));
    }
    let version = [head[24], head[25]];
    let head_size = u64::from(u16_at(&head, 94));
    let start = u64::from(u32_at(&head, 96));
    let format = head[104] & 0x3F;
    let length = usize::from(u16_at(&head, 105));
    let has_long = version >= [1, 4] && head.len() >= 255 && head_size >= 255;
    let count = match u64_at(&head, 247) {
        n if has_long && n > 0 => n,
        _ => u64::from(u32_at(&head, 107)),
    };
    // Where the color is, if there is one, and how long a point is at least.
    let (rgb, shortest) = match format {
        0 => (None, 20),
        1 => (None, 28),
        2 => (Some(20), 26),
        3 => (Some(28), 34),
        4 => (None, 57),
        5 => (Some(28), 63),
        6 => (None, 30),
        7 => (Some(30), 36),
        8 => (Some(30), 38),
        9 => (None, 59),
        10 => (Some(30), 67),
        _ => return Err(bad(&format!("its point format {format} is unknown"))),
    };
    if length < shortest || start < head_size {
        return Err(bad("the description of its points is damaged"));
    }
    let extras = extras(&mut file, there, head_size, start, &head, has_long)?;
    let field = |at, num| Field { at, num };
    let color = |at: usize| [0, 2, 4].map(|i| field(at + i, Num::U16));
    let layout = Layout {
        xyz: [0, 4, 8].map(|at| field(at, Num::I32)),
        scale: [131, 139, 147].map(|at| f64_at(&head, at)),
        offset: [155, 163, 171].map(|at| f64_at(&head, at)),
        rgb: rgb.map(|at| Rgb::Three(color(at))),
        intensity: Some(field(12, Num::U16)),
        // "Withheld" points were deleted, but are still in the file.
        deleted: Some((15, if format < 6 { 0x80 } else { 0x04 })),
        big: false,
        length,
    };
    if !layout.scale.iter().all(|s| s.is_finite() && *s > 0.0) {
        return Err(bad("the scale of its positions is damaged"));
    }
    let (meters, warnings) = units(&extras)?;
    let storage = format!(
        "xyz, LAS {}.{}, point format {format}, steps of {}",
        version[0], version[1], layout.scale[0]
    );
    let has_color = layout.rgb.is_some();
    let body = if kind == Kind::Laz {
        let is_it = |e: &&Extra| e.user == LazVlr::USER_ID && e.id == LazVlr::RECORD_ID;
        let extra = extras.iter().find(is_it);
        let extra = extra.ok_or_else(|| bad("it does not say how it is compressed"))?;
        let vlr = LazVlr::from_buffer(&extra.data).map_err(|e| bad(&e.to_string()))?;
        if vlr.items_size() != length as u64 {
            return Err(bad("the description of its points is damaged"));
        }
        Body::Laz(Laz {
            start,
            count,
            layout,
            vlr,
        })
    } else {
        check_length(path, start, count, length)?;
        Body::Records(Records {
            start,
            count,
            layout,
            columns: vec![],
        })
    };
    Ok(Cloud {
        kind,
        path: path.to_owned(),
        meters,
        storage,
        parts: vec![Part {
            name: None,
            points: count,
            stated: true,
            turn: None,
            pose: None,
            has_color,
            // Every point has a place for it; whether it is used shows later.
            has_intensity: true,
            warnings,
            body,
            white: None,
            range: None,
        }],
        packed: None,
    })
}

/// What stands between the header and the points, and after the points.
fn extras(
    file: &mut File,
    there: u64,
    head_size: u64,
    start: u64,
    head: &[u8],
    has_long: bool,
) -> Result<Vec<Extra>> {
    /// Descriptions are short; the rest can be the shape of every laser pulse.
    const MOST: u64 = 4 << 20;
    let mut out = Vec::new();
    let mut go = |mut at: u64, end: u64, count: u32, long: bool| -> Result<()> {
        let own = if long { 60 } else { 54 };
        for _ in 0..count.min(10_000) {
            if at + own > end {
                break;
            }
            let mut b = vec![0; own as usize];
            read_at(file, &mut b, at)?;
            let size = match long {
                true => u64_at(&b, 20),
                false => u64::from(u16_at(&b, 20)),
            };
            at += own;
            if size > end.saturating_sub(at) {
                break;
            }
            let mut data = vec![0; size.min(MOST) as usize];
            read_at(file, &mut data, at)?;
            let user = b[2..18].split(|c| *c == 0).next().unwrap_or_default();
            out.push(Extra {
                user: String::from_utf8_lossy(user).trim().to_owned(),
                id: u16_at(&b, 18),
                data,
            });
            at += size;
        }
        Ok(())
    };
    go(head_size, start.min(there), u32_at(head, 100), false)?;
    if has_long {
        go(u64_at(head, 235), there, u32_at(head, 243), true)?;
    }
    Ok(out)
}

/// Meters per unit across and up, if the file says so.
fn units(extras: &[Extra]) -> Result<(Option<[f64; 2]>, Vec<String>)> {
    let of = |id| {
        let is_it = move |e: &&Extra| e.user == "LASF_Projection" && e.id == id;
        extras.iter().find(is_it).map(|e| &e.data[..])
    };
    let degrees = || {
        Error::Input(
            "the positions in this file are degrees on the Earth; export it in a local or \
             projected coordinate system"
                .into(),
        )
    };
    if let Some(text) = of(2112) {
        let text = text.split(|b| *b == 0).next().unwrap_or_default();
        if let Some(tree) = Wkt::read(&String::from_utf8_lossy(text)) {
            let across = tree.find(&["PROJCS", "PROJCRS", "PROJECTEDCRS", "LOCAL_CS", "ENGCRS"]);
            let across = across.and_then(Wkt::unit);
            let up = tree
                .find(&["VERT_CS", "VERTCRS", "VERTICALCRS"])
                .and_then(Wkt::unit);
            if let Some(across) = across {
                return Ok((Some([across, up.unwrap_or(across)]), vec![]));
            }
            let earth = [
                "GEOGCS",
                "GEOGCRS",
                "GEOGRAPHICCRS",
                "GEODCRS",
                "GEODETICCRS",
                "GEOCCS",
            ];
            if tree.find(&earth).is_some() && tree.find(&["PROJCS", "PROJCRS"]).is_none() {
                return Err(degrees());
            }
        }
    }
    let Some(keys) = of(34735) else {
        return Ok((None, vec![]));
    };
    let key = |wanted: u16| {
        let all = keys.as_chunks::<8>().0.iter().skip(1);
        let mut found = all.filter(|k| u16_at(*k, 0) == wanted && u16_at(*k, 2) == 0);
        found.next().map(|k| u16_at(k, 6))
    };
    let meters = |code: u16| match code {
        9001 => Some(Unit::Meter.meters()),
        9002 => Some(Unit::Foot.meters()),
        9003 => Some(Unit::SurveyFoot.meters()),
        _ => None,
    };
    if key(1024) == Some(2) {
        return Err(degrees());
    }
    let across = key(3076).and_then(meters);
    let up = key(4099).and_then(meters);
    let warning = match (across, key(3072)) {
        (None, Some(code)) if code != 32767 => vec![format!(
            "the file only names its coordinate system (EPSG {code}), not its units"
        )],
        _ => vec![],
    };
    Ok((across.map(|a| [a, up.unwrap_or(a)]), warning))
}

/// Description of a coordinate system: names with values and more names in
/// brackets.
#[derive(Debug, Default)]
struct Wkt {
    name: String,
    values: Vec<String>,
    inner: Vec<Wkt>,
}

impl Wkt {
    fn read(text: &str) -> Option<Self> {
        let mut all: Vec<Wkt> = vec![Wkt::default()];
        let mut word = String::new();
        let mut quoted = false;
        for c in text.chars() {
            match c {
                '"' => quoted = !quoted,
                _ if quoted => word.push(c),
                '[' | '(' => all.push(Wkt {
                    name: std::mem::take(&mut word).trim().to_uppercase(),
                    ..Wkt::default()
                }),
                ',' | ']' | ')' => {
                    let value = std::mem::take(&mut word).trim().to_owned();
                    if !value.is_empty() {
                        all.last_mut()?.values.push(value);
                    }
                    if c != ',' {
                        let done = all.pop()?;
                        all.last_mut()?.inner.push(done);
                    }
                }
                _ => word.push(c),
            }
        }
        (all.len() == 1).then(|| all.pop()).flatten()
    }

    fn find(&self, names: &[&str]) -> Option<&Wkt> {
        if names.contains(&self.name.as_str()) {
            return Some(self);
        }
        self.inner.iter().find_map(|w| w.find(names))
    }

    /// Length in meters of the unit along the axes of a system.
    fn unit(&self) -> Option<f64> {
        const NAMES: [&str; 2] = ["UNIT", "LENGTHUNIT"];
        let is_unit = |w: &&Wkt| NAMES.contains(&w.name.as_str());
        let own = self.inner.iter().rfind(is_unit);
        let axes = self.inner.iter().filter(|w| w.name == "AXIS");
        let unit = own.or_else(|| axes.flat_map(|a| &a.inner).find(is_unit))?;
        let size: f64 = unit.values.get(1)?.parse().ok()?;
        (size.is_finite() && size > 0.0).then_some(size)
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Laz {
    start: u64,
    count: u64,
    layout: Layout,
    vlr: LazVlr,
}

/// Some files have no list of their chunks. Those are read one by one.
enum Unpacker {
    Chunks(ParLasZipDecompressor<BufReader<File>>),
    Line(Box<LasZipDecompressor<'static, BufReader<File>>>),
}

impl Unpacker {
    fn next(&mut self, out: &mut [u8]) -> Result<()> {
        let damaged = |e: String| Error::Input(format!("the LAZ file is damaged: {e}"));
        // Damaged data can make the crate stop with a panic.
        let done = catch_unwind(AssertUnwindSafe(|| match self {
            Unpacker::Chunks(u) => u.decompress_many(out).map_err(|e| e.to_string()),
            Unpacker::Line(u) => u.decompress_many(out).map_err(|e| e.to_string()),
        }));
        match done {
            Ok(r) => r.map_err(damaged),
            Err(_) => Err(damaged("its points make no sense".into())),
        }
    }
}

pub(crate) struct LazReader {
    laz: Laz,
    unpacker: Unpacker,
    left: u64,
}

impl Laz {
    fn unpacker(&self, file: File) -> Result<Unpacker> {
        let what = || "cannot read the LAZ file".to_owned();
        let mut file = BufReader::with_capacity(1 << 20, file);
        file.seek(SeekFrom::Start(self.start)).context(what)?;
        let again = file.get_ref().try_clone().context(what)?;
        if let Ok(u) = ParLasZipDecompressor::new(file, self.vlr.clone()) {
            return Ok(Unpacker::Chunks(u));
        }
        let mut file = BufReader::with_capacity(1 << 20, again);
        file.seek(SeekFrom::Start(self.start)).context(what)?;
        let u = LasZipDecompressor::new(file, self.vlr.clone())
            .map_err(|e| Error::Input(format!("cannot read the LAZ file: {e}")))?;
        Ok(Unpacker::Line(Box::new(u)))
    }

    pub fn reader(&self, file: File) -> Result<LazReader> {
        Ok(LazReader {
            unpacker: self.unpacker(file)?,
            left: self.count,
            laz: self.clone(),
        })
    }

    /// Up to `at_most` points from each of some places.
    pub fn sample(&self, file: File, places: u64, at_most: usize) -> Result<Vec<Raw>> {
        let mut unpacker = self.unpacker(file)?;
        let mut out = Vec::new();
        for k in 0..places {
            let from = self.count / places * k;
            let n = (self.count - from).min(at_most as u64) as usize;
            if k > 0 {
                let Unpacker::Chunks(u) = &mut unpacker else {
                    break;
                };
                let moved = catch_unwind(AssertUnwindSafe(|| u.seek(from)));
                if !matches!(moved, Ok(Ok(()))) {
                    break;
                }
            }
            let mut bytes = vec![0; n * self.layout.length];
            unpacker.next(&mut bytes)?;
            let records = bytes.chunks_exact(self.layout.length);
            out.extend(records.map(|r| self.layout.point(r)));
        }
        Ok(out)
    }
}

impl LazReader {
    /// The next points, in as many parts as asked for.
    pub fn next(&mut self, parts: usize, place: &Place) -> Result<Vec<Batch>> {
        let length = self.laz.layout.length;
        let n = self.left.min(PIECE * parts as u64);
        if n == 0 {
            return Ok(vec![]);
        }
        self.left -= n;
        let mut bytes = vec![0; n as usize * length];
        self.unpacker.next(&mut bytes)?;
        let layout = &self.laz.layout;
        let part = |b: &[u8]| {
            let mut out = Batch::default();
            b.chunks_exact(length)
                .for_each(|r| place.put(layout.point(r), &mut out));
            out
        };
        Ok(bytes
            .par_chunks(PIECE as usize * length)
            .map(part)
            .collect())
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn of(wkt: &str) -> Result<Option<[f64; 2]>> {
        let extra = Extra {
            user: "LASF_Projection".into(),
            id: 2112,
            data: wkt.bytes().chain([0]).collect(),
        };
        Ok(units(&[extra])?.0)
    }

    #[test]
    fn units_come_from_the_coordinate_system() {
        const EARTH: &str = r#"GEOGCS["NAD83",DATUM["d",SPHEROID["GRS 1980",6378137,298.25]],PRIMEM["Greenwich",0],UNIT["degree",0.0174532925199433]]"#;
        let plane = format!(
            r#"PROJCS["Delaware",{EARTH},PROJECTION["Transverse_Mercator"],UNIT["US survey foot",0.304800609601219,AUTHORITY["EPSG","9003"]],AXIS["X",EAST]]"#
        );
        let foot = 0.304_800_609_601_219;
        assert_eq!(of(&plane).unwrap(), Some([foot; 2]));
        let both = format!(
            r#"COMPD_CS["x",{plane},VERT_CS["NAVD88",VERT_DATUM["d",2005],UNIT["metre",1],AXIS["Up",UP]]]"#
        );
        assert_eq!(of(&both).unwrap(), Some([foot, 1.0]));
        let newer = r#"PROJCRS["a",BASEGEOGCRS["b",DATUM["c",ELLIPSOID["GRS 1980",6378137,298.25,LENGTHUNIT["metre",1]]]],CONVERSION["d",METHOD["e"],PARAMETER["False easting",200000,LENGTHUNIT["metre",1]]],CS[Cartesian,2],AXIS["(E)",east,ORDER[1],LENGTHUNIT["foot",0.3048]],AXIS["(N)",north,ORDER[2],LENGTHUNIT["foot",0.3048]]]"#;
        assert_eq!(of(newer).unwrap(), Some([0.3048; 2]));
        assert!(of(EARTH).is_err());
        assert_eq!(of("PROJCS[\"cut off").unwrap(), None);
        assert_eq!(of("").unwrap(), None);
    }

    #[test]
    fn older_files_have_numbers_for_units() {
        let keys = |list: &[[u16; 4]]| Extra {
            user: "LASF_Projection".into(),
            id: 34735,
            data: [&[[1, 1, 0, list.len() as u16]], list]
                .concat()
                .concat()
                .iter()
                .flat_map(|v| v.to_le_bytes())
                .collect(),
        };
        let feet = keys(&[[1024, 0, 1, 1], [3076, 0, 1, 9003], [4099, 0, 1, 9001]]);
        assert_eq!(
            units(&[feet]).unwrap().0,
            Some([Unit::SurveyFoot.meters(), 1.0])
        );
        let named = units(&[keys(&[[1024, 0, 1, 1], [3072, 0, 1, 2235]])]).unwrap();
        assert!(named.0.is_none() && named.1[0].contains("2235"));
        assert!(units(&[keys(&[[1024, 0, 1, 2]])]).is_err());
        assert_eq!(units(&[]).unwrap(), (None, vec![]));
    }
}
