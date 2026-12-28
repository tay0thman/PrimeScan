//! Real profiles and parts for channels, doors, windows and cable trays, as
//! far as the points show them.
//!
//! This adds a detail to elements that were found before, and changes nothing
//! else about them. It reads the points near them again, so it can be repeated
//! without a search.

use crate::elements::{Basis, Detail, DetailBody, Element, ElementsFile, Shape};
use crate::error::Result;
use crate::geom::{add, cross, dot, length, mul, sub, unit, V3};
use crate::ingest::IngestOptions;
use crate::items::ItemType;
use crate::manifest::{Manifest, WorkFolder};
use crate::measure::{measure, Probe};
use crate::progress::Progress;
use crate::tile::PointRecord;
use rayon::prelude::*;
use std::collections::HashMap;
use std::path::Path;

type P2 = [f64; 2];

/// What was added.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Details {
    /// How many elements of each type have a detail now.
    pub counts: std::collections::BTreeMap<ItemType, usize>,
    /// How many bodies of them are measured, from a catalog, and inferred.
    pub bodies: [usize; 3],
}

/// Whether an element is of a kind that gets a detail.
pub fn can_have_detail(e: &Element) -> bool {
    use ItemType::*;
    let kind = matches!(e.class, Unistrut | Door | Window | CableTray);
    let wide = e.kind.as_deref() == Some("wide opening");
    kind && !wide && e.parts.is_empty() && matches!(e.shape, Shape::Box { .. })
}

/// Adds a detail to all elements that can have one, in place of earlier ones.
pub fn detail(work: &Path, options: &IngestOptions, progress: &Progress) -> Result<Details> {
    let work = WorkFolder::existing(work)?;
    let manifest = work.load_complete()?;
    let path = work.elements_path();
    let mut file = ElementsFile::load(&path)?.relative_to(manifest.origin_shift);
    let found = add_details(&work, &manifest, &mut file.elements, options, progress)?;
    file.schema_version = crate::elements::SCHEMA_VERSION.into();
    file.save(&path)?;
    Ok(found)
}

fn add_details(
    work: &WorkFolder,
    manifest: &Manifest,
    elements: &mut [Element],
    options: &IngestOptions,
    progress: &Progress,
) -> Result<Details> {
    let thick: HashMap<String, f64> = elements
        .iter()
        .filter(|e| e.class == ItemType::Wall)
        .filter_map(|e| match e.shape {
            Shape::Box { width, .. } => Some((e.id.clone(), width)),
            _ => None,
        })
        .collect();
    let mut owners = vec![];
    let mut probes = vec![];
    for (i, e) in elements.iter_mut().enumerate() {
        if !options.region.is_none_or(|r| r.has(e)) {
            continue;
        }
        // Valves and machines have theirs from a review, not from here.
        if !can_have_detail(e) {
            continue;
        }
        e.detail = None;
        let wall = e.host.as_ref().and_then(|h| thick.get(h)).copied();
        if let Some(p) = Seen::of(e, wall) {
            owners.push(i);
            probes.push(p);
        }
    }
    let threads = options.thread_pool()?;
    measure(work, manifest, &mut probes, None, &threads, progress)?;
    let made: Vec<Option<Detail>> =
        threads.install(|| probes.par_iter().map(Seen::built).collect());
    let mut out = Details::default();
    for (i, d) in owners.into_iter().zip(made) {
        let e = &mut elements[i];
        let usable = |d: &Detail| {
            let cut = d.cut.iter();
            !d.bodies.is_empty()
                && (d.bodies.iter().map(|b| &b.shape).chain(cut)).all(Shape::is_usable)
        };
        let Some(d) = d.filter(usable) else {
            continue;
        };
        *out.counts.entry(e.class).or_default() += 1;
        for b in &d.bodies {
            out.bodies[b.basis as usize] += 1;
        }
        e.detail = Some(Box::new(d));
    }
    Ok(out)
}

/// The box of an element: from its start along it, to the side and up from
/// its center line.
#[derive(Clone, Copy, Debug)]
struct Frame {
    start: V3,
    axis: V3,
    side: V3,
    up: V3,
    long: f64,
    wide: f64,
    high: f64,
}

impl Frame {
    fn new(shape: &Shape) -> Option<Self> {
        let Shape::Box {
            start,
            end,
            width,
            height,
            up,
        } = shape
        else {
            return None;
        };
        let run = sub(*end, *start);
        let axis = unit(run);
        let side = unit(cross(*up, axis));
        Some(Self {
            start: *start,
            axis,
            side,
            up: cross(axis, side),
            long: length(run),
            wide: *width,
            high: *height,
        })
    }

    fn local(&self, p: V3) -> V3 {
        let d = sub(p, self.start);
        [dot(d, self.axis), dot(d, self.side), dot(d, self.up)]
    }

    fn world(&self, [t, x, z]: V3) -> V3 {
        let flat = add(mul(self.axis, t), mul(self.side, x));
        add(self.start, add(flat, mul(self.up, z)))
    }

    /// A box between two corners.
    fn block(&self, lo: V3, hi: V3) -> Shape {
        let (y, z) = ((lo[1] + hi[1]) / 2.0, (lo[2] + hi[2]) / 2.0);
        Shape::Box {
            start: self.world([lo[0], y, z]),
            end: self.world([hi[0], y, z]),
            width: hi[1] - lo[1],
            height: hi[2] - lo[2],
            up: self.up,
        }
    }

    /// An outline in the plane of a wall, given along and up, and pushed
    /// through the wall.
    fn through(&self, y: P2, outline: &[P2], holes: &[Vec<P2>]) -> Shape {
        let at = |v: f64| self.world([0.0, v, 0.0]);
        // Seen along the way through, the wall runs the other way.
        let turned = |ring: &[P2], hole: bool| {
            let mut ring: Vec<P2> = ring.iter().map(|p| [-p[0], p[1]]).collect();
            if (crate::elements::area(&ring) < 0.0) != hole {
                ring.reverse();
            }
            ring
        };
        Shape::Profile {
            start: at(y[0]),
            end: at(y[1]),
            up: self.up,
            outline: turned(outline, false),
            holes: holes.iter().map(|h| turned(h, true)).collect(),
        }
    }
}

/// Counts of points over two directions.
#[derive(Clone, Debug)]
struct Image {
    lo: P2,
    cell: f64,
    n: [usize; 2],
    v: Vec<u32>,
}

impl Image {
    fn new(lo: P2, hi: P2, cell: f64) -> Self {
        let n = [0, 1].map(|i| ((hi[i] - lo[i]) / cell).ceil().max(1.0) as usize);
        Self {
            lo,
            cell,
            n,
            v: vec![0; n[0] * n[1]],
        }
    }

    fn empty(&self) -> Self {
        Self {
            v: vec![0; self.v.len()],
            ..*self
        }
    }

    fn add(&mut self, p: P2) {
        let [i, j] = [0, 1].map(|k| (p[k] - self.lo[k]) / self.cell);
        if i >= 0.0 && j >= 0.0 && (i as usize) < self.n[0] && (j as usize) < self.n[1] {
            self.v[i as usize * self.n[1] + j as usize] += 1;
        }
    }

    fn merge(&mut self, o: &Self) {
        self.v.iter_mut().zip(&o.v).for_each(|(a, b)| *a += b);
    }

    /// Points by the second direction, for a range of the first one, or the
    /// other way round.
    fn sums(&self, over: usize, range: P2) -> Bins {
        let along = 1 - over;
        let mut v = vec![0.0; self.n[along]];
        for (k, count) in self.v.iter().enumerate() {
            let at = [k / self.n[1], k % self.n[1]];
            let m = self.lo[over] + (at[over] as f64 + 0.5) * self.cell;
            if m >= range[0] && m < range[1] {
                v[at[along]] += f64::from(*count);
            }
        }
        Bins {
            lo: self.lo[along],
            cell: self.cell,
            v,
        }
    }
}

/// Counts of points over one direction.
struct Bins {
    lo: f64,
    cell: f64,
    v: Vec<f64>,
}

impl Bins {
    fn at(&self, i: usize) -> f64 {
        self.lo + (i as f64 + 0.5) * self.cell
    }

    fn within(&self, r: P2) -> impl Iterator<Item = (f64, f64)> + '_ {
        let all = self.v.iter().enumerate().map(|(i, n)| (self.at(i), *n));
        all.filter(move |(at, _)| *at >= r[0] && *at < r[1])
    }

    fn total(&self, r: P2) -> f64 {
        self.within(r).map(|b| b.1).sum()
    }

    /// Where most points are, and how many are within 5 mm of it.
    fn peak(&self, r: P2) -> Option<(f64, f64)> {
        let near = |at: f64| self.total([at - 0.005, at + 0.005]);
        let best = self
            .within(r)
            .map(|(at, _)| (at, near(at)))
            .max_by(|a, b| a.1.total_cmp(&b.1))?;
        if best.1 <= 0.0 {
            return None;
        }
        let around = [best.0 - 0.005, best.0 + 0.005];
        let sum: f64 = self.within(around).map(|(at, n)| at * n).sum();
        Some((sum / best.1, best.1))
    }
}

/// What the points near an element show.
enum Seen {
    Strut(Strut),
    Opening(Box<Opening>),
    Tray(Tray),
}

impl Seen {
    fn of(e: &Element, wall: Option<f64>) -> Option<Self> {
        let f = Frame::new(&e.shape)?;
        Some(match e.class {
            ItemType::Unistrut => Seen::Strut(Strut::new(f)),
            ItemType::CableTray => Seen::Tray(Tray::new(f)),
            ItemType::Door => Seen::Opening(Box::new(Opening::new(f, wall, true))),
            ItemType::Window => Seen::Opening(Box::new(Opening::new(f, wall, false))),
            _ => return None,
        })
    }

    fn built(&self) -> Option<Detail> {
        match self {
            Seen::Strut(s) => Some(s.built()),
            Seen::Opening(o) if o.is_door => Some(o.door()),
            Seen::Opening(o) => o.window(),
            Seen::Tray(t) => Some(t.built()),
        }
    }
}

impl Probe for Seen {
    fn places(&self, step: f64) -> Vec<V3> {
        let line = |f: &Frame| {
            let n = (f.long / step).ceil().max(1.0) as usize;
            (0..=n)
                .map(|i| f.world([f.long * i as f64 / n as f64, 0.0, 0.0]))
                .collect()
        };
        match self {
            Seen::Strut(s) => line(&s.f),
            Seen::Tray(t) => line(&t.f),
            Seen::Opening(o) => o.places(),
        }
    }

    fn reach(&self) -> f64 {
        match self {
            Seen::Strut(s) => s.f.wide.hypot(s.f.high) / 2.0 + 0.02,
            Seen::Tray(t) => t.f.wide.hypot(t.f.high) / 2.0 + 0.05,
            Seen::Opening(_) => Opening::STEP * 0.6,
        }
    }

    fn empty(&self) -> Self {
        match self {
            Seen::Strut(s) => Seen::Strut(Strut::new(s.f)),
            Seen::Tray(t) => Seen::Tray(Tray::new(t.f)),
            Seen::Opening(o) => Seen::Opening(Box::new(o.empty())),
        }
    }

    fn add(&mut self, p: V3, _: &PointRecord) {
        match self {
            Seen::Strut(s) => s.add(s.f.local(p)),
            Seen::Tray(t) => t.add(t.f.local(p)),
            Seen::Opening(o) => o.add(o.f.local(p)),
        }
    }

    fn merge(&mut self, other: &Self) {
        match (self, other) {
            (Seen::Strut(a), Seen::Strut(b)) => {
                a.slices.iter_mut().zip(&b.slices).for_each(|(a, b)| {
                    a.iter_mut()
                        .flatten()
                        .zip(b.iter().flatten())
                        .for_each(|(a, b)| *a += b);
                });
            }
            (Seen::Tray(a), Seen::Tray(b)) => {
                a.section.merge(&b.section);
                a.filled
                    .iter_mut()
                    .zip(&b.filled)
                    .for_each(|(a, b)| *a |= b);
            }
            (Seen::Opening(a), Seen::Opening(b)) => a.merge(b),
            _ => {}
        }
    }
}

fn body(role: &str, basis: Basis, source: Option<&str>, shape: Shape) -> DetailBody {
    DetailBody {
        role: role.into(),
        basis,
        source: source.map(Into::into),
        shape,
    }
}

// ---- Channels ----

/// Sheet, slot and lips of the usual 1 5/8 inch strut of 12 gauge.
const SHEET: f64 = 0.0027;
const SLOT: f64 = 0.0222;
const LIP: f64 = 0.0071;

/// Points on the faces of a channel, by stretches along it. The open one shows
/// two lips and nothing between them.
struct Strut {
    f: Frame,
    /// For each face, on one lip, in the slot, and on the other lip. The
    /// faces are up, down, to the side and to the other side.
    slices: Vec<[[u32; 3]; 4]>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Face {
    Open,
    Closed,
    Unseen,
}

impl Strut {
    const SLICE: f64 = 0.05;

    fn new(f: Frame) -> Self {
        let n = (f.long / Self::SLICE).ceil().max(1.0) as usize;
        Self {
            f,
            slices: vec![[[0; 3]; 4]; n],
        }
    }

    fn add(&mut self, [t, x, z]: V3) {
        if t < 0.0 || t >= self.f.long {
            return;
        }
        let i = ((t / Self::SLICE) as usize).min(self.slices.len() - 1);
        let (w, h) = (self.f.wide / 2.0, self.f.high / 2.0);
        for (k, (out, across, half)) in
            [(z - h, x, w), (-z - h, x, w), (x - w, z, h), (-x - w, z, h)]
                .into_iter()
                .enumerate()
        {
            if out.abs() > 0.005 {
                continue;
            }
            let part = if across.abs() < SLOT / 2.0 - 0.003 {
                1
            } else if across.abs() > SLOT / 2.0 + 0.001 && across.abs() < half - 0.002 {
                if across < 0.0 {
                    0
                } else {
                    2
                }
            } else {
                continue;
            };
            self.slices[i][k][part] += 1;
        }
    }

    fn faces(&self) -> [Face; 4] {
        [0, 1, 2, 3].map(|k| {
            let half = if k < 2 { self.f.wide } else { self.f.high } / 2.0;
            let lips = 2.0 * (half - SLOT / 2.0 - 0.003);
            if lips < 0.003 {
                return Face::Unseen;
            }
            let slot = SLOT - 0.006;
            let (mut seen, mut open, mut closed) = (0, 0, 0);
            for [a, middle, b] in self.slices.iter().map(|s| s[k]) {
                if a + b < 6 || a.min(b) < 1 {
                    continue;
                }
                seen += 1;
                let share = f64::from(middle) / slot / (f64::from(a + b) / lips);
                open += usize::from(share < 0.35);
                closed += usize::from(share > 0.6);
            }
            let most = |n: usize| seen >= 3 && n as f64 >= 0.6 * seen as f64;
            if most(open) {
                Face::Open
            } else if most(closed) {
                Face::Closed
            } else {
                Face::Unseen
            }
        })
    }

    /// Which side is open, and whether the scan shows it.
    fn open_side(&self) -> (usize, bool) {
        let faces = self.faces();
        let of = |what: Face| (0..4).filter(move |k| faces[*k] == what);
        if of(Face::Open).count() == 1 {
            return (of(Face::Open).next().unwrap_or(0), true);
        }
        if of(Face::Closed).count() == 3 {
            let rest = (0..4).find(|k| faces[*k] != Face::Closed);
            return (rest.unwrap_or(0), true);
        }
        let likely = (0..4).find(|k| faces[*k] != Face::Closed);
        (likely.unwrap_or(0), false)
    }

    fn built(&self) -> Detail {
        let f = &self.f;
        let (w, h) = (f.wide, f.high);
        // Two of them back to back are open on both sides.
        let double = h.max(w) > 1.6 * h.min(w) && h.max(w) > 0.06;
        let (sides, shown): (Vec<usize>, bool) = if double {
            (if h > w { vec![0, 1] } else { vec![2, 3] }, true)
        } else {
            let (k, shown) = self.open_side();
            (vec![k], shown)
        };
        let source = if shown {
            "sheet, slot and lips of 1 5/8 in strut"
        } else {
            "open side not seen; sheet, slot and lips of 1 5/8 in strut"
        };
        let basis = if shown {
            Basis::Catalog
        } else {
            Basis::Inferred
        };
        let bodies = sides.into_iter().map(|k| {
            // Across and out of the open side, from the middle of this one.
            let (across, deep) = if k < 2 { (w, h) } else { (h, w) };
            let (deep, off) = if double {
                (deep / 2.0, deep / 4.0)
            } else {
                (deep, 0.0)
            };
            let turn = |p: P2| {
                let out = p[1] + off;
                match k {
                    0 => [p[0], out],
                    1 => [-p[0], -out],
                    2 => [out, -p[0]],
                    _ => [-out, p[0]],
                }
            };
            let outline = channel(across, deep).into_iter().map(turn).collect();
            let shape = Shape::Profile {
                start: f.start,
                end: f.world([f.long, 0.0, 0.0]),
                up: f.up,
                outline,
                holes: vec![],
            };
            body("channel", basis, Some(source), shape)
        });
        Detail {
            replaces: true,
            bodies: bodies.collect(),
            cut: None,
        }
    }
}

/// Outline of a channel that is open at the top.
fn channel(wide: f64, high: f64) -> Vec<P2> {
    let (w, h) = (wide / 2.0, high / 2.0);
    let s = (SLOT / 2.0).min(w - 2.5 * SHEET).max(0.3 * w);
    let t = SHEET.min(0.3 * (w - s)).min(0.1 * high);
    let lip = LIP.min(0.4 * high).max(1.5 * t);
    let right = [
        [w, -h],
        [w, h],
        [s, h],
        [s, h - lip],
        [s + t, h - lip],
        [s + t, h - t],
        [w - t, h - t],
        [w - t, -h + t],
    ];
    let left = right.iter().rev().map(|p| [-p[0], p[1]]);
    right.iter().copied().chain(left).collect()
}

// ---- Doors and windows ----

/// Usual sizes where the scan does not show them: hollow metal frames with a
/// 2 inch face, and leaves of 1 3/4 inch.
const FACE: f64 = 0.05;
const BEYOND: f64 = 0.012;
const LEAF: f64 = 0.0445;
const WINDOW_DEEP: f64 = 0.07;
const GLASS: f64 = 0.006;

struct Opening {
    f: Frame,
    is_door: bool,
    /// Half the thickness of the wall.
    half: f64,
    /// How far from its middle points count. Walls that show on one side only
    /// can be thicker than they were taken for.
    deep: f64,
    /// Both jambs, the head and the sill: how far inside the opening, and
    /// through the wall.
    edges: [Image; 4],
    /// Along and through, and up and through, in the open part.
    plan: Image,
    section: Image,
    /// Along, up and through the wall.
    cells: Vec<u16>,
    size: [usize; 3],
    /// Points beside the wall, where a leaf may stand.
    beside: HashMap<[i16; 3], (u32, [f32; 3])>,
}

impl Opening {
    const STEP: f64 = 0.3;
    const CELL: f64 = 0.02;
    const DEEP: f64 = 0.01;
    const SWING: f64 = 0.04;

    fn new(f: Frame, wall: Option<f64>, is_door: bool) -> Self {
        let half = wall.unwrap_or(f.wide).max(f.wide) / 2.0;
        let y = half + if is_door { 0.08 } else { 0.24 };
        let edge = Image::new([-0.16, -y], [0.16, y], 0.002);
        let size = [
            (f.long / Self::CELL).ceil() as usize,
            (f.high / Self::CELL).ceil() as usize,
            (2.0 * y / Self::DEEP).ceil() as usize,
        ];
        Self {
            is_door,
            half,
            deep: y,
            edges: [edge.clone(), edge.clone(), edge.clone(), edge],
            plan: Image::new([0.0, -y], [f.long, y], 0.004),
            section: Image::new([-f.high / 2.0, -y], [f.high / 2.0, y], 0.004),
            cells: vec![0; size[0] * size[1] * size[2]],
            size,
            beside: HashMap::new(),
            f,
        }
    }

    fn empty(&self) -> Self {
        Self {
            edges: [0, 1, 2, 3].map(|i| self.edges[i].empty()),
            plan: self.plan.empty(),
            section: self.section.empty(),
            cells: vec![0; self.cells.len()],
            beside: HashMap::new(),
            ..*self
        }
    }

    /// How far a leaf reaches.
    fn swing(&self) -> f64 {
        self.leaf_width() + 0.35
    }

    /// Wide doors have two leaves.
    fn leaf_width(&self) -> f64 {
        if self.f.long > 1.35 {
            self.f.long / 2.0
        } else {
            self.f.long
        }
    }

    fn places(&self) -> Vec<V3> {
        let deep = if self.is_door {
            self.half + self.swing()
        } else {
            self.deep
        };
        let along = |lo: f64, hi: f64| {
            let n = ((hi - lo) / Self::STEP).ceil().max(1.0) as usize;
            (0..=n).map(move |i| lo + (hi - lo) * i as f64 / n as f64)
        };
        let half = self.f.high / 2.0;
        let mut out = vec![];
        for t in along(-0.16, self.f.long + 0.16) {
            for x in along(-deep, deep) {
                for z in along(-half - 0.16, half + 0.36) {
                    out.push(self.f.world([t, x, z]));
                }
            }
        }
        out
    }

    fn add(&mut self, [t, y, z]: V3) {
        let (l, h) = (self.f.long, self.f.high / 2.0);
        if y.abs() < self.deep {
            let tall = z.abs() < h - 0.25;
            let inside = (0.2..l - 0.2).contains(&t);
            if tall {
                self.edges[0].add([t, y]);
                self.edges[1].add([l - t, y]);
                self.plan.add([t, y]);
            }
            if inside {
                self.edges[2].add([h - z, y]);
                self.edges[3].add([z + h, y]);
                self.section.add([z, y]);
            }
            let at = [
                t / Self::CELL,
                (z + h) / Self::CELL,
                (y + self.deep) / Self::DEEP,
            ];
            let fits = |i: usize| at[i] >= 0.0 && (at[i] as usize) < self.size[i];
            if (0..3).all(fits) {
                let [i, j, k] = at.map(|v| v as usize);
                let c = &mut self.cells[(i * self.size[1] + j) * self.size[2] + k];
                *c = c.saturating_add(1);
            }
        }
        let far = y.abs() - self.half;
        let reach = self.swing();
        let near = t > -reach && t < l + reach && z > -h + 0.15 && z < h + 0.36;
        if self.is_door && near && far > 0.03 && far < reach {
            let key = [t, y, z].map(|v| (v / Self::SWING).floor() as i16);
            let (n, sum) = self.beside.entry(key).or_default();
            *n += 1;
            let p = [t, y, z];
            (0..3).for_each(|i| sum[i] += p[i] as f32);
        }
    }

    fn merge(&mut self, o: &Self) {
        self.edges
            .iter_mut()
            .zip(&o.edges)
            .for_each(|(a, b)| a.merge(b));
        self.plan.merge(&o.plan);
        self.section.merge(&o.section);
        (self.cells.iter_mut().zip(&o.cells)).for_each(|(a, b)| *a = a.saturating_add(*b));
        for (key, (n, sum)) in &o.beside {
            let own = self.beside.entry(*key).or_default();
            own.0 += n;
            (0..3).for_each(|i| own.1[i] += sum[i]);
        }
    }

    /// Share of the opening that is filled at a place through the wall. Edges
    /// are left out.
    fn filled(&self, along: P2, at: usize) -> f64 {
        let [_, nz, ny] = self.size;
        let range = |r: P2, n: usize| {
            let [a, b] = r.map(|v| (v / Self::CELL).max(0.0) as usize);
            a.min(n)..b.min(n)
        };
        let (xs, zs) = (
            range(along, self.size[0]),
            range([0.2, self.f.high - 0.2], nz),
        );
        let all = xs.len() * zs.len();
        let mut filled = 0;
        for i in xs {
            for j in zs.clone() {
                let own = &self.cells[(i * nz + j) * ny..(i * nz + j + 1) * ny];
                let near = &own[at.saturating_sub(1)..(at + 2).min(ny)];
                filled += usize::from(near.iter().any(|n| *n > 0));
            }
        }
        filled as f64 / all.max(1) as f64
    }

    /// Where the opening really ends at one of its edges, inward from where
    /// it was found. The faces of the wall, or of the frame of a door on it,
    /// stop there.
    fn end(&self, edge: &Image) -> Option<f64> {
        const STEP: f64 = 0.004;
        const N: usize = 60;
        let mut sum = [0.0; N];
        for sign in [-1.0, 1.0] {
            let near = [sign * self.half - 0.03, sign * self.half + 0.03];
            let Some((wall, n)) = edge.sums(0, [-0.155, -0.115]).peak(near) else {
                continue;
            };
            if n < 25.0 {
                continue;
            }
            let (a, b) = (wall - sign * 0.007, wall + sign * 0.025);
            let bins = edge.sums(1, [a.min(b), a.max(b)]);
            for (i, s) in sum.iter_mut().enumerate() {
                let u = -0.12 + i as f64 * STEP;
                *s += bins.total([u, u + STEP]);
            }
        }
        // Before the edge are many points, and beyond it hardly any.
        let mean = |r: std::ops::Range<usize>| {
            let n = r.len() as f64;
            sum[r].iter().sum::<f64>() / n
        };
        // An open leaf goes on a little farther in, with fewer points. Openings
        // are never found much farther off than this.
        let best = (9..N - 9)
            .map(|i| (i, mean(i - 5..i), mean(i..i + 5)))
            .filter(|b| b.1 >= 5.0 && b.2 <= 0.35 * b.1)
            .max_by(|a, b| (a.1 - a.2).total_cmp(&(b.1 - b.2)))?;
        let (i, before, after) = best;
        let half = (before + after) / 2.0;
        let over = (i - 3..i + 3).filter(|k| sum[*k] > half).count();
        Some(-0.12 + (i - 3 + over) as f64 * STEP)
    }

    // ---- Doors ----

    /// How far the face of the frame is beyond the face of the wall, where the
    /// frame is, and how wide it is. For one edge and one side of the wall.
    fn step(&self, edge: &Image, end: f64, sign: f64) -> Option<(f64, Option<f64>)> {
        let near = if sign > 0.0 {
            [self.half - 0.03, self.half + 0.05]
        } else {
            [-self.half - 0.05, -self.half + 0.03]
        };
        let (wall, n) = edge.sums(0, [-0.155, -0.115]).peak(near)?;
        let (face, m) = edge.sums(0, [end - 0.03, end - 0.006]).peak(near)?;
        if n < 40.0 || m < 25.0 {
            return None;
        }
        let out = sign * (face - wall);
        if !(0.005..0.05).contains(&out) {
            return Some((sign * face, None));
        }
        // Where the points change from one face to the other.
        let middle = (face + wall) / 2.0;
        let share = |u: f64| {
            let bins = edge.sums(0, [end + u - 0.003, end + u + 0.003]);
            let all = bins.total(near);
            let beyond = if sign > 0.0 {
                bins.total([middle, near[1]])
            } else {
                bins.total([near[0], middle])
            };
            (all >= 3.0).then_some(beyond / all)
        };
        let mut wide = None;
        let mut u = -0.02;
        while end + u > -0.13 {
            if share(u).is_some_and(|s| s < 0.5) {
                wide = Some(-u - 0.002);
                break;
            }
            u -= 0.004;
        }
        Some((sign * face, wide))
    }

    fn door(&self) -> Detail {
        let f = &self.f;
        let ends = [0, 1, 2].map(|i| self.end(&self.edges[i]));
        let e = ends.map(|e| e.unwrap_or(0.0));
        let steps = |sign: f64| -> Vec<(f64, Option<f64>)> {
            let all = self.edges.iter().zip(e);
            all.filter_map(|(image, e)| self.step(image, e, sign))
                .collect()
        };
        let (left, right) = (steps(-1.0), steps(1.0));
        let wide = middle(left.iter().chain(&right).filter_map(|s| s.1).collect());
        let face = |s: &[(f64, Option<f64>)]| middle(s.iter().map(|s| s.0).collect());
        let (a, b) = (face(&left), face(&right));
        let y = [
            -a.unwrap_or(self.half + BEYOND),
            b.unwrap_or(self.half + BEYOND),
        ];
        let w = wide.unwrap_or(FACE);
        let (from, to, h) = (e[0], f.long - e[1], f.high / 2.0);
        let top = h - e[2];
        let outline = [
            [from - w, -h],
            [from, -h],
            [from, top],
            [to, top],
            [to, -h],
            [to + w, -h],
            [to + w, top + w],
            [from - w, top + w],
        ];
        let (basis, source) = match (wide, a, b) {
            (Some(_), Some(_), Some(_)) => (Basis::Measured, None),
            (_, None, None) => (Basis::Inferred, Some("frame not seen")),
            (Some(_), _, _) => (
                Basis::Catalog,
                Some("far side not seen; depth from the wall as it was found"),
            ),
            _ => (Basis::Catalog, Some("2 in face of a hollow metal frame")),
        };
        let mut bodies = vec![body("frame", basis, source, f.through(y, &outline, &[]))];
        bodies.extend(self.leaves([from, to], top));
        // A little less than the frame, so that no gap shows.
        Detail {
            replaces: true,
            bodies,
            cut: Some(f.block([from - w, -self.half, -h], [to + w, self.half, top + w])),
        }
    }

    fn leaves(&self, [from, to]: P2, top: f64) -> Vec<DetailBody> {
        // Wide doors have two leaves.
        let middle = (from + to) / 2.0;
        let spans = if self.leaf_width() < self.f.long {
            vec![[from, middle], [middle, to]]
        } else {
            vec![[from, to]]
        };
        let one = spans.len() == 1;
        let hinges = [[true, one], [one, true]];
        (spans.into_iter().zip(hinges))
            .filter_map(|(s, hinges)| {
                let closed = self.closed(s, top);
                closed.or_else(|| self.open(s, top, hinges))
            })
            .collect()
    }

    fn closed(&self, [a, b]: P2, top: f64) -> Option<DetailBody> {
        let ny = self.size[2];
        let inner = [a + 0.1, b - 0.1];
        let place = |k: usize| -self.deep + (k as f64 + 0.5) * Self::DEEP;
        let best = (0..ny)
            .filter(|k| place(*k).abs() < self.half + BEYOND)
            .map(|k| (k, self.filled(inner, k)))
            .max_by(|x, y| x.1.total_cmp(&y.1))
            .filter(|x| x.1 >= 0.5)?;
        let at = place(best.0);
        let bins = self.plan.sums(0, inner);
        let (face, n) = bins.peak([at - 0.02, at + 0.02])?;
        // The other face shows, too, if there were scans on both sides.
        let other = [-1.0, 1.0].map(|s| {
            let r = [face + s * 0.045 - 0.017, face + s * 0.045 + 0.017];
            bins.peak(r).filter(|p| p.1 > 0.25 * n)
        });
        let limit = self.half + BEYOND;
        let (y, basis, source) = match other {
            [Some((p, _)), None] => ([p, face], Basis::Measured, None),
            [None, Some((p, _))] => ([face, p], Basis::Measured, None),
            _ => {
                // It lies behind the face, seen from where the jambs show.
                let jambs = |r: P2| -> f64 {
                    let all = self.edges[..2].iter();
                    all.map(|e| e.sums(0, [-0.02, 0.03]).total(r)).sum()
                };
                let below = jambs([-limit, face - 0.01]) / (face + limit).max(0.01);
                let above = jambs([face + 0.01, limit]) / (limit - face).max(0.01);
                let fits = [face - LEAF > -limit, face + LEAF < limit];
                let up = match fits {
                    [true, false] => false,
                    [false, true] => true,
                    _ => below > above,
                };
                let y = if up {
                    [face, face + LEAF]
                } else {
                    [face - LEAF, face]
                };
                (y, Basis::Catalog, Some("thickness of a 1 3/4 in leaf"))
            }
        };
        let h = self.f.high / 2.0;
        let shape = self
            .f
            .block([a + 0.003, y[0], -h + 0.01], [b - 0.003, y[1], top - 0.003]);
        Some(body("leaf", basis, source, shape))
    }

    /// A leaf that stands open, turned about one of its edges.
    fn open(&self, [a, b]: P2, top: f64, hinged: [bool; 2]) -> Option<DetailBody> {
        let long = b - a;
        let h = self.f.high / 2.0;
        let points: Vec<([f64; 3], f64)> = (self.beside.values())
            .map(|(n, s)| (s.map(|v| f64::from(v) / f64::from(*n)), f64::from(*n)))
            .collect();
        const R: f64 = 0.05;
        const Z: f64 = 0.08;
        let nr = ((long - 0.15) / R).floor().max(1.0) as usize;
        let nz = ((2.0 * h - 0.4) / Z).floor().max(1.0) as usize;
        let mut best: Option<(f64, [f64; 2], f64, f64)> = None;
        // Two leaves have their hinges at the outer edges.
        let mut hinges = vec![];
        if hinged[0] {
            hinges.push((a + 0.02, 1.0));
        }
        if hinged[1] {
            hinges.push((b - 0.02, -1.0));
        }
        for (x, way) in hinges {
            for side in [-1.0, 1.0] {
                let hinge = [x, side * self.half];
                let own: Vec<_> = points.iter().filter(|p| p.0[1] * side > 0.0).collect();
                let mut turn: f64 = 0.35;
                while turn < 2.9 {
                    let u = [way * turn.cos(), side * turn.sin()];
                    let v = [-u[1], u[0]];
                    let mut cells = vec![false; nr * nz];
                    let (mut past, mut over) = ([false; 5], vec![false; nr]);
                    for (p, _) in &own {
                        let d = [p[0] - hinge[0], p[1] - hinge[1]];
                        let r = d[0] * u[0] + d[1] * u[1];
                        if (d[0] * v[0] + d[1] * v[1]).abs() > 0.035 || r < 0.1 {
                            continue;
                        }
                        let i = ((r - 0.1) / R) as usize;
                        if p[2] > top + 0.06 {
                            if let Some(c) = over.get_mut(i) {
                                *c = true;
                            }
                            continue;
                        }
                        let j = (p[2] + h - 0.2) / Z;
                        if j < 0.0 || j as usize >= nz {
                            continue;
                        }
                        if i < nr {
                            cells[i * nz + j as usize] = true;
                        } else if let Some(c) = past.get_mut(((r - long - 0.07) / R) as usize) {
                            *c |= r > long + 0.07;
                        }
                    }
                    let share =
                        |c: &[bool]| c.iter().filter(|c| **c).count() as f64 / c.len() as f64;
                    let (filled, past, over) = (share(&cells), share(&past), share(&over));
                    let better = best.is_none_or(|b| filled > b.0);
                    if filled >= 0.5 && past <= 0.4 && over <= 0.4 && better {
                        best = Some((filled, hinge, turn, way));
                    }
                    turn += 0.02;
                }
            }
        }
        let (_, hinge, turn, way) = best?;
        let side = hinge[1].signum();
        // The angle at which most points are on one plane.
        let mut exact: Option<(f64, f64, f64, bool)> = None;
        for k in -10..=10 {
            let turn = turn + f64::from(k) * 0.005;
            let u = [way * turn.cos(), side * turn.sin()];
            let mut bins = Bins {
                lo: -0.08,
                cell: 0.004,
                v: vec![0.0; 40],
            };
            for (p, n) in &points {
                let d = [p[0] - hinge[0], p[1] - hinge[1]];
                let r = d[0] * u[0] + d[1] * u[1];
                let off = d[1] * u[0] - d[0] * u[1];
                let level = p[2] > -h + 0.2 && p[2] < h - 0.05;
                if level && p[1] * side > 0.0 && r > 0.1 && r < long {
                    let i = (off - bins.lo) / bins.cell;
                    if i >= 0.0 && (i as usize) < bins.v.len() {
                        bins.v[i as usize] += n.min(50.0);
                    }
                }
            }
            let Some((at, n)) = bins.peak([-0.08, 0.08]) else {
                continue;
            };
            if exact.is_none_or(|e| n > e.0) {
                let other = [-1.0, 1.0].map(|s| {
                    let r = [at + s * 0.045 - 0.017, at + s * 0.045 + 0.017];
                    bins.peak(r).filter(|p| p.1 > 0.3 * n).map(|p| p.0)
                });
                let (center, both) = match other {
                    [Some(p), _] | [None, Some(p)] => ((p + at) / 2.0, true),
                    // The hinge is near the middle of the leaf.
                    _ if at.abs() < 0.01 => (at, false),
                    _ => (at - at.signum() * LEAF / 2.0, false),
                };
                exact = Some((n, turn, center, both));
            }
        }
        let (_, turn, off, both) = exact?;
        let u = [way * turn.cos(), side * turn.sin()];
        let at = |r: f64| {
            let p = [
                hinge[0] + u[0] * r - u[1] * off,
                hinge[1] + u[1] * r + u[0] * off,
            ];
            self.f.world([p[0], p[1], (top - h) / 2.0 + 0.0035])
        };
        let shape = Shape::Box {
            start: at(0.01),
            end: at(long - 0.01),
            width: LEAF,
            height: top + h - 0.013,
            up: self.f.up,
        };
        let (basis, source) = if both {
            (Basis::Measured, None)
        } else {
            (Basis::Catalog, Some("thickness of a 1 3/4 in leaf"))
        };
        Some(body("leaf", basis, source, shape))
    }

    // ---- Windows ----

    /// Which way a frame goes on from the face that shows. The reveal of the
    /// wall is on the side of the scanner.
    fn behind(&self, face: f64, e: &[f64; 4]) -> f64 {
        let mut sum = [0.0; 2];
        for (image, e) in self.edges.iter().zip(e) {
            let bins = image.sums(0, [e - 0.008, e + 0.01]);
            sum[0] += bins.total([face - 0.1, face - 0.01]);
            sum[1] += bins.total([face + 0.01, face + 0.1]);
        }
        if sum[0] > sum[1] {
            1.0
        } else {
            -1.0
        }
    }

    /// Whether something goes all the way across the opening at one place, with
    /// glass on both sides of it. The first direction is along the wall, the
    /// second one up.
    fn is_bar(&self, axis: usize, bar: P2, across: P2, at: usize) -> bool {
        let shift = [0.0, self.f.high / 2.0];
        let cell = |v: f64, axis: usize| (v + shift[axis]) / Self::CELL;
        let [a, b] = across.map(|v| cell(v, 1 - axis) as usize);
        let share = |lo: f64, hi: f64| {
            let r = cell(lo, axis).max(0.0) as usize..=cell(hi, axis).max(0.0) as usize;
            let all = a + 1..b.max(a + 2);
            let n = all.len();
            let hit = all.filter(|j| {
                r.clone().any(|i| {
                    let p = if axis == 0 { [i, *j] } else { [*j, i] };
                    if p[0] >= self.size[0] || p[1] >= self.size[1] {
                        return false;
                    }
                    let first = (p[0] * self.size[1] + p[1]) * self.size[2];
                    let near = at.saturating_sub(1)..(at + 2).min(self.size[2]);
                    near.into_iter().any(|k| self.cells[first + k] > 0)
                })
            });
            hit.count() as f64 / n as f64
        };
        let beside = [
            share(bar[0] - 0.08, bar[0] - 0.05),
            share(bar[1] + 0.05, bar[1] + 0.08),
        ];
        share(bar[0], bar[1]) > 0.65 && beside.iter().all(|s| *s < 0.4)
    }

    /// How deep a frame is, told by its inner sides.
    fn depth(&self, face: f64, way: f64, e: &[f64; 4]) -> Option<f64> {
        const STEP: f64 = 0.004;
        let mut sum = [0.0; 45];
        for (image, e) in self.edges.iter().zip(e) {
            let [a, b] = [face + way * 0.008, face + way * 0.04];
            let inward = image.sums(1, [a.min(b), a.max(b)]);
            let Some((u, n)) = inward.peak([e + 0.025, e + 0.13]) else {
                continue;
            };
            if n < 15.0 {
                continue;
            }
            let bins = image.sums(0, [u - 0.006, u + 0.006]);
            for (i, s) in sum.iter_mut().enumerate() {
                let [a, b] = [i, i + 1].map(|i| face + way * i as f64 * STEP);
                *s += bins.total([a.min(b), a.max(b)]);
            }
        }
        let mut first = sum[2..8].to_vec();
        first.sort_by(f64::total_cmp);
        let usual = first[3];
        if usual < 5.0 {
            return None;
        }
        let end = (4..sum.len() - 1).find(|i| sum[*i].max(sum[i + 1]) < 0.35 * usual)?;
        let deep = end as f64 * STEP;
        (0.03..0.17).contains(&deep).then_some(deep)
    }

    fn window(&self) -> Option<Detail> {
        let f = &self.f;
        let (l, h) = (f.long, f.high / 2.0);
        if l < 0.3 || f.high < 0.3 {
            return None;
        }
        // Inside the opening is only the frame, near its edges.
        let ends = [0, 1, 2, 3].map(|i| self.end(&self.edges[i]));
        let e = ends.map(|e| e.unwrap_or(0.0));
        let part = |i: usize| self.edges[i].sums(0, [e[i] + 0.012, e[i] + 0.04]);
        let mut through = part(0);
        for i in 1..4 {
            let more = part(i);
            through.v.iter_mut().zip(&more.v).for_each(|(a, b)| *a += b);
        }
        let all = [-self.deep, self.deep];
        let front = through.peak(all).filter(|p| p.1 > 60.0);
        // Its other face, if there were scans on both sides.
        let back = front.and_then(|(m, n)| {
            let sides = [[m - 0.16, m - 0.03], [m + 0.03, m + 0.16]];
            let found = sides.into_iter().filter_map(|r| through.peak(r));
            found
                .max_by(|a, b| a.1.total_cmp(&b.1))
                .filter(|p| p.1 > 0.15 * n)
        });
        let shown = front.is_some();
        let (y, deep) = match (front, back) {
            (Some((a, _)), Some((b, _))) => ([a.min(b), a.max(b)], true),
            (Some((m, _)), None) => {
                let way = self.behind(m, &e);
                let deep = self.depth(m, way, &e);
                let to = m + way * deep.unwrap_or(WINDOW_DEEP);
                ([m.min(to), m.max(to)], deep.is_some())
            }
            _ => ([-WINDOW_DEEP / 2.0, WINDOW_DEEP / 2.0], false),
        };
        let face = front.map_or(0.0, |f| f.0);
        // How far the frame reaches in from each edge.
        let wide = |i: usize| {
            let faces = [Some(face), back.map(|b| b.0)].map(|v| {
                let v = v.unwrap_or(f64::INFINITY);
                self.edges[i].sums(1, [v - 0.006, v + 0.006])
            });
            let bin = |k: usize| {
                let r = [k, k + 1].map(|k| e[i] + k as f64 * 0.005);
                faces.iter().map(|b| b.total(r)).sum::<f64>()
            };
            let mut first: Vec<f64> = (1..5).map(bin).collect();
            first.sort_by(f64::total_cmp);
            let usual = (first[1] + first[2]) / 2.0;
            if !shown || usual < 4.0 {
                return None;
            }
            let end = (4..30).find(|k| bin(*k) < 0.4 * usual && bin(k + 1) < 0.4 * usual)?;
            let part = (bin(end) / usual).clamp(0.0, 1.0);
            Some((end as f64 + part) * 0.005).filter(|w| (0.02..0.14).contains(w))
        };
        let own: Vec<Option<f64>> = (0..4).map(wide).collect();
        let usual = middle(own.iter().flatten().copied().collect());
        let measured = usual.is_some();
        let edge = |i: usize| e[i] + own[i].or(usual).unwrap_or(FACE);
        let (left, right, head, sill) = (edge(0), edge(1), edge(2), edge(3));
        let (from, to) = (e[0], l - e[1]);
        let (low, top) = (e[3] - h, h - e[2]);
        let clear = [[left, l - right], [sill - h, h - head]];
        if clear.iter().any(|c| c[1] - c[0] < 0.1) {
            return None;
        }
        let k = ((face + self.deep) / Self::DEEP) as usize;
        let bars = |axis: usize| {
            let image = [&self.plan, &self.section][axis];
            let (clear, other) = (clear[axis], clear[1 - axis]);
            let list = if shown {
                let mut list = posts(image, clear, face);
                list.retain(|b| self.is_bar(axis, *b, other, k));
                list
            } else {
                vec![]
            };
            let mut spaces = vec![];
            let mut from = clear[0];
            for [a, b] in list {
                spaces.push([from, a]);
                from = b;
            }
            spaces.push([from, clear[1]]);
            spaces
        };
        let (columns, rows) = (bars(0), bars(1));
        let mut holes = vec![];
        for a in &columns {
            for b in &rows {
                holes.push(vec![[a[0], b[0]], [a[1], b[0]], [a[1], b[1]], [a[0], b[1]]]);
            }
        }
        let outline = [[from, low], [to, low], [to, top], [from, top]];
        let (basis, source) = match (measured, deep) {
            (true, true) => (Basis::Measured, None),
            (true, false) => (Basis::Catalog, Some("depth of the frame")),
            (false, _) if shown => (Basis::Catalog, Some("face of the frame")),
            _ => (Basis::Inferred, Some("frame not seen")),
        };
        let mut bodies = vec![body("frame", basis, source, f.through(y, &outline, &holes))];
        let m = (y[0] + y[1]) / 2.0;
        for a in &columns {
            for b in &rows {
                let pane = f.block([a[0], m - GLASS / 2.0, b[0]], [a[1], m + GLASS / 2.0, b[1]]);
                let source = Some("glass does not show in a scan");
                bodies.push(body("pane", Basis::Inferred, source, pane));
            }
        }
        Some(Detail {
            replaces: true,
            bodies,
            cut: Some(f.block([from, -self.half, low], [to, self.half, top])),
        })
    }
}

/// Bars of a window between its edges: narrow places with many more points
/// than the glass beside them.
fn posts(image: &Image, clear: P2, face: f64) -> Vec<P2> {
    let bins = image.sums(1, [face - 0.007, face + 0.007]);
    // Noise passes, too, if there is no bar, but does not go all the way.
    let most = |(at, _): (f64, f64)| bins.total([at - 0.01, at + 0.01]) / 5.0;
    let inner = bins.within([clear[0] + 0.03, clear[1] - 0.03]);
    let least = 0.3 * inner.map(most).fold(0.0, f64::max);
    if least <= 0.0 {
        return vec![];
    }
    let mut out: Vec<P2> = vec![];
    for (at, n) in bins.within([clear[0] + 0.02, clear[1] - 0.02]) {
        if n < least {
            continue;
        }
        let half = bins.cell / 2.0;
        match out.last_mut() {
            Some(last) if at - last[1] < 2.0 * bins.cell => last[1] = at + half,
            _ => out.push([at - half, at + half]),
        }
    }
    out.retain(|b| (0.016..0.13).contains(&(b[1] - b[0])));
    let mut last = clear[0];
    out.retain(|b| {
        let keep = b[0] - last > 0.1 && clear[1] - b[1] > 0.1;
        if keep {
            last = b[1];
        }
        keep
    });
    out
}

fn middle(mut v: Vec<f64>) -> Option<f64> {
    v.sort_by(f64::total_cmp);
    match v.len() {
        0 => None,
        n if n % 2 == 1 => Some(v[n / 2]),
        n => Some((v[n / 2 - 1] + v[n / 2]) / 2.0),
    }
}

// ---- Cable trays ----

/// Usual sizes of ladder trays: rungs every 9 inches, 1 inch wide.
const PITCH: f64 = 0.2286;
const RUNG: f64 = 0.025;
const RAIL: f64 = 0.02;
const TROUGH: f64 = 0.002;

struct Tray {
    f: Frame,
    /// Across and up, over the whole length.
    section: Image,
    /// Which parts of the width are filled, by place along it and layer.
    filled: Vec<u16>,
    places: usize,
}

impl Tray {
    const CELL: f64 = 0.00625;
    const LAYER: f64 = 0.005;
    const LAYERS: usize = 14;
    const ACROSS: f64 = 12.0;

    fn new(f: Frame) -> Self {
        let (x, z) = (f.wide / 2.0 + 0.04, f.high / 2.0 + 0.04);
        let places = (f.long / Self::CELL).ceil() as usize + 1;
        Self {
            f,
            section: Image::new([-x, -z], [x, z], 0.002),
            filled: vec![0; places * Self::LAYERS],
            places,
        }
    }

    fn add(&mut self, [t, x, z]: V3) {
        if t < 0.0 || t >= self.f.long {
            return;
        }
        self.section.add([x, z]);
        let inner = self.f.wide - 0.08;
        let u = x / inner + 0.5;
        let k = (z + self.f.high / 2.0 + 0.015) / Self::LAYER;
        if inner > 0.03 && (0.0..1.0).contains(&u) && k >= 0.0 && (k as usize) < Self::LAYERS {
            let i = (t / Self::CELL) as usize * Self::LAYERS + k as usize;
            self.filled[i] |= 1 << (u * Self::ACROSS) as u32;
        }
    }

    /// How much of the width is filled along the tray, near one height.
    fn line(&self, layer: usize) -> Vec<f64> {
        let at = |i: usize| {
            let own = &self.filled[i * Self::LAYERS..(i + 1) * Self::LAYERS];
            let near = own.iter().skip(layer).take(3).fold(0, |a, b| a | b);
            f64::from(near.count_ones()) / Self::ACROSS
        };
        (0..self.places).map(at).collect()
    }

    fn built(&self) -> Detail {
        let f = &self.f;
        let (w, h) = (f.wide / 2.0, f.high / 2.0);
        let lines: Vec<Vec<f64>> = (0..Self::LAYERS - 2).map(|k| self.line(k)).collect();
        let best = lines
            .iter()
            .enumerate()
            .filter_map(|(k, v)| pitch(v, Self::CELL).map(|(p, s)| (k, p, s)))
            .max_by(|a, b| a.2.total_cmp(&b.2))
            .filter(|b| b.2 >= 0.3);
        let mean = |v: &Vec<f64>| v.iter().sum::<f64>() / v.len().max(1) as f64;
        let solid = lines.iter().map(mean).fold(0.0, f64::max);
        if best.is_none() && solid > 0.7 {
            let t = TROUGH;
            let outline = vec![
                [-w, -h],
                [w, -h],
                [w, h],
                [w - t, h],
                [w - t, -h + t],
                [-w + t, -h + t],
                [-w + t, h],
                [-w, h],
            ];
            let shape = Shape::Profile {
                start: f.start,
                end: f.world([f.long, 0.0, 0.0]),
                up: f.up,
                outline,
                holes: vec![],
            };
            let source = Some("thickness of the sheet");
            return Detail {
                replaces: true,
                bodies: vec![body("trough", Basis::Catalog, source, shape)],
                cut: None,
            };
        }
        let mut bodies = vec![];
        let mut inner = [w - RAIL; 2];
        for (i, sign) in [(0, -1.0), (1, 1.0)] {
            let (thick, shown) = self.rail(sign);
            let t = thick.unwrap_or(RAIL).min(w / 2.0);
            inner[i] = w - t;
            let (basis, source) = match (thick.is_some(), shown) {
                (true, _) => (Basis::Measured, None),
                (_, true) => (Basis::Catalog, Some("thickness of a 3/4 in rail")),
                _ => (Basis::Inferred, Some("rail not seen")),
            };
            let x = [sign * w, sign * (w - t)];
            let shape = f.block([0.0, x[0].min(x[1]), -h], [f.long, x[0].max(x[1]), h]);
            bodies.push(body("rail", basis, source, shape));
        }
        let (rungs, low) = match best {
            Some((k, p, _)) => {
                let low = (k as f64 + 0.5) * Self::LAYER - 0.015;
                (
                    rungs(&lines[k], Self::CELL, p, f.long),
                    low.clamp(0.0, 0.05),
                )
            }
            None => {
                let n = (f.long / PITCH) as usize;
                let first = (f.long - n as f64 * PITCH) / 2.0;
                let all = (0..=n).map(|i| (first + i as f64 * PITCH, false));
                (all.collect(), 0.008)
            }
        };
        let z = [-h + low, (-h + low + RUNG).min(h)];
        for (t, seen) in rungs {
            if t < RUNG / 2.0 || t > f.long - RUNG / 2.0 {
                continue;
            }
            let (lo, hi) = (
                [t - RUNG / 2.0, -inner[0], z[0]],
                [t + RUNG / 2.0, inner[1], z[1]],
            );
            let (basis, source) = match (seen, best.is_some()) {
                (true, _) => (Basis::Catalog, "section of a 1 in rung"),
                (_, true) => (Basis::Inferred, "from the spacing of the others"),
                _ => (Basis::Inferred, "rungs not seen; spacing of 9 in"),
            };
            bodies.push(body("rung", basis, Some(source), f.block(lo, hi)));
        }
        Detail {
            replaces: true,
            bodies,
            cut: None,
        }
    }

    /// Thickness of the rail on one side, if both of its faces show, and
    /// whether any does.
    fn rail(&self, sign: f64) -> (Option<f64>, bool) {
        let (w, h) = (self.f.wide / 2.0, self.f.high / 2.0);
        // Above the rungs and the edges of the rail.
        let bins = self.section.sums(1, [-h + 0.045, h - 0.008]);
        let near = |a: f64, b: f64| [(sign * a).min(sign * b), (sign * a).max(sign * b)];
        let Some((face, n)) = bins.peak(near(w - 0.01, w + 0.012)) else {
            return (None, false);
        };
        let all = bins.total([-w - 0.03, w + 0.03]);
        if n < 30.0 || n < 0.03 * all {
            return (None, false);
        }
        let out = sign * face;
        let inside = bins.peak(near(out - 0.05, out - 0.01));
        let thick = inside.filter(|p| p.1 > 0.25 * n).map(|p| out - sign * p.0);
        (thick, true)
    }
}

/// The distance at which a line of filled places repeats, and how well it
/// does, from 0 to 1.
fn pitch(v: &[f64], cell: f64) -> Option<(f64, f64)> {
    let n = v.len();
    let mean = v.iter().sum::<f64>() / n as f64;
    let spread = v.iter().map(|x| (x - mean).powi(2)).sum::<f64>() / n as f64;
    let (from, to) = ((0.14 / cell) as usize, (0.48 / cell) as usize);
    if spread < 0.004 || n < 3 * from {
        return None;
    }
    // Not over the whole length: rows of sections do not fit each other.
    let at = |lag: usize| {
        let pairs = v.iter().zip(&v[lag.min(n)..]);
        let sum: f64 = pairs.map(|(a, b)| (a - mean) * (b - mean)).sum();
        sum / (n.saturating_sub(lag).max(1) as f64 * spread)
    };
    let score = |lag: usize| at(lag).min(at(2 * lag).max(at(2 * lag + 1)).max(at(2 * lag - 1)));
    let best = (from..=to.min(n / 3))
        .map(|lag| (lag, score(lag) - at(lag / 2).max(0.0)))
        .max_by(|a, b| a.1.total_cmp(&b.1))?;
    // Several times the distance tell it more exactly.
    let mut exact = best.0 as f64;
    for k in 2..=6usize {
        let guess = exact * k as f64;
        let around = (guess - 2.0).max(1.0) as usize..=(guess + 2.0) as usize;
        if guess + 2.0 > n as f64 / 2.0 {
            break;
        }
        let top = around.max_by(|a, b| at(*a).total_cmp(&at(*b)))?;
        exact = top as f64 / k as f64;
    }
    Some((exact * cell, best.1.clamp(0.0, 1.0)))
}

/// Middles of the rungs along a tray, and whether each one shows.
fn rungs(v: &[f64], cell: f64, pitch: f64, long: f64) -> Vec<(f64, bool)> {
    let half = (RUNG / 2.0 / cell).round() as usize;
    let mean = v.iter().sum::<f64>() / v.len().max(1) as f64;
    let sum = |i: usize| -> f64 {
        let r = i.saturating_sub(half)..(i + half + 1).min(v.len());
        v[r.clone()].iter().sum::<f64>() / r.len().max(1) as f64
    };
    let smooth: Vec<f64> = (0..v.len()).map(sum).collect();
    let top = {
        let mut s = smooth.clone();
        s.sort_by(f64::total_cmp);
        s[(s.len() - 1) * 95 / 100]
    };
    let least = mean + 0.4 * (top - mean);
    // The best places, none closer to another one than most of the distance.
    let mut order: Vec<usize> = (0..v.len()).filter(|i| smooth[*i] >= least).collect();
    order.sort_by(|a, b| smooth[*b].total_cmp(&smooth[*a]));
    let mut found: Vec<f64> = vec![];
    for i in order {
        let own = i.saturating_sub(half)..(i + half + 1).min(v.len());
        let weight: f64 = own.clone().map(|k| v[k]).sum();
        let at = own.map(|k| (k as f64 + 0.5) * v[k]).sum::<f64>() / weight.max(1e-9) * cell;
        if found.iter().all(|f| (f - at).abs() > 0.7 * pitch) {
            found.push(at);
        }
    }
    found.sort_by(f64::total_cmp);
    let Some((&first, &last)) = found.first().zip(found.last()) else {
        return vec![];
    };
    // The ones that show tell the distance better.
    let steps = found.windows(2).map(|w| w[1] - w[0]);
    let own: Vec<f64> = steps.filter(|s| (s / pitch - 1.0).abs() < 0.2).collect();
    let pitch = if own.len() >= 4 {
        own.iter().sum::<f64>() / own.len() as f64
    } else {
        pitch
    };
    let mut out: Vec<(f64, bool)> = vec![];
    let mut before: Vec<(f64, bool)> = vec![];
    let mut t = first - pitch;
    while t > 0.0 {
        before.push((t, false));
        t -= pitch;
    }
    out.extend(before.into_iter().rev());
    for (i, at) in found.iter().enumerate() {
        out.push((*at, true));
        if let Some(next) = found.get(i + 1) {
            let n = ((next - at) / pitch).round().max(1.0);
            let step = (next - at) / n;
            out.extend((1..n as usize).map(|k| (at + k as f64 * step, false)));
        }
    }
    let mut t = last + pitch;
    while t < long {
        out.push((t, false));
        t += pitch;
    }
    out
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::elements::area;

    fn strut(high: f64) -> Frame {
        Frame {
            start: [0.0; 3],
            axis: [1.0, 0.0, 0.0],
            side: [0.0, 1.0, 0.0],
            up: [0.0, 0.0, 1.0],
            long: 1.0,
            wide: 0.0413,
            high,
        }
    }

    #[test]
    fn a_channel_has_the_section_of_the_catalog() {
        let ring = channel(0.0413, 0.0413);
        assert_eq!(ring.len(), 16);
        // About 3.6 square centimeters of steel.
        assert!((area(&ring) - 3.6e-4).abs() < 0.3e-4, "{}", area(&ring));
        for high in [0.016, 0.0206, 0.0413] {
            assert!(area(&channel(0.0413, high)) > 0.0);
        }
    }

    #[test]
    fn the_open_side_is_the_one_with_a_slot() {
        for (k, open) in [(0, 1.0), (1, -1.0)] {
            let mut s = Strut::new(strut(0.0413));
            for i in 0..1000 {
                let t = f64::from(i) / 1000.0;
                for j in -9..=9 {
                    let x = f64::from(j) * 0.002;
                    s.add([t, x, -open * 0.02]);
                    if x.abs() > SLOT / 2.0 {
                        s.add([t, x, open * 0.02]);
                    }
                }
            }
            assert_eq!(s.open_side(), (k, true));
        }
        // Without points, it faces what it carries.
        assert_eq!(Strut::new(strut(0.0413)).open_side(), (0, false));
        assert_eq!(Strut::new(strut(0.0826)).built().bodies.len(), 2);
    }

    #[test]
    fn hidden_rungs_follow_the_others() {
        let cell = 0.00625;
        let long = 4.0;
        let mut v = vec![0.05; (long / cell) as usize];
        let all: Vec<f64> = (0..17).map(|i| 0.12 + f64::from(i) * 0.2286).collect();
        for (i, t) in all.iter().enumerate() {
            if i == 5 || i == 6 {
                continue;
            }
            for (k, x) in v.iter_mut().enumerate() {
                if ((k as f64 + 0.5) * cell - t).abs() < 0.0125 {
                    *x = 0.9;
                }
            }
        }
        let (p, _) = pitch(&v, cell).unwrap();
        assert!((p - 0.2286).abs() < 0.003, "{p}");
        let found = rungs(&v, cell, p, long);
        assert_eq!(found.len(), all.len());
        for ((at, seen), t) in found.iter().zip(&all) {
            assert!((at - t).abs() < 0.008, "{at} {t}");
            assert_eq!(*seen, (t - all[5]).abs() > 0.1 && (t - all[6]).abs() > 0.1);
        }
    }
}
