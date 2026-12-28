//! Lit lamps. The photos of a scan are overexposed where a lamp is on, so its
//! lens is a pure white patch with sharp edges, whether it hangs or sits in a
//! ceiling. Needs a scan with color.

use crate::geom::V3;
use crate::region::Region;
use crate::rng::mix;
use crate::tile::{PointRecord, TileKey, TILE_SIZE_M, UNITS_PER_M};
use rayon::prelude::*;
use std::collections::HashMap;
use std::sync::Mutex;

/// Cells in which white points are collected, by tile edge.
const CELLS: usize = 160;
const CELL: f64 = TILE_SIZE_M / CELLS as f64;
/// Darkest color channel of a white point.
const WHITE: u8 = 245;
/// Points kept in a cell. They tell where the edges are.
const KEEP: usize = 6;

type Cells = HashMap<[i32; 3], Vec<[f32; 3]>>;

/// Collects white patches while the full scan is read.
pub(crate) struct Glow {
    /// Heights where lamps are looked for.
    heights: Vec<[f64; 2]>,
    region: Option<Region>,
    found: Mutex<Cells>,
}

/// White points of one tile.
pub(crate) struct Sheet {
    key: TileKey,
    /// Number of points and of white ones by cell, up to 255.
    counts: Vec<[u8; 2]>,
    points: HashMap<usize, Vec<(u64, [f32; 3])>>,
}

impl Glow {
    pub fn new(heights: Vec<[f64; 2]>, region: Option<Region>) -> Self {
        Self {
            heights,
            region,
            found: Mutex::default(),
        }
    }

    /// Something to collect the points of a tile in, if it is at the right
    /// height.
    pub fn sheet(&self, key: TileKey) -> Option<Sheet> {
        let low = key.corner()[2];
        let mut all = self.heights.iter();
        let near = all.any(|[a, b]| low < *b && low + TILE_SIZE_M > *a);
        near.then(|| Sheet {
            key,
            counts: vec![[0; 2]; CELLS * CELLS * CELLS],
            points: HashMap::new(),
        })
    }

    pub fn add(&self, sheet: &mut Sheet, r: &PointRecord) {
        let [i, j, k] = r.pos.map(|v| usize::from(v) * CELLS / 40_000);
        let cell = (i * CELLS + j) * CELLS + k;
        let Some(c) = sheet.counts.get_mut(cell) else {
            return;
        };
        c[0] = c[0].saturating_add(1);
        if r.rgb.iter().any(|v| *v < WHITE) {
            return;
        }
        // Both numbers stop at the same place.
        if c[0] < u8::MAX {
            c[1] += 1;
        }
        let p = r.position(sheet.key);
        let high = self.heights.iter().any(|[a, b]| p[2] > *a && p[2] < *b);
        if high && self.region.is_none_or(|r| r.contains(p)) {
            // Always the same ones, however the points are sorted.
            let [x, y, z] = r.pos.map(u64::from);
            let own = (mix(x << 32 | y << 16 | z), p.map(|v| v as f32));
            let kept = sheet.points.entry(cell).or_default();
            if kept.len() < KEEP {
                kept.push(own);
            } else if let Some(last) = kept.iter_mut().max_by_key(|k| k.0) {
                if own.0 < last.0 {
                    *last = own;
                }
            }
        }
    }

    pub fn done(&self, sheet: Sheet) {
        let low = [sheet.key.x, sheet.key.y, sheet.key.z].map(|v| v * CELLS as i32);
        let mut found = self.found.lock().unwrap_or_else(|e| e.into_inner());
        for (cell, mut points) in sheet.points {
            points.sort_unstable_by_key(|p| p.0);
            let [all, white] = sheet.counts[cell].map(u32::from);
            if 10 * white > 4 * all {
                let c = [cell / CELLS / CELLS, cell / CELLS % CELLS, cell % CELLS];
                let at = [0, 1, 2].map(|i| low[i] + c[i] as i32);
                found.insert(at, points.into_iter().map(|p| p.1).collect());
            }
        }
    }

    /// The patches that have the shape of a lamp.
    pub fn lamps(self) -> Vec<Lamp> {
        let cells = self.found.into_inner().unwrap_or_else(|e| e.into_inner());
        let mut out: Vec<Lamp> = patches(cells)
            .into_par_iter()
            .filter_map(|p| lamp(&p))
            .collect();
        joined(&mut out);
        let place = |l: &Lamp| l.center.map(|v| (v * 1000.0).round() as i64);
        out.sort_by_key(place);
        out
    }
}

/// The lens of a lamp.
#[derive(Clone, Debug)]
pub(crate) struct Lamp {
    pub center: V3,
    /// Level direction of the long side.
    pub along: [f64; 2],
    /// Length and width, or the diameter twice.
    pub size: [f64; 2],
    /// Rise along x and y.
    pub slope: [f64; 2],
    /// From its lowest to its highest part.
    pub high: f64,
    pub round: bool,
    /// Share of the rectangle that is white.
    pub full: f64,
    pub cells: usize,
}

/// Parts of one lamp, where a seam between two photos runs across it.
fn joined(lamps: &mut Vec<Lamp>) {
    const GAP: f64 = 0.15;
    let key = |l: &Lamp| [l.size[0], l.center[0], l.center[1]].map(|v| (v * 1e4) as i64);
    lamps.sort_by_key(|l| std::cmp::Reverse(key(l)));
    let mut i = 0;
    while i < lamps.len() {
        let a = lamps[i].clone();
        let [c, s] = a.along;
        let near = |b: &Lamp| {
            let d = [b.center[0] - a.center[0], b.center[1] - a.center[1]];
            let (t, x) = (d[0] * c + d[1] * s, d[1] * c - d[0] * s);
            // A short part may be longer across.
            let across = (b.along[0] * c + b.along[1] * s).abs() < 0.5;
            let own = if across {
                [b.size[1], b.size[0]]
            } else {
                b.size
            };
            let gap = t.abs() - (a.size[0] + own[0]) / 2.0;
            let same = (own[1] - a.size[1]).abs() < 0.05 && x.abs() < 0.03;
            let flat = (b.center[2] - a.center[2]).abs() < 0.03;
            let part = own[0] < 0.75 && !a.round;
            (same && flat && part && gap.abs() < GAP).then_some((t, own[0]))
        };
        let next = (i + 1..lamps.len()).find_map(|k| near(&lamps[k]).map(|n| (k, n)));
        let Some((k, (t, long))) = next else {
            i += 1;
            continue;
        };
        let b = lamps.remove(k);
        let half = a.size[0] / 2.0;
        let (lo, hi) = ((-half).min(t - long / 2.0), half.max(t + long / 2.0));
        let to = (lo + hi) / 2.0;
        let l = &mut lamps[i];
        l.center = [a.center[0] + to * c, a.center[1] + to * s, a.center[2]];
        l.size[0] = hi - lo;
        l.cells += b.cells;
    }
}

/// Cells that touch, as one list of points each.
fn patches(mut cells: Cells) -> Vec<Vec<[f32; 3]>> {
    const LEAST: usize = 12;
    let mut keys: Vec<[i32; 3]> = cells.keys().copied().collect();
    keys.sort_unstable();
    let mut out = vec![];
    for first in keys {
        let Some(points) = cells.remove(&first) else {
            continue;
        };
        let mut patch = points;
        let mut count = 1;
        let mut open = vec![first];
        while let Some(c) = open.pop() {
            for i in 0..27 {
                let next = [c[0] + i / 9 - 1, c[1] + i / 3 % 3 - 1, c[2] + i % 3 - 1];
                if let Some(more) = cells.remove(&next) {
                    patch.extend(more);
                    count += 1;
                    open.push(next);
                }
            }
        }
        if count >= LEAST {
            out.push(patch);
        }
    }
    out
}

/// The smallest rectangle around a patch, if it fills it.
fn lamp(points: &[[f32; 3]]) -> Option<Lamp> {
    /// Share left out at each end, as single points may be anywhere.
    const LOOSE: f64 = 0.01;
    const LONG: std::ops::Range<f64> = 0.09..9.0;
    const WIDE: std::ops::Range<f64> = 0.03..1.3;
    let n = points.len() as f64;
    let p: Vec<V3> = points.iter().map(|p| p.map(f64::from)).collect();
    let mean = [0, 1, 2].map(|i| p.iter().map(|q| q[i]).sum::<f64>() / n);
    let part = |v: &mut Vec<f64>, q: f64| {
        let k = ((v.len() - 1) as f64 * q).round() as usize;
        *v.select_nth_unstable_by(k, f64::total_cmp).1
    };
    // Lamps are about level, or parallel to a ramp.
    let slope = tilt(&p, mean);
    if slope[0].hypot(slope[1]) > 0.17 {
        return None;
    }
    let off = |q: &V3| q[2] - slope[0] * (q[0] - mean[0]) - slope[1] * (q[1] - mean[1]);
    let mut z: Vec<f64> = p.iter().map(off).collect();
    let high = part(&mut z, 0.97) - part(&mut z, 0.03);
    if high > 0.12 {
        return None;
    }
    let few: Vec<[f64; 2]> = (p.iter().step_by(p.len() / 1500 + 1))
        .map(|q| [q[0] - mean[0], q[1] - mean[1]])
        .collect();
    let spans = |turn: f64| {
        let (s, c) = turn.to_radians().sin_cos();
        [[c, s], [-s, c]].map(|a| {
            let mut v: Vec<f64> = few.iter().map(|q| q[0] * a[0] + q[1] * a[1]).collect();
            let (a, b) = (part(&mut v, LOOSE), part(&mut v, 1.0 - LOOSE));
            let more = (b - a) * LOOSE / (1.0 - 2.0 * LOOSE);
            [a - more, b + more]
        })
    };
    let area = |turn: f64| spans(turn).iter().map(|s| s[1] - s[0]).product::<f64>();
    let best = |around: f64, step: f64, n: i32| {
        let all = (-n..=n).map(|k| around + f64::from(k) * step);
        let all = all.map(|t| (area(t), t));
        all.min_by(|a, b| a.0.total_cmp(&b.0)).map_or(0.0, |b| b.1)
    };
    let mut turn = best(best(45.0, 2.0, 23), 0.2, 10);
    let mut span = spans(turn);
    if span[1][1] - span[1][0] > span[0][1] - span[0][0] {
        turn += 90.0;
        span = spans(turn);
    }
    let size = span.map(|s| s[1] - s[0]);
    if !LONG.contains(&size[0]) || !WIDE.contains(&size[1]) {
        return None;
    }
    let mut filled: Vec<[i32; 2]> = (p.iter())
        .map(|q| [q[0], q[1]].map(|v| (v / CELL).floor() as i32))
        .collect();
    filled.sort_unstable();
    filled.dedup();
    // Cells on the edge reach over it.
    let whole = (size[0] + CELL) * (size[1] + CELL);
    let full = filled.len() as f64 * CELL * CELL / whole;
    let (s, c) = turn.to_radians().sin_cos();
    let off = span.map(|s| (s[0] + s[1]) / 2.0);
    let center = [
        mean[0] + c * off[0] - s * off[1],
        mean[1] + s * off[0] + c * off[1],
        mean[2],
    ];
    // A disc leaves the corners of its rectangle free.
    let corners = few.iter().filter(|q| {
        let d = [q[0] + mean[0] - center[0], q[1] + mean[1] - center[1]];
        d[0].hypot(d[1]) > 0.56 * size[0]
    });
    let round = size[1] > 0.88 * size[0] && corners.count() * 30 < few.len();
    let least = if round { 0.62 } else { 0.74 };
    if full < least || size[0] < 0.25 && !round {
        return None;
    }
    let size = if round {
        [(size[0] + size[1]) / 2.0; 2]
    } else {
        size
    };
    Some(Lamp {
        center,
        along: [c, s],
        size,
        slope,
        high: high.max(0.005),
        round,
        full: full.min(1.0),
        cells: filled.len(),
    })
}

/// The slope of the plane through points, along x and y.
fn tilt(points: &[V3], mean: V3) -> [f64; 2] {
    let mut m = [0.0; 5];
    for p in points {
        let d = [p[0] - mean[0], p[1] - mean[1], p[2] - mean[2]];
        for (m, v) in m.iter_mut().zip([
            d[0] * d[0],
            d[0] * d[1],
            d[1] * d[1],
            d[0] * d[2],
            d[1] * d[2],
        ]) {
            *m += v;
        }
    }
    // Across a narrow lamp, noise alone would tilt it.
    let more = 0.02 * (m[0] + m[2]);
    let (a, b, c) = (m[0] + more, m[1], m[2] + more);
    let det = a * c - b * b;
    if det < 1e-9 {
        return [0.0; 2];
    }
    [(c * m[3] - b * m[4]) / det, (a * m[4] - b * m[3]) / det]
}

/// Whether a place is in a lamp or right at it.
pub(crate) fn is_at(lamp: &Lamp, p: V3) -> bool {
    let d = [p[0] - lamp.center[0], p[1] - lamp.center[1]];
    let [c, s] = lamp.along;
    let t = [d[0] * c + d[1] * s, d[1] * c - d[0] * s];
    (0..2).all(|i| t[i].abs() < lamp.size[i] / 2.0 + 0.05)
        && (-0.1..0.2).contains(&(p[2] - lamp.center[2]))
}

const _: () = assert!(UNITS_PER_M as usize * TILE_SIZE_M as usize == 40_000);

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    /// White points on a turned rectangle or a disc, a centimeter apart.
    fn patch(center: V3, size: [f64; 2], degrees: f64, round: bool) -> Vec<[f32; 3]> {
        let (s, c) = f64::to_radians(degrees).sin_cos();
        let n = size.map(|v| (v / 0.01) as i32);
        let mut out = vec![];
        for i in 0..=n[0] {
            for j in 0..=n[1] {
                let x = f64::from(i) * 0.01 - size[0] / 2.0;
                let y = f64::from(j) * 0.01 - size[1] / 2.0;
                if !round || x.hypot(y) < size[0] / 2.0 {
                    let p = [
                        center[0] + c * x - s * y,
                        center[1] + s * x + c * y,
                        center[2],
                    ];
                    out.push(p.map(|v| v as f32));
                }
            }
        }
        out
    }

    #[test]
    fn measures_a_turned_lens() {
        let l = lamp(&patch([5.0, 7.0, 2.7], [1.2, 0.3], 30.0, false)).unwrap();
        assert!(!l.round);
        assert!(
            (l.size[0] - 1.2).abs() < 0.03 && (l.size[1] - 0.3).abs() < 0.03,
            "{l:?}"
        );
        let turn = l.along[1].atan2(l.along[0]).to_degrees().rem_euclid(180.0);
        assert!((turn - 30.0).abs() < 0.5, "{l:?}");
        assert!((l.center[0] - 5.0).abs() < 0.01 && (l.center[1] - 7.0).abs() < 0.01);
    }

    #[test]
    fn tells_a_downlight_from_a_panel() {
        assert!(
            lamp(&patch([0.0, 0.0, 2.7], [0.2, 0.2], 0.0, true))
                .unwrap()
                .round
        );
        assert!(
            !lamp(&patch([0.0, 0.0, 2.7], [0.6, 0.6], 10.0, false))
                .unwrap()
                .round
        );
    }

    #[test]
    fn a_seam_does_not_split_a_lamp() {
        let part = |x: f64, long: f64| lamp(&patch([x, 0.0, 2.7], [long, 0.33], 0.0, false));
        let mut both = vec![part(0.4, 0.8).unwrap(), part(1.05, 0.33).unwrap()];
        joined(&mut both);
        assert_eq!(both.len(), 1);
        assert!((both[0].size[0] - 1.215).abs() < 0.03, "{both:?}");
        // The next one in a row stays on its own.
        let mut row = vec![part(0.0, 1.2).unwrap(), part(1.25, 1.2).unwrap()];
        joined(&mut row);
        assert_eq!(row.len(), 2);
    }

    #[test]
    fn a_ragged_patch_is_no_lamp() {
        let mut p = patch([0.0, 0.0, 2.7], [1.2, 0.1], 0.0, false);
        p.extend(patch([0.0, 0.0, 2.7], [1.2, 0.1], 90.0, false));
        assert!(lamp(&p).is_none());
    }
}
