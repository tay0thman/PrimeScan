//! Follows a work folder and reports what changed.
//!
//! Only reads, and takes no lock, so ingest and labeling can run meanwhile.
//! That is safe because they replace files in one step.

use crate::scene::{Scene, SceneTile};
use glam::DVec3;
use s2p_core::elements::{ElementsFile, Level};
use s2p_core::levels::LevelsFile;
use s2p_core::manifest::{Labels, Manifest, WorkFolder, ELEMENTS, LEVELS, UNCLEAR};
use s2p_core::tile::TileReader;
use std::collections::HashMap;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

const CHECK_EVERY: Duration = Duration::from_millis(700);

type Stamp = Option<(u64, SystemTime)>;

/// What the folder looked like at the last check.
#[derive(Default)]
struct Seen {
    manifest: Stamp,
    elements: Stamp,
    unclear: Stamp,
    levels: Stamp,
    tiles: HashMap<OsString, (Stamp, SceneTile)>,
    last: Option<Manifest>,
    loaded_elements: Option<Arc<ElementsFile>>,
    loaded_unclear: Option<Arc<ElementsFile>>,
    loaded_levels: Option<Vec<Level>>,
    notice: Option<String>,
    levels_notice: Option<String>,
}

pub enum Update {
    Scene(Box<Scene>),
    /// Nothing to show yet, and why.
    Waiting(String),
}

pub struct Watcher {
    pub updates: Receiver<Update>,
    /// Ends the thread when dropped.
    _stop: Sender<()>,
}

impl Watcher {
    /// `wake` is called whenever an update is ready.
    pub fn start(folder: PathBuf, wake: impl Fn() + Send + 'static) -> Self {
        let (send, updates) = channel();
        let (stop, stopped) = channel::<()>();
        std::thread::spawn(move || {
            let mut seen = Seen::default();
            let mut last_message = None;
            loop {
                let update = match check(&folder, &mut seen) {
                    Ok(None) => None,
                    Ok(Some(scene)) => {
                        last_message = None;
                        Some(Update::Scene(Box::new(scene)))
                    }
                    Err(message) if last_message.as_ref() == Some(&message) => None,
                    Err(message) => {
                        last_message = Some(message.clone());
                        Some(Update::Waiting(message))
                    }
                };
                if let Some(update) = update {
                    if send.send(update).is_err() {
                        return;
                    }
                    wake();
                }
                match stopped.recv_timeout(CHECK_EVERY) {
                    Err(RecvTimeoutError::Timeout) => {}
                    _ => return,
                }
            }
        });
        Self {
            updates,
            _stop: stop,
        }
    }
}

/// Reads a folder once.
pub fn read(folder: &Path) -> Result<Scene, String> {
    check(folder, &mut Seen::default())?.ok_or_else(|| "nothing to show".into())
}

fn stamp(path: &Path) -> Stamp {
    let meta = fs::metadata(path).ok()?;
    Some((meta.len(), meta.modified().ok()?))
}

/// Returns a new scene if anything changed since `seen`.
fn check(folder: &Path, seen: &mut Seen) -> Result<Option<Scene>, String> {
    let manifest_now = stamp(&folder.join("manifest.json"));
    let new_manifest = manifest_now != seen.manifest;
    if manifest_now.is_none() {
        if let Some(found) = model_only(folder, seen) {
            return found;
        }
        *seen = Seen::default();
        return Err(if folder.is_dir() {
            "No scan in this folder yet. It appears here as soon as ingest writes to it".into()
        } else {
            "This folder does not exist".into()
        });
    }
    if new_manifest {
        seen.last = WorkFolder::load_from(folder).map_err(|e| e.to_string())?;
        seen.manifest = manifest_now;
    }
    let mut changed = new_manifest;
    let Some(manifest) = &seen.last else {
        return Err("Waiting for ingest to start in this folder".into());
    };
    // The manifest lists tiles only when a step is complete. Until then, look
    // at the tiles themselves.
    let settled = manifest.complete && manifest.labels != Labels::InProgress;
    let tiles: Vec<SceneTile> = if settled {
        seen.tiles.clear();
        manifest.tiles.iter().map(SceneTile::from).collect()
    } else {
        changed |= look_at_tiles(&folder.join("tiles"), &mut seen.tiles);
        seen.tiles.values().map(|(_, t)| *t).collect()
    };

    let elements_path = folder.join(ELEMENTS);
    let elements_now = stamp(&elements_path);
    if elements_now != seen.elements {
        (seen.loaded_elements, seen.notice) = match elements_now {
            None => (None, None),
            Some(_) => match ElementsFile::load(&elements_path) {
                Ok(e) => (Some(Arc::new(e.relative_to(manifest.origin_shift))), None),
                Err(e) => (None, Some(e.to_string())),
            },
        };
        seen.elements = elements_now;
        changed = true;
    }
    let unclear_path = folder.join(UNCLEAR);
    let unclear_now = stamp(&unclear_path);
    if unclear_now != seen.unclear {
        // Without it there is only less to check.
        let file = ElementsFile::load(&unclear_path).ok();
        seen.loaded_unclear = file.map(|f| Arc::new(f.relative_to(manifest.origin_shift)));
        seen.unclear = unclear_now;
        changed = true;
    }
    let levels_path = folder.join(LEVELS);
    let levels_now = stamp(&levels_path);
    // A new manifest can be for another scan, with other floors.
    if levels_now != seen.levels || new_manifest {
        if new_manifest || levels_now.is_none() {
            seen.loaded_levels = None;
        }
        seen.levels_notice = None;
        if levels_now.is_some() {
            match LevelsFile::load(&levels_path) {
                Ok(l) if l.belongs_to(&manifest.source) => {
                    seen.loaded_levels = Some(l.resolved(manifest.origin_shift));
                }
                Ok(_) => seen.levels_notice = Some("levels.json is for another scan".into()),
                // Someone may be halfway through a change, so the levels that
                // were read before stay.
                Err(e) => seen.levels_notice = Some(e.to_string()),
            }
        }
        seen.levels = levels_now;
        changed = true;
    }
    if !changed {
        return Ok(None);
    }
    if tiles.is_empty() {
        // Reported again once there is something, because tiles will change.
        return Err("Reading the scan. Points appear when the first tiles are ready".into());
    }
    Ok(Some(Scene {
        folder: folder.to_owned(),
        origin: DVec3::from_array(manifest.origin_shift),
        tiles,
        scans: Scene::scans_of(manifest),
        scan_bytes: manifest.source.bytes,
        files: manifest.sources().len(),
        elements: seen.loaded_elements.clone(),
        unclear: seen.loaded_unclear.clone(),
        levels: match (&seen.loaded_levels, &seen.loaded_elements) {
            (Some(levels), _) => levels.clone(),
            (None, Some(elements)) => elements.levels.clone(),
            (None, None) => Vec::new(),
        },
        settled,
        notice: match (&seen.notice, &seen.levels_notice) {
            (Some(a), Some(b)) => Some(format!("{a}\n{b}")),
            (a, b) => a.clone().or_else(|| b.clone()),
        },
    }))
}

/// A project that was saved without its scan.
fn model_only(folder: &Path, seen: &mut Seen) -> Option<Result<Option<Scene>, String>> {
    let path = folder.join(ELEMENTS);
    let now = stamp(&path);
    now?;
    if now == seen.elements {
        return Some(Ok(None));
    }
    let file = match ElementsFile::load(&path) {
        Ok(f) => f,
        Err(e) => return Some(Err(e.to_string())),
    };
    *seen = Seen {
        elements: now,
        ..Seen::default()
    };
    Some(Ok(Some(Scene {
        folder: folder.to_owned(),
        origin: DVec3::from_array(file.origin_shift),
        levels: file.levels.clone(),
        elements: Some(Arc::new(file)),
        settled: true,
        ..Scene::default()
    })))
}

/// Refreshes the headers of new and replaced tiles. Returns true if any were.
fn look_at_tiles(dir: &Path, known: &mut HashMap<OsString, (Stamp, SceneTile)>) -> bool {
    let mut changed = false;
    let mut present = Vec::new();
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = entry.file_name();
        let path = entry.path();
        if path.extension().is_none_or(|e| e != "s2ptile") {
            continue;
        }
        let now = stamp(&path);
        present.push(name.clone());
        if known.get(&name).is_some_and(|(before, _)| *before == now) {
            continue;
        }
        // Unreadable now means it is being replaced; the next check gets it.
        if let Ok(reader) = TileReader::open(&path) {
            known.insert(name, (now, SceneTile::from(&reader.header)));
            changed = true;
        }
    }
    let before = known.len();
    if present.len() < before {
        let present: std::collections::HashSet<_> = present.into_iter().collect();
        known.retain(|name, _| present.contains(name));
    }
    changed || known.len() != before
}
