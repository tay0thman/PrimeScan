//! Finds columns among the upright surfaces of a story.

use crate::faces::{dot2, left, Face};
use crate::storey::{cell_at, Heights, Storey, Upright, CELL, RISE};
use std::collections::{HashMap, HashSet};

/// Radius of a round column.
const RADIUS: std::ops::Range<f64> = 0.10..0.80;
/// Shorter ones are bollards, posts and tanks.
const MIN_HIGH: f64 = 2.2;

/// A round column, seen from above.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Round {
    pub at: [f64; 2],
    pub radius: f64,
    /// Part of the circle that is seen, in degrees.
    pub arc: f64,
    pub rms: f64,
    pub cells: usize,
    /// Highest point of the shaft.
    pub top: f64,
}

/// Finds round columns and takes their cells out of the story.
pub(crate) fn round(storey: &mut Storey, heights: Heights) -> Vec<Round> {
    /// Heights a cell of a shaft needs.
    const RISES: u32 = 14;
    /// Steps of the search.
    const STEP: f64 = 0.03;
    const LEAST: u32 = 10;
    let tall: Vec<Upright> = {
        let mut list: Vec<_> = storey
            .upright
            .iter()
            .filter(|(_, u)| u.uniform > 0.7 && u.rises.count_ones() >= RISES)
            .collect();
        list.sort_unstable_by_key(|(c, _)| **c);
        list.into_iter().map(|(_, u)| *u).collect()
    };
    let steps = ((RADIUS.end - RADIUS.start) / STEP) as i32;
    let mut votes: HashMap<[i32; 3], u32> = HashMap::new();
    for u in &tall {
        for k in 0..=steps {
            let r = RADIUS.start + f64::from(k) * STEP;
            for sign in [-1.0, 1.0] {
                let c = [0, 1].map(|i| ((u.at[i] + sign * r * u.normal[i]) / STEP).round() as i32);
                *votes.entry([c[0], c[1], k]).or_default() += 1;
            }
        }
    }
    // A flat face votes for a line of centers, a round one for a point.
    let mut best: Vec<(u32, [i32; 3])> = votes
        .iter()
        .filter(|(_, n)| **n >= LEAST)
        .map(|(c, n)| (*n, *c))
        .collect();
    best.sort_unstable_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    let mut out: Vec<Round> = vec![];
    let mut tried: HashSet<[i32; 3]> = HashSet::new();
    for (_, [x, y, k]) in best {
        // Neighbors lead to the same circle.
        let coarse = [x.div_euclid(2), y.div_euclid(2), k.div_euclid(2)];
        if !tried.insert(coarse) {
            continue;
        }
        let at = [f64::from(x) * STEP, f64::from(y) * STEP];
        let taken = |o: &Round| (o.at[0] - at[0]).hypot(o.at[1] - at[1]) < o.radius + 0.1;
        if out.iter().any(taken) {
            continue;
        }
        let r = RADIUS.start + f64::from(k) * STEP;
        out.extend(measure(storey, at, r, heights));
    }
    for c in &out {
        storey.upright.retain(|_, u| {
            let d = (u.at[0] - c.at[0]).hypot(u.at[1] - c.at[1]);
            (d - c.radius).abs() > 0.03 || !is_radial(u, c.at)
        });
    }
    out.sort_by(|a, b| {
        a.at.map(|v| (v * 1000.0) as i64)
            .cmp(&b.at.map(|v| (v * 1000.0) as i64))
    });
    out
}

fn is_radial(u: &Upright, center: [f64; 2]) -> bool {
    let d = [u.at[0] - center[0], u.at[1] - center[1]];
    dot2(d, u.normal).abs() > 0.95 * d[0].hypot(d[1])
}

fn measure(storey: &Storey, at: [f64; 2], radius: f64, heights: Heights) -> Option<Round> {
    const SECTORS: usize = 36;
    let (mut c, mut r) = (at, radius);
    let mut near: Vec<Upright> = vec![];
    for band in [0.045, 0.03, 0.02] {
        near.clear();
        let reach = ((r + band) / CELL).ceil() as i32;
        let [cx, cy] = cell_at(c);
        for x in cx - reach..=cx + reach {
            for y in cy - reach..=cy + reach {
                let Some(u) = storey.upright.get(&[x, y]) else {
                    continue;
                };
                let d = (u.at[0] - c[0]).hypot(u.at[1] - c[1]);
                if (d - r).abs() < band && u.rises.count_ones() >= 8 && is_radial(u, c) {
                    near.push(*u);
                }
            }
        }
        if near.len() < 8 {
            return None;
        }
        (c, r) = circle(near.iter().map(|u| u.at), c)?;
        if !RADIUS.contains(&r) {
            return None;
        }
    }
    let mut sectors = [0u32; SECTORS];
    let mut square = 0.0;
    for u in &near {
        let d = [u.at[0] - c[0], u.at[1] - c[1]];
        square += (d[0].hypot(d[1]) - r).powi(2);
        let turn = d[1].atan2(d[0]).rem_euclid(std::f64::consts::TAU);
        let i = (turn / std::f64::consts::TAU * SECTORS as f64) as usize % SECTORS;
        sectors[i] = sectors[i].max(u.rises.count_ones());
    }
    let rms = (square / near.len() as f64).sqrt();
    let seen = sectors.iter().filter(|s| **s > 0).count();
    let mut tops: Vec<f32> = near.iter().map(|u| u.top).collect();
    tops.sort_unstable_by(f32::total_cmp);
    let top = f64::from(tops[tops.len() / 2]);
    let top = storey.snapped(top, c, r + 0.4, heights);
    let high: u32 = {
        let mut n: Vec<u32> = near.iter().map(|u| u.rises.count_ones()).collect();
        n.sort_unstable();
        n[n.len() / 2]
    };
    let good = seen >= 11
        && rms < 0.008
        && top - heights.floor > MIN_HIGH
        && f64::from(high) * RISE > 0.45 * (top - heights.floor);
    good.then_some(Round {
        at: c,
        radius: r,
        arc: seen as f64 * 360.0 / SECTORS as f64,
        rms,
        cells: near.len(),
        top,
    })
}

/// Least squares circle through points near `base`.
fn circle(points: impl Iterator<Item = [f64; 2]>, base: [f64; 2]) -> Option<([f64; 2], f64)> {
    // x^2 + y^2 = 2ax + 2by + c, as normal equations.
    let mut m = [[0.0f64; 4]; 3];
    for p in points {
        let (x, y) = (p[0] - base[0], p[1] - base[1]);
        let row = [2.0 * x, 2.0 * y, 1.0];
        let z = x * x + y * y;
        for i in 0..3 {
            for j in 0..3 {
                m[i][j] += row[i] * row[j];
            }
            m[i][3] += row[i] * z;
        }
    }
    for i in 0..3 {
        let pivot = (i..3).max_by(|a, b| m[*a][i].abs().total_cmp(&m[*b][i].abs()))?;
        m.swap(i, pivot);
        if m[i][i].abs() < 1e-9 {
            return None;
        }
        for j in 0..3 {
            if j != i {
                let f = m[j][i] / m[i][i];
                for k in i..4 {
                    m[j][k] -= f * m[i][k];
                }
            }
        }
    }
    let [a, b, c] = [0, 1, 2].map(|i| m[i][3] / m[i][i]);
    let r = (c + a * a + b * b).max(0.0).sqrt();
    Some(([base[0] + a, base[1] + b], r))
}

/// A column with flat sides, free or at a wall.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Square {
    /// Middle of the front, and the direction from there into the column.
    pub front: [f64; 2],
    pub inward: [f64; 2],
    pub width: f64,
    pub depth: f64,
    /// Whether the back is seen too, so that it stands free.
    pub free: bool,
    pub top: f64,
    pub rms: f64,
}

impl Square {
    pub fn center(&self) -> [f64; 2] {
        [0, 1].map(|i| self.front[i] + self.inward[i] * self.depth / 2.0)
    }
}

/// Finds columns with flat sides, and takes their faces out of the list. The
/// front has two sides that go away from the viewer.
pub(crate) fn square(faces: &mut Vec<Face>, storey: &Storey, heights: Heights) -> Vec<Square> {
    const SIZE: std::ops::Range<f64> = 0.18..1.25;
    /// Deeper ones are the ends of walls.
    const DEEP: std::ops::Range<f64> = 0.08..1.25;
    const CORNER: f64 = 0.06;
    /// Beams and capitals start this far below the ceiling.
    const BELOW: f64 = 1.1;
    let tall = |f: &Face| {
        let (reach, deep) = f.reach(1.5);
        reach >= 2.0 && deep >= 0.2 && f.filled(reach) >= 0.3
    };
    let mut found: Vec<(Square, Vec<usize>)> = vec![];
    for (i, f) in faces.iter().enumerate() {
        if !SIZE.contains(&f.long()) || !tall(f) {
            continue;
        }
        let l = left(f.axis);
        let ends = [f.point(f.from), f.point(f.to)];
        let high = f.top();
        let mid = f.point((f.from + f.to) / 2.0);
        let ceiling = storey.ceiling(mid, 0.5, heights);
        // Low rooms have cabinets that are nearly as high as a column.
        if high < ceiling - BELOW || (high < ceiling - 0.35 && high < heights.floor + 2.6) {
            continue;
        }
        for sign in [1.0, -1.0] {
            let inward = l.map(|v| v * sign);
            // The sides: they start at a corner and go inward.
            let sides = ends.map(|e| {
                faces
                    .iter()
                    .enumerate()
                    .filter(|(j, s)| *j != i && dot2(s.axis, f.axis).abs() < 0.05 && tall(s))
                    .filter_map(|(j, s)| {
                        let depth = |t: f64| {
                            let p = s.point(t);
                            dot2([p[0] - e[0], p[1] - e[1]], inward)
                        };
                        let off = |t: f64| {
                            let p = s.point(t);
                            dot2([p[0] - e[0], p[1] - e[1]], f.axis).abs()
                        };
                        let (a, b) = (depth(s.from), depth(s.to));
                        let near = a.min(b).abs() < CORNER && off(s.from).max(off(s.to)) < CORNER;
                        let depth = a.max(b);
                        (near && DEEP.contains(&depth)).then_some((depth, j))
                    })
                    .max_by(|a, b| a.0.total_cmp(&b.0))
            });
            // One of the sides may be hidden.
            let depth = sides.iter().flatten().map(|s| s.0).fold(0.0, f64::max);
            let both = sides.iter().all(Option::is_some);
            if depth == 0.0 || (!both && depth < SIZE.start) {
                continue;
            }
            // A niche looks the same from inside.
            let beside = |from: f64, to: f64| {
                let (mut seen, mut all) = (0, 0);
                for k in 0..5 {
                    let p = f.point(f.from + f.long() * (f64::from(k) + 0.5) / 5.0);
                    for m in 0..4 {
                        let d = from + (to - from) * (f64::from(m) + 0.5) / 4.0;
                        let q = [0, 1].map(|i| p[i] + inward[i] * d);
                        all += 1;
                        seen += i32::from(storey.has_plate(q, heights.floor - 0.3, high));
                    }
                }
                f64::from(seen) / f64::from(all)
            };
            let (outside, within) = (beside(-0.5, -0.05), beside(0.05, depth.max(0.15) - 0.05));
            if outside < 0.25 || within > 0.5 * outside {
                continue;
            }
            let back = faces.iter().position(|b| {
                let m = b.point((b.from + b.to) / 2.0);
                let d = [m[0] - mid[0], m[1] - mid[1]];
                dot2(b.axis, f.axis).abs() > 0.99
                    && (dot2(d, inward) - depth).abs() < CORNER
                    && dot2(d, f.axis).abs() < 0.1
                    && b.long() < f.long() + 0.15
                    && tall(b)
            });
            // Faces that are cut short still lie where they lie.
            let middle = |j: usize| {
                let s = &faces[j];
                let m = s.point((s.from + s.to) / 2.0);
                [m[0] - mid[0], m[1] - mid[1]]
            };
            let depth = back.map_or(depth, |b| dot2(middle(b), inward));
            let across = sides.map(|s| s.map(|s| dot2(middle(s.1), f.axis)));
            let (front, width) = match across {
                [Some(a), Some(b)] => {
                    let shift = (a + b) / 2.0;
                    let front = [0, 1].map(|i| mid[i] + f.axis[i] * shift);
                    (front, (a - b).abs())
                }
                _ => (mid, f.long()),
            };
            let used = [Some(i), sides[0].map(|s| s.1), sides[1].map(|s| s.1), back];
            found.push((
                Square {
                    front,
                    inward,
                    width,
                    depth,
                    free: back.is_some(),
                    top: storey.snapped(high, mid, 0.5, heights),
                    rms: f.rms,
                },
                used.into_iter().flatten().collect(),
            ));
        }
    }
    // The same column is found from each of its sides.
    found.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then(a.1.cmp(&b.1)));
    let mut out: Vec<Square> = vec![];
    let mut used: HashSet<usize> = HashSet::new();
    for (s, parts) in found {
        let c = s.center();
        let known = out.iter().any(|o| {
            let d = o.center();
            (c[0] - d[0]).hypot(c[1] - d[1]) < (o.width + o.depth) / 2.0
        });
        if !known {
            out.push(s);
        }
        used.extend(parts);
    }
    let mut i = 0;
    faces.retain(|_| {
        i += 1;
        !used.contains(&(i - 1))
    });
    out
}
