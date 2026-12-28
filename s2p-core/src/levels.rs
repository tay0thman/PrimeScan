//! `levels.json`: the floors of the building, found by the tool and corrected
//! by hand where needed. A correction always wins.
//!
//! Heights are in meters, as in the scan file.

use crate::elements::Level;
use crate::error::{Context, Error, Result};
use crate::floors::{find_floors, Found, Why};
use crate::ingest::IngestOptions;
use crate::manifest::{write_json, Source, WorkFolder};
use crate::progress::Progress;
use crate::thin::ThinIndex;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs;
use std::path::Path;

pub const SCHEMA_VERSION: &str = "0.1.0";

const NOTE: &str = "To correct the floors, change, add or remove entries under 'levels' and save. \
                    Heights are in meters. s2p never overwrites your changes.";

/// The file as it is on disk. Only `levels` is required, so it can also be
/// written by hand from scratch.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LevelsFile {
    #[serde(default = "current_version")]
    pub schema_version: String,
    #[serde(default)]
    pub note: String,
    #[serde(default = "meters")]
    pub units: String,
    pub levels: Vec<LevelEntry>,
    /// What the tool found. Differences with `levels` are changes by hand.
    #[serde(default)]
    pub detected: Detected,
    /// The scan the floors belong to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<Source>,
}

fn current_version() -> String {
    SCHEMA_VERSION.into()
}

fn meters() -> String {
    "m".into()
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LevelEntry {
    /// Elements refer to it. Given out automatically if missing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub name: String,
    pub z_floor: f64,
    #[serde(default)]
    pub z_ceiling: Option<f64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Detected {
    pub levels: Vec<LevelEntry>,
    /// Floor area of each level, in the same order.
    #[serde(default)]
    pub area_m2: Vec<f64>,
    /// Large surfaces that were not taken for a floor, and why.
    #[serde(default)]
    pub not_used: Vec<NotUsed>,
    /// False if up and down had to be told from the free space alone.
    #[serde(default)]
    pub scanner_positions_used: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NotUsed {
    pub z: f64,
    pub area_m2: f64,
    pub why: String,
}

impl LevelsFile {
    pub fn load(path: &Path) -> Result<Self> {
        let invalid = |why: String| Error::Input(format!("levels.json is not valid: {why}"));
        let bytes = fs::read(path).context(|| "cannot read levels.json".into())?;
        // Some editors put an invisible mark at the start.
        let text = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&bytes);
        let file: Self = serde_json::from_slice(text).map_err(|e| invalid(e.to_string()))?;
        let minor = |v: &str| v.rsplit_once('.').map(|(m, _)| m.to_owned());
        if minor(&file.schema_version) != minor(SCHEMA_VERSION) {
            return Err(invalid(format!(
                "it has schema {}, this version of s2p reads {SCHEMA_VERSION}",
                file.schema_version
            )));
        }
        if file.units != "m" {
            return Err(invalid("heights must be in meters".into()));
        }
        file.check().map_err(invalid)?;
        Ok(file)
    }

    fn check(&self) -> std::result::Result<(), String> {
        /// Higher than any building, in case someone types millimeters.
        const LIMIT_M: f64 = 10_000.0;
        if self.levels.is_empty() {
            return Err("it needs at least one level".into());
        }
        let mut ids = HashSet::new();
        for l in &self.levels {
            let heights = [Some(l.z_floor), l.z_ceiling];
            if heights.iter().flatten().any(|z| z.abs() > LIMIT_M) {
                return Err(format!("the height of '{}' is not in meters", l.name));
            }
            if l.z_ceiling.is_some_and(|c| c <= l.z_floor) {
                return Err(format!(
                    "the ceiling of '{}' is not above its floor",
                    l.name
                ));
            }
            if l.id.as_ref().is_some_and(|id| !ids.insert(id)) {
                return Err(format!("the id of '{}' is used twice", l.name));
            }
            let same = |o: &&LevelEntry| (o.z_floor - l.z_floor).abs() < 0.001;
            if self.levels.iter().filter(same).count() > 1 {
                return Err(format!("'{}' has the same floor as another level", l.name));
            }
        }
        Ok(())
    }

    /// Whether someone changed the levels by hand.
    pub fn edited(&self) -> bool {
        self.levels != self.detected.levels
    }

    /// Whether the floors belong to this scan. A file written by hand does not
    /// say, and is trusted.
    pub fn belongs_to(&self, source: &Source) -> bool {
        self.source.as_ref().is_none_or(|s| s == source)
    }

    /// The levels from low to high, as used by all later steps. Heights are
    /// relative to the origin shift.
    pub fn resolved(&self, origin_shift: [f64; 3]) -> Vec<Level> {
        let mut used: HashSet<String> = self.levels.iter().filter_map(|l| l.id.clone()).collect();
        let mut entries: Vec<&LevelEntry> = self.levels.iter().collect();
        entries.sort_by(|a, b| a.z_floor.total_cmp(&b.z_floor));
        entries
            .into_iter()
            .map(|l| {
                let id = l.id.clone().unwrap_or_else(|| {
                    let mut n = self.levels.len();
                    while used.contains(&format!("L{n}")) {
                        n += 1;
                    }
                    let id = format!("L{n}");
                    used.insert(id.clone());
                    id
                });
                let by_hand = !self.detected.levels.contains(l);
                Level {
                    id,
                    name: l.name.clone(),
                    z_floor: l.z_floor - origin_shift[2],
                    z_ceiling: l.z_ceiling.map(|z| z - origin_shift[2]),
                    origin: if by_hand { "user" } else { "auto" }.into(),
                }
            })
            .collect()
    }
}

/// Height range of each level, from just below its floor to just below the
/// next. Works for levels in any order.
pub fn level_ranges(levels: &[Level]) -> Vec<(f64, f64)> {
    /// Floor points scatter around the floor height.
    const BELOW_FLOOR_M: f64 = 0.1;
    let floors = levels.iter().map(|l| l.z_floor);
    let lowest = floors.clone().fold(f64::INFINITY, f64::min);
    floors
        .clone()
        .map(|z| {
            let next = floors.clone().filter(|&f| f > z);
            let top = next.fold(f64::INFINITY, f64::min) - BELOW_FLOOR_M;
            let bottom = if z <= lowest {
                f64::NEG_INFINITY
            } else {
                z - BELOW_FLOOR_M
            };
            (bottom, top)
        })
        .collect()
}

/// Levels of a work folder after a run.
#[derive(Clone, Debug)]
pub struct Levels {
    /// The file now in the work folder.
    pub file: LevelsFile,
    /// What the scan itself says. The same as in the file, unless that was
    /// changed by hand.
    pub detected: Detected,
}

/// Finds the floors and writes `levels.json`, unless it was edited by hand.
/// The thinned copy must exist. `reset` discards changes by hand.
pub fn levels(
    work: &Path,
    options: &IngestOptions,
    reset: bool,
    progress: &Progress,
) -> Result<Levels> {
    let work = WorkFolder::existing(work)?;
    let manifest = work.load_complete()?;
    let path = work.levels_path();
    let edited = if reset || !path.exists() {
        None
    } else {
        // Checked before the work starts.
        let hint = "; correct it, or use --reset to find the floors again";
        let file = LevelsFile::load(&path).map_err(|e| Error::Input(format!("{e}{hint}")))?;
        let ours = file.belongs_to(&manifest.source);
        if !ours && file.edited() {
            return Err(Error::Input(
                "levels.json was edited by hand for another scan; move it elsewhere, or use \
                 --reset to replace it"
                    .into(),
            ));
        }
        file.edited().then_some(file)
    };
    let index = ThinIndex::load(&work, &manifest)
        .ok_or_else(|| Error::WorkFolder("the scan has not been thinned yet".into()))?;
    let found = find_floors(&work, &index, options, progress)?;
    let detected = describe(&found, manifest.origin_shift[2]);
    if let Some(file) = edited {
        return Ok(Levels { file, detected });
    }
    if detected.levels.is_empty() {
        return Err(Error::Input(
            "no floor was found; write levels.json by hand".into(),
        ));
    }
    let file = LevelsFile {
        schema_version: SCHEMA_VERSION.into(),
        note: NOTE.into(),
        units: meters(),
        levels: detected.levels.clone(),
        detected: detected.clone(),
        source: Some(manifest.source),
    };
    write_json(&path, &file)?;
    Ok(Levels { file, detected })
}

fn describe(found: &Found, origin_z: f64) -> Detected {
    // Tenths of a millimeter, as fine as the points themselves.
    let height = |z: f64| ((z + origin_z) * 1e4).round() / 1e4;
    let area = |a: f64| (a * 10.0).round() / 10.0;
    let name = |i: usize| match found.floors[i].is_roof {
        true => "Roof".into(),
        false => format!("Level {}", i + 1),
    };

    Detected {
        levels: found
            .floors
            .iter()
            .enumerate()
            .map(|(i, f)| LevelEntry {
                id: Some(format!("L{}", i + 1)),
                name: name(i),
                z_floor: height(f.z),
                z_ceiling: f.ceiling.map(height),
            })
            .collect(),
        area_m2: found.floors.iter().map(|f| area(f.area_m2)).collect(),
        not_used: found
            .not_used
            .iter()
            .map(|n| NotUsed {
                z: height(n.z),
                area_m2: area(n.area_m2),
                why: match n.why {
                    Why::Uncovered => "nothing above it, so probably outdoors".into(),
                    Why::Floating => {
                        "no underside, so probably a mirror image or the top of shelves".into()
                    }

                    Why::NearFloor(i) => {
                        let d = n.z - found.floors[i].z;
                        let side = if d > 0.0 { "above" } else { "below" };
                        format!("only {:.2} m {side} {}", d.abs(), name(i))
                    }
                },
            })
            .collect(),
        scanner_positions_used: found.scanners_used,
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn parse(text: &str) -> Result<LevelsFile> {
        static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("s2p-{}-{n}.json", std::process::id()));
        fs::write(&path, text).unwrap();
        let result = LevelsFile::load(&path);
        fs::remove_file(&path).unwrap();
        result
    }

    #[test]
    fn a_file_written_by_hand_is_enough() {
        let f = parse(
            "\u{feff}{\"levels\": [{\"name\": \"Roof\", \"z_floor\": 8},
              {\"name\": \"Ground\", \"z_floor\": 0.15, \"z_ceiling\": 3.1, \"id\": \"L2\"}]}",
        )
        .unwrap();
        assert!(f.edited());
        let l = f.resolved([0.0, 0.0, 0.0]);
        assert_eq!((l[0].name.as_str(), l[0].id.as_str()), ("Ground", "L2"));
        assert_eq!((l[1].name.as_str(), l[1].id.as_str()), ("Roof", "L3"));
        assert_eq!(l[1].z_ceiling, None);
        assert!(l.iter().all(|l| l.origin == "user"));
        assert!((f.resolved([0.0, 0.0, 2.0])[1].z_floor - 6.0).abs() < 1e-12);
    }

    #[test]
    fn mistakes_are_explained() {
        for (text, expected) in [
            ("{\"levels\": [", "line 1"),
            ("{\"levels\": []}", "at least one"),
            ("{\"levels\": [{\"name\": \"A\"}]}", "z_floor"),
            (
                "{\"levels\": [{\"name\": \"A\", \"z_floor\": 1, \"z_cieling\": 3}]}",
                "z_cieling",
            ),
            (
                "{\"levels\": [{\"name\": \"A\", \"z_floor\": 3, \"z_ceiling\": 1}]}",
                "not above",
            ),
            (
                "{\"levels\": [{\"name\": \"A\", \"z_floor\": 1}, {\"name\": \"B\", \"z_floor\": 1}]}",
                "same floor",
            ),
            (
                "{\"levels\": [{\"name\": \"A\", \"id\": \"x\", \"z_floor\": 1},
                  {\"name\": \"B\", \"id\": \"x\", \"z_floor\": 5}]}",
                "used twice",
            ),
            (
                "{\"levels\": [{\"name\": \"A\", \"z_floor\": 12500}]}",
                "not in meters",
            ),
            (
                "{\"units\": \"ft\", \"levels\": [{\"name\": \"A\", \"z_floor\": 1}]}",
                "meters",
            ),
        ] {
            let e = parse(text).unwrap_err().to_string();
            assert!(e.contains(expected), "{e} / {expected}");
        }
    }
}
