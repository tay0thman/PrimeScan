//! Saves a finished analysis as a folder of its own: the elements, their
//! geometry for other programs and, if wanted, the scan.

use crate::edit::sort_changed;
use crate::elements::{Element, ElementsFile};
use crate::error::{Context, Error, Result};
use crate::ingest::{source_of, IngestOptions};
use crate::manifest::{
    finish_file, Labels, Manifest, Source, WorkFolder, ELEMENTS, LEVELS, REMOVED, UNCLEAR,
};
use crate::mesh::{cuts, is_underside, openings_by_wall};
use crate::progress::Progress;
use crate::sat::Sat;
use crate::solid::{detailed_solids, solids, Solid};
use rayon::prelude::*;
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering::Relaxed;

pub const GEOMETRY: &str = "model.sat";
/// Folder for the scan as it was received.
pub const SCAN: &str = "scan";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Saved {
    pub elements: usize,
    /// Elements that could not be built as a solid. They are only in
    /// elements.json.
    pub not_built: Vec<String>,
    pub files: usize,
    pub bytes: u64,
}

impl Saved {
    /// Names what is not in the geometry, if there is anything.
    pub fn missing(&self) -> Option<String> {
        const MOST: usize = 20;
        let n = self.not_built.len();
        let names = self.not_built[..n.min(MOST)].join(", ");
        let more = match n.saturating_sub(MOST) {
            0 => String::new(),
            more => format!(" and {more} more"),
        };
        (n > 0).then(|| format!("Not in {GEOMETRY}, as no solid could be built: {names}{more}"))
    }
}

/// One file to copy.
struct Copy {
    from: PathBuf,
    to: PathBuf,
    bytes: u64,
}

/// Saves the elements in `work` and their geometry to the folder `out`. With
/// the original `scans`, those files and the prepared points go there as well, so
/// that the saved folder can be opened and analyzed like the first one. The
/// thinned copy is left out, because the next analysis makes it again. The
/// geometry is clean, or detailed where elements have a detail.
pub fn save_project(
    work: &Path,
    out: &Path,
    scans: &[PathBuf],
    detailed: bool,
    progress: &Progress,
) -> Result<Saved> {
    let changed = |m: &Manifest| m.labels == Labels::Done && !m.changed.is_empty();
    let is_changed = changed(&WorkFolder::existing(work)?.load_complete()?);
    if is_changed {
        progress.note("Sorting the points where elements were changed");
        sort_changed(work, &IngestOptions::default(), progress)?;
    }
    let folder = WorkFolder::existing(work)?;
    let manifest = folder.load_complete()?;
    if !folder.elements_path().exists() {
        return Err(Error::WorkFolder(
            "there is nothing to save yet; analyze the scan first".into(),
        ));
    }
    if !manifest.is_sorted() {
        return Err(Error::WorkFolder(
            "the analysis was interrupted in this folder; run it again first".into(),
        ));
    }
    let with_scan = !scans.is_empty();
    let scans = if with_scan {
        originals(&manifest, scans)?
    } else {
        vec![]
    };
    let same = is_same(work, out);
    if !same {
        check_target(out, &manifest, with_scan)?;
    }
    let elements = ElementsFile::load(&folder.elements_path())?;

    let mut copies = vec![];
    if !same {
        copies.push(copy_of(work, out, Path::new(ELEMENTS))?);
        if folder.levels_path().exists() {
            copies.push(copy_of(work, out, Path::new(LEVELS))?);
        }
        if with_scan {
            // To go on with what a person should check.
            for name in [UNCLEAR, REMOVED] {
                if work.join(name).exists() {
                    copies.push(copy_of(work, out, Path::new(name))?);
                } else if out.join(name).exists() {
                    fs::remove_file(out.join(name))
                        .context(|| format!("cannot remove the old {name}"))?;
                }
            }
            for tile in &manifest.tiles {
                let name = Path::new("tiles").join(tile.key.file_name());
                copies.push(copy_of(work, out, &name)?);
            }
        }
    }
    let mut names = HashSet::new();
    for (i, (scan, bytes)) in scans.iter().enumerate() {
        let name = scan.file_name().unwrap_or_default().to_string_lossy();
        // Files from several folders can have the same name.
        let name = if names.insert(name.to_lowercase()) {
            name.into_owned()
        } else {
            format!("{} {name}", i + 1)
        };
        let to = out.join(SCAN).join(name);
        if !is_same(scan, &to) {
            copies.push(Copy {
                from: scan.clone(),
                to,
                bytes: *bytes,
            });
        }
    }
    progress
        .bytes_total
        .store(copies.iter().map(|c| c.bytes).sum(), Relaxed);
    fs::create_dir_all(out).context(|| format!("cannot create {}", out.display()))?;
    remove_meshes(out)?;
    let geometry = write_geometry(&elements, out, detailed)?;
    let mut bytes = geometry.bytes;
    for c in &copies {
        copy(c, progress)?;
        bytes += c.bytes;
    }
    let mut files = copies.len() + 1;
    if with_scan && !same {
        // Last, because only then the folder is complete.
        let c = copy_of(work, out, Path::new("manifest.json"))?;
        copy(&c, progress)?;
        bytes += c.bytes;
        files += 1;
    }
    Ok(Saved {
        elements: elements.elements.len(),
        not_built: geometry.not_built,
        files,
        bytes,
    })
}

/// The files that were analyzed, in their order, with their sizes.
fn originals(manifest: &Manifest, given: &[PathBuf]) -> Result<Vec<(PathBuf, u64)>> {
    let mut found = vec![];
    for path in given {
        found.push((path, source_of(path)?));
    }
    let mut out = vec![];
    let mut missing = vec![];
    for s in manifest.sources() {
        let same = |f: &&(&PathBuf, Source)| (f.1.bytes, &f.1.guid) == (s.bytes, &s.guid);
        match found.iter().find(same) {
            Some((path, _)) => out.push(((*path).clone(), s.bytes)),
            None => missing.push(s.file.as_str()),
        }
    }
    match (missing.as_slice(), manifest.files.is_empty()) {
        ([], _) => Ok(out),
        (_, true) => Err(Error::Input(
            "this is not the scan that was analyzed; choose the original scan file".into(),
        )),
        (names, false) => Err(Error::Input(format!(
            "these files of the scan are missing: {}. Choose all files that were analyzed",
            some_of(names)
        ))),
    }
}

fn some_of(names: &[&str]) -> String {
    const SHOWN: usize = 4;
    let mut text = names[..names.len().min(SHOWN)].join(", ");
    if names.len() > SHOWN {
        text += &format!(" and {} more", names.len() - SHOWN);
    }
    text
}

fn is_same(a: &Path, b: &Path) -> bool {
    matches!((a.canonicalize(), b.canonicalize()), (Ok(a), Ok(b)) if a == b)
}

/// Only a new or empty folder, or an earlier save of the same scan.
fn check_target(out: &Path, manifest: &Manifest, with_scan: bool) -> Result<()> {
    if let Some(other) = WorkFolder::load_from(out)? {
        if other.source != manifest.source {
            return Err(Error::Input(
                "that folder holds a project of another scan; choose a new name".into(),
            ));
        }
        if !with_scan {
            return Err(Error::Input(
                "that folder holds this project with its scan; include the scan again or \
                 choose a new name"
                    .into(),
            ));
        }
        return Ok(());
    }
    let mut entries = fs::read_dir(out).into_iter().flatten().flatten();
    if !out.join(ELEMENTS).exists() && entries.next().is_some() {
        return Err(Error::Input(
            "that folder already holds other files; choose a new name".into(),
        ));
    }
    Ok(())
}

fn copy_of(work: &Path, out: &Path, name: &Path) -> Result<Copy> {
    let from = work.join(name);
    let meta = fs::metadata(&from).context(|| format!("cannot find {}", name.display()))?;
    Ok(Copy {
        from,
        to: out.join(name),
        bytes: meta.len(),
    })
}

/// Copies in pieces, so that it can be watched and stopped. The file gets its
/// name when it is complete.
fn copy(c: &Copy, progress: &Progress) -> Result<()> {
    let name = c.to.file_name().unwrap_or_default().to_string_lossy();
    let what = || format!("cannot copy {name}");
    if let Some(folder) = c.to.parent() {
        fs::create_dir_all(folder).context(what)?;
    }
    let mut from = File::open(&c.from).context(what)?;
    let part = c.to.with_file_name(format!("{name}.part"));
    let mut to = File::create(&part).context(what)?;
    let mut block = vec![0; (8 << 20).min(c.bytes as usize + 1)];
    loop {
        if progress.stopping() {
            drop(to);
            fs::remove_file(&part).context(what)?;
            return Err(Error::Stopped);
        }
        let n = from.read(&mut block).context(what)?;
        if n == 0 {
            break;
        }
        to.write_all(&block[..n]).context(what)?;
        progress.bytes_done.fetch_add(n as u64, Relaxed);
    }
    // A scan is recognized by its date, too.
    if let Ok(modified) = from.metadata().and_then(|m| m.modified()) {
        to.set_modified(modified).context(what)?;
    }
    to.sync_all().context(what)?;
    drop(to);
    fs::rename(&part, &c.to).context(what)
}

/// Earlier versions saved meshes. They would no longer fit to the elements.
fn remove_meshes(folder: &Path) -> Result<()> {
    let mesh = folder.join("model.obj");
    let mut first = String::new();
    if let Ok(file) = File::open(&mesh) {
        // A file of another program may be anything.
        let _ = BufReader::new(file.take(100)).read_line(&mut first);
    }
    if first.starts_with("# scan2prim") {
        for name in ["model.obj", "model.mtl"] {
            let path = folder.join(name);
            if path.exists() {
                fs::remove_file(&path).context(|| format!("cannot remove the old {name}"))?;
            }
        }
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Geometry {
    pub bytes: u64,
    /// Solids in the file. An element has several if its parts are apart.
    pub solids: usize,
    pub not_built: Vec<String>,
}

/// Writes all elements as ACIS solids in the colors of their types, by level
/// and type. The lower side of a slab is no body of its own and stays out.
pub fn write_geometry(file: &ElementsFile, folder: &Path, detailed: bool) -> Result<Geometry> {
    let wider = if detailed {
        cuts(&file.elements)
    } else {
        vec![]
    };
    let openings = openings_by_wall(if detailed { &wider } else { &file.elements });
    let level = |e: &Element| file.levels.iter().position(|l| l.id == e.level);
    let mut order: Vec<&Element> = file.elements.iter().collect();
    order.retain(|e| !is_underside(e));
    order.sort_by_key(|e| (level(e), e.class));
    let build = |e: &&Element| {
        if detailed && e.detail.is_some() {
            return detailed_solids(e);
        }
        let known = openings.get(e.id.as_str());
        solids(e, known.map_or(&[], |v| v.as_slice()))
    };
    let built: Vec<Option<Vec<Solid>>> = order.par_iter().map(build).collect();
    let count = built.iter().flatten().map(Vec::len).sum();
    let missing = order.iter().zip(&built).filter(|(_, b)| b.is_none());
    let not_built = missing.map(|(e, _)| e.id.clone()).collect();

    let path = folder.join(GEOMETRY);
    let what = || format!("cannot write {GEOMETRY}");
    let out = BufWriter::new(File::create(&path).context(what)?);
    let mut sat = Sat::new(out, count, file.origin_shift).context(what)?;
    for (e, built) in order.iter().zip(&built) {
        for s in built.iter().flatten() {
            sat.body(s, e.class.color()).context(what)?;
        }
    }
    finish_file(sat.finish().context(what)?, what)?;
    Ok(Geometry {
        bytes: fs::metadata(&path).map_or(0, |m| m.len()),
        solids: count,
        not_built,
    })
}
