//! Tells apart the round things that are found as cylinders: pipes, conduits,
//! round ducts, bollards and mullions. Posts, table legs, gas bottles and
//! rounded corners are left out.
//!
//! One cylinder alone says little. What stands around it, what it connects to
//! and how it bends says more, so evidence is passed on along the runs. What
//! stays unclear gets a low confidence instead of a guess.

use crate::elements::{Element, Shape};
use crate::error::Result;
use crate::fit::Cache;
use crate::geom::{across, add, cross, dot, length, mul, sub, unit, V3};
use crate::items::ItemType;
use crate::runs::Run;
use crate::thin::within;
use crate::tile::{TileKey, TILE_SIZE_M, UNITS_PER_M};
use rayon::prelude::*;
use std::f64::consts::PI;

/// Outside diameters of conduit from 2 inches up. All but the first are also
/// those of steel pipe.
const CONDUIT_OD: [f64; 8] = [
    0.0558, 0.0603, 0.0730, 0.0889, 0.1016, 0.1143, 0.1413, 0.1683,
];
/// Bends of conduit have at least this radius, as a multiple of the diameter.
/// Elbows of pipes and ducts have 1.5 or less.
const SWEEP: f64 = 2.6;
const TIGHT: f64 = 2.0;

/// What a cylinder is.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Kind {
    /// A type and how sure it is, from 0 to 1. Below 0.7 it needs a look.
    Is(ItemType, f64),
    /// Short and standing on a floor: legs, rail posts, supports, bottles.
    Post,
    /// Part of a wall or a vehicle.
    Rounded,
    /// In a row of conduits or cables that touch, so none can be measured.
    Row,
}

/// A thinned point near a run, along it and across.
struct Near {
    t: f64,
    x: f64,
    y: f64,
    /// Its direction in the same axes; zero if it has none.
    n: V3,
    level: bool,
}

/// Points up to `reach` from the surface of a run and `beyond` its ends.
fn around(cache: &Cache, run: &Run, reach: f64, beyond: f64) -> Result<Vec<Near>> {
    let (axis, long) = (run.axis(), run.length());
    let (e1, e2) = across(axis);
    let far = run.radius + reach;
    let mut keys = vec![];
    let steps = ((long + 2.0 * beyond) / 1.0).ceil() as usize;
    for k in 0..=steps {
        let t = -beyond + (long + 2.0 * beyond) * k as f64 / steps as f64;
        let p = add(run.start, mul(axis, t));
        // Half a step and the reach fit into one tile, so corners suffice.
        for i in 0..8 {
            let out = |bit: i32| if i & bit == 0 { -1.0 } else { 1.0 } * (far + 0.5);
            keys.push(TileKey::at(add(p, [out(1), out(2), out(4)])));
        }
    }
    keys.sort_unstable();
    keys.dedup();
    let mut out = vec![];
    for key in keys {
        let Some(records) = cache.get(key)? else {
            continue;
        };
        let from = sub(key.corner(), run.start);
        // The part of the run in this tile.
        let middle = [TILE_SIZE_M / 2.0; 3];
        let t = dot(add(from, middle), axis);
        let ends = [t - 3.5 - far, t + 3.5 + far].map(|t| t.clamp(-beyond, long + beyond));
        let ends = ends.map(|t| sub(mul(axis, t), from));
        let lo = [0, 1, 2].map(|i| ends[0][i].min(ends[1][i]) - far);
        let hi = [0, 1, 2].map(|i| ends[0][i].max(ends[1][i]) + far);
        for r in within(&records, lo, hi) {
            let d = [0, 1, 2].map(|i| f64::from(r.pos[i]) / UNITS_PER_M + from[i]);
            let t = dot(d, axis);
            if t < -beyond || t > long + beyond {
                continue;
            }
            let (x, y) = (dot(d, e1), dot(d, e2));
            if x * x + y * y < far * far {
                let n = r.normal().unwrap_or([0.0; 3]);
                out.push(Near {
                    t,
                    x,
                    y,
                    n: [dot(n, axis), dot(n, e1), dot(n, e2)],
                    level: n[2].abs() > 0.9,
                });
            }
        }
    }
    Ok(out)
}

/// Flat surfaces that go on from the cylinder.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Flush {
    No,
    /// One runs through it, as panes and louvers do in a frame.
    Through,
    /// The same, but it rises again beside the cylinder: more of the same.
    Wavy,
    /// Two touch it in different directions: it rounds off a corner.
    Corner,
}

fn flush(near: &[Near], run: &Run) -> Flush {
    /// Directions of surfaces, 15 degrees each.
    const TURNS: usize = 12;
    const LONG: f64 = 0.1;
    let (r, long) = (run.radius, run.length());
    let bins = (long / LONG).ceil().max(1.0) as usize;
    // Per part of the length and direction: seen on one side and the other,
    // for surfaces through the cylinder and for those that touch it.
    let mut through = vec![[0u8; TURNS]; bins];
    let mut touch = vec![[false; TURNS]; bins];
    let mut crest = vec![[false; TURNS]; bins];
    for p in near {
        let d = p.x.hypot(p.y);
        let flat = p.n[1].hypot(p.n[2]);
        if p.t < 0.0 || p.t >= long || d < r + 0.012 || d > r + 0.09 || flat < 0.6 {
            continue;
        }
        let (nx, ny) = (p.n[1] / flat, p.n[2] / flat);
        let off = (nx * p.x + ny * p.y).abs();
        let turn = (ny.atan2(nx) / PI).rem_euclid(1.0);
        let turn = ((turn * TURNS as f64) as usize).min(TURNS - 1);
        let bin = ((p.t / LONG) as usize).min(bins - 1);
        // Sides are told by a direction that does not depend on its sign.
        let (ux, uy) = if ny < 0.0 { (-nx, -ny) } else { (nx, ny) };
        if off < 0.6 * r {
            let side = p.y * ux - p.x * uy > 0.0;
            through[bin][turn] |= 1 << u8::from(side);
        }
        if (off - r).abs() < 0.006 && flat > 0.95 {
            touch[bin][turn] = true;
        }
        // Not the cylinder itself, whose surface faces away from the axis.
        let aside = (p.y * ux - p.x * uy).abs() > 1.2 * r;
        if aside && (0.7 * r..1.35 * r).contains(&off) && flat > 0.9 {
            crest[bin][turn] = true;
        }
    }
    let share =
        |hit: &dyn Fn(usize) -> bool| (0..bins).filter(|&b| hit(b)).count() as f64 / bins as f64;
    let next = |k: usize| (k + 1) % TURNS;
    // After half a turn the sides are swapped.
    let on = |b: usize, k: usize| match (k + 1 < TURNS, through[b][next(k)]) {
        (true, bits) | (false, bits @ (0 | 3)) => through[b][k] | bits,
        (false, bits) => through[b][k] | (3 - bits),
    };
    if (0..TURNS).any(|k| share(&|b| on(b, k) == 3) >= 0.5) {
        let wavy = (0..TURNS).any(|k| share(&|b| crest[b][k] || crest[b][next(k)]) >= 0.5);
        return if wavy { Flush::Wavy } else { Flush::Through };
    }
    let touches: Vec<usize> = (0..TURNS)
        .filter(|&k| share(&|b| touch[b][k] || touch[b][next(k)]) >= 0.6)
        .collect();
    let corner = touches.iter().any(|a| {
        touches.iter().any(|b| {
            let apart = a.abs_diff(*b);
            (3..=TURNS - 3).contains(&apart)
        })
    });
    if corner {
        Flush::Corner
    } else {
        Flush::No
    }
}

/// How an upright cylinder stands on a floor.
#[derive(Clone, Copy, Debug)]
struct Stand {
    /// Top above that floor.
    height: f64,
    /// Height of that floor in the building.
    z: f64,
    /// Something narrow goes on above the top.
    goes_on: bool,
    /// Eighths of the circle around the top with something next to it.
    beside: u32,
}

/// Number of heights at which level bars leave an upright cylinder on both
/// sides, as in a window. The panes themselves do not show in a scan.
fn crossings(near: &[Near], run: &Run) -> usize {
    const STEP: f64 = 0.04;
    /// Directions across, 15 degrees each, and distances of 5 cm.
    const TURNS: usize = 24;
    const FAR: usize = 5;
    if run.axis()[2].abs() < 0.97 {
        return 0;
    }
    let (r, long) = (run.radius, run.length());
    let bins = (long / STEP).ceil() as usize;
    let mut bars = vec![[0u8; TURNS]; bins];
    for p in near {
        let out = p.x.hypot(p.y) - r - 0.04;
        // Not at the ends, where any frame has a sill and a head.
        if p.t < 0.15 || p.t > long - 0.15 || out < 0.0 {
            continue;
        }
        let turn = ((p.y.atan2(p.x) / PI + 1.0) / 2.0 * TURNS as f64) as usize % TURNS;
        if let (Some(b), step @ ..FAR) =
            (bars.get_mut((p.t / STEP) as usize), (out / 0.05) as usize)
        {
            b[turn] |= 1 << step;
        }
    }
    let reaches = |b: usize, k: usize| {
        let both = bars[b][k % TURNS] | bars[b][(k + 1) % TURNS];
        both.count_ones() >= FAR as u32 - 1
    };
    let mut most = 0;
    for k in 0..TURNS / 2 {
        let mut count = 0;
        let mut b = 0;
        while b < bins {
            let from = b;
            while b < bins && reaches(b, k) && reaches(b, k + TURNS / 2) {
                b += 1;
            }
            // A bar is narrow; a wall behind goes all the way.
            if (1..=4).contains(&(b - from)) {
                count += 1;
            }
            b += 1;
        }
        most = most.max(count);
    }
    most
}

fn stand(near: &[Near], run: &Run) -> Option<Stand> {
    let up = run.axis()[2];
    if up.abs() < 0.97 {
        return None;
    }
    let (r, long) = (run.radius, run.length());
    // Height above the lower end.
    let height = |p: &Near| if up > 0.0 { p.t } else { long - p.t };
    let eighth = |p: &Near| 1u32 << ((p.y.atan2(p.x) / PI + 1.0) * 4.0).min(7.0) as u32;
    const STEP: f64 = 0.03;
    const LOW: f64 = -0.15;
    let mut floor = [0u32; 21];
    let (mut above, mut beside) = (0u32, 0u32);
    for p in near {
        let (h, d) = (height(p), p.x.hypot(p.y));
        if p.level && d > r + 0.03 && d < r + 0.3 && h > LOW {
            if let Some(f) = floor.get_mut(((h - LOW) / STEP) as usize) {
                *f |= eighth(p);
            }
        }
        let over = h - long;
        if d < r + 0.02 && over > 0.06 + 0.5 * r && over < 0.6 {
            above |= 1 << (over / 0.05) as u32;
        }
        if d > r + 0.03 && d < r + 0.2 && over.abs() < 0.1 {
            beside |= eighth(p);
        }
    }
    let foot = (0..floor.len() - 1)
        .find(|&i| (floor[i] | floor[i + 1]).count_ones() >= 4)
        .map(|i| LOW + (i + 1) as f64 * STEP)?;
    Some(Stand {
        height: long - foot,
        z: run.start[2].min(run.end[2]) + foot,
        goes_on: above.count_ones() >= 3,
        beside: beside.count_ones(),
    })
}

/// How two runs meet.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Joint {
    /// One goes on as the other, with the same size or another.
    Straight,
    /// A bend; its radius over the diameter where the points confirm it.
    Bend(Option<f64>),
    /// The end of one meets the side of the other.
    Tee,
}

struct Link {
    a: usize,
    b: usize,
    joint: Joint,
}

/// Where two lines are closest, along each of them, and how far apart.
fn closest(a: &Run, b: &Run) -> Option<(f64, f64, f64)> {
    let (u, v) = (a.axis(), b.axis());
    let c = cross(u, v);
    let c2 = dot(c, c);
    if c2 < 0.03 {
        return None;
    }
    let d = sub(b.start, a.start);
    let s = dot(cross(d, v), c) / c2;
    let t = dot(cross(d, u), c) / c2;
    Some((s, t, dot(d, c).abs() / c2.sqrt()))
}

fn joint(a: &Run, b: &Run) -> Option<Joint> {
    let od = 2.0 * a.radius.max(b.radius);
    let ratio = a.radius.min(b.radius) / a.radius.max(b.radius);
    let cos = dot(a.axis(), b.axis()).abs();
    if cos > 0.996 {
        // On one line, one after the other.
        let axis = a.axis();
        let place = |p: V3| dot(sub(p, a.start), axis);
        let (s, e) = (place(b.start), place(b.end));
        let gap = s.min(e) - a.length();
        let gap = if gap > -0.05 { gap } else { -s.max(e) };
        let near = if s.min(e) > 0.0 {
            sub(a.end, if s < e { b.start } else { b.end })
        } else {
            sub(a.start, if s < e { b.end } else { b.start })
        };
        let off = length(sub(near, mul(axis, dot(near, axis))));
        let (reach, side) = if ratio > 0.95 {
            (3.0, 0.3 * od)
        } else {
            (0.3 + 2.0 * od, 0.35 * od)
        };
        return ((-0.05..reach).contains(&gap) && off < side && ratio > 0.4)
            .then_some(Joint::Straight);
    }
    let (s, t, off) = closest(a, b)?;
    if off > 0.25 * od + 0.015 {
        return None;
    }
    // How far each run would have to go on to get there.
    let beyond = |x: f64, long: f64| if x < long / 2.0 { -x } else { x - long };
    let (ga, gb) = (beyond(s, a.length()), beyond(t, b.length()));
    let far = 0.35 + 1.5 * od;
    if ratio > 0.93 && ga > -0.3 * od && gb > -0.3 * od && ga.max(gb) < 1.7 {
        return Some(Joint::Bend(None));
    }
    let tee = |end: f64, side: f64| end > -0.1 && end < far && side < 0.0;
    let on_a = tee(gb, ga) && b.radius < 1.05 * a.radius;
    let on_b = tee(ga, gb) && a.radius < 1.05 * b.radius;
    (on_a || on_b).then_some(Joint::Tee)
}

/// Radius of the bend between two runs over their diameter, if the points
/// follow it.
fn bend(cache: &Cache, a: &Run, b: &Run) -> Result<Option<f64>> {
    const PLACES: usize = 9;
    let Some((s, t, _)) = closest(a, b) else {
        return Ok(None);
    };
    let corner = mul(
        add(
            add(a.start, mul(a.axis(), s)),
            add(b.start, mul(b.axis(), t)),
        ),
        0.5,
    );
    // From the corner along each run.
    let toward = |r: &Run, x: f64| {
        let out = if x < r.length() / 2.0 { 1.0 } else { -1.0 };
        mul(r.axis(), out)
    };
    let (u, v) = (toward(a, s), toward(b, t));
    let gap = |r: &Run, x: f64| {
        if x < r.length() / 2.0 {
            -x
        } else {
            x - r.length()
        }
    };
    let (ga, gb) = (gap(a, s), gap(b, t));
    if (ga - gb).abs() > 0.05 + 0.4 * ga.max(gb) {
        return Ok(None);
    }
    let half = dot(u, v).clamp(-1.0, 1.0).acos() / 2.0;
    let middle = unit(add(u, v));
    let (r, od) = ((a.radius + b.radius) / 2.0, a.radius + b.radius);
    let mut best: Option<(f64, usize)> = None;
    let near_corner = Run {
        start: corner,
        end: add(corner, mul(middle, 0.05)),
        ..a.clone()
    };
    let points = around(
        cache,
        &near_corner,
        ga.max(gb).max(0.0) + 0.1,
        ga.max(gb) + 0.2,
    )?;
    let (e1, e2) = across(near_corner.axis());
    let place = |p: &Near| {
        let across = add(mul(e1, p.x), mul(e2, p.y));
        add(add(corner, mul(near_corner.axis(), p.t)), across)
    };
    let points: Vec<V3> = points.iter().map(place).collect();
    for radius in [
        0.8, 1.0, 1.35, 1.7, 2.1, 2.6, 3.2, 4.0, 5.0, 6.5, 8.0, 10.0, 13.0,
    ] {
        let bend = radius * od;
        // Where it starts on each run; the runs show that no straight part is
        // longer than this.
        let start = bend / half.tan();
        if start > ga.max(gb) + 0.08 + 0.3 * od || start < 0.5 * ga.min(gb) - 0.05 {
            continue;
        }
        let center = add(corner, mul(middle, bend / half.sin()));
        let turn = PI - 2.0 * half;
        let side = unit(sub(u, mul(middle, dot(u, middle))));
        let mut on = 0;
        for k in 0..PLACES {
            let angle = ((k as f64 + 0.5) / PLACES as f64 - 0.5) * turn;
            let out = add(mul(middle, -angle.cos()), mul(side, angle.sin()));
            let p = add(center, mul(out, bend));
            let along = add(mul(middle, angle.sin()), mul(side, angle.cos()));
            let hits = points.iter().filter(|q| {
                let d = sub(**q, p);
                let t = dot(d, along);
                t.abs() < 0.02 && (length(sub(d, mul(along, t))) - r).abs() < 0.007
            });
            if hits.count() >= 6 {
                on += 1;
            }
        }
        if best.is_none_or(|b| on > b.1) {
            best = Some((radius, on));
        }
    }
    Ok(best.filter(|b| b.1 >= 6).map(|b| b.0))
}

/// Number of runs of the same size next to this one, up to some diameters away.
fn beside(runs: &[Run], i: usize, diameters: f64) -> usize {
    let a = &runs[i];
    let (axis, long, od) = (a.axis(), a.length(), 2.0 * a.radius);
    let next = runs.iter().enumerate().filter(|(j, b)| {
        if *j == i || (b.radius / a.radius - 1.0).abs() > 0.05 || dot(axis, b.axis()).abs() < 0.995
        {
            return false;
        }
        let place = |p: V3| dot(sub(p, a.start), axis);
        let (s, e) = (place(b.start), place(b.end));
        let shared = s.max(e).min(long) - s.min(e).max(0.0);
        let d = sub(mul(add(b.start, b.end), 0.5), a.start);
        let off = length(sub(d, mul(axis, dot(d, axis))));
        shared > 0.4 * long.min(b.length()) && off > 0.9 * od && off < diameters * od
    });
    next.count()
}

/// Whether an end of a run leads into a rectangular duct.
fn meets(run: &Run, ducts: &[Element]) -> bool {
    let axis = run.axis();
    [(run.start, -1.0), (run.end, 1.0)]
        .iter()
        .any(|(end, out)| {
            (0..8).any(|k| {
                let p = add(*end, mul(axis, out * k as f64 * 0.08));
                ducts.iter().any(|d| in_box(p, &d.shape))
            })
        })
}

fn in_box(p: V3, shape: &Shape) -> bool {
    let Shape::Box {
        start,
        end,
        width,
        height,
        up,
    } = *shape
    else {
        return false;
    };
    let (axis, d) = (unit(sub(end, start)), sub(p, start));
    let side = unit(cross(up, axis));
    let t = dot(d, axis);
    (-0.05..length(sub(end, start)) + 0.05).contains(&t)
        && dot(d, side).abs() < width / 2.0 + 0.02
        && dot(d, cross(axis, side)).abs() < height / 2.0 + 0.02
}

fn is_near(value: f64, list: &[f64], within: f64) -> bool {
    list.iter().any(|v| (v - value).abs() <= within)
}

/// Evidence for a round duct above 0, for a pipe below.
fn duct_evidence(run: &Run, twins: usize, resized: bool, ducts: &[Element]) -> f64 {
    let od = 2.0 * run.radius;
    // Large pipes are rare, small ducts too.
    let mut sum = match od {
        d if d < 0.1 => -3.5,
        d if d < 0.14 => -2.5,
        d if d < 0.2 => -1.5,
        d if d < 0.24 => -0.4,
        d if d < 0.3 => 0.8,
        d if d < 0.36 => 1.6,
        _ => 2.2,
    };
    if od >= 0.2 {
        // Sheet metal comes in whole inches, steel pipe does not.
        let sheet = [8.0, 9.0, 10.0, 11.0, 12.0, 13.0].map(|v| v * 0.0254 + 0.001);
        if is_near(od, &sheet, 0.0025) {
            sum += 0.5;
        }
        if is_near(od, &[0.2191, 0.2731, 0.3239], 0.002) {
            sum -= 0.8;
        }
        if resized {
            sum += 0.5;
        }
    }
    // Supply and return run side by side.
    if twins > 0 {
        sum -= 1.6;
    }
    if meets(run, ducts) {
        sum += 3.0;
    }
    sum
}

/// Evidence for conduit above 0, for a pipe below.
fn conduit_evidence(run: &Run, row: usize, bends: &[f64], from_floor: bool) -> f64 {
    let od = 2.0 * run.radius;
    // Conduits come out of a floor in rows.
    let mut sum = if from_floor && row >= 2 { 0.0 } else { -1.5 };
    if !is_near(od, &CONDUIT_OD, 0.0025 + 0.01 * od) {
        sum -= 2.0;
    }
    if (od - CONDUIT_OD[0]).abs() < 0.0008 {
        sum += 0.4;
    }
    // Pipes come in pairs, conduits in rows.
    sum += match row {
        0 | 1 => 0.0,
        2 => 0.5,
        3 => 1.2,
        _ => 2.0,
    };
    for b in bends {
        if *b >= SWEEP {
            sum += 3.0;
        } else if *b <= TIGHT {
            sum -= 1.5;
        }
    }
    sum
}

/// Passes evidence on along connected runs.
fn spread(own: &[f64], links: &[(usize, usize, f64)]) -> Vec<f64> {
    const ROUNDS: usize = 12;
    let mut total = vec![0.0; own.len()];
    for (a, b, w) in links {
        total[*a] += w;
        total[*b] += w;
    }
    let mut sum = own.to_vec();
    for _ in 0..ROUNDS {
        let mut next = own.to_vec();
        for &(a, b, w) in links {
            next[a] += w * sum[b].clamp(-3.0, 3.0) / (0.5 + total[a]);
            next[b] += w * sum[a].clamp(-3.0, 3.0) / (0.5 + total[b]);
        }
        sum = next;
    }
    sum
}

/// How sure a type is with so much evidence for or against it.
pub(crate) fn sure(evidence: f64) -> f64 {
    let c = (0.5 + 0.15 * evidence.abs()).min(0.95);
    (c * 100.0).round() / 100.0
}

/// What the runs are. `ducts` are the rectangular ones known so far, `floors`
/// the heights of the floors.
pub(crate) fn kinds(
    cache: &Cache,
    runs: &[Run],
    ducts: &[Element],
    floors: &[f64],
) -> Result<Vec<Kind>> {
    let looks: Vec<(Flush, Option<Stand>, usize)> = runs
        .par_iter()
        .map(|r| {
            let near = around(cache, r, 0.32, 0.62)?;
            Ok((flush(&near, r), stand(&near, r), crossings(&near, r)))
        })
        .collect::<Result<_>>()?;

    let mut links: Vec<Link> = (0..runs.len())
        .into_par_iter()
        .flat_map_iter(|a| {
            (a + 1..runs.len()).filter_map(move |b| {
                let apart = sub(
                    add(runs[a].start, runs[a].end),
                    add(runs[b].start, runs[b].end),
                );
                let reach = runs[a].length() + runs[b].length() + 8.0;
                let joint = (length(apart) < reach).then(|| joint(&runs[a], &runs[b]))??;
                Some(Link { a, b, joint })
            })
        })
        .collect();
    links.par_iter_mut().try_for_each(|l| -> Result<()> {
        if let Joint::Bend(radius) = &mut l.joint {
            *radius = bend(cache, &runs[l.a], &runs[l.b])?;
        }
        Ok(())
    })?;

    let mut bends = vec![vec![]; runs.len()];
    let mut resized = vec![false; runs.len()];
    for l in &links {
        // Between short pieces it could be the frame of a car.
        let (la, lb) = (runs[l.a].length(), runs[l.b].length());
        let real = la.min(lb) > 0.5 && la.max(lb) > 1.0;
        if let (true, Joint::Bend(Some(r))) = (real, l.joint) {
            bends[l.a].push(r);
            bends[l.b].push(r);
        }
        let ratio = runs[l.a].radius / runs[l.b].radius;
        if l.joint == Joint::Straight && !(0.94..1.06).contains(&ratio) {
            resized[l.a] = true;
            resized[l.b] = true;
        }
    }
    let next_to = |diameters: f64| -> Vec<usize> {
        let all = (0..runs.len()).into_par_iter();
        all.map(|i| beside(runs, i, diameters)).collect()
    };
    let (twins, rows) = (next_to(3.2), next_to(5.0));
    let duct: Vec<f64> = (0..runs.len())
        .map(|i| duct_evidence(&runs[i], twins[i], resized[i], ducts))
        .collect();
    let conduit: Vec<f64> = (0..runs.len())
        .map(|i| {
            let from_floor = looks[i].1.is_some_and(|s| s.height < 1.6);
            conduit_evidence(&runs[i], rows[i], &bends[i], from_floor)
        })
        .collect();
    let weights = |tee: f64| -> Vec<(usize, usize, f64)> {
        let of = |j: &Joint| if *j == Joint::Tee { tee } else { 1.0 };
        links.iter().map(|l| (l.a, l.b, of(&l.joint))).collect()
    };
    let duct = spread(&duct, &weights(0.4));
    let conduit = spread(&conduit, &weights(0.0));

    let upright = |r: &Run| r.axis()[2].abs() > 0.97;
    let kind = |i: usize| -> Kind {
        let (run, od) = (&runs[i], 2.0 * runs[i].radius);
        let (flush, stand, bars) = &looks[i];
        // Ladders and carts are higher than bollards, and thin.
        let stand = stand.filter(|s| s.height < if od < 0.1 { 2.15 } else { 1.6 });
        let all_around = run.arc_deg >= 230.0;
        if *flush != Flush::No && od < 0.3 && stand.is_none_or(|_| od < 0.12) {
            if *flush == Flush::Wavy && !all_around {
                return Kind::Row;
            }
            let frame = *flush == Flush::Through && upright(run) && od < 0.16;
            if frame && run.length() >= 1.0 {
                return Kind::Is(ItemType::Mullion, if all_around { 0.6 } else { 0.75 });
            }
            if !all_around {
                return Kind::Rounded;
            }
        }
        // They could also be the clamps of a riser.
        if *bars >= 2 && stand.is_none() && run.arc_deg < 200.0 && od < 0.3 {
            return Kind::Is(ItemType::Mullion, 0.6);
        }
        let mut unsure = false;
        if let Some(s) = stand.filter(|_| conduit[i] <= 0.0) {
            // Rails are fixed to their posts, so they do not count as going on.
            let goes_on = links.iter().any(|l| {
                let other = match (l.a == i, l.b == i) {
                    (true, _) => &runs[l.b],
                    (_, true) => &runs[l.a],
                    _ => return false,
                };
                let rail = other.radius < 0.035 && other.axis()[2].abs() < 0.2;
                l.joint != Joint::Tee && !rail
            });
            let crowded = runs.iter().enumerate().any(|(j, b)| {
                let d = sub(b.start, run.start);
                j != i && upright(b) && d[0].hypot(d[1]) < 0.45 && d[2].abs() < 0.6
            });
            if !goes_on {
                if od >= 0.085 && s.height > 0.5 && !s.goes_on && s.beside <= 3 && !crowded {
                    // Buckets and drums stand on shelves too.
                    let ground = floors.iter().any(|f| (f - s.z).abs() < 0.3);
                    let sure = match (ground && s.height > 0.7, s.beside <= 1) {
                        (true, true) => 0.9,
                        (true, false) => 0.8,
                        _ => 0.6,
                    };
                    return Kind::Is(ItemType::Bollard, sure);
                }
                return Kind::Post;
            }
            unsure = od < 0.1 && s.height < 1.6;
        }
        // Sides of cars and trucks.
        let middle = (run.start[2] + run.end[2]) / 2.0;
        let floor = floors.iter().rfind(|f| **f <= middle);
        let low = floor.is_some_and(|f| middle - f < 1.7);
        let alone = twins[i] == 0 && !links.iter().any(|l| l.a == i || l.b == i);
        let up = run.axis()[2].abs();
        let slanted = (0.1..0.95).contains(&up) && run.length() < 1.5;
        let large = run.length() < 3.5 && od > 0.2 && run.arc_deg < 160.0;
        if low && alone && (slanted || large) {
            return Kind::Rounded;
        }
        // From the floor up, on its own: a column as likely as a duct.
        let column = od > 0.25 && looks[i].1.is_some() && alone;
        let unsure = unsure || column;
        let (class, sureness) = if conduit[i] > 0.0 && od < 0.18 {
            (ItemType::Conduit, sure(conduit[i]))
        } else if duct[i] > 0.0 {
            (ItemType::Duct, sure(duct[i]))
        } else {
            let doubt = if conduit[i] > -1.0 { 0.0 } else { 9.0f64 };
            (ItemType::Pipe, sure(duct[i]).min(0.6 + doubt))
        };
        Kind::Is(class, if unsure { sureness.min(0.6) } else { sureness })
    };
    Ok((0..runs.len()).map(kind).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(start: V3, end: V3, radius: f64) -> Run {
        Run {
            start,
            end,
            radius,
            rms: 0.001,
            shape: 0.0,
            points: 1000,
            arc_deg: 200.0,
            covered: 1.0,
            unseen: vec![],
        }
    }

    fn upright(height: f64, radius: f64) -> Run {
        run([0.0; 3], [0.0, 0.0, height], radius)
    }

    /// Points of a flat surface along the whole of a run: `off` from its axis,
    /// on the sides from `from` to `to`, facing the direction `turn` in degrees.
    fn wall(long: f64, turn: f64, off: f64, from: f64, to: f64) -> Vec<Near> {
        let (ny, nx) = turn.to_radians().sin_cos();
        let steps = |a: f64, b: f64| {
            let n = ((b - a) / 0.01).round() as usize;
            (0..=n).map(move |i| a + 0.01 * i as f64)
        };
        steps(0.0, long)
            .flat_map(|t| steps(from, to).map(move |s| (t, s)))
            .map(|(t, s)| Near {
                t,
                x: nx * off - ny * s,
                y: ny * off + nx * s,
                n: [0.0, nx, ny],
                level: false,
            })
            .collect()
    }

    /// A level patch around an upright run, at a height.
    fn ground(t: f64, from: f64, to: f64) -> Vec<Near> {
        let turns = (0..72).map(|k| f64::from(k) * 5f64.to_radians());
        turns
            .flat_map(|a| (0..40).map(move |k| (a, f64::from(k) * 0.01)))
            .filter(|(_, d)| (from..to).contains(d))
            .map(|(a, d)| Near {
                t,
                x: d * a.cos(),
                y: d * a.sin(),
                n: [1.0, 0.0, 0.0],
                level: true,
            })
            .collect()
    }

    #[test]
    fn panes_and_corners_are_told_from_free_cylinders() {
        let post = upright(2.0, 0.04);
        for turn in [0.0, 7.0, 50.0, 91.0, 178.0] {
            let pane = wall(2.0, turn, 0.0, -0.12, 0.12);
            assert_eq!(flush(&pane, &post), Flush::Through, "turned by {turn}");
            // On one side only, it ends at the cylinder.
            let half = wall(2.0, turn, 0.0, 0.0, 0.12);
            assert_eq!(flush(&half, &post), Flush::No, "turned by {turn}");
            let mut corner = wall(2.0, turn, 0.04, 0.0, 0.12);
            assert_eq!(flush(&corner, &post), Flush::No, "turned by {turn}");
            corner.extend(wall(2.0, turn + 90.0, 0.04, -0.12, 0.0));
            assert_eq!(flush(&corner, &post), Flush::Corner, "turned by {turn}");
        }
        assert_eq!(flush(&[], &post), Flush::No);
        // Over a small part of the length it is something else.
        assert_eq!(flush(&wall(0.5, 0.0, 0.0, -0.12, 0.12), &post), Flush::No);
    }

    #[test]
    fn what_stands_on_a_floor_is_measured_from_it() {
        // The floor is 5 cm above the lower end.
        let floor = ground(0.05, 0.05, 0.4);
        for run in [
            upright(1.0, 0.08),
            run([0.0, 0.0, 1.0], [0.0, 0.0, 0.0], 0.08),
        ] {
            let floor: Vec<Near> = floor
                .iter()
                .map(|p| Near {
                    t: if run.start[2] > 0.5 { 1.0 - p.t } else { p.t },
                    ..*p
                })
                .collect();
            let Some(s) = stand(&floor, &run) else {
                panic!("it stands on the floor");
            };
            assert!((s.height - 0.95).abs() < 0.04, "{s:?}");
            assert!((s.z - 0.05).abs() < 0.04, "{s:?}");
            assert!(!s.goes_on && s.beside == 0, "{s:?}");
        }
        let post = upright(1.0, 0.08);
        assert!(stand(&ground(0.6, 0.05, 0.4), &post).is_none());
        assert!(stand(&[], &post).is_none());
        let level = run([0.0; 3], [1.0, 0.0, 0.0], 0.08);
        assert!(stand(&floor, &level).is_none());
        // A shelf at the top, all around.
        let mut shelf = ground(0.0, 0.05, 0.4);
        shelf.extend(ground(1.0, 0.12, 0.2));
        assert_eq!(stand(&shelf, &post).map(|s| s.beside), Some(8));
    }

    #[test]
    fn window_bars_are_counted_but_not_walls() {
        let post = upright(2.0, 0.04);
        let bar = |height: f64| {
            wall(0.05, 90.0, 0.0, -0.32, 0.32)
                .into_iter()
                .map(move |p| Near {
                    t: p.t + height,
                    ..p
                })
        };
        let bars: Vec<Near> = bar(0.7).chain(bar(1.4)).collect();
        assert_eq!(crossings(&bars, &post), 2);
        // A sill and a head, as at any frame.
        let ends: Vec<Near> = bar(0.02).chain(bar(1.92)).collect();
        assert_eq!(crossings(&ends, &post), 0);
        assert_eq!(crossings(&wall(2.0, 90.0, 0.0, -0.32, 0.32), &post), 0);
        let one_side: Vec<Near> = bars.into_iter().filter(|p| p.x > 0.0).collect();
        assert_eq!(crossings(&one_side, &post), 0);
    }

    #[test]
    fn joints_between_runs() {
        let a = run([0.0; 3], [2.0, 0.0, 0.0], 0.05);
        let to = |start: V3, end: V3, radius: f64| joint(&a, &run(start, end, radius));
        let straight = Some(Joint::Straight);
        assert_eq!(to([2.3, 0.0, 0.0], [4.0, 0.0, 0.0], 0.05), straight);
        assert_eq!(to([4.0, 0.0, 0.0], [2.3, 0.0, 0.0], 0.05), straight);
        assert_eq!(to([-3.0, 0.0, 0.0], [-0.2, 0.0, 0.0], 0.05), straight);
        // The next size, but not the next pipe, or one of another line.
        assert_eq!(to([2.2, 0.0, 0.0], [4.0, 0.0, 0.0], 0.035), straight);
        assert_eq!(to([2.2, 0.0, 0.0], [4.0, 0.0, 0.0], 0.015), None);
        assert_eq!(to([2.3, 0.2, 0.0], [4.0, 0.2, 0.0], 0.05), None);
        assert_eq!(to([0.0, 0.2, 0.0], [2.0, 0.2, 0.0], 0.05), None);

        let bend = Some(Joint::Bend(None));
        assert_eq!(to([2.2, 0.2, 0.0], [2.2, 2.0, 0.0], 0.05), bend);
        assert_eq!(to([2.2, 0.2, 0.3], [2.2, 2.0, 0.3], 0.05), None);
        assert_eq!(to([1.0, 0.1, 0.0], [1.0, 2.0, 0.0], 0.03), Some(Joint::Tee));
        // They cross at a distance, or end far away.
        assert_eq!(to([1.0, -1.0, 0.2], [1.0, 1.0, 0.2], 0.03), None);
        assert_eq!(to([1.0, 1.0, 0.0], [1.0, 2.0, 0.0], 0.03), None);
    }

    #[test]
    fn neighbors_in_a_row_are_counted() {
        let row: Vec<Run> = (0..5)
            .map(|k| {
                let y = f64::from(k) * 0.12;
                run([0.0, y, 0.0], [3.0, y, 0.0], 0.03)
            })
            .collect();
        assert_eq!(beside(&row, 0, 3.2), 1);
        assert_eq!(beside(&row, 2, 5.0), 4);
        let mut mixed = row[..2].to_vec();
        mixed.push(run([0.0, 0.24, 0.0], [3.0, 0.24, 0.0], 0.05));
        mixed.push(run([5.0, 0.12, 0.0], [8.0, 0.12, 0.0], 0.03));
        assert_eq!(beside(&mixed, 1, 5.0), 1);
    }

    #[test]
    fn evidence_for_ducts_and_conduit() {
        let of = |od: f64| run([0.0; 3], [3.0, 0.0, 0.0], od / 2.0);
        assert!(duct_evidence(&of(0.35), 0, false, &[]) > 1.0);
        assert!(duct_evidence(&of(0.0603), 0, false, &[]) < -2.0);
        // Pipes run in pairs, and a wide one of a pipe size is a pipe.
        assert!(duct_evidence(&of(0.2191), 1, false, &[]) < 0.0);
        assert!(
            duct_evidence(&of(0.2191), 1, false, &[]) < duct_evidence(&of(0.21), 0, false, &[])
        );

        assert!(conduit_evidence(&of(0.0603), 0, &[], false) < 0.0);
        assert!(conduit_evidence(&of(0.0603), 0, &[5.0], false) > 0.0);
        assert!(conduit_evidence(&of(0.0603), 4, &[], false) > 0.0);
        assert!(conduit_evidence(&of(0.0603), 4, &[1.5], false) < 0.0);
        // Not a size that conduit has.
        assert!(conduit_evidence(&of(0.08), 4, &[], false) < 0.0);
    }

    #[test]
    fn evidence_is_passed_on_along_a_line() {
        let own = [3.0, -0.2, -0.2, -0.2];
        let got = spread(&own, &[(0, 1, 1.0), (1, 2, 1.0)]);
        assert!(got[1] > 0.0 && got[2] > 0.0, "{got:?}");
        assert_eq!(got[3], -0.2);
        assert_eq!(spread(&own, &[(0, 1, 0.0)]), own);
        assert_eq!((sure(0.0), sure(-1.0), sure(9.0)), (0.5, 0.65, 0.95));
    }
}
