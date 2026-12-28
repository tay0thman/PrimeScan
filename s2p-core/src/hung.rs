//! Stage 6: what else hangs under a ceiling. Lights and what they hang from,
//! cable trays, channels, hangers, and pipes and conduits that are too thin
//! to be found as cylinders.
//!
//! Only looks at what is on no pipe, duct, wall or slab. What a bar is
//! follows from what it touches: a channel carries pipes, a light has a stem,
//! a hanger ends at what it carries. What stays unclear is counted, but not
//! turned into elements.

use crate::bars::{join, Bar, Sampled};
use crate::checks::respect;
use crate::elements::{Element, ElementsFile, Fit, Level, Shape, Slab};
use crate::error::Result;
use crate::fit::{level_at, main_directions, place_in_mm, rename, replace, thinned, Cache, METHOD};
use crate::fitout::stands;
use crate::geom::{add, cross, dot, length, mul, sub, V3};
use crate::ingest::IngestOptions;
use crate::items::ItemType;
use crate::joints::{connect, Network, Round};
use crate::label::Surfaces;
use crate::lamps::{is_at, Glow, Lamp};
use crate::levels::LevelsFile;
use crate::lines::{frame, Strand};
use crate::manifest::{Manifest, WorkFolder};
use crate::measure::measure;
use crate::pipes;
use crate::progress::{count, Progress};
use crate::rest::{free_points, strands};
use crate::rows;
use crate::runs::Run;
use crate::trays;
use rayon::prelude::*;
use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::Ordering::Relaxed;

/// What this search finds, and so replaces when it runs again. Thin pipes and
/// conduits are told by their names.
const CLASSES: [ItemType; 5] = [
    ItemType::Lighting,
    ItemType::LightSupport,
    ItemType::Hanger,
    ItemType::Unistrut,
    ItemType::CableTray,
];
/// Names of the pipes and conduits found here start with this.
pub(crate) const THIN: &str = "thin-";

/// Below this height over the floor are people and furniture.
const LOW: f64 = 1.9;
/// Rise of what still counts as level: ramps are up to 15 %.
const SLOPE: f64 = 0.17;
/// Diameters of pipes and conduits. Large ones are only found here if little
/// of them shows.
const THIN_OD: [f64; 2] = [0.014, 0.25];

/// Share of the points of a row on arcs, from which on they are believed.
const ARCS: f64 = 0.5;

/// Outside diameters of thin-walled conduit, 1/2 to 2 inches.
const EMT_OD: [f64; 6] = [0.0179, 0.0234, 0.0295, 0.0384, 0.0442, 0.0558];
/// Outside diameters of steel pipe, 1/2 to 2 inches.
const STEEL_OD: [f64; 6] = [0.0213, 0.0267, 0.0334, 0.0422, 0.0483, 0.0603];

/// What was found.
#[derive(Clone, Debug)]
pub struct Hung {
    pub elements: Vec<Element>,
    /// Long things under a ceiling that could not be told. They are kept in
    /// `unclear.json` for a review.
    pub unclear: Vec<Element>,
    /// Pipes found earlier that are conduits by what lies next to them. They
    /// are among the elements again, as conduits.
    pub retold: Vec<Element>,
    /// Earlier ones from elsewhere were replaced and kept in this file.
    pub kept_in: Option<&'static str>,
}

/// Whether this search looks for such elements.
pub(crate) fn is_hung(e: &Element) -> bool {
    CLASSES.contains(&e.class) || e.id.starts_with(THIN)
}

/// Finds what hangs under the ceilings, writes it to `elements.json` in place
/// of what was found of it earlier, and marks its points in the tiles. Pipes,
/// ducts and the building have to be known.
pub fn fit_hung(work: &Path, options: &IngestOptions, progress: &Progress) -> Result<Hung> {
    let (mut found, kept_in) = replace(
        work,
        is_hung,
        options,
        progress,
        |work, manifest, others| find_hung(work, manifest, others, options, progress),
        |h| (&h.elements, &h.retold),
    )?;
    found.kept_in = kept_in;
    let mine = |e: &Element| !stands(e);
    keep_unclear(work, &mut found.unclear, mine, options)?;
    Ok(found)
}

/// Replaces those that a search is there for, in the region that was searched.
pub(crate) fn keep_unclear(
    work: &Path,
    new: &mut [Element],
    mine: impl Fn(&Element) -> bool,
    options: &IngestOptions,
) -> Result<()> {
    let work = WorkFolder::existing(work)?;
    let path = work.unclear_path();
    let mut file = ElementsFile::load(&work.elements_path())?;
    let mut decided = std::mem::take(&mut file.elements);
    decided.retain(Element::is_checked);
    let path_removed = work.removed_path();
    let removed = if path_removed.exists() {
        ElementsFile::load(&path_removed)?.relative_to(file.origin_shift)
    } else {
        file.clone()
    };
    if path.exists() {
        let old = ElementsFile::load(&path)?.relative_to(file.origin_shift);
        file.elements = old.elements;
        let here = |e: &Element| options.region.is_none_or(|r| r.has(e));
        file.elements
            .retain(|e| e.is_place() || !(mine(e) && here(e)));
        rename(new, &file.elements);
    }
    let mut open = new.to_vec();
    let decided: Vec<&Element> = decided.iter().collect();
    respect(&mut open, &decided, &removed.elements);
    file.elements.extend(open);
    file.save(&path)
}

/// Searches the thinned copy, which has to exist, and measures what it finds
/// on the full tiles.
pub fn find_hung(
    work: &WorkFolder,
    manifest: &Manifest,
    others: &[Element],
    options: &IngestOptions,
    progress: &Progress,
) -> Result<Hung> {
    let index = thinned(work, manifest, options)?;
    let levels = LevelsFile::load(&work.levels_path())?.resolved(manifest.origin_shift);
    let threads = options.thread_pool()?;
    let cache = Cache::new(work, &index, options);
    let main = main_directions(&cache, &index)?;
    progress.tiles_total.store(
        (2 * index.tiles.len() + manifest.tiles.len()) as u64,
        Relaxed,
    );
    let mut pieces: Vec<Strand> = vec![];
    let mut bands = vec![];
    for (i, level) in levels.iter().enumerate() {
        let next = levels.get(i + 1).map(|n| n.z_floor - 0.05);
        // Nothing hangs over a roof.
        let Some(top) = next.or(level.z_ceiling.map(|z| z + 0.05)) else {
            continue;
        };
        let heights = [level.z_floor + LOW, top];
        progress.note(format!("{}: looking under the ceiling", level.name));
        bands.push(heights);
        pieces.extend(threads.install(|| {
            let free = free_points(&cache, &index, others, heights, progress)?;
            strands(&free, main[0], options, progress)
        })?);
    }
    let pieces = join(pieces);
    let groups = trays::candidates(&pieces);
    let mut boxes: Vec<Strand> = pieces.clone();
    // Where the boxes of a group are among all of them.
    let mut places: Vec<[Option<usize>; 2]> = vec![];
    for g in &groups {
        places.push([g.tray, g.all].map(|s| {
            boxes.push(s?);
            Some(boxes.len() - 1)
        }));
    }
    let single = boxes.len();
    boxes.extend(trays::between_rails(&pieces));
    let mut probes: Vec<Sampled> = boxes.iter().map(|s| Sampled::new(*s)).collect();
    let glow = Glow::new(bands, options.region);
    progress.note(format!(
        "Measuring {} long things on all points",
        count(probes.len() as u64)
    ));
    measure(work, manifest, &mut probes, Some(&glow), &threads, progress)?;
    let lamps = threads.install(|| glow.lamps());
    progress.note(format!(
        "{} places as bright as a lamp",
        count(lamps.len() as u64)
    ));
    let mut seen: Vec<Seen> = threads.install(|| {
        let all = probes.into_par_iter().zip(&boxes).enumerate();
        // Some take very much longer than others.
        all.with_max_len(1)
            .map(|(k, (p, s))| {
                let p = p.settled();
                let level = s.axis()[2].abs() < SLOPE;
                let row = level && k < single && rows::may_be(s.size, s.length());
                let bar = p.bar();
                let (mut own, explained) = if row {
                    rows::conduits(&p)
                } else {
                    (vec![], 0.0)
                };
                // Where arcs show, there is no need to guess from the gaps.
                let coarse = row && explained < ARCS;
                if let Some(b) = bar.as_ref().filter(|b| coarse && b.bright < 0.3) {
                    let even = rows::by_gaps(b);
                    let all = |r: &[Bar]| r.iter().map(Bar::length).sum::<f64>();
                    if all(&own) < 0.6 * all(&even) {
                        own = even;
                    }
                }
                let rungs = if s.size[0] > 0.08 && level {
                    trays::rungs(&p)
                } else {
                    0.0
                };
                Seen {
                    bar,
                    row: own,
                    rungs,
                    loose: false,
                }
            })
            .collect()
    });
    let groups = places.into_iter().zip(&groups).map(|([tray, all], g)| {
        let mut take = |k: Option<usize>| k.map(|k| std::mem::take(&mut seen[k]));
        let mut both = [take(tray), take(all)].map(Option::unwrap_or_default);
        if g.loose {
            both.iter_mut().for_each(|s| s.loose = true);
        }
        both
    });
    let groups: Vec<[Seen; 2]> = groups.collect();
    let ladders = seen.split_off(single);
    progress.note("Telling lights, trays, conduit, channels and hangers apart");
    seen.truncate(pieces.len());
    let scene = Scene::new(others, &levels);
    threads.install(|| sort_out(&cache, &scene, seen, groups, ladders, &lamps))
}

/// What the points in a box look like: one thing, or conduits side by side.
#[derive(Default)]
struct Seen {
    bar: Option<Bar>,
    row: Vec<Bar>,
    /// How regular the rungs are, if it is a ladder tray.
    rungs: f64,
    /// Its parts are too far apart for conduits side by side.
    loose: bool,
}

/// Everything known already.
pub(crate) struct Scene<'a> {
    ceilings: Vec<(&'a Slab, bool)>,
    pub surfaces: Surfaces<'a>,
    pub others: &'a [Element],
    pub levels: &'a [Level],
}

/// Slabs whose lower side is known, and whether it is a hung ceiling.
fn ceilings(elements: &[Element]) -> Vec<(&Slab, bool)> {
    let of = |e: &Element| {
        let seen = |f: &Vec<String>| f.iter().any(|n| n == "bottom");
        match e.class {
            ItemType::Ceiling => Some(e.kind.as_deref() == Some("suspended")),
            ItemType::Floor if e.observed_faces.as_ref().is_some_and(seen) => Some(false),
            ItemType::Column => Some(false),
            _ => None,
        }
    };
    let bodies = |e| {
        let hung = of(e);
        e.bodies().filter_map(move |s| match s {
            Shape::Slab(s) => Some((s, hung?)),
            _ => None,
        })
    };
    elements.iter().flat_map(bodies).collect()
}

impl<'a> Scene<'a> {
    pub fn new(others: &'a [Element], levels: &'a [Level]) -> Self {
        Self {
            ceilings: ceilings(others),
            surfaces: Surfaces::of(others),
            others,
            levels,
        }
    }

    /// Height from a place up to the next ceiling, and whether that is a hung
    /// one. Slightly below 0 if the place is on it.
    pub fn above(&self, p: V3) -> Option<(f64, bool)> {
        let at = [p[0], p[1]];
        let up = self.ceilings.iter().filter_map(|(s, hung)| {
            let (lo, hi) = s.bounds();
            if (0..2).any(|i| at[i] < lo[i] || at[i] > hi[i]) || s.top < p[2] - 0.2 {
                return None;
            }
            let up = s.bottom_at(at) - p[2];
            (up > -0.06 && s.covers(at)).then_some((up, *hung))
        });
        up.min_by(|a, b| a.0.total_cmp(&b.0))
    }

    pub fn hung_ceilings(&self) -> impl Iterator<Item = &'a Slab> + '_ {
        self.ceilings.iter().filter(|c| c.1).map(|c| c.0)
    }

    /// Height over the floor of its level.
    pub fn over_floor(&self, p: V3) -> f64 {
        let level = self.levels.get(level_at(self.levels, p[2]));
        level.map_or(0.0, |l| p[2] - l.z_floor)
    }

    pub fn level(&self, p: V3) -> String {
        let i = level_at(self.levels, p[2]);
        self.levels.get(i).map_or(String::new(), |l| l.id.clone())
    }
}

/// Places along a bar and across it, from its center.
fn place(bar: &Bar, p: V3) -> [f64; 3] {
    let axis = bar.axis();
    let (side, up) = frame(axis);
    let d = sub(p, bar.start);
    [dot(d, axis), dot(d, side), dot(d, up)]
}

/// Level, or along a ramp.
fn is_level(b: &Bar) -> bool {
    b.axis()[2].abs() < SLOPE
}

/// Something thin that goes up: a rod, a strap or a stem.
fn is_rod(b: &Bar) -> bool {
    b.axis()[2].abs() > 0.35 && b.thick() < 0.07 && b.length() < 4.0 && b.clutter < 0.6
}

/// The lower and the upper end.
fn low_high(b: &Bar) -> (V3, V3) {
    if b.start[2] <= b.end[2] {
        (b.start, b.end)
    } else {
        (b.end, b.start)
    }
}

/// Whether a rod ends at a bar, or goes through it.
fn holds(rod: &Bar, bar: &Bar) -> bool {
    let [t, x, y] = place(bar, low_high(rod).0);
    let up = place(bar, low_high(rod).1)[2];
    let beside = x.abs() < bar.size[0] / 2.0 + 0.045;
    (-0.06..bar.length() + 0.06).contains(&t)
        && beside
        && y < bar.size[1] / 2.0 + 0.12
        && y > -bar.size[1] / 2.0 - 0.12
        && up > bar.size[1] / 2.0 + 0.04
}

/// Whether something long crosses right over or under a level bar.
fn crosses(bar: &Bar, start: V3, end: V3, half: f64) -> bool {
    let axis = bar.axis();
    let run = sub(end, start);
    let long = length(run);
    if long < 0.1 {
        return false;
    }
    let along = mul(run, 1.0 / long);
    let c = cross(axis, along);
    let c2 = dot(c, c);
    if c2 < 0.4 {
        return false;
    }
    let d = sub(start, bar.start);
    let s = dot(cross(d, along), c) / c2;
    let t = dot(cross(d, axis), c) / c2;
    let apart = dot(d, c).abs() / c2.sqrt();
    (-0.03..bar.length() + 0.03).contains(&s)
        && (-0.05..long + 0.05).contains(&t)
        && (apart - half - bar.size[1] / 2.0).abs() < 0.035
}

/// Tells what everything is. A group is seen as a tray and as a whole.
fn sort_out(
    cache: &Cache,
    scene: &Scene,
    seen: Vec<Seen>,
    groups: Vec<[Seen; 2]>,
    ladders: Vec<Seen>,
    lamps: &[Lamp],
) -> Result<Hung> {
    let mut made: Vec<Element> = vec![];
    // Rows of conduits first, the whole ones before the parts.
    let known = |e: &Element| match (e.class, &e.shape) {
        (
            ItemType::Pipe | ItemType::Conduit | ItemType::Duct,
            Shape::Cylinder { start, end, radius },
        ) => Some((*start, *end, *radius)),
        _ => None,
    };
    let mut taken: Vec<(V3, V3, f64)> = scene.others.iter().filter_map(known).collect();
    let mut conduits: Vec<Bar> = vec![];
    let mut single = vec![];
    let mut bars: Vec<Option<Bar>> = vec![];
    for s in seen {
        bars.push(s.bar);
        single.push(s.row);
    }
    let mut hulls: Vec<(Bar, f64, bool)> = vec![];
    let mut rows: Vec<Vec<Bar>> = vec![];
    for [tray, all] in groups {
        // Pipes side by side fill the box of a tray, too. The wires of a tray
        // are thinner.
        let pipes = [&all.row, &tray.row].iter().any(|r| {
            let r: Vec<&Bar> = r.iter().filter(|b| b.size[0] > 0.036).collect();
            let wide: f64 = r.iter().map(|b| b.size[0] * b.length()).sum();
            let whole = tray.bar.as_ref().map_or(0.0, |t| t.size[0] * t.length());
            r.len() > 1 && wide > 0.5 * whole
        });
        let rungs = tray.rungs;
        hulls.extend(tray.bar.filter(|_| !pipes).map(|b| (b, rungs, false)));
        if !tray.loose {
            rows.extend([all.row, tray.row]);
        }
    }
    rows.extend(single);
    for s in ladders {
        let rungs = s.rungs;
        hulls.extend(s.bar.map(|b| (b, rungs, true)));
    }
    // One has to get at the cables from above.
    let open = |tray: &Bar| {
        let middle = mul(add(tray.start, tray.end), 0.5);
        let top = add(middle, [0.0, 0.0, tray.size[1] / 2.0]);
        scene.above(top).is_none_or(|(up, _)| up >= 0.05)
    };
    // Shelves stand, trays hang from rods or lie on channels.
    let hangs = |tray: &Bar, bars: &[Option<Bar>]| {
        bars.iter().flatten().any(|b| {
            is_rod(b) && holds(b, tray)
                || is_level(b)
                    && b.size.iter().all(|v| (0.015..0.095).contains(v))
                    && b.length() < 3.5
                    && crosses(tray, b.start, b.end, b.size[1] / 2.0)
        })
    };
    // Trays come first: the wires of their bottoms look like conduits.
    let mut found: Vec<(Bar, f64)> = vec![];
    let area = |b: &Bar| b.length() * b.size[0];
    hulls.sort_by(|a, b| area(&b.0).total_cmp(&area(&a.0)));
    let mut all: Vec<Bar> = rows.into_iter().flatten().collect();
    for (tray, rungs, only_ladders) in hulls {
        let known = found.iter().any(|(t, _)| trays::is_in(&tray, t));
        let sure = trays::tray(&tray, rungs, only_ladders);
        if known || !open(&tray) {
            continue;
        }
        // Clear rungs over head height are enough where no hanger shows.
        let ladder = rungs >= 0.7 && tray.length() > 2.0 && scene.over_floor(tray.start) > 1.9;
        let sure = match sure {
            Some(sure) if hangs(&tray, &bars) => Some(sure),
            Some(sure) if ladder => Some((85.0 * sure).round() / 100.0),
            _ => None,
        };
        if let Some(sure) = sure {
            let lines = all.iter().chain(bars.iter().flatten());
            let tray = trays::straightened(tray, lines);
            found.push((trays::with_rails(tray, bars.iter().flatten()), sure));
        }
    }
    // Two cannot go through each other: the long and clear ones win.
    all.sort_by(|a, b| {
        let worth = |b: &Bar| b.length() * (1.0 - b.rms / 0.01) * (1.0 - 2.0 * b.clutter);
        worth(b).total_cmp(&worth(a))
    });
    let in_tray = |b: &Bar| found.iter().any(|(t, _)| trays::is_in(b, t));
    for one in all.iter().filter(|b| is_free(scene, b) && !in_tray(b)) {
        for rest in left_over(one, &taken) {
            taken.push((rest.start, rest.end, rest.size[0] / 2.0));
            conduits.push(rest);
        }
    }
    let lies_in_row = |b: &Bar| {
        let places = [0.1, 0.5, 0.9].map(|s| add(b.start, mul(sub(b.end, b.start), s)));
        let on = |p: &V3| {
            let near = |c: &Bar| {
                if dot(c.axis(), b.axis()).abs() < 0.97 {
                    return false;
                }
                let [t, x, y] = place(c, *p);
                (-0.1..c.length() + 0.1).contains(&t)
                    && x.abs() < (b.size[0] / 2.0 + 0.02).max(0.05)
                    && y.abs() < 0.05
            };
            conduits.iter().any(near)
        };
        is_level(b) && places.iter().filter(|p| on(p)).count() >= 2
    };
    for b in &mut bars {
        if b.as_ref().is_some_and(lies_in_row) {
            *b = None;
        }
    }
    // Lamps that are on. Their housings, where they show, are bars.
    for lamp in lamps {
        let mut housing: Option<Bar> = None;
        let mut plates: Vec<Bar> = vec![];
        for b in &mut bars {
            let Some(bar) = b.as_ref().filter(|b| is_level(b)) else {
                continue;
            };
            let middle = mul(add(bar.start, bar.end), 0.5);
            if !is_at(lamp, middle) || bar.length() > 1.3 * lamp.size[0] + 0.1 {
                continue;
            }
            let whole = bar.snug();
            if fits(&whole, lamp) {
                housing = Some(whole);
            } else {
                plates.push(whole);
            }
            *b = None;
        }
        let housing = housing.or_else(|| around_lens(lamp, &plates));
        made.extend(lit(scene, lamp, housing.as_ref()));
    }
    for b in &mut bars {
        let own = |b: &Bar| is_level(b) && found.iter().any(|(t, _)| trays::is_in(b, t));
        if b.as_ref().is_some_and(own) {
            *b = None;
        }
    }
    made.extend(found.iter().map(|(b, sure)| {
        let mut e = element(scene, ItemType::CableTray, b);
        e.class_confidence = Some(*sure);
        e
    }));

    let bars: Vec<Bar> = bars.into_iter().flatten().collect();
    let rods: Vec<&Bar> = bars.iter().filter(|b| is_rod(b)).collect();
    // Rods by where their lower ends are.
    const CELL: f64 = 0.5;
    let cell = |p: V3| [p[0], p[1]].map(|v| (v / CELL).floor() as i32);
    let mut below: HashMap<[i32; 2], Vec<usize>> = HashMap::new();
    for (r, rod) in rods.iter().enumerate() {
        below.entry(cell(low_high(rod).0)).or_default().push(r);
    }
    let held: Vec<Vec<usize>> = (bars.par_iter())
        .map(|b| {
            if !is_level(b) {
                return vec![];
            }
            let more = b.size[0].max(b.size[1]) + 0.2;
            let lo = cell([0, 1, 2].map(|i| b.start[i].min(b.end[i]) - more));
            let hi = cell([0, 1, 2].map(|i| b.start[i].max(b.end[i]) + more));
            let cells = (lo[0]..=hi[0]).flat_map(|x| (lo[1]..=hi[1]).map(move |y| [x, y]));
            let near = cells.filter_map(|c| below.get(&c)).flatten();
            let mut own: Vec<usize> = near.copied().filter(|r| holds(rods[*r], b)).collect();
            own.sort_unstable();
            own
        })
        .collect();
    let mut what: Vec<Option<ItemType>> = vec![None; bars.len()];

    // Channels: what lies across them tells.
    let runs: Vec<(V3, V3, f64)> = (scene.others.iter())
        .filter(|e| matches!(e.class, ItemType::Pipe | ItemType::Conduit | ItemType::Duct))
        .filter_map(|e| match &e.shape {
            Shape::Cylinder { start, end, radius } => Some((*start, *end, *radius)),
            Shape::Box {
                start, end, height, ..
            } => Some((*start, *end, height / 2.0)),
            _ => None,
        })
        .chain(found.iter().map(|(t, _)| (t.start, t.end, t.size[1] / 2.0)))
        .chain(conduits.iter().map(|c| (c.start, c.end, c.size[0] / 2.0)))
        .collect();
    let thin: Vec<bool> = bars.par_iter().map(|b| is_thin_run(scene, b)).collect();
    let thin = with_neighbors(scene, &bars, thin, &runs);
    // What lies across a short channel makes it look too wide for one.
    let narrow: Vec<Option<Bar>> = (bars.par_iter())
        .map(|b| {
            let wide = is_level(b) && b.length() < 1.5 && (0.056..0.085).contains(&b.size[0]);
            let own = wide.then(|| b.uncrossed()).flatten()?;
            (0.036..0.047).contains(&own.size[0]).then_some(own)
        })
        .collect();
    let channel: Vec<bool> = (0..bars.len())
        .into_par_iter()
        .map(|i| {
            let b = narrow[i].as_ref().unwrap_or(&bars[i]);
            // Also two of them back to back.
            if !is_level(b)
                || !(0.015..0.056).contains(&b.size[0])
                || !(0.015..0.115).contains(&b.size[1])
                || b.thick() < 0.03
                || !(0.12..3.5).contains(&b.length())
            {
                return false;
            }
            let carries = runs.iter().filter(|r| crosses(b, r.0, r.1, r.2)).count()
                + (0..bars.len())
                    .filter(|&k| k != i && thin[k] && bars[k].length() > b.length())
                    .filter(|&k| crosses(b, bars[k].start, bars[k].end, bars[k].thick() / 2.0))
                    .count();
            // Under a tray, as wide as it.
            let tray = || {
                let under = |t: &Bar| {
                    b.length() > 0.9 * t.size[0] && crosses(b, t.start, t.end, t.size[1] / 2.0)
                };
                b.length() < 1.5 && found.iter().any(|(t, _)| under(t))
            };
            carries >= 1 && held[i].len() >= 2
                || carries >= 2 && b.length() < 1.5
                || carries >= 4
                || tray()
        })
        .collect();
    for (i, c) in channel.iter().enumerate() {
        if *c {
            what[i] = Some(ItemType::Unistrut);
        }
    }

    // Enough lamps that are on to know what they look like in this scan.
    let lit = lamps.len() >= 10;
    let lights = lights(scene, &bars, &held, &what, lit);
    for (i, sure) in &lights {
        what[*i] = Some(ItemType::Lighting);
        let mut e = element(scene, ItemType::Lighting, &bars[*i]);
        e.class_confidence = Some(*sure);
        let middle = mul(add(bars[*i].start, bars[*i].end), 0.5);
        let gap = scene.above(middle).map_or(0.0, |g| g.0);
        let hangs = !held[*i].is_empty() || gap > 0.35;
        e.kind = Some(if hangs { "pendant" } else { "surface" }.into());
        made.push(e);
    }
    for (i, b) in bars.iter().enumerate() {
        if what[i] == Some(ItemType::Unistrut) {
            let b = narrow[i].as_ref().unwrap_or(b);
            made.push(element(scene, ItemType::Unistrut, b));
        }
    }

    // Thin pipes and conduits, joined like the thicker ones.
    let mut rounds: Vec<Round> = vec![];
    for (i, b) in bars.iter().enumerate() {
        if what[i].is_none() && thin[i] && (is_level(b) || !is_rod(b) || b.length() >= 1.0) {
            what[i] = Some(ItemType::Conduit);
            rounds.push(round(b));
        }
    }
    rounds.extend(conduits.iter().map(round));
    let colors: Vec<(V3, V3, [u8; 3])> = (bars.iter().zip(&thin))
        .filter_map(|(b, thin)| thin.then_some((b.start, b.end, b.rgb)))
        .chain(conduits.iter().map(|b| (b.start, b.end, b.rgb)))
        .collect();
    let mut rounds = one_line(rounds);
    let channels: Vec<&Bar> = (bars.iter().zip(&narrow).zip(&what))
        .filter(|(_, w)| **w == Some(ItemType::Unistrut))
        .map(|((b, own), _)| own.as_ref().unwrap_or(b))
        .collect();
    let retold = tell_apart(scene, &mut rounds, &colors, &channels);
    let net: Network = connect(cache, rounds, &[])?;
    let mut thin_ones = pipes::elements(net, scene.levels, &[], THIN);
    meet_others(scene, &mut thin_ones);
    made.extend(thin_ones);

    // At last the hangers, as now all that they can carry is known.
    let supports = supports(scene, &made, &rods);
    let mut elements = made;
    elements.extend(supports.elements);
    number(&mut elements, &supports.of);
    let left = bars
        .iter()
        .zip(&what)
        .filter(|(b, w)| w.is_none() && b.length() > 0.6);
    let left = left.filter(|(b, _)| !supports.used.iter().any(|r| std::ptr::eq(*r, *b)));
    let mut unclear: Vec<Element> = left
        .map(|(b, _)| element(scene, ItemType::Unclassified, b))
        .collect();
    number(&mut unclear, &[]);
    let retold = as_conduits(scene, &retold, &mut elements);
    Ok(Hung {
        unclear,
        elements,
        retold,
        kept_in: None,
    })
}

fn element(scene: &Scene, class: ItemType, b: &Bar) -> Element {
    let middle = mul(add(b.start, b.end), 0.5);
    shaped(class, b, scene.level(middle))
}

/// An element with the shape of a bar.
pub(crate) fn shaped(class: ItemType, b: &Bar, level: String) -> Element {
    // The lens of a light has far more points than its sides.
    let whole;
    let b = if class == ItemType::Lighting {
        whole = b.snug();
        &whole
    } else {
        b
    };
    let (start, end) = if crate::fit::is_backward(b.start, b.end) {
        (b.end, b.start)
    } else {
        (b.start, b.end)
    };
    let turned = start != b.start;
    let axis = crate::geom::unit(sub(end, start));
    let round = b.radius.filter(|_| class != ItemType::Unistrut);
    let shape = match round {
        Some(radius) => Shape::Cylinder { start, end, radius },
        None => Shape::Box {
            start,
            end,
            width: b.size[0],
            height: b.size[1],
            up: frame(axis).1,
        },
    };
    let names = if turned {
        ["right", "left", "bottom", "top"]
    } else {
        ["left", "right", "bottom", "top"]
    };
    let faces = names.iter().zip(b.sides).filter(|f| f.1);
    let long = (b.length() / 1.0).min(1.0);
    let sharp = (1.0 - b.rms / 0.012).clamp(0.0, 1.0);
    let clear = (1.0 - b.clutter).clamp(0.0, 1.0);
    let confidence = 0.35 + 0.25 * long + 0.25 * sharp + 0.15 * clear;
    Element {
        detail: None,
        id: String::new(),
        class,
        class_confidence: None,
        level,
        host: None,
        connects: vec![],
        kind: None,
        shape,
        parts: vec![],
        size: None,
        observed_faces: (round.is_none()).then(|| faces.map(|f| f.0.to_string()).collect()),
        fit: Some(Fit {
            rms: b.rms,
            inliers: b.points,
            arc_deg: round.map(|_| b.arc_deg),
            confidence: (confidence * 100.0).round() / 100.0,
        }),
        unseen: vec![],
        review: None,
        method: METHOD.into(),
    }
}

/// The housing of a lamp of which only the sides show, as plates beside the
/// lens. It is as large as they and the lens are together.
fn around_lens(lamp: &Lamp, plates: &[Bar]) -> Option<Bar> {
    let [c, s] = lamp.along;
    let rise = c * lamp.slope[0] + s * lamp.slope[1];
    let axis = crate::geom::unit([c, s, rise]);
    let (side, up) = frame(axis);
    let [long, wide] = lamp.size;
    let mut ends = [-long / 2.0, long / 2.0];
    let mut x = [-wide / 2.0, wide / 2.0];
    let mut z = [-lamp.high / 2.0, lamp.high / 2.0];
    let mut sides = [false, false, true, false];
    let mut points = lamp.cells as u64;
    let mut any = false;
    for b in plates {
        if dot(b.axis(), axis).abs() < 0.998 || b.length() < 0.6 * long {
            continue;
        }
        // Its own axes may point the other way, but it is the same box.
        let d = sub(mul(add(b.start, b.end), 0.5), lamp.center);
        let [t, a, h] = [dot(d, axis), dot(d, side), dot(d, up)];
        let [w, high] = b.size;
        let beside = a.abs() + w / 2.0 < wide / 2.0 + 0.045;
        let over = h - high / 2.0 > -0.03 && h + high / 2.0 < 0.22;
        if !beside || !over || high < 0.02 || a.abs() < 0.3 * wide {
            continue;
        }
        any = true;
        sides[usize::from(a > 0.0)] = true;
        x = [x[0].min(a - w / 2.0), x[1].max(a + w / 2.0)];
        z = [z[0].min(h - high / 2.0), z[1].max(h + high / 2.0)];
        ends = [
            ends[0].min(t - b.length() / 2.0),
            ends[1].max(t + b.length() / 2.0),
        ];
        points += b.points;
    }
    let middle = |v: [f64; 2]| (v[0] + v[1]) / 2.0;
    let off = add(mul(side, middle(x)), mul(up, middle(z)));
    let end = |t: f64| add(add(lamp.center, off), mul(axis, t));
    any.then(|| Bar {
        start: end(ends[0]),
        end: end(ends[1]),
        size: [x[1] - x[0], z[1] - z[0]],
        radius: None,
        rms: 0.002,
        arc_deg: 0.0,
        sides,
        points,
        bright: 1.0,
        clutter: 0.0,
        across: vec![],
        rgb: [255; 3],
        outside: [0.0; 2],
    })
}

/// Whether a bar is the housing of a lamp.
fn fits(bar: &Bar, lamp: &Lamp) -> bool {
    let axis = bar.axis();
    let same = (axis[0] * lamp.along[0] + axis[1] * lamp.along[1]).abs() > 0.998;
    let [long, wide] = lamp.size;
    same && (bar.length() - long).abs() < 0.08
        && (-0.01..0.06).contains(&(bar.size[0] - wide))
        && bar.size[1] > 0.015
}

/// The element for a lamp that is on. Without a housing, it is as thin as the
/// lens, as nothing else of it is seen.
fn lit(scene: &Scene, lamp: &Lamp, housing: Option<&Bar>) -> Option<Element> {
    let known = |e: usize| {
        let other = scene.others[e].class;
        let thin = lamp.size[1] < 0.12;
        !matches!(other, ItemType::Duct | ItemType::Wall) && !(thin && other == ItemType::Pipe)
    };
    let limit = 0.01 + lamp.size[1] / 4.0;
    if scene
        .surfaces
        .nearest(lamp.center, limit.min(0.05), known)
        .is_some()
    {
        return None;
    }
    // Light on a slab is not a lamp. One in a hung ceiling is flush with it.
    let on = scene.above(add(lamp.center, [0.0, 0.0, -0.05]));
    if on.is_some_and(|(up, hung)| up < 0.1 && !hung) {
        return None;
    }
    let half = lamp.size[0] / 2.0;
    let [c, s] = lamp.along;
    let rise = c * lamp.slope[0] + s * lamp.slope[1];
    let end = |sign: f64| add(lamp.center, mul([c, s, rise], sign * half));
    let bar = housing.cloned().unwrap_or(Bar {
        start: end(-1.0),
        end: end(1.0),
        size: [lamp.size[1], lamp.high],
        radius: None,
        rms: 0.0,
        arc_deg: 0.0,
        sides: [false, false, true, false],
        points: lamp.cells as u64,
        bright: 1.0,
        clutter: 0.0,
        across: vec![],
        rgb: [255; 3],
        outside: [0.0; 2],
    });
    let mut e = element(scene, ItemType::Lighting, &bar);
    if lamp.round {
        let [x, y, z] = lamp.center;
        e.shape = Shape::Cylinder {
            start: [x, y, z - lamp.high / 2.0],
            end: [x, y, z + lamp.high / 2.0],
            radius: lamp.size[0] / 2.0,
        };
    }
    let kind = match scene.above(add(lamp.center, [0.0, 0.0, -0.05])) {
        Some((up, true)) if up < 0.15 => "recessed",
        Some((up, _)) if up < 0.3 => "surface",
        _ => "pendant",
    };
    e.kind = Some(kind.into());
    e.class_confidence = Some((((0.6 + 0.38 * lamp.full).min(0.98)) * 100.0).round() / 100.0);
    Some(e)
}

/// Bars that are lights, and how sure that is.
fn lights(
    scene: &Scene,
    bars: &[Bar],
    held: &[Vec<usize>],
    what: &[Option<ItemType>],
    lit: bool,
) -> Vec<(usize, f64)> {
    const FOOT: f64 = 0.3048;
    let may = |i: usize| {
        let b = &bars[i];
        let [w, h] = b.size;
        what[i].is_none()
            && is_level(b)
            && b.radius.is_none()
            && (0.03..0.36).contains(&w)
            // Of a bright one, often only the bottom shows.
            && (if b.bright > 0.4 { 0.004 } else { 0.025 }..0.21).contains(&h)
            && b.thick() > 0.045
            && (0.45..7.5).contains(&b.length())
            && b.clutter < 0.5
            && b.rms < 0.0085
    };
    let list: Vec<usize> = (0..bars.len()).filter(|&i| may(i)).collect();
    let own: Vec<(f64, bool)> = list
        .par_iter()
        .map(|&i| {
            let b = &bars[i];
            let middle = mul(add(b.start, b.end), 0.5);
            let top = add(middle, [0.0, 0.0, b.size[1] / 2.0]);
            let above = scene.above(add(middle, [0.0, 0.0, -0.05]));
            // Light on a slab, or a rough place of it.
            if b.size[1] < 0.035 && above.is_some_and(|(up, hung)| up < 0.1 && !hung) {
                return (0.0, false);
            }
            let gap = scene.above(top).map_or(f64::INFINITY, |g| g.0);
            let hangs = !held[i].is_empty() && gap > 0.05;
            let mut sum = 0.0;
            if hangs {
                sum += 2.0;
            }
            if b.bright > 0.12 {
                sum += 1.0 + (b.bright * 2.0).min(1.0);
            }
            // Among lamps that are on, and in black, it is something else.
            else if lit {
                sum -= 1.0;
            }
            if b.bright <= 0.12 && b.rgb.iter().all(|c| *c < 90) {
                sum -= 1.0;
            }
            let feet = b.length() / (2.0 * FOOT);
            if (feet - feet.round()).abs() < 0.1 && feet > 0.8 {
                sum += 0.5;
            }
            if b.rms > 0.007 {
                sum -= 0.5;
            }
            // Not flat against a wall, and not a part of a larger thing.
            let near = |e: usize| scene.others[e].class != ItemType::Wall;
            let side = scene.surfaces.nearest(middle, b.size[0] / 2.0 + 0.03, near);
            if side.is_some() {
                sum -= 1.5;
            }
            // The edge of a beam goes on beside its box, on one side. Around
            // the tubes of a light, a housing shows on both.
            let [a, c] = b.outside;
            if a.max(c) > 0.15 && a.min(c) < 0.3 * a.max(c) {
                sum -= 2.0;
            }
            (sum, hangs)
        })
        .collect();
    let same = |a: &Bar, b: &Bar| (0..2).all(|k| (a.size[k] - b.size[k]).abs() < 0.012);
    let mut out = vec![];
    for (k, &i) in list.iter().enumerate() {
        let twins = (0..list.len())
            .filter(|&l| l != k && same(&bars[i], &bars[list[l]]) && own[l].1 == own[k].1)
            .map(|l| own[l].0);
        let mut twins: Vec<f64> = twins.collect();
        twins.sort_by(|a, b| b.total_cmp(a));
        // Lights come in numbers.
        let more = match twins.get(2) {
            Some(third) if *third >= 1.5 => 1.0,
            _ => 0.0,
        };
        let sum = own[k].0 + more;
        let b = &bars[i];
        if sum >= 2.5 && (own[k].1 || b.bright > 0.12) {
            let sure = (0.55 + 0.1 * (sum - 2.0)).min(0.95);
            out.push((i, (sure * 100.0).round() / 100.0));
        }
    }
    out
}

/// Whether a bar looks like one thin pipe or conduit.
fn is_thin_run(scene: &Scene, b: &Bar) -> bool {
    let Some(r) = b.radius else {
        return false;
    };
    let od = 2.0 * r;
    if od < THIN_OD[0] || od > THIN_OD[1] || b.length() < 0.45 || b.arc_deg < 135.0 {
        return false;
    }
    if b.clutter > 0.4 || b.rms > 0.0085 {
        return false;
    }
    if od > 0.062 && (b.length() < 1.2 || b.rms > 0.0065 || b.clutter > 0.2) {
        return false;
    }
    if !is_level(b) && b.length() < 1.0 {
        return false;
    }
    let middle = mul(add(b.start, b.end), 0.5);
    // The grid and the trim of hung ceilings are at their height.
    if let Some((up, true)) = scene.above(add(middle, [0.0, 0.0, -0.03])) {
        if up < 0.06 {
            return false;
        }
    }
    // Corners of walls look round, too.
    let wall = |e: usize| {
        !matches!(
            scene.others[e].class,
            ItemType::Wall | ItemType::Door | ItemType::Window
        )
    };
    let touches = scene.surfaces.nearest(middle, r + 0.03, wall).is_some();
    !touches || b.arc_deg >= 180.0 && b.length() > 1.5
}

/// Long lines of which little shows are pipes or conduits, too, if they lie on
/// channels or next to other ones.
fn with_neighbors(
    scene: &Scene,
    bars: &[Bar],
    thin: Vec<bool>,
    runs: &[(V3, V3, f64)],
) -> Vec<bool> {
    let may = |b: &Bar| {
        let round = b
            .radius
            .is_some_and(|r| (THIN_OD[0]..0.065).contains(&(2.0 * r)));
        round
            && is_level(b)
            && b.length() > 1.5
            && b.arc_deg >= 60.0
            && b.rms < 0.004
            && b.clutter < 0.3
            && is_free(scene, b)
    };
    let channel = |b: &Bar| {
        is_level(b) && (0.03..0.056).contains(&b.thick()) && (0.12..3.5).contains(&b.length())
    };
    let next = |b: &Bar, start: V3, end: V3, radius: f64| {
        let axis = b.axis();
        if radius > 0.09 || dot(axis, crate::geom::unit(sub(end, start))).abs() < 0.998 {
            return false;
        }
        let t = [start, end].map(|p| dot(sub(p, b.start), axis));
        let over = t[0].max(t[1]).min(b.length()) - t[0].min(t[1]).max(0.0);
        let d = sub(start, b.start);
        let off = length(sub(d, mul(axis, dot(d, axis))));
        over > 0.5 * b.length() && off < 0.2 && off > radius + b.size[0] / 2.0 - 0.005
    };
    let mut out = thin;
    // From neighbor to neighbor.
    for _ in 0..3 {
        let known = &out;
        let new: Vec<bool> = (0..bars.len())
            .into_par_iter()
            .map(|i| {
                let b = &bars[i];
                if known[i] || !may(b) {
                    return known[i];
                }
                let half = b.size[0] / 2.0;
                let lies = |c: &&Bar| channel(c) && crosses(c, b.start, b.end, half);
                let carried = bars.iter().filter(lies).count();
                let beside = runs.iter().any(|r| next(b, r.0, r.1, r.2))
                    || (0..bars.len()).any(|k| {
                        let o = &bars[k];
                        k != i && known[k] && next(b, o.start, o.end, o.size[0] / 2.0)
                    });
                let clear = b.length() > 3.0 && b.rms < 0.003 && b.arc_deg >= 90.0;
                beside || clear || carried >= 2 && carried as f64 > b.length() / 4.0
            })
            .collect();
        if new == out {
            break;
        }
        out = new;
    }
    out
}

/// Whether a conduit is not a part of something that is known.
fn is_free(scene: &Scene, b: &Bar) -> bool {
    let middle = mul(add(b.start, b.end), 0.5);
    let r = b.size[0] / 2.0;
    // Not the grid of a hung ceiling.
    let grid = scene
        .above(add(middle, [0.0, 0.0, -r]))
        .is_some_and(|(up, hung)| hung && up < 0.06);
    let wall = |e: usize| scene.others[e].class != ItemType::Wall;
    !grid && scene.surfaces.nearest(middle, r + 0.01, wall).is_none()
}

/// The parts of a conduit that go through none of the given runs.
fn left_over(b: &Bar, taken: &[(V3, V3, f64)]) -> Vec<Bar> {
    const SHORTEST: f64 = 0.8;
    const STEP: f64 = 0.05;
    let (axis, long) = (b.axis(), b.length());
    let own = b.size[0] / 2.0;
    let n = (long / STEP).ceil() as usize;
    let mut free = vec![true; n + 1];
    for (start, end, radius) in taken {
        let limit = (0.7 * (radius + own)).max(0.012);
        // A quick look first.
        let reach = |i: usize| {
            let lo = b.start[i].min(b.end[i]) - limit;
            let hi = b.start[i].max(b.end[i]) + limit;
            start[i].max(end[i]) > lo && start[i].min(end[i]) < hi
        };
        if !(0..3).all(reach) {
            continue;
        }
        let run = sub(*end, *start);
        let square = dot(run, run).max(1e-9);
        for (k, f) in free.iter_mut().enumerate() {
            let p = add(b.start, mul(axis, (k as f64 * STEP).min(long)));
            let t = (dot(sub(p, *start), run) / square).clamp(0.0, 1.0);
            let off = length(sub(p, add(*start, mul(run, t))));
            *f &= off > limit;
        }
    }
    let mut out = vec![];
    let mut from = None;
    for k in 0..=n + 1 {
        match (free.get(k).copied().unwrap_or(false), from) {
            (true, None) => from = Some(k),
            (false, Some(a)) => {
                let (lo, hi) = (a as f64 * STEP, ((k - 1) as f64 * STEP).min(long));
                if hi - lo > SHORTEST {
                    out.push(Bar {
                        start: add(b.start, mul(axis, lo)),
                        end: add(b.start, mul(axis, hi)),
                        points: (b.points as f64 * (hi - lo) / long) as u64,
                        ..b.clone()
                    });
                }
                from = None;
            }
            _ => {}
        }
    }
    out
}

fn round(b: &Bar) -> Round {
    Round {
        run: Run {
            start: b.start,
            end: b.end,
            radius: b.radius.unwrap_or(b.thick() / 2.0),
            rms: b.rms,
            shape: 0.0,
            points: b.points,
            arc_deg: b.arc_deg,
            covered: 1.0,
            unseen: vec![],
        },
        class: ItemType::Pipe,
        sure: 0.5,
        // On their own, these could be anything.
        weak: b.length() < 1.2 || b.rms > 0.0072 && b.length() < 3.0,
    }
}

/// Thin runs on one line as one. How thick they look differs a little from
/// place to place, so this is more patient than for thicker pipes.
fn one_line(mut rounds: Vec<Round>) -> Vec<Round> {
    const GAP: f64 = 0.8;
    rounds.sort_by(|a, b| b.run.length().total_cmp(&a.run.length()));
    let mut out: Vec<Round> = vec![];
    while !rounds.is_empty() {
        let mut one = rounds.remove(0);
        loop {
            let run = &one.run;
            let (axis, long) = (run.axis(), run.length());
            let fits = |b: &Run| {
                let t = [b.start, b.end].map(|p| dot(sub(p, run.start), axis));
                let (lo, hi) = (t[0].min(t[1]), t[0].max(t[1]));
                let gap = (lo - long).max(-hi);
                let turn = 0.01 + 0.01 / b.length().max(0.3);
                if gap > GAP.min(b.length()) || dot(axis, b.axis()).abs() < turn.cos() {
                    return None;
                }
                let near = if lo + hi > long {
                    (run.end, if t[0] < t[1] { b.start } else { b.end })
                } else {
                    (run.start, if t[0] < t[1] { b.end } else { b.start })
                };
                let d = sub(near.1, near.0);
                let off = length(sub(d, mul(axis, dot(d, axis))));
                let alike = (b.radius - run.radius).abs() < (0.25 * run.radius).max(0.004);
                (alike && off < 0.012 + 0.01 * gap.max(0.0)).then_some((gap, lo, hi))
            };
            let next = rounds.iter().enumerate();
            let next = next.filter_map(|(k, b)| fits(&b.run).map(|f| (k, f)));
            let Some((k, (gap, lo, hi))) = next.min_by(|a, b| a.1 .0.total_cmp(&b.1 .0)) else {
                break;
            };
            let b = rounds.remove(k);
            one = joined(&one, &b, [lo, hi], gap);
        }
        out.push(one);
    }
    out
}

/// Two runs on one line, with the gap between them. `at` is where the second
/// one lies along the first.
fn joined(a: &Round, b: &Round, at: [f64; 2], gap: f64) -> Round {
    let (axis, long) = (a.run.axis(), a.run.length());
    let backward = dot(axis, b.run.axis()) < 0.0;
    let (b_start, b_end) = if backward {
        (b.run.end, b.run.start)
    } else {
        (b.run.start, b.run.end)
    };
    let start = if at[0] < 0.0 { b_start } else { a.run.start };
    let end = if at[1] > long { b_end } else { a.run.end };
    let shift = (-at[0]).max(0.0);
    let turned = |g: &[f64; 2]| {
        let l = b.run.length();
        if backward {
            [l - g[1], l - g[0]]
        } else {
            *g
        }
    };
    let mut unseen: Vec<[f64; 2]> = (a.run.unseen.iter().map(|g| g.map(|v| v + shift)))
        .chain(
            b.run
                .unseen
                .iter()
                .map(|g| turned(g).map(|v| v + at[0] + shift)),
        )
        .collect();
    if gap > 0.15 {
        let from = if at[0] > 0.0 { long } else { at[1] };
        unseen.push([from + shift, from + shift + gap]);
    }
    unseen.sort_by(|a, b| a[0].total_cmp(&b[0]));
    let (n, m) = (a.run.points as f64, b.run.points as f64);
    let mean = |x: f64, y: f64| (x * n + y * m) / (n + m).max(1.0);
    Round {
        run: Run {
            start,
            end,
            radius: mean(a.run.radius, b.run.radius),
            rms: mean(a.run.rms, b.run.rms),
            points: a.run.points + b.run.points,
            arc_deg: a.run.arc_deg.max(b.run.arc_deg),
            unseen,
            ..a.run.clone()
        },
        weak: a.weak && b.weak,
        ..a.clone()
    }
}

/// Which of the thin runs are conduits and which are pipes.
fn tell_apart(
    scene: &Scene,
    rounds: &mut [Round],
    colors: &[(V3, V3, [u8; 3])],
    channels: &[&Bar],
) -> Vec<(usize, f64)> {
    let known = known_runs(scene);
    let new = rounds.len();
    let runs = rounds
        .iter()
        .map(|r| &r.run)
        .chain(known.iter().map(|k| &k.1));
    let runs: Vec<Run> = runs.cloned().collect();
    let pipe = |e: usize| scene.others[e].class != ItemType::Pipe;
    let rack = racks(&runs);
    let own = |i: usize| -> f64 {
        let run = &runs[i];
        // Lying on channels, not hanging from a clevis.
        let on = |c: &&&Bar| crosses(c, run.start, run.end, run.radius);
        let lies =
            run.length() > 1.0 && channels.iter().filter(on).count() as f64 > run.length() / 4.0;
        let od = 2.0 * run.radius;
        // Thicker ones are more often pipes, thinner ones conduits.
        let mut sum = ((0.036 - od) / 0.008).clamp(-1.2, 1.0);
        // Thin-walled conduit has sizes of its own. Those of steel pipe are
        // also those of rigid conduit, so they say less.
        let is = |list: &[f64]| list.iter().any(|v| (v - od).abs() < 0.0012);
        match (is(&EMT_OD), is(&STEEL_OD)) {
            (true, false) => sum += 0.7,
            (false, true) => sum -= 0.5,
            _ => (),
        }
        sum += match rack[i].len() {
            1 => 0.0,
            2 => 0.6,
            3 => 1.4,
            _ => 2.4,
        };
        if lies {
            sum += 0.5;
        }
        if let Some((e, _)) = i.checked_sub(new).map(|k| &known[k]) {
            let e = &scene.others[*e];
            return match (e.class, e.connects.is_empty()) {
                (ItemType::Conduit, _) => sum + 1.0,
                (_, true) => sum,
                _ => sum - 1.6,
            };
        }
        let middle = mul(add(run.start, run.end), 0.5);
        let up = scene.above(add(middle, [0.0, 0.0, run.radius]));
        if up.is_some_and(|(up, hung)| !hung && up < 0.06) {
            sum += 0.8;
        }
        // Copper and painted pipes have a color, conduits are gray or white.
        let mut lengths = [0.0; 2];
        for (a, b, rgb) in colors {
            let on = |p: V3| {
                let d = sub(p, run.start);
                let t = dot(d, run.axis());
                (-0.05..run.length() + 0.05).contains(&t)
                    && length(sub(d, mul(run.axis(), t))) < 0.02
            };
            if on(*a) && on(*b) {
                lengths[usize::from(is_colored(*rgb))] += length(sub(*b, *a));
            }
        }
        if lengths[1] > lengths[0] {
            sum -= 2.6;
        }
        // Branches of a pipe.
        let ends = [run.start, run.end];
        let joins = |p: &V3| scene.surfaces.nearest(*p, 0.06, pipe).is_some();
        if ends.iter().any(joins) {
            sum -= 1.6;
        }
        sum
    };
    let sums: Vec<f64> = (0..runs.len()).into_par_iter().map(own).collect();
    let all = |i: usize| {
        // What shares a rack is mostly the same.
        let others = rack[i].iter().filter(|k| **k != i).map(|k| sums[*k]);
        let mean = others.sum::<f64>() / (rack[i].len() as f64 - 1.0).max(1.0);
        sums[i] + 0.8 * mean.clamp(-1.5, 1.5)
    };
    for (i, round) in rounds.iter_mut().enumerate() {
        let sum = all(i);
        (round.class, round.sure) = if sum > 0.0 {
            (ItemType::Conduit, crate::types::sure(sum))
        } else {
            (ItemType::Pipe, crate::types::sure(sum))
        };
    }
    let may = |k: &usize| {
        let e = &scene.others[known[*k].0];
        e.class == ItemType::Pipe && e.connects.is_empty() && e.review.is_none()
    };
    let sure = |k: usize| (known[k].0, all(new + k));
    let list = (0..known.len()).filter(may).map(sure).filter(|k| k.1 > 0.0);
    list.map(|(e, sum)| (e, crate::types::sure(sum))).collect()
}

/// Level pipes and conduits found earlier that may share a rack with others.
fn known_runs(scene: &Scene) -> Vec<(usize, Run)> {
    let run = |(i, e): (usize, &Element)| match (e.class, &e.shape) {
        (ItemType::Pipe | ItemType::Conduit, Shape::Cylinder { start, end, radius })
            if *radius < 0.09 && !e.is_fitting() =>
        {
            let run = Run {
                start: *start,
                end: *end,
                radius: *radius,
                rms: 0.0,
                shape: 0.0,
                points: 0,
                arc_deg: 0.0,
                covered: 1.0,
                unseen: vec![],
            };
            (run.axis()[2].abs() < SLOPE && run.length() > 1.0).then_some((i, run))
        }
        _ => None,
    };
    scene.others.iter().enumerate().filter_map(run).collect()
}

/// Adds these pipes as conduits and gives back what they were.
fn as_conduits(scene: &Scene, list: &[(usize, f64)], elements: &mut Vec<Element>) -> Vec<Element> {
    const NAME: &str = "conduit-";
    let number = |e: &Element| e.id.strip_prefix(NAME)?.parse::<usize>().ok();
    let mut last = scene.others.iter().filter_map(number).max().unwrap_or(0);
    let mut before = vec![];
    for (i, sure) in list {
        let old = scene.others[*i].clone();
        last += 1;
        let mut e = old.clone();
        e.id = format!("{NAME}{last:06}");
        e.class = ItemType::Conduit;
        e.class_confidence = Some(*sure);
        if let Some(size) = &mut e.size {
            size.nominal = None;
        }
        for id in elements
            .iter_mut()
            .flat_map(|o| o.host.iter_mut().chain(&mut o.connects))
        {
            if *id == old.id {
                id.clone_from(&e.id);
            }
        }
        elements.push(e);
        before.push(old);
    }
    before
}

/// Whether something has a color of its own, not that of the lamps around.
fn is_colored(rgb: [u8; 3]) -> bool {
    let [lo, hi] = [rgb.iter().min(), rgb.iter().max()].map(|v| v.copied().map_or(0.0, f64::from));
    hi > 50.0 && (hi - lo) / hi > 0.33
}

/// The runs that lie side by side with each run, and itself. They are about
/// equally thick, or they lie on the same thing.
fn racks(runs: &[Run]) -> Vec<Vec<usize>> {
    /// Largest radius of what may be told by lying on the same thing.
    const SMALL: f64 = 0.06;
    let near = |a: &Run, b: &Run| {
        let axis = a.axis();
        let bottom = |r: &Run| r.start[2].min(r.end[2]) - r.radius;
        let rest = axis[2].abs() < 0.02
            && a.radius.max(b.radius) < SMALL
            && (bottom(a) - bottom(b)).abs() < 0.008 + 0.01 * a.length().max(b.length());
        let alike = (a.radius - b.radius).abs() < 0.35 * a.radius;
        if dot(axis, b.axis()).abs() < 0.998 || !(alike || rest) {
            return false;
        }
        let t = [b.start, b.end].map(|p| dot(sub(p, a.start), axis));
        let over = t[0].max(t[1]).min(a.length()) - t[0].min(t[1]).max(0.0);
        let d = sub(b.start, a.start);
        let off = length(sub(d, mul(axis, dot(d, axis))));
        over > 0.4 * a.length().min(b.length()) && off > 0.5 * a.radius && off < 0.16
    };
    let pairs: Vec<Vec<usize>> = (0..runs.len())
        .into_par_iter()
        .map(|i| {
            (i + 1..runs.len())
                .filter(|&k| near(&runs[i], &runs[k]))
                .collect()
        })
        .collect();
    let mut group: Vec<usize> = (0..runs.len()).collect();
    fn root(group: &[usize], mut i: usize) -> usize {
        while group[i] != i {
            i = group[i];
        }
        i
    }
    for (i, others) in pairs.iter().enumerate() {
        for &k in others {
            let (a, b) = (root(&group, i), root(&group, k));
            group[a.max(b)] = a.min(b);
        }
    }
    let mut members: Vec<Vec<usize>> = vec![vec![]; runs.len()];
    for i in 0..runs.len() {
        members[root(&group, i)].push(i);
    }
    (0..runs.len())
        .map(|i| members[root(&group, i)].clone())
        .collect()
}

/// Joins the ends of thin runs to the pipes and ducts found earlier.
fn meet_others(scene: &Scene, thin: &mut [Element]) {
    let round = |e: usize| {
        let e = &scene.others[e];
        !matches!(e.class, ItemType::Pipe | ItemType::Conduit | ItemType::Duct)
    };
    let used: Vec<V3> = (thin.iter().filter(|e| e.is_fitting()))
        .flat_map(|e| <[V3; 2]>::from(e.shape.ends()))
        .collect();
    for e in thin.iter_mut().filter(|e| !e.is_fitting()) {
        let Shape::Cylinder { start, end, radius } = &mut e.shape else {
            continue;
        };
        let axis = crate::geom::unit(sub(*end, *start));
        for (tip, out) in [(start, mul(axis, -1.0)), (end, axis)] {
            if used.iter().any(|u| length(sub(*u, *tip)) < 0.01) {
                continue;
            }
            // The next pipe within a hand's width ahead.
            let step = |k: usize| add(*tip, mul(out, 0.01 * k as f64));
            let hit = (0..10).find_map(|k| {
                let limit = 0.012 + *radius / 2.0;
                scene
                    .surfaces
                    .nearest(step(k), limit, round)
                    .map(|h| (k, h.0))
            });
            if let Some((k, other)) = hit {
                *tip = step(k);
                e.connects.push(scene.others[other].id.clone());
            }
        }
    }
}

struct Supports<'a> {
    elements: Vec<Element>,
    /// What each of them carries: its place among the known elements, or among
    /// the new ones.
    of: Vec<Carried>,
    /// The bars that they were.
    used: Vec<&'a Bar>,
}

#[derive(Clone, Debug)]
enum Carried {
    Known(String),
    New(usize),
}

/// Rods that end at something they can carry.
fn supports<'a>(scene: &Scene, made: &[Element], rods: &[&'a Bar]) -> Supports<'a> {
    let new = Surfaces::of(made);
    let found: Vec<Option<(Element, Carried)>> = rods
        .par_iter()
        .map(|rod| {
            if rod.length() < 0.08 {
                return None;
            }
            let (low, high) = low_high(rod);
            let up = scene.above(high).map(|g| g.0);
            // From places near its lower end, as it may reach into a clamp.
            let axis = mul(sub(high, low), 1.0 / rod.length());
            let known = |e: usize| {
                let e = &scene.others[e];
                !matches!(e.class, ItemType::Pipe | ItemType::Conduit | ItemType::Duct)
            };
            let places = [0.0, -0.04, 0.05].map(|t| add(low, mul(axis, t)));
            // The sides of a tray hide the lower ends of its rods.
            let below = [1, 2, 3, 4, 5, 6].map(|k| add(low, mul(axis, -0.05 * f64::from(k))));
            let nearest =
                |places: &[V3], limit: f64, s: &Surfaces, skip: &dyn Fn(usize) -> bool| {
                    let all = places.iter().filter_map(|p| s.nearest(*p, limit, skip));
                    all.min_by(|a, b| a.1.total_cmp(&b.1))
                };
            let mut a = nearest(&places, 0.075, &scene.surfaces, &known);
            let mut b = nearest(&places, 0.075, &new, &|_| false);
            if a.is_none() && b.is_none() && axis[2] > 0.97 && rod.length() > 0.3 {
                a = nearest(&below, 0.03, &scene.surfaces, &known);
                b = nearest(&below, 0.03, &new, &|e| made[e].class == ItemType::Lighting);
            }
            let (carried, class) = match (a, b) {
                (Some(a), Some(b)) if a.1 <= b.1 => {
                    (Carried::Known(scene.others[a.0].id.clone()), None)
                }
                (_, Some(b)) => (Carried::New(b.0), Some(made[b.0].class)),
                (Some(a), None) => (Carried::Known(scene.others[a.0].id.clone()), None),
                (None, None) => return None,
            };
            let light = class == Some(ItemType::Lighting);
            // It has to come from the slab, or from nearly there.
            let from_slab = up.is_some_and(|u| u < 0.3);
            if !from_slab && !(light && rod.length() > 0.2) {
                return None;
            }
            let class = if light {
                ItemType::LightSupport
            } else {
                ItemType::Hanger
            };
            let mut e = element(scene, class, rod);
            let flat = rod.radius.is_none() && {
                let [a, b] = rod.size;
                a.max(b) > 1.8 * a.min(b)
            };
            e.kind = Some(
                match (light, flat) {
                    (true, _) => "stem",
                    (false, true) => "strap",
                    (false, false) => "rod",
                }
                .into(),
            );
            let close = up.map_or(0.0, |u| (1.0 - u.max(0.0) / 0.3).max(0.0));
            let sure = 0.6 + 0.2 * close + 0.15 * rod.length().min(1.0);
            e.class_confidence = Some((sure * 100.0).round() / 100.0);
            Some((e, carried))
        })
        .collect();
    let used = rods
        .iter()
        .zip(&found)
        .filter(|(_, f)| f.is_some())
        .map(|(r, _)| *r)
        .collect();
    let (elements, of) = found.into_iter().flatten().unzip();
    Supports { elements, of, used }
}

/// Orders and names the elements, and links supports with what they carry.
/// Supports come last in the list.
fn number(elements: &mut Vec<Element>, of: &[Carried]) {
    let first = elements.len() - of.len();
    let mut order: Vec<usize> = (0..elements.len()).collect();
    let key = |e: &Element| {
        let (a, b) = e.shape.ends();
        (e.class, e.level.clone(), place_in_mm(a), place_in_mm(b))
    };
    order.sort_by_cached_key(|&i| key(&elements[i]));
    let mut count = HashMap::<ItemType, usize>::new();
    for &i in &order {
        if elements[i].id.is_empty() {
            let class = elements[i].class;
            let n = count.entry(class).or_default();
            *n += 1;
            elements[i].id = format!("{}-{n:06}", class.id());
        }
    }
    for (k, c) in of.iter().enumerate() {
        let id = elements[first + k].id.clone();
        match c {
            Carried::Known(other) => elements[first + k].connects.push(other.clone()),
            Carried::New(i) => {
                let other = elements[*i].id.clone();
                elements[first + k].connects.push(other);
                // A light belongs together with its stems.
                if elements[*i].class == ItemType::Lighting {
                    elements[*i].connects.push(id);
                }
            }
        }
    }
    let mut sorted: Vec<Option<Element>> = std::mem::take(elements).into_iter().map(Some).collect();
    elements.extend(order.into_iter().filter_map(|i| sorted[i].take()));
}
