//! Conduits side by side, as they hang on racks and run under slabs. A line
//! search finds a whole row as one flat thing. From below, each of them shows
//! as an arc, so the lower side of the section tells where they are.

use crate::bars::{typical, Bar, Sampled};
use crate::geom::{add, mul, V3};
use crate::lines::frame;
use rayon::prelude::*;

/// Half diameters, and the steps in which they are tried.
const RADIUS: [f64; 2] = [0.008, 0.06];
const FINER: f64 = 0.0015;
/// Cells across.
const CELL: f64 = 0.0025;
/// Parts that are looked at together.
const PARTS: usize = 3;
/// Shorter ones are left out.
const SHORTEST: f64 = 1.0;

/// An arc in a section.
#[derive(Clone, Copy, Debug)]
struct Arc {
    at: [f64; 2],
    radius: f64,
    /// Mean distance of the points around it.
    off: f64,
    points: usize,
}

/// One conduit along the row.
struct Track {
    arcs: Vec<(usize, Arc)>,
    /// How far it leads sideways at its end.
    turn: f64,
}

/// The conduits of a row, or an empty list if it is not one, and the share of
/// the points that arcs explain.
pub(crate) fn conduits(s: &Sampled) -> (Vec<Bar>, f64) {
    let width = s.size()[0] + 0.02;
    let parts = s.parts();
    let long = PARTS as f64 * s.part_length();
    let windows: Vec<Vec<[f64; 3]>> = (0..parts.len().div_ceil(PARTS))
        .map(|w| {
            let own = parts.iter().skip(w * PARTS).take(PARTS).flatten();
            let from = (w as f64 + 0.5) * long;
            own.map(|s| [f64::from(s.t) - from, s.at[0].into(), s.at[1].into()])
                .collect()
        })
        .collect();
    let windows: Vec<(f64, Vec<Arc>, f64)> = (windows.into_par_iter())
        .map(|w| {
            let turn = turn(&w, width);
            let points: Vec<[f64; 2]> = w.iter().map(|p| [p[1] - turn * p[0], p[2]]).collect();
            let arcs = arcs(&points, width);
            let on = |p: &&[f64; 2]| {
                let off = |a: &Arc| (p[0] - a.at[0]).hypot(p[1] - a.at[1]) - a.radius;
                arcs.iter().any(|a| off(a).abs() < 0.005)
            };
            let share = points.iter().filter(on).count() as f64 / points.len().max(1) as f64;
            (turn, arcs, share)
        })
        .collect();
    let explained = windows.iter().map(|w| w.2).sum::<f64>() / windows.len().max(1) as f64;
    // On from window to window.
    let mut tracks: Vec<Track> = vec![];
    for (w, (turn, arcs, _)) in windows.iter().enumerate() {
        let mut used = vec![false; arcs.len()];
        for t in &mut tracks {
            let Some((before, last)) = t.arcs.last().copied() else {
                continue;
            };
            if w - before > 2 || (turn - t.turn).abs() > 0.02 {
                continue;
            }
            let x = last.at[0] + (turn + t.turn) / 2.0 * (w - before) as f64 * long;
            let apart = |a: &Arc| (a.at[0] - x).hypot(a.at[1] - last.at[1]);
            let same = |a: &Arc| {
                apart(a) < 0.015 && (a.radius - last.radius).abs() < 0.3 * last.radius.max(0.012)
            };
            let next = (0..arcs.len()).filter(|&k| !used[k] && same(&arcs[k]));
            if let Some(k) = next.min_by(|a, b| apart(&arcs[*a]).total_cmp(&apart(&arcs[*b]))) {
                used[k] = true;
                t.arcs.push((w, arcs[k]));
                t.turn = *turn;
            }
        }
        let new = (0..arcs.len()).filter(|&k| !used[k]);
        tracks.extend(new.map(|k| Track {
            arcs: vec![(w, arcs[k])],
            turn: *turn,
        }));
    }
    let bars: Vec<Bar> = tracks.iter().flat_map(|t| t.bars(s)).collect();
    // One alone is no row, unless it is a part of something wider: then
    // nothing else tells about it.
    let inside = |b: &Bar| b.size[0] < 0.75 * s.size()[0] && b.length() > 2.0 * long;
    let beside = |a: &Bar| {
        let near = |b: &Bar| {
            let d = crate::geom::sub(b.start, a.start);
            let along = crate::geom::dot(d, a.axis());
            let off = crate::geom::sub(d, mul(a.axis(), along));
            let off = crate::geom::length(off);
            let over = a.length().min(along + b.length()) - along.max(0.0);
            off > 0.01 && off < 0.25 && over > 0.5 * a.length().min(b.length())
        };
        bars.iter().any(near)
    };
    let kept = bars.iter().filter(|b| beside(b) || inside(b));
    (kept.cloned().collect(), explained)
}

/// How far the conduits lead sideways, along the box that they are in. With the
/// right direction, all points at one place across are about equally high.
/// Points come as their place along, across and in height.
fn turn(points: &[[f64; 3]], width: f64) -> f64 {
    const MOST: usize = 1500;
    const WIDE: f64 = 0.005;
    /// Bends show up as two directions in one box.
    const FAR: f64 = 0.32;
    let n = ((width + 2.0 * FAR) / WIDE).ceil() as usize + 2;
    let mut cells = vec![[0.0f64; 3]; n];
    let mut spread = |turn: f64| -> f64 {
        cells.fill([0.0; 3]);
        for p in points.iter().step_by(points.len() / MOST + 1) {
            let x = (p[1] - turn * p[0] + width / 2.0 + FAR) / WIDE;
            if let Some(c) = cells.get_mut(x.max(0.0) as usize) {
                c[0] += 1.0;
                c[1] += p[2];
                c[2] += p[2] * p[2];
            }
        }
        let used = cells.iter().filter(|c| c[0] > 0.0);
        let sum: f64 = used.map(|c| c[2] - c[1] * c[1] / c[0]).sum();
        sum * (1.0 + 0.5 * turn.abs())
    };
    let mut best = |around: f64, step: f64, n: i32| {
        let all = (-n..=n).map(|k| around + f64::from(k) * step);
        let all = all.map(|t| (spread(t), t));
        all.min_by(|a, b| a.0.total_cmp(&b.0)).map_or(0.0, |b| b.1)
    };
    let first = best(0.0, 0.006, (FAR / 0.006) as i32);
    best(first, 0.001, 6)
}

impl Track {
    /// The stretches where the conduit shows.
    fn bars(&self, s: &Sampled) -> Vec<Bar> {
        let mut radii: Vec<f64> = self.arcs.iter().map(|a| a.1.radius).collect();
        radii.sort_by(f64::total_cmp);
        let radius = radii[radii.len() / 2];
        // The line through the middles.
        let long = s.part_length();
        let at = |w: usize| (w as f64 + 0.5) * PARTS as f64 * long;
        let n = self.arcs.len() as f64;
        let t = self.arcs.iter().map(|a| at(a.0)).sum::<f64>() / n;
        let tt: f64 = self.arcs.iter().map(|a| (at(a.0) - t).powi(2)).sum();
        let alone = [self.turn, 0.0];
        let line = [0, 1].map(|i| {
            let mean = self.arcs.iter().map(|a| a.1.at[i]).sum::<f64>() / n;
            let slope: f64 = self.arcs.iter().map(|a| (at(a.0) - t) * a.1.at[i]).sum();
            (mean, if tt > 1e-6 { slope / tt } else { alone[i] })
        });
        let center = |x: f64| line.map(|(mean, slope)| mean + slope * (x - t));
        // Points on it, and those that should be on it but are not.
        const STEP: f64 = 0.1;
        let steps = (s.length() / STEP).ceil() as usize + 1;
        let mut shown = vec![[0u32; 2]; steps];
        let first = self.arcs[0].0.saturating_sub(1) * PARTS;
        let count = (self.arcs.len() + 2 + self.arcs[self.arcs.len() - 1].0) * PARTS;
        let mut sums = vec![(0.0, 0u64); steps];
        let mut colors = vec![];
        for q in s.parts().iter().skip(first).take(count).flatten() {
            let x = f64::from(q.t);
            let c = center(x);
            let d = [0, 1].map(|i| f64::from(q.at[i]) - c[i]);
            if d[0].abs() > 0.85 * radius || d[1].abs() > 1.6 * radius {
                continue;
            }
            let k = ((x.max(0.0) / STEP) as usize).min(steps - 1);
            let off = d[0].hypot(d[1]) - radius;
            if off.abs() < 0.007 && d[1] < 0.0 {
                shown[k][0] += 1;
                sums[k].0 += off * off;
                sums[k].1 += 1;
                colors.push(q.rgb);
            } else {
                shown[k][1] += 1;
            }
        }
        let mut sorted: Vec<u32> = shown.iter().map(|n| n[0]).filter(|n| *n > 0).collect();
        sorted.sort_unstable();
        let Some(usual) = sorted.get(sorted.len() / 2).copied() else {
            return vec![];
        };
        let enough = |k: usize| {
            let [on, off] = shown[k].map(f64::from);
            on >= (0.3 * f64::from(usual)).max(2.0) && on > 1.2 * off
        };
        // Struts and couplings hide a little of it, but not more.
        const GAP: usize = 5;
        let places: Vec<usize> = (0..steps).filter(|&k| enough(k)).collect();
        let rgb = typical(colors.into_iter());
        let mut out = vec![];
        for run in places.chunk_by(|a, b| b - a <= GAP) {
            let (a, b) = (run[0], run[run.len() - 1] + 1);
            let (from, to) = (a as f64 * STEP, (b as f64 * STEP).min(s.length()));
            let share = run.len() as f64 / (b - a) as f64;
            if to - from < SHORTEST || share < 0.7 {
                continue;
            }
            let (sum, points) = (sums[a..b].iter()).fold((0.0, 0), |t, q| (t.0 + q.0, t.1 + q.1));
            let place = |x: f64| -> V3 { s.place(x, center(x)) };
            out.push(Bar {
                start: place(from),
                end: place(to),
                size: [2.0 * radius; 2],
                radius: Some(radius),
                rms: (sum / points.max(1) as f64).sqrt(),
                arc_deg: 150.0,
                sides: [true, true, true, false],
                points,
                bright: 0.0,
                clutter: 1.0 - share,
                across: vec![],
                rgb,
                outside: [0.0; 2],
            });
        }
        out
    }
}

/// Arcs that explain the lower side of a section best.
fn arcs(points: &[[f64; 2]], width: f64) -> Vec<Arc> {
    const LEAST: usize = 3;
    /// Costs of a cell that belongs to nothing, and of one more arc.
    const LOOSE: f64 = 1.6;
    const ONE: f64 = 3.0;
    let n = (width / CELL).ceil() as usize;
    let mut cells: Vec<Vec<f64>> = vec![vec![]; n];
    for p in points {
        let k = (p[0] + width / 2.0) / CELL;
        if k >= 0.0 && (k as usize) < n {
            cells[k as usize].push(p[1]);
        }
    }
    // What crosses below or lies above does not count.
    let low: Vec<Option<f64>> = cells
        .iter_mut()
        .map(|c| {
            c.sort_by(f64::total_cmp);
            (c.len() >= LEAST).then(|| c[c.len() * 2 / 5])
        })
        .collect();
    let x = |k: usize| (k as f64 + 0.5) * CELL - width / 2.0;
    // An arc over the cells from `a` on.
    let arc = |a: usize, count: usize| -> Option<(f64, [f64; 2], f64)> {
        let radius = count as f64 * CELL / 2.0;
        let middle = a as f64 * CELL + radius - width / 2.0;
        let own = (a..a + count).filter_map(|k| Some((x(k) - middle, low[k]?)));
        let own: Vec<(f64, f64)> = own.collect();
        if own.len() * 10 < count * 7 {
            return None;
        }
        let flat = own.iter().filter(|p| p.0.abs() < 0.8 * radius);
        let mut high: Vec<f64> = flat
            .map(|p| p.1 + (radius * radius - p.0 * p.0).sqrt())
            .collect();
        if high.len() < 4 {
            return None;
        }
        high.sort_by(f64::total_cmp);
        let y = high[high.len() / 2];
        let off = |p: &(f64, f64)| (p.0.hypot(p.1 - y) - radius).abs().min(0.008);
        let sum: f64 = own.iter().map(off).sum();
        let empty = (count - own.len()) as f64;
        Some((
            sum / 0.0025 + 0.8 * empty + ONE,
            [middle, y],
            sum / own.len() as f64,
        ))
    };
    let counts: Vec<usize> = {
        let most = (RADIUS[1] - RADIUS[0]) / FINER;
        let radius = |k: usize| RADIUS[0] + k as f64 * FINER;
        let mut all: Vec<usize> = (0..=most as usize)
            .map(|k| (2.0 * radius(k) / CELL).round() as usize)
            .collect();
        all.dedup();
        all
    };
    let mut best: Vec<(f64, Option<(usize, Arc)>)> = vec![(0.0, None)];
    for end in 1..=n {
        let skip = if low[end - 1].is_some() { LOOSE } else { 0.0 };
        let mut now = (best[end - 1].0 + skip, None);
        for &count in counts.iter().filter(|c| **c <= end) {
            let Some((cost, at, off)) = arc(end - count, count) else {
                continue;
            };
            let sum = best[end - count].0 + cost;
            if sum < now.0 {
                let radius = count as f64 * CELL / 2.0;
                now = (
                    sum,
                    Some((
                        count,
                        Arc {
                            at,
                            radius,
                            off,
                            points: 0,
                        },
                    )),
                );
            }
        }
        best.push(now);
    }
    let mut found = vec![];
    let mut end = n;
    while end > 0 {
        match best[end].1 {
            Some((count, arc)) => {
                found.push(arc);
                end -= count;
            }
            None => end -= 1,
        }
    }
    found.reverse();
    let mut found: Vec<Arc> = found
        .into_iter()
        .filter(|a| a.off < 0.004)
        .filter_map(|a| refined(points, a))
        .collect();
    let counts: Vec<usize> = cells.iter().map(Vec::len).collect();
    let more = slivers(&counts, &low, width);
    found.retain(|a| !more.iter().any(|b| touch(a, b)));
    found.extend(more);
    found.sort_by(|a, b| a.at[0].total_cmp(&b.at[0]));
    found
}

fn touch(a: &Arc, b: &Arc) -> bool {
    (a.at[0] - b.at[0]).abs() < 0.8 * (a.radius + b.radius)
}

/// Pipes right above a scanner show little more than their lowest part: flat
/// slivers with gaps between them. Only several of them side by side count.
fn slivers(counts: &[usize], low: &[Option<f64>], width: f64) -> Vec<Arc> {
    const WIDE: [f64; 2] = [0.012, 0.075];
    let n = counts.len();
    let mut full: Vec<usize> = counts.iter().copied().filter(|c| *c > 0).collect();
    if full.len() < 8 {
        return vec![];
    }
    full.sort_unstable();
    let limit = 0.4 * full[full.len() * 3 / 4] as f64;
    let smooth = |k: usize| {
        let at = |k: usize| counts.get(k).copied().unwrap_or(0) as f64;
        (at(k.wrapping_sub(1)) + 2.0 * at(k) + at(k + 1)) / 4.0
    };
    let on: Vec<bool> = (0..n).map(|k| smooth(k) >= limit).collect();
    let mut all: Vec<Arc> = vec![];
    let mut k = 0;
    while k < n {
        if !on[k] {
            k += 1;
            continue;
        }
        let from = k;
        while k < n && on[k] {
            k += 1;
        }
        let wide = (k - from) as f64 * CELL;
        // Free on both sides, for two cells at least.
        let free = |a: usize, b: usize| (a..b).all(|i| !on.get(i).copied().unwrap_or(false));
        if !(WIDE[0]..WIDE[1]).contains(&wide)
            || !free(from.saturating_sub(2), from)
            || !free(k, k + 2)
        {
            continue;
        }
        let mut z: Vec<f64> = low[from..k].iter().flatten().copied().collect();
        if z.len() < 4 {
            continue;
        }
        z.sort_by(f64::total_cmp);
        let part = |q: f64| z[((z.len() - 1) as f64 * q).round() as usize];
        if part(0.9) - part(0.1) > 0.3 * wide {
            continue;
        }
        let radius = wide / 2.0;
        let x = (from as f64 + (k - from) as f64 / 2.0) * CELL - width / 2.0;
        all.push(Arc {
            at: [x, part(0.2) + radius],
            radius,
            off: 0.003,
            points: counts[from..k].iter().sum(),
        });
    }
    let alike = |a: &Arc, b: &Arc| {
        let apart = (a.at[0] - b.at[0]).abs();
        let bottom = |a: &Arc| a.at[1] - a.radius;
        apart < 0.2
            && (a.radius / b.radius).ln().abs() < 0.45
            && (bottom(a) - bottom(b)).abs() < 0.012
    };
    let enough = |a: &&Arc| all.iter().filter(|b| alike(a, b)).count() >= 3;
    all.iter().filter(enough).copied().collect()
}

/// An arc that fits the points themselves.
fn refined(points: &[[f64; 2]], first: Arc) -> Option<Arc> {
    let mut arc = first;
    for limit in [0.008, 0.006, 0.005] {
        let own: Vec<[f64; 2]> = points
            .iter()
            .map(|p| [p[0] - arc.at[0], p[1] - arc.at[1]])
            .filter(|d| (d[0].hypot(d[1]) - arc.radius).abs() < limit && d[1] < 0.25 * arc.radius)
            .collect();
        if own.len() < 20 {
            return None;
        }
        // Small changes of the center and the radius.
        let (mut a, mut b) = ([[0.0; 3]; 3], [0.0; 3]);
        for d in &own {
            let r = d[0].hypot(d[1]).max(1e-6);
            let row = [d[0] / r, d[1] / r, 1.0];
            for i in 0..3 {
                b[i] += row[i] * (r - arc.radius);
                for j in 0..3 {
                    a[i][j] += row[i] * row[j];
                }
            }
        }
        let change = crate::cylinder::solve(a, b)?;
        arc.at = [arc.at[0] + change[0], arc.at[1] + change[1]];
        arc.radius += change[2];
        arc.points = own.len();
        // Noise makes small ones look wider at first.
        let less = (0.2 * first.radius).max(0.004);
        if arc.radius < first.radius - less || arc.radius > 1.25 * first.radius {
            return None;
        }
    }
    let size = arc.radius >= RADIUS[0] - 0.001 && arc.radius <= RADIUS[1] + 0.002;
    size.then_some(arc)
}

/// The conduits of a row by the gaps between them, for places where the scan is
/// too coarse to show arcs. They have to be equal and evenly spaced.
pub(crate) fn by_gaps(bar: &Bar) -> Vec<Bar> {
    /// Distances between the middles of neighbors.
    const PITCH: [f64; 2] = [0.02, 0.075];
    const CELL: f64 = 0.002;
    let [w, h] = bar.size;
    if bar.radius.is_some() || bar.rms > 0.0092 || h > 0.065 || !(0.05..0.42).contains(&w) {
        return vec![];
    }
    let n = (w / CELL).ceil() as usize + 10;
    let mut bins = vec![0.0f64; n];
    for p in &bar.across {
        let k = (f64::from(p[0]) + w / 2.0) / CELL + 5.0;
        if k >= 0.0 && (k as usize) < n {
            bins[k as usize] += 1.0;
        }
    }
    let mean = bar.across.len() as f64 / (w / CELL);
    // How well conduits at these places explain where the points are.
    let score = |count: usize, first: f64, pitch: f64| {
        let (mut wave, mut all) = (0.0, 0.0);
        for (k, b) in bins.iter().enumerate() {
            let x = (k as f64 - 4.5) * CELL - w / 2.0;
            let at = (x - first) / pitch;
            if at > -0.5 && at < count as f64 - 0.5 {
                wave += (std::f64::consts::TAU * at).cos() * b.min(3.0 * mean);
                all += b.min(3.0 * mean);
            }
        }
        2.0 * wave / f64::max(all, 1.0)
    };
    let mut best = (0.35, 0, 0.0, 0.0);
    let mut pitch = PITCH[0];
    while pitch <= PITCH[1] {
        let count = (w / pitch).round() as usize;
        if (2..=14).contains(&count) && (count as f64 * pitch - w).abs() < 0.4 * pitch {
            for shift in -4..=4 {
                let first = -(count as f64 - 1.0) / 2.0 * pitch + f64::from(shift) * 0.05 * pitch;
                let s = score(count, first, pitch);
                if s > best.0 {
                    best = (s, count, first, pitch);
                }
            }
        }
        pitch += 0.0005;
    }
    let (_, count, first, pitch) = best;
    if count == 0 {
        return vec![];
    }
    // The share of the pitch that has points is about the diameter.
    let mut folded = [0.0f64; 20];
    // Points and their heights around the middles, and between them.
    let (mut middle, mut between) = ((0.0, 0.0), (0.0, 0.0));
    for p in &bar.across {
        let at = (f64::from(p[0]) - first) / pitch + 0.5;
        if at > 0.0 && at < count as f64 {
            folded[((at.fract() * 20.0) as usize).min(19)] += 1.0;
            let off = (at.fract() - 0.5).abs();
            let sum = if off < 0.15 {
                &mut middle
            } else {
                &mut between
            };
            if !(0.15..0.35).contains(&off) {
                *sum = (sum.0 + 1.0, sum.1 + f64::from(p[1]));
            }
        }
    }
    // The lines of a scan make stripes on a plate as well. Round things leave
    // gaps there, or go up.
    let rise = between.1 / f64::max(between.0, 1.0) - middle.1 / f64::max(middle.0, 1.0);
    if between.0 > 0.2 * middle.0 && rise < 0.08 * pitch {
        return vec![];
    }
    let most = folded.iter().copied().fold(0.0, f64::max);
    let full = folded.iter().filter(|f| **f > 0.4 * most).count();
    let radius = (full as f64 / 20.0 * pitch).clamp(0.5 * pitch, 0.96 * pitch) / 2.0;
    let mut heights: Vec<f64> = bar.across.iter().map(|p| f64::from(p[1])).collect();
    heights.sort_by(f64::total_cmp);
    let low = heights[heights.len() / 8];
    let (side, up) = frame(bar.axis());
    let one = |k: usize| {
        let to = add(mul(side, first + k as f64 * pitch), mul(up, low + radius));
        Bar {
            start: add(bar.start, to),
            end: add(bar.end, to),
            size: [2.0 * radius; 2],
            radius: Some(radius),
            arc_deg: 60.0,
            points: bar.points / count as u64,
            across: vec![],
            ..bar.clone()
        }
    };
    (0..count).map(one).collect()
}

/// Whether a strand of this size may be a row.
pub(crate) fn may_be(size: [f64; 2], long: f64) -> bool {
    let [w, h] = size;
    long >= SHORTEST && (0.05..1.6).contains(&w) && h < 0.16 && w > 1.2 * h
}

/// A section with arcs side by side, for the use in tests.
#[cfg(test)]
fn section(places: &[([f64; 2], f64)]) -> Vec<[f64; 2]> {
    let mut out = vec![];
    for (at, r) in places {
        for k in 0..120 {
            let turn = std::f64::consts::PI * (1.08 + 0.84 * f64::from(k) / 119.0);
            let r = r + 0.0015 * f64::from(k * 7 % 5 - 2) / 2.0;
            out.push(add2(*at, [r * turn.cos(), r * turn.sin()]));
        }
    }
    out
}

#[cfg(test)]
fn add2(a: [f64; 2], b: [f64; 2]) -> [f64; 2] {
    [a[0] + b[0], a[1] + b[1]]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_conduits_of_different_sizes_side_by_side() {
        let truth = [
            ([-0.31, 0.0], 0.0365),
            ([-0.215, 0.0], 0.0365),
            ([-0.12, 0.0], 0.0365),
            ([-0.03, -0.012], 0.0145),
            ([0.02, -0.012], 0.0145),
            ([0.15, 0.004], 0.0365),
        ];
        let found = arcs(&section(&truth), 0.8);
        assert_eq!(found.len(), truth.len(), "{found:?}");
        for (a, (at, r)) in found.iter().zip(truth) {
            assert!((a.radius - r).abs() < 0.0015, "{a:?}");
            assert!((a.at[0] - at[0]).abs() < 0.0015, "{a:?}");
            assert!((a.at[1] - at[1]).abs() < 0.002, "{a:?}");
        }
    }

    #[test]
    fn finds_slivers_that_are_not_evenly_spaced() {
        let at = [-0.2, -0.13, -0.05, 0.03, 0.095];
        let mut points = vec![];
        for x in at {
            for k in 0..200 {
                let u = f64::from(k % 40) / 39.0 - 0.5;
                points.push([x + 0.042 * u, 0.012 * u * u + 0.001 * f64::from(k % 3)]);
            }
        }
        let found = arcs(&points, 0.6);
        assert_eq!(found.len(), at.len(), "{found:?}");
        for (a, x) in found.iter().zip(at) {
            assert!((a.at[0] - x).abs() < 0.003, "{a:?}");
            assert!((a.radius - 0.022).abs() < 0.003, "{a:?}");
        }
    }

    /// What a coarse scan shows of a plate and of a row with one spacing.
    #[test]
    fn stripes_on_a_plate_are_no_row() {
        let bar = |across: Vec<[f32; 2]>| Bar {
            start: [0.0; 3],
            end: [5.0, 0.0, 0.0],
            size: [0.2, 0.012],
            radius: None,
            rms: 0.002,
            arc_deg: 0.0,
            sides: [false, false, true, false],
            points: across.len() as u64,
            bright: 0.0,
            clutter: 0.0,
            across,
            rgb: [0; 3],
            outside: [0.0; 2],
        };
        // Five middles, 40 mm apart, with fewer points between them.
        let section = |height: fn(f32) -> f32| {
            let mut out = vec![];
            for k in 0..2000 {
                let x = 0.2 * k as f32 / 2000.0;
                let off = (x / 0.04).fract() - 0.5;
                if off.abs() < 0.25 || k % 3 == 0 {
                    let noise = 0.0005 * (k * 7 % 5 - 2) as f32;
                    out.push([x - 0.1, height(0.04 * off) + noise]);
                }
            }
            bar(out)
        };
        assert!(by_gaps(&section(|_| 0.0)).is_empty());
        let round = |x: f32| 0.019 - (0.019f32 * 0.019 - x * x).max(0.0).sqrt();
        assert_eq!(by_gaps(&section(round)).len(), 5);
    }

    #[test]
    fn a_flat_bottom_is_no_row() {
        let flat = |k: i32| {
            [
                f64::from(k) * 0.0005 - 0.2,
                0.0015 * f64::from(k * 7 % 5 - 2),
            ]
        };
        let points: Vec<[f64; 2]> = (0..800).map(flat).collect();
        assert!(arcs(&points, 0.45).is_empty());
    }
}
