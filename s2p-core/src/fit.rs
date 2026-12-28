//! What finding pipes and finding ducts have in common.

use crate::checks::respect;
use crate::elements::{Element, ElementsFile, ElementsSource, Level, Shape, SCHEMA_VERSION};
use crate::error::{Context, Error, Result};
use crate::geom::V3;
use crate::ingest::IngestOptions;
use crate::items::{listed, tally};
use crate::label::{label_in, store, DEFAULT_TOLERANCE_M};
use crate::levels::LevelsFile;
use crate::manifest::{Manifest, WorkFolder};
use crate::progress::Progress;
use crate::region::{repeats, Region};
use crate::thin::{read_thin, read_thin_bytes, ThinIndex, ThinRecord, ThinTile};
use crate::tile::{TileKey, UNITS_PER_M};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};

/// `method` of the elements found by this tool.
pub(crate) const METHOD: &str = "geometry";

/// Work folder and manifest of an ingested scan.
pub fn open(work: &Path) -> Result<(WorkFolder, Manifest)> {
    let work = WorkFolder::existing(work)?;
    let manifest = work.load_complete()?;
    Ok((work, manifest))
}

/// The thinned copy, which has to exist already. Only its tiles in the region
/// that is analyzed.
pub(crate) fn thinned(
    work: &WorkFolder,
    manifest: &Manifest,
    options: &IngestOptions,
) -> Result<ThinIndex> {
    let mut index = ThinIndex::load(work, manifest)
        .ok_or_else(|| Error::WorkFolder("the scan has not been thinned yet".into()))?;
    if let Some(r) = options.region {
        if !r.is_usable() {
            return Err(Error::Input("the box to analyze is empty".into()));
        }
        index.tiles.retain(|t| r.touches(t.key));
        if index.tiles.is_empty() {
            return Err(Error::Input(
                "there are no points in the box to analyze".into(),
            ));
        }
    }
    Ok(index)
}

/// Finds elements, writes them to `elements.json` in place of the earlier ones
/// that `replaces` picks, and marks their points in the tiles. If earlier ones
/// came from elsewhere, the old file is kept under the returned name. `find`
/// gets the elements that stay, and `found` returns the new ones and others
/// that they replace as well.
pub(crate) fn replace<T>(
    work: &Path,
    replaces: impl Fn(&Element) -> bool,
    options: &IngestOptions,
    progress: &Progress,
    find: impl FnOnce(&WorkFolder, &Manifest, &[Element]) -> Result<T>,
    found: impl Fn(&T) -> (&[Element], &[Element]),
) -> Result<(T, Option<&'static str>)> {
    const PREVIOUS: &str = "elements.previous.json";
    let mut kept_in = None;
    // Where points can belong to something else than before.
    let mut changed: Vec<(V3, V3)> = options.region.iter().map(|r| r.bounds()).collect();
    let (file, result) = {
        let (work, manifest) = open(work)?;
        let path = work.elements_path();
        let earlier = if path.exists() {
            Some(ElementsFile::load(&path)?.relative_to(manifest.origin_shift))
        } else {
            None
        };
        let (mut old, mut others): (Vec<Element>, Vec<Element>) = earlier
            .iter()
            .flat_map(|f| f.elements.iter().cloned())
            .partition(|e| {
                // What a review decided stays, unless all is searched again.
                let mine = |r: &Region| r.has(e) && e.review.is_none();
                let again = !e.is_checked() && (replaces(e) || options.anew && is_searched(e));
                again && options.region.as_ref().is_none_or(mine)
            });
        if old.iter().any(|e| e.method != METHOD) {
            let copy = path.with_file_name(PREVIOUS);
            fs::copy(&path, copy).context(|| "cannot keep the earlier elements".into())?;
            kept_in = Some(PREVIOUS);
        }
        let result = find(&work, &manifest, &others)?;
        let (new, gone) = found(&result);
        progress.note(match listed(&tally(new.iter().map(|e| e.class))) {
            n if n.is_empty() => "Found nothing here".to_owned(),
            n => format!("Found {n}"),
        });
        let mut elements = new.to_vec();
        old.extend(others.extract_if(.., |e| !e.is_checked() && gone.iter().any(|g| g.id == e.id)));
        let decided: Vec<&Element> = others.iter().filter(|e| e.is_checked()).collect();
        respect(&mut elements, &decided, &removed(&work, &manifest)?);
        if options.region.is_some() {
            // Larger ones that reach into the region are still there.
            elements.retain(|e| !others.iter().any(|o| repeats(o, e)));
        }
        if options.region.is_some() || !decided.is_empty() {
            rename(&mut elements, &others);
        }
        changed.extend(old.iter().flat_map(|e| e.bodies().map(around)));
        elements.extend(others);
        elements.sort_by_key(|e| e.class);
        // What connected to something that is gone now ends there.
        let ids: HashSet<String> = elements.iter().map(|e| e.id.clone()).collect();
        for e in &mut elements {
            e.connects.retain(|id| ids.contains(id));
        }
        let file = ElementsFile {
            schema_version: SCHEMA_VERSION.into(),
            source: ElementsSource {
                file: manifest.source.file.clone(),
                scan_count: manifest.scans.len(),
                points_read: manifest.totals().read,
            },
            units: "m".into(),
            origin_shift: manifest.origin_shift,
            levels: LevelsFile::load(&work.levels_path())?.resolved(manifest.origin_shift),
            elements,
        };
        (file, result)
    };
    // From now on, going back to before a review would lose this.
    if !options.in_review {
        crate::edit::forget_earlier(work)?;
    }
    if options.sort_later {
        store(work, file)?;
    } else {
        let only = options.region.is_some().then_some(changed);
        label_in(work, file, DEFAULT_TOLERANCE_M, only, options, progress)?;
    }
    Ok((result, kept_in))
}

/// What a person took out.
pub(crate) fn removed(work: &WorkFolder, manifest: &Manifest) -> Result<Vec<Element>> {
    let path = work.removed_path();
    if !path.exists() {
        return Ok(vec![]);
    }
    let file = ElementsFile::load(&path)?;
    Ok(file.relative_to(manifest.origin_shift).elements)
}

/// Whether there is a search that finds such elements.
fn is_searched(e: &Element) -> bool {
    crate::ducts::is_rect(e)
        || crate::pipes::is_round(e)
        || crate::building::is_built(e)
        || crate::beams::is_beam(e)
        || crate::hung::is_hung(e)
        || crate::fitout::stands(e)
}

/// Lowest and highest corner, with some room.
pub(crate) fn around(shape: &Shape) -> (V3, V3) {
    let (a, b) = shape.ends();
    let more = match shape {
        Shape::Slab(_) => 0.3,
        s => 0.1 + s.reach(),
    };
    (
        [0, 1, 2].map(|i| a[i].min(b[i]) - more),
        [0, 1, 2].map(|i| a[i].max(b[i]) + more),
    )
}

/// Gives new elements ids that are not taken.
pub(crate) fn rename(new: &mut [Element], others: &[Element]) {
    let split = |id: &str| {
        let (name, n) = id.rsplit_once('-')?;
        Some((name.to_owned(), n.parse::<u32>().ok()?))
    };
    let mut last: HashMap<String, u32> = HashMap::new();
    for (name, n) in others.iter().filter_map(|e| split(&e.id)) {
        let l = last.entry(name).or_default();
        *l = (*l).max(n);
    }
    let mut names: HashMap<String, String> = HashMap::new();
    for e in new.iter_mut() {
        let Some((name, n)) = split(&e.id) else {
            continue;
        };
        let Some(first) = last.get(&name) else {
            continue;
        };
        let id = format!("{name}-{:06}", first + n);
        names.insert(std::mem::replace(&mut e.id, id.clone()), id);
    }
    for e in new {
        for used in e.host.iter_mut().chain(&mut e.connects) {
            if let Some(id) = names.get(used) {
                used.clone_from(id);
            }
        }
    }
}

/// Index of the level at a height: the highest floor below it.
pub(crate) fn level_at(levels: &[Level], z: f64) -> usize {
    levels.iter().rposition(|l| l.z_floor <= z).unwrap_or(0)
}

/// Whether a run points from high to low coordinates. Results always go from
/// low to high, so they can be compared.
pub(crate) fn is_backward(start: V3, end: V3) -> bool {
    let run = [0, 1, 2].map(|i| end[i] - start[i]);
    run.into_iter()
        .fold(0.0, |a: f64, b| if b.abs() > a.abs() { b } else { a })
        < 0.0
}

/// Order of results within a level.
pub(crate) fn place_in_mm(p: V3) -> [i64; 3] {
    p.map(|v| (v * 1000.0).round() as i64)
}

/// The directions most walls face, and up. Pipes usually follow them.
pub(crate) fn main_directions(cache: &Cache, index: &ThinIndex) -> Result<Vec<V3>> {
    /// Tiles and points per tile that are looked at.
    const TILES: usize = 150;
    const POINTS: usize = 3000;
    /// Steps of half a degree up to 90 degrees.
    const STEPS: usize = 180;
    let mut turns = [0u32; STEPS];
    // Where in its step each one is.
    let mut parts = [0.0f64; STEPS];
    for tile in index
        .tiles
        .iter()
        .step_by(index.tiles.len().div_ceil(TILES).max(1))
    {
        let Some(records) = cache.get(tile.key)? else {
            continue;
        };
        for r in records
            .iter()
            .step_by(records.len().div_ceil(POINTS).max(1))
        {
            if let Some([x, y, z]) = r.normal() {
                if z.abs() < 0.05 && r.spread() < 0.002 {
                    let turn = y.atan2(x) / std::f64::consts::FRAC_PI_2;
                    let turn = turn.rem_euclid(1.0) * STEPS as f64;
                    turns[turn as usize % STEPS] += 1;
                    parts[turn as usize % STEPS] += turn.fract();
                }
            }
        }
    }
    let near = |i: usize| turns[i] + turns[(i + 1) % STEPS] + turns[(i + STEPS - 1) % STEPS];
    let best = (0..STEPS).max_by_key(|&i| near(i)).unwrap_or(0);
    let around = [(STEPS - 1, -1.0), (0, 0.0), (1, 1.0)];
    let place = around.map(|(k, o)| {
        let i = (best + k) % STEPS;
        parts[i] + f64::from(turns[i]) * o
    });
    let place = place.iter().sum::<f64>() / f64::from(near(best).max(1));
    let turn = (best as f64 + place) / STEPS as f64 * std::f64::consts::FRAC_PI_2;
    let (s, c) = turn.sin_cos();
    Ok(vec![[c, s, 0.0], [-s, c, 0.0], [0.0, 0.0, 1.0]])
}

/// Thinned tiles that were read recently. Neighbors are needed several times.
pub(crate) struct Cache<'a> {
    region: Option<Region>,
    work: &'a WorkFolder,
    tiles: HashMap<TileKey, &'a ThinTile>,
    kept: Mutex<Kept>,
    limit: u64,
}

#[derive(Default)]
struct Kept {
    tiles: HashMap<TileKey, Arc<Vec<ThinRecord>>>,
    order: VecDeque<TileKey>,
    bytes: u64,
}

impl<'a> Cache<'a> {
    pub fn new(work: &'a WorkFolder, index: &'a ThinIndex, options: &IngestOptions) -> Self {
        let limit = options.max_ram / 4;
        Self {
            region: options.region,
            work,
            tiles: index.tiles.iter().map(|t| (t.key, t)).collect(),
            kept: Mutex::default(),
            limit,
        }
    }

    fn kept(&self) -> std::sync::MutexGuard<'_, Kept> {
        // A panic elsewhere leaves the list itself intact.
        self.kept.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The records of a tile as they are stored, and only those in the region.
    pub fn stored(&self, key: TileKey) -> Result<Option<Vec<u8>>> {
        let Some(tile) = self.tiles.get(&key) else {
            return Ok(None);
        };
        if self.region.is_none_or(|r| r.covers(key)) {
            return read_thin_bytes(self.work, tile).map(Some);
        }
        let records = self.get(key)?;
        Ok(records.map(|r| r.iter().flat_map(|r| r.to_bytes()).collect()))
    }

    /// Number of records in a tile, also of those outside the region.
    pub fn records(&self, key: TileKey) -> u64 {
        self.tiles.get(&key).map_or(0, |t| t.count)
    }

    pub fn get(&self, key: TileKey) -> Result<Option<Arc<Vec<ThinRecord>>>> {
        let Some(tile) = self.tiles.get(&key) else {
            return Ok(None);
        };
        if let Some(t) = self.kept().tiles.get(&key) {
            return Ok(Some(t.clone()));
        }
        let mut records = read_thin(self.work, tile)?;
        if let Some(r) = self.region.filter(|r| !r.covers(key)) {
            let corner = key.corner();
            let at =
                |p: &ThinRecord| [0, 1, 2].map(|i| corner[i] + f64::from(p.pos[i]) / UNITS_PER_M);
            records.retain(|p| r.contains(at(p)));
        }
        let records = Arc::new(records);
        let size = |r: &Vec<ThinRecord>| std::mem::size_of_val(r.as_slice()) as u64;
        let mut kept = self.kept();
        if kept.tiles.insert(key, records.clone()).is_none() {
            kept.order.push_back(key);
            kept.bytes += size(&records);
        }
        while kept.bytes > self.limit {
            let Some(old) = kept.order.pop_front() else {
                break;
            };
            if let Some(r) = kept.tiles.remove(&old) {
                kept.bytes -= size(&r);
            }
        }
        Ok(Some(records))
    }
}
