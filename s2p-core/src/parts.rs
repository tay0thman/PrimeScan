//! Valves and flanges on pipes, and the bodies that a machine is made of.
//!
//! Somebody who looks at pictures says what is there and roughly where. Place
//! and size always come from the points, and what the points do not show is
//! refused or marked.

use crate::elements::{Basis, DetailBody, Element, Section, Shape};
use crate::error::{Error, Result};
use crate::geom::{across, add, cross, dot, length, mul, sub, unit, V3};
use crate::label::Surfaces;
use crate::look::over_points;
use crate::manifest::{Manifest, WorkFolder};
use crate::region::Region;
use crate::rng::Rng;
use crate::tile::UNITS_PER_M;
use std::collections::HashMap;

type P2 = [f64; 2];

/// Cells along a pipe and away from it, and parts of a turn.
const ALONG: f64 = 0.005;
const AWAY: f64 = 0.0025;
const SECTORS: usize = 24;
/// How far beyond the ends of a pipe its valve may be.
const BEYOND: f64 = 0.6;
/// Closest that points of something else count as its own.
const NEXT_TO: f64 = 0.006;

/// What can sit on a pipe.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    Flange,
    Valve,
}

/// How a body of a machine is measured.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Form {
    Box,
    /// In any of the three directions of its box.
    Cylinder,
    /// Upright, such as the bottom of a silo or a hood.
    Cone,
}

/// A body to measure in a box that is roughly known.
#[derive(Clone, Debug)]
pub struct Wanted {
    pub role: String,
    pub form: Form,
    pub region: Region,
}

/// A place where a pipe is thicker than elsewhere.
#[derive(Clone, Debug, PartialEq)]
pub struct Bump {
    /// Name of the pipe.
    pub id: String,
    pub middle: V3,
    pub long: f64,
    /// Largest diameter.
    pub wide: f64,
    /// Lengths and diameters of its steps, along the pipe.
    pub steps: Vec<[f64; 2]>,
}

fn refused(text: impl Into<String>) -> Error {
    Error::Input(text.into())
}

#[derive(Clone, Copy, Debug)]
struct Axis {
    start: V3,
    axis: V3,
    side: V3,
    up: V3,
    long: f64,
    radius: f64,
}

impl Axis {
    fn of(shape: &Shape) -> Option<Self> {
        let Shape::Cylinder { start, end, radius } = shape else {
            return None;
        };
        let run = sub(*end, *start);
        let axis = unit(run);
        let (side, up) = across(axis);
        Some(Self {
            start: *start,
            axis,
            side,
            up,
            long: length(run),
            radius: *radius,
        })
    }

    fn local(&self, p: V3) -> V3 {
        let d = sub(p, self.start);
        [dot(d, self.axis), dot(d, self.side), dot(d, self.up)]
    }

    fn at(&self, t: f64) -> V3 {
        add(self.start, mul(self.axis, t))
    }

    fn tube(&self, r: P2, radius: f64) -> Shape {
        Shape::Cylinder {
            start: self.at(r[0]),
            end: self.at(r[1]),
            radius,
        }
    }

    /// An upright box around a stretch of it.
    fn around(&self, t: P2, reach: f64) -> Region {
        let (a, b) = (self.at(t[0]), self.at(t[1]));
        let lo = [0, 1, 2].map(|i| a[i].min(b[i]) - reach);
        let hi = [0, 1, 2].map(|i| a[i].max(b[i]) + reach);
        Region {
            center: mul(add(lo, hi), 0.5),
            half: mul(sub(hi, lo), 0.5),
            turn: 0.0,
        }
    }
}

/// Something round about the axis of a pipe, and thicker than it.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Ring {
    from: f64,
    to: f64,
    radius: f64,
}

impl Ring {
    fn long(&self) -> f64 {
        self.to - self.from
    }
}

/// Points around a pipe by their place along it and their distance from it.
#[derive(Clone)]
struct Around {
    from: f64,
    least: f64,
    n: [usize; 2],
    /// How many, and in which parts of a turn.
    cells: Vec<(u32, u32)>,
}

impl Around {
    fn new(t: P2, radius: f64) -> Self {
        let far = 0.9 * radius + 0.12;
        let n = [(t[1] - t[0]) / ALONG, far / AWAY].map(|v| v.ceil().max(1.0) as usize);
        Self {
            from: t[0],
            least: radius + 0.006,
            n,
            cells: vec![(0, 0); n[0] * n[1]],
        }
    }

    fn add(&mut self, [t, x, y]: V3) {
        let i = (t - self.from) / ALONG;
        let k = (x.hypot(y) - self.least) / AWAY;
        if i >= 0.0 && k >= 0.0 && (i as usize) < self.n[0] && (k as usize) < self.n[1] {
            let turn = y.atan2(x) / std::f64::consts::TAU + 0.5;
            let sector = ((turn * SECTORS as f64) as usize).min(SECTORS - 1);
            let c = &mut self.cells[i as usize * self.n[1] + k as usize];
            *c = (c.0 + 1, c.1 | 1 << sector);
        }
    }

    fn merge(&mut self, o: &Self) {
        for (a, b) in self.cells.iter_mut().zip(&o.cells) {
            *a = (a.0 + b.0, a.1 | b.1);
        }
    }

    /// The outermost distance at which points go around the axis, not only on
    /// one side as those of something next to it. Looks at `more` cells to
    /// both sides along the pipe, too.
    fn outer(&self, i: usize, more: usize) -> Option<f64> {
        let rows = i.saturating_sub(more)..(i + more + 1).min(self.n[0]);
        let mut row = vec![(0u32, 0u32); self.n[1]];
        for i in rows {
            for (a, b) in row.iter_mut().zip(&self.cells[i * self.n[1]..]) {
                *a = (a.0 + b.0, a.1 | b.1);
            }
        }
        let window = |k: usize| {
            let part = &row[k..(k + 3).min(row.len())];
            part.iter().fold((0, 0), |s, c| (s.0 + c.0, s.1 | c.1))
        };
        let goes_around = |mask: u32| {
            // Most of 90 degrees.
            (0..SECTORS).any(|s| {
                let on = |j: &usize| mask >> ((s + j) % SECTORS) & 1 == 1;
                (0..6).filter(on).count() >= 5
            })
        };
        let mut k = (0..row.len()).rev().find(|k| goes_around(window(*k).1))?;
        while k > 0 && window(k - 1).0 > window(k).0 {
            k -= 1;
        }
        let part = row.iter().enumerate().skip(k).take(3);
        let (sum, n) = part.fold((0.0, 0.0), |(s, n), (j, c)| {
            let c = f64::from(c.0);
            (s + c * (self.least + (j as f64 + 0.5) * AWAY), n + c)
        });
        Some(sum / n)
    }

    fn profile(&self, more: usize) -> Vec<Option<f64>> {
        (0..self.n[0]).map(|i| self.outer(i, more)).collect()
    }

    /// Rings, looked for in thin slices and then in thicker ones, where there
    /// are too few points.
    fn rings(&self) -> Vec<Ring> {
        let mut out: Vec<Ring> = vec![];
        // A wall that the pipe goes into reaches as far as is looked.
        let most = self.least + (self.n[1] as f64 - 4.0) * AWAY;
        for more in 0..3 {
            for r in self.rings_in(&self.profile(more)) {
                let r = self.ends(r);
                let apart = |o: &Ring| r.from >= o.to - 0.006 || r.to <= o.from + 0.006;
                if r.long() > 0.011
                    && r.radius < most
                    && self.is_surface(&r)
                    && out.iter().all(apart)
                {
                    out.push(r);
                }
            }
        }
        out.sort_by(|a, b| a.from.total_cmp(&b.from));
        out
    }

    /// Whether the points are on the ring, with hardly any right outside of
    /// it. Clutter is spread evenly.
    fn is_surface(&self, r: &Ring) -> bool {
        let rows = |v: f64| (((v - self.from) / ALONG).round().max(0.0) as usize).min(self.n[0]);
        let cell = (r.radius - self.least) / AWAY;
        let count = |from: f64, to: f64| -> u32 {
            let [a, b] = [from, to].map(|v| (v.max(0.0) as usize).min(self.n[1]));
            let rows = rows(r.from)..rows(r.to);
            rows.flat_map(|i| &self.cells[i * self.n[1] + a..i * self.n[1] + b])
                .map(|c| c.0)
                .sum()
        };
        let (on, beyond) = (count(cell - 1.5, cell + 2.5), count(cell + 3.5, cell + 9.5));
        on >= 12 && 2 * beyond < on
    }

    /// The same ring from its first to its last points.
    fn ends(&self, r: Ring) -> Ring {
        let rows = |v: f64| (((v - self.from) / ALONG).max(0.0) as usize).min(self.n[0] - 1);
        let away = |v: f64| (((v - self.least) / AWAY).max(0.0) as usize).min(self.n[1] - 1);
        let band = away(r.radius - 0.004)..=away(r.radius + 0.004);
        let count = |i: usize| -> u32 {
            let row = &self.cells[i * self.n[1]..(i + 1) * self.n[1]];
            row[band.clone()].iter().map(|c| c.0).sum()
        };
        let inside: Vec<usize> = (rows(r.from)..=rows(r.to - 1e-9)).collect();
        let sum: u32 = inside.iter().map(|i| count(*i)).sum();
        // Single points around it do not count.
        let least = (f64::from(sum) / inside.len() as f64 * 0.25).max(0.5);
        let on: Vec<usize> = (inside.into_iter())
            .filter(|i| f64::from(count(*i)) > least)
            .collect();
        match (on.first(), on.last()) {
            (Some(a), Some(b)) => Ring {
                from: self.from + *a as f64 * ALONG,
                to: self.from + (*b + 1) as f64 * ALONG,
                ..r
            },
            _ => r,
        }
    }

    fn rings_in(&self, profile: &[Option<f64>]) -> Vec<Ring> {
        let mut out = vec![];
        let mut open: Option<(usize, usize, Vec<f64>)> = None;
        let mut close = |open: Option<(usize, usize, Vec<f64>)>| {
            let Some((a, b, mut v)) = open else { return };
            // Thinner ones are straps and noise.
            if v.len() >= 3 {
                v.sort_by(f64::total_cmp);
                out.push(Ring {
                    from: self.from + a as f64 * ALONG,
                    to: self.from + (b + 1) as f64 * ALONG,
                    radius: v[v.len() / 2],
                });
            }
        };
        for (i, r) in profile.iter().enumerate() {
            let Some(r) = *r else { continue };
            let goes_on = open.as_ref().is_some_and(|(_, b, v)| {
                let typical = v[v.len() / 2];
                i - b <= 2 && (r - typical).abs() < 0.006
            });
            if let (true, Some(o)) = (goes_on, &mut open) {
                o.1 = i;
                o.2.push(r);
            } else {
                close(open.take());
                open = Some((i, i, vec![r]));
            }
        }
        close(open);
        out
    }
}

/// Whether a ring stands out as far as a flange does, and not only as far as
/// a coupling.
fn is_flange(ring: &Ring, pipe: f64) -> bool {
    ring.radius >= 1.1 * pipe + 0.014 && ring.long() <= 0.14
}

/// All places in a box where pipes are clearly thicker: what may be a valve
/// or a flange.
pub fn bumps(
    work: &WorkFolder,
    manifest: &Manifest,
    region: &Region,
    elements: &[Element],
) -> Result<Vec<Bump>> {
    let mut pipes: Vec<(&Element, Axis, Around)> = vec![];
    for e in elements {
        let Some(a) = Axis::of(&e.shape).filter(|a| a.long > 0.1 && a.radius < 0.5) else {
            continue;
        };
        if e.class != crate::items::ItemType::Pipe {
            continue;
        }
        // Only the part in the box.
        let steps = ((a.long + 1.0) / 0.1).ceil() as usize;
        let on = (0..=steps).map(|k| -0.5 + (a.long + 1.0) * k as f64 / steps as f64);
        let inside: Vec<f64> = on.filter(|t| region.contains(a.at(*t))).collect();
        if let (Some(from), Some(to)) = (inside.first(), inside.last()) {
            let t = [from - 0.1, to + 0.1];
            let mut around = Around::new(t, a.radius);
            around.cells = vec![];
            pipes.push((e, a, around));
        }
    }
    let near: HashMap<_, Vec<usize>> = (manifest.tiles.iter())
        .filter(|t| region.touches(t.key))
        .map(|t| {
            let c = add(t.key.corner(), [crate::tile::TILE_SIZE_M / 2.0; 3]);
            let reach = crate::tile::TILE_SIZE_M * 0.87;
            let close = |a: &Axis| {
                let [t, x, y] = a.local(c);
                x.hypot(y) < reach + 2.0 * a.radius + 0.2
                    && (-reach - 1.0..a.long + reach + 1.0).contains(&t)
            };
            let own = pipes.iter().enumerate().filter(|(_, p)| close(&p.1));
            (t.key, own.map(|(i, _)| i).collect())
        })
        .collect();
    let found = over_points(
        work,
        manifest,
        region,
        || vec![None::<Around>; pipes.len()],
        |sums, tile, p, _| {
            for &i in near.get(&tile.key).into_iter().flatten() {
                let (_, a, around) = &pipes[i];
                let q = a.local(p);
                let away = q[1].hypot(q[2]);
                if away > a.radius + 0.006 && away < 1.9 * a.radius + 0.126 {
                    let sum = sums[i].get_or_insert_with(|| Around {
                        cells: vec![(0, 0); around.n[0] * around.n[1]],
                        ..around.clone()
                    });
                    sum.add(q);
                }
            }
        },
        |mut a, b| {
            for (a, b) in a.iter_mut().zip(b) {
                match (a, b) {
                    (Some(a), Some(b)) => a.merge(&b),
                    (a @ None, b) => *a = b,
                    _ => {}
                }
            }
            a
        },
    )?;
    // An elbow turns away from the line of the pipe.
    let in_bend = |b: &Bump| {
        elements.iter().any(|e| match e.shape {
            Shape::Bend {
                start, end, corner, ..
            } => [start, end, corner]
                .into_iter()
                .any(|p| length(sub(p, b.middle)) < 0.06 + 0.5 * b.long),
            _ => false,
        })
    };
    let mut out: Vec<Bump> = vec![];
    for ((e, a, _), sum) in pipes.iter().zip(found) {
        let Some(sum) = sum else { continue };
        let rings = sum.rings();
        let mut groups: Vec<Vec<Ring>> = vec![];
        for r in rings {
            let apart = 0.03 + 3.0 * a.radius;
            match groups.last_mut() {
                Some(g) if g.last().is_some_and(|l| r.from - l.to < apart) => g.push(r),
                _ => groups.push(vec![r]),
            }
        }
        for g in groups {
            let stands_out = |r: &Ring| {
                is_flange(r, a.radius) && r.long() > 0.027
                    || r.long() > 0.055 && r.radius > 1.08 * a.radius + 0.005
            };
            let (from, to) = (g[0].from, g[g.len() - 1].to);
            // Over a longer stretch, it is something around the pipe.
            if !g.iter().any(stands_out) || to - from > 0.5 + 8.0 * a.radius {
                continue;
            }
            let b = Bump {
                id: e.id.clone(),
                middle: a.at((from + to) / 2.0),
                long: to - from,
                wide: 2.0 * g.iter().map(|r| r.radius).fold(0.0, f64::max),
                steps: g.iter().map(|r| [r.long(), 2.0 * r.radius]).collect(),
            };
            // A pipe that ends at a valve goes on behind it as another one.
            let twin = |o: &Bump| length(sub(o.middle, b.middle)) < 0.15;
            if region.contains(b.middle) && !out.iter().any(twin) && !in_bend(&b) {
                out.push(b);
            }
        }
    }
    Ok(out)
}

/// Points in a box that are on none of the given elements, thinned to at most
/// about `most`.
fn loose_points(
    work: &WorkFolder,
    manifest: &Manifest,
    region: &Region,
    known: &[Element],
    most: u64,
) -> Result<Vec<V3>> {
    let surfaces = Surfaces::of(known);
    let near: HashMap<_, _> = (manifest.tiles.iter())
        .filter(|t| region.touches(t.key))
        .map(|t| (t.key, surfaces.types(t.key, NEXT_TO)))
        .collect();
    let count = over_points(
        work,
        manifest,
        region,
        || 0u64,
        |n, _, _, _| *n += 1,
        |a, b| a + b,
    )?;
    let each = count.div_ceil(most).max(1);
    let all = over_points(
        work,
        manifest,
        region,
        || (0u64, vec![]),
        |(n, out), tile, p, r| {
            *n += 1;
            if !n.is_multiple_of(each) {
                return;
            }
            let on = near.get(&tile.key);
            if on.is_none_or(|f| f(r.pos.map(|v| f64::from(v) / UNITS_PER_M)) == 0) {
                out.push(p);
            }
        },
        |mut a, b| {
            a.1.extend(b.1);
            a
        },
    )?;
    Ok(all.1)
}

fn body(role: &str, basis: Basis, source: Option<&str>, shape: Shape) -> DetailBody {
    DetailBody {
        role: role.into(),
        basis,
        source: source.map(Into::into),
        shape,
    }
}

fn quantile(v: &mut [f64], share: f64) -> f64 {
    v.sort_by(f64::total_cmp);
    let last = v.len().saturating_sub(1);
    v.get((share * last as f64).round() as usize)
        .copied()
        .unwrap_or(0.0)
}

/// Measures a flange or a valve on a pipe near a place.
pub(crate) fn part_on(
    work: &WorkFolder,
    manifest: &Manifest,
    elements: &[Element],
    pipe: &Element,
    at: V3,
    part: Part,
    kind: Option<&str>,
) -> Result<Vec<DetailBody>> {
    let a = Axis::of(&pipe.shape)
        .ok_or_else(|| refused(format!("{} is not a straight round pipe", pipe.id)))?;
    let [t, x, y] = a.local(at);
    let r = a.radius;
    // The wheel of a valve is a good place to point at, too.
    if x.hypot(y) > 2.0 * r + 0.5 || !(-BEYOND..a.long + BEYOND).contains(&t) {
        return Err(refused(format!("this place is not on {}", pipe.id)));
    }
    let span = [t - 0.45 - 5.0 * r, t + 0.45 + 5.0 * r];
    let reach = 2.0 * r + 0.7;
    let region = a.around(span, reach);
    let coaxial = |e: &Element| {
        let (p, q) = e.shape.ends();
        [p, q].into_iter().all(|p| {
            let [_, x, y] = a.local(p);
            x.hypot(y) < 0.02 + 0.5 * r
        })
    };
    let near = |e: &&Element| {
        let (p, q) = e.shape.ends();
        let more = e.shape.reach();
        let (lo, hi) = region.bounds();
        (0..3).all(|i| p[i].min(q[i]) - more < hi[i] && p[i].max(q[i]) + more > lo[i])
    };
    let others: Vec<Element> = (elements.iter().filter(near))
        .filter(|e| e.id != pipe.id && !coaxial(e))
        .cloned()
        .collect();
    let mut around = Around::new(span, r);
    // Neighbors do not go around this pipe, so all points count here.
    let blank = around.clone();
    let sum = over_points(
        work,
        manifest,
        &region,
        || blank.clone(),
        |s, _, p, _| s.add(a.local(p)),
        |mut a, b| {
            a.merge(&b);
            a
        },
    )?;
    around.merge(&sum);
    let rings = around.rings();
    let off = |ring: &Ring| (ring.from - t).max(t - ring.to).max(0.0);
    let closest = |list: &mut dyn Iterator<Item = &Ring>| {
        list.min_by(|p, q| off(p).total_cmp(&off(q)))
            .filter(|p| off(p) < 0.12)
            .copied()
    };
    // Wider ones are something that the pipe goes into or past. The widest
    // flanges for their pipe are those of the smallest pipes.
    let fits = |p: &Ring| p.radius < 1.5 * r + 0.045;
    let flanges: Vec<Ring> = (rings.iter().copied())
        .filter(|p| is_flange(p, r) && fits(p))
        .collect();
    if part == Part::Flange {
        let ring = closest(&mut flanges.iter()).ok_or_else(|| {
            refused("no ring around the pipe stands out like a flange near this place")
        })?;
        return Ok(vec![body(
            "flange",
            Basis::Measured,
            None,
            a.tube([ring.from, ring.to], ring.radius),
        )]);
    }

    // Two flanges with the body between them, or only a body.
    let mut pair = None;
    for w in flanges.windows(2) {
        let gap = w[1].from - w[0].to;
        let outside = (w[0].from - t).max(t - w[1].to);
        if gap > (0.3 * r).max(0.025) && gap < 0.1 + 7.0 * r && outside < 0.12 {
            let better = pair.is_none_or(|(_, o): (_, f64)| outside.max(0.0) < o);
            if better {
                pair = Some(([w[0], w[1]], outside.max(0.0)));
            }
        }
    }
    let name = match kind.map(str::trim).filter(|k| !k.is_empty()) {
        Some(k) if k.to_lowercase().contains("valve") => k.to_owned(),
        Some(k) => format!("{k} valve"),
        None => "valve".into(),
    };
    let mut out = vec![];
    let (long, thick) = if let Some(([p, q], _)) = pair {
        for f in [p, q] {
            let shape = a.tube([f.from, f.to], f.radius);
            out.push(body("flange", Basis::Measured, None, shape));
        }
        let bin = |t: f64| ((t - span[0]) / ALONG).round().max(0.0) as usize;
        // In slices as thick as the points need.
        let inner = |more: usize| -> Vec<Option<f64>> {
            let bins = bin(p.to) + more..bin(q.from).min(around.n[0]);
            bins.take_while(|i| i + more < bin(q.from))
                .map(|i| around.outer(i, more))
                .collect()
        };
        let shows = |v: &[Option<f64>]| 3 * v.iter().flatten().count() >= v.len().max(1);
        let inner = (0..3).map(inner).find(|v| shows(v)).unwrap_or_default();
        let mut seen: Vec<f64> = inner.iter().flatten().copied().collect();
        let long = [p.to, q.from];
        if 3 * seen.len() >= inner.len() && !seen.is_empty() {
            let thick = quantile(&mut seen, 0.5);
            let shape = a.tube(long, thick);
            out.push(body(&name, Basis::Measured, None, shape));
            (long, thick)
        } else {
            let source = Some("body hidden; its thickness from the pipe");
            let shape = a.tube(long, 1.15 * r);
            out.push(body(&name, Basis::Inferred, source, shape));
            (long, 1.15 * r)
        }
    } else {
        let thicker = |p: &&Ring| {
            p.long() > 0.035 && p.radius > 1.05 * r + 0.004 && p.radius < 1.7 * r + 0.02
        };
        let ring = closest(&mut rings.iter().filter(thicker)).ok_or_else(|| {
            refused(if flanges.is_empty() {
                "the pipe is not thicker near this place, so there is no valve to measure"
            } else {
                "only one flange shows here and no body next to it; add it as a flange, or ask"
            })
        })?;
        // The parts next to it belong to it, such as its threaded ends.
        let mut long = [ring.from, ring.to];
        let mut thick = ring.radius;
        for p in rings.iter().filter(thicker) {
            if p.from - long[1] < 0.02 && long[0] - p.to < 0.02 {
                long = [long[0].min(p.from), long[1].max(p.to)];
                thick = thick.max(p.radius);
            }
        }
        if long[1] - long[0] < 0.058 {
            return Err(refused(
                "the thicker part is too short for a valve without flanges; it is a coupling or a clamp",
            ));
        }
        if long[1] - long[0] > 0.2 + 8.0 * r {
            return Err(refused(
                "the pipe is thicker over a long stretch here, as with insulation",
            ));
        }
        let shape = a.tube(long, thick);
        out.push(body(&name, Basis::Measured, None, shape));
        (long, thick)
    };
    let widest = |t: f64| {
        let on = flanges
            .iter()
            .filter(|f| t > f.from - 0.012 && t < f.to + 0.012);
        on.map(|f| f.radius).fold(thick, f64::max)
    };
    let points: Vec<V3> = loose_points(work, manifest, &region, &others, 400_000)?
        .into_iter()
        .map(|p| a.local(p))
        .filter(|[t, x, y]| x.hypot(*y) > widest(*t) + 0.012)
        .collect();
    out.extend(handle(&a, long, thick, &points));
    Ok(out)
}

/// A wheel or a lever across a stem that goes out from the middle of a valve.
struct Handle {
    /// Points on it, less those right around it.
    score: f64,
    /// Out from the pipe, to its side and up.
    out: P2,
    /// From the axis of the pipe to its near and its far side.
    high: P2,
    form: HandleForm,
}

#[derive(Clone, Copy)]
enum HandleForm {
    /// Its radius.
    Wheel(f64),
    /// Its way as signs along the pipe and across it, and its length.
    Lever(P2, f64),
}

/// The best wheel or lever for one direction of the stem. `own` are places
/// along the pipe, across, and out; `pipe` is the radius of the pipe.
fn handle_out(own: &[V3], pipe: f64, thick: f64, out: P2) -> Option<Handle> {
    const HIGH: f64 = 0.004;
    const WIDE: f64 = 0.01;
    const RINGS: usize = 45;
    const LONGEST: usize = 50;
    const SLAB: usize = 7;
    const WAYS: [P2; 4] = [[1.0, 0.0], [-1.0, 0.0], [0.0, 1.0], [0.0, -1.0]];
    let far = own.iter().map(|q| q[2]).fold(thick, f64::max);
    // The highest that a stem goes, and the widest wheel and longest lever.
    let n = ((far.min(thick + 0.25 + 4.0 * pipe) - thick) / HIGH) as usize + 1;
    let widest = (((0.1 + 1.6 * pipe) / WIDE) as usize).clamp(5, 30);
    let longest = (((0.22 + 2.0 * pipe) / WIDE) as usize).clamp(10, LONGEST - 10);
    // By height: rings about the stem with the sides that have points, and
    // stretches on a lever and beside it.
    let mut rings = vec![[(0.0, 0u16); RINGS]; n];
    let mut bars = vec![[[[0.0; 2]; LONGEST]; 4]; n];
    for [t, u, h] in own {
        let k = ((h - thick) / HIGH) as usize;
        if k >= n {
            continue;
        }
        let q = t.hypot(*u);
        if q > 0.022 && ((q / WIDE) as usize) < RINGS {
            let side = (u.atan2(*t) / std::f64::consts::TAU + 0.5) * 12.0;
            let cell = &mut rings[k][(q / WIDE) as usize];
            cell.0 += 1.0;
            cell.1 |= 1 << (side as u16).min(11);
        }
        for (w, way) in WAYS.iter().enumerate() {
            let along = t * way[0] + u * way[1];
            let side = (t * way[1]).abs() + (u * way[0]).abs();
            let i = (along / WIDE) as usize;
            if along > 0.02 && i < LONGEST && side < 0.075 {
                bars[k][w][i][usize::from(side > 0.025)] += 1.0;
            }
        }
    }
    let mut best: Option<Handle> = None;
    // What is mostly alone counts, not what has many points.
    let mut keep = |on: f64, off: f64, high: P2, form: HandleForm| {
        let pure = (on - 2.0 * off).max(0.0) / on.max(1.0);
        let score = on.sqrt() * pure * pure;
        if on >= 14.0 && pure > 0.5 && score > best.as_ref().map_or(0.0, |b| b.score) {
            best = Some(Handle {
                score,
                out,
                high,
                form,
            });
        }
    };
    for k in 0..n {
        let to = (k + SLAB).min(n);
        let high = [thick + k as f64 * HIGH, thick + to as f64 * HIGH];
        // Right under and over it is nothing but the stem.
        let next = (k.saturating_sub(SLAB + 2)..k.saturating_sub(2))
            .chain((to + 2).min(n)..(to + SLAB + 2).min(n));
        let ring = |i: usize| {
            let all = rings[k..to].iter().map(|r| r[i]);
            all.fold((0.0, 0), |s, r| (s.0 + r.0, s.1 | r.1))
        };
        let ring: Vec<(f64, u16)> = (0..RINGS).map(ring).collect();
        if ring.iter().all(|r| r.0 == 0.0) {
            continue;
        }
        let mut level = [0.0; RINGS];
        for r in next.clone() {
            for (a, b) in level.iter_mut().zip(&rings[r]) {
                *a += b.0;
            }
        }
        for w in 4..widest {
            // As much room outside of it as inside.
            let more = (w as f64 * std::f64::consts::SQRT_2).ceil() as usize;
            let inside: f64 = ring[..w].iter().map(|r| r.0).sum();
            let rim = ring[w - 2..w].iter().fold(0, |s, r| s | r.1);
            let around: f64 = ring[w + 1..more.max(w + 2)].iter().map(|r| r.0).sum();
            if ring[w - 1].0 > 0.0 && rim.count_ones() >= 6 {
                let off = around + 0.5 * ring[w].0 + 0.5 * level[..w].iter().sum::<f64>();
                keep(inside, off, high, HandleForm::Wheel(w as f64 * WIDE));
            }
        }
        for (w, way) in WAYS.iter().enumerate() {
            let (mut on, mut off, mut gap) = (0.0, 0.0, 0);
            for i in 2..longest {
                let sum = |j: usize| bars[k..to].iter().map(|b| b[w][i][j]).sum::<f64>();
                let a = sum(0);
                let level: f64 = next.clone().map(|r| bars[r][w][i][0]).sum();
                on += a;
                off += sum(1) + 0.5 * level;
                gap = if a > 0.0 { 0 } else { gap + 1 };
                if gap > 3 {
                    break;
                }
                if a > 0.0 && i >= 10 {
                    // It ends there.
                    let after = (i + 2..(i + 12).min(LONGEST)).map(|i| {
                        let all = bars[k..to].iter();
                        all.map(|b| b[w][i][0]).sum::<f64>()
                    });
                    let off = off + after.sum::<f64>();
                    let long = (i + 1) as f64 * WIDE;
                    keep(on, off, high, HandleForm::Lever(*way, long));
                }
            }
        }
    }
    best
}

/// The wheel or the lever of a valve, and its stem. `points` are along the
/// pipe and across it, without those of the body and of the flanges.
fn handle(a: &Axis, long: P2, thick: f64, points: &[V3]) -> Vec<DetailBody> {
    let middle = (long[0] + long[1]) / 2.0;
    let near: Vec<V3> = points
        .iter()
        .map(|[t, x, y]| [t - middle, *x, *y])
        .filter(|[t, x, y]| t.abs() < 0.5 && x.hypot(*y) < 2.0 * a.radius + 0.6)
        .collect();
    let turned = |[c, s]: P2| {
        let own = near.iter();
        own.map(move |[t, x, y]| [*t, y * c - x * s, x * c + y * s])
            .filter(move |[_, u, h]| *h > thick + 0.01 && u.abs() < 0.45)
    };
    let find = |from: f64, step: f64, n: i32| {
        let all = (0..n).filter_map(|k| {
            let (s, c) = (from + f64::from(k) * step).sin_cos();
            let own: Vec<V3> = turned([c, s]).collect();
            handle_out(&own, a.radius, thick, [c, s])
        });
        all.max_by(|a, b| a.score.total_cmp(&b.score))
    };
    let rough = find(0.0, std::f64::consts::TAU / 72.0, 72);
    let Some(rough) = rough else { return vec![] };
    let turn = rough.out[1].atan2(rough.out[0]);
    let found = find(turn - 0.07, 0.0175, 9).unwrap_or(rough);
    let [c, s] = found.out;

    let is_on = |q: &V3| match found.form {
        HandleForm::Wheel(r) => (0.022..r + 0.012).contains(&q[0].hypot(q[1])),
        HandleForm::Lever(way, long) => {
            let along = q[0] * way[0] + q[1] * way[1];
            let side = (q[0] * way[1]).abs() + (q[1] * way[0]).abs();
            (-0.05..long + 0.01).contains(&along) && side < 0.035
        }
    };
    let flat: Vec<V3> = turned(found.out)
        .filter(|q| q[2] >= found.high[0] && q[2] <= found.high[1] && is_on(q))
        .collect();
    let ends = |i: usize| {
        let mut v: Vec<f64> = flat.iter().map(|q| q[i]).collect();
        [quantile(&mut v, 0.01), quantile(&mut v, 0.99)]
    };
    let (t, u, h) = (ends(0), ends(1), ends(2));
    let out = add(mul(a.side, c), mul(a.up, s));
    let across = add(mul(a.side, -s), mul(a.up, c));
    let place = |t: f64, u: f64, h: f64| add(a.at(middle + t), add(mul(across, u), mul(out, h)));
    let mid = |r: P2| (r[0] + r[1]) / 2.0;
    let mut bodies = vec![];
    let mut foot = [0.0, 0.0];
    match found.form {
        HandleForm::Wheel(_) => {
            let mut parts = 0u32;
            for q in &flat {
                let turn = q[1].atan2(q[0]) / std::f64::consts::TAU + 0.5;
                parts |= 1 << ((turn * 12.0) as u32).min(11);
            }
            // A piece of something else is only on one side of the stem.
            if parts.count_ones() < 6 {
                return vec![];
            }
            // Its middle shows if all of its sides do.
            if parts.count_ones() >= 11 {
                foot = [mid(t), mid(u)];
            }
            let mut away: Vec<f64> = flat
                .iter()
                .map(|q| (q[0] - foot[0]).hypot(q[1] - foot[1]))
                .collect();
            let shape = Shape::Cylinder {
                start: place(foot[0], foot[1], h[0]),
                end: place(foot[0], foot[1], h[1].max(h[0] + 0.004)),
                radius: quantile(&mut away, 0.98),
            };
            bodies.push(body("handwheel", Basis::Measured, None, shape));
        }
        HandleForm::Lever(way, _) => {
            let (from, to, wide) = if way[0] == 0.0 {
                ([mid(t), u[0]], [mid(t), u[1]], t[1] - t[0])
            } else {
                ([t[0], mid(u)], [t[1], mid(u)], u[1] - u[0])
            };
            let shape = Shape::Box {
                start: place(from[0], from[1], mid(h)),
                end: place(to[0], to[1], mid(h)),
                width: wide.max(0.005),
                height: (h[1] - h[0]).max(0.004),
                up: out,
            };
            bodies.push(body("lever", Basis::Measured, None, shape));
        }
    }
    if h[0] > thick + 0.01 {
        let mut stem: Vec<f64> = turned(found.out)
            .filter(|q| q[2] < h[0] - 0.005)
            .map(|q| (q[0] - foot[0]).hypot(q[1] - foot[1]))
            .filter(|d| *d < 0.04)
            .collect();
        if stem.len() < 10 && h[0] > thick + 0.04 + a.radius {
            // Nothing holds it, so it is something that passes by.
            return vec![];
        }
        let (radius, basis, source) = if stem.len() >= 10 {
            let radius = quantile(&mut stem, 0.5).clamp(0.005, 0.03);
            (radius, Basis::Measured, None)
        } else {
            (0.01, Basis::Inferred, Some("stem not seen"))
        };
        let shape = Shape::Cylinder {
            start: place(foot[0], foot[1], thick),
            end: place(foot[0], foot[1], h[0]),
            radius,
        };
        bodies.push(body("stem", basis, source, shape));
    }
    bodies
}

/// Distance of a place from the surface of a body.
pub fn off_surface(shape: &Shape, p: V3) -> f64 {
    let outside = |d: [f64; 3]| {
        let out = length(d.map(|v| v.max(0.0)));
        let inside = d.into_iter().fold(f64::NEG_INFINITY, f64::max);
        if inside > 0.0 {
            out
        } else {
            -inside
        }
    };
    let (start, end) = shape.ends();
    let (axis, long) = (unit(sub(end, start)), length(sub(end, start)));
    let d = sub(p, start);
    let t = dot(d, axis);
    let beyond = (-t).max(t - long);
    let away = length(sub(d, mul(axis, t)));
    match shape {
        Shape::Cylinder { radius, .. } => outside([beyond, away - radius, -1e9]),
        Shape::Box {
            width, height, up, ..
        } => {
            let side = unit(cross(*up, axis));
            let up = cross(axis, side);
            let (x, y) = (dot(d, side).abs(), dot(d, up).abs());
            outside([beyond, x - width / 2.0, y - height / 2.0])
        }
        Shape::Taper { from, to, .. } => {
            let (a, b) = (from.half()[0], to.half()[0]);
            let k = (t / long).clamp(0.0, 1.0);
            let slant = long / long.hypot(b - a);
            outside([beyond, (away - a - (b - a) * k) * slant, -1e9])
        }
        _ => f64::INFINITY,
    }
}

/// Share of the points that are within `limit` of the surface of a body.
pub fn explained<'a>(
    points: &[V3],
    bodies: impl Iterator<Item = &'a Shape> + Clone,
    limit: f64,
) -> f64 {
    let on = |p: &&V3| bodies.clone().any(|b| off_surface(b, **p) <= limit);
    points.iter().filter(on).count() as f64 / points.len().max(1) as f64
}

/// How many of the valves and flanges on pipes were found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PartScore {
    pub what: &'static str,
    /// Of those that a scanner could see.
    pub there: usize,
    pub found: usize,
    /// Of those that were found.
    pub said: usize,
    pub right: usize,
}

impl std::fmt::Display for PartScore {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(
            f,
            "{:<16} {:>4}, found {:>4}, right {:>4} of {:>4}",
            self.what, self.there, self.found, self.right, self.said
        )
    }
}

/// Compares what sits on pipes with a known answer: the middle within 50 mm
/// and the diameter within 25 mm. Both files have the same origin.
pub fn score_parts(
    found: &crate::elements::ElementsFile,
    truth: &crate::elements::ElementsFile,
) -> Vec<PartScore> {
    let names = ["Flanges", "Valves", "Handles"];
    let list = |f: &crate::elements::ElementsFile, k: usize| -> Vec<DetailBody> {
        let details = f.elements.iter().filter_map(|e| e.detail.as_deref());
        let all = details.filter(|d| !d.replaces).flat_map(|d| &d.bodies);
        let is = |b: &&DetailBody| {
            let is = [
                b.role == "flange",
                b.role.ends_with("valve"),
                ["handwheel", "lever"].contains(&b.role.as_str()),
            ];
            is[k]
        };
        all.filter(is).cloned().collect()
    };
    let same = |a: &DetailBody, b: &DetailBody| {
        let middle = |b: &DetailBody| {
            let (p, q) = b.shape.ends();
            mul(add(p, q), 0.5)
        };
        let wide = match (&a.shape, &b.shape) {
            (Shape::Cylinder { radius: a, .. }, Shape::Cylinder { radius: b, .. }) => {
                2.0 * (a - b).abs() < 0.025
            }
            (a, b) => (a.length() - b.length()).abs() < 0.05,
        };
        length(sub(middle(a), middle(b))) < 0.05 && wide
    };
    let mut out = vec![];
    for (k, what) in names.into_iter().enumerate() {
        let (a, b) = (list(found, k), list(truth, k));
        let shown: Vec<_> = b.iter().filter(|b| b.basis == Basis::Measured).collect();
        if a.is_empty() && shown.is_empty() {
            continue;
        }
        out.push(PartScore {
            what,
            there: shown.len(),
            found: (shown.iter())
                .filter(|b| a.iter().any(|a| same(a, b)))
                .count(),
            said: a.len(),
            right: a.iter().filter(|a| b.iter().any(|b| same(a, b))).count(),
        });
    }
    out
}

/// Share of the points on a known machine that are within `limit` of the
/// solids of the clean and of the detailed model.
pub fn share_on(
    work: &WorkFolder,
    manifest: &Manifest,
    truth: &Element,
    found: &[Element],
    limit: f64,
) -> Result<[f64; 2]> {
    let known: Vec<&Shape> = truth.detailed_bodies().collect();
    let (a, b) = truth.shape.ends();
    let more = truth.shape.reach() + 0.05;
    let lo = [0, 1, 2].map(|i| a[i].min(b[i]) - more);
    let hi = [0, 1, 2].map(|i| a[i].max(b[i]) + more);
    let region = Region {
        center: mul(add(lo, hi), 0.5),
        half: mul(sub(hi, lo), 0.5),
        turn: 0.0,
    };
    let mut points = loose_points(work, manifest, &region, &[], 200_000)?;
    points.retain(|p| known.iter().any(|s| off_surface(s, *p) < 0.008));
    let near: Vec<&Element> = (found.iter())
        .filter(|e| {
            let (a, b) = e.shape.ends();
            e.class == truth.class && (region.contains(a) || region.contains(b))
        })
        .collect();
    let clean: Vec<&Shape> = near.iter().flat_map(|e| e.bodies()).collect();
    let full: Vec<&Shape> = near.iter().flat_map(|e| e.detailed_bodies()).collect();
    Ok([clean, full].map(|s| explained(&points, s.into_iter(), limit)))
}

/// What several bodies explain that one could not.
pub(crate) struct Machine {
    pub bodies: Vec<DetailBody>,
    /// Shares of its points within 20 mm of the clean solids, and of these.
    pub before: f64,
    pub after: f64,
}

pub(crate) fn machine(
    work: &WorkFolder,
    manifest: &Manifest,
    elements: &[Element],
    machine: &Element,
    wanted: &[Wanted],
) -> Result<Machine> {
    const LIMIT: f64 = 0.02;
    if wanted.is_empty() || wanted.len() > 40 {
        return Err(refused("give 1 to 40 bodies"));
    }
    let own: Vec<&Shape> = machine.bodies().collect();
    let (mut lo, mut hi) = ([f64::INFINITY; 3], [f64::NEG_INFINITY; 3]);
    for s in &own {
        for (a, b) in crate::look::edges(s) {
            for p in [a, b] {
                lo = [0, 1, 2].map(|i| lo[i].min(p[i]));
                hi = [0, 1, 2].map(|i| hi[i].max(p[i]));
            }
        }
    }
    let whole = Region {
        center: mul(add(lo, hi), 0.5),
        half: mul(sub(hi, lo), 0.5).map(|h| h + 0.03),
        turn: 0.0,
    };
    let (mut from, mut to) = whole.bounds();
    for w in wanted {
        if !w.region.is_usable() || w.region.half.iter().any(|h| *h > 15.0) {
            return Err(refused(format!("the box of the {} is not usable", w.role)));
        }
        if !(0..3).all(|i| {
            let (a, b) = w.region.bounds();
            a[i] < hi[i] + 0.1 && b[i] > lo[i] - 0.1
        }) {
            return Err(refused(format!("the {} is not at {}", w.role, machine.id)));
        }
        let (a, b) = w.region.bounds();
        from = [0, 1, 2].map(|i| from[i].min(a[i]));
        to = [0, 1, 2].map(|i| to[i].max(b[i]));
    }
    let all = Region {
        center: mul(add(from, to), 0.5),
        half: mul(sub(to, from), 0.5),
        turn: 0.0,
    };
    let inside = |e: &Element| {
        let (a, b) = e.shape.ends();
        whole.contains(a) && whole.contains(b)
    };
    // Whatever the search took for something else inside of it does not count
    // as known, but what goes past it does.
    let others: Vec<Element> = elements
        .iter()
        .filter(|e| e.id != machine.id && !inside(e))
        .cloned()
        .collect();
    let points = loose_points(work, manifest, &all, &others, 600_000)?;
    let mut bodies = vec![];
    for w in wanted {
        let inside: Vec<V3> = (points.iter())
            .filter(|p| w.region.contains(**p))
            .map(|p| w.region.local(*p))
            .collect();
        if inside.len() < 40 {
            return Err(refused(format!(
                "too few points show the {}; leave it out",
                w.role
            )));
        }
        let shape = match w.form {
            Form::Box => Some(fitted_box(&inside, &w.region)),
            Form::Cylinder => fitted_round(&inside, &w.region),
            Form::Cone => fitted_cone(&inside, &w.region),
        };
        let shape = shape.filter(Shape::is_usable).ok_or_else(|| {
            refused(format!(
                "the points of the {} are not on a round surface",
                w.role
            ))
        })?;
        let role = if w.role.trim().is_empty() {
            "body"
        } else {
            w.role.trim()
        };
        bodies.push(body(role, Basis::Measured, None, shape));
    }
    let mine: Vec<V3> = points.into_iter().filter(|p| whole.contains(*p)).collect();
    let before = explained(&mine, own.iter().copied(), LIMIT);
    let after = explained(&mine, bodies.iter().map(|b| &b.shape), LIMIT);
    if after < before + 0.03 {
        return Err(refused(format!(
            "these bodies explain {:.0} % of its points, and the plain shape {:.0} %; look closer and correct them, or leave it plain",
            after * 100.0,
            before * 100.0
        )));
    }
    Ok(Machine {
        bodies,
        before,
        after,
    })
}

/// A box that ends at the outermost faces of the points in it.
fn fitted_box(points: &[V3], region: &Region) -> Shape {
    const STEP: f64 = 0.004;
    let mut ends = [[0.0; 2]; 3];
    for (i, end) in ends.iter_mut().enumerate() {
        let mut v: Vec<f64> = points.iter().map(|p| p[i]).collect();
        let (a, b) = (quantile(&mut v, 0.005), quantile(&mut v, 0.995));
        let half = (b - a) / 2.0;
        // The first pile of points from outside, with little beyond it.
        let face = |from: f64, way: f64| {
            let mut bins = vec![(0usize, 0.0); (half / STEP) as usize + 2];
            for p in points {
                let k = (p[i] - from) * way / STEP;
                if k < bins.len() as f64 {
                    let b = &mut bins[k.max(0.0) as usize];
                    *b = (b.0 + 1, b.1 + p[i]);
                }
            }
            let least = 0.04 * points.len() as f64;
            let mut beyond = 0;
            for w in bins.windows(2) {
                let n = w[0].0 + w[1].0;
                if n as f64 >= least {
                    return (w[0].1 + w[1].1) / n as f64;
                }
                beyond += w[0].0;
                if beyond as f64 > 0.08 * points.len() as f64 {
                    break;
                }
            }
            from
        };
        *end = [face(a, 1.0), face(b, -1.0)];
        if end[1] - end[0] < 0.004 {
            *end = [a - 0.002, b + 0.002];
        }
    }
    let [x, y, z] = ends;
    let mid = [x, y].map(|r| (r[0] + r[1]) / 2.0);
    let (sin, cos) = region.turn.sin_cos();
    Shape::Box {
        start: region.world([mid[0], mid[1], z[0]]),
        end: region.world([mid[0], mid[1], z[1]]),
        width: x[1] - x[0],
        height: y[1] - y[0],
        up: [-sin, cos, 0.0],
    }
}

struct Circle {
    center: P2,
    radius: f64,
    /// Points on it, as a share of all.
    share: f64,
}

/// The circle that most points lie on.
fn circle(points: &[P2], most: f64) -> Option<Circle> {
    const NEAR: f64 = 0.006;
    let each = points.len().div_ceil(4000).max(1);
    let few: Vec<P2> = points.iter().step_by(each).copied().collect();
    if few.len() < 20 {
        return None;
    }
    let off = |c: &[f64; 3], p: &P2| (p[0] - c[0]).hypot(p[1] - c[1]) - c[2];
    let on = |c: &[f64; 3]| few.iter().filter(|p| off(c, p).abs() < NEAR).count();
    let mut rng = Rng::stream(few.len() as u64, 91, 0);
    let mut best = (0, [0.0; 3]);
    for _ in 0..500 {
        let [p, q, r] = [0; 3].map(|_| few[rng.below(few.len() as u64) as usize]);
        let (ax, ay) = (q[0] - p[0], q[1] - p[1]);
        let (bx, by) = (r[0] - p[0], r[1] - p[1]);
        let d = 2.0 * (ax * by - ay * bx);
        if d.abs() < 1e-7 {
            continue;
        }
        let (aa, bb) = (ax * ax + ay * ay, bx * bx + by * by);
        let (x, y) = ((by * aa - ay * bb) / d, (ax * bb - bx * aa) / d);
        let c = [p[0] + x, p[1] + y, x.hypot(y)];
        if !(0.01..=most).contains(&c[2]) {
            continue;
        }
        let n = on(&c);
        if n > best.0 {
            best = (n, c);
        }
    }
    let mut c = best.1;
    if best.0 < 15 {
        return None;
    }
    // Settled by the least squares of the distances.
    for _ in 0..8 {
        let mut m = [[0.0; 4]; 3];
        for p in few.iter().filter(|p| off(&c, p).abs() < NEAR) {
            let (x, y) = (p[0] - c[0], p[1] - c[1]);
            let d = x.hypot(y).max(1e-9);
            let row = [-x / d, -y / d, -1.0, c[2] - d];
            for i in 0..3 {
                for j in 0..4 {
                    m[i][j] += row[i] * row[j];
                }
            }
        }
        let Some(step) = solved(m) else { break };
        for i in 0..3 {
            c[i] += step[i];
        }
    }
    if !(0.01..=1.1 * most).contains(&c[2]) {
        return None;
    }
    let mut mask = 0u32;
    for p in few.iter().filter(|p| off(&c, p).abs() < NEAR) {
        let turn = (p[1] - c[1]).atan2(p[0] - c[0]) / std::f64::consts::TAU + 0.5;
        mask |= 1 << ((turn * SECTORS as f64) as usize).min(SECTORS - 1);
    }
    (mask.count_ones() >= 6).then(|| Circle {
        center: [c[0], c[1]],
        radius: c[2],
        share: on(&c) as f64 / few.len() as f64,
    })
}

/// Three equations with three unknowns.
fn solved(mut m: [[f64; 4]; 3]) -> Option<[f64; 3]> {
    for i in 0..3 {
        let k = (i..3).max_by(|a, b| m[*a][i].abs().total_cmp(&m[*b][i].abs()))?;
        m.swap(i, k);
        if m[i][i].abs() < 1e-9 {
            return None;
        }
        let row = m[i];
        for (j, other) in m.iter_mut().enumerate() {
            if j != i {
                let f = other[i] / row[i];
                (0..4).for_each(|c| other[c] -= f * row[c]);
            }
        }
    }
    Some([0, 1, 2].map(|i| m[i][3] / m[i][i]))
}

fn fitted_round(points: &[V3], region: &Region) -> Option<Shape> {
    let mut best: Option<(usize, Circle)> = None;
    for k in 0..3 {
        let (i, j) = ((k + 1) % 3, (k + 2) % 3);
        let flat: Vec<P2> = points.iter().map(|p| [p[i], p[j]]).collect();
        let Some(c) = circle(&flat, 1.3 * region.half[i].max(region.half[j])) else {
            continue;
        };
        if best.as_ref().is_none_or(|b| c.share > b.1.share) {
            best = Some((k, c));
        }
    }
    let (k, c) = best.filter(|b| b.1.share > 0.25)?;
    let (i, j) = ((k + 1) % 3, (k + 2) % 3);
    let on = |p: &&V3| ((p[i] - c.center[0]).hypot(p[j] - c.center[1]) - c.radius).abs() < 0.01;
    let mut v: Vec<f64> = points.iter().filter(on).map(|p| p[k]).collect();
    let end = |v: f64| {
        let mut p = [0.0; 3];
        (p[k], p[i], p[j]) = (v, c.center[0], c.center[1]);
        region.world(p)
    };
    let (a, b) = (quantile(&mut v, 0.005), quantile(&mut v, 0.995));
    Some(Shape::Cylinder {
        start: end(a),
        end: end(b),
        radius: c.radius,
    })
}

fn fitted_cone(points: &[V3], region: &Region) -> Option<Shape> {
    const SLICES: usize = 12;
    let mut z: Vec<f64> = points.iter().map(|p| p[2]).collect();
    let (a, b) = (quantile(&mut z, 0.005), quantile(&mut z, 0.995));
    let step = (b - a) / SLICES as f64;
    let most = 1.3 * region.half[0].max(region.half[1]);
    let mut found = vec![];
    for k in 0..SLICES {
        let from = a + step * k as f64;
        let own: Vec<P2> = (points.iter())
            .filter(|p| p[2] >= from && p[2] < from + step)
            .map(|p| [p[0], p[1]])
            .collect();
        if let Some(c) = circle(&own, most).filter(|c| c.share > 0.4) {
            found.push((from + step / 2.0, c));
        }
    }
    if found.len() < 4 {
        return None;
    }
    let middle = [0, 1].map(|i| {
        let mut v: Vec<f64> = found.iter().map(|f| f.1.center[i]).collect();
        quantile(&mut v, 0.5)
    });
    // The typical slope between all pairs of slices.
    let mut slopes = vec![];
    for (i, p) in found.iter().enumerate() {
        for q in &found[i + 1..] {
            slopes.push((q.1.radius - p.1.radius) / (q.0 - p.0));
        }
    }
    let slope = quantile(&mut slopes, 0.5);
    let mut rest: Vec<f64> = found.iter().map(|f| f.1.radius - slope * f.0).collect();
    let base = quantile(&mut rest, 0.5);
    let radius = |z: f64| Section::Round {
        radius: (base + slope * z).max(0.002),
    };
    Some(Shape::Taper {
        start: region.world([middle[0], middle[1], a]),
        end: region.world([middle[0], middle[1], b]),
        axis: [0.0, 0.0, 1.0],
        from: radius(a),
        to: radius(b),
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn region() -> Region {
        Region {
            center: [1.0, 2.0, 1.0],
            half: [0.6, 0.6, 0.6],
            turn: 0.3,
        }
    }

    #[test]
    fn a_cylinder_is_found_in_any_direction() {
        for k in 0..3 {
            let mut points = vec![];
            for i in 0..3000 {
                // Half of it, and one end.
                let turn = f64::from(i % 60) / 60.0 * std::f64::consts::PI;
                let (s, c) = turn.sin_cos();
                let (t, r) = if i % 6 == 0 {
                    (0.4, 0.2 * f64::from(i % 7) / 7.0)
                } else {
                    (f64::from(i / 60) / 50.0 * 0.8 - 0.4, 0.2)
                };
                let mut p = [0.0; 3];
                (p[k], p[(k + 1) % 3], p[(k + 2) % 3]) = (t, r * c, r * s + 0.05);
                points.push(p);
            }
            let shape = fitted_round(&points, &region()).unwrap();
            let Shape::Cylinder { radius, .. } = shape else {
                panic!()
            };
            assert!((radius - 0.2).abs() < 0.002, "{radius}");
            assert!((shape.length() - 0.8).abs() < 0.03, "{}", shape.length());
        }
    }

    #[test]
    fn a_cone_has_both_ends() {
        let points: Vec<V3> = (0..6000)
            .map(|i| {
                let k = f64::from(i / 60) / 100.0;
                let (s, c) = (f64::from(i % 60) * 0.1).sin_cos();
                let r = 0.1 + 0.3 * k;
                [r * c, r * s, k - 0.5]
            })
            .collect();
        let Some(Shape::Taper { from, to, .. }) = fitted_cone(&points, &region()) else {
            panic!()
        };
        assert!((from.half()[0] - 0.1).abs() < 0.01 && (to.half()[0] - 0.4).abs() < 0.01);
    }

    #[test]
    fn distances_are_from_the_surface() {
        let tube = Shape::Cylinder {
            start: [0.0; 3],
            end: [0.0, 0.0, 1.0],
            radius: 0.5,
        };
        for (p, d) in [
            ([0.6, 0.0, 0.5], 0.1),
            ([0.0, 0.0, 0.5], 0.5),
            ([0.0, 0.3, 1.2], 0.2),
            ([0.0, 0.45, 0.5], 0.05),
        ] {
            assert!((off_surface(&tube, p) - d).abs() < 1e-9, "{p:?}");
        }
    }
}
