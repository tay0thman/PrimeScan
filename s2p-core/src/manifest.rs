//! The work folder and its `manifest.json`.
//!
//! The manifest records which source file the folder belongs to and which scans
//! are finished, so an interrupted run can carry on.

use crate::error::{Context, Error, Result};
use crate::items::ItemType;
use crate::tile::{TileHeader, TileKey, TILE_SIZE_M, UNITS_PER_M};
use crate::tile_writer::item_counts;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{self, File, TryLockError};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

/// Version 2 groups the points of a tile by item type.
pub const FORMAT_VERSION: u32 = 2;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Manifest {
    pub format_version: u32,
    /// The scan file, or what stands for all of them together.
    pub source: Source,
    /// Each file, if there are several.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<FileEntry>,
    /// World position = stored position + origin shift, in meters.
    pub origin_shift: [f64; 3],
    pub tile_size_m: f64,
    pub units_per_m: f64,
    /// Meters per unit of the scan file along each axis. Already applied. For
    /// several files, each has its own.
    #[serde(default = "meters", skip_serializing_if = "is_meters")]
    pub unit_m: [f64; 3],
    pub scans: Vec<Scan>,
    /// Filled in once every tile is written.
    pub tiles: Vec<Tile>,
    pub complete: bool,
    /// Whether points have been assigned to item types.
    pub labels: Labels,
    /// Boxes in which elements were changed since then: their points are still
    /// sorted as before. Lowest and highest corner.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub changed: Vec<[[f64; 3]; 2]>,
}

fn meters() -> [f64; 3] {
    [1.0; 3]
}

fn is_meters(unit: &[f64; 3]) -> bool {
    *unit == meters()
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Labels {
    #[default]
    None,
    /// Started but not finished: some tiles may already be regrouped.
    InProgress,
    Done,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Source {
    pub file: String,
    pub bytes: u64,
    pub modified_unix_s: u64,
    pub guid: String,
}

/// One of several scan files of a project.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FileEntry {
    #[serde(flatten)]
    pub source: Source,
    #[serde(default = "meters", skip_serializing_if = "is_meters")]
    pub unit_m: [f64; 3],
    /// How many of the scans come from it. They follow each other.
    pub scans: usize,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Scan {
    pub index: u16,
    pub name: Option<String>,
    pub guid: Option<String>,
    /// Point count stated by the scan file, including invalid points.
    pub points: u64,
    /// Scanner pose, or `None` if the file does not give one. Already applied
    /// to the stored points; kept because normals need the scanner position.
    pub pose: Option<Pose>,
    pub has_color: bool,
    pub has_intensity: bool,
    pub warnings: Vec<String>,
    /// Present once the scan is finished.
    pub result: Option<ScanResult>,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Pose {
    pub translation: [f64; 3],
    /// Unit quaternion as w, x, y, z.
    pub rotation: [f64; 4],
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScanResult {
    pub read: u64,
    /// Points stored in tiles.
    pub kept: u64,
    /// Marked by the scanner as having no usable position.
    pub invalid: u64,
    /// Have a direction but no distance, such as shots into the sky.
    pub direction_only: u64,
    /// Not a number, or absurdly far from the building.
    pub out_of_range: u64,
    /// Sum of record hashes of the kept points.
    #[serde(with = "hex")]
    pub checksum: u64,
    pub spill_bytes: u64,
}

impl ScanResult {
    pub fn adds_up(&self) -> bool {
        self.read == self.kept + self.invalid + self.direction_only + self.out_of_range
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tile {
    pub key: TileKey,
    pub count: u64,
    #[serde(with = "hex")]
    pub checksum: u64,
    /// Lowest and highest stored offsets inside the tile, in 0.1 mm.
    pub min: [u16; 3],
    pub max: [u16; 3],
    /// Points per item type; types without points are left out.
    pub items: BTreeMap<ItemType, u64>,
}

impl From<&TileHeader> for Tile {
    fn from(h: &TileHeader) -> Self {
        Self {
            key: h.key,
            count: h.count,
            checksum: h.checksum,
            min: h.min,
            max: h.max,
            items: item_counts(&h.items),
        }
    }
}

/// 64-bit checksums as text, because many JSON readers round large numbers.
pub(crate) mod hex {

    use serde::{de::Error, Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(v: &u64, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&format!("{v:016x}"))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<u64, D::Error> {
        let text = String::deserialize(d)?;
        u64::from_str_radix(&text, 16).map_err(D::Error::custom)
    }
}

impl Manifest {
    pub fn new(source: Source, origin_shift: [f64; 3], scans: Vec<Scan>) -> Self {
        Self {
            format_version: FORMAT_VERSION,
            source,
            files: vec![],
            origin_shift,
            tile_size_m: TILE_SIZE_M,
            units_per_m: UNITS_PER_M,
            unit_m: meters(),
            scans,
            tiles: Vec::new(),
            complete: false,
            labels: Labels::None,
            changed: vec![],
        }
    }

    /// The scan files, one or several.
    pub fn sources(&self) -> Vec<&Source> {
        match self.files.as_slice() {
            [] => vec![&self.source],
            files => files.iter().map(|f| &f.source).collect(),
        }
    }

    /// Whether every point is sorted by the elements there are now.
    pub fn is_sorted(&self) -> bool {
        self.labels != Labels::InProgress && self.changed.is_empty()
    }

    /// Sum of all finished scans.
    pub fn totals(&self) -> ScanResult {
        let mut t = ScanResult::default();
        for r in self.scans.iter().filter_map(|s| s.result.as_ref()) {
            t.read += r.read;
            t.kept += r.kept;
            t.invalid += r.invalid;
            t.direction_only += r.direction_only;
            t.out_of_range += r.out_of_range;
            t.checksum = t.checksum.wrapping_add(r.checksum);
            t.spill_bytes += r.spill_bytes;
        }
        t
    }
}

/// An open work folder. Holding it keeps other runs out; the lock is released
/// by the system even if the process is killed.
#[derive(Debug)]
pub struct WorkFolder {
    root: PathBuf,
    _lock: File,
}

const LOCK: &str = ".s2p.lock";
const MANIFEST: &str = "manifest.json";
const MANIFEST_TMP: &str = "manifest.json.tmp";
pub const ELEMENTS: &str = "elements.json";
pub const LEVELS: &str = "levels.json";
pub const UNCLEAR: &str = "unclear.json";
/// Elements that a person took out.
pub const REMOVED: &str = "removed.json";

impl WorkFolder {
    /// Opens a folder, creating it if needed. Refuses a folder that holds
    /// anything this tool did not write.
    pub fn create(root: &Path) -> Result<Self> {
        fs::create_dir_all(root)
            .context(|| format!("cannot create work folder {}", root.display()))?;
        if !root.join(MANIFEST).exists() {
            let entries = fs::read_dir(root).context(|| "cannot list work folder".into())?;
            for entry in entries {
                let name = entry
                    .context(|| "cannot list work folder".into())?
                    .file_name();
                if name != LOCK && name != MANIFEST_TMP {
                    return Err(Error::WorkFolder(format!(
                        "{} already holds other files; choose an empty or new folder",
                        root.display()
                    )));
                }
            }
        }
        Self::lock(root)
    }

    /// Opens a folder that must already hold a manifest.
    pub fn existing(root: &Path) -> Result<Self> {
        if !root.join(MANIFEST).exists() {
            return Err(Error::WorkFolder(format!(
                "{} is not an s2p work folder",
                root.display()
            )));
        }
        Self::lock(root)
    }

    /// Opens a folder to read from it. Others can do so at the same time, but
    /// not change it.
    pub fn reading(root: &Path) -> Result<Self> {
        if !root.join(MANIFEST).exists() {
            return Self::existing(root);
        }
        Self::locked(root, File::try_lock_shared)
    }

    fn lock(root: &Path) -> Result<Self> {
        Self::locked(root, File::try_lock)
    }

    fn locked(
        root: &Path,
        lock_it: impl Fn(&File) -> std::result::Result<(), TryLockError>,
    ) -> Result<Self> {
        let lock = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(root.join(LOCK))
            .context(|| "cannot create lock file in work folder".into())?;
        match lock_it(&lock) {
            Ok(()) => Ok(Self {
                root: root.to_owned(),
                _lock: lock,
            }),
            Err(TryLockError::WouldBlock) => Err(Error::WorkFolder(
                "another s2p run is using this work folder".into(),
            )),
            Err(TryLockError::Error(source)) => Err(Error::Io {
                what: "cannot lock work folder".into(),
                source,
            }),
        }
    }

    pub fn spill_dir(&self) -> PathBuf {
        self.root.join("spill")
    }

    pub fn tiles_dir(&self) -> PathBuf {
        self.root.join("tiles")
    }

    pub fn spill_path(&self, scan: u16) -> PathBuf {
        self.spill_dir().join(format!("scan-{scan:05}.s2pspill"))
    }

    pub fn tile_path(&self, key: TileKey) -> PathBuf {
        self.tiles_dir().join(key.file_name())
    }

    pub fn elements_path(&self) -> PathBuf {
        self.root.join(ELEMENTS)
    }

    /// Things that were found but could not be told, in the format of
    /// `elements.json`.
    pub fn removed_path(&self) -> PathBuf {
        self.root.join(REMOVED)
    }

    pub fn unclear_path(&self) -> PathBuf {
        self.root.join(UNCLEAR)
    }

    pub fn levels_path(&self) -> PathBuf {
        self.root.join(LEVELS)
    }

    pub fn thin_dir(&self) -> PathBuf {
        self.root.join("thin")
    }

    pub fn load(&self) -> Result<Option<Manifest>> {
        Self::load_from(&self.root)
    }

    /// The manifest of a folder in which ingest has finished.
    pub fn load_complete(&self) -> Result<Manifest> {
        self.load()?
            .filter(|m| m.complete)
            .ok_or_else(|| Error::WorkFolder("ingest has not finished in this folder".into()))
    }

    /// Reads a manifest without locking the folder, for programs that only
    /// look. Safe during a run, because manifests are replaced in one step.
    pub fn load_from(root: &Path) -> Result<Option<Manifest>> {
        let path = root.join(MANIFEST);

        if !path.exists() {
            return Ok(None);
        }
        let text = fs::read(&path).context(|| "cannot read manifest.json".into())?;
        let value: serde_json::Value = serde_json::from_slice(&text)
            .map_err(|e| Error::Corrupt(format!("manifest.json is not valid: {e}")))?;
        // Check the version first: other versions may not parse at all.
        let version = value.get("format_version").and_then(|v| v.as_u64());
        if version != Some(u64::from(FORMAT_VERSION)) {
            return Err(Error::WorkFolder(
                "this work folder was made by a different version of s2p; use a new folder, or ingest again with --restart"
.into(),
            ));
        }
        serde_json::from_value(value)
            .map(Some)
            .map_err(|e| Error::Corrupt(format!("manifest.json is not valid: {e}")))
    }

    /// Replaces the manifest in one step, so a kill leaves the old or the new
    /// one but never half of one.
    pub fn save(&self, manifest: &Manifest) -> Result<()> {
        write_json(&self.root.join(MANIFEST), manifest)
    }

    /// Deletes the temporary per-scan files.
    pub fn remove_spill(&self) -> Result<()> {
        remove_dir(&self.spill_dir())
    }

    pub fn remove_tiles(&self) -> Result<()> {
        remove_dir(&self.tiles_dir())
    }

    pub fn remove_thin(&self) -> Result<()> {
        remove_dir(&self.thin_dir())
    }

    /// Deletes elements that belong to an earlier scan.
    pub fn remove_elements(&self) -> Result<()> {
        crate::edit::forget_earlier(&self.root)?;
        for path in [
            self.elements_path(),
            self.unclear_path(),
            self.removed_path(),
        ] {
            if path.exists() {
                fs::remove_file(path).context(|| "cannot delete old elements".into())?;
            }
        }
        Ok(())
    }

    pub fn root(&self) -> &Path {
        &self.root
    }
}

fn remove_dir(dir: &Path) -> Result<()> {
    if dir.exists() {
        fs::remove_dir_all(dir).context(|| format!("cannot delete {}", dir.display()))?;
    }
    Ok(())
}

/// Replaces a JSON file in one step, so a reader never sees half of it.
pub(crate) fn write_json(path: &Path, value: &impl Serialize) -> Result<()> {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let what = || format!("cannot write {name}");
    let tmp = path.with_extension("json.tmp");
    let mut out = BufWriter::new(File::create(&tmp).context(what)?);
    serde_json::to_writer_pretty(&mut out, value).map_err(|e| Error::Io {
        what: what(),
        source: e.into(),
    })?;
    finish_file(out, what)?;
    fs::rename(&tmp, path).context(what)
}

/// Flushes a buffered file all the way to disk.
pub(crate) fn finish_file(out: BufWriter<File>, what: impl Fn() -> String) -> Result<()> {
    let file = out.into_inner().map_err(|e| Error::Io {
        what: what(),
        source: e.into_error(),
    })?;
    file.sync_all().context(what)
}

/// `write_all` with context, to keep call sites short.
pub(crate) fn write(out: &mut impl Write, bytes: &[u8], what: &str) -> Result<()> {
    out.write_all(bytes).context(|| what.to_string())
}
