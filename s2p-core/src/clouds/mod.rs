//! Point clouds that are not E57 files: LAS, LAZ, PLY, PCD, PTS, PTX and plain
//! text.
//!
//! A file holds one or more parts, and each becomes a scan. A part is read in
//! pieces, many at once, so even a single large scan keeps all processors busy.
//! What a file does not say, such as how bright its brightest point is, comes
//! from looking at some of its points first.

mod las;
mod lzf;
mod records;
mod text;

use crate::error::{Context, Error, Result};
use crate::geom::V3;
use crate::manifest::Pose;
use crate::tile::{locate, PointRecord, TileKey};
use rayon::prelude::*;
use std::fmt;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

/// Endings of the files that can be read, for file dialogs.
pub const ENDINGS: [&str; 11] = [
    "e57", "las", "laz", "ply", "pcd", "pts", "ptx", "xyz", "txt", "csv", "asc",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    E57,
    Las,
    Laz,
    Ply,
    Pcd,
    Pts,
    Ptx,
    Text,
}

impl fmt::Display for Kind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Kind::E57 => "E57",
            Kind::Las => "LAS",
            Kind::Laz => "LAZ",
            Kind::Ply => "PLY",
            Kind::Pcd => "PCD",
            Kind::Pts => "PTS",
            Kind::Ptx => "PTX",
            Kind::Text => "text",
        })
    }
}

/// Units of length that point clouds come in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unit {
    Meter,
    Foot,
    SurveyFoot,
    Inch,
    Centimeter,
    Millimeter,
}

impl Unit {
    pub const ALL: [Unit; 6] = [
        Unit::Meter,
        Unit::Foot,
        Unit::SurveyFoot,
        Unit::Inch,
        Unit::Centimeter,
        Unit::Millimeter,
    ];

    pub fn meters(self) -> f64 {
        match self {
            Unit::Meter => 1.0,
            Unit::Foot => 0.3048,
            Unit::SurveyFoot => 1200.0 / 3937.0,
            Unit::Inch => 0.0254,
            Unit::Centimeter => 0.01,
            Unit::Millimeter => 0.001,
        }
    }

    /// Short name, as on the command line.
    pub fn short(self) -> &'static str {
        match self {
            Unit::Meter => "m",
            Unit::Foot => "ft",
            Unit::SurveyFoot => "usft",
            Unit::Inch => "in",
            Unit::Centimeter => "cm",
            Unit::Millimeter => "mm",
        }
    }

    pub fn from_short(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|u| u.short() == name)
    }

    /// The unit of a size in meters, if it is one of these.
    pub fn of(meters: f64) -> Option<Self> {
        let same = |u: &Unit| (u.meters() / meters - 1.0).abs() < 1e-7;
        Self::ALL.into_iter().find(same)
    }
}

impl fmt::Display for Unit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Unit::Meter => "meters",
            Unit::Foot => "feet",
            Unit::SurveyFoot => "US survey feet",
            Unit::Inch => "inches",
            Unit::Centimeter => "centimeters",
            Unit::Millimeter => "millimeters",
        })
    }
}

/// What kind of point cloud a file is, by how it begins.
pub fn kind_of(path: &Path) -> Result<Kind> {
    let ending = path.extension().unwrap_or_default().to_string_lossy();
    let ending = ending.to_ascii_lowercase();
    if matches!(ending.as_str(), "rcp" | "rcs") {
        return Err(Error::Input(
            "only Autodesk's own programs can read RCP and RCS files; in ReCap Pro, export the \
             project as E57 (or PTS) and open that file"
                .into(),
        ));
    }
    let mut start = Vec::new();
    File::open(path)
        .and_then(|f| f.take(4096).read_to_end(&mut start))
        .context(|| "cannot open the scan file".into())?;
    let begins = |with: &str| start.starts_with(with.as_bytes());
    if begins("ASTM-E57") || ending == "e57" {
        return Ok(Kind::E57);
    }
    if begins("LASF") {
        return Ok(match start.get(104) {
            Some(format) if format & 0xC0 != 0 => Kind::Laz,
            _ => Kind::Las,
        });
    }
    if begins("ply") {
        return Ok(Kind::Ply);
    }
    if begins("# .PCD") || begins("VERSION") && ending == "pcd" {
        return Ok(Kind::Pcd);
    }
    let is_text = !start.is_empty() && !start.contains(&0);
    match ending.as_str() {
        "pts" if is_text => Ok(Kind::Pts),
        "ptx" if is_text => Ok(Kind::Ptx),
        "xyz" | "txt" | "csv" | "asc" if is_text => Ok(Kind::Text),
        _ => Err(Error::Input(format!(
            "this is not a point cloud that can be read here; these can: {}",
            ENDINGS.map(|e| e.to_uppercase()).join(", ")
        ))),
    }
}

/// A point as the file has it.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Raw {
    pub at: V3,
    pub rgb: [f32; 3],
    pub intensity: f32,
    /// Whether the file marks it as a usable one.
    pub valid: bool,
    /// Whether it could not be read.
    pub broken: bool,
}

impl Raw {
    pub const BROKEN: Raw = Raw {
        at: [0.0; 3],
        rgb: [0.0; 3],
        intensity: 0.0,
        valid: false,
        broken: true,
    };

    fn is_usable(&self) -> bool {
        // Anything beyond the size of the Earth is a glitch.
        self.valid && self.at.iter().all(|v| v.abs() < 1e8)
    }
}

/// Values of black and white. The lowest and highest intensity.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Shades {
    pub white: f32,
    pub intensity: [f32; 2],
}

/// One scan of a file.
#[derive(Clone, Debug)]
pub(crate) struct Part {
    pub name: Option<String>,
    /// How many points there are, or about how many.
    pub points: u64,
    /// Whether that number is what the file states.
    pub stated: bool,
    /// Turns points into the space all scans share: three columns, and a shift.
    pub turn: Option<([V3; 3], V3)>,
    /// Where the scanner stood.
    pub pose: Option<Pose>,
    pub has_color: bool,
    pub has_intensity: bool,
    pub warnings: Vec<String>,
    body: Body,
    /// White and the ends of the intensity, where the way they are stored says it.
    white: Option<f32>,
    range: Option<[f32; 2]>,
}

/// How the points of a part are stored.
#[derive(Clone, Debug)]
enum Body {
    Lines(text::Lines),
    Records(records::Records),
    Laz(las::Laz),
}

/// A file that is not an E57 file.
#[derive(Clone, Debug)]
pub(crate) struct Cloud {
    pub kind: Kind,
    path: PathBuf,
    /// What the units of the file are in meters, across and up, if it says so.
    pub meters: Option<[f64; 2]>,
    /// How positions are stored, for people.
    pub storage: String,
    pub parts: Vec<Part>,
    /// Compressed data that has to be written out first.
    packed: Option<records::Packed>,
}

/// Points of one piece, sorted into tiles.
#[derive(Default)]
pub(crate) struct Batch {
    pub points: Vec<(TileKey, PointRecord)>,
    pub read: u64,
    pub invalid: u64,
    pub out_of_range: u64,
    pub broken: u64,
}

/// Where points go, and what becomes of their colors.
pub(crate) struct Place {
    pub scan: u16,
    pub origin: V3,
    pub scale: V3,
    pub turn: Option<([V3; 3], V3)>,
    pub shades: Shades,
}

impl Place {
    /// Position in meters, in the space of all scans.
    pub fn position(&self, p: V3) -> V3 {
        turned(self.turn.as_ref(), p, self.scale)
    }

    #[inline]
    fn put(&self, raw: Raw, out: &mut Batch) {
        out.read += 1;
        if !raw.valid || raw.at.iter().any(|v| v.is_nan()) {
            out.invalid += 1;
            out.broken += u64::from(raw.broken);
            return;
        }
        let p = self.position(raw.at);
        let Some((key, pos)) = locate([0, 1, 2].map(|i| p[i] - self.origin[i])) else {
            out.out_of_range += 1;
            return;
        };
        // `as` maps NaN to 0 and limits the rest to 0..=255.
        let byte = |v: f32| (v * 255.0).round() as u8;
        let [low, high] = self.shades.intensity;
        let record = PointRecord {
            pos,
            scan: self.scan,
            rgb: raw.rgb.map(|v| byte(v / self.shades.white)),
            intensity: byte((raw.intensity - low) / (high - low)),
        };
        out.points.push((key, record));
    }
}

fn turned(turn: Option<&([V3; 3], V3)>, p: V3, scale: V3) -> V3 {
    let p = match turn {
        None => p,
        Some((c, shift)) => {
            [0, 1, 2].map(|i| p[0] * c[0][i] + p[1] * c[1][i] + p[2] * c[2][i] + shift[i])
        }
    };
    [0, 1, 2].map(|i| p[i] * scale[i])
}

impl Cloud {
    /// Reads what the file says about itself, and a few of its points.
    pub fn open(path: &Path, kind: Kind) -> Result<Self> {
        let cloud = match kind {
            Kind::E57 => Err(Error::Input("E57 files are read elsewhere".into())),
            Kind::Las | Kind::Laz => las::open(path, kind),
            Kind::Ply => records::open_ply(path),
            Kind::Pcd => records::open_pcd(path),
            Kind::Pts | Kind::Ptx | Kind::Text => text::open(path, kind),
        }?;
        if cloud.parts.iter().all(|p| p.points == 0) {
            return Err(Error::Input("there are no points in this file".into()));
        }
        Ok(cloud)
    }

    /// Writes out compressed data that cannot be read piece by piece. The
    /// folder is for files that are not needed later.
    pub fn unpack(&mut self, folder: &Path) -> Result<()> {
        let Some(packed) = self.packed.take() else {
            return Ok(());
        };
        fs::create_dir_all(folder).context(|| "cannot create temporary folder".into())?;
        self.path = packed.write(&self.path, folder)?;
        Ok(())
    }

    fn file(&self) -> Result<File> {
        File::open(&self.path).context(|| "cannot open the scan file".into())
    }

    /// Some points from all over a part. None while it is still compressed as
    /// a whole.
    fn sample(&self, part: &Part) -> Result<Vec<Raw>> {
        const PLACES: u64 = 24;
        const AT_MOST: usize = 4000;
        if self.packed.is_some() {
            return Ok(vec![]);
        }
        if let Body::Laz(laz) = &part.body {
            return laz.sample(self.file()?, PLACES, AT_MOST);
        }
        let pieces = part.body.pieces();
        let places = PLACES.min(pieces);
        let one = |k: u64| -> Result<Vec<Raw>> {
            let piece = if places < 2 {
                0
            } else {
                k * (pieces - 1) / (places - 1)
            };
            let mut some = Vec::new();
            // All points of a small part.
            let few = (pieces > PLACES).then_some(AT_MOST);
            part.body.read(&mut self.file()?, piece, few, &mut |p| {
                if few.is_none_or(|few| some.len() < few) {
                    some.push(p);
                }
            })?;
            Ok(some)
        };
        let all: Result<Vec<_>> = (0..places).into_par_iter().map(one).collect();
        Ok(all?.concat())
    }

    /// Black and white of a part.
    pub fn shades(&self, part: &Part) -> Result<Shades> {
        let needed =
            part.has_color && part.white.is_none() || part.has_intensity && part.range.is_none();
        let some = if needed { self.sample(part)? } else { vec![] };
        let usable = || some.iter().filter(|p| p.is_usable());
        let brightest = usable().flat_map(|p| p.rgb).fold(0.0, f32::max);
        let intensity = usable().map(|p| p.intensity).filter(|v| v.is_finite());
        let (low, high) = intensity.fold((0.0f32, 0.0f32), |(l, h), v| (l.min(v), h.max(v)));
        Ok(Shades {
            white: part.white.unwrap_or(white(brightest)),
            intensity: part.range.unwrap_or(range(low, high)),
        })
    }

    /// The first usable point, in meters.
    pub fn first(&self, scale: V3) -> Result<Option<V3>> {
        for part in &self.parts {
            let some = self.sample(part)?;
            if let Some(p) = some.iter().find(|p| p.is_usable()) {
                return Ok(Some(turned(part.turn.as_ref(), p.at, scale)));
            }
        }
        Ok(None)
    }

    /// About where everything together begins and ends, in the units of the
    /// file. Leaves out the outermost points, which are often stray.
    pub fn span(&self) -> Result<Option<[V3; 2]>> {
        let mut all = Vec::new();
        for part in &self.parts {
            let some = self.sample(part)?;
            let step = (some.len() / 2000).max(1);
            let usable = some.iter().filter(|p| p.is_usable()).step_by(step);
            all.extend(usable.map(|p| turned(part.turn.as_ref(), p.at, [1.0; 3])));
        }
        if all.is_empty() {
            return Ok(None);
        }
        let ends = [0, 1, 2].map(|i| {
            let mut v: Vec<f64> = all.iter().map(|p| p[i]).collect();
            v.sort_unstable_by(f64::total_cmp);
            let cut = v.len() / 100;
            [v[cut], v[v.len() - 1 - cut]]
        });
        Ok(Some([0, 1].map(|k| ends.map(|e| e[k]))))
    }

    /// The points of a part, `at_once` pieces at a time.
    pub fn pieces<'a>(&'a self, part: &'a Part, at_once: usize) -> Result<Pieces<'a>> {
        let source = match &part.body {
            Body::Laz(laz) => Source::Laz(Box::new(laz.reader(self.file()?)?)),
            _ => Source::Files(
                (0..at_once.max(1))
                    .map(|_| self.file())
                    .collect::<Result<_>>()?,
            ),
        };
        Ok(Pieces {
            part,
            source,
            next: 0,
            at_once: at_once.max(1),
        })
    }
}

/// Goes through a part from start to end.
pub(crate) struct Pieces<'a> {
    part: &'a Part,
    source: Source,
    next: u64,
    at_once: usize,
}

enum Source {
    /// Each piece that is read at the same time has a file of its own, as
    /// Windows lets those who share one wait for each other.
    Files(Vec<File>),
    Laz(Box<las::LazReader>),
}

impl Pieces<'_> {
    /// The next pieces, in order. Nothing at the end.
    pub fn next(&mut self, place: &Place) -> Result<Vec<Batch>> {
        match &mut self.source {
            Source::Laz(laz) => laz.next(self.at_once, place),
            Source::Files(files) => {
                let first = self.next;
                let body = &self.part.body;
                let left = body.pieces().saturating_sub(first);
                let now = left.min(files.len() as u64) as usize;
                self.next += now as u64;
                files[..now]
                    .par_iter_mut()
                    .enumerate()
                    .map(|(k, file)| {
                        let mut out = Batch::default();
                        body.read(file, first + k as u64, None, &mut |p| {
                            place.put(p, &mut out)
                        })?;
                        Ok(out)
                    })
                    .collect()
            }
        }
    }
}

impl Body {
    fn pieces(&self) -> u64 {
        match self {
            Body::Lines(l) => l.pieces(),
            Body::Records(r) => r.pieces(),
            Body::Laz(_) => 0,
        }
    }

    /// Goes through the points of a piece, or about the first `few` of them.
    fn read(
        &self,
        file: &mut File,
        piece: u64,
        few: Option<usize>,
        each: &mut impl FnMut(Raw),
    ) -> Result<()> {
        match self {
            Body::Lines(l) => l.read(file, piece, few, each),
            Body::Records(r) => r.read(file, piece, few, each),
            Body::Laz(_) => Ok(()),
        }
    }
}

fn read_at(file: &mut File, buffer: &mut [u8], at: u64) -> Result<()> {
    file.seek(SeekFrom::Start(at))
        .and_then(|_| file.read_exact(buffer))
        .context(|| "cannot read the scan file, or it ends too early".into())
}

/// The value of white, from the brightest color that was seen: 8 bits in 16 are
/// as common as all of them.
fn white(brightest: f32) -> f32 {
    [1.0, 255.0]
        .into_iter()
        .find(|w| brightest <= *w)
        .unwrap_or(65535.0)
}

/// Ends of the intensity, from the lowest and highest that were seen.
fn range(low: f32, high: f32) -> [f32; 2] {
    // Leica's programs write -2048 to 2047.
    if low < 0.0 {
        return if low >= -2048.0 && high <= 2048.0 && low < -1.0 {
            [-2048.0, 2047.0]
        } else {
            [low, high.max(low + 1e-6)]
        };
    }
    let ends = [1.0, 255.0, 4095.0, 65535.0];
    let end = ends.into_iter().find(|e| high <= *e);
    [0.0, end.unwrap_or(high)]
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn units_are_known_by_name_and_by_size() {
        for u in Unit::ALL {
            assert_eq!(Unit::from_short(u.short()), Some(u));
            assert_eq!(Unit::of(u.meters()), Some(u));
        }
        assert_eq!(Unit::of(0.304_800_609_601_219), Some(Unit::SurveyFoot));
        assert_eq!(Unit::of(0.9144), None);
    }

    #[test]
    fn the_usual_scales_are_told_apart() {
        assert_eq!([0.7, 200.0, 40_000.0].map(white), [1.0, 255.0, 65535.0]);
        assert_eq!(range(0.0, 0.8), [0.0, 1.0]);
        assert_eq!(range(0.0, 3000.0), [0.0, 4095.0]);
        assert_eq!(range(-1500.0, 900.0), [-2048.0, 2047.0]);
        assert_eq!(range(0.0, 1e6), [0.0, 1e6]);
    }
}
