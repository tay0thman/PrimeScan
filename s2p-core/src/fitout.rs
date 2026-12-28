//! Stage 8: what stands on the floors, and sprinklers. Stairs, railings,
//! equipment, vehicles, furniture and parking spaces.
//!
//! Only looks at what is on nothing that is known. Railings are the
//! exception: their tubes were taken for pipes, and are told again here.

use crate::bars::{join, Bar, Sampled};
use crate::elements::{Element, Shape};
use crate::error::Result;
use crate::fit::{level_at, main_directions, place_in_mm, replace, thinned, Cache};
use crate::geom::{add, sub, unit, V3};
use crate::ground::Ground;
use crate::hung::{keep_unclear, Scene};
use crate::ingest::IngestOptions;
use crate::items::ItemType;
use crate::levels::LevelsFile;
use crate::manifest::{Manifest, WorkFolder};
use crate::measure::measure;
use crate::near::Near;
use crate::paint;
use crate::parking::spaces;
use crate::progress::{count, Progress};
use crate::railings::railings;
use crate::rest::{free_points, strands, Free};
use crate::sprinklers::{lines, sprinklers};
use crate::stairs::{patches, stairs, Frame};
use crate::thin::ThinRecord;
use crate::things::things;
use crate::tile::TileKey;
use rayon::prelude::*;
use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::Ordering::Relaxed;

/// What this search finds, and so replaces when it runs again.
const CLASSES: [ItemType; 7] = [
    ItemType::Sprinkler,
    ItemType::Stair,
    ItemType::Railing,
    ItemType::Equipment,
    ItemType::Vehicle,
    ItemType::Furniture,
    ItemType::ParkingSpace,
];

/// Whether this search looks for elements of its type.
pub(crate) fn stands(e: &Element) -> bool {
    CLASSES.contains(&e.class)
}

/// How far up to look where there is no ceiling, such as on a roof.
const OPEN: f64 = 4.0;

/// What was found.
#[derive(Clone, Debug)]
pub struct Fitout {
    pub elements: Vec<Element>,
    /// Large things that could not be told.
    pub unclear: Vec<Element>,
    /// Found earlier as something else. They are parts of the new ones.
    pub retold: Vec<Element>,
    /// Earlier ones from elsewhere were replaced and kept in this file.
    pub kept_in: Option<&'static str>,
}

/// Finds what stands on the floors, and sprinklers, writes it to
/// `elements.json` in place of what was found of it earlier, and marks its
/// points in the tiles. Everything else has to be known.
pub fn fit_fitout(work: &Path, options: &IngestOptions, progress: &Progress) -> Result<Fitout> {
    let (mut found, kept_in) = replace(
        work,
        stands,
        options,
        progress,
        |work, manifest, others| find_fitout(work, manifest, others, options, progress),
        |f| (&f.elements, &f.retold),
    )?;
    found.kept_in = kept_in;
    keep_unclear(work, &mut found.unclear, stands, options)?;
    Ok(found)
}

/// Searches the thinned copy, which has to exist.
pub fn find_fitout(
    work: &WorkFolder,
    manifest: &Manifest,
    others: &[Element],
    options: &IngestOptions,
    progress: &Progress,
) -> Result<Fitout> {
    let index = thinned(work, manifest, options)?;
    let levels = LevelsFile::load(&work.levels_path())?.resolved(manifest.origin_shift);
    let threads = options.thread_pool()?;
    let cache = Cache::new(work, &index, options);
    let main = main_directions(&cache, &index)?;
    let tiles = (index.tiles.len() + 3 * manifest.tiles.len()) as u64;
    progress.tiles_total.store(tiles, Relaxed);
    let scene = Scene::new(others, &levels);
    let mut beside = lines(&scene);
    progress.note(format!(
        "Looking for sprinklers along {} pipes",
        count(beside.len() as u64)
    ));
    measure(work, manifest, &mut beside, None, &threads, progress)?;
    let mut elements: Vec<Element> = vec![];
    let mut retold: Vec<usize> = vec![];
    let mut unclear: Vec<Element> = vec![];
    let frame = Frame {
        axes: [main[0], main[1]],
    };
    for (i, level) in levels.iter().enumerate() {
        let next = levels.get(i + 1).map(|n| n.z_floor - 0.05);
        let top = next
            .or(level.z_ceiling.map(|z| z + 0.05))
            .unwrap_or(level.z_floor + OPEN);
        let note = |what: &str| progress.note(format!("{}: {what}", level.name));
        note("looking at what stands there");
        let (free, ground, long) = threads.install(|| {
            let heights = [level.z_floor - 0.05, top];
            let free = free_points(&cache, &index, others, heights, progress)?;
            let near = Near::new(&free);
            let between = [level.z_floor, top];
            let flat = patches(&near, &frame, between);
            let stairs = stairs(&near, &scene, &frame, &flat, between);
            let ground = Ground::new(&scene, level, &stairs, &frame, &flat);
            let mine = |e: &Element| level_at(&levels, e.shape.ends().1[2]) == i;
            let heads = sprinklers(&near, &scene, &beside);
            elements.extend(stairs);
            elements.extend(heads.into_iter().filter(mine));
            drop(near);
            let long = join(strands(
                &low_ones(&free, &ground),
                main[0],
                options,
                progress,
            )?);
            Ok::<_, crate::error::Error>((free, ground, long))
        })?;
        note(&format!(
            "measuring {} rails and posts",
            count(long.len() as u64)
        ));
        let mut probes: Vec<Sampled> = long.into_iter().map(Sampled::new).collect();
        measure(work, manifest, &mut probes, None, &threads, progress)?;
        let bars: Vec<Bar> = threads.install(|| {
            let bars = probes.into_par_iter().map(|p| p.settled().bar());
            bars.flatten().collect()
        });
        let (rails, gone) = railings(&scene, &ground, &bars);
        elements.extend(rails);
        retold.extend(gone);
        note("looking for equipment and vehicles");
        let mut own: Vec<Element> = elements.clone();
        own.extend(around_stairs(&elements, level.z_floor));
        let found = threads.install(|| things(free, &scene, &ground, frame.axes, &own));
        elements.extend(found.elements);
        unclear.extend(found.unclear);
        retold.extend(found.gone);
        note("looking for lines on the floor");
        if let Some(map) = paint::map(work, manifest, &ground, &threads, progress)? {
            let found = threads.install(|| spaces(&map, &scene, &ground));
            parked(&mut elements, &found);
            elements.extend(found);
        }
    }
    retold.sort_unstable();
    retold.dedup();
    let retold = retold.into_iter().map(|i| others[i].clone()).collect();
    number(&mut elements);
    number(&mut unclear);
    Ok(Fitout {
        elements,
        unclear,
        retold,
        kept_in: None,
    })
}

/// What stands in a parking space and has the size of a car is one.
fn parked(elements: &mut [Element], spaces: &[Element]) {
    for e in elements {
        let Shape::Box {
            start,
            end,
            width,
            height,
            ..
        } = e.shape
        else {
            continue;
        };
        let (wide, long) = (width.min(height), width.max(height));
        let high = end[2] - start[2];
        let sized =
            (1.3..2.4).contains(&wide) && (3.0..6.2).contains(&long) && (1.1..2.4).contains(&high);
        let told = matches!(e.class, ItemType::Vehicle | ItemType::Equipment);
        if !told || !sized {
            continue;
        }
        let there = spaces.iter().any(|s| match &s.shape {
            Shape::Slab(s) => s.covers([start[0], start[1]]) && (s.top - start[2]).abs() < 0.4,
            _ => false,
        });
        if there {
            e.class = ItemType::Vehicle;
            e.kind = Some("car".into());
            e.class_confidence = e.class_confidence.map(|c| c.max(0.88));
        }
    }
}

/// The room over and under stairs, with the strings and what else is part of
/// them.
fn around_stairs(elements: &[Element], floor: f64) -> Vec<Element> {
    let stairs = elements.iter().filter(|e| e.class == ItemType::Stair);
    let room = |e: &Element, start: V3, end: V3, width: f64, top: f64| Element {
        // Everything inside of a door belongs to it.
        class: ItemType::Door,
        kind: None,
        parts: vec![],
        shape: Shape::Box {
            start,
            end,
            width,
            height: top - floor + 0.4,
            up: [0.0, 0.0, 1.0],
        },
        ..e.clone()
    };
    let mut out = vec![];
    for e in stairs {
        for s in e.bodies() {
            let z = |top: f64| (top + 0.15 + floor - 0.25) / 2.0;
            match s {
                Shape::Box {
                    start,
                    end,
                    width,
                    height,
                    ..
                } => {
                    let top = start[2] + height / 2.0;
                    let more = unit(sub(*end, *start)).map(|v| v * 0.13);
                    let (mut a, mut b) = (sub(*start, more), add(*end, more));
                    (a[2], b[2]) = (z(top), z(top));
                    out.push(room(e, a, b, width + 0.1, top));
                }
                Shape::Slab(s) if s.outline.len() == 4 => {
                    let [p, q, r] = [0, 1, 2].map(|i| s.outline[i]);
                    let side = [r[0] - q[0], r[1] - q[1]];
                    let mid = |c: [f64; 2]| [c[0] + side[0] / 2.0, c[1] + side[1] / 2.0, z(s.top)];
                    let more = unit(sub(mid(q), mid(p))).map(|v| v * 0.13);
                    let (a, b) = (sub(mid(p), more), add(mid(q), more));
                    let wide = side[0].hypot(side[1]) + 0.26;
                    out.push(room(e, a, b, wide, s.top));
                }
                _ => (),
            }
        }
    }
    out
}

/// Points as low as a railing over anything that one can stand on.
fn low_ones(free: &Free, ground: &Ground) -> Free {
    let own = |(key, list): (&TileKey, &Vec<ThinRecord>)| {
        let corner = key.corner();
        let low = |q: &&ThinRecord| {
            let p = add(corner, q.offset());
            ground.beside(p).any(|h| (0.08..1.35).contains(&h))
        };
        let mut list: Vec<ThinRecord> = list.iter().filter(low).copied().collect();
        list.shrink_to_fit();
        (*key, list)
    };
    let mut out: Free = free.par_iter().map(own).collect();
    out.retain(|_, list| !list.is_empty());
    out
}

/// Orders and names them.
fn number(elements: &mut [Element]) {
    elements.sort_by_cached_key(|e| {
        let (a, b) = e.shape.ends();
        (e.class, e.level.clone(), place_in_mm(a), place_in_mm(b))
    });
    let mut count: HashMap<ItemType, usize> = HashMap::new();
    for e in elements {
        let n = count.entry(e.class).or_default();
        *n += 1;
        e.id = format!("{}-{n:06}", e.class.id());
    }
}
