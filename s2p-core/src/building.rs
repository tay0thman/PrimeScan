//! Stage 4: finds the building itself: walls, windows, doors, columns, floors
//! and ceilings.
//!
//! Each story is looked at from above. Upright surfaces that reach from near
//! the floor to near the ceiling show as lines there. Two lines next to each
//! other are both faces of a wall, a circle is a column.

use crate::caps::{around as shape_around, common_shape, cone, matched, sharpen};
use crate::columns::{round, square, Round, Square};
use crate::elements::{Element, Fit, Level, Section, Shape, Slab, CONFIDENT};
use crate::error::Result;
use crate::faces::trace;
use crate::fit::{place_in_mm, replace, thinned, Cache, METHOD};
use crate::geom::V3;
use crate::ingest::IngestOptions;
use crate::items::{listed, tally, ItemType};
use crate::levels::LevelsFile;
use crate::manifest::{Manifest, WorkFolder};
use crate::openings::{self, Opening};
use crate::progress::Progress;
use crate::slabs::{
    cap_plate, ceilings, floors, shows_plate, whole_floors, Floor, Rooms, Sheet, THICK, UNKNOWN,
};
use crate::storey::{Heights, Storey};
use crate::walls::{build, join_faces, may_be_wall_face, Wall};
use rayon::prelude::*;
use std::collections::{HashMap, HashSet};
use std::path::Path;

/// Classes found here.
const CLASSES: [ItemType; 6] = [
    ItemType::Wall,
    ItemType::Window,
    ItemType::Door,
    ItemType::Column,
    ItemType::Floor,
    ItemType::Ceiling,
];
/// Highest story without one above it.
const MOST_HIGH: f64 = 6.0;
/// Thickness of a suspended ceiling. Its other side is not seen.
const PANEL: f64 = 0.02;
/// Highest widening at the top of a column.
const CAPITAL_HIGH: f64 = 1.5;
const UP: V3 = [0.0, 0.0, 1.0];

/// What was found.
#[derive(Clone, Debug)]
pub struct Building {
    pub elements: Vec<Element>,
    /// Pipes and ducts found earlier that turned out to be columns.
    pub columns_before: Vec<Element>,
    /// Earlier ones from elsewhere were replaced and kept in this file.
    pub kept_in: Option<&'static str>,
}

/// Whether this search looks for elements of its type.
pub(crate) fn is_built(e: &Element) -> bool {
    CLASSES.contains(&e.class)
}

/// Finds the building, writes it to `elements.json` in place of what was found
/// of it earlier, and marks its points in the tiles.
pub fn fit_building(work: &Path, options: &IngestOptions, progress: &Progress) -> Result<Building> {
    let (mut found, kept_in) = replace(
        work,
        is_built,
        options,
        progress,
        |work, manifest, others| find_building(work, manifest, others, options, progress),
        |b| (&b.elements, &b.columns_before),
    )?;
    found.kept_in = kept_in;
    Ok(found)
}

/// Searches the thinned copy, which has to exist.
pub fn find_building(
    work: &WorkFolder,
    manifest: &Manifest,
    others: &[Element],
    options: &IngestOptions,
    progress: &Progress,
) -> Result<Building> {
    let index = thinned(work, manifest, options)?;
    let levels = LevelsFile::load(&work.levels_path())?.resolved(manifest.origin_shift);
    let threads = options.thread_pool()?;
    let cache = Cache::new(work, &index, options);
    let mut elements = vec![];
    let mut columns_before: Vec<Element> = vec![];
    // Lower sides of slabs, until the floor above is known.
    let mut under = Under::default();
    for (i, level) in levels.iter().enumerate() {
        let next = levels.get(i + 1).map(|n| n.z_floor - 0.05);
        let heights = Heights {
            floor: level.z_floor,
            top: next.unwrap_or(level.z_floor + MOST_HIGH),
        };
        progress.note(format!("{}: reading walls and slabs", level.name));
        let storey = threads.install(|| Storey::read(&cache, &index, heights, progress))?;
        let around = Around {
            // Without a slab above, its thickness is not known.
            above: levels.get(i + 1).map(|n| n.z_floor),
            below: i.checked_sub(1).and_then(|i| levels[i].z_ceiling),
            others: others
                .iter()
                .filter(|e| e.level == level.id)
                .cloned()
                .collect(),
        };
        progress.note(format!(
            "{}: tracing walls, openings, columns and ceilings",
            level.name
        ));
        let find = || story(&cache, storey, heights, level, &around, &mut under.sheets);
        let story = threads.install(find)?;
        let found = listed(&tally(story.elements.iter().map(|e| e.class)));
        if !found.is_empty() {
            progress.note(format!("{}: {found}", level.name));
        }
        elements.extend(story.elements);
        columns_before.extend(story.columns_before);
        elements.extend(under.rest());
        under = Under {
            level: Some(level.clone()),
            above: around.above,
            sheets: story.exposed,
        };
    }
    elements.extend(under.rest());
    // One that goes through two stories is there twice.
    let mut seen = HashSet::new();
    columns_before.retain(|e| seen.insert(e.id.clone()));
    number(&mut elements);
    Ok(Building {
        elements,
        columns_before,
        kept_in: None,
    })
}

/// Lower sides of the slab over a story.
#[derive(Default)]
struct Under {
    level: Option<Level>,
    above: Option<f64>,
    sheets: Vec<Sheet>,
}

impl Under {
    /// What is left are ceilings without a floor above.
    fn rest(&self) -> Vec<Element> {
        let Some(level) = &self.level else {
            return vec![];
        };
        let free = self.sheets.iter().filter(|s| !s.cap);
        free.map(|s| ceiling(s, level, self.above)).collect()
    }
}

/// What was found in a story.
struct Story {
    elements: Vec<Element>,
    columns_before: Vec<Element>,
    /// Lower sides of the slab above.
    exposed: Vec<Sheet>,
}

/// What a story has to know of the rest of the building.
struct Around {
    /// Floor of the next level.
    above: Option<f64>,
    /// Ceiling of the level below.
    below: Option<f64>,
    others: Vec<Element>,
}

fn story(
    cache: &Cache,
    mut storey: Storey,
    heights: Heights,
    level: &Level,
    around: &Around,
    under: &mut Vec<Sheet>,
) -> Result<Story> {
    let mut columns = round(&mut storey, heights);
    // From floor to ceiling, an unsure duct is more likely a column.
    let at = |c: &Round| {
        around
            .others
            .iter()
            .filter(|e| is_pipe_at(e, c.at))
            .collect()
    };
    columns.retain(|c| {
        let known: Vec<&Element> = at(c);
        known.iter().all(|e| may_be_column(e))
    });
    let unsure: Vec<Vec<&Element>> = columns.iter().map(at).collect();
    let mut faces = trace(&storey);
    // Before faces are joined, or the fronts of piers in a row become a wall.
    let mut piers = square(&mut faces, &storey, heights);
    let mut faces = join_faces(faces);
    piers.extend(square(&mut faces, &storey, heights));
    faces.retain(may_be_wall_face);
    let walls = build(&faces, &storey, heights);
    let holes: Vec<Vec<Opening>> = walls
        .par_iter()
        .map(|w| openings::find(cache, &storey, heights, w))
        .collect::<Result<_>>()?;
    let mut out: Vec<Element> = vec![];
    for (i, (w, holes)) in walls.iter().zip(&holes).enumerate() {
        // Until all walls are known and have their final id.
        let id = format!("{} {i}", level.id);
        out.extend(holes.iter().map(|o| Element {
            host: Some(id.clone()),
            ..opening(o, w, level)
        }));
        out.push(Element {
            id,
            ..wall(w, level)
        });
    }
    let open = level.z_ceiling.is_none();
    let rooms = Rooms::within(&walls);
    let floors = floors(&storey, &walls, &rooms, heights, open);
    let floors = whole_floors(floors, under, around.below, &walls);
    out.extend(floors.iter().map(|f| floor(f, level)));
    let mut centers: Vec<[f64; 2]> = columns.iter().map(|c| c.at).collect();
    centers.extend(piers.iter().map(Square::center));
    let tops: Vec<f64> = (columns.iter().map(|c| c.top))
        .chain(piers.iter().map(|c| c.top))
        .collect();
    let mut ceilings = ceilings(&storey, &walls, &rooms, heights, &around.others, &centers);
    let place = Place {
        cache,
        storey: &storey,
        heights,
        level,
        walls: &walls,
    };
    let caps = place.caps(&centers, &tops)?;
    let covered: HashSet<[i32; 2]> = caps
        .iter()
        .flatten()
        .flat_map(|c| &c.cells)
        .copied()
        .collect();
    for s in ceilings.iter_mut().filter(|s| s.panel) {
        let own = s.cells.cells().filter(|c| covered.contains(c)).count();
        s.cap = 2 * own > s.cells.count();
    }
    let (round_caps, square_caps) = caps.split_at(columns.len());
    let round: Vec<Element> = columns
        .par_iter()
        .zip(round_caps)
        .map(|(c, cap)| place.round_column(c, cap.as_ref()))
        .collect::<Result<_>>()?;
    out.extend(round.into_iter().zip(&unsure).map(|(e, before)| Element {
        class_confidence: (!before.is_empty()).then_some(0.65),
        ..e
    }));
    let square = piers.iter().zip(square_caps);
    out.extend(square.map(|(c, cap)| place.square_column(c, cap.as_ref())));
    let (exposed, hung): (Vec<Sheet>, Vec<Sheet>) = ceilings
        .into_iter()
        .partition(|s| s.cap || is_exposed(s, level, around.above));
    out.extend(hung.iter().map(|s| ceiling(s, level, around.above)));
    Ok(Story {
        elements: out,
        columns_before: unsure.into_iter().flatten().cloned().collect(),
        exposed,
    })
}

/// Whether a known pipe or bollard stands at a place.
fn is_pipe_at(e: &Element, p: [f64; 2]) -> bool {
    let Shape::Cylinder { start, end, radius } = e.shape else {
        return false;
    };
    let long = (end[2] - start[2]).abs();
    let flat = (end[0] - start[0]).hypot(end[1] - start[1]);
    let mid = [0, 1].map(|i| (start[i] + end[i]) / 2.0 - p[i]);
    long > 5.0 * flat && mid[0].hypot(mid[1]) < radius.max(0.05)
}

fn may_be_column(e: &Element) -> bool {
    [ItemType::Pipe, ItemType::Duct].contains(&e.class)
        && e.class_confidence.is_some_and(|c| c < CONFIDENT)
}

/// Ids by class, in an order that does not depend on how they were found.
fn number(elements: &mut [Element]) {
    elements.sort_by_cached_key(|e| {
        let (a, b) = e.shape.ends();
        (e.class, e.level.clone(), place_in_mm(a), place_in_mm(b))
    });
    let mut last = (ItemType::Unclassified, 0);
    let mut names: HashMap<String, String> = HashMap::new();
    for e in elements.iter_mut() {
        last = if e.class == last.0 {
            (last.0, last.1 + 1)
        } else {
            (e.class, 1)
        };
        let id = format!("{}-{:06}", e.class.id(), last.1);
        names.insert(std::mem::replace(&mut e.id, id.clone()), id);
    }
    for host in elements.iter_mut().filter_map(|e| e.host.as_mut()) {
        if let Some(id) = names.get(host) {
            host.clone_from(id);
        }
    }
}

fn element(class: ItemType, level: &Level, shape: Shape, fit: Fit) -> Element {
    Element {
        detail: None,
        id: String::new(),
        class,
        class_confidence: None,
        level: level.id.clone(),
        host: None,
        kind: None,
        connects: vec![],
        parts: vec![],
        shape,
        size: None,
        observed_faces: None,
        fit: Some(fit),
        unseen: vec![],
        review: None,
        method: METHOD.into(),
    }
}

fn wall(w: &Wall, level: &Level) -> Element {
    let mid = (w.bottom + w.top) / 2.0;
    let hidden: f64 = w.hidden.iter().map(|h| h[1] - h[0]).sum();
    let both = w.seen == [true; 2];
    let long = w.long();
    let confidence = (if both { 0.95 } else { 0.75 })
        * (1.0 - 0.5 * hidden / long)
        * if long < 1.0 { 0.8 } else { 1.0 };
    let shape = Shape::Box {
        start: [w.start[0], w.start[1], mid],
        end: [w.end[0], w.end[1], mid],
        width: w.thick,
        height: w.top - w.bottom,
        up: UP,
    };
    let fit = Fit {
        rms: w.rms,
        inliers: w.cells as u64,
        arc_deg: None,
        confidence,
    };
    let names = ["left", "right"].into_iter().zip(w.seen);
    Element {
        observed_faces: Some(names.filter(|n| n.1).map(|n| n.0.into()).collect()),
        unseen: w.hidden.clone(),
        ..element(ItemType::Wall, level, shape, fit)
    }
}

fn opening(o: &Opening, w: &Wall, level: &Level) -> Element {
    let mid = w.bottom + (o.sill + o.head) / 2.0;
    let at = |t: f64| {
        let p = w.point(t);
        [p[0], p[1], mid]
    };
    let shape = Shape::Box {
        start: at(o.from),
        end: at(o.to),
        width: w.thick,
        height: o.head - o.sill,
        up: UP,
    };
    let fit = Fit {
        rms: 0.0,
        inliers: 0,
        arc_deg: None,
        confidence: o.edge,
    };
    let wide = o.class == ItemType::Door && o.to - o.from > openings::WIDE_DOOR;
    Element {
        kind: wide.then(|| "wide opening".into()),
        ..element(o.class, level, shape, fit)
    }
}

fn floor(f: &Floor, level: &Level) -> Element {
    let seen = [("top", true), ("bottom", f.below)];
    let fit = Fit {
        rms: f.rms,
        inliers: f.points,
        arc_deg: None,
        confidence: sheet_confidence(f.seen, f.slab.area()),
    };
    Element {
        observed_faces: Some(seen.iter().filter(|s| s.1).map(|s| s.0.into()).collect()),
        parts: f.parts.iter().cloned().map(Shape::Slab).collect(),
        ..element(ItemType::Floor, level, Shape::Slab(f.slab.clone()), fit)
    }
}

/// Whether it is the slab itself and not a ceiling that hangs below it.
fn is_exposed(s: &Sheet, level: &Level, above: Option<f64>) -> bool {
    /// Without a floor above, rooms this high mostly show the slab.
    const HIGH: f64 = 3.05;
    /// With the thickening around columns.
    const DEEPEST: f64 = 0.9;
    match above.map(|z| z - s.z) {
        Some(t) => THICK.contains(&t) || s.panel && t < DEEPEST,
        None => s.z - level.z_floor > HIGH,
    }
}

fn ceiling(s: &Sheet, level: &Level, above: Option<f64>) -> Element {
    let exposed = is_exposed(s, level, above);
    let thickness = match above.map(|z| z - s.z) {
        _ if !exposed => PANEL,
        Some(t) => t,
        None => UNKNOWN,
    };
    let kind = match exposed {
        true if s.panel => "drop panel",
        true => "exposed",
        false => "suspended",
    };
    Element {
        kind: Some(kind.into()),
        observed_faces: Some(vec!["bottom".into()]),
        ..element(
            ItemType::Ceiling,
            level,
            Shape::Slab(s.slab(thickness, true)),
            sheet_fit(s),
        )
    }
}

fn sheet_confidence(seen: f64, area: f64) -> f64 {
    (0.55 + 0.45 * seen).min(0.98) * if area < 4.0 { 0.85 } else { 1.0 }
}

fn sheet_fit(s: &Sheet) -> Fit {
    Fit {
        rms: s.rms,
        inliers: s.points,
        arc_deg: None,
        confidence: sheet_confidence(s.seen, s.area()),
    }
}

/// The plate at the top of a column.
struct Cap {
    plate: Slab,
    cells: HashSet<[i32; 2]>,
    /// The scan shows most of it, but the outline is that of the others.
    completed: bool,
}

/// A story while its columns are put together.
struct Place<'a> {
    cache: &'a Cache<'a>,
    storey: &'a Storey,
    heights: Heights,
    level: &'a Level,
    walls: &'a [Wall],
}

impl Cap {
    fn low(&self) -> f64 {
        self.plate.top - self.plate.thickness
    }
}

impl Place<'_> {
    /// The plates between the columns and the slab above. Where pipes hide the
    /// edges of one, it gets the outline that the others have.
    fn caps(&self, centers: &[[f64; 2]], tops: &[f64]) -> Result<Vec<Option<Cap>>> {
        let mut caps: Vec<Option<Cap>> = (centers.par_iter().zip(tops))
            .map(|(c, top)| self.cap(*c, *top))
            .collect::<Result<_>>()?;
        let known = caps.iter().zip(centers);
        let known: Vec<([f64; 2], &Slab)> = known
            .filter_map(|(c, at)| Some((*at, &c.as_ref()?.plate)))
            .collect();
        let Some(shape) = common_shape(&known) else {
            return Ok(caps);
        };
        let same = |at: [f64; 2], s: &Slab| matched(&shape, &shape_around(at, s)).is_some();
        let typical = |of: &dyn Fn(&Slab) -> f64| {
            let alike = known.iter().filter(|(at, s)| same(*at, s));
            let mut all: Vec<f64> = alike.map(|(_, s)| of(s)).collect();
            all.sort_unstable_by(f64::total_cmp);
            all.get(all.len() / 2).copied().unwrap_or(0.0)
        };
        let deep = typical(&|s| s.thickness);
        let low = typical(&|s| s.top - s.thickness);
        for ((cap, at), top) in caps.iter_mut().zip(centers).zip(tops) {
            if cap.as_ref().is_some_and(|c| same(*at, &c.plate)) {
                continue;
            }
            let z = self.over(*at, 1.3, *top);
            if (z - low).abs() > 0.05 {
                continue;
            }
            let slab = self.slab_above(*at, z).unwrap_or(z + deep);
            let outline: Vec<[f64; 2]> =
                shape.iter().map(|p| [p[0] + at[0], p[1] + at[1]]).collect();
            let Some(cells) = shows_plate(self.storey, &outline, *at, z, slab + 0.05) else {
                continue;
            };
            *cap = Some(Cap {
                plate: Slab {
                    outline,
                    holes: vec![],
                    top: slab,
                    thickness: slab - z,
                    relief: None,
                    under: None,
                },
                cells,
                completed: true,
            });
        }
        Ok(caps)
    }

    /// Height of the slab next to a plate, which is a little higher.
    fn slab_above(&self, at: [f64; 2], z: f64) -> Option<f64> {
        const DEEP: std::ops::Range<f64> = 0.04..0.5;
        let window = [z + DEEP.start, z + DEEP.end];
        self.storey.typical_above(at, 2.6, window)
    }

    /// Height of what a column carries. It may go through a hung ceiling.
    fn over(&self, at: [f64; 2], around: f64, top: f64) -> f64 {
        let z = self.storey.ceiling(at, around, self.heights);
        if z > top - 0.1 {
            return z;
        }
        let window = [top + 0.02, top + CAPITAL_HIGH];
        self.storey.typical_above(at, around, window).unwrap_or(z)
    }

    fn cap(&self, at: [f64; 2], top: f64) -> Result<Option<Cap>> {
        let z = self.over(at, 1.3, top);
        let Some(slab) = self.slab_above(at, z) else {
            return Ok(None);
        };
        let Some((outline, cells)) = cap_plate(self.storey, at, z, self.walls) else {
            return Ok(None);
        };
        let mut plate = Slab {
            outline,
            holes: vec![],
            top: slab,
            thickness: slab - z,
            relief: None,
            under: None,
        };
        sharpen(self.cache, &mut plate)?;
        Ok(Some(Cap {
            plate,
            cells,
            completed: false,
        }))
    }

    /// The height of a plate that is not seen as a whole, along its column.
    fn inferred(&self, cap: Option<&Cap>) -> Vec<[f64; 2]> {
        let some = cap.filter(|c| c.completed);
        let floor = self.heights.floor;
        some.map(|c| [c.low() - floor, c.plate.top - floor])
            .into_iter()
            .collect()
    }

    fn round_column(&self, c: &Round, cap: Option<&Cap>) -> Result<Element> {
        let [x, y] = c.at;
        let floor = self.heights.floor;
        // A cone hides where the shaft meets the slab.
        let slab = self.over(c.at, 1.8, c.top);
        let end = cap.map_or(slab, Cap::low);
        let wider = (0.0..CAPITAL_HIGH).contains(&(end - c.top)) && end < self.heights.top;
        let top = if wider { end } else { c.top };
        let cone = if wider && end - c.top > 0.05 {
            cone(self.cache, c.at, c.radius, c.top - 0.3, end)?
        } else {
            None
        };
        let mut parts = vec![];
        if let Some(k) = cone {
            parts.push(Shape::Taper {
                start: [x, y, k.base],
                end: [x, y, end],
                axis: UP,
                from: Section::Round { radius: c.radius },
                to: Section::Round { radius: k.radius },
            });
        }
        let cap = cap.filter(|_| wider);
        parts.extend(cap.map(|c| Shape::Slab(c.plate.clone())));
        let shape = Shape::Cylinder {
            start: [x, y, floor],
            end: [x, y, cone.map_or(top, |k| k.base)],
            radius: c.radius,
        };
        let fit = Fit {
            rms: c.rms,
            inliers: c.cells as u64 + cone.map_or(0, |k| k.points),
            arc_deg: Some(c.arc),
            confidence: (0.5 + c.arc / 360.0).min(0.98),
        };
        let hidden = wider && cone.is_none() && end - c.top > 0.15;
        let kind = if cone.is_some() || hidden {
            Some("capital")
        } else {
            (!parts.is_empty()).then_some("drop panel")
        };
        Ok(Element {
            kind: kind.map(Into::into),
            parts,
            unseen: if hidden {
                vec![[c.top - floor, end - floor]]
            } else {
                self.inferred(cap)
            },
            ..element(ItemType::Column, self.level, shape, fit)
        })
    }

    fn square_column(&self, c: &Square, cap: Option<&Cap>) -> Element {
        let [x, y] = c.center();
        let end = cap.map(Cap::low);
        let end = end.filter(|z| (-0.1..CAPITAL_HIGH).contains(&(z - c.top)));
        let shape = Shape::Box {
            start: [x, y, self.heights.floor],
            end: [x, y, end.unwrap_or(c.top)],
            // `up` points to the front, so the height is the depth.
            width: c.width,
            height: c.depth,
            up: [-c.inward[0], -c.inward[1], 0.0],
        };
        let fit = Fit {
            rms: c.rms,
            inliers: 0,
            arc_deg: None,
            confidence: if c.free { 0.95 } else { 0.8 },
        };
        let cap = cap.filter(|_| end.is_some());
        let kind = match cap {
            Some(_) => Some("drop panel"),
            None => (!c.free).then_some("pier"),
        };
        Element {
            kind: kind.map(Into::into),
            parts: cap
                .map(|c| Shape::Slab(c.plate.clone()))
                .into_iter()
                .collect(),
            unseen: self.inferred(cap),
            ..element(ItemType::Column, self.level, shape, fit)
        }
    }
}
