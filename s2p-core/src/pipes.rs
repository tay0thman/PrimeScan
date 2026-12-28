//! Stage 4: finds pipes and everything else that is round, and measures it.
//!
//! Pieces of pipe are searched in the thinned tiles, joined across tiles,
//! measured on every point of the full scan, and then told apart by type.

use crate::elements::{Element, Fit, Level, Section, Shape, Size, INLINE_UNIT};
use crate::error::Result;
use crate::fit::{
    is_backward, level_at, main_directions, place_in_mm, replace, thinned, Cache, METHOD,
};
use crate::geom::{add, dot, length, mul, sub, V3};
use crate::gpu::{card, tubes::tubes};
use crate::hung::THIN;
use crate::ingest::IngestOptions;
use crate::items::ItemType;
use crate::joints::{connect, Network, Part, Round};
use crate::levels::LevelsFile;
use crate::manifest::{Manifest, WorkFolder};
use crate::measure::measure;
use crate::merge::for_each_tile;
use crate::progress::{count as thousands, Progress};
use crate::runs::{join, Measured, Run};
use crate::sizes::nominal;
use crate::thin::{ThinIndex, ThinTile};
use crate::tile::{TileKey, TILE_SIZE_M, UNITS_PER_M};
use crate::tubes::{Block, Spot, Tube, MAX_SPREAD_M};
use crate::types::{kinds, Kind};
use rayon::prelude::*;
use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::Ordering::Relaxed;

pub use crate::fit::open;

/// Smallest outside diameter reported: between 1-1/2 inch steel pipe and
/// 2 inch copper pipe.
pub const MIN_OD_M: f64 = 0.051;
/// How far the averages of the sides may lie from a circle, typically.
const MAX_SHAPE_M: f64 = 0.0013;
/// The same as a share of the radius where most of the circle is seen, as
/// insulated and dented ducts are not quite round, and the most it can be.
const DENTED: f64 = 0.013;
const MAX_DENTED_M: f64 = 0.0032;
/// Points of the neighboring tiles used to search a tile.
const MARGIN_M: f64 = 0.3;

/// What was found.
#[derive(Clone, Debug)]
pub struct Pipes {
    /// Pipes, conduits, round ducts, bollards and mullions.
    pub elements: Vec<Element>,
    /// Upright round things too thick for a pipe: columns and tanks.
    pub columns: usize,
    /// Short and standing on a floor: legs, rail posts, supports, bottles.
    pub posts: usize,
    /// Rounded parts of walls and vehicles.
    pub rounded: usize,
    /// In rows of conduits or cables that touch, so none can be measured.
    pub in_rows: usize,
    /// Earlier pipes from elsewhere were replaced and kept in this file.
    pub kept_in: Option<&'static str>,
}

/// What this search finds, and so replaces when it runs again.
pub(crate) fn is_round(e: &Element) -> bool {
    if e.id.starts_with(THIN) {
        return false;
    }
    use ItemType::{Bollard, Conduit, Duct, Mullion, Pipe};
    let round = matches!(
        e.shape,
        Shape::Cylinder { .. }
            | Shape::Bend {
                section: Section::Round { .. },
                ..
            }
            | Shape::Taper {
                from: Section::Round { .. },
                ..
            }
    );
    let unit = e.kind.as_deref() == Some(INLINE_UNIT);
    e.class == Pipe || unit || round && [Duct, Conduit, Bollard, Mullion].contains(&e.class)
}

/// Finds the pipes and other round elements, writes them to `elements.json` in
/// place of earlier ones, and marks their points in the tiles. Rectangular
/// ducts in that file help to tell round ducts from pipes.
pub fn fit_pipes(work: &Path, options: &IngestOptions, progress: &Progress) -> Result<Pipes> {
    let (mut pipes, kept_in) = replace(
        work,
        is_round,
        options,
        progress,
        |work, manifest, others| find_pipes(work, manifest, others, options, progress),
        |pipes| (&pipes.elements, &[]),
    )?;
    pipes.kept_in = kept_in;
    Ok(pipes)
}

/// Searches the thinned copy, which has to exist, and measures the pipes on
/// the full tiles. `others` are elements known already.
pub fn find_pipes(
    work: &WorkFolder,
    manifest: &Manifest,
    others: &[Element],
    options: &IngestOptions,
    progress: &Progress,
) -> Result<Pipes> {
    let index = thinned(work, manifest, options)?;
    let levels = LevelsFile::load(&work.levels_path())?.resolved(manifest.origin_shift);
    let threads = options.thread_pool()?;
    progress
        .tiles_total
        .store(3 * index.tiles.len() as u64, Relaxed);

    progress.note(format!(
        "Searching {} parts of the scan for round surfaces",
        thousands(index.tiles.len() as u64)
    ));
    let cache = Cache::new(work, &index, options);
    let main = main_directions(&cache, &index)?;
    let pieces = pieces(&cache, &index, &main, options, &threads, progress)?;
    drop(cache);
    let mut runs: Vec<Measured> = join(&pieces).into_iter().map(Measured::new).collect();
    progress.note(format!(
        "Measuring {} round runs on all points",
        thousands(runs.len() as u64)
    ));
    measure(work, manifest, &mut runs, None, &threads, progress)?;

    let runs = threads.install(|| runs.par_iter().flat_map_iter(Measured::runs).collect());
    let (sure, weak) = select(runs);
    let (columns, pipes): (Vec<Run>, Vec<Run>) = sure.into_iter().partition(is_column);
    let ducts: Vec<Element> = others
        .iter()
        .filter(|e| e.class == ItemType::Duct && !is_round(e))
        .cloned()
        .collect();
    progress.note("Telling pipes, conduit, round ducts, columns and posts apart");
    let floors: Vec<f64> = levels.iter().map(|l| l.z_floor).collect();
    let cache = Cache::new(work, &index, options);
    let kinds = threads.install(|| kinds(&cache, &pipes, &ducts, &floors))?;
    let count = |k: Kind| kinds.iter().filter(|v| **v == k).count();
    let posts = count(Kind::Post);
    let (rounded, in_rows) = (count(Kind::Rounded), count(Kind::Row));
    // Bollards and mullions end where they end.
    let mut typed: Vec<Round> = vec![];
    let mut single: Vec<Round> = vec![];
    for (run, kind) in pipes.into_iter().zip(kinds) {
        let Kind::Is(class, sure) = kind else {
            continue;
        };
        let connects = matches!(class, ItemType::Pipe | ItemType::Duct | ItemType::Conduit);
        let list = if connects { &mut typed } else { &mut single };
        list.push(Round {
            run,
            class,
            sure,
            weak: false,
        });
    }
    typed.extend(weak.into_iter().filter(|r| !is_column(r)).map(|run| Round {
        run,
        class: ItemType::Pipe,
        sure: 0.0,
        weak: true,
    }));
    progress.note("Joining the ends with elbows, tees and reducers");
    let mut net = threads.install(|| connect(&cache, typed, &ducts))?;
    net.rounds.extend(single);
    Ok(Pipes {
        elements: elements(net, &levels, &ducts, ""),
        columns: columns.len(),
        posts,
        rounded,
        in_rows,
        kept_in: None,
    })
}

/// Pieces of pipe in all tiles.
fn pieces(
    cache: &Cache,
    index: &ThinIndex,
    main: &[V3],
    options: &IngestOptions,
    threads: &rayon::ThreadPool,
    progress: &Progress,
) -> Result<Vec<Tube>> {
    if let Some(card) = card(options) {
        let mut keys: Vec<TileKey> = index.tiles.iter().map(|t| t.key).collect();
        keys.sort_unstable();
        let done = progress.tiles_done.load(Relaxed);
        match threads.install(|| tubes(card, cache, &keys, MARGIN_M, main, progress)) {
            Err(e) if !progress.stopping() => {
                progress.note(format!("{e}. The processor goes on alone"));
                progress.tiles_done.store(done, Relaxed);
            }
            found => return found,
        }
    }
    let pieces: Vec<Vec<Tube>> = threads.install(|| {
        for_each_tile(index.tiles.iter().collect(), progress, |tile| {
            progress.working_at(tile.key);
            search(cache, tile, main)
        })
    })?;
    Ok(pieces.into_iter().flatten().collect())
}

/// Pieces of pipe in one tile.
fn search(cache: &Cache, tile: &ThinTile, main: &[V3]) -> Result<Vec<Tube>> {
    let mut spots = vec![];
    let inside = -MARGIN_M..TILE_SIZE_M + MARGIN_M;
    for i in 0..27 {
        let step = [i / 9 - 1, i / 3 % 3 - 1, i % 3 - 1];
        let key = TileKey {
            x: tile.key.x + step[0],
            y: tile.key.y + step[1],
            z: tile.key.z + step[2],
        };
        let Some(records) = cache.get(key)? else {
            continue;
        };
        let shift = step.map(|s| f64::from(s) * TILE_SIZE_M);
        for r in records.iter() {
            let p = [0, 1, 2].map(|i| f64::from(r.pos[i]) / UNITS_PER_M + shift[i]);
            if p.iter().all(|v| inside.contains(v)) {
                let n = r.normal().filter(|_| r.spread() < MAX_SPREAD_M);
                spots.push(Spot {
                    p: p.map(|v| v as f32),
                    n: n.map_or([0.0; 3], |n| n.map(|v| v as f32)),
                });
            }
        }
    }
    let corner = tile.key.corner();
    let block = Block::new(spots, TILE_SIZE_M, MARGIN_M, main.to_vec());
    let mut tubes = block.tubes();
    for t in &mut tubes {
        t.line.origin = add(t.line.origin, corner);
    }
    Ok(tubes)
}

/// Keeps the runs that are pipes beyond doubt, each once. The second list has
/// short and vague ones that may belong to them.
fn select(mut runs: Vec<Run>) -> (Vec<Run>, Vec<Run>) {
    // A small part of a circle says little, unless it goes on for long.
    let least = |r: &Run| {
        if r.arc_deg < 120.0 {
            (10.0 * 2.0 * r.radius).max(2.0)
        } else if r.arc_deg < 150.0 {
            // A short channel under pipes looks like this from below.
            (2.5 * 2.0 * r.radius).max(1.0)
        } else {
            (2.5 * 2.0 * r.radius).max(0.3)
        }
    };
    let mut vague = runs.clone();
    runs.retain(|r| {
        r.arc_deg >= 90.0
            && r.length() >= least(r)
            && r.points >= 150
            && r.shape < shape_limit(r)
            && r.covered >= 0.4
    });
    let limit = roughness_limit(&runs);
    // Lumps count as scatter too.
    let lumps = |r: &Run| shape_limit(r) - MAX_SHAPE_M;
    runs.retain(|r| r.rms < limit + lumps(r));
    vague.retain(|r| {
        r.arc_deg >= 105.0
            && r.length() >= (0.8 * 2.0 * r.radius).max(0.12)
            && r.points >= 80
            && r.shape < 1.4 * shape_limit(r)
            && r.covered >= 0.4
            && r.rms < 1.3 * (limit + lumps(r))
            && 2.0 * r.radius >= MIN_OD_M
    });
    // Two pipes cannot be in the same place. The better one has more points
    // around more of the circle.
    let merit = |r: &Run| r.points as f64 * r.arc_deg * (1.0 - r.shape / (1.5 * shape_limit(r)));
    let by_merit = |a: &Run, b: &Run| merit(b).total_cmp(&merit(a));
    runs.sort_by(by_merit);
    vague.sort_by(by_merit);
    let mut kept: Vec<Run> = vec![];
    for mut r in runs {
        let free = kept.iter().all(|k| {
            if !may_touch(&r, k) {
                return true;
            }
            // One pipe found twice, in parts that overlap.
            let whole = r.length();
            r.cut_off(k);
            let cut = r.length() < whole;
            !in_same_place(&r, k) && (!cut || r.length() >= least(&r).max(0.5))
        });
        if free {
            kept.push(r);
        }
    }
    kept.retain(|r| 2.0 * r.radius >= MIN_OD_M);
    let mut weak: Vec<Run> = vec![];
    for mut r in vague {
        let whole = r.length();
        let free = kept.iter().chain(&weak).all(|k| {
            if !may_touch(&r, k) {
                return true;
            }
            r.cut_off(k);
            !in_same_place(&r, k) && !in_same_place(k, &r)
        });
        if free && r.length() >= (0.8 * 2.0 * r.radius).max(0.12).min(whole) {
            weak.push(r);
        }
    }
    (kept, weak)
}

/// How far from a circle a run may be. Corners, edges and rounded ends of
/// walls never look like most of a circle, so the more of it is seen, the less
/// perfect it has to be.
fn shape_limit(r: &Run) -> f64 {
    const FROM: f64 = 170.0;
    const FULL: f64 = 240.0;
    let known = ((r.arc_deg - FROM) / (FULL - FROM)).clamp(0.0, 1.0);
    let dented = (DENTED * r.radius).clamp(MAX_SHAPE_M, MAX_DENTED_M);
    MAX_SHAPE_M + known * (dented - MAX_SHAPE_M)
}

/// Points on a real pipe scatter as much as the scanner does. Wrong results
/// touch other surfaces, or stray points, and scatter more. The scatter that
/// is normal in this scan comes from the results nobody would doubt.
fn roughness_limit(runs: &[Run]) -> f64 {
    const FEWEST: usize = 5;
    const DEFAULT_M: f64 = 0.0028;
    let sure = |r: &&Run| r.arc_deg >= 135.0 && r.shape < 0.0006 && r.length() > 1.5;
    let mut rms: Vec<f64> = runs.iter().filter(sure).map(|r| r.rms).collect();
    if rms.len() < FEWEST {
        return DEFAULT_M;
    }
    rms.sort_by(f64::total_cmp);
    (1.4 * rms[rms.len() / 2] + 0.0004).min(0.004)
}

fn may_touch(a: &Run, b: &Run) -> bool {
    let middle = |r: &Run| mul(add(r.start, r.end), 0.5);
    let reach = (a.length() + b.length()) / 2.0 + a.radius + b.radius;
    length(sub(middle(a), middle(b))) < reach
}

/// Whether half of `a` or more lies inside `b`.
fn in_same_place(a: &Run, b: &Run) -> bool {
    const PLACES: usize = 20;
    let (axis, long) = (b.axis(), b.length());
    let inside = (0..PLACES).filter(|&i| {
        let k = (i as f64 + 0.5) / PLACES as f64;
        let p = add(a.start, mul(sub(a.end, a.start), k));
        let d = sub(p, b.start);
        let t = dot(d, axis);
        t > 0.0 && t < long && length(sub(d, mul(axis, t))) < a.radius.max(b.radius)
    });
    2 * inside.count() >= PLACES
}

/// Upright and thicker than nearly all pipes: a column or a tank.
fn is_column(run: &Run) -> bool {
    run.axis()[2].abs() > 0.98 && run.radius > 0.19
}

/// From 0 to 1: how much there is to go by. Wrong results are mostly short, see
/// little of the circle, or do not follow it well.
fn confidence(run: &Run, class: ItemType) -> f64 {
    // Bollards are never longer than about a meter.
    let enough = if class == ItemType::Bollard { 0.9 } else { 2.0 };
    let arc = (run.arc_deg / 180.0).min(1.0);
    let long = (run.length() / enough).min(1.0);
    let round = (1.0 - run.shape / shape_limit(run)).clamp(0.0, 1.0);
    let sum = 0.35 * arc + 0.3 * long + 0.25 * round + 0.1 * run.covered;
    (sum * 100.0).round() / 100.0
}

/// Name of a round run or fitting.
fn round_id(class: ItemType, what: &str, number: usize) -> String {
    // Rectangular ducts are numbered on their own.
    let round = if class == ItemType::Duct {
        "round-"
    } else {
        ""
    };
    format!("{round}{}{what}-{number:06}", class.id())
}

/// Elements for all runs and fittings. Their names begin with `prefix`.
pub(crate) fn elements(
    net: Network,
    levels: &[Level],
    rects: &[Element],
    prefix: &str,
) -> Vec<Element> {
    let level = |a: V3, b: V3| level_at(levels, (a[2] + b[2]) / 2.0);
    let name = |i: usize| levels.get(i).map_or(String::new(), |l| l.id.clone());
    let Network {
        mut rounds,
        fittings,
    } = net;
    for r in rounds.iter_mut().map(|r| &mut r.run) {
        if is_backward(r.start, r.end) {
            std::mem::swap(&mut r.start, &mut r.end);
            let long = r.length();
            let turned = r.unseen.iter().rev();
            r.unseen = turned.map(|g| [long - g[1], long - g[0]]).collect();
        }
    }
    let place = |a: V3, b: V3| (level(a, b), place_in_mm(a), place_in_mm(b));
    let mut order: Vec<usize> = (0..rounds.len()).collect();
    order.sort_by_key(|&i| {
        let r = &rounds[i];
        (r.class, place(r.run.start, r.run.end))
    });
    let mut numbers: HashMap<ItemType, usize> = HashMap::new();
    let mut ids = vec![String::new(); rounds.len()];
    let mut out: Vec<Element> = vec![];
    for i in order {
        let Round {
            run: r,
            class,
            sure,
            ..
        } = &rounds[i];
        let number = numbers.entry(*class).or_default();
        *number += 1;
        ids[i] = format!("{prefix}{}", round_id(*class, "", *number));
        out.push(Element {
            detail: None,
            id: ids[i].clone(),
            class: *class,
            class_confidence: Some(*sure),
            level: name(level(r.start, r.end)),
            host: None,
            connects: vec![],
            kind: None,
            shape: Shape::Cylinder {
                start: r.start,
                end: r.end,
                radius: r.radius,
            },
            parts: vec![],
            size: Some(Size {
                measured_od: Some(2.0 * r.radius),
                nominal: Some(*class)
                    .filter(|c| *c == ItemType::Pipe)
                    .and_then(|_| nominal(2.0 * r.radius))
                    .map(Into::into),
                insulated: None,
                ..Size::default()
            }),
            observed_faces: None,
            // The straight part between two bends has no fit of its own.
            fit: (r.points > 0).then(|| Fit {
                rms: r.rms,
                inliers: r.points,
                arc_deg: Some(r.arc_deg),
                confidence: confidence(r, *class),
            }),
            unseen: r.unseen.clone(),
            review: None,
            method: METHOD.into(),
        });
    }
    let mut connects: HashMap<String, Vec<String>> = HashMap::new();
    let mut bodies = vec![];
    for f in &fittings {
        let [a, b] = f.runs;
        let mut parts = vec![];
        let mut faces = None;
        let mut beyond = None;
        let (kind, shape) = match &f.part {
            Part::Unit(u) => {
                parts.clone_from(&u.parts);
                faces = Some(u.seen.iter().map(|s| s.to_string()).collect());
                (INLINE_UNIT, u.body.clone())
            }
            Part::Into(duct, taper) => {
                let Some(id) = rects.get(*duct).map(|d| d.id.clone()) else {
                    continue;
                };
                let Some(taper) = taper else {
                    connects.entry(ids[a].clone()).or_default().push(id);
                    continue;
                };
                beyond = Some(id);
                ("transition", taper.clone())
            }
            Part::Tee => {
                connects
                    .entry(ids[a].clone())
                    .or_default()
                    .push(ids[b].clone());
                continue;
            }
            Part::Seam => {
                for (a, b) in [(a, b), (b, a)] {
                    connects
                        .entry(ids[a].clone())
                        .or_default()
                        .push(ids[b].clone());
                }
                continue;
            }
            Part::Elbow(e) => (
                "elbow",
                Shape::Bend {
                    start: e.start,
                    end: e.end,
                    corner: e.corner,
                    section: Section::Round {
                        radius: rounds[a].run.radius,
                    },
                },
            ),
            Part::Taper {
                start,
                end,
                axis,
                radii: [from, to],
            } => (
                "reducer",
                Shape::Taper {
                    start: *start,
                    end: *end,
                    axis: *axis,
                    from: Section::Round { radius: *from },
                    to: Section::Round { radius: *to },
                },
            ),
        };
        bodies.push((f, rounds[a].class, kind, shape, parts, faces, beyond));
    }
    bodies.sort_by_key(|(_, class, _, s, ..)| {
        let (a, b) = s.ends();
        (*class, place(a, b))
    });
    numbers.clear();
    for (f, class, kind, shape, parts, observed_faces, beyond) in bodies {
        let number = numbers.entry(class).or_default();
        *number += 1;
        let id = format!("{prefix}{}", round_id(class, "-fitting", *number));
        let mut runs = vec![ids[f.runs[0]].clone()];
        runs.push(beyond.unwrap_or_else(|| ids[f.runs[1]].clone()));
        for r in &runs {
            connects.entry(r.clone()).or_default().push(id.clone());
        }
        let (a, b) = shape.ends();
        out.push(Element {
            detail: None,
            id,
            class,
            class_confidence: None,
            level: name(level(a, b)),
            host: None,
            connects: runs,
            kind: Some(kind.into()),
            parts,
            size: None,
            observed_faces,
            fit: None,
            unseen: if f.seen {
                vec![]
            } else {
                vec![[0.0, shape.length()]]
            },
            shape,
            method: METHOD.into(),
            review: None,
        });
    }
    for e in &mut out {
        if let Some(c) = connects.remove(e.id.as_str()) {
            e.connects.extend(c);
        }
    }
    out
}
