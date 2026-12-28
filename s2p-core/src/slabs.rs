//! Finds floors and ceilings: large level surfaces that connect.

use crate::elements::{Element, Relief, Shape, Slab};
use crate::geom::{cross, unit, V3};
use crate::outline::{outlines, Along, Area};
use crate::storey::{plate_at, Heights, Plate, Storey, PLATE};
use crate::walls::Wall;
use rayon::prelude::*;
use std::collections::{HashMap, HashSet};

/// Largest step between neighboring cells of one surface.
const STEP: f32 = 0.018;
/// Pieces this close in height belong together.
const SAME: f64 = 0.03;
/// Distance between heights in the relief.
const RELIEF: f64 = 1.0;
/// A floor can be this far from the height of its level.
const NEAR_FLOOR: f64 = 0.3;
/// Ceilings are higher than this above the floor.
const ROOM: f64 = 2.0;

/// A floor or a ceiling. `z` is the height of the side that is seen.
#[derive(Clone, Debug)]
pub(crate) struct Sheet {
    pub outline: Vec<[f64; 2]>,
    pub holes: Vec<Vec<[f64; 2]>>,
    pub z: f64,
    pub relief: Relief,
    pub rms: f64,
    pub points: u64,
    /// Share of its area that is seen.
    pub seen: f64,
    /// Thicker part of a slab around a column.
    pub panel: bool,
    /// Whether a column has it as its cap.
    pub cap: bool,
    /// Its cells, and those of them that are seen.
    pub cells: Area,
    pub plates: Patch,
}

impl Sheet {
    pub fn area(&self) -> f64 {
        crate::elements::area(&self.outline)
    }
}

/// Cells of one surface with their heights.
pub(crate) type Patch = Vec<([i32; 2], Plate)>;

/// Connected level surfaces between two heights.
fn patches(
    storey: &Storey,
    low: f64,
    high: f64,
    skip: &dyn Fn([i32; 2], f64) -> bool,
) -> Vec<Patch> {
    let mut nodes: HashMap<[i32; 2], Vec<(Plate, bool)>> = HashMap::new();
    for (c, list) in &storey.plates {
        let own = list.iter().filter(|p| {
            let z = f64::from(p.z);
            (low..high).contains(&z) && !skip(*c, z)
        });
        let own: Vec<(Plate, bool)> = own.map(|p| (*p, false)).collect();
        if !own.is_empty() {
            nodes.insert(*c, own);
        }
    }
    let mut starts: Vec<[i32; 2]> = nodes.keys().copied().collect();
    starts.sort_unstable();
    let mut out = vec![];
    for start in starts {
        let count = nodes.get(&start).map_or(0, Vec::len);
        for k in 0..count {
            let Some(first) = nodes.get_mut(&start).and_then(|l| l.get_mut(k)) else {
                continue;
            };
            if first.1 {
                continue;
            }
            first.1 = true;
            let mut patch = vec![(start, first.0)];
            let mut i = 0;
            while let Some(&(c, p)) = patch.get(i) {
                i += 1;
                for d in [[1, 0], [0, 1], [-1, 0], [0, -1]] {
                    let n = [c[0] + d[0], c[1] + d[1]];
                    let near = nodes.get_mut(&n).and_then(|l| {
                        let close = l.iter_mut().filter(|q| !q.1 && (q.0.z - p.z).abs() < STEP);
                        close.min_by(|a, b| (a.0.z - p.z).abs().total_cmp(&(b.0.z - p.z).abs()))
                    });
                    if let Some(q) = near {
                        q.1 = true;
                        patch.push((n, q.0));
                    }
                }
            }
            out.push(patch);
        }
    }
    // Largest first.
    out.sort_by_key(|p| (std::cmp::Reverse(p.len()), p[0].0));
    out
}

fn typical(patch: &Patch) -> f64 {
    let mut z: Vec<f32> = patch.iter().map(|p| p.1.z).collect();
    let mid = z.len() / 2;
    z.select_nth_unstable_by(mid, f32::total_cmp);
    f64::from(z[mid])
}

/// Puts patches of the same height together, largest first.
fn layers(patches: Vec<Patch>, least: usize) -> Vec<Patch> {
    let mut out: Vec<(f64, Patch)> = vec![];
    for p in patches.into_iter().filter(|p| p.len() >= least) {
        let z = typical(&p);
        match out.iter_mut().find(|l| (l.0 - z).abs() < SAME) {
            Some(l) => l.1.extend(p),
            None => out.push((z, p)),
        }
    }
    out.into_iter().map(|l| l.1).collect()
}

/// Rooms: what walls enclose on all sides.
pub(crate) struct Rooms {
    grid: Area,
    /// Room of each cell. 0 is a wall or not inside of anything.
    of: Vec<u32>,
    cells: Vec<Vec<usize>>,
}

impl Rooms {
    pub fn within(walls: &[Wall]) -> Self {
        let lines: Vec<[i32; 2]> = center_lines(walls).into_iter().collect();
        let Some(mut grid) = Area::around(lines.iter().copied(), 1) else {
            return Self {
                grid: Area {
                    low: [0; 2],
                    size: [0; 2],
                    on: vec![],
                },
                of: vec![],
                cells: vec![],
            };
        };
        for c in lines {
            grid.set(c);
        }
        let mut of = vec![0; grid.on.len()];
        let mut cells = vec![];
        for part in grid.parts(false) {
            // The first cell is in the margin, which is outside.
            if part.contains(&0) {
                continue;
            }
            for i in &part {
                of[*i] = cells.len() as u32 + 1;
            }
            cells.push(part);
        }
        Self { grid, of, cells }
    }

    /// Adds the rest of each room that an area covers most of, except where
    /// something else is known to be.
    fn complete(&self, area: &mut Area, other: impl Fn([i32; 2]) -> bool) {
        let mut covered = vec![0usize; self.cells.len()];
        for c in area.cells() {
            let room = self.grid.index(c).map_or(0, |i| self.of[i]);
            if room > 0 {
                covered[room as usize - 1] += 1;
            }
        }
        let own = covered.iter().zip(&self.cells);
        let own = own.filter(|(n, cells)| 2 * **n >= cells.len());
        let new: Vec<[i32; 2]> = own
            .flat_map(|(_, cells)| cells.iter().map(|i| self.grid.cell(*i)))
            .filter(|c| !other(*c))
            .collect();
        area.enlarge(new.iter().copied(), MARGIN);
        new.into_iter().for_each(|c| area.set(c));
    }
}

fn center_lines(walls: &[Wall]) -> HashSet<[i32; 2]> {
    let lines = walls.iter().flat_map(|w| {
        let line = Wall {
            thick: 0.0,
            ..w.clone()
        };
        cells_of(&line, 0.0)
    });
    lines.collect()
}

/// How areas are cleaned up, in cells.
struct Rules {
    /// Gaps up to twice this are closed.
    close: usize,
    fill: usize,
    least: usize,
}

/// Empty cells around an area, so that it can grow.
const MARGIN: i32 = 8;

/// Connected areas of a layer, with small gaps and holes filled. Each has only
/// as much space around it as it needs.
fn areas(layer: &Patch, walls: &HashSet<[i32; 2]>, rules: &Rules) -> Vec<Area> {
    let more = MARGIN.max(rules.close as i32 + 2);
    let cells = layer.iter().map(|p| p.0);
    let Some(empty) = Area::around(cells, more) else {
        return vec![];
    };
    let mut barrier = empty.clone();
    let mut area = empty.clone();
    for c in walls {
        barrier.set(*c);
    }
    for (c, _) in layer {
        area.set(*c);
    }
    for (a, b) in area.on.iter_mut().zip(&barrier.on) {
        *a &= !b;
    }
    let grown = area.grown(rules.close, &barrier);
    let mut closed = grown.shrunk(rules.close, &barrier);
    for (a, b) in closed.on.iter_mut().zip(&area.on) {
        *a |= b;
    }
    let mut out = vec![];
    for part in closed.parts(true) {
        if part.len() < rules.least {
            continue;
        }
        let cells = || part.iter().map(|i| empty.cell(*i));
        if let Some(mut own) = Area::around(cells(), MARGIN) {
            cells().for_each(|c| own.set(c));
            own.fill(rules.fill);
            out.push(own);
        }
    }
    out
}

fn sheet(
    area: &Area,
    layer: &HashMap<[i32; 2], Plate>,
    walls: &[Wall],
    along: Along,
) -> Option<Sheet> {
    let own: Patch = area
        .cells()
        .filter_map(|c| Some((c, *layer.get(&c)?)))
        .collect();
    if own.is_empty() {
        return None;
    }
    let z = typical(&own);
    let (outline, holes) = outlines(area, PLATE, walls, along)?;
    let relief = relief(&outline, &own, z);
    let mid = |c: [i32; 2]| c.map(|v| (f64::from(v) + 0.5) * PLATE);
    let off = own.iter().map(|(c, p)| {
        let flat = z + relief.at(mid(*c)).unwrap_or(0.0);
        (f64::from(p.z) - flat).powi(2)
    });
    Some(Sheet {
        outline,
        holes,
        z,
        rms: (off.sum::<f64>() / own.len() as f64).sqrt(),
        points: own.iter().map(|p| u64::from(p.1.points)).sum(),
        seen: own.len() as f64 / area.count().max(1) as f64,
        relief,
        panel: false,
        cap: false,
        cells: area.clone(),
        plates: own,
    })
}

fn relief(outline: &[[f64; 2]], own: &Patch, z: f64) -> Relief {
    let edge = |i: usize, sign: f64| {
        let far = outline.iter().map(|p| p[i] * sign);
        far.fold(f64::NEG_INFINITY, f64::max) * sign
    };
    let low = [0, 1].map(|i| (edge(i, -1.0) / RELIEF).floor() * RELIEF);
    let size = [0, 1].map(|i| ((edge(i, 1.0) - low[i]) / RELIEF).ceil() as usize + 1);
    let mut near: Vec<Vec<f32>> = vec![vec![]; size[0] * size[1]];
    for (c, p) in own {
        let at = [0, 1].map(|i| {
            let v = ((f64::from(c[i]) + 0.5) * PLATE - low[i]) / RELIEF;
            (v.round().max(0.0) as usize).min(size[i] - 1)
        });
        near[at[1] * size[0] + at[0]].push(p.z);
    }
    let mm = near.into_iter().map(|mut l| {
        l.sort_unstable_by(f32::total_cmp);
        let mid = l.get(l.len() / 2)?;
        Some(((f64::from(*mid) - z) * 1000.0).round() as i16)
    });
    Relief {
        origin: low,
        step: RELIEF,
        columns: size[0],
        mm: mm.collect(),
    }
}

/// Finds the floors of a story. `open` is for a roof, which has nothing above.
pub(crate) fn floors(
    storey: &Storey,
    walls: &[Wall],
    rooms: &Rooms,
    h: Heights,
    open: bool,
) -> Vec<Sheet> {
    let rules = Rules {
        close: 6,
        fill: 600,
        least: 300,
    };
    let (low, high) = (h.floor - NEAR_FLOOR, h.floor + NEAR_FLOOR);
    let found = patches(storey, low, high, &|_, _| false);
    // Each place once, or the floor under furniture and its feet would be two.
    let mut out: Vec<Sheet> = vec![];
    let mut taken: HashSet<[i32; 2]> = HashSet::new();
    let under_walls: Vec<[i32; 2]> = walls.iter().flat_map(|w| cells_of(w, 0.0)).collect();
    for layer in layers(found, 40) {
        let by_cell: HashMap<[i32; 2], Plate> = layer.iter().copied().collect();
        for mut area in areas(&layer, &HashSet::new(), &rules) {
            rooms.complete(&mut area, |c| taken.contains(&c));
            // It goes on under the walls next to it.
            let next = area.grown(4, &area.empty());
            for c in under_walls.iter().filter(|c| next.has(**c)) {
                area.set(*c);
            }
            area.fill(rules.fill);
            let cells: Vec<[i32; 2]> = area.cells().collect();
            let known = cells.iter().filter(|c| taken.contains(*c)).count();
            // Outside there is ground, but no ceiling above it.
            let roofed = cells.iter().filter(|c| {
                let plates = storey.plates.get(*c);
                plates.is_some_and(|l| l.iter().any(|p| f64::from(p.z) > h.floor + ROOM))
            });
            if 2 * known > cells.len() || (!open && 5 * roofed.count() < cells.len()) {
                continue;
            }
            taken.extend(cells);
            out.extend(sheet(&area, &by_cell, walls, Along::Center));
        }
    }
    out
}

/// Corners around something, in the plan.
type Outline = Vec<[f64; 2]>;

/// The plate around the top of a column, by the height of its lower side:
/// its outline and its cells.
pub(crate) fn cap_plate(
    storey: &Storey,
    at: [f64; 2],
    z: f64,
    walls: &[Wall],
) -> Option<(Outline, HashSet<[i32; 2]>)> {
    /// Half the size of the window around the column, in cells.
    const REACH: i32 = 24;
    const SIZE: std::ops::Range<usize> = 150..1600;
    let [x, y] = plate_at(at);
    let window = [[x - REACH, y - REACH], [x + REACH, y + REACH]];
    let mut area = Area::around(window.into_iter(), 4)?;
    let mut seen = 0;
    for c in (x - REACH..=x + REACH).flat_map(|i| (y - REACH..=y + REACH).map(move |j| [i, j])) {
        let plates = storey.plates.get(&c);
        if plates.is_some_and(|l| l.iter().any(|p| (f64::from(p.z) - z).abs() < 0.018)) {
            area.set(c);
            seen += 1;
        }
    }
    let empty = area.empty();
    let mut area = area.grown(3, &empty).shrunk(3, &empty);
    let middle = area.index([x, y])?;
    area.fill_if(|part| part.len() < 150 || part.len() < 700 && part.contains(&middle));
    // Without pipes and the like that are as high by chance.
    let core = area.shrunk(3, &empty).grown(3, &empty);
    let part = core.parts(true).into_iter().find(|p| p.contains(&middle))?;
    let mut own = empty.clone();
    for i in part {
        own.on[i] = true;
    }
    let edge = |c: [i32; 2]| (c[0] - x).abs() >= REACH || (c[1] - y).abs() >= REACH;
    let cells: HashSet<[i32; 2]> = own.cells().collect();
    let ends = cells.iter().filter(|c| edge(**c)).count();
    if !SIZE.contains(&cells.len()) || ends > 3 || 3 * seen < cells.len() {
        return None;
    }
    let (outline, _) = outlines(&own, PLATE, walls, Along::Face)?;
    Some((outline, cells))
}

/// Cells inside an outline, and whether enough of them in each quarter are at
/// a height, and hardly any higher up to `most`.
pub(crate) fn shows_plate(
    storey: &Storey,
    outline: &[[f64; 2]],
    at: [f64; 2],
    z: f64,
    most: f64,
) -> Option<HashSet<[i32; 2]>> {
    let slab = Slab {
        outline: outline.to_vec(),
        holes: vec![],
        top: 0.0,
        thickness: 1.0,
        relief: None,
        under: None,
    };
    let (lo, hi) = slab.bounds();
    let (lo, hi) = (plate_at(lo), plate_at(hi));
    let mut cells = HashSet::new();
    let (mut own, mut other) = ([(0usize, 0usize); 4], 0);
    for c in (lo[0]..=hi[0]).flat_map(|x| (lo[1]..=hi[1]).map(move |y| [x, y])) {
        let p = c.map(|v| (f64::from(v) + 0.5) * PLATE);
        if !slab.covers(p) {
            continue;
        }
        cells.insert(c);
        let d = [p[0] - at[0], p[1] - at[1]];
        if d[0].hypot(d[1]) < 1.0 {
            // The cone may be there.
            continue;
        }
        let quarter = usize::from(d[0] > 0.0) + 2 * usize::from(d[1] > 0.0);
        let plates = storey.plates.get(&c).map_or(&[][..], |l| l.as_slice());
        let seen = |low: f64, high: f64| {
            let mut z = plates.iter().map(|p| f64::from(p.z));
            z.any(|z| (low..high).contains(&z))
        };
        let here = seen(z - 0.02, z + 0.02);
        own[quarter].0 += usize::from(here);
        own[quarter].1 += 1;
        other += usize::from(!here && seen(z + 0.04, most));
    }
    let share = |(n, all): &(usize, usize)| *n as f64 / (*all).max(1) as f64;
    let enough = own.iter().all(|q| share(q) > 0.25);
    let all = own.iter().map(|q| q.1).sum::<usize>();
    (enough && 12 * other < all).then_some(cells)
}

/// A whole floor: one body, also where parts of it are higher or lower.
#[derive(Clone, Debug)]
pub(crate) struct Floor {
    pub slab: Slab,
    pub parts: Vec<Slab>,
    /// Whether the lower side is seen.
    pub below: bool,
    pub rms: f64,
    pub points: u64,
    /// Share of its area that is seen from above or below.
    pub seen: f64,
}

/// Thickness of floors between two stories.
pub(crate) const THICK: std::ops::Range<f64> = 0.08..0.6;
/// Used if the other side is not seen.
pub(crate) const UNKNOWN: f64 = 0.2;

/// Joins what is seen of a floor from above with what the story below shows of
/// its lower side. `under` keeps what does not belong to it. `below` is the
/// typical height of the lower side, if that is known.
pub(crate) fn whole_floors(
    tops: Vec<Sheet>,
    under: &mut Vec<Sheet>,
    below: Option<f64>,
    walls: &[Wall],
) -> Vec<Floor> {
    /// Walls below leave gaps up to twice this, in cells.
    const CLOSE: usize = 4;
    const FILL: usize = 600;
    /// Parts at another height reach this far under the rest.
    const LAP: usize = 3;
    let Some(z) = tops
        .iter()
        .max_by_key(|s| s.plates.len())
        .map(|s| typical(&s.plates))
    else {
        return vec![];
    };
    let (flat, steps): (Vec<Sheet>, Vec<Sheet>) =
        tops.into_iter().partition(|s| (s.z - z).abs() < SAME);
    let fits = |s: &Sheet| THICK.contains(&(z - s.z)) || s.panel && z - s.z < 0.9 && s.z < z;
    let all = flat.iter().chain(&steps).chain(under.iter());
    let cells = all.flat_map(|s| s.cells.cells()).collect::<Vec<_>>();
    let Some(empty) = Area::around(cells.into_iter(), CLOSE as i32 + LAP as i32 + 2) else {
        return vec![];
    };
    let painted = |list: &mut dyn Iterator<Item = &Sheet>| {
        let mut a = empty.empty();
        for c in list.flat_map(|s| s.cells.cells()) {
            a.set(c);
        }
        a
    };
    let sunk = painted(&mut steps.iter().filter(|s| s.z < z));
    let without = |mut a: Area, b: &Area| {
        for (x, y) in a.on.iter_mut().zip(&b.on) {
            *x &= !y;
        }
        a
    };
    let raised = steps.iter().filter(|s| s.z > z);
    let body = painted(
        &mut flat
            .iter()
            .chain(raised)
            .chain(under.iter().filter(|s| fits(s))),
    );
    let body = without(body, &sunk);
    let mut joined = body.grown(CLOSE, &sunk).shrunk(CLOSE, &sunk);
    for (a, b) in joined.on.iter_mut().zip(&body.on) {
        *a |= b;
    }
    joined.fill(FILL);
    let joined = without(joined, &sunk);
    let by_cell = |list: &mut dyn Iterator<Item = &Sheet>| -> HashMap<[i32; 2], Plate> {
        list.flat_map(|s| s.plates.iter().copied()).collect()
    };
    let upper = by_cell(&mut flat.iter());
    let lower = by_cell(&mut under.iter().filter(|s| fits(s) && !s.panel));
    let mut out = vec![];
    let mut used = vec![false; steps.len()];
    for part in joined.parts(true) {
        let mut area = empty.empty();
        for i in part {
            area.on[i] = true;
        }
        let Some(top) = sheet(&area, &upper, walls, Along::Center) else {
            // Only seen from below: maybe a roof or a balcony.
            continue;
        };
        if top.plates.len() < 100 {
            continue;
        }
        let bottom: Patch = area
            .cells()
            .filter_map(|c| Some((c, *lower.get(&c)?)))
            .collect();
        let mut thick: Vec<f64> = bottom
            .iter()
            .filter_map(|(c, p)| Some(f64::from(upper.get(c)?.z) - f64::from(p.z)))
            .collect();
        let thickness = if thick.len() >= 50 {
            let mid = thick.len() / 2;
            *thick.select_nth_unstable_by(mid, f64::total_cmp).1
        } else if bottom.len() >= 50 {
            top.z - typical(&bottom)
        } else {
            let known = below.map(|b| top.z - b);
            known.filter(|t| THICK.contains(t)).unwrap_or(UNKNOWN)
        };
        let base = top.z - thickness;
        let count = area.count();
        let seen = area
            .cells()
            .filter(|c| upper.contains_key(c) || lower.contains_key(c))
            .count();
        let slab = Slab {
            under: (!bottom.is_empty()).then(|| relief(&top.outline, &bottom, base)),
            ..top.slab(thickness, false)
        };
        let near = area.grown(LAP, &empty);
        let mut parts = vec![];
        for (s, used) in steps.iter().zip(&mut used) {
            if *used || !s.cells.cells().any(|c| near.has(c)) {
                continue;
            }
            *used = true;
            if s.z > top.z {
                parts.push(s.slab(s.z - base, false));
                continue;
            }
            // Goes on under the rest, so that both are one body.
            let own = painted(&mut std::iter::once(s));
            let ring = own.grown(LAP, &empty);
            let mut wide = own.clone();
            for c in ring.cells().filter(|c| area.has(*c)) {
                wide.set(c);
            }
            let plates: HashMap<[i32; 2], Plate> = s.plates.iter().copied().collect();
            let lap = sheet(&wide, &plates, walls, Along::Center);
            let deep = thickness.min(s.z - (base - 0.6));
            parts.push(lap.as_ref().unwrap_or(s).slab(deep, false));
            if s.z < base + 0.03 {
                // The step itself.
                for strip in without(wide, &own).parts(true) {
                    let mut a = empty.empty();
                    for i in strip {
                        a.on[i] = true;
                    }
                    let Some((outline, holes)) = outlines(&a, PLATE, &[], Along::Center) else {
                        continue;
                    };
                    let top = base + 0.05;
                    parts.push(Slab {
                        outline,
                        holes,
                        top,
                        thickness: top - (s.z - deep),
                        relief: None,
                        under: None,
                    });
                }
            }
        }
        out.push((
            area,
            Floor {
                slab,
                parts,
                below: !bottom.is_empty(),
                rms: top.rms,
                points: top.points + bottom.iter().map(|p| u64::from(p.1.points)).sum::<u64>(),
                seen: seen as f64 / count.max(1) as f64,
            },
        ));
    }
    for (s, _) in steps.iter().zip(&used).filter(|(_, u)| !**u) {
        out.push((
            s.cells.clone(),
            Floor {
                slab: s.slab(UNKNOWN, false),
                parts: vec![],
                below: false,
                rms: s.rms,
                points: s.points,
                seen: s.seen,
            },
        ));
    }
    // Lower sides that are a part of a floor now are no ceilings of their own.
    under.retain(|s| {
        let own = s.cells.count();
        let inside = |a: &Area| s.cells.cells().filter(|c| a.has(*c)).count();
        !fits(s) || !out.iter().any(|(a, _)| 2 * inside(a) > own)
    });
    out.into_iter().map(|f| f.1).collect()
}

/// How far a cell usually is from halfway between those on both sides of it.
/// A slope is as smooth as a level slab.
fn roughness(own: &Patch) -> f64 {
    let heights: HashMap<[i32; 2], f32> = own.iter().map(|(c, p)| (*c, p.z)).collect();
    let off = own.iter().flat_map(|(c, p)| {
        let sides = [[1, 0], [0, 1]].map(|d| {
            let z = |s: i32| heights.get(&[c[0] + s * d[0], c[1] + s * d[1]]);
            Some(f64::from(((z(-1)? + z(1)?) / 2.0 - p.z).abs()))
        });
        sides.into_iter().flatten()
    });
    let mut off: Vec<f64> = off.collect();
    off.sort_by(f64::total_cmp);
    off.get(off.len() / 2).copied().unwrap_or(0.0)
}

/// Cells along the center of a wall and up to a distance from it.
fn cells_of(w: &Wall, more: f64) -> Vec<[i32; 2]> {
    let half = w.thick / 2.0 + more;
    let steps = (w.long() / (PLATE / 4.0)).ceil() as usize;
    let across = (2.0 * half / (PLATE / 2.0)).ceil() as usize;
    let l = crate::faces::left(w.axis());
    let mut out = vec![];
    for i in 0..=steps {
        let p = w.point(w.long() * i as f64 / steps.max(1) as f64);
        for k in 0..=across {
            let off = half * (2.0 * k as f64 / across.max(1) as f64 - 1.0);
            out.push(plate_at([p[0] + l[0] * off, p[1] + l[1] * off]));
        }
    }
    out.sort_unstable();
    out.dedup();
    out
}

/// Cells and heights of the level sides of ducts, which look like ceilings.
fn duct_sides(others: &[Element]) -> HashMap<[i32; 2], Vec<f64>> {
    let mut out: HashMap<[i32; 2], Vec<f64>> = HashMap::new();
    for e in others {
        let Shape::Box {
            start,
            end,
            width,
            height,
            up,
        } = e.shape
        else {
            continue;
        };
        let run = [end[0] - start[0], end[1] - start[1], end[2] - start[2]];
        let long = (run[0].powi(2) + run[1].powi(2) + run[2].powi(2)).sqrt();
        let side: V3 = unit(cross(up, unit(run)));
        if side[2].abs() > 0.1 {
            continue;
        }
        let steps = (long / 0.05).ceil() as usize;
        let across = ((width + 0.1) / 0.05).ceil() as usize;
        for i in 0..=steps {
            let t = i as f64 / steps.max(1) as f64;
            for k in 0..=across {
                let off = (width / 2.0 + 0.05) * (2.0 * k as f64 / across as f64 - 1.0);
                let p = [0, 1, 2].map(|n| start[n] + run[n] * t + side[n] * off);
                let list = out.entry(plate_at([p[0], p[1]])).or_default();
                for z in [p[2] - height / 2.0, p[2] + height / 2.0] {
                    if !list.iter().any(|v| (v - z).abs() < 0.01) {
                        list.push(z);
                    }
                }
            }
        }
    }
    out
}

/// Finds the ceilings of the rooms of a story. `others` are elements that were
/// found before.
pub(crate) fn ceilings(
    storey: &Storey,
    walls: &[Wall],
    rooms: &Rooms,
    h: Heights,
    others: &[Element],
    columns: &[[f64; 2]],
) -> Vec<Sheet> {
    /// Narrower ones are ducts, beams and cable trays.
    const HALF: usize = 4;
    const CAPITAL: usize = 1200;
    /// Largest thickening around a column, in cells.
    const PANEL: usize = 1600;
    /// Leaves over a path also form a level surface, but a rough one.
    const ROUGH: f64 = 0.003;
    struct Kept {
        layer: usize,
        area: Area,
        /// Share of its border along walls.
        walled: f64,
        panel: bool,
    }
    let rules = Rules {
        close: 5,
        fill: 200,
        least: 100,
    };
    let ducts = duct_sides(others);
    let skip = |c: [i32; 2], z: f64| {
        let sides = ducts.get(&c);
        sides.is_some_and(|l| l.iter().any(|v| (v - z).abs() < 0.03))
    };
    let found = patches(storey, h.floor + ROOM, h.top, &skip);
    let barrier = center_lines(walls);
    let columns: Vec<[i32; 2]> = columns.iter().map(|c| plate_at(*c)).collect();
    let layers = layers(found, 20);
    let by_cell: Vec<HashMap<[i32; 2], Plate>> = (layers.par_iter())
        .map(|l| l.iter().copied().collect())
        .collect();
    let areas = layers.par_iter().enumerate().flat_map(|(k, layer)| {
        let all = areas(layer, &barrier, &rules);
        all.into_par_iter().map(move |a| (k, a))
    });
    let mut kept: Vec<Kept> = areas
        .filter_map(|(layer, mut area)| {
            // Columns get wider at the top.
            let inside: Vec<usize> = columns.iter().filter_map(|c| area.index(*c)).collect();
            area.fill_if(|part| part.len() < CAPITAL && inside.iter().any(|c| part.contains(c)));
            let mut wide = area.shrunk(HALF, &area.empty());
            if wide.count() == 0 {
                return None;
            }
            // Take narrow ends away that belong to something else.
            wide = wide.grown(HALF + 1, &area.empty());
            for (a, b) in wide.on.iter_mut().zip(&area.on) {
                *a &= b;
            }
            // Ceilings end at walls. What hangs free is large at least.
            let (mut border, mut walled) = (0usize, 0usize);
            for c in wide.cells() {
                for d in [[1, 0], [0, 1], [-1, 0], [0, -1]] {
                    let n = [c[0] + d[0], c[1] + d[1]];
                    if !wide.has(n) {
                        border += 1;
                        walled += usize::from(barrier.contains(&n));
                    }
                }
            }
            let walled = walled as f64 / border.max(1) as f64;
            // The slab is thicker around columns. The column itself hides
            // the middle.
            let mut whole = wide.clone();
            whole.fill(200);
            let count = whole.count();
            let panel = count < PANEL && columns.iter().any(|c| whole.has(*c));
            if walled < 0.25 && count < 1000 && !panel {
                return None;
            }
            Some(Kept {
                layer,
                area: if panel { whole } else { wide },
                walled,
                panel,
            })
        })
        .collect();
    kept.sort_by_key(|k| std::cmp::Reverse(k.area.count()));
    // Below a larger one, a small piece that hardly touches walls is part of a
    // duct or a light.
    let mut taken: HashSet<[i32; 2]> = HashSet::new();
    kept.retain(|k| {
        let (mut all, mut known) = (0, 0);
        for c in k.area.cells() {
            all += 1;
            known += usize::from(taken.contains(&c));
        }
        let keep = k.panel || k.walled > 0.5 || all > 3000 || 2 * known < all;
        if keep {
            taken.extend(k.area.cells());
        }
        keep
    });
    let mut areas: HashMap<[i32; 2], u32> = HashMap::new();
    for c in kept.iter().flat_map(|k| k.area.cells()) {
        *areas.entry(c).or_default() += 1;
    }
    let sheets = kept.par_iter().filter_map(|own| {
        let mut full = own.area.clone();
        if !own.panel {
            let of_others = |c| areas.get(&c).copied().unwrap_or(0) > u32::from(own.area.has(c));
            rooms.complete(&mut full, of_others);
        }
        let found = sheet(&full, &by_cell[own.layer], walls, Along::Face);
        let found = found.map(|s| Sheet {
            panel: own.panel,
            ..s
        });
        found.filter(|s| s.seen > 0.3 && roughness(&s.plates) < ROUGH)
    });
    sheets.collect()
}

impl Sheet {
    /// `below` for a ceiling, which is seen from its lower side.
    pub fn slab(&self, thickness: f64, below: bool) -> Slab {
        Slab {
            outline: self.outline.clone(),
            holes: self.holes.clone(),
            top: if below { self.z + thickness } else { self.z },
            thickness,
            relief: Some(self.relief.clone()),
            under: None,
        }
    }
}
