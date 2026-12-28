//! Stage 4: finds level rectangular ducts and measures them.
//!
//! Outlines of boxes are searched in slices of the thinned scan, chained along
//! the run, and measured on the thinned points around it, which are averages
//! of the scanned ones.

use crate::boxes::{
    chain, left_of, middle, outlines, quantile, slopes, stretches, Piece, Stretch, BOTTOM, LEFT,
    MAX_HEIGHT, MAX_WIDTH, MIN_SIZE, RIGHT, SLICE, TOP,
};
use crate::cylinder::fade;
use crate::elements::{Element, Fit, Level, Shape};
use crate::error::Result;
use crate::fit::{
    is_backward, level_at, main_directions, place_in_mm, replace, thinned, Cache, METHOD,
};
use crate::geom::{add, cross, dot, length, mul, sub, unit, V3};
use crate::gpu::card;
use crate::gpu::flats::{flats, Surfaces};
use crate::ingest::IngestOptions;
use crate::items::ItemType;
use crate::levels::LevelsFile;
use crate::manifest::{Manifest, WorkFolder};
use crate::merge::for_each_tile;
use crate::progress::{count, Progress};
use crate::thin::{within, ThinIndex, ThinTile};
use crate::tile::{TileKey, TILE_SIZE_M, UNITS_PER_M};
use rayon::prelude::*;
use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::Ordering::Relaxed;

/// Smallest width and height that is looked for: just below 5 inches.
pub const MIN_SIZE_M: f64 = MIN_SIZE;
/// Scanners stand between these heights above the floor. They see the top of
/// what is lower and the underside of what is higher.
const LOWEST_EYE: f64 = 1.2;
const HIGHEST_EYE: f64 = 2.2;
/// Flatter ones than this are canopies and boards.
const MOST_FLAT: f64 = 7.0;
/// Ducts are rarely lower than this above a floor.
const LOW: f64 = 1.9;
/// Shortest duct that is reported.
const MIN_LENGTH_M: f64 = 0.9;

/// What was found.
#[derive(Clone, Debug)]
pub struct Ducts {
    pub elements: Vec<Element>,
    /// Boxes that grow out of a ceiling or a floor: beams, soffits, low walls.
    pub attached: usize,
    /// Boxes closed at both ends: equipment, cabinets.
    pub closed: usize,
    /// Earlier ducts from elsewhere were replaced and kept in this file.
    pub kept_in: Option<&'static str>,
}

/// Whether this search looks for such elements.
pub(crate) fn is_rect(e: &Element) -> bool {
    e.class == ItemType::Duct && !e.is_fitting() && matches!(e.shape, Shape::Box { .. })
}

/// Finds the ducts, writes them to `elements.json` in place of earlier ducts,
/// and marks their points in the tiles.
pub fn fit_ducts(work: &Path, options: &IngestOptions, progress: &Progress) -> Result<Ducts> {
    let (mut ducts, kept_in) = replace(
        work,
        is_rect,
        options,
        progress,
        |work, manifest, _| find_ducts(work, manifest, options, progress),
        |ducts| (&ducts.elements, &[]),
    )?;
    ducts.kept_in = kept_in;
    Ok(ducts)
}

/// Searches and measures on the thinned copy, which has to exist.
pub fn find_ducts(
    work: &WorkFolder,
    manifest: &Manifest,
    options: &IngestOptions,
    progress: &Progress,
) -> Result<Ducts> {
    let index = thinned(work, manifest, options)?;
    let floors = LevelsFile::load(&work.levels_path())?;
    let levels = floors.resolved(manifest.origin_shift);
    let threads = options.thread_pool()?;
    let tiles = index.tiles.len() as u64;
    progress.tiles_total.store(2 * tiles, Relaxed);

    progress.note(format!(
        "Searching {} parts of the scan for the sides of ducts",
        count(tiles)
    ));
    let cache = Cache::new(work, &index, options);
    let main = main_directions(&cache, &index)?;
    let pieces = threads.install(|| pieces(&cache, &index, main[0], options, progress))?;
    let chains = chain(&pieces);
    progress.note(format!(
        "Measuring {} boxes that may be ducts",
        count(chains.len() as u64)
    ));
    let boxes: Vec<Option<Found>> = threads.install(|| {
        chains
            .par_iter()
            .map(|c| measure(&cache, c, &levels))
            .collect::<Result<_>>()
    })?;
    let boxes: Vec<Found> = boxes.into_iter().flatten().collect();
    let attached = boxes.iter().filter(|b| b.is_attached() && b.is_solid());
    let closed = boxes.iter().filter(|b| b.is_closed() && !b.is_attached());
    let (attached, closed) = (attached.count(), closed.count());
    Ok(Ducts {
        elements: elements(select(boxes), &levels),
        attached,
        closed,
        kept_in: None,
    })
}

/// A thinned point in the coordinates of a tile. `n` is zero where the surface
/// has no direction.
#[derive(Clone, Copy)]
struct Spot {
    p: [f32; 3],
    n: [f32; 3],
}

/// Space around a tile that is needed to see boxes as a whole.
const SPACE: V3 = [1.55, 1.55, 1.1];
/// Insulation is uneven; surfaces rougher than this are something else.
const MAX_SPREAD: f64 = 0.006;

/// Outlines of boxes in all tiles.
fn pieces(
    cache: &Cache,
    index: &ThinIndex,
    main: V3,
    options: &IngestOptions,
    progress: &Progress,
) -> Result<Vec<Piece>> {
    if let Some(card) = card(options) {
        let mut keys: Vec<TileKey> = index.tiles.iter().map(|t| t.key).collect();
        keys.sort_unstable();
        let sides = Surfaces {
            level: LEVEL,
            upright: UPRIGHT,
            rough: MAX_SPREAD,
            aside: SPACE[0],
            above: SPACE[2],
        };
        let done = progress.tiles_done.load(Relaxed);
        let ways = |count: &[u32; STEPS]| common(count, main);
        match flats(card, cache, &keys, &sides, main, ways, progress) {
            Ok(found) => {
                let own = found.par_iter().flat_map_iter(|s| {
                    let mut own = vec![];
                    boxed(
                        &s.level,
                        &s.upright,
                        s.axis,
                        s.number,
                        s.key.corner(),
                        &mut own,
                    );
                    own
                });
                return Ok(own.collect());
            }
            Err(e) if !progress.stopping() => {
                progress.note(format!("{e}. The processor goes on alone"));
                progress.tiles_done.store(done, Relaxed);
            }
            Err(e) => return Err(e),
        }
    }
    let pieces = for_each_tile(index.tiles.iter().collect(), progress, |tile| {
        progress.working_at(tile.key);
        search(cache, tile, main)
    })?;
    Ok(pieces.into_iter().flatten().collect())
}

/// Outlines of boxes whose middle lies in a tile.
fn search(cache: &Cache, tile: &ThinTile, main: V3) -> Result<Vec<Piece>> {
    let mut spots = vec![];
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
            let Some(n) = r.normal().filter(|_| r.spread() < MAX_SPREAD) else {
                continue;
            };
            let p = [0, 1, 2].map(|i| f64::from(r.pos[i]) / UNITS_PER_M + shift[i]);
            let inside = (0..3).all(|i| p[i] > -SPACE[i] && p[i] < TILE_SIZE_M + SPACE[i]);
            // Only level and upright surfaces matter here.
            if inside && (n[2].abs() > LEVEL || n[2].abs() < UPRIGHT) {
                spots.push(Spot {
                    p: p.map(|v| v as f32),
                    n: n.map(|v| v as f32),
                });
            }
        }
    }
    let corner = tile.key.corner();
    let mut pieces = vec![];
    for turn in directions(&spots, main) {
        let (sin, cos) = turn.sin_cos();
        for axis in [[cos, sin, 0.0], [-sin, cos, 0.0]] {
            slices(&spots, axis, corner, &mut pieces);
        }
    }
    Ok(pieces)
}

/// Surfaces count as level above the first, as upright below the second value
/// of the vertical part of their direction.
const LEVEL: f64 = 0.96;
const UPRIGHT: f64 = 0.28;

/// Steps of one degree.
const STEPS: usize = 90;

/// Directions of upright surfaces in a tile, as angles below 90 degrees.
fn directions(spots: &[Spot], main: V3) -> Vec<f64> {
    let quarter = std::f64::consts::FRAC_PI_2;
    let main = main[1].atan2(main[0]).rem_euclid(quarter);
    let mut count = [0u32; STEPS];
    for s in spots {
        if f64::from(s.n[2].abs()) < UPRIGHT {
            let turn = f64::from(s.n[1]).atan2(f64::from(s.n[0])) - main;
            let share = turn.rem_euclid(quarter) / quarter;
            count[(share * STEPS as f64) as usize % STEPS] += 1;
        }
    }
    common(&count, [main.cos(), main.sin(), 0.0])
}

/// The main direction of the building and others that are common in a tile,
/// from the number of upright points for each step away from the main one.
fn common(count: &[u32; STEPS], main: V3) -> Vec<f64> {
    const ENOUGH: u32 = 1500;
    const MOST: usize = 3;
    let quarter = std::f64::consts::FRAC_PI_2;
    let main = main[1].atan2(main[0]).rem_euclid(quarter);
    let at = |i: usize, by: i32| count[(i as i32 + by).rem_euclid(STEPS as i32) as usize];
    let mut others: Vec<(u32, f64)> = (0..STEPS)
        .filter(|&i| (3..=STEPS - 4).contains(&i))
        .filter(|&i| (1..=2).all(|k| at(i, 0) > at(i, -k) && at(i, 0) >= at(i, k)))
        .map(|i| {
            let sum = at(i, -1) + at(i, 0) + at(i, 1);
            // Refined with the neighbors, which share a direction in between.
            let shift = (f64::from(at(i, 1)) - f64::from(at(i, -1))) / f64::from(sum.max(1));
            let turn = (i as f64 + 0.5 + shift) / STEPS as f64 * quarter;
            (sum, main + turn)
        })
        .filter(|o| o.0 > ENOUGH)
        .collect();
    others.sort_by_key(|o| std::cmp::Reverse(o.0));
    let others = others.into_iter().take(MOST).map(|o| o.1);
    std::iter::once(main).chain(others).collect()
}

/// Cuts the points into slices square to `axis` and collects the outlines.
fn slices(spots: &[Spot], axis: V3, corner: V3, pieces: &mut Vec<Piece>) {
    let side = left_of(axis);
    let place = |p: [f32; 3]| {
        let p = add(p.map(f64::from), corner);
        (dot(p, axis), dot(p, side), p[2])
    };
    // Coordinates in a slice are relative to the tile, to fit in 32 bits.
    let base = dot(corner, side);
    let mut cuts: HashMap<i64, [Vec<[f32; 2]>; 2]> = HashMap::new();
    for s in spots {
        let n = s.n.map(f64::from);
        let level = n[2].abs() > LEVEL;
        if !level && dot(n, side).abs() < LEVEL {
            continue;
        }
        let (t, u, z) = place(s.p);
        let (u, z) = ((u - base) as f32, (z - corner[2]) as f32);
        let cut = cuts.entry((t / SLICE).floor() as i64).or_default();
        if level {
            cut[0].push([u, z]);
        } else {
            cut[1].push([z, u]);
        }
    }
    let mut order: Vec<i64> = cuts.keys().copied().collect();
    order.sort_unstable();
    for k in order {
        let Some([mut level, mut upright]) = cuts.remove(&k) else {
            continue;
        };
        if level.len() < 30 || upright.len() < 30 {
            continue;
        }
        let (level, upright) = (stretches(&mut level), stretches(&mut upright));
        boxed(&level, &upright, axis, k, corner, pieces);
    }
}

/// Outlines of boxes in the slice with a number, from its stretches relative to
/// the corner of a tile.
fn boxed(
    level: &[Stretch],
    upright: &[Stretch],
    axis: V3,
    number: i64,
    corner: V3,
    pieces: &mut Vec<Piece>,
) {
    let side = left_of(axis);
    let t = (number as f64 + 0.5) * SLICE;
    for o in outlines(level, upright) {
        let [l, r, b, h] = o.edges;
        let u = (l + r) / 2.0 + dot(corner, side);
        let z = (b + h) / 2.0 + corner[2];
        let mut center = add(mul(axis, t), mul(side, u));
        center[2] = z;
        // Each box belongs to one tile.
        let own = (0..3).all(|i| (0.0..TILE_SIZE_M).contains(&(center[i] - corner[i])));
        if own {
            pieces.push(Piece {
                center,
                axis,
                half: [(r - l) / 2.0, (h - b) / 2.0],
                seen: o.seen,
            });
        }
    }
}

/// A measured box, in the coordinates of the tiles.
#[derive(Clone, Debug)]
pub(crate) struct Found {
    start: V3,
    end: V3,
    width: f64,
    height: f64,
    seen: [bool; 4],
    rms: f64,
    points: u64,
    unseen: Vec<[f64; 2]>,
    /// Share of the length where the box is seen well.
    covered: f64,
    /// Longest stretch without a break in which it is seen well.
    unbroken: f64,
    /// How much of the level side is filled with points, typically.
    filled: f64,
    /// Share of the length where a side goes over into a ceiling or floor.
    attached: f64,
    /// How much of the opening at each end is closed.
    caps: [f64; 2],
    /// Points inside the box as a share of those on it.
    inside: f64,
    /// Seen from where no scanner can stand: from the inside, that is.
    hollow: bool,
    /// Share of the length where another surface runs into a side.
    joined: f64,
    /// The largest face across the run inside, as a share of the opening.
    across: f64,
    /// Fits a circle better.
    round: bool,
    /// Underside above the floor.
    above_floor: f64,
}

impl Found {
    fn length(&self) -> f64 {
        length(sub(self.end, self.start))
    }

    fn is_attached(&self) -> bool {
        self.attached > 0.35 || self.joined > 0.4
    }

    /// Furniture, shelves and cars are low, short and often thin.
    fn is_low(&self) -> bool {
        let (small, large) = (self.width.min(self.height), self.width.max(self.height));
        self.above_floor < LOW && (self.length() < 3.0f64.max(4.0 * large) || large > 4.0 * small)
    }

    fn is_closed(&self) -> bool {
        self.caps.iter().all(|c| *c > 0.45) && self.length() < 5.0 * self.width.max(self.height)
    }

    /// Not just a frame or a ladder.
    fn is_solid(&self) -> bool {
        self.unbroken >= 0.5 && self.filled >= 0.55
    }
}

/// A point near a box: along it, to the left, and up.
#[derive(Clone, Copy)]
struct Near {
    at: [f32; 3],
    /// Parts of its direction along these.
    n: [f32; 3],
    points: u8,
}

/// How far around a box points are looked at.
const AROUND: f64 = 0.25;
/// How far a box may be continued beyond the slices that showed it.
const BEYOND: f64 = 1.2;

/// Points around a chain, relative to `at`.
fn around(
    cache: &Cache,
    at: V3,
    axis: V3,
    range: [f64; 2],
    lo: [f64; 2],
    hi: [f64; 2],
) -> Result<Vec<Near>> {
    let side = left_of(axis);
    // The tiles the box passes through.
    let mut keys: Vec<TileKey> = vec![];
    let steps = ((range[1] - range[0]) / 1.0).ceil() as usize;
    for k in 0..=steps {
        let t = range[0] + (range[1] - range[0]) * k as f64 / steps as f64;
        let across = ((hi[0] - lo[0]) / 1.0).ceil() as usize;
        for j in 0..=across {
            let u = lo[0] + (hi[0] - lo[0]) * j as f64 / across as f64;
            let p = add(at, add(mul(axis, t), mul(side, u)));
            for z in [lo[1], (lo[1] + hi[1]) / 2.0, hi[1]] {
                keys.push(TileKey::at([p[0], p[1], p[2] + z]));
            }
        }
    }
    keys.sort_unstable();
    keys.dedup();
    let ends = (0..4).map(|k| {
        let across = [lo[0], hi[0]][k % 2];
        add(at, add(mul(axis, range[k / 2]), mul(side, across)))
    });
    let (mut low, mut high) = ([f64::INFINITY; 3], [f64::NEG_INFINITY; 3]);
    for p in ends {
        low = [0, 1, 2].map(|i| low[i].min(p[i]));
        high = [0, 1, 2].map(|i| high[i].max(p[i]));
    }
    let mut out = vec![];
    for key in keys {
        let Some(records) = cache.get(key)? else {
            continue;
        };
        let corner = key.corner();
        for r in within(&records, sub(low, corner), sub(high, corner)) {
            let p = [0, 1, 2].map(|i| f64::from(r.pos[i]) / UNITS_PER_M + corner[i]);
            let d = sub(p, at);
            let (t, u, z) = (dot(d, axis), dot(d, side), d[2]);
            let inside =
                t > range[0] && t < range[1] && u > lo[0] && u < hi[0] && z > lo[1] && z < hi[1];
            if inside {
                let n = r.normal().unwrap_or([0.0; 3]);
                out.push(Near {
                    at: [t as f32, u as f32, z as f32],
                    n: [dot(n, axis) as f32, dot(n, side) as f32, n[2] as f32],
                    points: r.points(),
                });
            }
        }
    }
    Ok(out)
}

/// Length of the parts in which a box is checked.
const BIN: f64 = 0.05;
/// Width of the cells in which a side is filled or not.
const CELL: f64 = 0.025;
/// Points this close to a side are on it.
const ON: f64 = 0.015;

/// Sides that are being fitted: their places at `t = 0`, and how much they
/// move per meter.
#[derive(Clone, Copy, Debug)]
struct Sides {
    /// Right, left, bottom and top, as positions to the left and up.
    at: [f64; 4],
    slope: [f64; 2],
}

impl Sides {
    /// Position across relative to the sloping run.
    fn place(&self, p: &Near) -> (f64, f64, f64) {
        let t = f64::from(p.at[0]);
        (
            t,
            f64::from(p.at[1]) - self.slope[0] * t,
            f64::from(p.at[2]) - self.slope[1] * t,
        )
    }
}

fn measure(cache: &Cache, chain: &[Piece], levels: &[Level]) -> Result<Option<Found>> {
    // Two slices can be anything.
    if chain.len() < 2 {
        return Ok(None);
    }
    let first = &chain[0];
    let (axis, origin) = (first.axis, first.center);
    let at: Vec<(f64, [f64; 4])> = chain.iter().map(|p| p.edges(origin, axis)).collect();
    let slope = slopes(chain, &at);
    let n = chain.len();
    let mut seen = [false; 4];
    let mut place = [0.0; 4];
    for i in 0..4 {
        let values = |only: bool| {
            chain
                .iter()
                .zip(&at)
                .filter(move |(p, _)| !only || p.seen[i])
                .map(|(_, (t, e))| e[i] - slope[i / 2] * t)
                .collect::<Vec<_>>()
        };
        let direct = values(true);
        seen[i] = 5 * direct.len() >= n;
        // Hidden parts make a side end early, never late.
        let far = if i % 2 == 0 { 0.25 } else { 0.75 };
        place[i] = if seen[i] {
            middle(direct.into_iter())
        } else {
            quantile(values(false).into_iter(), far)
        };
    }
    if !(seen[0] || seen[1]) || !(seen[2] || seen[3]) {
        return Ok(None);
    }
    let (from, to) = (at[0].0 - SLICE / 2.0, at[n - 1].0 + SLICE / 2.0);
    let range = [from - BEYOND, to + BEYOND];
    let drift = [0, 1].map(|k| slope[k].abs() * range[0].abs().max(range[1].abs()));
    let near = around(
        cache,
        origin,
        axis,
        range,
        [place[0] - AROUND - drift[0], place[2] - AROUND - drift[1]],
        [place[1] + AROUND + drift[0], place[3] + AROUND + drift[1]],
    )?;
    loop {
        let mut sides = Sides { at: place, slope };
        fit(&near, &mut sides, seen, [from, to]);
        // Where the sides end that lead to an unseen one.
        for i in 0..4 {
            if !seen[i] {
                if let Some(v) = far_end(&near, &sides, seen, i, [from, to]) {
                    sides.at[i] = v;
                }
            }
        }
        let (w, h) = (sides.at[1] - sides.at[0], sides.at[3] - sides.at[2]);
        if !(MIN_SIZE..MAX_WIDTH).contains(&w) || !(MIN_SIZE..MAX_HEIGHT).contains(&h) {
            return Ok(None);
        }
        let checked = check(&near, &sides, seen, range, [from, to], origin, axis, levels);
        let Some((found, shown)) = checked else {
            return Ok(None);
        };
        // A row of hanger rods is not a side.
        let weak = (0..4).filter(|&i| seen[i] && shown[i] < 0.25);
        let Some(weakest) = weak.min_by(|&a, &b| shown[a].total_cmp(&shown[b])) else {
            return Ok(Some(found));
        };
        seen[weakest] = false;
        if !(seen[0] || seen[1]) || !(seen[2] || seen[3]) {
            return Ok(None);
        }
    }
}

/// Moves and turns the seen sides onto their points.
fn fit(near: &[Near], sides: &mut Sides, seen: [bool; 4], range: [f64; 2]) {
    for limit in [0.025, 0.015, 0.01, 0.01] {
        for k in 0..2 {
            // Unknown: the shift of both sides and their common slope.
            let mut m = [[0.0; 3]; 3];
            let mut v = [0.0; 3];
            let mid = (range[0] + range[1]) / 2.0;
            for p in near {
                if p.n[1 + k].abs() < 0.9 {
                    continue;
                }
                let (t, u, z) = sides.place(p);
                if t < range[0] || t > range[1] {
                    continue;
                }
                let (own, other) = if k == 0 { (u, z) } else { (z, u) };
                let o = 2 - 2 * k;
                if other < sides.at[o] + 0.02 || other > sides.at[o + 1] - 0.02 {
                    continue;
                }
                for j in 0..2 {
                    let i = 2 * k + j;
                    let off = own - sides.at[i];
                    if !seen[i] || off.abs() >= limit {
                        continue;
                    }
                    let w = fade(off, limit) * f64::from(p.points.min(25)).sqrt();
                    let x = [f64::from(j == 0), f64::from(j == 1), t - mid];
                    for a in 0..3 {
                        for b in 0..3 {
                            m[a][b] += w * x[a] * x[b];
                        }
                        v[a] += w * x[a] * off;
                    }
                }
            }
            // A side without points stays where it is.
            for (a, row) in m.iter_mut().enumerate().take(2) {
                if row[a] < 1e-6 {
                    row[a] = 1.0;
                }
            }
            let Some([low, high, slope]) = solve(m, v) else {
                continue;
            };
            sides.at[2 * k] += low - slope * mid;
            sides.at[2 * k + 1] += high - slope * mid;
            sides.slope[k] += slope;
        }
    }
}

/// Solves three equations, or `None` if they do not determine the answer.
fn solve(m: [V3; 3], v: V3) -> Option<V3> {
    let det = dot(m[0], cross(m[1], m[2]));
    let size = m[0][0] * m[1][1] * m[2][2];
    if det.abs() <= 1e-9 * size.abs() || !det.is_finite() || det == 0.0 {
        return None;
    }
    let part = |i: usize| {
        let col = |r: usize, c: usize| if c == i { v[r] } else { m[r][c] };
        let rows = [0, 1, 2].map(|r| [col(r, 0), col(r, 1), col(r, 2)]);
        dot(rows[0], cross(rows[1], rows[2])) / det
    };
    Some([part(0), part(1), part(2)])
}

/// Where the sides next to an unseen side end, typically.
fn far_end(
    near: &[Near],
    sides: &Sides,
    seen: [bool; 4],
    unseen: usize,
    range: [f64; 2],
) -> Option<f64> {
    const LONG: f64 = 0.1;
    const FINE: f64 = 0.01;
    /// Largest break in a side.
    const GAP: usize = 5;
    let (k, up) = (unseen / 2, unseen % 2 == 1);
    let next = 2 - 2 * k;
    // From the opposite side, which is seen.
    let base = sides.at[2 * k + usize::from(!up)];
    let reach = if k == 0 { MAX_WIDTH } else { MAX_HEIGHT };
    let cells = (reach / FINE) as usize;
    let bins = ((range[1] - range[0]) / LONG).ceil() as usize;
    let (mut ends, mut hidden) = (vec![], 0.05);
    for i in [next, next + 1] {
        if !seen[i] {
            continue;
        }
        let mut filled = vec![false; bins * cells];
        for p in near {
            let (t, u, z) = sides.place(p);
            let (own, other) = if k == 0 { (u, z) } else { (z, u) };
            // Round corners bend inward.
            let inward = if i % 2 == 0 {
                other - sides.at[i]
            } else {
                sides.at[i] - other
            };
            if !(-ON..0.04).contains(&inward) || t < range[0] || t >= range[1] {
                continue;
            }
            let far = if up { own - base } else { base - own };
            if far >= 0.0 && far < reach {
                let bin = (((t - range[0]) / LONG) as usize).min(bins - 1);
                filled[bin * cells + ((far / FINE) as usize).min(cells - 1)] = true;
            }
        }
        let (mut found, mut starts) = (vec![], vec![]);
        for row in filled.chunks(cells) {
            let Some(first) = row.iter().take(20).position(|f| *f) else {
                continue;
            };
            let (mut last, mut j) = (first, first);
            while j < cells && j - last <= GAP {
                if row[j] {
                    last = j;
                }
                j += 1;
            }
            found.push((last as f64 + 0.5) * FINE);
            starts.push((first as f64 + 0.5) * FINE);
        }
        if found.len() >= 3 {
            ends.push(quantile(found.into_iter(), 0.75));
            hidden = quantile(starts.into_iter(), 0.3).min(hidden);
        }
    }
    // Round corners hide the end. The other corner shows how much.
    let far = ends.into_iter().reduce(f64::max)? + hidden - 0.5 * FINE;
    Some(if up { base + far } else { base - far })
}

/// Everything the points say about a fitted box, and the share of its length
/// that shows each side.
#[allow(clippy::too_many_arguments)]
fn check(
    near: &[Near],
    sides: &Sides,
    seen: [bool; 4],
    range: [f64; 2],
    core: [f64; 2],
    origin: V3,
    axis: V3,
    levels: &[Level],
) -> Option<(Found, [f64; 4])> {
    let [r, l, b, h] = sides.at;
    let bins = ((range[1] - range[0]) / BIN).ceil() as usize;
    let bin = |t: f64| (((t - range[0]) / BIN) as usize).min(bins - 1);
    // Which cells of each side have points, per bin.
    let mut on = vec![[0u128; 4]; bins];
    // The strip beyond the end of each upright side, where a slab would be.
    let mut slab = vec![[0u32; 2]; bins];
    // Surfaces that start at a side and lead away from it, by distance.
    let mut away = vec![[0u8; 4]; bins];
    let cell = |v: f64| 1u128 << ((v / CELL) as usize).min(127);
    let far_z = if seen[2] { h } else { b };
    let open = !(seen[2] && seen[3]);
    for p in near {
        let (t, u, z) = sides.place(p);
        let k = bin(t);
        let across = u > r - 0.005 && u < l + 0.005;
        let along = z > b - 0.005 && z < h + 0.005;
        for (i, off) in [(0, u - r), (1, u - l)] {
            if along && off.abs() < ON {
                on[k][i] |= cell((z - b).max(0.0));
            }
        }
        for (i, off) in [(2, z - b), (3, z - h)] {
            if across && off.abs() < ON {
                on[k][i] |= cell((u - r).max(0.0));
            }
        }
        let near = 0.02;
        for (i, out) in [r - u, u - l, b - z, z - h].into_iter().enumerate() {
            let beside = if i < 2 {
                z > b - near && z < h + near && p.n[2].abs() > 0.9
            } else {
                u > r - near && u < l + near && p.n[1].abs() > 0.9
            };
            if beside && (0.0..0.2).contains(&out) {
                away[k][i] |= 1 << (out / CELL) as u32;
            }
        }
        if open && p.n[2].abs() > 0.9 && (z - far_z).abs() < 0.06 {
            for (i, out) in [(0, r - u), (1, u - l)] {
                if (0.05..0.2).contains(&out) {
                    slab[k][i] |= 1 << ((out - 0.05) / CELL) as u32;
                }
            }
        }
    }
    let (w, tall) = (l - r, h - b);
    let share = |k: usize, i: usize| {
        let whole = if i < 2 { tall } else { w };
        f64::from(on[k][i].count_ones()) / (whole / CELL).max(1.0)
    };
    let good = |k: usize| {
        let upright = share(k, 0).max(share(k, 1));
        let level = share(k, 2).max(share(k, 3));
        upright >= 0.3 && level >= 0.4
    };
    let some = |k: usize| (0..4).any(|i| seen[i] && share(k, i) >= 0.3);
    let good: Vec<bool> = (0..bins).map(good).collect();
    // Start in the slices that showed it, and go on while it does.
    let (a, z) = (bin(core[0]), bin(core[1]));
    let mut first = (a..=z).find(|&k| good[k])?;
    let mut last = (a..=z).rfind(|&k| good[k])?;
    const BREAK: usize = 10;
    while let Some(k) = (first.saturating_sub(BREAK)..first).find(|&k| good[k]) {
        first = k;
    }
    while let Some(k) = (last + 1..(last + 1 + BREAK).min(bins)).rfind(|&k| good[k]) {
        last = k;
    }
    let count = (first..=last).filter(|&k| good[k]).count();
    let shown = [0, 1, 2, 3].map(|i| {
        let bins = (first..=last).filter(|&k| good[k] && share(k, i) >= 0.25);
        bins.count() as f64 / count as f64
    });
    let mut unbroken = (0, 0);
    let mut missing = 0;
    for good in &good[first..=last] {
        // A hanger or a seam is no break.
        missing = if *good { 0 } else { missing + 1 };
        unbroken.0 = if missing > 1 { 0 } else { unbroken.0 + 1 };
        unbroken.1 = unbroken.1.max(unbroken.0);
    }
    let level_side = if seen[2] && seen[3] {
        2 + usize::from(quantile_of(&good, first, last, &|k| share(k, 3)) > 0.5)
    } else if seen[2] {
        2
    } else {
        3
    };
    let filled = quantile_of(&good, first, last, &|k| share(k, level_side));

    let mut unseen: Vec<[f64; 2]> = vec![];
    let mut k = first;
    while k <= last {
        let from = k;
        while k <= last && !some(k) {
            k += 1;
        }
        if k - from >= 4 {
            unseen.push([from, k].map(|k| (k - first) as f64 * BIN));
        }
        k += 1;
    }

    let slabs = (first..=last).filter(|&k| good[k]);
    let slabs = slabs.filter(|&k| {
        [(0, seen[0]), (1, seen[1])]
            .iter()
            .any(|&(i, s)| s && slab[k][i].count_ones() >= 4)
    });
    let attached = slabs.count() as f64 / count as f64;
    let joined = [0, 1, 2, 3].map(|i| {
        let bins = (first..=last).filter(|&k| good[k]);
        // It starts at the side, not a little beyond as the next duct does.
        let bins = bins.filter(|&k| away[k][i] & 6 == 6 && away[k][i].count_ones() >= 6);
        bins.count() as f64 / count as f64
    });
    let joined = joined.into_iter().fold(0.0, f64::max);

    // Ends, points inside, and how well the sides fit.
    let ends = [
        range[0] + first as f64 * BIN,
        range[0] + (last + 1) as f64 * BIN,
    ];
    let rim = (0.15 * w.min(tall)).max(0.05);
    let mut caps = [0u32; 2];
    let mut cap_cells = std::collections::HashSet::new();
    let mut faces: HashMap<i32, std::collections::HashSet<[i32; 2]>> = HashMap::new();
    let (mut within, mut total, mut off2, mut points) = (0u64, 0u64, 0.0, 0u64);
    for p in near {
        let (t, u, z) = sides.place(p);
        if p.n[0].abs() > 0.9 && u > r + 0.03 && u < l - 0.03 && z > b + 0.03 && z < h - 0.03 {
            for i in 0..2 {
                let place = [((u - r) / 0.05) as i32, ((z - b) / 0.05) as i32, i as i32];
                if (t - ends[i]).abs() < 0.12 && cap_cells.insert(place) {
                    caps[i] += 1;
                }
            }
        }
        if t < ends[0] || t > ends[1] {
            continue;
        }
        let far_in = t > ends[0] + 0.15 && t < ends[1] - 0.15;
        if far_in
            && p.n[0].abs() > 0.9
            && u > r + 0.03
            && u < l - 0.03
            && z > b + 0.03
            && z < h - 0.03
        {
            let place = [((u - r) / 0.05) as i32, ((z - b) / 0.05) as i32];
            faces
                .entry((t / 0.1).floor() as i32)
                .or_default()
                .insert(place);
        }
        if far_in && u > r + rim && u < l - rim && z > b + rim && z < h - rim {
            within += 1;
        }
        let offs = [u - r, u - l, z - b, z - h];
        let beside = [
            z > b && z < h,
            z > b && z < h,
            u > r && u < l,
            u > r && u < l,
        ];
        let hit = (0..4)
            .filter(|&i| seen[i] && beside[i])
            .map(|i| offs[i].abs())
            .fold(f64::INFINITY, f64::min);
        if hit < ON {
            total += 1;
            points += u64::from(p.points);
            off2 += hit * hit;
        }
    }
    let opening = ((w - 0.06) / 0.05).max(1.0) * ((tall - 0.06) / 0.05).max(1.0);

    let side = left_of(axis);
    let center = |t: f64| {
        let u = (r + l) / 2.0 + sides.slope[0] * t;
        let z = (b + h) / 2.0 + sides.slope[1] * t;
        add(add(origin, mul(axis, t)), add(mul(side, u), [0.0, 0.0, z]))
    };
    let (start, end) = (center(ends[0]), center(ends[1]));
    let middle = (start[2] + end[2]) / 2.0;
    let floor = levels.get(level_at(levels, middle));
    let above = |z: f64| floor.map_or(z, |f| z - f.z_floor);
    let hollow = (!seen[TOP] && above(middle - tall / 2.0) < LOWEST_EYE)
        || (!seen[BOTTOM] && above(middle + tall / 2.0) > HIGHEST_EYE);
    let across = faces.values().map(|f| f.len()).max().unwrap_or(0) as f64 / opening;
    let found = Found {
        start,
        end,
        width: w,
        height: tall,
        seen,
        rms: (off2 / total.max(1) as f64).sqrt(),
        points,
        unseen,
        covered: count as f64 / (last + 1 - first) as f64,
        unbroken: unbroken.1 as f64 * BIN,
        filled,
        attached,
        caps: caps.map(|c| f64::from(c) / opening),
        inside: within as f64 / total.max(1) as f64,
        hollow,
        joined,
        across,
        round: is_round(near, sides, ends),
        above_floor: above(middle - tall / 2.0),
    };
    Some((found, shown))
}

/// Whether a circle fits the points around better than the box does.
fn is_round(near: &[Near], sides: &Sides, ends: [f64; 2]) -> bool {
    /// How far from the box its points may be.
    const REACH: f64 = 0.1;
    const CLOSE: f64 = 0.01;
    let [r, l, b, h] = sides.at;
    let (w, tall) = (l - r, h - b);
    let large = w.max(tall);
    if large > 2.0 * w.min(tall) {
        return false;
    }
    let inner = 0.3 * w.min(tall);
    let points: Vec<[f64; 4]> = near
        .iter()
        .filter_map(|p| {
            let (t, u, z) = sides.place(p);
            let (side, up) = (f64::from(p.n[1]), f64::from(p.n[2]));
            let out = [r - u, u - l, b - z, z - h]
                .into_iter()
                .fold(f64::MIN, f64::max);
            let used = t > ends[0] && t < ends[1] && out < REACH && out > -inner;
            (used && side.hypot(up) > 0.9).then_some([u, z, side, up])
        })
        .collect();
    let on_box = points.iter().filter(|p| {
        let [u, z, side, up] = **p;
        let upright = (u - r).abs().min((u - l).abs()) < CLOSE && z > b && z < h;
        let level = (z - b).abs().min((z - h).abs()) < CLOSE && u > r && u < l;
        (upright && side.abs() > 0.95) || (level && up.abs() > 0.95)
    });
    let on_box = on_box.count();
    let mut circle = [(l + r) / 2.0, (b + h) / 2.0, large / 2.0];
    let off = |c: &V3, p: &[f64; 4]| {
        let (x, y) = (p[0] - c[0], p[1] - c[1]);
        let d = x.hypot(y).max(1e-9);
        let facing = (x * p[2] + y * p[3]).abs() / d;
        (d - c[2], x / d, y / d, facing)
    };
    for limit in [0.08, 0.05, 0.03, 0.02, 0.015, 0.015] {
        let (mut m, mut v) = ([[0.0; 3]; 3], [0.0; 3]);
        for p in &points {
            let (o, x, y, facing) = off(&circle, p);
            if o.abs() >= limit || facing < 0.85 {
                continue;
            }
            let (w, x) = (fade(o, limit), [x, y, 1.0]);
            for a in 0..3 {
                for b in 0..3 {
                    m[a][b] += w * x[a] * x[b];
                }
                v[a] += w * x[a] * o;
            }
        }
        let Some(step) = solve(m, v) else {
            return false;
        };
        circle = add(circle, step);
    }
    let fits = (0.35 * large..1.2 * large).contains(&circle[2]);
    let on_circle = points.iter().filter(|p| {
        let (o, _, _, facing) = off(&circle, p);
        o.abs() < CLOSE && facing > 0.95
    });
    fits && on_circle.count() as f64 > 1.1 * on_box as f64
}

/// Middle value over the bins that show the box well.
fn quantile_of(good: &[bool], first: usize, last: usize, value: &dyn Fn(usize) -> f64) -> f64 {
    middle((first..=last).filter(|&k| good[k]).map(value))
}

/// Keeps the boxes that are ducts, each once.
fn select(mut found: Vec<Found>) -> Vec<Found> {
    found.retain(|f| {
        f.length() >= MIN_LENGTH_M.max(0.8 * f.width.max(f.height))
            && f.is_solid()
            && f.covered >= 0.25
            && f.inside < 0.12
            && f.across < 0.3
            && f.width.max(f.height) < MOST_FLAT * f.width.min(f.height)
            && !f.hollow
            && !f.round
            && !f.is_low()
            && !f.is_attached()
            && !f.is_closed()
    });
    // Two ducts cannot be in the same place.
    let merit = |f: &Found| f.points as f64 * f.seen.iter().filter(|s| **s).count() as f64;
    found.sort_by(|a, b| merit(b).total_cmp(&merit(a)));
    let mut kept: Vec<Found> = vec![];
    for f in found {
        if !kept.iter().any(|k| in_same_place(&f, k)) {
            kept.push(f);
        }
    }
    kept
}

/// Whether a third of `a` or more lies in `b`.
fn in_same_place(a: &Found, b: &Found) -> bool {
    const PLACES: usize = 6;
    let axis = unit(sub(b.end, b.start));
    let side = left_of(unit([axis[0], axis[1], 0.0]));
    let a_axis = unit(sub(a.end, a.start));
    let a_side = left_of(unit([a_axis[0], a_axis[1], 0.0]));
    let mut inside = 0;
    for i in 0..PLACES * PLACES * PLACES {
        let k = [i / PLACES / PLACES, i / PLACES % PLACES, i % PLACES]
            .map(|v| (v as f64 + 0.5) / PLACES as f64);
        let p = add(a.start, mul(sub(a.end, a.start), k[0]));
        let p = add(p, mul(a_side, (k[1] - 0.5) * a.width));
        let p = add(p, [0.0, 0.0, (k[2] - 0.5) * a.height]);
        let d = sub(p, b.start);
        let t = dot(d, axis);
        let off = sub(d, mul(axis, t));
        if t > 0.0
            && t < b.length()
            && dot(off, side).abs() < b.width / 2.0
            && off[2].abs() < b.height / 2.0
        {
            inside += 1;
        }
    }
    3 * inside >= PLACES * PLACES * PLACES
}

/// From 0 to 1: how much there is to go by.
fn confidence(f: &Found) -> f64 {
    let sides = match f.seen.iter().filter(|s| **s).count() {
        0..=2 => 0.45,
        3 => 0.9,
        _ => 1.0,
    };
    let long = (f.length() / 3.0).min(1.0);
    let filled = f.filled.min(1.0);
    let flat = (1.0 - f.rms / 0.008).clamp(0.0, 1.0);
    let sum = 0.35 * sides + 0.3 * long + 0.15 * filled + 0.1 * flat + 0.1 * f.covered;
    (sum * 100.0).round() / 100.0
}

fn elements(mut found: Vec<Found>, levels: &[Level]) -> Vec<Element> {
    let level = |f: &Found| level_at(levels, (f.start[2] + f.end[2]) / 2.0);
    for f in &mut found {
        if is_backward(f.start, f.end) {
            std::mem::swap(&mut f.start, &mut f.end);
            f.seen.swap(LEFT, RIGHT);
            f.caps.swap(0, 1);
            let long = f.length();
            f.unseen = f
                .unseen
                .iter()
                .rev()
                .map(|g| [long - g[1], long - g[0]])
                .collect();
        }
    }
    found.sort_by_key(|f| (level(f), place_in_mm(f.start), place_in_mm(f.end)));
    found
        .iter()
        .enumerate()
        .map(|(i, f)| Element {
            detail: None,
            id: format!("duct-{:06}", i + 1),
            class: ItemType::Duct,
            class_confidence: None,
            level: levels.get(level(f)).map_or(String::new(), |l| l.id.clone()),
            host: None,
            kind: None,
            connects: vec![],
            parts: vec![],
            shape: Shape::Box {
                start: f.start,
                end: f.end,
                width: f.width,
                height: f.height,
                up: [0.0, 0.0, 1.0],
            },
            size: None,
            observed_faces: Some(
                [
                    (BOTTOM, "bottom"),
                    (TOP, "top"),
                    (LEFT, "left"),
                    (RIGHT, "right"),
                ]
                .iter()
                .filter(|s| f.seen[s.0])
                .map(|s| s.1.to_string())
                .collect(),
            ),
            fit: Some(Fit {
                rms: f.rms,
                inliers: f.points,
                arc_deg: None,
                confidence: confidence(f),
            }),
            unseen: f.unseen.clone(),
            review: None,
            method: METHOD.into(),
        })
        .collect()
}
