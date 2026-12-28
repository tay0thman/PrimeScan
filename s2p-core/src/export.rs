//! Writes the points of each item type to an E57 file of its own.

use crate::elements::Level;
use crate::error::{Context, Error, Result};
use crate::ingest::IngestOptions;
use crate::items::ItemType;
use crate::levels::{level_ranges, LevelsFile};
use crate::manifest::{Manifest, Tile, WorkFolder};
use crate::merge::for_each_tile;
use crate::progress::Progress;
use crate::rng::mix;
use crate::tile::{PointRecord, TileReader, RECORD_BYTES, TILE_UNITS, UNITS_PER_M};
use e57::{E57Writer, Quaternion, Record, RecordDataType, RecordName, RecordValue};
use e57::{Transform, Translation};
use std::fs;
use std::path::Path;
use std::sync::atomic::Ordering::Relaxed;

/// Points read at a time, for each file being written.
const CHUNK: u64 = 1 << 16;

/// What to write.
#[derive(Clone, Debug, Default)]
pub struct ExportOptions {
    /// Only these types. Empty means every type that has points.
    pub types: Vec<ItemType>,
    /// Only these levels, by name or id. Empty means all.
    pub levels: Vec<String>,
    /// One file per type and level instead of one per type.
    pub by_level: bool,
    /// Replace files that are there already.
    pub overwrite: bool,
}

/// A file that was written.
#[derive(Clone, Debug, PartialEq)]
pub struct Exported {
    pub file: String,
    pub item: ItemType,
    pub points: u64,
    pub bytes: u64,
}

/// One file to write.
struct Job {
    file: String,
    name: String,
    item: ItemType,
    /// Heights to include, from low up to high, relative to the origin shift.
    heights: Vec<(f64, f64)>,
}

/// Writes one E57 file per item type into `folder`, at the position of the
/// original scan. Only `max_ram` and `threads` of `run` are used.
pub fn export(
    work: &Path,
    folder: &Path,
    options: &ExportOptions,
    run: &IngestOptions,
    progress: &Progress,
) -> Result<Vec<Exported>> {
    let work = WorkFolder::existing(work)?;
    let manifest = work.load_complete()?;
    if !manifest.is_sorted() {
        return Err(Error::WorkFolder(
            "finding elements was interrupted in this folder; run s2p fit again".into(),
        ));
    }
    let levels = if work.levels_path().exists() {
        LevelsFile::load(&work.levels_path())?.resolved(manifest.origin_shift)
    } else {
        vec![]
    };
    let mut jobs = jobs(options, &levels)?;
    jobs.retain(|j| tiles(&manifest, j).next().is_some());
    fs::create_dir_all(folder).context(|| "cannot create the export folder".into())?;
    if !options.overwrite {
        let there = jobs.iter().find(|j| folder.join(&j.file).exists());
        if let Some(j) = there {
            return Err(Error::Input(format!(
                "{} is in the export folder already; choose another folder, or --overwrite",
                j.file
            )));
        }
    }
    let total = jobs.iter().flat_map(|j| tiles(&manifest, j));
    let total = total.map(|(_, n)| n).sum();
    progress.points_total.store(total, Relaxed);
    // The largest first, so that no long one is left for the end.
    let points = |j: &Job| tiles(&manifest, j).map(|t| t.1).sum::<u64>();
    jobs.sort_by_key(|j| std::cmp::Reverse(points(j)));

    let threads = run.thread_pool()?;
    let mut out = threads.install(|| {
        for_each_tile(jobs, &Progress::new(), |job| {
            write_file(&work, &manifest, folder, job, progress)
        })
    })?;
    out.retain(|e| e.points > 0);
    out.sort_by(|a, b| (a.item, &a.file).cmp(&(b.item, &b.file)));
    Ok(out)
}

fn jobs(options: &ExportOptions, levels: &[Level]) -> Result<Vec<Job>> {
    let ranges = level_ranges(levels);
    let same = |a: &str, b: &str| a.trim().eq_ignore_ascii_case(b.trim());
    for wanted in &options.levels {
        if !levels
            .iter()
            .any(|l| same(&l.id, wanted) || same(&l.name, wanted))
        {
            let known: Vec<&str> = levels.iter().map(|l| l.id.as_str()).collect();
            return Err(Error::Input(format!(
                "there is no level {wanted}; the levels are {}",
                known.join(", ")
            )));
        }
    }
    if options.by_level && levels.is_empty() {
        return Err(Error::Input(
            "no levels are known yet; run s2p levels first".into(),
        ));
    }
    let chosen: Vec<(&Level, (f64, f64))> = levels
        .iter()
        .zip(ranges)
        .filter(|(l, _)| {
            let mut wanted = options.levels.iter();
            options.levels.is_empty() || wanted.any(|w| same(&l.id, w) || same(&l.name, w))
        })
        .collect();
    let mut types = options.types.clone();
    if types.is_empty() {
        types = ItemType::ALL.to_vec();
    }
    types.sort();
    types.dedup();
    let mut out = vec![];
    for item in types {
        let file = item.label().to_lowercase().replace(' ', "_");
        if options.by_level {
            out.extend(chosen.iter().map(|(l, range)| Job {
                file: format!("{}_{file}.e57", file_part(&l.id)),
                name: format!("{} {}", l.id, item.label()),
                item,
                heights: vec![*range],
            }));
            continue;
        }
        let everything = vec![(f64::NEG_INFINITY, f64::INFINITY)];
        out.push(Job {
            file: format!("{file}.e57"),
            name: item.label().into(),
            item,
            heights: match options.levels.is_empty() {
                true => everything,
                false => chosen.iter().map(|c| c.1).collect(),
            },
        });
    }
    Ok(out)
}

/// Text from `levels.json` that is safe inside a file name.
fn file_part(text: &str) -> String {
    let safe = |c: char| if c.is_alphanumeric() { c } else { '-' };
    text.chars().map(safe).collect()
}

/// Tiles that may hold points for a file, and how many of its type.
fn tiles<'a>(m: &'a Manifest, job: &'a Job) -> impl Iterator<Item = (&'a Tile, u64)> {
    m.tiles.iter().filter_map(|t| {
        let n = t.items.get(&job.item).copied().filter(|n| *n > 0)?;
        let z = |v: u16| t.key.corner()[2] + f64::from(v) / UNITS_PER_M;
        let (low, high) = (z(t.min[2]), z(t.max[2]));
        let inside = job.heights.iter().any(|h| h.0 <= high && low < h.1);
        inside.then_some((t, n))
    })
}

fn write_file(
    work: &WorkFolder,
    manifest: &Manifest,
    folder: &Path,
    job: &Job,
    progress: &Progress,
) -> Result<Exported> {
    let what = || format!("cannot write {}", job.file);
    let (path, tmp) = (
        folder.join(&job.file),
        folder.join(format!("{}.tmp", job.file)),
    );
    let guid = guid(manifest, job);
    let mut points = 0u64;
    {
        // The writer truncates nothing, so a leftover must go first.
        if tmp.exists() {
            fs::remove_file(&tmp).context(what)?;
        }
        let mut file = E57Writer::from_file(&tmp, &guid[0]).context(what)?;
        let mut cloud = file
            .add_pointcloud(&guid[1], prototype(manifest, job))
            .context(what)?;
        cloud.set_name(Some(job.name.clone()));
        let [x, y, z] = manifest.origin_shift;
        cloud.set_transform(Some(Transform {
            rotation: Quaternion::default(),
            translation: Translation { x, y, z },
        }));
        for (tile, count) in tiles(manifest, job) {
            let mut reader = TileReader::open(&work.tile_path(tile.key))?;
            let corner = [tile.key.x, tile.key.y, tile.key.z].map(|k| i64::from(k) * TILE_UNITS);
            for skip in (0..count).step_by(CHUNK as usize) {
                if progress.stopping() {
                    return Err(Error::Stopped);
                }
                let n = CHUNK.min(count - skip);
                let bytes = reader.read_group(job.item, skip, n)?;
                for r in bytes.as_chunks::<RECORD_BYTES>().0 {
                    let r = PointRecord::from_bytes(r);
                    let at: [i64; 3] = std::array::from_fn(|i| corner[i] + i64::from(r.pos[i]));
                    let z = at[2] as f64 / UNITS_PER_M;
                    if !job.heights.iter().any(|h| h.0 <= z && z < h.1) {
                        continue;
                    }
                    let mut v = Vec::with_capacity(7);
                    v.extend(at.map(RecordValue::ScaledInteger));
                    v.extend(r.rgb.map(|c| RecordValue::Integer(i64::from(c))));
                    v.push(RecordValue::Integer(i64::from(r.intensity)));
                    cloud.add_point(v).context(what)?;
                    points += 1;
                }
                progress.add_points(n);
            }
        }
        cloud.finalize().context(what)?;
        file.finalize().context(what)?;
    }
    if points == 0 {
        // All of its points were outside of the levels.
        fs::remove_file(&tmp).context(what)?;
    } else {
        fs::rename(&tmp, &path).context(what)?;
    }
    Ok(Exported {
        file: job.file.clone(),
        item: job.item,
        points,
        bytes: fs::metadata(&path).map_or(0, |m| m.len()),
    })
}

/// Whole steps of 0.1 mm, as in the tiles, with no more digits than needed.
fn prototype(m: &Manifest, job: &Job) -> Vec<Record> {
    let mut range = [(i64::MAX, i64::MIN); 3];
    for (t, _) in tiles(m, job) {
        for (i, k) in [t.key.x, t.key.y, t.key.z].into_iter().enumerate() {
            let corner = i64::from(k) * TILE_UNITS;
            range[i].0 = range[i].0.min(corner + i64::from(t.min[i]));
            range[i].1 = range[i].1.max(corner + i64::from(t.max[i]));
        }
    }
    let names = [
        RecordName::CartesianX,
        RecordName::CartesianY,
        RecordName::CartesianZ,
    ];
    let mut out: Vec<Record> = names
        .into_iter()
        .zip(range)
        .map(|(name, (min, max))| Record {
            name,
            data_type: RecordDataType::ScaledInteger {
                min,
                max,
                scale: 1.0 / UNITS_PER_M,
                offset: 0.0,
            },
        })
        .collect();
    out.extend([
        Record::COLOR_RED_U8,
        Record::COLOR_GREEN_U8,
        Record::COLOR_BLUE_U8,
    ]);
    out.push(Record {
        name: RecordName::Intensity,
        data_type: RecordDataType::Integer { min: 0, max: 255 },
    });
    out
}

/// Ids for the file and its cloud: the same for the same content.
fn guid(m: &Manifest, job: &Job) -> [String; 2] {
    let mut h = mix(job.item.code() as u64 + 1);
    for (tile, n) in tiles(m, job) {
        h = mix(h ^ tile.checksum ^ n);
    }
    for (low, high) in &job.heights {
        h = mix(mix(h ^ low.to_bits()) ^ high.to_bits());
    }
    [1, 2].map(|which| {
        let (a, b) = (mix(h ^ which), mix(h ^ which ^ 0x5cab));
        let (a, b) = (a.to_be_bytes(), b.to_be_bytes());
        let hex = |b: &[u8]| b.iter().map(|b| format!("{b:02x}")).collect::<String>();
        let parts = [&a[..4], &a[4..6], &a[6..], &b[..2], &b[2..]].map(hex);
        format!("{{{}}}", parts.join("-"))
    })
}
