//! Sprinklers: small things on or under a pipe, at the end of a drop, or
//! under a hung ceiling. One alone could be anything. They are told by their
//! size, and by others like them at about even distances.

use crate::elements::{Element, Fit, Shape};
use crate::fit::METHOD;
use crate::geom::{add, dot, mul, sub, unit, V3};
use crate::hung::Scene;
use crate::items::ItemType;
use crate::lines::frame;
use crate::measure::Probe;
use crate::near::Near;
use crate::tile::PointRecord;
use rayon::prelude::*;
use std::collections::HashMap;

/// Outside diameters of the pipes that they sit on.
const OD: [f64; 2] = [0.018, 0.13];
/// Lowest one over the floor.
const LOW: f64 = 1.9;
/// How far one reaches from its pipe.
const TALL: [f64; 2] = [0.03, 0.105];
/// Largest size along and across the pipe.
const WIDE: f64 = 0.085;
/// Distances between neighbors.
const APART: [f64; 2] = [1.2, 5.0];

/// Something small that may be one.
#[derive(Clone, Debug)]
struct Head {
    /// Where it starts, and where its plate is.
    foot: V3,
    tip: V3,
    /// Along the pipe, or none under a ceiling.
    axis: Option<V3>,
    wide: f64,
    points: usize,
    /// The pipe that it is on.
    on: Option<usize>,
    kind: &'static str,
    /// Whether its size could be measured.
    clear: bool,
}

impl Head {
    fn tall(&self) -> f64 {
        (self.tip[2] - self.foot[2]).abs()
    }
}

/// Sprinklers of a level, from the points beside its pipes.
pub(crate) fn sprinklers(near: &Near, scene: &Scene, lines: &[Beside]) -> Vec<Element> {
    let mut heads: Vec<Head> = lines
        .par_iter()
        .flat_map_iter(|line| on_pipe(scene, line))
        .collect();
    heads.par_extend(
        (0..scene.others.len())
            .into_par_iter()
            .flat_map_iter(|i| below_drop(near, scene, i)),
    );
    heads.extend(under_ceilings(near, scene));
    let heads: Vec<Head> = (heads.into_par_iter())
        .filter(|h| can_spray(h, near, scene))
        .collect();
    let clear: Vec<Head> = heads.iter().filter(|h| h.clear).cloned().collect();
    let alone = |h: &Head| !h.clear || company(h, &clear) < 0.8;
    let (rest, mut sure): (Vec<Head>, Vec<Head>) = heads.into_iter().partition(alone);
    let own = sure.len();
    // Some are hardly seen, but they are in line with the others.
    let more = |h: &&Head| in_line(h, &sure) >= 2;
    let more: Vec<Head> = rest.iter().filter(more).cloned().collect();
    sure.extend(more);
    let sums: Vec<f64> = sure.par_iter().map(|h| 1.0 + company(h, &sure)).collect();
    let mut out = vec![];
    for (k, (h, sum)) in sure.iter().zip(sums).enumerate() {
        let sum = if k < own { sum } else { sum.min(1.6) };
        let (low, high) = if h.foot[2] < h.tip[2] {
            (h.foot, h.tip)
        } else {
            (h.tip, h.foot)
        };
        let round = |v: f64| (v * 100.0).round() / 100.0;
        out.push(Element {
            detail: None,
            id: String::new(),
            class: ItemType::Sprinkler,
            class_confidence: Some(round((0.42 + 0.17 * sum).min(0.96))),
            level: scene.level(h.tip),
            host: None,
            connects: h
                .on
                .map(|i| scene.others[i].id.clone())
                .into_iter()
                .collect(),
            kind: Some(h.kind.into()),
            shape: Shape::Cylinder {
                start: low,
                end: high,
                radius: (h.wide / 2.0).clamp(0.012, 0.04),
            },
            parts: vec![],
            size: None,
            observed_faces: None,
            fit: Some(Fit {
                rms: 0.002,
                inliers: h.points as u64,
                arc_deg: None,
                confidence: round((0.6 + h.points as f64 / 100.0).min(0.95)),
            }),
            unseen: vec![],
            method: METHOD.into(),
            review: None,
        });
    }
    out
}

/// Whether there is room around its plate. Clamps, and what sticks out of a
/// cable tray, are among other things.
fn can_spray(h: &Head, near: &Near, scene: &Scene) -> bool {
    let up = if h.foot[2] < h.tip[2] { 1.0 } else { -1.0 };
    let at = |z: f64| add(h.tip, [0.0, 0.0, up * z]);
    // The slab itself may be right over it.
    let over = scene.above(h.tip).filter(|_| up > 0.0);
    let far = over.map_or(0.1, |a| (a.0 - 0.03).clamp(0.0, 0.1));
    let (mut around, mut beyond) = (0, 0);
    near.along(at(-0.02), at(0.12), 0.2, |p, _| {
        let d = sub(p, h.tip);
        let (off, z) = (d[0].hypot(d[1]), d[2] * up);
        around += usize::from((0.06..0.2).contains(&off) && (-0.02..far).contains(&z));
        beyond += usize::from(off < 0.06 && (0.015..far + 0.02).contains(&z));
    });
    // How many points of a thinned copy may be strays. A hung ceiling is empty
    // around it, but for lights and grilles.
    let [most, few] = match h.kind {
        "upright" => [40, 16],
        "pendent" => [15, 5],
        _ => [4, 5],
    };
    if around > most || beyond > few {
        return false;
    }
    // One that points up is often between pipes right under the slab.
    let other = |i: usize| Some(i) == h.on || is_flat(&scene.others[i]);
    let reach = if up > 0.0 { 0.05 } else { 0.1 };
    scene.surfaces.nearest(h.tip, reach, other).is_none()
}

/// Slabs and walls, which one can be close to.
fn is_flat(e: &Element) -> bool {
    use ItemType::{Beam, Ceiling, Column, Floor, Wall};
    matches!(e.class, Beam | Ceiling | Column | Floor | Wall)
}

/// How many others are right across from it on pipes beside its own, or at the
/// same distance on both sides along it.
fn in_line(h: &Head, all: &[Head]) -> usize {
    let Some(axis) = h.axis else {
        return 0;
    };
    let on = |o: &&Head| {
        let d = sub(o.tip, h.tip);
        let t = (d[0] * axis[0] + d[1] * axis[1]).abs();
        let far = d[0].hypot(d[1]);
        let along = (far * far - t * t).max(0.0).sqrt() < 0.05;
        // Heads of one pipe are evenly spaced.
        let even = along && {
            let twice = |p: &&Head| {
                let e = sub(p.tip, o.tip);
                let u = (e[0] * axis[0] + e[1] * axis[1]).abs();
                p.on == o.on && (u - t).abs() < 0.08
            };
            APART[0] < t && t < APART[1] && all.iter().any(|p| twice(&p))
        };
        o.kind == h.kind
            && d[2].abs() < 0.1
            && (even || t < 0.07 && (APART[0]..12.0).contains(&far))
    };
    all.iter().filter(on).count()
}

/// More for every neighbor that looks the same, along the pipe and beside it.
fn company(h: &Head, all: &[Head]) -> f64 {
    let (mut along, mut beside) = (0, 0);
    for o in all {
        let same = o.kind == h.kind
            && (o.tall() - h.tall()).abs() < 0.022
            && (o.tip[2] - h.tip[2]).abs() < 0.12;
        let d = sub(o.tip, h.tip);
        let far = d[0].hypot(d[1]);
        if !same || !(APART[0]..APART[1] + 0.6).contains(&far) {
            continue;
        }
        match h.axis {
            Some(axis) => {
                let t = (d[0] * axis[0] + d[1] * axis[1]).abs();
                let off = (far * far - t * t).max(0.0).sqrt();
                if off < 0.12 && far < APART[1] {
                    along += 1;
                } else if t < 0.35 {
                    beside += 1;
                }
            }
            None => along += 1,
        }
    }
    0.8 * f64::from(along.min(2)) + 0.4 * f64::from(beside.min(2))
}

/// Points of the full scan right over and under a pipe. A head is so small
/// that only a few of them are left in the thinned copy.
#[derive(Clone, Debug)]
pub(crate) struct Beside {
    /// The pipe.
    of: usize,
    start: V3,
    axis: V3,
    side: V3,
    up: V3,
    long: f64,
    radius: f64,
    /// Place along the pipe and to the side, and height over its surface or
    /// below 0 under it.
    points: Vec<[f32; 3]>,
}

/// Level pipes and conduits that can have sprinklers.
pub(crate) fn lines(scene: &Scene) -> Vec<Beside> {
    let line = |(of, e): (usize, &Element)| {
        let Shape::Cylinder { start, end, radius } = e.shape else {
            return None;
        };
        let axis = unit(sub(end, start));
        let long = crate::geom::length(sub(end, start));
        let fits = matches!(e.class, ItemType::Pipe | ItemType::Conduit)
            && (OD[0]..OD[1]).contains(&(2.0 * radius))
            && axis[2].abs() < 0.17
            && long > 0.3
            && scene.over_floor(start) > LOW;
        let (side, up) = frame(axis);
        fits.then(|| Beside {
            of,
            start,
            axis,
            side,
            up,
            long,
            radius,
            points: vec![],
        })
    };
    scene.others.iter().enumerate().filter_map(line).collect()
}

/// How far over and under the pipe points are kept.
const FAR: f64 = 0.24;

impl Probe for Beside {
    fn places(&self, step: f64) -> Vec<V3> {
        let n = (self.long / step).ceil() as usize;
        let at = |k| mul(self.axis, k as f64 / n as f64 * self.long);
        (0..=n).map(|k| add(self.start, at(k))).collect()
    }

    fn reach(&self) -> f64 {
        self.radius + FAR
    }

    fn empty(&self) -> Self {
        Self {
            points: vec![],
            ..self.clone()
        }
    }

    fn add(&mut self, p: V3, _: &PointRecord) {
        let d = sub(p, self.start);
        let (t, x, z) = (dot(d, self.axis), dot(d, self.side), dot(d, self.up));
        let h = z.abs() - self.radius;
        // Not the surface of the pipe itself.
        if x.abs() < 0.05 && (0.009..FAR).contains(&h) && (-0.05..self.long + 0.05).contains(&t) {
            self.points.push([t, x, h * z.signum()].map(|v| v as f32));
        }
    }

    fn merge(&mut self, other: &Self) {
        self.points.extend(&other.points);
    }
}

/// Small things that stand out from a pipe.
fn on_pipe(scene: &Scene, line: &Beside) -> Vec<Head> {
    /// Steps along the pipe, and how many of them a head is long.
    const STEP: f64 = 0.01;
    const LONG: usize = 4;
    let i = line.of;
    let mut out = vec![];
    for (kind, s) in [("upright", 1.0), ("pendent", -1.0)] {
        let mut own: Vec<[f64; 3]> = (line.points.iter())
            .map(|p| [f64::from(p[0]), f64::from(p[1]), s * f64::from(p[2])])
            .filter(|p| p[2] > 0.0)
            .collect();
        own.sort_by(|a, b| a[0].total_cmp(&b[0]).then(a[2].total_cmp(&b[2])));
        let n = (line.long / STEP) as usize + 12;
        let mut count = vec![0u32; n];
        for p in own.iter().filter(|p| p[2] < TALL[1] && p[1].abs() < 0.03) {
            count[(((p[0] + 0.05) / STEP) as usize).min(n - 1)] += 1;
        }
        let sums: Vec<u32> = count.windows(LONG).map(|w| w.iter().sum()).collect();
        // What is usual along the pipe: stray points, or a rough surface.
        let mut sorted = sums.clone();
        sorted.sort_unstable();
        let usual = sorted.get(sorted.len() / 2).copied().unwrap_or(0);
        for (k, sum) in sums.iter().enumerate() {
            let near = &sums[k.saturating_sub(8)..(k + 9).min(sums.len())];
            let first = near
                .iter()
                .position(|v| v == near.iter().max().unwrap_or(&0));
            let is_top = first == Some(k - k.saturating_sub(8));
            if !is_top || *sum < 5.max(5 * usual) {
                continue;
            }
            let middle = (k as f64 + LONG as f64 / 2.0) * STEP - 0.05;
            let from = own.partition_point(|p| p[0] < middle - 0.06);
            let to = own.partition_point(|p| p[0] < middle + 0.06);
            let c = &own[from..to];
            let measured = compact(c).filter(|_| *sum >= 8);
            // Of others only the place is known.
            const USUAL: f64 = 0.06;
            let rest =
                || (!goes_on(c, middle, 0.0, USUAL + 0.01)).then_some((middle, 0.0, USUAL, 0.032));
            let Some((t, x, tall, wide)) = measured.or_else(rest) else {
                continue;
            };
            let at = |h: f64| {
                let off = add(mul(line.side, x), mul(line.up, s * (line.radius + h)));
                add(line.start, add(mul(line.axis, t), off))
            };
            // A rod or a clamp of a hanger, or a branch.
            let other = |o: usize| o == i;
            let taken = [0.5 * tall, tall, tall + 0.05]
                .iter()
                .any(|h| scene.surfaces.nearest(at(*h), 0.03, other).is_some());
            let up = scene.above(at(tall)).map_or(1.0, |a| a.0);
            if taken || kind == "upright" && up < 0.02 {
                continue;
            }
            out.push(Head {
                foot: at(0.0),
                tip: at(tall),
                axis: Some(line.axis),
                wide,
                points: c.len(),
                on: Some(i),
                kind,
                clear: measured.is_some(),
            });
        }
    }
    out
}

/// Middle along and across, height and width of a small thing. None if it is
/// too large, or goes on beyond the size of a sprinkler.
fn compact(c: &[[f64; 3]]) -> Option<(f64, f64, f64, f64)> {
    const LEAST: usize = 5;
    // Without the strays around it.
    let mid = |own: &[&[f64; 3]], i: usize| {
        let mut v: Vec<f64> = own.iter().map(|p| p[i]).collect();
        v.sort_by(f64::total_cmp);
        v.get(v.len() / 2).copied().unwrap_or(0.0)
    };
    let all: Vec<&[f64; 3]> = c.iter().filter(|p| p[2] < TALL[1] + 0.02).collect();
    let (t, x) = (mid(&all, 0), mid(&all, 1));
    let is_near = |p: &&&[f64; 3]| (p[0] - t).hypot(p[1] - x) < 0.055;
    let own: Vec<&[f64; 3]> = all.iter().filter(is_near).copied().collect();
    if own.len() < LEAST {
        return None;
    }
    let q = |i: usize, s: f64| {
        let mut v: Vec<f64> = own.iter().map(|p| p[i]).collect();
        v.sort_by(f64::total_cmp);
        v[((v.len() - 1) as f64 * s).round() as usize]
    };
    let (long, across) = (q(0, 0.95) - q(0, 0.05), q(1, 0.95) - q(1, 0.05));
    let tall = q(2, 0.95) + 0.002;
    let fits = long < WIDE && across < WIDE && (TALL[0]..TALL[1]).contains(&tall);
    let middle = |i: usize| (q(i, 0.05) + q(i, 0.95)) / 2.0;
    (fits && !goes_on(c, t, x, tall)).then(|| (middle(0), middle(1), tall, long.max(across)))
}

/// Whether it goes on right away, as a rod does. Farther up may be the slab.
fn goes_on(c: &[[f64; 3]], t: f64, x: f64, tall: f64) -> bool {
    let near = c.iter().filter(|p| (p[0] - t).hypot(p[1] - x) < 0.03);
    let (own, more): (Vec<&[f64; 3]>, Vec<&[f64; 3]>) = near
        .filter(|p| p[2] < tall + 0.05 && !(tall..tall + 0.012).contains(&p[2]))
        .partition(|p| p[2] < tall);
    5 * more.len() >= own.len()
}

/// One at the lower end of a short upright pipe.
fn below_drop(near: &Near, scene: &Scene, i: usize) -> Option<Head> {
    let e = &scene.others[i];
    let Shape::Cylinder { start, end, radius } = e.shape else {
        return None;
    };
    let piped = matches!(e.class, ItemType::Pipe | ItemType::Conduit);
    if !piped || unit(sub(end, start))[2].abs() < 0.95 {
        return None;
    }
    let (low, high) = if start[2] < end[2] {
        (start, end)
    } else {
        (end, start)
    };
    if radius > 0.03 || scene.over_floor(low) < LOW || high[2] - low[2] > 2.5 {
        return None;
    }
    let mut list = vec![];
    let end = add(low, [0.0, 0.0, -0.2]);
    near.along(end, low, 0.06, |p, _| {
        let d = sub(p, low);
        if d[0].hypot(d[1]) < 0.05 && (0.0..0.2).contains(&-d[2]) {
            list.push([d[0], d[1], -d[2]]);
        }
    });
    let (x, y, tall, wide) = compact(&list)?;
    Some(Head {
        foot: low,
        tip: add(low, [x, y, -tall]),
        axis: None,
        wide,
        points: list.len(),
        on: Some(i),
        kind: "pendent",
        clear: true,
    })
}

/// Small things that stick out of a hung ceiling.
fn under_ceilings(near: &Near, scene: &Scene) -> Vec<Head> {
    const CELL: f64 = 0.025;
    let hung: Vec<_> = scene.hung_ceilings().collect();
    if hung.is_empty() {
        return vec![];
    }
    let points: Vec<(V3, f64)> = near
        .places()
        .filter_map(|p| {
            let at = [p[0], p[1]];
            hung.iter().find_map(|s| {
                let up = s.top - s.thickness - p[2];
                if !(-0.05..0.18).contains(&up) || !s.covers(at) {
                    return None;
                }
                let up = s.bottom_at(at) - p[2];
                (0.012..0.13).contains(&up).then_some((p, up))
            })
        })
        .collect();
    let mut cells: HashMap<[i32; 2], Vec<usize>> = HashMap::new();
    for (i, (p, _)) in points.iter().enumerate() {
        let c = [p[0], p[1]].map(|v| (v / CELL).floor() as i32);
        cells.entry(c).or_default().push(i);
    }
    let mut keys: Vec<[i32; 2]> = cells.keys().copied().collect();
    keys.sort_unstable();
    let mut out = vec![];
    for first in keys {
        let Some(mut own) = cells.remove(&first) else {
            continue;
        };
        let mut open = vec![first];
        while let Some(c) = open.pop() {
            for k in 0..9 {
                let next = [c[0] + k / 3 - 1, c[1] + k % 3 - 1];
                if let Some(more) = cells.remove(&next) {
                    own.extend(more);
                    open.push(next);
                }
            }
        }
        let list: Vec<[f64; 3]> = own
            .iter()
            .map(|i| [points[*i].0[0], points[*i].0[1], points[*i].1])
            .collect();
        let Some((x, y, tall, wide)) = compact(&list) else {
            continue;
        };
        let z = points[own[0]].0[2] + points[own[0]].1;
        let tip = [x, y, z - tall];
        // What sticks out at the edge of a ceiling belongs to that edge.
        let beside = [[0.2, 0.0], [-0.2, 0.0], [0.0, 0.2], [0.0, -0.2]];
        let mut around = beside.iter().map(|d| [x + d[0], y + d[1]]);
        let at_edge = !around.all(|p| hung.iter().any(|s| s.covers(p)));
        if at_edge || scene.surfaces.nearest(tip, 0.06, |_| false).is_some() {
            continue;
        }
        out.push(Head {
            foot: [x, y, z],
            tip,
            axis: None,
            wide,
            points: list.len(),
            on: None,
            kind: "recessed",
            clear: true,
        });
    }
    out
}
