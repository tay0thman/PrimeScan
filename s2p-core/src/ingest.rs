//! Stage 1: scan file to tiles.

use crate::clouds::{kind_of, Cloud, Kind, Part, Place, Unit};
use crate::error::{Context, Error, Result};
use crate::manifest::{FileEntry, Manifest, Pose, Scan, ScanResult, Source, WorkFolder};
use crate::merge::{merge, CollectFirstRealError};
use crate::progress::Progress;
use crate::region::Region;
use crate::rng::mix;
use crate::spill::{SpillFile, SpillWriter};
use crate::tile::{locate, PointRecord};
use e57::{CartesianCoordinate, E57Reader, PointCloud, RecordDataType, RecordName};
use rayon::prelude::*;
use std::fs::{self, File};
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Mutex, PoisonError};
use std::time::UNIX_EPOCH;

#[derive(Clone, Debug)]
pub struct IngestOptions {
    /// Target for the memory this process uses, in bytes.
    pub max_ram: u64,
    pub threads: usize,
    /// Check every page of the source before starting.
    pub check_crc: bool,
    /// Discard earlier progress in the work folder.
    pub restart: bool,
    /// Look for elements only in here. What is outside stays as it is.
    pub region: Option<Region>,
    /// Another step follows that sorts the points, so this one need not.
    pub sort_later: bool,
    /// First of several searches that together look for everything again.
    /// What they found earlier goes at once, so it cannot steer them.
    pub anew: bool,
    /// Runs in the middle of a review, which can still be taken back.
    pub in_review: bool,
    /// Search on the graphics card if there is one that can.
    pub gpu: bool,
    /// Units of the files that do not state any, or of all if each does.
    /// Otherwise meters.
    pub unit: Option<Unit>,
}

impl Default for IngestOptions {
    fn default() -> Self {
        Self {
            max_ram: 6 << 30,
            threads: std::thread::available_parallelism().map_or(4, |n| n.get()),
            check_crc: false,
            restart: false,
            region: None,
            sort_later: false,
            anew: false,
            in_review: false,
            gpu: true,
            unit: None,
        }
    }
}

impl IngestOptions {
    pub(crate) fn thread_pool(&self) -> Result<rayon::ThreadPool> {
        rayon::ThreadPoolBuilder::new()
            .num_threads(self.threads.max(1))
            .build()
            .map_err(|e| Error::Input(format!("cannot start worker threads: {e}")))
    }
}

type Reader = E57Reader<BufReader<File>>;

pub(crate) fn open_source(path: &Path) -> Result<Reader> {
    E57Reader::from_file(path).context(|| "cannot open the E57 file".into())
}

/// Streams a scan file into tiles inside `work`. Continues an earlier run of
/// the same file if there is one.
pub fn ingest(
    source: &Path,
    work: &Path,
    options: &IngestOptions,
    progress: &Progress,
) -> Result<Manifest> {
    ingest_all(&[source.to_owned()], work, options, progress)
}

/// Files of the same building that are farther apart are in different
/// coordinate systems.
const APART_M: f64 = 5_000.0;

/// The same for several files in one coordinate system, whatever their order.
pub fn ingest_all(
    sources: &[PathBuf],
    work: &Path,
    options: &IngestOptions,
    progress: &Progress,
) -> Result<Manifest> {
    if options.max_ram < 256 << 20 {
        return Err(Error::Input("--max-ram must be at least 256MB".into()));
    }
    let sources = in_order(sources);
    // Opened before the work folder, so a mistyped path creates nothing.
    let (mut files, scans) = open_all(&sources, options, progress)?;
    let identity = together(&files)?;
    let unit_m = match files.as_slice() {
        [one] => one.scale,
        _ => [1.0; 3],
    };
    let entries: Vec<FileEntry> = match files.as_slice() {
        [_] => vec![],
        all => all.iter().map(Opened::entry).collect(),
    };

    let work = WorkFolder::create(work)?;
    let earlier = if options.restart { None } else { work.load()? };
    let same_units = |m: &Manifest| {
        let mut units = m.files.iter().zip(&entries);
        m.unit_m == unit_m && units.all(|(a, b)| a.unit_m == b.unit_m)
    };
    let mut manifest = match earlier {
        Some(m) if m.source == identity && same_units(&m) && m.scans.len() == scans.len() => m,
        Some(m) if m.source == identity && m.scans.len() == scans.len() => {
            return Err(Error::WorkFolder(
                "this work folder has the same scan in other units; use another folder, or \
                 --restart to discard it"
                    .into(),
            ))
        }
        Some(_) => {
            return Err(Error::WorkFolder(
                "this work folder belongs to other scan files (or a file has changed); \
                 use another folder, or --restart to discard it"
                    .into(),
            ))
        }
        None => {
            if options.check_crc {
                for path in &sources {
                    check_crc(path).map_err(|e| of_file(e, path, sources.len()))?;
                }
            }
            // What an earlier scan left there would be in the way.
            work.remove_spill()?;
            unpack_all(&mut files, &work)?;
            let origin = origin_of(&files)?;
            let mut m = Manifest::new(identity, origin, scans);
            (m.unit_m, m.files) = (unit_m, entries);
            // Saved before old files go, so a kill here cannot leave a
            // manifest that vouches for missing tiles.
            work.save(&m)?;
            work.remove_tiles()?;
            work.remove_thin()?;

            work.remove_elements()?;
            m
        }
    };
    if manifest.complete {
        work.remove_spill()?;
        return Ok(manifest);
    }

    unpack_all(&mut files, &work)?;
    let pool = options.thread_pool()?;

    // The rest covers decoder buffers, block lists and the allocator.
    let memory = options.max_ram / 4 * 3;

    spill_scans(&files, &work, &mut manifest, &pool, memory, progress)?;

    let spills = manifest
        .scans
        .iter()
        .map(|s| SpillFile::open(&work.spill_path(s.index)))
        .collect::<Result<Vec<_>>>()?;
    let tiles = pool.install(|| merge(&work, &spills, memory, progress))?;
    drop(spills);

    let totals = manifest.totals();
    let stored: u64 = tiles.iter().map(|t| t.count).sum();
    let checksum = tiles
        .iter()
        .fold(0u64, |sum, t| sum.wrapping_add(t.checksum));
    if !totals.adds_up() || stored != totals.kept || checksum != totals.checksum {
        return Err(Error::Corrupt(format!(
            "{} points were read as valid but {stored} were stored",
            totals.kept
        )));
    }
    manifest.tiles = tiles;
    manifest.complete = true;
    work.save(&manifest)?;
    work.remove_spill()?;
    Ok(manifest)
}

/// Decodes every unfinished scan into its own temporary file.
fn spill_scans(
    files: &[Opened],
    work: &WorkFolder,
    manifest: &mut Manifest,
    pool: &rayon::ThreadPool,
    memory: u64,
    progress: &Progress,
) -> Result<()> {
    fs::create_dir_all(work.spill_dir()).context(|| "cannot create temporary folder".into())?;
    let is_done = |s: &Scan| {
        let size = fs::metadata(work.spill_path(s.index)).map(|m| m.len()).ok();
        s.result.is_some_and(|r| Some(r.spill_bytes) == size)
    };
    progress
        .points_total
        .store(manifest.scans.iter().map(|s| s.points).sum(), Relaxed);
    let mut todo: Vec<(u64, u16)> = Vec::new();
    for s in &mut manifest.scans {
        if is_done(s) {
            progress.add_points(s.points);
            progress.points_resumed.fetch_add(s.points, Relaxed);
        } else {
            s.result = None;
            todo.push((s.points, s.index));
        }
    }
    // Longest first, so one big scan does not start last and run alone.
    todo.sort_by_key(|&(points, _)| std::cmp::Reverse(points));

    let threads = pool.current_num_threads();
    let at_once = files.iter().map(|f| f.file.at_once(threads)).min();
    let workers = at_once.unwrap_or(1).min(todo.len());
    let workers = workers.max(1);
    let budget = (memory / workers as u64) as usize;
    let origin = manifest.origin_shift;
    let shared = Mutex::new(manifest);
    let next = std::sync::atomic::AtomicUsize::new(0);

    let run_worker = |_| -> Result<()> {
        while let Some(&(_, index)) = todo.get(next.fetch_add(1, Relaxed)) {
            let path = work.spill_path(index);
            // The last one that begins at or before this scan.
            let k = files.partition_point(|f| f.first <= usize::from(index));
            let Some(f) = k.checked_sub(1).and_then(|k| files.get(k)) else {
                continue;
            };
            let result = f.spill(index, origin, &path, budget, progress);
            let result = result.map_err(|e| of_file(e, f.path, files.len()));
            let saved = result.and_then(|r| {
                let mut m = shared.lock().unwrap_or_else(PoisonError::into_inner);
                let scan = &mut m.scans[usize::from(index)];
                // Files of text do not always say how many there are.
                scan.points = r.read;
                scan.result = Some(r);
                work.save(&m)
            });
            if let Err(e) = saved {
                progress.stop();
                return Err(e);
            }
        }
        Ok(())
    };
    pool.install(|| {
        (0..workers)
            .into_par_iter()
            .with_max_len(1)
            .map(run_worker)
            .collect::<Vec<_>>()
    })
    .into_iter()
    .collect_first_real_error()
    .map(drop)
}

/// Sorted by name, as people count: scan 2 before scan 10.
fn in_order(sources: &[PathBuf]) -> Vec<PathBuf> {
    let key = |p: &PathBuf| {
        let name = p.file_name().unwrap_or_default().to_string_lossy();
        let mut out = String::new();
        let mut digits = String::new();
        for c in name.to_lowercase().chars().chain([' ']) {
            if c.is_ascii_digit() {
                digits.push(c);
                continue;
            }
            if !digits.is_empty() {
                out += &format!("{digits:0>20}");
                digits.clear();
            }
            out.push(c);
        }
        out
    };
    let mut all = sources.to_vec();
    all.sort_by_cached_key(|p| (key(p), p.clone()));
    all
}

/// Says which of several files an error is about.
fn of_file(e: Error, path: &Path, files: usize) -> Error {
    if files < 2 {
        return e;
    }
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let of = |what: String| format!("{name}: {what}");
    match e {
        Error::Input(what) => Error::Input(of(what)),
        Error::Io { what, source } => Error::Io {
            what: of(what),
            source,
        },
        Error::E57 { what, source } => Error::E57 {
            what: of(what),
            source,
        },
        other => other,
    }
}

/// One of the files of a project.
struct Opened<'a> {
    path: &'a Path,
    file: ScanFile<'a>,
    source: Source,
    /// Meters per unit along each axis.
    scale: [f64; 3],
    /// Its scans among all.
    first: usize,
    scans: usize,
}

impl Opened<'_> {
    fn entry(&self) -> FileEntry {
        FileEntry {
            source: self.source.clone(),
            unit_m: self.scale,
            scans: self.scans,
        }
    }

    fn spill(
        &self,
        index: u16,
        origin: [f64; 3],
        path: &Path,
        budget: usize,
        progress: &Progress,
    ) -> Result<ScanResult> {
        let scale = self.scale;
        let own = usize::from(index) - self.first;
        match &self.file {
            ScanFile::E57(source, clouds) => spill_scan(
                source,
                &clouds[own],
                index,
                origin,
                scale,
                path,
                budget,
                progress,
            ),
            ScanFile::Other(cloud) => {
                let part = &cloud.parts[own];
                spill_part(cloud, part, index, origin, scale, path, budget, progress)
            }
        }
    }
}

/// Opens all files and lists their scans, numbered through.
fn open_all<'a>(
    sources: &'a [PathBuf],
    options: &IngestOptions,
    progress: &Progress,
) -> Result<(Vec<Opened<'a>>, Vec<Scan>)> {
    let several = sources.len() > 1;
    progress.note(match sources.len() {
        1 => "Looking through the file".to_owned(),
        n => format!("Looking through {n} files"),
    });
    let mut files: Vec<Opened> = vec![];
    let mut lists: Vec<Vec<Scan>> = vec![];
    let mut first = 0;
    for path in sources {
        let open = || -> Result<(ScanFile, Vec<Scan>, Source)> {
            let mut file = ScanFile::open(path)?;
            let scans = file.scans()?;
            if scans.is_empty() {
                return Err(Error::Input("the scan file contains no scans".into()));
            }
            Ok((file, scans, source_of(path)?))
        };
        let (file, scans, source) = open().map_err(|e| of_file(e, path, sources.len()))?;
        let is_twin = |f: &&Opened| {
            let s = &f.source;
            (s.bytes, &s.guid) == (source.bytes, &source.guid)
        };
        if let Some(twin) = files.iter().find(is_twin) {
            return Err(Error::Input(format!(
                "{} and {} are the same scan; choose it only once",
                twin.source.file, source.file
            )));
        }
        files.push(Opened {
            path,
            file,
            source,
            scale: [1.0; 3],
            first,
            scans: scans.len(),
        });
        first += scans.len();
        lists.push(scans);
    }
    if first > usize::from(u16::MAX) + 1 {
        return Err(Error::Input(format!(
            "there are {first} scans; at most 65536 are supported"
        )));
    }
    let all_say = files.iter().all(|f| f.file.states_units());
    let names: Vec<Option<String>> = lists.iter().flatten().map(|s| s.name.clone()).collect();
    for (f, scans) in files.iter_mut().zip(&mut lists) {
        let says = f.file.states_units();
        f.scale = f.file.scale(options.unit.filter(|_| all_say || !says));
        let is_unsure = options.unit.is_none() && !says;
        let stem = f.path.file_stem().unwrap_or_default().to_string_lossy();
        let alone = scans.len() == 1;
        for (i, s) in scans.iter_mut().enumerate() {
            s.index = (f.first + i) as u16;
            if is_unsure {
                let text = "the file does not say its units, so it was read as meters";
                s.warnings.push(text.into());
            }
            if let Some(p) = &mut s.pose {
                p.translation = [0, 1, 2].map(|i| p.translation[i] * f.scale[i]);
            }
            if several {
                // Scanners count from 1 in every file.
                let own = s.name.take().filter(|n| !n.trim().is_empty());
                let once = |n: &String| names.iter().flatten().filter(|o| *o == n).count() == 1;
                s.name = Some(match own {
                    Some(n) if once(&n) => n,
                    Some(n) if !alone => format!("{stem}: {n}"),
                    None if !alone => format!("{stem}: {}", i + 1),
                    _ => stem.to_string(),
                });
            }
        }
    }
    Ok((files, lists.into_iter().flatten().collect()))
}

/// What stands for one or several files.
fn together(files: &[Opened]) -> Result<Source> {
    let Some(first) = files.first() else {
        return Err(Error::Input("no scan file was chosen".into()));
    };
    if files.len() == 1 {
        return Ok(first.source.clone());
    }
    let sum = files.iter().flat_map(|f| {
        let s = &f.source;
        s.guid.bytes().chain(s.bytes.to_le_bytes())
    });
    let sum = sum.fold(files.len() as u64, |sum, b| mix(sum ^ u64::from(b)));
    let modified = files.iter().map(|f| f.source.modified_unix_s).max();
    Ok(Source {
        file: format!("{} and {} more", first.source.file, files.len() - 1),
        bytes: files.iter().map(|f| f.source.bytes).sum(),
        modified_unix_s: modified.unwrap_or(0),
        guid: format!("{sum:016x}"),
    })
}

fn unpack_all(files: &mut [Opened], work: &WorkFolder) -> Result<()> {
    let all = files.len();
    for (i, f) in files.iter_mut().enumerate() {
        let folder = match i {
            0 => work.spill_dir(),
            i => work.spill_dir().join(format!("file-{i:05}")),
        };
        let done = f.file.unpack(&folder);
        done.map_err(|e| of_file(e, f.path, all))?;
    }
    Ok(())
}

/// Picks the shift that keeps stored coordinates small.
///
/// Files already near zero keep their coordinates, which makes overlaying
/// easier. Survey coordinates are shifted by whole kilometers.
fn origin_of(files: &[Opened]) -> Result<[f64; 3]> {
    const NEAR_M: f64 = 10_000.0;
    const STEP_M: f64 = 1_000.0;
    let mut start: Option<([f64; 3], &Path)> = None;
    for f in files {
        let first = f.file.first(f.scale);
        let Some(p) = first.map_err(|e| of_file(e, f.path, files.len()))? else {
            continue;
        };
        let Some((q, other)) = start else {
            start = Some((p, f.path));
            continue;
        };
        let apart = (0..3).map(|i| (p[i] - q[i]).powi(2)).sum::<f64>().sqrt();
        if apart > APART_M {
            let [a, b] =
                [f.path, other].map(|p| p.file_name().unwrap_or_default().to_string_lossy());
            return Err(Error::Input(format!(
                "{a} is {:.0} km away from {b}. All files have to be in the same coordinate \
                 system and in the right units",
                apart / 1000.0
            )));
        }
    }
    let shift = |v: f64| match v.abs() < NEAR_M {
        true => 0.0,
        false => (v / STEP_M).floor() * STEP_M,
    };
    Ok(start.map_or([0.0; 3], |(p, _)| p).map(shift))
}

/// A scan file that was opened, of any kind.
enum ScanFile<'a> {
    E57(&'a Path, Vec<PointCloud>),
    Other(Cloud),
}

impl<'a> ScanFile<'a> {
    fn open(path: &'a Path) -> Result<Self> {
        Ok(match kind_of(path)? {
            Kind::E57 => ScanFile::E57(path, open_source(path)?.pointclouds()),
            kind => ScanFile::Other(Cloud::open(path, kind)?),
        })
    }

    fn scans(&mut self) -> Result<Vec<Scan>> {
        match self {
            ScanFile::E57(_, clouds) => {
                let clouds = clouds.iter_mut().enumerate();
                clouds.map(|(i, c)| describe_scan(i as u16, c)).collect()
            }
            ScanFile::Other(cloud) => Ok(scans_of(cloud)),
        }
    }

    fn states_units(&self) -> bool {
        match self {
            ScanFile::E57(..) => true,
            ScanFile::Other(cloud) => cloud.meters.is_some(),
        }
    }

    /// Meters per unit along each axis.
    fn scale(&self, unit: Option<Unit>) -> [f64; 3] {
        let stated = match self {
            // The format has no other units.
            ScanFile::E57(..) => None,
            ScanFile::Other(cloud) => cloud.meters,
        };
        let [across, up] = match unit {
            Some(u) => [u.meters(); 2],
            None => stated.unwrap_or([1.0; 2]),
        };
        [across, across, up]
    }

    fn unpack(&mut self, folder: &Path) -> Result<()> {
        match self {
            ScanFile::E57(..) => Ok(()),
            ScanFile::Other(cloud) => cloud.unpack(folder),
        }
    }

    /// The first usable point, in meters.
    fn first(&self, scale: [f64; 3]) -> Result<Option<[f64; 3]>> {
        match self {
            ScanFile::E57(path, clouds) => first_point(path, clouds, scale),
            ScanFile::Other(cloud) => cloud.first(scale),
        }
    }

    /// How many scans are read at the same time.
    fn at_once(&self, threads: usize) -> usize {
        match self {
            ScanFile::E57(..) => threads,
            // One scan alone already keeps many threads busy.
            ScanFile::Other(_) => threads.min(4),
        }
    }
}

pub(crate) fn scans_of(cloud: &Cloud) -> Vec<Scan> {
    let parts = cloud.parts.iter().enumerate();
    let scan = |(i, p): (usize, &Part)| Scan {
        index: i.min(usize::from(u16::MAX)) as u16,
        name: p.name.clone(),
        guid: None,
        points: p.points,
        pose: p.pose,
        has_color: p.has_color,
        has_intensity: p.has_intensity,
        warnings: p.warnings.clone(),
        result: None,
    };
    parts.map(scan).collect()
}

/// Puts one part of a file that is not E57 into a temporary file. Pieces are
/// read by many threads while those before are written.
#[allow(clippy::too_many_arguments)]
fn spill_part(
    cloud: &Cloud,
    part: &Part,
    index: u16,
    origin: [f64; 3],
    scale: [f64; 3],
    path: &Path,
    budget: usize,
    progress: &Progress,
) -> Result<ScanResult> {
    let place = Place {
        scan: index,
        origin,
        scale,
        turn: part.turn,
        shades: cloud.shades(part)?,
    };
    let mut pieces = cloud.pieces(part, rayon::current_num_threads())?;
    let mut out = SpillWriter::create(path, budget)?;
    let mut r = ScanResult::default();
    let mut broken = 0;
    let mut ready = pieces.next(&place)?;
    while !ready.is_empty() {
        if progress.stopping() {
            return Err(Error::Stopped);
        }
        let now = std::mem::take(&mut ready);
        let write = || -> Result<()> {
            for batch in now {
                for (key, record) in &batch.points {
                    out.push(*key, *record)?;
                }
                r.read += batch.read;
                r.kept += batch.points.len() as u64;
                r.invalid += batch.invalid;
                r.out_of_range += batch.out_of_range;
                broken += batch.broken;
                progress.add_points(batch.read);
            }
            Ok(())
        };
        let (written, next) = rayon::join(write, || pieces.next(&place));
        written?;
        ready = next?;
    }
    if broken * 100 > r.read {
        return Err(Error::Input(format!(
            "{broken} of {} lines in this file are no points",
            r.read
        )));
    }
    if part.stated && r.read < part.points {
        return Err(Error::Input(format!(
            "the file states {} points but holds {}",
            part.points, r.read
        )));
    }
    (r.spill_bytes, r.checksum) = out.finish()?;
    Ok(r)
}

#[allow(clippy::too_many_arguments)]
fn spill_scan(
    source: &Path,
    cloud: &PointCloud,
    index: u16,
    origin: [f64; 3],
    scale: [f64; 3],
    path: &Path,
    budget: usize,
    progress: &Progress,
) -> Result<ScanResult> {
    const REPORT_EVERY: u64 = 1 << 16;
    // Counted from 1 for people.
    let what = || format!("cannot read scan {}", usize::from(index) + 1);
    // An E57 reader serves one scan at a time, so each worker opens its own.
    let mut reader = open_source(source)?;
    let mut points = reader.pointcloud_simple(cloud).context(what)?;
    // The crate applies the pose and converts spherical coordinates itself.
    // Set explicitly because applying the pose twice would go unnoticed.
    points.apply_pose(true);
    points.spherical_to_cartesian(true);
    // Otherwise scans without color would get gray that looks like real color.
    points.intensity_to_color(false);

    let mut out = SpillWriter::create(path, budget)?;
    let mut r = ScanResult::default();
    for point in &mut points {
        let point = point.context(what)?;
        r.read += 1;
        if r.read % REPORT_EVERY == 0 {
            progress.add_points(REPORT_EVERY);
            if progress.stopping() {
                return Err(Error::Stopped);
            }
        }
        let p = match point.cartesian {
            CartesianCoordinate::Valid { x, y, z } => [x, y, z],
            CartesianCoordinate::Direction { .. } => {
                r.direction_only += 1;
                continue;
            }
            CartesianCoordinate::Invalid => {
                r.invalid += 1;
                continue;
            }
        };
        let Some((key, pos)) = locate([0, 1, 2].map(|i| p[i] * scale[i] - origin[i])) else {
            r.out_of_range += 1;
            continue;
        };
        let rgb = point
            .color
            .map_or([0; 3], |c| [c.red, c.green, c.blue].map(unit_to_u8));
        let intensity = point.intensity.map_or(0, unit_to_u8);
        r.kept += 1;
        out.push(
            key,
            PointRecord {
                pos,
                scan: index,
                rgb,
                intensity,
            },
        )?;
    }
    progress.add_points(r.read % REPORT_EVERY);
    if r.read != cloud.records {
        return Err(Error::Input(format!(
            "scan {} states {} points but holds {}",
            usize::from(index) + 1,
            cloud.records,
            r.read
        )));
    }
    (r.spill_bytes, r.checksum) = out.finish()?;
    Ok(r)
}

#[inline]
fn unit_to_u8(v: f32) -> u8 {
    // `as` maps NaN to 0 and limits the rest to 0..=255.
    (v * 255.0).round() as u8
}

/// What tells a scan file from others, without reading its points.
pub fn source_of(path: &Path) -> Result<Source> {
    let guid = match kind_of(path)? {
        Kind::E57 => {
            let file = File::open(path).context(|| "cannot open the E57 file".into())?;
            let reader = E57Reader::new(BufReader::new(file))
                .context(|| "this is not a readable E57 file".into())?;
            reader.guid().to_owned()
        }
        _ => fingerprint(path).context(|| "cannot read the scan file".into())?,
    };
    let meta = fs::metadata(path).context(|| "cannot read the scan file's size".into())?;
    let modified = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs());
    let file = path.file_name().unwrap_or_default();
    Ok(Source {
        file: file.to_string_lossy().into_owned(),
        bytes: meta.len(),
        modified_unix_s: modified,
        guid,
    })
}

/// Files without a name of their own are told apart by their start and end.
fn fingerprint(path: &Path) -> std::io::Result<String> {
    const PART: u64 = 1 << 16;
    let mut file = File::open(path)?;
    let size = file.metadata()?.len();
    let mut bytes = Vec::new();
    (&file).take(PART).read_to_end(&mut bytes)?;
    file.seek(SeekFrom::Start(size.saturating_sub(PART)))?;
    file.take(PART).read_to_end(&mut bytes)?;
    let sum = bytes.iter().fold(size, |sum, b| mix(sum ^ u64::from(*b)));
    Ok(format!("{sum:016x}"))
}

/// Reads a scan's description, repairing its rotation if needed.
pub(crate) fn describe_scan(index: u16, cloud: &mut PointCloud) -> Result<Scan> {
    let mut warnings = Vec::new();
    let has = |name: RecordName| cloud.prototype.iter().any(|r| r.name == name);
    let has_color = has(RecordName::ColorRed);
    let has_intensity = has(RecordName::Intensity);

    if intensity_range_unknown(cloud) {
        warnings.push(
            "intensity has no stated range, so stored intensity will be almost uniform".into(),
        );
    }
    let pose = match &mut cloud.transform {
        None => None,
        Some(t) => {
            let q = &mut t.rotation;
            let norm = (q.w * q.w + q.x * q.x + q.y * q.y + q.z * q.z).sqrt();
            let moved = [t.translation.x, t.translation.y, t.translation.z];
            if !norm.is_finite() || norm < 1e-6 || !moved.iter().all(|v| v.is_finite()) {
                return Err(Error::Input(format!(
                    "scan {} has an unusable pose",
                    usize::from(index) + 1
                )));
            }
            // The crate assumes a unit quaternion; any other would scale the
            // scan without notice.
            if (norm - 1.0).abs() > 1e-6 {
                warnings.push(format!(
                    "rotation had length {norm:.6} instead of 1 and was corrected"
                ));
            }
            q.w /= norm;
            q.x /= norm;
            q.y /= norm;
            q.z /= norm;
            Some(Pose {
                translation: moved,
                rotation: [q.w, q.x, q.y, q.z],
            })
        }
    };
    Ok(Scan {
        index,
        name: cloud.name.clone(),
        guid: cloud.guid.clone(),
        points: cloud.records,
        pose,
        has_color,
        has_intensity,
        warnings,
        result: None,
    })
}

/// Float intensity without limits is scaled over the whole float range, which
/// squashes every value to about the middle.
fn intensity_range_unknown(cloud: &PointCloud) -> bool {
    let limits = cloud.intensity_limits.as_ref();
    let has_limits = limits.is_some_and(|l| l.intensity_min.is_some() && l.intensity_max.is_some());
    let intensity = cloud
        .prototype
        .iter()
        .find(|r| r.name == RecordName::Intensity);
    let unbounded = match intensity.map(|r| &r.data_type) {
        Some(RecordDataType::Single { min, max }) => min.is_none() || max.is_none(),
        Some(RecordDataType::Double { min, max }) => min.is_none() || max.is_none(),
        _ => false,
    };
    unbounded && !has_limits
}

/// The first usable point of an E57 file, in meters.
fn first_point(source: &Path, clouds: &[PointCloud], scale: [f64; 3]) -> Result<Option<[f64; 3]>> {
    const LOOK_AT_MOST: usize = 1_000_000;
    let mut reader = open_source(source)?;
    for (i, cloud) in clouds.iter().enumerate() {
        let what = || format!("cannot read scan {}", i + 1);
        let points = reader.pointcloud_simple(cloud).context(what)?;
        for point in points.take(LOOK_AT_MOST) {
            if let CartesianCoordinate::Valid { x, y, z } = point.context(what)?.cartesian {
                let p = [x, y, z];
                // Anything beyond the size of the Earth is a glitch.
                if p.iter().all(|v| v.abs() < 1e8) {
                    return Ok(Some([0, 1, 2].map(|i| p[i] * scale[i])));
                }
            }
        }
    }
    Ok(None)
}

/// Checks the checksum of every page of an E57 file. Other files have none.
pub fn check_crc(source: &Path) -> Result<()> {
    if kind_of(source)? != Kind::E57 {
        return Ok(());
    }
    let file = File::open(source).context(|| "cannot open the E57 file".into())?;
    let reader = BufReader::with_capacity(1 << 20, file);
    E57Reader::validate_crc(reader)
        .context(|| "the E57 file is damaged".into())
        .map(drop)
}
