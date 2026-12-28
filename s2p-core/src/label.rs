//! Assigns points to the element they lie on and groups each tile by type.

use crate::curved::Curved;
use crate::elements::{Element, ElementsFile, Shape, Slab};
use crate::error::{Error, Result};
use crate::geom::{cross, dot, unit, V3};
use crate::ingest::IngestOptions;
use crate::items::ItemType;
use crate::manifest::{Labels, Manifest, Tile, WorkFolder};
use crate::merge::for_each_tile;
use crate::progress::{count, Progress};
use crate::tile::{PointRecord, RawRecord, TileKey, TileReader, TILE_SIZE_M, UNITS_PER_M};
use crate::tile_writer::{write_tile, MemoryPool, TilePoints};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering::Relaxed;

/// How far a point may lie from a surface and still belong to it.
pub const DEFAULT_TOLERANCE_M: f64 = 0.02;

/// Gives every point the type of the nearest element surface within
/// `tolerance`, or none. Stores the elements in the work folder. Only
/// `max_ram` and `threads` of the options are used.
pub fn label(
    work: &Path,
    elements: ElementsFile,
    tolerance: f64,
    options: &IngestOptions,
    progress: &Progress,
) -> Result<Manifest> {
    label_in(work, elements, tolerance, None, options, progress)
}

/// Stores elements without giving points to them yet.
pub(crate) fn store(work: &Path, elements: ElementsFile) -> Result<()> {
    let work = WorkFolder::existing(work)?;
    let mut manifest = work.load_complete()?;
    manifest.labels = Labels::InProgress;
    manifest.changed.clear();
    work.save(&manifest)?;
    elements
        .relative_to(manifest.origin_shift)
        .save(&work.elements_path())
}

/// The same as `label`, but elements have changed only inside of these upright
/// boxes.
pub(crate) fn label_in(
    work: &Path,
    elements: ElementsFile,
    tolerance: f64,
    changed: Option<Vec<(V3, V3)>>,
    options: &IngestOptions,
    progress: &Progress,
) -> Result<Manifest> {
    if !(0.0001..=0.5).contains(&tolerance) {
        return Err(Error::Input(
            "the tolerance must be between 0.1 mm and 500 mm".into(),
        ));
    }
    let work = WorkFolder::existing(work)?;
    let mut manifest = work.load_complete()?;

    let elements = elements.relative_to(manifest.origin_shift);
    let targets: Vec<Target> = elements.elements.iter().flat_map(Target::of).collect();

    // After an interrupted run, nothing is known about any tile.
    let changed = changed.filter(|_| manifest.labels == Labels::Done);
    let earlier = manifest.changed.drain(..).map(|[lo, hi]| (lo, hi));
    let changed = changed.map(|mut list| {
        list.extend(earlier);
        list
    });

    // Marked first, so an interrupted run is recognised and can be repeated.
    manifest.labels = Labels::InProgress;
    work.save(&manifest)?;

    let pool = MemoryPool::new(options.max_ram / 4 * 3);
    let threads = options.thread_pool()?;

    progress.note(format!(
        "Sorting the points into {} elements",
        count(elements.elements.len() as u64)
    ));
    // This may be the last part of a longer job.
    let tiles = progress.tiles_done.load(Relaxed) + manifest.tiles.len() as u64;
    progress.tiles_total.store(tiles, Relaxed);
    let tiles = std::mem::take(&mut manifest.tiles);
    manifest.tiles = threads.install(|| {
        for_each_tile(tiles, progress, |tile| {
            progress.working_at(tile.key);
            let corner = tile.key.corner();
            let same = changed.as_ref().is_some_and(|list| {
                !list.iter().any(|(lo, hi)| {
                    (0..3).all(|i| lo[i] <= corner[i] + TILE_SIZE_M && hi[i] >= corner[i])
                })
            });
            if same {
                return Ok(tile.clone());
            }
            let path = work.tile_path(tile.key);
            let header = TileReader::open(&path)?.header;
            if (header.count, header.checksum) != (tile.count, tile.checksum) {
                return Err(Error::Corrupt(format!(
                    "tile {} does not match the manifest",
                    tile.key.file_name()
                )));
            }
            let near = targets_near(&targets, tile.key, tolerance);
            if near.is_empty() && header.items[0] == header.count {
                return Ok(Tile::from(&header));
            }
            let points = Relabel {
                path: path.clone(),
                tile,
                near,
                tolerance,
            };
            write_tile(&path, &points, &pool, pool.part_limit()).map(|h| Tile::from(&h))
        })
    })?;
    // Elements first: once the manifest says "done", both must match.
    elements.save(&work.elements_path())?;
    manifest.labels = Labels::Done;
    work.save(&manifest)?;
    Ok(manifest)
}

struct Relabel<'a> {
    path: PathBuf,
    tile: &'a Tile,
    /// Relative to the corner of the tile.
    near: Vec<Near>,
    tolerance: f64,
}

impl TilePoints for Relabel<'_> {
    fn key(&self) -> TileKey {
        self.tile.key
    }

    fn expected(&self) -> (u64, u64) {
        (self.tile.count, self.tile.checksum)
    }

    fn replay(&self, each: &mut dyn FnMut(&[RawRecord])) -> Result<()> {
        let mut reader = TileReader::open(&self.path)?;
        while let Some(chunk) = reader.next_chunk()? {
            each(chunk);
        }
        Ok(())
    }

    fn classify(&self, records: &[RawRecord], codes: &mut [u8]) {
        for (r, code) in records.iter().zip(codes) {
            let p = PointRecord::from_bytes(r)
                .pos
                .map(|v| f64::from(v) / UNITS_PER_M);
            *code = code_at(&self.near, p, self.tolerance).unwrap_or(*code);
        }
    }
}

/// Type of the nearest surface within `tolerance`, if there is one.
fn code_at(near: &[Near], p: V3, tolerance: f64) -> Option<u8> {
    let mut best = tolerance;
    let mut code = None;
    let mut open = None;
    let mut built = true;
    for t in near {
        if let Near::Opening(t) = t {
            if t.contains(p) {
                open = Some(t.code);
            }
            continue;
        }
        let d = t.distance(p, best);
        if d < best {
            best = d;
            let kind = t.kind();
            (code, built) = (Some(kind.0), kind.1);
        }
    }
    // All of a door belongs to it, but not the duct that goes through.
    open.filter(|_| built).or(code)
}

/// Surfaces of elements, to tell which points are not on any of them.
pub(crate) struct Surfaces<'a> {
    targets: Vec<Target<'a>>,
    /// The element each one is of.
    owner: Vec<usize>,
}

impl<'a> Surfaces<'a> {
    pub fn of(elements: &'a [Element]) -> Self {
        let all = elements.iter().enumerate();
        let all = all.flat_map(|(i, e)| Target::of(e).map(move |t| (t, i)));
        let (targets, owner) = all.unzip();
        Self { targets, owner }
    }

    /// The element whose surface is closest to a place, if it is closer than
    /// `limit`, and how far it is. Floors and ceilings do not count.
    pub fn nearest(&self, p: V3, limit: f64, skip: impl Fn(usize) -> bool) -> Option<(usize, f64)> {
        let mut best = None;
        let mut least = limit;
        for (t, &owner) in self.targets.iter().zip(&self.owner) {
            let d = match t {
                Target::Solid(s) => s.distance(p, least),
                Target::Curved(_, c, _) => c.distance(p),
                Target::Opening(_) | Target::Slab(..) | Target::Edge(..) | Target::Paint(..) => {
                    continue
                }
            };
            if d < least && !skip(owner) {
                least = d;
                best = Some((owner, d));
            }
        }
        best
    }

    /// Code of the type that places in a tile belong to, or 0. They are
    /// relative to its corner.
    pub fn types(&self, key: TileKey, tolerance: f64) -> impl Fn(V3) -> u8 {
        let near = targets_near(&self.targets, key, tolerance);
        move |p| code_at(&near, p, tolerance).unwrap_or(0)
    }

    /// Places in a tile, relative to its corner, that are farther than
    /// `tolerance` from every surface.
    pub fn free(&self, key: TileKey, tolerance: f64) -> impl Fn(V3) -> bool {
        let near = targets_near(&self.targets, key, tolerance);
        move |p| near.iter().all(|t| t.distance(p, tolerance) >= tolerance)
    }
}

/// Walls and slabs are less straight than what comes from a factory.
pub(crate) const UNEVEN: f64 = 0.6;

/// An element prepared for many distance checks.
#[derive(Clone, Copy)]
enum Target<'a> {
    Solid(Solid),
    Curved(u8, Curved, &'a Shape),
    /// Doors, windows and machines, with everything in them.
    Opening(Solid),
    Slab(u8, &'a Slab, Side),
    /// The lines around a parking space.
    Paint(u8, &'a Slab),
    /// The upright sides of a small plate.
    Edge(u8, &'a Slab),
}

/// Which side of a slab is seen.
#[derive(Clone, Copy, PartialEq)]
enum Side {
    Top,
    Bottom,
}

/// The same next to a tile, relative to its corner.
enum Near {
    Solid(Solid),
    /// With the corner of the tile.
    Curved(u8, Curved, [f64; 3]),
    Opening(Solid),
    Level(Level),
    Edge(Edge),
    Paint(Paint),
}

impl<'a> Target<'a> {
    fn of(e: &'a Element) -> impl Iterator<Item = Self> + 'a {
        e.bodies().flat_map(|shape| Self::body(e, shape))
    }

    fn body(e: &'a Element, shape: &'a Shape) -> Vec<Self> {
        let code = e.class.code() as u8;
        if let Some(c) = Curved::new(shape) {
            return vec![Self::Curved(code, c, shape)];
        }
        if let Shape::Slab(s) = shape {
            let bottom = |f: &Vec<String>| f.iter().any(|n| n == "bottom");
            let (top, under) = (
                Self::Slab(code, s, Side::Top),
                Self::Slab(code, s, Side::Bottom),
            );
            return match e.class {
                // The cap plate of a column.
                ItemType::Column => vec![under, Self::Edge(code, s)],
                ItemType::Ceiling => vec![under],
                ItemType::ParkingSpace => vec![Self::Paint(code, s)],
                ItemType::Stair => vec![top, under, Self::Edge(code, s)],
                _ if e.observed_faces.as_ref().is_some_and(bottom) => vec![top, under],
                _ => vec![top],
            };
        }
        let mut solid = Solid::new(code, shape);
        vec![match e.class {
            ItemType::Door | ItemType::Window => {
                // With the frame, which stands out a little.
                solid.half[0] += 0.03;
                Self::Opening(solid)
            }
            ItemType::Equipment | ItemType::Vehicle | ItemType::Furniture => {
                // The floor below it stays what it is.
                let low = usize::from(solid.axis[2] > 0.99);
                let lift = [0.0, 0.03_f64.min(solid.length / 2.0)][low];
                solid.start[2] += lift;
                solid.length += [0.0, 0.01][low] - lift;
                solid.half = solid.half.map(|v| v + 0.01);
                Self::Opening(solid)
            }
            ItemType::Wall => {
                solid.wall = true;
                Self::Solid(solid)
            }
            _ => Self::Solid(solid),
        }]
    }
}

impl Near {
    /// From a place relative to the corner of the tile. Beyond `limit` it may
    /// be anything larger.
    #[inline]
    fn distance(&self, p: V3, limit: f64) -> f64 {
        match self {
            Near::Opening(t) if t.contains(p) => 0.0,
            Near::Opening(_) => f64::INFINITY,
            Near::Solid(t) => t.distance(p, limit),
            Near::Curved(_, c, corner) => c.distance([0, 1, 2].map(|i| p[i] + corner[i])),
            Near::Level(t) => t.distance(p),
            Near::Edge(t) => t.distance(p, limit),
            Near::Paint(t) => t.distance(p, limit),
        }
    }

    /// Code of its type, and whether that is a part of the building itself.
    fn kind(&self) -> (u8, bool) {
        match self {
            Near::Solid(t) => (t.code, t.wall),
            Near::Curved(code, ..) => (*code, false),
            Near::Opening(t) => (t.code, true),
            Near::Level(t) => (t.code, true),
            Near::Edge(t) => (t.code, false),
            Near::Paint(t) => (t.edge.code, false),
        }
    }
}

/// The upright sides of a small plate.
struct Edge {
    code: u8,
    /// Relative to the corner of the tile.
    outline: Vec<[f64; 2]>,
    low: f64,
    high: f64,
}

impl Edge {
    fn new(code: u8, slab: &Slab, corner: [f64; 3], tolerance: f64) -> Option<Self> {
        let (lo, hi) = slab.bounds();
        let near = |lo: f64, hi: f64, i: usize| {
            lo - tolerance <= corner[i] + TILE_SIZE_M && hi + tolerance >= corner[i]
        };
        let (low, high) = (slab.top - slab.thickness, slab.top);
        let touches = near(lo[0], hi[0], 0) && near(lo[1], hi[1], 1) && near(low, high, 2);
        touches.then(|| Self {
            code,
            outline: (slab.outline.iter())
                .map(|p| [p[0] - corner[0], p[1] - corner[1]])
                .collect(),
            low: low - corner[2],
            high: high - corner[2],
        })
    }

    fn distance(&self, p: [f64; 3], limit: f64) -> f64 {
        if p[2] < self.low - limit || p[2] > self.high + limit {
            return f64::INFINITY;
        }
        let all = (0..self.outline.len()).map(|k| self.off(k, p));
        all.fold(f64::INFINITY, f64::min)
    }

    /// Distance to one of its sides, seen from above.
    fn off(&self, k: usize, p: [f64; 3]) -> f64 {
        let (a, b) = (self.outline[k], self.outline[(k + 1) % self.outline.len()]);
        {
            let (d, q) = ([b[0] - a[0], b[1] - a[1]], [p[0] - a[0], p[1] - a[1]]);
            let t = (q[0] * d[0] + q[1] * d[1]) / (d[0] * d[0] + d[1] * d[1]).max(1e-12);
            let t = t.clamp(0.0, 1.0);
            (q[0] - d[0] * t).hypot(q[1] - d[1] * t)
        }
    }
}

/// The lines along a parking space, which are its first and third side.
struct Paint {
    edge: Edge,
    slab: Slab,
    corner: [f64; 3],
}

impl Paint {
    /// Half the width of a line, with some room.
    const HALF: f64 = 0.075;
    /// The floor slopes toward its drains.
    const SLOPED: f64 = 0.4;

    fn new(code: u8, slab: &Slab, corner: [f64; 3]) -> Option<Self> {
        let edge = Edge::new(code, slab, corner, Self::SLOPED)?;
        Some(Self {
            edge,
            slab: slab.clone(),
            corner,
        })
    }

    /// 0 on a line.
    fn distance(&self, p: [f64; 3], limit: f64) -> f64 {
        let on = |k: usize| k < self.edge.outline.len() && self.edge.off(k, p) < Self::HALF;
        if (p[2] - self.edge.high).abs() > Self::SLOPED || !(on(0) || on(2)) {
            return f64::INFINITY;
        }
        let at = [p[0] + self.corner[0], p[1] + self.corner[1]];
        let off = p[2] + self.corner[2] - self.slab.top_at(at);
        if off.abs() < limit.max(DEFAULT_TOLERANCE_M) {
            0.0
        } else {
            f64::INFINITY
        }
    }
}

/// Heights of the seen side of a slab over one tile.
struct Level {
    code: u8,
    /// By columns along x. NaN where the slab does not reach.
    z: Vec<f32>,
}

impl Level {
    const CELLS: usize = 80;
    const CELL: f64 = TILE_SIZE_M / Self::CELLS as f64;

    fn new(code: u8, slab: &Slab, side: Side, corner: [f64; 3], tolerance: f64) -> Option<Self> {
        let (lo, hi) = slab.bounds();
        if (0..2).any(|i| lo[i] > corner[i] + TILE_SIZE_M || hi[i] < corner[i]) {
            return None;
        }
        let reach = tolerance / UNEVEN;
        let mut any = false;
        let mut z = vec![f32::NAN; Self::CELLS * Self::CELLS];
        for (i, z) in z.iter_mut().enumerate() {
            let at = [i / Self::CELLS, i % Self::CELLS];
            let p = [0, 1].map(|k| corner[k] + (at[k] as f64 + 0.5) * Self::CELL);
            let height = match side {
                Side::Bottom => slab.bottom_at(p),
                _ => slab.top_at(p),
            };
            let own = height - corner[2];
            if (-reach..TILE_SIZE_M + reach).contains(&own) && slab.covers(p) {
                *z = own as f32;
                any = true;
            }
        }
        any.then_some(Self { code, z })
    }

    #[inline]
    fn distance(&self, p: [f64; 3]) -> f64 {
        let [x, y] = [p[0], p[1]].map(|v| ((v / Self::CELL) as usize).min(Self::CELLS - 1));
        let d = (p[2] - f64::from(self.z[x * Self::CELLS + y])).abs() * UNEVEN;
        if d.is_nan() {
            f64::INFINITY
        } else {
            d
        }
    }
}

/// A cylinder or a box.
#[derive(Clone, Copy, Debug)]
struct Solid {
    code: u8,
    start: [f64; 3],
    axis: [f64; 3],
    length: f64,
    /// Unit vectors across the run.
    side: [f64; 3],
    up: [f64; 3],
    /// Radius twice for a cylinder.
    half: [f64; 2],
    round: bool,
    /// Its inside counts, too.
    wall: bool,
}

impl Solid {
    fn new(code: u8, shape: &Shape) -> Self {
        let (start, end) = shape.ends();
        let run = [0, 1, 2].map(|i| end[i] - start[i]);
        let axis = unit(run);
        let (hint, half, round) = match *shape {
            Shape::Cylinder { radius, .. } => {
                let steep = axis[2].abs() > 0.9;
                let hint = if steep {
                    [1.0, 0.0, 0.0]
                } else {
                    [0.0, 0.0, 1.0]
                };
                (hint, [radius; 2], true)
            }
            Shape::Box {
                width, height, up, ..
            } => (up, [width / 2.0, height / 2.0], false),
            // Only for its bounds. See `Level`.
            Shape::Slab(_) | Shape::Bend { .. } | Shape::Taper { .. } | Shape::Profile { .. } => {
                ([0.0, 0.0, 1.0], [0.0; 2], false)
            }
        };
        let side = unit(cross(hint, axis));
        Self {
            code,
            start,
            axis,
            length: dot(run, run).sqrt(),
            side,
            up: cross(axis, side),
            half,
            round,
            wall: false,
        }
    }

    /// Distance to the outer surface, ignoring the end caps. Anything beyond
    /// `limit` may be returned as infinity.
    #[inline]
    fn distance(&self, p: [f64; 3], limit: f64) -> f64 {
        /// Points inside a wall are its frame, or noise.
        const INSIDE: f64 = 0.015;
        let d = [0, 1, 2].map(|i| p[i] - self.start[i]);
        let along = dot(d, self.axis);
        if along < -limit || along > self.length + limit {
            return f64::INFINITY;
        }
        let (x, y) = (dot(d, self.side), dot(d, self.up));
        if self.round {
            return (x.hypot(y) - self.half[0]).abs();
        }
        let (dx, dy) = (x.abs() - self.half[0], y.abs() - self.half[1]);
        let off = if dx <= 0.0 && dy <= 0.0 {
            -dx.max(dy)
        } else {
            dx.max(0.0).hypot(dy.max(0.0))
        };
        match self.wall {
            true if dx <= 0.0 && dy <= 0.0 => (off * UNEVEN).min(INSIDE),
            true => off * UNEVEN,
            false => off,
        }
    }

    /// Whether a point is inside.
    #[inline]
    fn contains(&self, p: [f64; 3]) -> bool {
        let d = [0, 1, 2].map(|i| p[i] - self.start[i]);
        let along = dot(d, self.axis);
        let (x, y) = (dot(d, self.side), dot(d, self.up));
        (0.0..self.length).contains(&along)
            && if self.round {
                x.hypot(y) < self.half[0]
            } else {
                x.abs() < self.half[0] && y.abs() < self.half[1]
            }
    }

    fn moved(mut self, by: [f64; 3]) -> Self {
        for i in 0..3 {
            self.start[i] += by[i];
        }
        self
    }

    /// Whether it could touch a tile at the origin.
    fn reaches_tile(&self, tolerance: f64) -> bool {
        (0..3).all(|i| {
            let end = self.start[i] + self.axis[i] * self.length;
            let across = self.side[i].abs() * self.half[0] + self.up[i].abs() * self.half[1];
            let reach = tolerance / UNEVEN + across;
            self.start[i].min(end) - reach <= TILE_SIZE_M && self.start[i].max(end) + reach >= 0.0
        })
    }
}

/// Elements that could touch a tile, moved to its corner.
fn targets_near(targets: &[Target], key: TileKey, tolerance: f64) -> Vec<Near> {
    let corner = key.corner();
    let back = corner.map(|v| -v);
    let near = targets.iter().filter_map(|t| match *t {
        Target::Solid(s) => {
            let s = s.moved(back);
            s.reaches_tile(tolerance).then_some(Near::Solid(s))
        }
        Target::Curved(code, c, shape) => {
            let (a, b) = shape.ends();
            let reach = shape.reach() + tolerance;
            let touches = (0..3).all(|i| {
                a[i].min(b[i]) - reach <= corner[i] + TILE_SIZE_M
                    && a[i].max(b[i]) + reach >= corner[i]
            });
            touches.then_some(Near::Curved(code, c, corner))
        }
        Target::Opening(s) => {
            let s = s.moved(back);
            s.reaches_tile(tolerance).then_some(Near::Opening(s))
        }
        Target::Slab(code, slab, side) => {
            Level::new(code, slab, side, corner, tolerance).map(Near::Level)
        }
        Target::Edge(code, slab) => Edge::new(code, slab, corner, tolerance).map(Near::Edge),
        Target::Paint(code, slab) => Paint::new(code, slab, corner).map(Near::Paint),
    });
    near.collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distances_to_surfaces() {
        let pipe = Solid::new(
            1,
            &Shape::Cylinder {
                start: [1.0, 0.0, 0.0],
                end: [1.0, 5.0, 0.0],
                radius: 0.1,
            },
        );
        let close = |a: f64, b: f64| assert!((a - b).abs() < 1e-12, "{a} is not {b}");
        close(pipe.distance([1.0, 2.0, 0.11], 0.02), 0.01);
        close(pipe.distance([1.0, 2.0, 0.0], 0.02), 0.1);
        close(pipe.distance([1.095, 0.0, 0.0], 0.02), 0.005);
        assert_eq!(pipe.distance([1.1, 5.03, 0.0], 0.02), f64::INFINITY);

        let duct = Solid::new(
            2,
            &Shape::Box {
                start: [0.0, 0.0, 3.0],
                end: [4.0, 0.0, 3.0],
                width: 0.6,
                height: 0.3,
                up: [0.0, 0.0, 1.0],
            },
        );
        close(duct.distance([2.0, 0.31, 3.0], 0.02), 0.01);
        close(duct.distance([2.0, 0.0, 2.84], 0.02), 0.01);
        close(duct.distance([2.0, 0.29, 3.0], 0.02), 0.01);
        close(duct.distance([2.0, 0.303, 3.154], 0.02), 0.005);
    }

    #[test]
    fn walls_count_inside_and_slabs_on_one_side() {
        let shape = Shape::Box {
            start: [0.0, 0.0, 1.5],
            end: [4.0, 0.0, 1.5],
            width: 0.2,
            height: 3.0,
            up: [0.0, 0.0, 1.0],
        };
        let mut wall = Solid::new(3, &shape);
        wall.wall = true;
        assert!(wall.distance([1.0, 0.13, 1.0], 0.02) < 0.02);
        assert!(wall.distance([1.0, 0.0, 1.0], 0.02) < 0.02);
        assert!(wall.distance([1.0, 0.14, 1.0], 0.02) > 0.02);

        let slab = Slab {
            outline: vec![[1.0, 1.0], [3.0, 1.0], [3.0, 9.0], [1.0, 9.0]],
            holes: vec![],
            top: 2.5,
            thickness: 0.3,
            relief: None,
            under: None,
        };
        let near = |side| Level::new(4, &slab, side, [0.0; 3], 0.02);
        let (top, bottom) = (near(Side::Top), near(Side::Bottom));
        let d = |l: &Option<Level>, p| l.as_ref().map_or(f64::NAN, |l| l.distance(p));
        assert!(d(&top, [2.0, 3.0, 2.51]) < 0.02);
        assert!(d(&top, [2.0, 3.0, 2.2]) > 0.02);
        assert!(d(&bottom, [2.0, 3.0, 2.2]) < 0.02);
        assert_eq!(d(&top, [0.5, 3.0, 2.5]), f64::INFINITY);
        assert!(Level::new(4, &slab, Side::Top, [4.0, 0.0, 0.0], 0.02).is_none());
    }
}
