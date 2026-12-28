//! Pictures and measurements of any part of the scan, for someone who decides
//! what things are: a person, or a program that can look at pictures.

use crate::bars::{Bar, Sampled};
use crate::curved::Curved;
use crate::elements::{Element, Shape};
use crate::error::{Error, Result};
use crate::geom::{add, dot, length, mul, sub, unit, V3};
use crate::ingest::IngestOptions;
use crate::items::ItemType;
use crate::label::{Surfaces, DEFAULT_TOLERANCE_M};
use crate::lines::Strand;
use crate::manifest::{Manifest, Tile, WorkFolder};
use crate::measure::measure;
use crate::progress::Progress;
use crate::region::Region;
use crate::tile::{PointRecord, TileReader, UNITS_PER_M};
use rayon::prelude::*;
use std::path::Path;

/// Where the viewer stands. Seen from below, x and y point the same way as
/// from above, as on a ceiling plan.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum From {
    Above,
    Below,
    North,
    South,
    East,
    West,
}

impl From {
    /// Axis and direction to the right, up, and to the viewer.
    fn axes(self) -> [(usize, f64); 3] {
        match self {
            From::Above => [(0, 1.0), (1, 1.0), (2, 1.0)],
            From::Below => [(0, 1.0), (1, 1.0), (2, -1.0)],
            From::South => [(0, 1.0), (2, 1.0), (1, -1.0)],
            From::North => [(0, -1.0), (2, 1.0), (1, 1.0)],
            From::East => [(1, 1.0), (2, 1.0), (0, 1.0)],
            From::West => [(1, -1.0), (2, 1.0), (0, -1.0)],
        }
    }
}

/// What the points are colored by.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Colors {
    /// As the scanner saw them.
    Scan,
    /// Blue is far from the viewer, red is near.
    Depth,
    /// By the type of the element they are on; gray if there is none.
    Items,
    /// As the scanner saw them, but pale where they are on an element.
    Left,
}

/// What to draw.
#[derive(Clone, Debug)]
pub struct View {
    pub region: Region,
    pub from: From,
    pub colors: Colors,
    /// Pixels along the longer side.
    pub pixels: usize,
}

/// Something with its outline and a name in the picture: digits and capital
/// letters.
#[derive(Clone, Debug)]
pub struct Mark<'a> {
    pub shape: &'a Shape,
    /// Bodies that belong to it, too.
    pub parts: &'a [Shape],
    pub color: [u8; 3],
    pub label: String,
}

#[derive(Clone, Debug)]
pub struct Picture {
    pub width: usize,
    pub height: usize,
    /// Three bytes per pixel, row by row from the top.
    pub rgb: Vec<u8>,
    /// Meters per pixel, and between the lines of the grid.
    pub scale: f64,
    pub grid: f64,
    /// Points in the box.
    pub points: u64,
}

/// Points are drawn about this large, so that surfaces look closed.
const DOT: f64 = 0.007;
const PAPER: [u8; 3] = [255; 3];
const MOST_PIXELS: usize = 2000;

struct Sheet {
    depth: Vec<f32>,
    rgb: Vec<[u8; 3]>,
    points: u64,
}

/// Tiles that a region touches.
fn tiles_in<'a>(manifest: &'a Manifest, region: &Region) -> Result<Vec<&'a Tile>> {
    if !region.is_usable() {
        return Err(Error::Input("the box is empty".into()));
    }
    Ok((manifest.tiles.iter())
        .filter(|t| region.touches(t.key))
        .collect())
}

/// Calls `each` with the points in the region, and collects its results.
pub(crate) fn over_points<T: Send>(
    work: &WorkFolder,
    manifest: &Manifest,
    region: &Region,
    empty: impl Fn() -> T + Sync,
    each: impl Fn(&mut T, &Tile, V3, &PointRecord) + Sync,
    merge: impl Fn(T, T) -> T + Sync + Send,
) -> Result<T> {
    let tiles = tiles_in(manifest, region)?;
    let parts = tiles.len().div_ceil(16).max(1);
    let sums: Vec<T> = tiles
        .par_chunks(parts)
        .map(|tiles| {
            let mut sum = empty();
            for tile in tiles {
                let whole = region.covers(tile.key);
                let mut reader = TileReader::open(&work.tile_path(tile.key))?;
                while let Some(chunk) = reader.next_chunk()? {
                    for raw in chunk {
                        let r = PointRecord::from_bytes(raw);
                        let p = r.position(tile.key);
                        if whole || region.contains(p) {
                            each(&mut sum, tile, p, &r);
                        }
                    }
                }
            }
            Ok(sum)
        })
        .collect::<Result<_>>()?;
    Ok(sums.into_iter().reduce(&merge).unwrap_or_else(empty))
}

/// Draws the points in a box as seen from one side, without perspective.
pub fn picture(
    work: &WorkFolder,
    manifest: &Manifest,
    view: &View,
    elements: &[Element],
    marks: &[Mark],
) -> Result<Picture> {
    let region = &view.region;
    let axes = view.from.axes();
    let half = [0, 1].map(|i| region.half[axes[i].0]);
    let scale = 2.0 * half[0].max(half[1]) / view.pixels.clamp(64, MOST_PIXELS) as f64;
    let [width, height] = half.map(|h| ((2.0 * h / scale).round() as usize).clamp(16, MOST_PIXELS));
    let deep = region.half[axes[2].0];
    let paper = Paper {
        axes,
        half,
        scale,
        height,
    };
    let reach = (DOT / scale / 2.0).min(20.0);
    let step = reach as isize;
    // Which elements the points of each tile are on.
    let surfaces = Surfaces::of(elements);
    let on = matches!(view.colors, Colors::Items | Colors::Left);
    let mut sheet = {
        let tiles = tiles_in(manifest, region)?;
        let near: std::collections::HashMap<_, _> = tiles
            .iter()
            .filter(|_| on)
            .map(|t| (t.key, surfaces.types(t.key, DEFAULT_TOLERANCE_M)))
            .collect();
        over_points(
            work,
            manifest,
            region,
            || Sheet {
                depth: vec![f32::NEG_INFINITY; width * height],
                rgb: vec![PAPER; width * height],
                points: 0,
            },
            |s, tile, p, r| {
                let q = region.local(p);
                let [u, v] = paper.place(q);
                let d = q[axes[2].0] * axes[2].1;
                let class = near.get(&tile.key).map(|f| {
                    ItemType::from_code(f(r.pos.map(|v| f64::from(v) / UNITS_PER_M)).into())
                });
                let class = class.flatten().unwrap_or_default();
                let rgb = match view.colors {
                    Colors::Scan => r.rgb,
                    Colors::Depth => rainbow((d + deep) / (2.0 * deep)),
                    Colors::Items => class.color(),
                    Colors::Left if class == ItemType::Unclassified => r.rgb,
                    Colors::Left => r.rgb.map(|c| 205 + c / 8),
                };
                s.points += 1;
                let [cu, cv] = [u.floor() as isize, v.floor() as isize];
                for y in cv - step..=cv + step {
                    for x in cu - step..=cu + step {
                        let off = ((x - cu) as f64).hypot((y - cv) as f64);
                        let inside =
                            (0..width as isize).contains(&x) && (0..height as isize).contains(&y);
                        if off > reach.max(0.5) || !inside {
                            continue;
                        }
                        let k = y as usize * width + x as usize;
                        if d as f32 > s.depth[k] {
                            s.depth[k] = d as f32;
                            s.rgb[k] = rgb;
                        }
                    }
                }
            },
            |mut a, b| {
                a.points += b.points;
                for k in 0..a.depth.len() {
                    if b.depth[k] > a.depth[k] {
                        a.depth[k] = b.depth[k];
                        a.rgb[k] = b.rgb[k];
                    }
                }
                a
            },
        )?
    };
    fill(&mut sheet, width, height);
    let mut out = Canvas {
        width,
        height,
        rgb: shaded(&sheet, width, height),
    };
    let grid = out.grid(region, &paper);
    out.marks(region, &paper, marks);
    Ok(Picture {
        width,
        height,
        rgb: out.rgb.into_flattened(),
        scale,
        grid,
        points: sheet.points,
    })
}

/// How places in the box are put on the picture.
struct Paper {
    axes: [(usize, f64); 3],
    half: [f64; 2],
    scale: f64,
    height: usize,
}

impl Paper {
    /// Pixels from the left and from the top.
    fn place(&self, q: V3) -> [f64; 2] {
        let [u, v] = [0, 1].map(|i| {
            let (axis, sign) = self.axes[i];
            (q[axis] * sign + self.half[i]) / self.scale
        });
        [u, self.height as f64 - v]
    }
}

/// Closes single holes, through which something far behind shows.
fn fill(sheet: &mut Sheet, width: usize, height: usize) {
    const BEHIND: f32 = 0.03;
    let depth = sheet.depth.clone();
    let rgb = sheet.rgb.clone();
    let around = [-1, 0, 1]
        .into_iter()
        .flat_map(|y| [-1, 0, 1].map(|x| [x, y]));
    let around: Vec<[isize; 2]> = around.filter(|o| *o != [0, 0]).collect();
    let new = sheet.depth.par_iter_mut().zip(&mut sheet.rgb).enumerate();
    new.for_each(|(k, (d, c))| {
        let [x, y] = [k % width, k / width];
        if x == 0 || y == 0 || x + 1 == width || y + 1 == height {
            return;
        }
        let near = around
            .iter()
            .map(|[i, j]| k.wrapping_add_signed(j * width as isize + i));
        let mut near: Vec<usize> = near.filter(|n| depth[*n] > depth[k] + BEHIND).collect();
        if near.len() >= 5 {
            near.sort_by(|a, b| depth[*a].total_cmp(&depth[*b]));
            let n = near[near.len() / 2];
            (*d, *c) = (depth[n], rgb[n]);
        }
    });
}

/// Darkens what is behind something close to it, so that edges show.
fn shaded(sheet: &Sheet, width: usize, height: usize) -> Vec<[u8; 3]> {
    const FAR: f32 = 0.08;
    let at = |x: isize, y: isize| {
        let inside = (0..width as isize).contains(&x) && (0..height as isize).contains(&y);
        inside.then(|| sheet.depth[y as usize * width + x as usize])
    };
    (0..width * height)
        .into_par_iter()
        .map(|k| {
            let d = sheet.depth[k];
            if d == f32::NEG_INFINITY {
                return PAPER;
            }
            let [x, y] = [(k % width) as isize, (k / width) as isize];
            let mut dark = 0.0;
            for far in [1, 3] {
                for (i, j) in [(1, 0), (-1, 0), (0, 1), (0, -1)] {
                    if let Some(n) = at(x + i * far, y + j * far) {
                        if n > d {
                            dark += ((n - d) / FAR).min(1.0) / 8.0;
                        }
                    }
                }
            }
            sheet.rgb[k].map(|c| (f32::from(c) * (1.0 - 0.65 * dark)) as u8)
        })
        .collect()
}

/// From blue over green to red.
fn rainbow(k: f64) -> [u8; 3] {
    let k = k.clamp(0.0, 1.0) * 4.0;
    let ramp = |from: f64| (255.0 * (1.5 - (k - from).abs()).clamp(0.0, 1.0)) as u8;
    [ramp(3.0), ramp(2.0), ramp(1.0)]
}

struct Canvas {
    width: usize,
    height: usize,
    rgb: Vec<[u8; 3]>,
}

impl Canvas {
    fn mix(&mut self, x: f64, y: f64, color: [u8; 3], share: f64) {
        if x < 0.0 || y < 0.0 || x >= self.width as f64 || y >= self.height as f64 {
            return;
        }
        let old = &mut self.rgb[y as usize * self.width + x as usize];
        for i in 0..3 {
            old[i] = (f64::from(old[i]) * (1.0 - share) + f64::from(color[i]) * share) as u8;
        }
    }

    fn line(&mut self, a: [f64; 2], b: [f64; 2], color: [u8; 3], share: f64, wide: usize) {
        // Only the part in the picture.
        let limits = [self.width as f64, self.height as f64];
        let (mut from, mut to) = (0.0f64, 1.0f64);
        for i in 0..2 {
            let run = b[i] - a[i];
            if run.abs() < 1e-9 {
                if a[i] < 0.0 || a[i] >= limits[i] {
                    return;
                }
                continue;
            }
            let ends = [-a[i] / run, (limits[i] - a[i]) / run];
            from = from.max(ends[0].min(ends[1]));
            to = to.min(ends[0].max(ends[1]));
        }
        if from >= to {
            return;
        }
        let long = (b[0] - a[0]).abs().max((b[1] - a[1]).abs());
        let steps = ((to - from) * long).ceil().max(1.0) as usize;
        let level = (b[0] - a[0]).abs() > (b[1] - a[1]).abs();
        for k in 0..=steps {
            let t = from + (to - from) * k as f64 / steps as f64;
            let p = [0, 1].map(|i| a[i] + (b[i] - a[i]) * t);
            for w in 0..wide {
                let off = w as f64 - (wide - 1) as f64 / 2.0;
                let [dx, dy] = if level { [0.0, off] } else { [off, 0.0] };
                self.mix(p[0] + dx, p[1] + dy, color, share);
            }
        }
    }

    /// Text on a plate, with its middle or left edge at a place.
    fn text(&mut self, at: [f64; 2], text: &str, ink: [u8; 3], plate: [u8; 3]) {
        const BIG: usize = 2;
        let wide = text.len() * 6 * BIG + BIG;
        let high = 9 * BIG;
        let limit =
            |v: f64, size: usize, all: usize| v.clamp(0.0, all.saturating_sub(size) as f64).floor();
        let left = limit(at[0] - wide as f64 / 2.0, wide, self.width);
        let top = limit(at[1] - high as f64 / 2.0, high, self.height);
        for y in 0..high {
            for x in 0..wide {
                self.mix(left + x as f64, top + y as f64, plate, 0.85);
            }
        }
        for (n, c) in text.chars().enumerate() {
            for (column, bits) in glyph(c).into_iter().enumerate() {
                for y in (0..8 * BIG).filter(|y| bits >> (y / BIG) & 1 == 1) {
                    for x in 0..BIG {
                        let px = left + ((n * 6 + column + 1) * BIG - BIG / 2 + x) as f64;
                        self.mix(px, top + (y + BIG / 2) as f64, ink, 1.0);
                    }
                }
            }
        }
    }

    /// Lines at round coordinates, with their numbers at the edges. A turned
    /// box has them from its center.
    fn grid(&mut self, region: &Region, paper: &Paper) -> f64 {
        const STEPS: [f64; 10] = [0.02, 0.05, 0.1, 0.25, 0.5, 1.0, 2.0, 5.0, 10.0, 20.0];
        let step = STEPS
            .into_iter()
            .find(|s| s / paper.scale >= 95.0)
            .unwrap_or(50.0);
        let digits = if step < 0.1 || step == 0.25 {
            2
        } else {
            usize::from(step < 1.0)
        };
        for i in 0..2 {
            let (axis, sign) = paper.axes[i];
            let shift = if region.turn == 0.0 || axis == 2 {
                region.center[axis]
            } else {
                0.0
            };
            let ends = [shift - paper.half[i], shift + paper.half[i]];
            let mut k = (ends[0] / step).ceil();
            while k * step <= ends[1] {
                let along = ((k * step - shift) * sign + paper.half[i]) / paper.scale;
                let (a, b, at) = if i == 0 {
                    (
                        [along, 0.0],
                        [along, self.height as f64],
                        [along, self.height as f64],
                    )
                } else {
                    let y = self.height as f64 - along;
                    ([0.0, y], [self.width as f64, y], [0.0, y])
                };
                self.line(a, b, [70, 90, 130], 0.28, 1);
                self.text(at, &format!("{:.digits$}", k * step), [20, 30, 60], PAPER);
                k += 1.0;
            }
        }
        step
    }

    fn marks(&mut self, region: &Region, paper: &Paper, marks: &[Mark]) {
        let place = |p: V3| paper.place(region.local(p));
        for m in marks {
            for shape in std::iter::once(m.shape).chain(m.parts) {
                for (a, b) in edges(shape) {
                    self.line(place(a), place(b), m.color.map(|c| c / 2), 0.9, 4);
                    self.line(place(a), place(b), m.color, 1.0, 2);
                }
            }
        }
        // Numbers last, so that no line covers them.
        for m in marks {
            let at = place(in_region(region, m.shape));
            self.text(at, &m.label, [0; 3], m.color.map(|c| c / 2 + 127));
        }
    }
}

/// The middle of the part of a run that is in the region.
fn in_region(region: &Region, shape: &Shape) -> V3 {
    let (a, b) = shape.ends();
    let at = |k: usize| add(a, mul(sub(b, a), k as f64 / 200.0));
    let inside: Vec<usize> = (0..=200).filter(|k| region.contains(at(*k))).collect();
    inside.get(inside.len() / 2).map_or(at(100), |k| at(*k))
}

/// Edges of a body for its outline.
pub fn edges(shape: &Shape) -> Vec<(V3, V3)> {
    let mut out = vec![];
    let mut rings: Vec<Vec<V3>> = vec![];
    match shape {
        Shape::Cylinder { start, end, radius } => {
            let (x, y) = crate::geom::across(unit(sub(*end, *start)));
            for c in [start, end] {
                let at = |k: usize| {
                    let (s, co) = (k as f64 * std::f64::consts::TAU / 16.0).sin_cos();
                    add(*c, add(mul(x, radius * co), mul(y, radius * s)))
                };
                rings.push((0..16).map(at).collect());
            }
        }
        Shape::Box {
            start,
            end,
            width,
            height,
            up,
        } => {
            let axis = unit(sub(*end, *start));
            let side = unit(crate::geom::cross(*up, axis));
            let up = crate::geom::cross(axis, side);
            for c in [start, end] {
                let at = |(a, b): (f64, f64)| {
                    add(
                        *c,
                        add(mul(side, a * width / 2.0), mul(up, b * height / 2.0)),
                    )
                };
                rings.push(
                    [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)]
                        .map(at)
                        .to_vec(),
                );
            }
        }
        Shape::Slab(s) => {
            for z in [s.top - s.thickness, s.top] {
                rings.push(s.outline.iter().map(|p| [p[0], p[1], z]).collect());
            }
        }
        shape => rings = Curved::new(shape).map_or(vec![], |c| c.rings()),
    }
    let last = rings.len().saturating_sub(1);
    for (k, r) in rings.iter().enumerate() {
        if k == 0 || k == last {
            let next = r.iter().cycle().skip(1);
            out.extend(r.iter().zip(next).map(|(a, b)| (*a, *b)));
        }
        if let Some(next) = rings.get(k + 1).filter(|n| n.len() == r.len()) {
            let each = (r.len() / 4).max(1);
            let pairs = r.iter().zip(next).step_by(each);
            out.extend(pairs.map(|(a, b)| (*a, *b)));
        }
    }
    out
}

/// Columns of 7 pixels, the lowest bit on top.
fn glyph(c: char) -> [u8; 5] {
    match c {
        '0' => [0x3E, 0x51, 0x49, 0x45, 0x3E],
        '1' => [0x00, 0x42, 0x7F, 0x40, 0x00],
        '2' => [0x72, 0x49, 0x49, 0x49, 0x46],
        '3' => [0x21, 0x41, 0x49, 0x4D, 0x33],
        '4' => [0x18, 0x14, 0x12, 0x7F, 0x10],
        '5' => [0x27, 0x45, 0x45, 0x45, 0x39],
        '6' => [0x3C, 0x4A, 0x49, 0x49, 0x31],
        '7' => [0x41, 0x21, 0x11, 0x09, 0x07],
        '8' => [0x36, 0x49, 0x49, 0x49, 0x36],
        '9' => [0x46, 0x49, 0x49, 0x29, 0x1E],
        'A' => [0x7E, 0x11, 0x11, 0x11, 0x7E],
        'B' => [0x7F, 0x49, 0x49, 0x49, 0x36],
        'C' => [0x3E, 0x41, 0x41, 0x41, 0x22],
        'D' => [0x7F, 0x41, 0x41, 0x22, 0x1C],
        'E' => [0x7F, 0x49, 0x49, 0x49, 0x41],
        'F' => [0x7F, 0x09, 0x09, 0x09, 0x01],
        'G' => [0x3E, 0x41, 0x49, 0x49, 0x7A],
        'H' => [0x7F, 0x08, 0x08, 0x08, 0x7F],
        'J' => [0x20, 0x40, 0x41, 0x3F, 0x01],
        'K' => [0x7F, 0x08, 0x14, 0x22, 0x41],
        'L' => [0x7F, 0x40, 0x40, 0x40, 0x40],
        'M' => [0x7F, 0x02, 0x0C, 0x02, 0x7F],
        'N' => [0x7F, 0x04, 0x08, 0x10, 0x7F],
        'P' => [0x7F, 0x09, 0x09, 0x09, 0x06],
        'R' => [0x7F, 0x09, 0x19, 0x29, 0x46],
        'S' => [0x46, 0x49, 0x49, 0x49, 0x31],
        'T' => [0x01, 0x01, 0x7F, 0x01, 0x01],
        'U' => [0x3F, 0x40, 0x40, 0x40, 0x3F],
        '-' => [0x08; 5],
        '.' => [0x00, 0x00, 0x60, 0x60, 0x00],
        _ => [0; 5],
    }
}

/// What the points in a box say about where surfaces are.
#[derive(Clone, Debug)]
pub struct Extent {
    pub points: u64,
    /// Where nearly all points are, along the edges of the box from its center.
    pub from: V3,
    pub to: V3,
    /// Faces square to each of the three directions, and the share of the
    /// points on each. The clearest ones first.
    pub faces: [Vec<(f64, f64)>; 3],
    pub color: [u8; 3],
}

/// Where the points in a box begin and end, and the flat faces between. Points
/// on one of the `known` elements do not count.
pub fn extent(
    work: &WorkFolder,
    manifest: &Manifest,
    region: &Region,
    known: &[Element],
) -> Result<Extent> {
    let surfaces = Surfaces::of(known);
    let near: std::collections::HashMap<_, _> = tiles_in(manifest, region)?
        .iter()
        .map(|t| (t.key, surfaces.types(t.key, DEFAULT_TOLERANCE_M)))
        .collect();
    /// Steps of 2 mm in boxes up to 8 m, and larger ones in others.
    const BINS: usize = 4000;
    let step = region.half.map(|h| (2.0 * h / BINS as f64).max(0.002));
    struct Counts {
        bins: [Vec<u32>; 3],
        rgb: Vec<[u8; 3]>,
        points: u64,
    }
    let c = over_points(
        work,
        manifest,
        region,
        || Counts {
            bins: [0; 3].map(|_| vec![0; BINS + 1]),
            rgb: vec![],
            points: 0,
        },
        |c, tile, p, r| {
            let on = near.get(&tile.key);
            if on.is_some_and(|f| f(r.pos.map(|v| f64::from(v) / UNITS_PER_M)) != 0) {
                return;
            }
            let q = region.local(p);
            for i in 0..3 {
                let k = ((q[i] + region.half[i]) / step[i]) as usize;
                c.bins[i][k.min(BINS)] += 1;
            }
            c.points += 1;
            if c.rgb.len() < 20_000 {
                c.rgb.push(r.rgb);
            }
        },
        |mut a, b| {
            for (a, b) in a.bins.iter_mut().zip(&b.bins) {
                a.iter_mut().zip(b).for_each(|(a, b)| *a += b);
            }
            a.rgb.extend(b.rgb);
            a.points += b.points;
            a
        },
    )?;
    let place = |i: usize, k: f64| k * step[i] - region.half[i];
    let end = |i: usize, share: f64| {
        let mut left = share * c.points as f64;
        let at = c.bins[i].iter().position(|n| {
            left -= f64::from(*n);
            left <= 0.0
        });
        at.unwrap_or(BINS) as f64
    };
    Ok(Extent {
        points: c.points,
        from: [0, 1, 2].map(|i| place(i, end(i, 0.005))),
        to: [0, 1, 2].map(|i| place(i, end(i, 0.995) + 1.0)),
        faces: [0, 1, 2].map(|i| {
            let all = c.points.max(1) as f64;
            let mut faces: Vec<(f64, f64)> = piles(&c.bins[i])
                .into_iter()
                .map(|(k, n)| (place(i, k + 0.5), n / all))
                .filter(|f| f.1 >= 0.04)
                .collect();
            faces.sort_by(|a, b| b.1.total_cmp(&a.1));
            faces.truncate(6);
            faces
        }),
        color: crate::bars::typical(c.rgb.iter().copied()),
    })
}

/// Points close together that are on no element.
#[derive(Clone, Copy, Debug)]
pub struct Loose {
    /// Lowest and highest corner of the box around them, along the edges of
    /// the region from its center.
    pub from: V3,
    pub to: V3,
    pub points: u64,
    /// Share of the box around it that is filled.
    pub full: f64,
}

/// What none of the elements explains, the largest first. People, furniture
/// and noise are among it.
pub fn loose_things(
    work: &WorkFolder,
    manifest: &Manifest,
    region: &Region,
    known: &[Element],
) -> Result<Vec<Loose>> {
    const CELL: f64 = 0.06;
    /// Points right next to an element are its own noise or its insulation.
    const NEAR: f64 = 0.045;
    const LEAST: u32 = 6;
    type Cells = std::collections::HashMap<[i32; 3], u32>;
    let surfaces = Surfaces::of(known);
    let near: std::collections::HashMap<_, _> = tiles_in(manifest, region)?
        .iter()
        .map(|t| (t.key, surfaces.types(t.key, NEAR)))
        .collect();
    let mut cells: Cells = over_points(
        work,
        manifest,
        region,
        Cells::new,
        |c, tile, p, r| {
            let on = near.get(&tile.key);
            if on.is_none_or(|f| f(r.pos.map(|v| f64::from(v) / UNITS_PER_M)) == 0) {
                let q = region.local(p).map(|v| (v / CELL).floor() as i32);
                *c.entry(q).or_default() += 1;
            }
        },
        |mut a, b| {
            for (k, n) in b {
                *a.entry(k).or_default() += n;
            }
            a
        },
    )?;
    cells.retain(|_, n| *n >= LEAST);
    let mut keys: Vec<[i32; 3]> = cells.keys().copied().collect();
    keys.sort_unstable();
    let mut out = vec![];
    for first in keys {
        let Some(n) = cells.remove(&first) else {
            continue;
        };
        let (mut lo, mut hi, mut points, mut count) = (first, first, u64::from(n), 1usize);
        let mut open = vec![first];
        while let Some(c) = open.pop() {
            for k in 0..27 {
                let to = [c[0] + k % 3 - 1, c[1] + k / 3 % 3 - 1, c[2] + k / 9 - 1];
                if let Some(n) = cells.remove(&to) {
                    points += u64::from(n);
                    count += 1;
                    for i in 0..3 {
                        lo[i] = lo[i].min(to[i]);
                        hi[i] = hi[i].max(to[i]);
                    }
                    open.push(to);
                }
            }
        }
        let size = [0, 1, 2].map(|i| f64::from(hi[i] - lo[i] + 1) * CELL);
        let long = size.into_iter().fold(0.0, f64::max);
        if points < 200 || long < 0.17 {
            continue;
        }
        let all: f64 = size.iter().map(|s| s / CELL).product();
        out.push(Loose {
            from: lo.map(|v| f64::from(v) * CELL),
            to: hi.map(|v| f64::from(v + 1) * CELL),
            points,
            full: count as f64 / all,
        });
    }
    out.sort_by_key(|l| std::cmp::Reverse(l.points));
    Ok(out)
}

/// Places where many more values are than around them, and how many.
fn piles(bins: &[u32]) -> Vec<(f64, f64)> {
    const NEAR: usize = 3;
    const FAR: usize = 15;
    let sum = |a: usize, b: usize| {
        let part = &bins[a..=b.min(bins.len() - 1)];
        part.iter().map(|n| f64::from(*n)).sum::<f64>()
    };
    let mut out: Vec<(f64, f64)> = vec![];
    for k in 0..bins.len() {
        let [a, b] = [k.saturating_sub(NEAR), k + NEAR];
        let peak = (a..=b).all(|j| bins.get(j).is_none_or(|n| *n <= bins[k]));
        if !peak || bins[k] == 0 {
            continue;
        }
        let near = sum(a, b);
        let around = sum(k.saturating_sub(FAR), k + FAR) - near;
        // As much on 7 steps as on the 24 around them.
        if near < around || out.last().is_some_and(|(l, _)| k as f64 - l <= NEAR as f64) {
            continue;
        }
        out.push((k as f64, near));
    }
    out
}

/// One long thing, measured on all points.
#[derive(Clone, Debug)]
pub struct Along {
    pub start: V3,
    pub end: V3,
    /// Across: level, and up. For a round one, its diameter twice.
    pub size: [f64; 2],
    pub is_round: bool,
    /// Typical distance of the points from that section.
    pub rms: f64,
    pub points: u64,
    /// Degrees of the circle that are seen.
    pub arc_deg: f64,
    /// Sides with points: left, right, bottom and top.
    pub sides: [bool; 4],
    pub color: [u8; 3],
    pub(crate) bar: Bar,
}

/// Measures the one long thing along a line that is roughly known, at most
/// `wide` meters across and up. `round` if that is known. A `snug` box ends
/// where the points end, not where most of them are. `None` if there is
/// nothing.
pub fn along(
    work: &WorkFolder,
    manifest: &Manifest,
    line: [V3; 2],
    wide: [f64; 2],
    round: Option<bool>,
    snug: bool,
    options: &IngestOptions,
) -> Result<Option<Along>> {
    let long = length(sub(line[1], line[0]));
    let usable = |v: f64, least: f64, most: f64| (least..=most).contains(&v);
    if !usable(long, 0.05, 300.0) || !wide.iter().all(|w| usable(*w, 0.005, 5.0)) {
        return Err(Error::Input(
            "the line must be 5 cm to 300 m long, and the width 5 mm to 5 m".into(),
        ));
    }
    let strand = Strand {
        start: line[0],
        end: line[1],
        size: wide,
        covered: 1.0,
        clutter: 0.0,
        points: 0,
    };
    let mut probes = [Sampled::new(strand)];
    let threads = options.thread_pool()?;
    measure(
        work,
        manifest,
        &mut probes,
        None,
        &threads,
        &Progress::default(),
    )?;
    let [probe] = probes;
    let probe = probe.settled();
    // Thin ones are told from boxes already.
    let large = |b: &Bar| b.radius.is_none() && b.thick() > 0.09 && round != Some(false);
    let bar = probe.bar_as(round).map(|b| {
        let circle = if large(&b) { probe.large_round() } else { None };
        circle
            .filter(|c| round == Some(true) || c.rms < b.rms)
            .unwrap_or(b)
    });
    let bar = bar.map(|b| if snug { b.snug() } else { b });
    Ok(bar.map(|mut b| {
        if crate::fit::is_backward(b.start, b.end) {
            std::mem::swap(&mut b.start, &mut b.end);
            b.sides.swap(0, 1);
        }
        Along {
            start: b.start,
            end: b.end,
            size: b.size,
            is_round: b.radius.is_some(),
            rms: b.rms,
            points: b.points,
            arc_deg: b.arc_deg,
            sides: b.sides,
            color: b.rgb,
            bar: b,
        }
    }))
}

/// Share of a body's length that has points on its surface.
pub(crate) fn seen_share(work: &WorkFolder, manifest: &Manifest, shape: &Shape) -> Result<f64> {
    const PARTS: usize = 8;
    let Some(c) = Curved::new(shape) else {
        return Ok(0.0);
    };
    let (a, b) = shape.ends();
    let more = shape.reach() + 0.05;
    let lo = [0, 1, 2].map(|i| a[i].min(b[i]) - more);
    let hi = [0, 1, 2].map(|i| a[i].max(b[i]) + more);
    let region = Region {
        center: mul(add(lo, hi), 0.5),
        half: mul(sub(hi, lo), 0.5),
        turn: 0.0,
    };
    let run = sub(b, a);
    let n = over_points(
        work,
        manifest,
        &region,
        || [0u32; PARTS],
        |n, _, p, _| {
            if c.distance(p) < 0.015 {
                let t = dot(sub(p, a), run) / dot(run, run);
                if (0.0..1.0).contains(&t) {
                    n[(t * PARTS as f64) as usize] += 1;
                }
            }
        },
        |a, b| std::array::from_fn(|i| a[i] + b[i]),
    )?;
    Ok(n.iter().filter(|n| **n >= 15).count() as f64 / PARTS as f64)
}

/// Opens a work folder for looking only. Several can look at the same time.
pub fn open_to_look(work: &Path) -> Result<(WorkFolder, Manifest)> {
    let work = WorkFolder::reading(work)?;
    let manifest = work.load_complete()?;
    Ok((work, manifest))
}
