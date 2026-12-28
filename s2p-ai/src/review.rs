//! Sends an AI program through a scan, area by area, several at once. It
//! looks and decides; everything it sees and changes goes through the tools
//! of this program.

use crate::program::{Event, Job, Program, Server, Trouble, Used};
use s2p_core::checks::checks;
use s2p_core::edit::{add_finished, finished, load_both, sort_changed};
use s2p_core::elements::{Element, Level, Shape};
use s2p_core::ingest::IngestOptions;
use s2p_core::items::{listed, tally};
use s2p_core::look::open_to_look;
use s2p_core::progress::{count, Progress};
use s2p_core::region::Region;
use s2p_core::tile::TILE_SIZE_M;
use s2p_core::Error;
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
use std::sync::Mutex;
use std::time::Duration;

const RULES: &str = include_str!("rules.txt");
/// Areas are at most this long and wide, so that small pipes show in one
/// picture, and hold about this much to decide.
const LONGEST: f64 = 10.0;
const SHORTEST: f64 = 4.0;
const MUCH: f64 = 45.0;
/// The same where there is little to see.
const LONGEST_SPARSE: f64 = 16.0;
const LITTLE: f64 = 12.0;
/// Shorter things that could not be told are not worth an area.
const UNCLEAR: f64 = 0.8;

#[derive(Clone, Debug)]
pub struct Options {
    pub program: Program,
    /// Its own choice if there is none.
    pub model: Option<String>,
    /// Only this part of the scan.
    pub region: Option<Region>,
    /// Areas at the same time.
    pub together: usize,
    /// Calls for one area.
    pub calls: usize,
    /// This program, started with these words before the ones of the server.
    pub server: (PathBuf, Vec<OsString>),
}

/// A part of the scan that is looked at in one go.
#[derive(Clone, Debug)]
pub struct Area {
    pub region: Region,
    pub level: String,
    /// What there is to look at in it.
    pub elements: usize,
    pub to_check: usize,
    pub unclear: usize,
}

impl Area {
    fn weight(&self) -> f64 {
        self.to_check as f64 + self.unclear as f64 + 0.35 * (self.elements - self.to_check) as f64
    }
}

/// What a review did.
#[derive(Clone, Debug, Default)]
pub struct Done {
    pub areas: usize,
    /// Areas that were not finished.
    pub left: usize,
    pub added: usize,
    pub removed: usize,
    /// Now another type than before.
    pub retyped: usize,
    /// Questions for a person that are open now.
    pub asked: usize,
    pub used: Used,
    /// Why it ended early.
    pub trouble: Option<Trouble>,
}

impl Done {
    pub fn text(&self) -> String {
        if self.areas == 0 {
            return "There is nothing left to review here".into();
        }
        let mut text = format!(
            "{} added, {} removed, {} of another type now",
            count(self.added as u64),
            count(self.removed as u64),
            count(self.retyped as u64)
        );
        match self.asked {
            0 => {}
            1 => text += "; 1 question for you",
            n => text += &format!("; {} questions for you", count(n as u64)),
        }
        if self.left > 0 {
            text += &format!("; {} of {} areas are left", self.left, self.areas);
        }
        text
    }
}

/// Parts of the scan with something in them, those with the most to decide
/// first. What an earlier review has finished since the last search is left
/// out.
pub fn areas(work: &Path, region: Option<Region>) -> Result<Vec<Area>, Error> {
    let (work, manifest) = open_to_look(work)?;
    let [file, open] = load_both(&work, &manifest)?;
    let before = finished(work.root());
    let is_new = |e: &&Element| !before.iter().any(|r| r.has(e));
    let all = region.unwrap_or_else(|| {
        // As far as there are elements, and points.
        let corners = manifest.tiles.iter().map(|t| t.key.corner());
        let tiles = bounds(corners.flat_map(|c| [c, c.map(|v| v + TILE_SIZE_M)]));
        let ends = file.elements.iter().flat_map(|e| {
            let (a, b) = e.shape.ends();
            let slab = match &e.shape {
                Shape::Slab(s) => {
                    let (lo, hi) = s.bounds();
                    [[lo[0], lo[1], a[2]], [hi[0], hi[1], b[2]]]
                }
                _ => [a, b],
            };
            slab.map(|p| p.map(|v| v - 0.3))
                .into_iter()
                .chain(slab.map(|p| p.map(|v| v + 0.3)))
        });
        let known = bounds(ends);
        let lo = [0, 1, 2].map(|i| tiles[0][i].max(known[0][i]));
        let hi = [0, 1, 2].map(|i| tiles[1][i].min(known[1][i]));
        Region {
            center: [0, 1, 2].map(|i| (lo[i] + hi[i]) / 2.0),
            half: [0, 1, 2].map(|i| (hi[i] - lo[i]) / 2.0),
            turn: 0.0,
        }
    });
    if !all.is_usable() {
        return Ok(vec![]);
    }
    let unclear: Vec<&Element> = (open.elements.iter())
        .filter(|e| e.shape.length() >= UNCLEAR)
        .filter(is_new)
        .collect();
    let mut out = vec![];
    for (level, [low, high]) in bands(&file.levels, &all) {
        let h = all.half;
        let whole = all.part(
            [-h[0], -h[1], low - all.center[2]],
            [h[0], h[1], high - all.center[2]],
        );
        let pick = |list: &[&Element]| -> Vec<Place> {
            let inside = list.iter().filter(|e| whole.has(e));
            inside.map(|e| Place::of(e, &whole)).collect()
        };
        let elements: Vec<&Element> = file.elements.iter().filter(is_new).collect();
        divide(&whole, &level, pick(&elements), pick(&unclear), &mut out);
    }
    out.sort_by(|a, b| b.weight().total_cmp(&a.weight()));
    Ok(out)
}

/// Lowest and highest values.
fn bounds(places: impl Iterator<Item = [f64; 3]>) -> [[f64; 3]; 2] {
    places.fold(
        [[f64::INFINITY; 3], [f64::NEG_INFINITY; 3]],
        |[lo, hi], p| {
            [
                [0, 1, 2].map(|i| lo[i].min(p[i])),
                [0, 1, 2].map(|i| hi[i].max(p[i])),
            ]
        },
    )
}

/// Heights from floor to floor. What lies outside of all of them is not looked
/// at.
fn bands(levels: &[Level], all: &Region) -> Vec<(String, [f64; 2])> {
    let (lo, hi) = all.bounds();
    let mut out = vec![];
    for (i, l) in levels.iter().enumerate() {
        let next = levels.get(i + 1).map(|n| n.z_floor - 0.05);
        let top = next
            .or(l.z_ceiling.map(|z| z + 0.3))
            .unwrap_or(l.z_floor + 4.0);
        let band = [(l.z_floor - 0.1).max(lo[2]), top.min(hi[2])];
        if band[1] - band[0] > 0.3 {
            out.push((l.id.clone(), band));
        }
    }
    if out.is_empty() {
        out.push((String::new(), [lo[2], hi[2]]));
    }
    out
}

/// Where the middle of an element is, along the sides of the whole.
#[derive(Clone, Copy)]
struct Place {
    at: [f64; 2],
    check: bool,
}

impl Place {
    fn of(e: &Element, whole: &Region) -> Self {
        let (a, b) = e.shape.ends();
        let q = whole.local([0, 1, 2].map(|i| (a[i] + b[i]) / 2.0));
        Self {
            at: [q[0], q[1]],
            check: e.needs_check(),
        }
    }
}

/// Halves a part until it is small enough. Empty ones are left out.
fn divide(
    whole: &Region,
    level: &str,
    elements: Vec<Place>,
    unclear: Vec<Place>,
    out: &mut Vec<Area>,
) {
    let h = whole.half;
    // Equal parts first, as far as the size asks for it.
    let n = [0, 1].map(|i| (2.0 * h[i] / LONGEST_SPARSE).ceil().max(1.0) as usize);
    let mut open = vec![];
    for x in 0..n[0] {
        for y in 0..n[1] {
            let k = [x, y];
            let edge = |i: usize, k: usize| 2.0 * h[i] * k as f64 / n[i] as f64 - h[i];
            let from = [0, 1].map(|i| edge(i, k[i]));
            let to = [0, 1].map(|i| edge(i, k[i] + 1));
            let mine = |list: &[Place]| -> Vec<Place> {
                let inside = |p: &&Place| (0..2).all(|i| p.at[i] >= from[i] && p.at[i] < to[i]);
                list.iter().filter(inside).copied().collect()
            };
            open.push((from, to, mine(&elements), mine(&unclear)));
        }
    }
    while let Some((from, to, elements, unclear)) = open.pop() {
        if elements.is_empty() && unclear.is_empty() {
            continue;
        }
        let area = Area {
            region: whole.part([from[0], from[1], -h[2]], [to[0], to[1], h[2]]),
            level: level.into(),
            to_check: elements.iter().filter(|p| p.check).count(),
            elements: elements.len(),
            unclear: unclear.len(),
        };
        let size = [0, 1].map(|i| to[i] - from[i]);
        let i = usize::from(size[1] > size[0]);
        let fits = size[i] <= LONGEST || area.weight() <= LITTLE;
        if fits && area.weight() <= MUCH || size[i] < 2.0 * SHORTEST {
            out.push(area);
            continue;
        }
        let cut = (from[i] + to[i]) / 2.0;
        let [mut first, mut second] = [to, from];
        (first[i], second[i]) = (cut, cut);
        let side = |list: &[Place], low: bool| -> Vec<Place> {
            list.iter()
                .filter(|p| (p.at[i] < cut) == low)
                .copied()
                .collect()
        };
        open.push((from, first, side(&elements, true), side(&unclear, true)));
        open.push((second, to, side(&elements, false), side(&unclear, false)));
    }
}

/// Lines that the server writes about its calls.
struct Log {
    path: PathBuf,
    read: u64,
}

impl Log {
    fn new(name: &str) -> Self {
        let name = format!("primescan-{}-{name}.log", std::process::id());
        let path = std::env::temp_dir().join(name);
        let _ = std::fs::remove_file(&path);
        Self { path, read: 0 }
    }

    fn next(&mut self) -> Vec<String> {
        let mut text = String::new();
        let mut read = || {
            let mut file = std::fs::File::open(&self.path).ok()?;
            file.seek(SeekFrom::Start(self.read)).ok()?;
            file.read_to_string(&mut text).ok()
        };
        read();
        // The last line may still be written.
        let whole = text.rfind('\n').map_or(0, |k| k + 1);
        self.read += whole as u64;
        text[..whole].lines().map(Into::into).collect()
    }
}

impl Drop for Log {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Goes through all areas. The log shows live what is said and done.
pub fn review(work: &Path, options: &Options, progress: &Progress) -> Result<Done, Error> {
    let name = options.program.kind.name();
    // The server is started from another folder.
    let work = &std::path::absolute(work).map_err(|e| Error::WorkFolder(e.to_string()))?;
    let all = areas(work, options.region)?;
    let before = types(work)?;
    let mut done = Done {
        areas: all.len(),
        ..Done::default()
    };
    if all.is_empty() {
        return Ok(done);
    }
    let sum = |f: fn(&Area) -> usize| count(all.iter().map(f).sum::<usize>() as u64);
    progress.note(format!(
        "{} areas with {} elements, {} of them to check, and {} unclear things",
        count(all.len() as u64),
        sum(|a| a.elements),
        sum(|a| a.to_check),
        sum(|a| a.unclear)
    ));
    progress.tiles_total.store(all.len() as u64, Relaxed);
    let next = AtomicUsize::new(0);
    let halt = AtomicBool::new(false);
    let ended: Mutex<(usize, Used, Option<Trouble>)> = Mutex::default();
    let lock = || ended.lock().unwrap_or_else(|e| e.into_inner());
    std::thread::scope(|s| {
        for _ in 0..options.together.clamp(1, 8).min(all.len()) {
            s.spawn(|| {
                while !progress.stopping() && !halt.load(Relaxed) {
                    let k = next.fetch_add(1, Relaxed);
                    let Some(area) = all.get(k) else {
                        break;
                    };
                    let who = match all.len() {
                        1 => name.to_owned(),
                        _ => format!("{name}, area {}", k + 1),
                    };
                    progress.look_at(k, Some(area.region));
                    let result = one(work, options, area, k, &who, progress, &halt);
                    progress.look_at(k, None);
                    match result {
                        Ok(used) => {
                            let mut e = lock();
                            // Without it, the area is only looked at again.
                            let _ = add_finished(work, &area.region);
                            e.0 += 1;
                            e.1.tokens_in += used.tokens_in;
                            e.1.tokens_out += used.tokens_out;
                        }
                        Err(_) if progress.stopping() => break,
                        Err(t) => {
                            progress.told(&who, t.text(options.program.kind));
                            // The others would end the same way.
                            if !matches!(t, Trouble::NoAnswer(_)) {
                                halt.store(true, Relaxed);
                            }
                            lock().2.get_or_insert(t);
                        }
                    }
                    progress.add_tile();
                }
            });
        }
    });
    let (finished, used, trouble) = ended.into_inner().unwrap_or_else(|e| e.into_inner());
    done.left = all.len() - finished;
    (done.used, done.trouble) = (used, trouble);
    let after = types(work)?;
    done.added = after.keys().filter(|id| !before.contains_key(*id)).count();
    done.removed = before.keys().filter(|id| !after.contains_key(*id)).count();
    // A new type also brings a new name.
    done.retyped = after
        .iter()
        .filter(|(id, e)| !before.contains_key(*id) && e.1)
        .count();
    done.added -= done.retyped.min(done.added);
    done.removed -= done.retyped.min(done.removed);
    let changed = done.added + done.removed + done.retyped > 0;
    if changed && !progress.stopping() {
        progress.step("Sorting the points by the corrected elements");
        sort_changed(work, &IngestOptions::default(), progress)?;
    }
    done.asked = questions(work)?;
    let now = tally(after.values().map(|e| e.0));
    progress.note(format!("Now {}", listed(&now)));
    Ok(done)
}

/// How many questions are open for a person.
fn questions(work: &Path) -> Result<usize, Error> {
    let (work, manifest) = open_to_look(work)?;
    let [file, unclear] = load_both(&work, &manifest)?;
    let list = checks(&file, &unclear);
    Ok(list.iter().filter(|c| c.is_asked()).count())
}

type Types = BTreeMap<String, (s2p_core::items::ItemType, bool)>;

/// Names and types of all elements, and whether a review changed the type.
fn types(work: &Path) -> Result<Types, Error> {
    let (work, manifest) = open_to_look(work)?;
    let [file, _] = load_both(&work, &manifest)?;
    let changed = |e: &Element| e.review.as_ref().is_some_and(|r| r.was.is_some());
    Ok(file
        .elements
        .iter()
        .map(|e| (e.id.clone(), (e.class, changed(e))))
        .collect())
}

fn one(
    work: &Path,
    options: &Options,
    area: &Area,
    number: usize,
    who: &str,
    progress: &Progress,
    halt: &AtomicBool,
) -> Result<Used, Trouble> {
    let mut log = Log::new(&number.to_string());
    let (command, first) = &options.server;
    let mut args = first.clone();
    args.extend(["--work".into(), work.into()]);
    args.extend(["--by".into(), options.program.kind.name().into()]);
    // With =, as it may begin with a minus.
    args.push(format!("--box={}", area.region).into());
    args.extend(["--calls".into(), options.calls.to_string().into()]);
    args.extend(["--log".into(), log.path.clone().into()]);
    let server = Server {
        command: command.clone(),
        args,
    };
    let prompt = format!(
        "Review your area on level {}: it has {} elements, {} of them to check, and {} long things that the search could not tell. You have {} calls. Begin with brief.",
        area.level, area.elements, area.to_check, area.unclear, options.calls
    );
    let job = Job {
        rules: RULES,
        prompt: &prompt,
        server: Some(&server),
        model: options.model.as_deref(),
        longest: Duration::from_secs(600),
    };
    let mut line: Option<usize> = None;
    let log = Mutex::new(&mut log);
    let acts = || {
        let mut log = log.lock().unwrap_or_else(|e| e.into_inner());
        for text in log.next() {
            progress.told(who, text);
        }
    };
    let stop = || {
        // This is asked all the time, so what the tools did shows at once.
        acts();
        progress.stopping() || halt.load(Relaxed)
    };
    let result = options.program.run(&job, &stop, &mut |event| match event {
        Event::Says(text) => {
            let line = *line.get_or_insert_with(|| {
                acts();
                progress.speak(who)
            });
            progress.go_on(line, &text.replace(['\n', '\r'], " "));
        }
        Event::Paused => {
            if let Some(line) = line.take() {
                progress.end(line);
            }
        }
        Event::Acts => {}
    });
    acts();
    if let Some(line) = line {
        progress.end(line);
    }
    result
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn whole() -> Region {
        "20,10,2,40,20,4".parse().unwrap()
    }

    fn many(n: usize, x: f64) -> Vec<Place> {
        let at = |k: usize| [x + (k % 7) as f64 * 1.2, (k % 11) as f64 * 0.8];
        (0..n)
            .map(|k| Place {
                at: at(k),
                check: true,
            })
            .collect()
    }

    #[test]
    fn crowded_parts_are_divided_and_empty_ones_left_out() {
        let mut out = vec![];
        divide(
            &whole(),
            "L1",
            [many(3, -15.0), many(150, 1.0)].concat(),
            vec![],
            &mut out,
        );
        assert!((3..10).contains(&out.len()), "{out:?}");
        assert_eq!(out.iter().map(|a| a.elements).sum::<usize>(), 153);
        for a in &out {
            assert!(a.elements > 0);
            let most = if a.weight() > LITTLE {
                LONGEST
            } else {
                LONGEST_SPARSE
            };
            assert!((0..2).all(|i| a.region.half[i] <= most / 2.0 + 1e-9));
            assert!((0..2).all(|i| a.region.half[i] >= SHORTEST / 2.0 - 1e-9));
        }
    }

    #[test]
    fn areas_turn_with_the_box() {
        let turned: Region = "5,5,2,8,6,4,30".parse().unwrap();
        let mut out = vec![];
        divide(&turned, "L1", many(2, 0.0), vec![], &mut out);
        assert_eq!(out.len(), 1);
        assert!((out[0].region.turn - turned.turn).abs() < 1e-12);
        assert!((out[0].region.center[0] - 5.0).abs() < 1e-9);
    }

    #[test]
    fn the_log_is_read_line_by_line() {
        let mut log = Log::new("test");
        assert!(log.next().is_empty());
        std::fs::write(&log.path, "one\ntwo\nthr").unwrap();
        assert_eq!(log.next(), ["one", "two"]);
        std::fs::write(&log.path, "one\ntwo\nthree\n").unwrap();
        assert_eq!(log.next(), ["three"]);
    }
}
