//! Stage 6: beams under a slab. Their undersides are level strips below the
//! ceiling, and their sides or their webs go up to it. Anything with air
//! above, such as a duct that was missed, is no beam.

use crate::bars::{typical, Sample, Sampled};
use crate::elements::{Element, Fit, Shape};
use crate::error::Result;
use crate::fit::{is_backward, main_directions, place_in_mm, replace, thinned, Cache, METHOD};
use crate::geom::{add, dot, length, mul, sub, unit, V3};
use crate::hung::Scene;
use crate::ingest::IngestOptions;
use crate::items::ItemType;
use crate::levels::LevelsFile;
use crate::lines::Strand;
use crate::manifest::{Manifest, WorkFolder};
use crate::measure::measure;
use crate::progress::{count, Progress};
use crate::rest::{free_points, Free};
use rayon::prelude::*;
use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::atomic::Ordering::Relaxed;

/// Lowest underside over the floor.
const LOW: f64 = 1.9;
/// Edge of the cells in which undersides are collected.
const CELL: f64 = 0.04;
/// Widths and depths of beams, and their least length.
const WIDE: [f64; 2] = [0.06, 1.0];
const DEEP: [f64; 2] = [0.13, 2.0];
const LONG: f64 = 1.2;
/// Longest stretch hidden by what hangs below.
const HIDDEN: f64 = 2.6;
/// Kinds.
const STEEL: &str = "steel";
const CONCRETE: &str = "concrete";

/// What was found.
#[derive(Clone, Debug)]
pub struct Beams {
    pub elements: Vec<Element>,
    /// Earlier ones from elsewhere were replaced and kept in this file.
    pub kept_in: Option<&'static str>,
}

/// Whether this search looks for elements of its type.
pub(crate) fn is_beam(e: &Element) -> bool {
    e.class == ItemType::Beam
}

/// Finds beams, writes them to `elements.json` in place of earlier ones and
/// marks their points in the tiles. The building has to be known.
pub fn fit_beams(work: &Path, options: &IngestOptions, progress: &Progress) -> Result<Beams> {
    let (mut found, kept_in) = replace(
        work,
        is_beam,
        options,
        progress,
        |work, manifest, others| find_beams(work, manifest, others, options, progress),
        |b| (&b.elements, &[]),
    )?;
    found.kept_in = kept_in;
    Ok(found)
}

/// Searches the thinned copy, which has to exist, and measures what it finds
/// on the full tiles.
pub fn find_beams(
    work: &WorkFolder,
    manifest: &Manifest,
    others: &[Element],
    options: &IngestOptions,
    progress: &Progress,
) -> Result<Beams> {
    let index = thinned(work, manifest, options)?;
    let levels = LevelsFile::load(&work.levels_path())?.resolved(manifest.origin_shift);
    let threads = options.thread_pool()?;
    let cache = Cache::new(work, &index, options);
    let tiles = (index.tiles.len() + manifest.tiles.len()) as u64;
    progress.tiles_total.store(tiles, Relaxed);
    let main = main_directions(&cache, &index)?;
    let scene = Scene::new(others, &levels);
    let mut strips: Vec<Strip> = vec![];
    for (i, level) in levels.iter().enumerate() {
        let next = levels.get(i + 1).map(|n| n.z_floor - 0.05);
        // Without a ceiling, there is nothing that a beam could carry.
        let Some(top) = next.or(level.z_ceiling.map(|z| z + 0.05)) else {
            continue;
        };
        progress.note(format!("{}: looking for beams", level.name));
        let heights = [level.z_floor + LOW, top];
        strips.extend(threads.install(|| {
            let free = free_points(&cache, &index, others, heights, progress)?;
            Ok::<_, crate::error::Error>(undersides(&free, &scene, &main))
        })?);
    }
    let mut probes: Vec<Sampled> = strips.iter().map(|s| Sampled::new(s.strand())).collect();
    progress.note(format!(
        "Measuring {} level strips under a ceiling",
        count(probes.len() as u64)
    ));
    measure(work, manifest, &mut probes, None, &threads, progress)?;
    let mut elements: Vec<Element> = threads.install(|| {
        let all = probes.into_par_iter().zip(&strips);
        all.filter_map(|(p, s)| beam(&scene, s, &p.settled()))
            .collect()
    });
    only_once(&mut elements);
    elements.sort_by_key(|e| {
        let (a, b) = e.shape.ends();
        (e.level.clone(), place_in_mm(a), place_in_mm(b))
    });
    for (i, e) in elements.iter_mut().enumerate() {
        e.id = format!("beam-{:06}", i + 1);
    }
    Ok(Beams {
        elements,
        kept_in: None,
    })
}

/// A level strip below a ceiling.
#[derive(Clone, Debug)]
struct Strip {
    /// Ends of the middle of the underside.
    start: V3,
    end: V3,
    wide: f64,
    /// From the underside to the ceiling.
    deep: f64,
    /// Stretches along it with points.
    seen: Vec<[f64; 2]>,
}

impl Strip {
    fn axis(&self) -> V3 {
        unit(sub(self.end, self.start))
    }

    fn long(&self) -> f64 {
        length(sub(self.end, self.start))
    }

    /// The room that the whole beam takes.
    fn strand(&self) -> Strand {
        let up = [0.0, 0.0, self.deep / 2.0];
        Strand {
            start: add(self.start, up),
            end: add(self.end, up),
            size: [self.wide + 0.06, self.deep + 0.02],
            covered: 1.0,
            clutter: 0.0,
            points: 0,
        }
    }
}

/// Heights with a level surface, by cell in a turned grid.
type Cells = HashMap<[i32; 2], Vec<f32>>;

fn undersides(free: &Free, scene: &Scene, main: &[V3]) -> Vec<Strip> {
    const LEVEL: f32 = 0.96;
    let mut points: Vec<V3> = free
        .iter()
        .flat_map(|(key, list)| {
            let corner = key.corner();
            let flat = list.iter().filter(|q| q.way()[2].abs() > LEVEL);
            flat.map(move |q| add(corner, q.offset()))
        })
        .collect();
    points.sort_by_key(|p| place_in_mm(*p));
    let mut out: Vec<Strip> = vec![];
    for axis in main.iter().take(2) {
        let axis = [axis[0], axis[1], 0.0];
        out.extend(strips(&points, axis, scene));
    }
    out
}

/// Strips along a direction.
fn strips(points: &[V3], axis: V3, scene: &Scene) -> Vec<Strip> {
    let side = [-axis[1], axis[0], 0.0];
    let mut cells: Cells = HashMap::new();
    for p in points {
        let c = [dot(*p, axis), dot(*p, side)].map(|v| (v / CELL).floor() as i32);
        let list = cells.entry(c).or_default();
        let z = p[2] as f32;
        match list.iter_mut().find(|q| (**q - z).abs() < 0.02) {
            Some(q) => *q = (*q + z) / 2.0,
            None => list.push(z),
        }
    }
    // Rows first: long lines with hardly any gaps.
    let mut rows: BTreeMap<i32, Vec<(i32, f32)>> = BTreeMap::new();
    for (c, list) in &cells {
        let row = rows.entry(c[1]).or_default();
        row.extend(list.iter().map(|z| (c[0], *z)));
    }
    let mut lines: Vec<Line> = rows
        .into_par_iter()
        .flat_map_iter(|(v, mut row)| {
            row.sort_unstable_by(|a, b| a.0.cmp(&b.0).then(a.1.total_cmp(&b.1)));
            follow(v, &row)
        })
        .collect();
    lines.sort_by_key(|l| (l.v, l.cells[0].0, (l.cells[0].1 * 1e3) as i32));
    let mut out = vec![];
    for g in beside(&lines) {
        out.extend(strip(&g, axis, side, scene));
    }
    joined(&mut out);
    out.retain(|s| s.long() >= LONG);
    out
}

/// Cells in a row at about the same height.
struct Line {
    v: i32,
    cells: Vec<(i32, f32)>,
}

impl Line {
    fn span(&self) -> [i32; 2] {
        [self.cells[0].0, self.cells[self.cells.len() - 1].0]
    }

    fn z_at(&self, u: i32) -> f32 {
        let k = self.cells.partition_point(|c| c.0 < u);
        self.cells[k.min(self.cells.len() - 1)].1
    }
}

fn follow(v: i32, row: &[(i32, f32)]) -> Vec<Line> {
    const GAP: i32 = 6;
    const STEP: f32 = 0.012;
    const LEAST: usize = 12;
    let mut open: Vec<Line> = vec![];
    let mut done: Vec<Line> = vec![];
    for &(u, z) in row {
        let (old, still): (Vec<Line>, Vec<Line>) =
            open.into_iter().partition(|l| u - l.span()[1] > GAP);
        done.extend(old);
        open = still;
        let near = |l: &&mut Line| {
            let (at, last) = l.cells[l.cells.len() - 1];
            at < u && (z - last).abs() < STEP
        };
        match open.iter_mut().find(near) {
            Some(l) => l.cells.push((u, z)),
            None => open.push(Line {
                v,
                cells: vec![(u, z)],
            }),
        }
    }
    done.extend(open);
    done.retain(|l| {
        let [a, b] = l.span();
        l.cells.len() >= LEAST && 2 * l.cells.len() as i32 > b - a
    });
    done
}

/// Lines that lie side by side at the same height.
fn beside(lines: &[Line]) -> Vec<Vec<&Line>> {
    let mut group: Vec<usize> = (0..lines.len()).collect();
    fn root(group: &mut [usize], mut i: usize) -> usize {
        while group[i] != i {
            group[i] = group[group[i]];
            i = group[i];
        }
        i
    }
    for i in 0..lines.len() {
        let from = lines.partition_point(|l| l.v <= lines[i].v);
        for j in from..lines.len() {
            if lines[j].v > lines[i].v + 1 {
                break;
            }
            let (a, b) = (lines[i].span(), lines[j].span());
            let (lo, hi) = (a[0].max(b[0]), a[1].min(b[1]));
            // Most of the shorter one, or a crossing beam would connect all.
            let short = (a[1] - a[0]).min(b[1] - b[0]);
            let u = (lo + hi) / 2;
            if 10 * (hi - lo) > 7 * short && (lines[i].z_at(u) - lines[j].z_at(u)).abs() < 0.015 {
                let (a, b) = (root(&mut group, i), root(&mut group, j));
                group[a.max(b)] = a.min(b);
            }
        }
    }
    let mut groups: BTreeMap<usize, Vec<&Line>> = BTreeMap::new();
    for (i, l) in lines.iter().enumerate() {
        groups.entry(root(&mut group, i)).or_default().push(l);
    }
    groups.into_values().collect()
}

fn strip(lines: &[&Line], axis: V3, side: V3, scene: &Scene) -> Option<Strip> {
    let longest = lines.iter().map(|l| l.cells.len()).max()?;
    // Outer rows are only partly on it.
    let own: Vec<&&Line> = lines
        .iter()
        .filter(|l| 3 * l.cells.len() > longest)
        .collect();
    let (lo, hi) = (own.first()?.v, own.last()?.v);
    let wide = f64::from(hi - lo + 1) * CELL;
    if wide > WIDE[1] + 2.0 * CELL {
        return None;
    }
    let span = |i: usize| own.iter().map(move |l| l.span()[i]);
    let (from, to) = (span(0).min()?, span(1).max()? + 1);
    let mut on = vec![false; (to - from) as usize];
    for (u, _) in own.iter().flat_map(|l| &l.cells) {
        on[(u - from) as usize] = true;
    }
    let seen = stretches(&on);
    // Height at both ends, as it may slope.
    let mut heights: Vec<(f64, f64)> = own
        .iter()
        .flat_map(|l| &l.cells)
        .map(|c| (f64::from(c.0), f64::from(c.1)))
        .collect();
    heights.sort_by(|a, b| a.0.total_cmp(&b.0));
    let (z0, slope) = line_through(&heights)?;
    // The direction is only about right, so it may drift across the rows.
    let mut off: BTreeMap<i32, (f64, f64)> = BTreeMap::new();
    for (v, u) in (own.iter()).flat_map(|l| l.cells.iter().map(|c| (l.v, c.0))) {
        let sum = off.entry(u).or_default();
        sum.0 += f64::from(v) + 0.5;
        sum.1 += 1.0;
    }
    let off: Vec<(f64, f64)> = off
        .into_iter()
        .map(|(u, (sum, n))| (f64::from(u), sum / n))
        .collect();
    let (v0, drift) = fitted(&off);
    let at = |u: i32| {
        let v = (v0 + drift * f64::from(u)) * CELL;
        let flat = add(mul(axis, f64::from(u) * CELL), mul(side, v));
        [flat[0], flat[1], z0 + slope * f64::from(u)]
    };
    let mut s = Strip {
        start: at(from),
        end: at(to),
        wide,
        deep: 0.0,
        seen,
    };
    s.deep = depth(&s, scene)?;
    Some(s)
}

/// Stretches of cells that are on, in meters.
fn stretches(on: &[bool]) -> Vec<[f64; 2]> {
    let mut out: Vec<[f64; 2]> = vec![];
    for (k, _) in on.iter().enumerate().filter(|(_, v)| **v) {
        let (a, b) = (k as f64 * CELL, (k + 1) as f64 * CELL);
        match out.last_mut() {
            Some(l) if a - l[1] < 0.15 => l[1] = b,
            _ => out.push([a, b]),
        }
    }
    out
}

/// Value at 0 and slope of the line with the least squares.
fn fitted(points: &[(f64, f64)]) -> (f64, f64) {
    let n = (points.len() as f64).max(1.0);
    let mean = |f: &dyn Fn(&(f64, f64)) -> f64| points.iter().map(f).sum::<f64>() / n;
    let (u, v) = (mean(&|p| p.0), mean(&|p| p.1));
    let uu = mean(&|p| (p.0 - u).powi(2));
    let slope = mean(&|p| (p.0 - u) * (p.1 - v)) / uu.max(1e-9);
    (v - slope * u, slope)
}

/// Value at 0 and slope, by the medians of both ends.
fn line_through(points: &[(f64, f64)]) -> Option<(f64, f64)> {
    let third = points.len().div_ceil(3);
    let middle = |part: &[(f64, f64)]| {
        let mut z: Vec<f64> = part.iter().map(|p| p.1).collect();
        z.sort_by(f64::total_cmp);
        let u = part.iter().map(|p| p.0).sum::<f64>() / part.len() as f64;
        (u, z[z.len() / 2])
    };
    let (a, b) = (
        middle(points.get(..third)?),
        middle(points.get(points.len() - third..)?),
    );
    let slope = if b.0 - a.0 > 5.0 {
        (b.1 - a.1) / (b.0 - a.0)
    } else {
        0.0
    };
    // Less than the noise is level.
    let slope = if (b.1 - a.1).abs() < 0.006 {
        0.0
    } else {
        slope
    };
    let z = if slope == 0.0 { (a.1 + b.1) / 2.0 } else { a.1 };
    Some((z - slope * a.0, slope))
}

/// From the underside to the ceiling, by places beside it.
fn depth(s: &Strip, scene: &Scene) -> Option<f64> {
    let axis = s.axis();
    let side = [-axis[1], axis[0], 0.0];
    let n = (s.long() / 0.5).ceil().max(3.0) as usize;
    let mut found = vec![];
    for k in 0..n {
        let p = add(s.start, mul(axis, (k as f64 + 0.5) / n as f64 * s.long()));
        for off in [-1.0, 1.0] {
            let beside = add(p, mul(side, off * (s.wide / 2.0 + 0.15)));
            found.extend(scene.above(beside).map(|a| a.0));
        }
    }
    if 3 * found.len() < 2 * n {
        return None;
    }
    found.sort_by(f64::total_cmp);
    let deep = found[found.len() / 2];
    (DEEP[0] - 0.02..DEEP[1]).contains(&deep).then_some(deep)
}

/// Strips that go on behind something that hides them.
fn joined(strips: &mut Vec<Strip>) {
    strips.sort_by(|a, b| b.long().total_cmp(&a.long()));
    let mut i = 0;
    while i < strips.len() {
        let a = strips[i].clone();
        let axis = a.axis();
        let place = |p: V3| {
            let d = sub(p, a.start);
            let t = dot(d, axis);
            (t, length(sub(d, mul(axis, t))))
        };
        let next = (i + 1..strips.len()).find(|&k| {
            let b = &strips[k];
            let ((s, x), (t, y)) = (place(b.start), place(b.end));
            let gap = (s - a.long()).max(-t).max(0.0);
            x < 0.05 && y < 0.05 && gap < HIDDEN && (a.wide - b.wide).abs() < 0.09
        });
        let Some(k) = next else {
            i += 1;
            continue;
        };
        let b = strips.remove(k);
        let from = place(b.start).0;
        let lo = from.min(0.0);
        let hi = place(b.end).0.max(a.long());
        let mut seen: Vec<[f64; 2]> = a
            .seen
            .iter()
            .map(|r| r.map(|v| v - lo))
            .chain(b.seen.iter().map(|r| r.map(|v| v + from - lo)))
            .collect();
        seen.sort_by(|a, b| a[0].total_cmp(&b[0]));
        let mut merged: Vec<[f64; 2]> = vec![];
        for r in seen {
            match merged.last_mut() {
                Some(l) if r[0] - l[1] < 0.15 => l[1] = l[1].max(r[1]),
                _ => merged.push(r),
            }
        }
        strips[i] = Strip {
            start: add(a.start, mul(axis, lo)),
            end: add(a.start, mul(axis, hi)),
            seen: merged,
            ..a
        };
    }
}

/// The middle value.
fn median(values: impl Iterator<Item = f64>) -> Option<f64> {
    let mut v: Vec<f64> = values.collect();
    v.sort_by(f64::total_cmp);
    v.get(v.len() / 2).copied()
}

/// Looks at a cut through the strip and what is above it.
fn beam(scene: &Scene, s: &Strip, probe: &Sampled) -> Option<Element> {
    let parts = probe.parts();
    // Heights from the underside, and places across.
    let low = -s.deep / 2.0;
    let all = || parts.iter().flatten();
    let up = |p: &Sample| f64::from(p.at[1]) - low;
    let base = median(all().map(up).filter(|z| z.abs() < 0.015))?;
    let under = |p: &&Sample| (up(p) - base).abs() < 0.006;
    let q = |v: &[f64], s: f64| v[((v.len() - 1) as f64 * s).round() as usize];
    // The middle of the underside may still drift to one side.
    let centers: Vec<(f64, f64)> = parts
        .iter()
        .enumerate()
        .filter_map(|(k, part)| {
            let own = part.iter().filter(under).map(|p| f64::from(p.at[0]));
            let mut own: Vec<f64> = own.collect();
            own.sort_by(f64::total_cmp);
            let t = (k as f64 + 0.5) * probe.part_length();
            (own.len() >= 20).then(|| (t, (q(&own, 0.02) + q(&own, 0.98)) / 2.0))
        })
        .collect();
    let (c0, drift) = if centers.len() >= 4 {
        fitted(&centers)
    } else {
        (median(centers.iter().map(|c| c.1))?, 0.0)
    };
    let x = |p: &Sample| f64::from(p.at[0]) - c0 - drift * f64::from(p.t);
    let mut across: Vec<f64> = all().filter(under).map(x).collect();
    if across.len() < 40 {
        return None;
    }
    across.sort_by(f64::total_cmp);
    let mut edge = [q(&across, 0.004), q(&across, 0.996)];
    // Above the underside, away from its edges and from the ceiling.
    let above = |p: &&Sample| {
        let z = up(p) - base;
        z > 0.03 && z < s.deep - base - 0.02
    };
    let middle = (edge[0] + edge[1]) / 2.0;
    let half = (edge[1] - edge[0]) / 2.0;
    let near_web = |p: &&Sample| (x(p) - middle).abs() < (0.3 * half).clamp(0.012, 0.03);
    let first = edge;
    let near_edge = |i: usize| move |p: &&Sample| (x(p) - first[i]).abs() < 0.015;
    let n = parts.len();
    let step = 0.05;
    let bins = ((s.deep - 0.05) / step).ceil().max(1.0) as usize;
    // Pieces of a part along the beam.
    const ALONG: usize = 5;
    // Parts in which a side goes all the way up.
    let tall = |own: &dyn Fn(&&Sample) -> bool| {
        let is_tall = |part: &&Vec<Sample>| {
            let mut on = vec![0u32; bins];
            let mut along = [false; ALONG];
            for p in part.iter().filter(above).filter(|p| own(p)) {
                on[(((up(p) - base - 0.03) / step) as usize).min(bins - 1)] += 1;
                let share = (f64::from(p.t) / probe.part_length()).fract();
                along[((share * ALONG as f64) as usize).min(ALONG - 1)] = true;
            }
            // The stems of lights in a row are in one place each.
            if along.iter().filter(|a| **a).count() < 3 {
                return false;
            }
            let full = on.iter().filter(|c| **c > 0).count();
            // The upper end tells it from a box that hangs.
            10 * full >= 6 * bins && on[bins - 1] + on[bins.saturating_sub(2)] > 0
        };
        parts.iter().filter(is_tall).count()
    };
    let web = tall(&near_web);
    // Along a wall, the wall is no side of a beam.
    let is_wall = |off: f64| {
        let wall = |e: usize| scene.others[e].class != ItemType::Wall;
        let on = |k: &usize| {
            let t = (*k as f64 + 0.5) / 5.0 * probe.length();
            let p = probe.place(t, [c0 + drift * t + off, 0.0]);
            scene.surfaces.nearest(p, 0.035, wall).is_some()
        };
        (0..5).filter(on).count() >= 3
    };
    let web = if is_wall(middle) { 0 } else { web };
    let sides = [0, 1].map(|i| {
        if is_wall(edge[i]) {
            0
        } else {
            tall(&near_edge(i))
        }
    });
    let best = sides[0].max(sides[1]);
    // In between, there is nothing inside of a solid beam.
    let steel = web > best;
    let shown = web.max(best) as f64 / n as f64;
    if shown < 0.3 || web.max(best) < 2 {
        return None;
    }
    if steel {
        let places = all().map(|p| ((x(p) - middle).abs(), up(p) - base));
        // Conduits over each other also look like a web.
        let not_line =
            |e: usize| !matches!(scene.others[e].class, ItemType::Pipe | ItemType::Conduit);
        let on_line = |k: &usize| {
            let t = (*k as f64 + 0.5) / 5.0 * probe.length();
            let up = low + base + (s.deep - base) * 0.5;
            let p = probe.place(t, [c0 + drift * t + middle, up]);
            scene.surfaces.nearest(p, 0.06, not_line).is_some()
        };
        let lines = (0..5).filter(on_line).count();
        if shown < 0.5 || lines >= 2 || !has_flange(places, half) {
            return None;
        }
    }
    if !steel {
        // The sides are flat, so they tell the edges best.
        for i in 0..2 {
            if 4 * sides[i] > n {
                let flat = median(all().filter(above).filter(near_edge(i)).map(x));
                edge[i] = flat.unwrap_or(edge[i]);
            }
        }
    }
    let wide = edge[1] - edge[0];
    let deep = s.deep - base;
    let sized = (WIDE[0]..WIDE[1]).contains(&wide) && (DEEP[0]..DEEP[1]).contains(&deep);
    if !sized || s.long() < 2.0 && deep < 0.3 || s.long() < 1.2 * wide || deep > 6.0 * wide {
        return None;
    }
    // A light or a tray right under the slab.
    let rgb = typical(all().filter(under).map(|p| p.rgb));
    if deep < 0.2 && (rgb.iter().all(|c| *c > 244) || s.long() < 3.0) {
        return None;
    }
    let center = (edge[0] + edge[1]) / 2.0;
    let at = |t: f64, up: f64| probe.place(t, [c0 + drift * t + center, low + base + up]);
    let long = probe.length();
    let turned = is_backward(at(0.0, 0.0), at(long, 0.0));
    let ends = |up: f64| {
        let (a, b) = (at(0.0, up), at(long, up));
        if turned {
            (b, a)
        } else {
            (a, b)
        }
    };
    let bar = |up: f64, width: f64, height: f64| {
        let (start, end) = ends(up);
        let axis = unit(sub(end, start));
        Shape::Box {
            start,
            end,
            width,
            height,
            up: crate::lines::frame(axis).1,
        }
    };
    let mut faces = vec!["bottom"];
    let (shape, body) = if steel {
        let own: Vec<f64> = all()
            .filter(above)
            .filter(|p| (x(p) - middle).abs() < (0.3 * half).clamp(0.012, 0.03))
            .map(|p| x(p) - center)
            .collect();
        let (left, right): (Vec<f64>, Vec<f64>) = own.iter().partition(|v| **v < 0.0);
        let both = left.len().min(right.len()) * 5 > own.len();
        let web = match (median(left.into_iter()), median(right.into_iter())) {
            (Some(a), Some(b)) if both => (b - a).clamp(0.004, 0.03),
            _ => 0.01,
        };
        // The edges of the lower flange tell how thick it is.
        let edges = all().filter(|p| {
            let off = (x(p) - center).abs() - wide / 2.0;
            off.abs() < 0.004 && up(p) - base < 0.05 && up(p) - base > 0.003
        });
        let mut edges: Vec<f64> = edges.map(|p| up(p) - base).collect();
        edges.sort_by(f64::total_cmp);
        let flange = if edges.len() >= 30 {
            q(&edges, 0.9).clamp(0.006, 0.045)
        } else {
            0.012
        };
        let parts = vec![
            bar(flange / 2.0, wide, flange),
            bar(deep - flange / 2.0, wide, flange),
        ];
        faces.push("web");
        (bar(deep / 2.0, web, deep), parts)
    } else {
        let names = if turned {
            ["right", "left"]
        } else {
            ["left", "right"]
        };
        faces.extend((0..2).filter(|i| 4 * sides[*i] > n).map(|i| names[i]));
        (bar(deep / 2.0, wide, deep), vec![])
    };
    let off: Vec<f64> = all().filter(under).map(|p| up(p) - base).collect();
    let rms = (off.iter().map(|v| v * v).sum::<f64>() / off.len() as f64).sqrt();
    let mut unseen = vec![];
    let mut last = 0.0;
    for r in s.seen.iter().chain([&[long, long]]) {
        if r[0] - last > 0.3 {
            unseen.push([last, r[0].min(long)]);
        }
        last = r[1];
    }
    if turned {
        unseen = unseen
            .iter()
            .rev()
            .map(|[a, b]| [long - b, long - a])
            .collect();
    }
    let hidden: f64 = unseen.iter().map(|[a, b]| b - a).sum();
    let point = at(long / 2.0, 0.0);
    let hung = scene.above(at(long / 2.0, 0.01)).is_some_and(|a| a.1);
    let full = (1.0 - hidden / long).clamp(0.0, 1.0);
    let confidence = 0.45 + 0.25 * shown + 0.2 * full + 0.1 * (long / 3.0).min(1.0);
    // Below a hung ceiling it may be a box of drywall around something else.
    let clear = if hung {
        0.55
    } else {
        (0.6 + 0.4 * shown).min(0.97)
    };
    let round = |v: f64| (v * 100.0).round() / 100.0;
    Some(Element {
        detail: None,
        id: String::new(),
        class: ItemType::Beam,
        class_confidence: Some(round(clear)),
        level: scene.level(point),
        host: None,
        connects: vec![],
        kind: Some(if steel { STEEL } else { CONCRETE }.into()),
        shape,
        parts: body,
        size: None,
        observed_faces: Some(faces.into_iter().map(Into::into).collect()),
        fit: Some(Fit {
            rms,
            inliers: all().count() as u64,
            arc_deg: None,
            confidence: round(confidence),
        }),
        unseen,
        method: METHOD.into(),
        review: None,
    })
}

/// Whether the underside is flat up to its edges, with nothing beside them.
/// That of a pipe right under a slab is round. `places` are the distances from
/// the middle and the heights over the underside.
fn has_flange(places: impl Iterator<Item = (f64, f64)>, half: f64) -> bool {
    /// How far the edges may be over the middle.
    const FLAT: f64 = 0.0025;
    /// Share of points beside the edges.
    const BESIDE: f64 = 0.02;
    let (mut inner, mut outer) = (vec![], vec![]);
    let (mut own, mut beside) = (0, 0);
    for (off, z) in places {
        let share = off / half;
        if share < 1.0 && z.abs() < 0.02 {
            own += usize::from(z.abs() < 0.006);
            if share < 0.3 {
                inner.push(z);
            } else if share > 0.7 {
                outer.push(z);
            }
        }
        let near = (0.004..0.03).contains(&(off - half));
        beside += usize::from(near && (-0.01..0.05).contains(&z));
    }
    let level = match (median(inner.into_iter()), median(outer.into_iter())) {
        (Some(a), Some(b)) => (b - a).abs() < FLAT,
        _ => false,
    };
    level && (beside as f64) < BESIDE * own as f64
}

/// Wide short pieces can be found along both directions.
fn only_once(elements: &mut Vec<Element>) {
    let long = |e: &Element| e.shape.length();
    elements.sort_by(|a, b| long(b).total_cmp(&long(a)));
    let mut k = 0;
    while k < elements.len() {
        let (s, e) = elements[k].shape.ends();
        let p = mul(add(s, e), 0.5);
        let inside = elements[..k].iter().any(|o| {
            let (a, b) = o.shape.ends();
            let axis = unit(sub(b, a));
            let d = sub(p, a);
            let t = dot(d, axis);
            let off = sub(d, mul(axis, t));
            let wide = o.parts.first().unwrap_or(&o.shape).reach();
            (0.0..length(sub(b, a))).contains(&t)
                && off[0].hypot(off[1]) < wide
                && off[2].abs() < 0.1
                && dot(axis, unit(sub(e, s))).abs() < 0.9
        });
        if inside {
            elements.remove(k);
        } else {
            k += 1;
        }
    }
}
