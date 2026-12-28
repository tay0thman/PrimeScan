//! Painted lines on a floor: narrow stripes that are lighter, or of another
//! color, than the floor on both sides. The edge of a shadow or of a stain is
//! only different on one side.

use crate::error::Result;
use crate::ground::Ground;
use crate::manifest::{Manifest, WorkFolder};
use crate::merge::for_each_tile;
use crate::progress::Progress;
use crate::tile::{PointRecord, TileKey, TileReader, TILE_SIZE_M, UNITS_PER_M};
use rayon::prelude::*;
use std::collections::{BTreeMap, HashMap};
use std::sync::Mutex;

/// Edge of a cell of the map, and cells along a tile.
const CELL: f64 = 0.025;
const SIDE: usize = 160;
/// How far a point may be from the floor.
const THIN: f64 = 0.04;
/// Light, reflection, yellow and blue.
const CHANNELS: usize = 4;
/// Directions that are tried, over half a turn.
const TURNS: usize = 16;

/// The floor of a level seen from above.
pub(crate) struct Map {
    /// Place of the first cell, and number of cells.
    from: [f64; 2],
    n: [usize; 2],
    /// By rows along y. 0 where nothing was seen.
    seen: Vec<u8>,
    tone: Vec<[u8; CHANNELS]>,
}

/// Sums of the points in a cell, and their number.
type Sums = Vec<[u32; CHANNELS + 1]>;

/// Reads the points on the floor from the full tiles.
pub(crate) fn map(
    work: &WorkFolder,
    manifest: &Manifest,
    ground: &Ground,
    threads: &rayon::ThreadPool,
    progress: &Progress,
) -> Result<Option<Map>> {
    let mut tiles: Vec<(TileKey, Vec<f32>)> = vec![];
    let mut heights: HashMap<[i32; 2], Option<Vec<f32>>> = HashMap::new();
    for t in &manifest.tiles {
        let of = heights
            .entry([t.key.x, t.key.y])
            .or_insert_with(|| ground.under_tile(t.key));
        let Some(z) = of else {
            continue;
        };
        let low = t.key.corner()[2];
        let reach = THIN as f32;
        let own: Vec<f32> = z.iter().map(|z| z - low as f32).collect();
        if own
            .iter()
            .any(|z| *z > -reach && *z < TILE_SIZE_M as f32 + reach)
        {
            tiles.push((t.key, own));
        }
    }
    if tiles.is_empty() {
        return Ok(None);
    }
    let sheets: Mutex<BTreeMap<[i32; 2], Sums>> = Mutex::default();
    threads.install(|| {
        for_each_tile(tiles, progress, |(key, z)| {
            progress.working_at(*key);
            let mut own: Sums = vec![[0; CHANNELS + 1]; SIDE * SIDE];
            let mut reader = TileReader::open(&work.tile_path(*key))?;
            let across = (z.len() as f64).sqrt() as usize;
            let wide = TILE_SIZE_M / across as f64;
            while let Some(chunk) = reader.next_chunk()? {
                for raw in chunk {
                    let r = PointRecord::from_bytes(raw);
                    let p = r.pos.map(|v| f64::from(v) / UNITS_PER_M);
                    let c = [0, 1].map(|i| ((p[i] / wide) as usize).min(across - 1));
                    let floor = f64::from(z[c[0] * across + c[1]]);
                    let off = (p[2] - floor).abs();
                    if off.is_nan() || off > THIN {
                        continue;
                    }
                    let c = [0, 1].map(|i| ((p[i] / CELL) as usize).min(SIDE - 1));
                    let sum = &mut own[c[0] * SIDE + c[1]];
                    let [red, green, blue] = r.rgb.map(i32::from);
                    let warm = (red + green) / 2 - blue;
                    let tone = [
                        (red * 3 + green * 6 + blue) / 10,
                        i32::from(r.intensity),
                        warm.clamp(0, 255),
                        (blue - red).clamp(0, 255),
                    ];
                    for (s, t) in sum.iter_mut().zip(tone) {
                        *s += t as u32;
                    }
                    sum[CHANNELS] += 1;
                }
            }
            let mut all = sheets.lock().unwrap_or_else(|e| e.into_inner());
            match all.get_mut(&[key.x, key.y]) {
                // The floor may lie right between two tiles.
                Some(sheet) => {
                    for (a, b) in sheet.iter_mut().flatten().zip(own.iter().flatten()) {
                        *a += b;
                    }
                }
                None => {
                    all.insert([key.x, key.y], own);
                }
            }
            Ok(())
        })
    })?;
    let sheets = sheets.into_inner().unwrap_or_else(|e| e.into_inner());
    Ok(Map::new(sheets))
}

impl Map {
    fn new(sheets: BTreeMap<[i32; 2], Sums>) -> Option<Self> {
        let ends = |i: usize| {
            let all = || sheets.keys().map(|k| k[i]);
            Some([all().min()?, all().max()? + 1])
        };
        let (x, y) = (ends(0)?, ends(1)?);
        let n = [x, y].map(|e| (e[1] - e[0]) as usize * SIDE);
        let mut seen = vec![0u8; n[0] * n[1]];
        let mut tone = vec![[0u8; CHANNELS]; n[0] * n[1]];
        for (k, sheet) in sheets {
            let at = [(k[0] - x[0]) as usize * SIDE, (k[1] - y[0]) as usize * SIDE];
            for (i, sum) in sheet.iter().enumerate().filter(|(_, s)| s[CHANNELS] > 0) {
                let c = (at[0] + i / SIDE) * n[1] + at[1] + i % SIDE;
                seen[c] = 1;
                tone[c] = [0, 1, 2, 3].map(|k| (sum[k] / sum[CHANNELS]) as u8);
            }
        }
        let mut map = Self {
            from: [f64::from(x[0]) * TILE_SIZE_M, f64::from(y[0]) * TILE_SIZE_M],
            n,
            seen,
            tone,
        };
        map.smooth();
        Some(map)
    }

    /// The mean of each cell and those around it. Fills small holes.
    fn smooth(&mut self) {
        let [nx, ny] = self.n;
        let of = |c: usize| {
            let (x, y) = (c / ny, c % ny);
            let (mut sum, mut n) = ([0u32; CHANNELS], 0);
            for i in x.saturating_sub(1)..(x + 2).min(nx) {
                for j in y.saturating_sub(1)..(y + 2).min(ny) {
                    let d = i * ny + j;
                    if self.seen[d] > 0 {
                        n += 1;
                        for (s, t) in sum.iter_mut().zip(self.tone[d]) {
                            *s += u32::from(t);
                        }
                    }
                }
            }
            if n < 2 {
                return (0u8, [0u8; CHANNELS]);
            }
            (1, sum.map(|s| (s / n) as u8))
        };
        let (seen, tone) = (0..nx * ny).into_par_iter().map(of).unzip();
        (self.seen, self.tone) = (seen, tone);
    }

    fn at(&self, x: f64, y: f64) -> Option<&[u8; CHANNELS]> {
        let (i, j) = (x as usize, y as usize);
        let inside = x >= 0.0 && y >= 0.0 && i < self.n[0] && j < self.n[1];
        let c = i * self.n[1] + j;
        (inside && self.seen[c] > 0).then(|| &self.tone[c])
    }

    /// How much every channel of a cell stands out from the floor half a
    /// meter around it.
    fn noise(&self) -> [f64; CHANNELS] {
        let few = (0..self.seen.len())
            .step_by(97)
            .filter(|c| self.seen[*c] > 0);
        let ny = self.n[1];
        let mut off: [Vec<u8>; CHANNELS] = Default::default();
        for c in few {
            let (x, y) = ((c / ny) as f64, (c % ny) as f64);
            let Some(other) = self.at(x + 4.0, y + 4.0) else {
                continue;
            };
            for k in 0..CHANNELS {
                off[k].push(self.tone[c][k].abs_diff(other[k]));
            }
        }
        off.map(|mut v| {
            v.sort_unstable();
            v.get(v.len() / 2).map_or(0.0, |v| f64::from(*v))
        })
    }

    /// How much a line stands out from the floor on both sides, by channel.
    pub fn contrast(&self, s: &Stripe) -> [f64; CHANNELS] {
        const STEP: f64 = 0.05;
        const BESIDE: f64 = 0.15;
        let x = s.axis();
        let mean = |side: f64| {
            let (mut sum, mut n) = ([0.0; CHANNELS], 0.0f64);
            for k in 0..(s.long() / STEP) as usize {
                let t = k as f64 * STEP;
                let p = [x[0] * t - x[1] * side, x[1] * t + x[0] * side];
                let c = [0, 1].map(|i| (s.a[i] + p[i] - self.from[i]) / CELL);
                if let Some(tone) = self.at(c[0], c[1]) {
                    n += 1.0;
                    for (s, t) in sum.iter_mut().zip(tone) {
                        *s += f64::from(*t);
                    }
                }
            }
            sum.map(|s| s / n.max(1.0))
        };
        let (own, a, b) = (mean(0.0), mean(BESIDE), mean(-BESIDE));
        std::array::from_fn(|k| own[k] - (a[k] + b[k]) / 2.0)
    }

    /// Share of a line where nothing was seen.
    pub fn hidden(&self, a: [f64; 2], b: [f64; 2]) -> f64 {
        const STEPS: usize = 60;
        let none = (0..STEPS).filter(|i| {
            let t = (*i as f64 + 0.5) / STEPS as f64;
            let p = [0, 1].map(|k| (a[k] + (b[k] - a[k]) * t - self.from[k]) / CELL);
            self.at(p[0], p[1]).is_none()
        });
        none.count() as f64 / STEPS as f64
    }

    /// Whether there is a blue sign about a meter wide between two lines,
    /// near an end of a space. `outline` goes along one line and back along
    /// the other. Shadows and cars are blue, too, but not only there.
    pub fn has_blue_sign(&self, outline: &[[f64; 2]; 4]) -> bool {
        const MORE: f64 = 45.0;
        const STEP: f64 = 0.05;
        /// Half the size of a sign, and of the bare floor around it.
        const SIGN: f64 = 0.45;
        const AROUND: [f64; 2] = [0.75, 0.95];
        let [a, b, c, d] = *outline;
        let mid = |p: [f64; 2], q: [f64; 2]| [p[0].midpoint(q[0]), p[1].midpoint(q[1])];
        let (from, to) = (mid(a, d), mid(b, c));
        let long = (to[0] - from[0]).hypot(to[1] - from[1]).max(1e-9);
        let x = [(to[0] - from[0]) / long, (to[1] - from[1]) / long];
        let blue = |along: f64, side: f64| {
            let p = [
                from[0] + x[0] * along - x[1] * side,
                from[1] + x[1] * along + x[0] * side,
            ];
            let c = [0, 1].map(|i| (p[i] - self.from[i]) / CELL);
            self.at(c[0], c[1]).map(|t| f64::from(t[3]))
        };
        // Mean of a square ring around a place.
        let mean = |along: f64, side: f64, inner: f64, outer: f64| {
            let n = (outer / STEP).round() as i32;
            let (mut sum, mut seen) = (0.0, 0.0f64);
            for i in -n..=n {
                for j in -n..=n {
                    let (u, v) = (f64::from(i) * STEP, f64::from(j) * STEP);
                    if u.abs().max(v.abs()) < inner {
                        continue;
                    }
                    if let Some(b) = blue(along + u, side + v) {
                        sum += b;
                        seen += 1.0;
                    }
                }
            }
            (sum / seen.max(1.0), seen)
        };
        let ends = (6..=22).map(|k| f64::from(k) * 0.1);
        let ends = ends.flat_map(|t| [t, long - t]);
        let mut best = 0.0f64;
        for (along, side) in ends.flat_map(|t| [-0.2, 0.0, 0.2].map(|s| (t, s))) {
            let (sign, seen) = mean(along, side, 0.0, SIGN);
            let (floor, around) = mean(along, side, AROUND[0], AROUND[1]);
            if seen > 200.0 && around > 100.0 {
                best = best.max(sign - floor);
            }
        }
        best > MORE
    }
}

/// A painted line, by the middle of its ends.
#[derive(Clone, Debug)]
pub(crate) struct Stripe {
    pub a: [f64; 2],
    pub b: [f64; 2],
    pub wide: f64,
    /// Share of its length with paint.
    pub full: f64,
    cells: Vec<[f32; 2]>,
}

impl Stripe {
    pub fn long(&self) -> f64 {
        (self.b[0] - self.a[0]).hypot(self.b[1] - self.a[1])
    }

    pub fn axis(&self) -> [f64; 2] {
        let long = self.long().max(1e-9);
        [0, 1].map(|i| (self.b[i] - self.a[i]) / long)
    }

    /// Distance along it, and to its left.
    pub fn place(&self, p: [f64; 2]) -> [f64; 2] {
        let (d, x) = ([p[0] - self.a[0], p[1] - self.a[1]], self.axis());
        [d[0] * x[0] + d[1] * x[1], x[0] * d[1] - x[1] * d[0]]
    }

    /// The line through the cells, if they are on one.
    fn through(cells: Vec<[f32; 2]>) -> Option<Self> {
        let n = cells.len() as f64;
        if cells.len() < 12 {
            return None;
        }
        let mean = [0, 1].map(|i| cells.iter().map(|c| f64::from(c[i])).sum::<f64>() / n);
        let of = |i: usize, k: usize| {
            let all = cells
                .iter()
                .map(|c| (f64::from(c[i]) - mean[i]) * (f64::from(c[k]) - mean[k]));
            all.sum::<f64>() / n
        };
        let turn = 0.5 * (2.0 * of(0, 1)).atan2(of(0, 0) - of(1, 1));
        let (s, c) = turn.sin_cos();
        let split = |p: &[f32; 2]| {
            let d = [f64::from(p[0]) - mean[0], f64::from(p[1]) - mean[1]];
            [d[0] * c + d[1] * s, d[1] * c - d[0] * s]
        };
        let mut t: Vec<f64> = cells.iter().map(|p| split(p)[0]).collect();
        t.sort_by(f64::total_cmp);
        let part = |s: f64| t[((n - 1.0) * s).round() as usize];
        let ends = [part(0.004) - CELL / 2.0, part(0.996) + CELL / 2.0];
        let spread = cells.iter().map(|p| split(p)[1].powi(2)).sum::<f64>() / n;
        let long = ends[1] - ends[0];
        let steps = (long / 0.1).ceil().max(1.0) as usize;
        let mut on = vec![false; steps];
        for v in &t {
            let k = ((v - ends[0]) / long * steps as f64).max(0.0) as usize;
            on[k.min(steps - 1)] = true;
        }
        let at = |t: f64| [mean[0] + t * c, mean[1] + t * s];
        Some(Self {
            a: at(ends[0]),
            b: at(ends[1]),
            wide: (12.0 * spread).sqrt(),
            full: on.iter().filter(|v| **v).count() as f64 / steps as f64,
            cells,
        })
    }

    /// The same line from its other end.
    pub fn turned(&self) -> Self {
        Self {
            a: self.b,
            b: self.a,
            ..self.clone()
        }
    }

    /// A line that was not seen.
    pub fn hidden(a: [f64; 2], b: [f64; 2]) -> Self {
        Self {
            a,
            b,
            wide: 0.1,
            full: 0.0,
            cells: vec![],
        }
    }

    /// The part of it between two places along it.
    pub fn cut(&self, from: f64, to: f64) -> Self {
        let x = self.axis();
        let at = |t: f64| [self.a[0] + x[0] * t, self.a[1] + x[1] * t];
        Self {
            a: at(from),
            b: at(to),
            cells: vec![],
            ..self.clone()
        }
    }
}

/// Lines of all directions on the map, longer than `least`.
pub(crate) fn stripes(map: &Map, least: f64) -> Vec<Stripe> {
    let noise = map.noise();
    // Reflection differs more from place to place than color.
    let limits = [0, 1, 2, 3].map(|k| (1.6 * noise[k] + 4.0).max([9.0, 9.0, 11.0, 11.0][k]));
    let ny = map.n[1];
    // The direction of the line that each cell is on, from 1.
    let of: Vec<u8> = (0..map.seen.len())
        .into_par_iter()
        .map(|c| direction(map, (c / ny) as f64, (c % ny) as f64, &limits))
        .collect();
    let mut left = of;
    let apart = |a: u8, b: u8| {
        let d = (i32::from(a) - i32::from(b)).rem_euclid(TURNS as i32);
        d.min(TURNS as i32 - d)
    };
    let mut found = vec![];
    for first in 0..left.len() {
        if left[first] == 0 {
            continue;
        }
        let mut cells = vec![];
        // Lines that meet stay apart: nothing turns far from where it began.
        let start = left[first];
        let mut open = vec![(first, start)];
        left[first] = 0;
        while let Some((c, turn)) = open.pop() {
            let (x, y) = (c / ny, c % ny);
            cells.push([x, y]);
            for i in x.saturating_sub(2)..(x + 3).min(map.n[0]) {
                for j in y.saturating_sub(2)..(y + 3).min(ny) {
                    let d = i * ny + j;
                    if left[d] > 0 && apart(left[d], turn) <= 1 && apart(left[d], start) <= 2 {
                        open.push((d, left[d]));
                        left[d] = 0;
                    }
                }
            }
        }
        let cells = cells
            .iter()
            .map(|c| [0, 1].map(|i| (map.from[i] + (c[i] as f64 + 0.5) * CELL) as f32));
        let s = Stripe::through(cells.collect());
        found.extend(s.filter(|s| s.long() > 0.3 && s.long() > 2.2 * s.wide));
    }
    let mut found = joined(found);
    found.retain(|s| s.long() > least && s.wide < 0.24 && s.full > 0.3);
    found
}

/// The direction in which a cell and those before and after it stand out from
/// both sides, or 0.
fn direction(map: &Map, x: f64, y: f64, limits: &[f64; CHANNELS]) -> u8 {
    /// Cells from the middle of a line to the floor beside it.
    const BESIDE: f64 = 5.5;
    const ALONG: [f64; 7] = [-7.0, -4.5, -2.0, 0.0, 2.0, 4.5, 7.0];
    let Some(own) = map.at(x, y) else {
        return 0;
    };
    let mut best = (1.0, 0);
    for k in 0..TURNS {
        let (s, c) = (k as f64 / TURNS as f64 * std::f64::consts::PI).sin_cos();
        // A first look, as most cells are on no line.
        let look = |side: f64| map.at(x - s * side + 0.5, y + c * side + 0.5);
        let first = [look(-BESIDE), look(BESIDE)];
        let may = |k: usize| {
            let higher = |o: &Option<&[u8; CHANNELS]>| {
                o.is_none_or(|o| f64::from(own[k]) - f64::from(o[k]) > 0.4 * limits[k])
            };
            first.iter().all(higher)
        };
        if !(0..CHANNELS).any(may) {
            continue;
        }
        let mean = |side: f64| {
            let (mut sum, mut n) = ([0.0; CHANNELS], 0.0);
            for a in ALONG {
                let p = [x + c * a - s * side + 0.5, y + s * a + c * side + 0.5];
                if let Some(t) = map.at(p[0], p[1]) {
                    n += 1.0;
                    for (s, t) in sum.iter_mut().zip(t) {
                        *s += f64::from(*t);
                    }
                }
            }
            (n >= 4.0).then(|| sum.map(|s| s / n))
        };
        let (Some(line), Some(a), Some(b)) = (mean(0.0), mean(-BESIDE), mean(BESIDE)) else {
            continue;
        };
        for i in 0..CHANNELS {
            let more = (line[i] - a[i].max(b[i])) / limits[i];
            if more > best.0 {
                best = (more, k as u8 + 1);
            }
        }
    }
    best.1
}

/// Pieces of the same line, where paint is worn off or something stood on it.
fn joined(mut list: Vec<Stripe>) -> Vec<Stripe> {
    /// Longest gap.
    const GAP: f64 = 1.3;
    list.sort_by(|a, b| b.long().total_cmp(&a.long()));
    // By squares, to find neighbors.
    let square = |p: [f64; 2]| p.map(|v| (v / 2.0).floor() as i32);
    let mut near: HashMap<[i32; 2], Vec<usize>> = HashMap::new();
    for (i, s) in list.iter().enumerate() {
        for p in [s.a, s.b] {
            near.entry(square(p)).or_default().push(i);
        }
    }
    let mut left: Vec<Option<Stripe>> = list.into_iter().map(Some).collect();
    let mut out = vec![];
    for i in 0..left.len() {
        let Some(mut s) = left[i].take() else {
            continue;
        };
        loop {
            let mut best: Option<(f64, usize)> = None;
            for end in [s.a, s.b] {
                let c = square(end);
                for k in 0..9 {
                    let c = [c[0] + k / 3 - 1, c[1] + k % 3 - 1];
                    for &j in near.get(&c).into_iter().flatten() {
                        let Some(o) = &left[j] else {
                            continue;
                        };
                        let (p, q) = (s.place(o.a), s.place(o.b));
                        let long = s.long();
                        let gap = (p[0].min(q[0]) - long).max(-p[0].max(q[0])).max(0.0);
                        let (x, y) = (s.axis(), o.axis());
                        let turn = (x[0] * y[1] - x[1] * y[0]).abs();
                        // Short pieces say little about their direction.
                        let loose = 0.03 + 0.05 / o.long().min(long);
                        let off = p[1].abs().max(q[1].abs());
                        let fits =
                            gap < GAP.min(1.5 * long) && turn < loose && off < 0.07 + 0.02 * gap;
                        if fits && best.is_none_or(|b| gap < b.0) {
                            best = Some((gap, j));
                        }
                    }
                }
            }
            let Some(o) = best.and_then(|(_, j)| left[j].take()) else {
                break;
            };
            let mut cells = std::mem::take(&mut s.cells);
            cells.extend(o.cells);
            match Stripe::through(cells) {
                Some(more) => s = more,
                None => break,
            }
        }
        s.cells = vec![];
        out.push(s);
    }
    out
}
