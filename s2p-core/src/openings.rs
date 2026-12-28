//! Finds doors and windows as rectangles in which a wall has no surface.
//!
//! The wall is looked at from the side, as a grid. Furniture leaves holes too,
//! but those have something in front of them.

use crate::error::Result;
use crate::faces::{dot2, left};
use crate::fit::Cache;
use crate::items::ItemType;
use crate::storey::{Heights, Storey};
use crate::thin::within;
use crate::tile::{TileKey, TILE_SIZE_M, UNITS_PER_M};
use crate::walls::Wall;

/// Edge of a cell of the grid.
const CELL: f64 = 0.025;
const WIDE: std::ops::Range<f64> = 0.5..60.0;
/// Wider ones need clear edges all around.
const VERY_WIDE: f64 = 9.0;
const CLEAR_EDGE: f64 = 0.85;
const MIN_HIGH: f64 = 0.4;
/// Openings that start lower than this go down to the floor.
const FLOOR: f64 = 0.15;
/// Smallest door.
const DOOR_HIGH: f64 = 1.75;
pub(crate) const WIDE_DOOR: f64 = 2.6;
/// Largest gap between points that is still a wall, in cells.
const FAR: i64 = 5;

/// Distances along the wall and heights above its lower end.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Opening {
    pub from: f64,
    pub to: f64,
    pub sill: f64,
    pub head: f64,
    pub class: ItemType,
    /// Share of its edge that is seen.
    pub edge: f64,
    /// Share of it with a surface between the faces: a door leaf or a blind.
    pub filled: f64,
}

/// A yes or no for each cell, by columns along the wall.
#[derive(Clone)]
struct Grid {
    columns: usize,
    rows: usize,
    on: Vec<bool>,
}

impl Grid {
    fn new(columns: usize, rows: usize) -> Self {
        Self {
            columns,
            rows,
            on: vec![false; columns * rows],
        }
    }

    fn set(&mut self, t: f64, z: f64) {
        let (c, r) = ((t / CELL).floor(), (z / CELL).floor());
        if c >= 0.0 && r >= 0.0 && c < self.columns as f64 && r < self.rows as f64 {
            self.on[c as usize * self.rows + r as usize] = true;
        }
    }

    fn add(&mut self, other: &Grid) {
        for (a, b) in self.on.iter_mut().zip(&other.on) {
            *a |= b;
        }
    }

    /// Leaves what is on in both.
    fn keep(&mut self, other: &Grid) {
        for (a, b) in self.on.iter_mut().zip(&other.on) {
            *a &= b;
        }
    }

    fn remove(&mut self, other: &Grid) {
        for (a, b) in self.on.iter_mut().zip(&other.on) {
            *a &= !b;
        }
    }

    fn at(&self, c: i64, r: i64) -> bool {
        c >= 0
            && r >= 0
            && c < self.columns as i64
            && r < self.rows as i64
            && self.on[c as usize * self.rows + r as usize]
    }

    /// Whether something is seen inside a rectangle, but not around it.
    fn shows_through(&self, c: [i64; 2], r: [i64; 2]) -> bool {
        let share = |c: [i64; 2], r: [i64; 2]| {
            let (mut on, mut all) = (0u32, 0u32);
            for c in c[0]..c[1] {
                for r in r[0]..r[1] {
                    all += 1;
                    on += u32::from(self.at(c, r));
                }
            }
            f64::from(on) / f64::from(all.max(1))
        };
        let sides = [[c[0] - 8, c[0] - 3], [c[1] + 3, c[1] + 8]];
        let around = sides.map(|s| share(s, r));
        share(c, r) > 0.2 && around[0].max(around[1]) < 0.05
    }

    /// Fills small gaps without moving the edges.
    fn closed(&self, reach: i64) -> Self {
        let spread = |g: &Self, to: bool| {
            // One direction after the other is the same as a square.
            let mut out = g.clone();
            for along in [true, false] {
                let from = out.clone();
                for c in 0..g.columns as i64 {
                    for r in 0..g.rows as i64 {
                        let mut near = (-reach..=reach).map(|d| {
                            let (c, r) = if along { (c + d, r) } else { (c, r + d) };
                            // Beyond the edge nothing is known.
                            let inside =
                                c >= 0 && r >= 0 && c < g.columns as i64 && r < g.rows as i64;
                            inside.then(|| from.at(c, r))
                        });
                        out.on[c as usize * g.rows + r as usize] = if to {
                            near.any(|v| v == Some(true))
                        } else {
                            near.all(|v| v != Some(false))
                        };
                    }
                }
            }
            out
        };
        spread(&spread(self, true), false)
    }

    /// Cells that are on, summed up from the corner.
    fn sums(&self) -> Sums {
        let (w, h) = (self.columns + 1, self.rows + 1);
        let mut s = vec![0u32; w * h];
        for c in 1..w {
            for r in 1..h {
                let own = u32::from(self.on[(c - 1) * self.rows + r - 1]);
                s[c * h + r] = own + s[(c - 1) * h + r] + s[c * h + r - 1] - s[(c - 1) * h + r - 1];
            }
        }
        Sums {
            columns: self.columns as i64,
            rows: self.rows as i64,
            s,
        }
    }
}

struct Sums {
    columns: i64,
    rows: i64,
    s: Vec<u32>,
}

impl Sums {
    /// Share of the cells that are on, in columns and rows up to but not
    /// including the ends.
    fn share(&self, c: [i64; 2], r: [i64; 2]) -> f64 {
        let c = c.map(|v| v.clamp(0, self.columns));
        let r = r.map(|v| v.clamp(0, self.rows));
        if c[1] <= c[0] || r[1] <= r[0] {
            return 0.0;
        }
        let at = |c: i64, r: i64| i64::from(self.s[(c * (self.rows + 1) + r) as usize]);
        let n = at(c[1], r[1]) - at(c[0], r[1]) - at(c[1], r[0]) + at(c[0], r[0]);
        n as f64 / ((c[1] - c[0]) * (r[1] - r[0])) as f64
    }
}

/// What the scan shows around the left and the right face.
struct View {
    /// Surface of the wall.
    wall: [Grid; 2],
    /// Something behind the face that is not the other one.
    behind: [Grid; 2],
    /// Something in front of the wall. If only one face is seen, the other one
    /// has what stands behind the wall.
    front: [Grid; 2],
}

impl View {
    /// Splits a wide opening at posts that do not stand in the face of the
    /// wall, such as between two loading doors.
    fn between_posts(&self, f: &Hole, o: &Opening) -> Vec<Opening> {
        /// Thickest post, in columns.
        const POST: usize = 32;
        const LEAST: usize = 60;
        let (from, to) = (f.c[0] as usize, f.c[1] as usize);
        if to - from < 2 * LEAST {
            return vec![*o];
        }
        let grids: Vec<&Grid> = [&self.wall, &self.behind, &self.front]
            .into_iter()
            .flatten()
            .collect();
        // Only what goes from the head to the floor.
        let is_post = |c: usize| {
            let rows = f.r[0]..f.r[1];
            let on = rows
                .clone()
                .filter(|r| grids.iter().any(|g| g.at(c as i64, *r)));
            on.count() as f64 > 0.8 * (rows.end - rows.start) as f64
        };
        let mut posts: Vec<[usize; 2]> = vec![];
        for c in (from..to).filter(|c| is_post(*c)) {
            match posts.last_mut() {
                Some(p) if c - p[1] <= 2 => p[1] = c + 1,
                _ => posts.push([c, c + 1]),
            }
        }
        let mut out = vec![];
        let mut start = from;
        let inside =
            |p: &&[usize; 2]| p[1] - p[0] <= POST && p[0] >= from + LEAST && p[1] + LEAST <= to;
        for p in posts.iter().filter(inside) {
            if p[0] >= start + LEAST {
                out.push([start, p[0]]);
                start = p[1];
            }
        }
        out.push([start, to]);
        let part = |c: [usize; 2]| Opening {
            from: c[0] as f64 * CELL,
            to: c[1] as f64 * CELL,
            ..*o
        };
        out.into_iter().map(part).collect()
    }
}

fn look(cache: &Cache, w: &Wall) -> Result<View> {
    /// Distance from a face to its points. Door frames stand out a little.
    const BEHIND: f64 = 0.014;
    const BEFORE: f64 = 0.03;
    /// Space where something hides the wall.
    const FRONT: f64 = 0.9;
    /// How far into a wall whose other face is not known.
    const DEEP: f64 = 0.4;
    let grid = Grid::new(
        (w.long() / CELL).ceil().max(1.0) as usize,
        ((w.top - w.bottom) / CELL).ceil().max(1.0) as usize,
    );
    let mut view = View {
        wall: [grid.clone(), grid.clone()],
        behind: [grid.clone(), grid.clone()],
        front: [grid.clone(), grid],
    };
    let (axis, side, half) = (w.axis(), left(w.axis()), w.thick / 2.0);
    let around = half + FRONT;
    let key = |v: f64| (v / TILE_SIZE_M).floor() as i32;
    let span = [0, 1].map(|i| {
        let (a, b) = (w.start[i].min(w.end[i]), w.start[i].max(w.end[i]));
        [key(a - around), key(b + around)]
    });
    for x in span[0][0]..=span[0][1] {
        for y in span[1][0]..=span[1][1] {
            // Tiles next to a slanted wall are often far from it.
            let mid = [x, y].map(|k| (f64::from(k) + 0.5) * TILE_SIZE_M);
            let [t, off] = w.place(mid);
            if off.abs() > around + 2.9 || t < -3.0 || t > w.long() + 3.0 {
                continue;
            }
            for z in key(w.bottom)..=key(w.top) {
                let tile = TileKey { x, y, z };
                let Some(records) = cache.get(tile)? else {
                    continue;
                };
                let corner = tile.corner();
                let reach = |i: usize, out: f64| {
                    let (a, b) = (w.start[i], w.end[i]);
                    let end = if out < 0.0 { a.min(b) } else { a.max(b) };
                    end + out - corner[i]
                };
                let lo = [reach(0, -around), reach(1, -around), 0.0];
                let hi = [reach(0, around), reach(1, around), 0.0];
                for r in within(&records, lo, hi) {
                    let p: [f64; 3] =
                        std::array::from_fn(|i| corner[i] + f64::from(r.pos[i]) / UNITS_PER_M);
                    let d = [p[0] - w.start[0], p[1] - w.start[1]];
                    let (t, off, h) = (dot2(d, axis), dot2(d, side), p[2] - w.bottom);
                    if off.abs() > around {
                        continue;
                    }
                    // Beyond the left face, then beyond the right one.
                    let beyond = [off - half, -off - half];
                    for (i, b) in beyond.into_iter().enumerate() {
                        if !w.seen[i] {
                            continue;
                        }
                        if (-BEHIND..BEFORE).contains(&b) {
                            view.wall[i].set(t, h);
                        } else if (BEFORE..FRONT).contains(&b) {
                            view.front[i].set(t, h);
                        } else if b < -BEHIND && b > -DEEP {
                            let other = w.seen[1 - i] && beyond[1 - i] > -BEHIND;
                            if !other {
                                view.behind[i].set(t, h);
                            }
                        } else if b <= -DEEP && b > -DEEP - 0.6 && !w.seen[1 - i] {
                            view.front[1 - i].set(t, h);
                        }
                    }
                }
            }
        }
    }
    Ok(view)
}

/// Finds the openings of a wall.
pub(crate) fn find(cache: &Cache, storey: &Storey, h: Heights, w: &Wall) -> Result<Vec<Opening>> {
    if w.long() < WIDE.start {
        return Ok(vec![]);
    }
    let view = look(cache, w)?;
    let seen: Vec<usize> = (0..2).filter(|i| w.seen[*i]).collect();
    // A door that is closed can be level with one face. Then only the other
    // one shows it. A window is a hole in both.
    let mut found: Vec<Hole> = vec![];
    let mut sides: Vec<Vec<usize>> = vec![seen.clone()];
    if seen.len() == 2 {
        sides.extend(seen.iter().map(|i| vec![*i]));
    }
    for sides in &sides {
        let alone = sides.len() < seen.len();
        let mut wall = view.wall[sides[0]].clone();
        for i in &sides[1..] {
            wall.add(&view.wall[*i]);
        }
        let normal = gaps(&wall);
        // The far end of a wall can have much fewer points.
        let reaches = if normal < FAR {
            vec![normal, FAR]
        } else {
            vec![FAR]
        };
        for reach in reaches {
            let closed = |g: &[Grid; 2]| -> Vec<Grid> {
                sides.iter().map(|i| g[*i].closed(reach)).collect()
            };
            let wall = wall.closed(reach);
            // Unknown only if it is hidden on every side.
            let front = closed(&view.front);
            let mut hidden = front[0].clone();
            for f in &front[1..] {
                hidden.keep(f);
            }
            let front_sums = hidden.sums();
            hidden.remove(&wall);
            let sums = |g: Vec<Grid>| -> Vec<Sums> { g.iter().map(Grid::sums).collect() };
            let seen = Seen {
                wall: wall.sums(),
                hidden: hidden.sums(),
                front: front_sums,
                behind: sums(closed(&view.behind)),
                faces: sums(closed(&view.wall)),
            };
            let other = |o: &Hole| {
                let i = 1 - sides[0];
                view.wall[i].shows_through(o.c, o.r)
            };
            let holes = seen.holes().into_iter().map(|mut o| {
                o.through = alone && other(&o);
                o
            });
            found.extend(holes.filter(|o| {
                // Something flat in front of a wall leaves a hole in one
                // face, too. A door leaf is behind it, a blind has a frame
                // around it, and the back of a niche is no window.
                !alone
                    || if o.sill() == 0.0 {
                        o.filled > 0.5 || (o.clear && o.wide() > WIDE_DOOR)
                    } else {
                        (o.frame > 0.4 || o.through) && o.filled < 0.5
                    }
            }));
        }
    }
    let rows = view.wall[0].rows as i64;
    found.sort_by(|a, b| b.good.total_cmp(&a.good).then((a.c, a.r).cmp(&(b.c, b.r))));
    let mut out: Vec<(Hole, Opening)> = vec![];
    for f in found {
        let overlaps = |o: &(Hole, Opening)| {
            f.c[0] < o.0.c[1] && o.0.c[0] < f.c[1] && f.r[0] < o.0.r[1] && o.0.r[0] < f.r[1]
        };
        if out.iter().any(overlaps) {
            continue;
        }
        let mut o = Opening {
            from: f.c[0] as f64 * CELL,
            to: f.c[1] as f64 * CELL,
            sill: f.sill(),
            head: f.r[1] as f64 * CELL,
            class: if f.sill() > 0.0 {
                ItemType::Window
            } else {
                ItemType::Door
            },
            edge: f.edge,
            filled: f.filled,
        };
        if o.class == ItemType::Door && o.head < DOOR_HIGH {
            continue;
        }
        let passes = o.sill == 0.0 && floor_goes_through(w, &o, storey, h);
        // Glass down to the floor. Wide doors have a leaf, or the floor goes
        // through.
        let glass = (0.02..0.5).contains(&f.inside);
        if o.sill == 0.0 && o.to - o.from > WIDE_DOOR && !passes && glass {
            o.class = ItemType::Window;
        }
        // A closed door is not that wide. The wall can stand back a little.
        if o.sill == 0.0 && o.to - o.from > VERY_WIDE && o.filled >= 0.5 {
            continue;
        }
        // Without an upper end it could be a part nobody saw.
        if f.r[1] >= rows - 4 && !passes {
            continue;
        }
        // Frame, leaf or the floor in it, or the same hole on both sides.
        // Shadows have none of that.
        let wide_door = f.clear && o.sill == 0.0 && o.to - o.from > WIDE_DOOR;
        let shown = f.both || f.through || passes || wide_door;
        if f.frame < 0.25 && f.filled < 0.5 && !shown {
            continue;
        }
        out.push((f, o));
    }
    let out = out.into_iter().flat_map(|(f, o)| {
        if o.class == ItemType::Door {
            view.between_posts(&f, &o)
        } else {
            vec![o]
        }
    });
    let mut out = stacked(out.collect());
    out.retain(|o| !lets_ducts_through(o));
    out.sort_by(|a, b| a.from.total_cmp(&b.from));
    Ok(out)
}

/// Makes one window of panes on top of each other.
fn stacked(mut list: Vec<Opening>) -> Vec<Opening> {
    const BAR: f64 = 0.18;
    const SAME: f64 = 0.08;
    list.sort_by(|a, b| a.sill.total_cmp(&b.sill));
    let mut out: Vec<Opening> = vec![];
    for o in list {
        let below = out.iter_mut().find(|l| {
            let gap = o.sill - l.head;
            l.class == ItemType::Window
                && (l.from - o.from).abs().max((l.to - o.to).abs()) < SAME
                && (0.0..BAR).contains(&gap)
        });
        match below {
            Some(l) => {
                l.head = o.head;
                l.edge = l.edge.min(o.edge);
            }
            None => out.push(o),
        }
    }
    out
}

/// Small holes above doors are for ducts and pipes.
fn lets_ducts_through(o: &Opening) -> bool {
    o.sill > 2.2 && o.head - o.sill < 0.75 && o.to - o.from < 1.7
}

/// A rectangle without wall, in columns and rows of the grid.
#[derive(Clone, Copy, Debug)]
struct Hole {
    c: [i64; 2],
    r: [i64; 2],
    /// Share of the edge that is seen.
    edge: f64,
    /// Share with something behind the face.
    filled: f64,
    /// The same right inside the edges.
    frame: f64,
    /// The same without what is near the edges.
    inside: f64,
    /// Both faces show it.
    both: bool,
    /// Clear edges, and nothing hides it.
    clear: bool,
    /// The other face is seen only through it.
    through: bool,
    /// Larger ones with clear edges come first.
    good: f64,
}

impl Hole {
    fn wide(&self) -> f64 {
        (self.c[1] - self.c[0]) as f64 * CELL
    }

    fn sill(&self) -> f64 {
        let low = self.r[0] as f64 * CELL;
        if low < FLOOR {
            0.0
        } else {
            low
        }
    }
}

/// Whether one face alone has the hole: empty inside, with wall at most of its
/// edges.
fn shows(face: &Sums, c: [i64; 2], r: [i64; 2]) -> bool {
    let edges = [
        face.share([c[0] - 3, c[0]], r),
        face.share([c[1], c[1] + 3], r),
        face.share(c, [r[1], r[1] + 3]),
    ];
    let seen = edges.into_iter().filter(|e| *e > 0.4).count();
    seen >= 2 && face.share([c[0] + 1, c[1] - 1], [r[0] + 1, r[1] - 1]) < 0.15
}

/// A wall with small gaps filled, from one side or both together.
struct Seen {
    wall: Sums,
    /// No wall, but something in front of it.
    hidden: Sums,
    front: Sums,
    /// By side.
    behind: Vec<Sums>,
    faces: Vec<Sums>,
}

impl Seen {
    /// Share of wall where nothing hides it, and the share that is not hidden.
    fn known(&self, c: [i64; 2], r: [i64; 2]) -> [f64; 2] {
        let open = 1.0 - self.hidden.share(c, r);
        [self.wall.share(c, r) / open.max(1e-9), open]
    }

    fn holes(&self) -> Vec<Hole> {
        // The wall below a window can end where the next door starts.
        let ends = [1i64, -1].map(|sign| uprights(&self.wall, sign));
        let mut edges = ends.clone();
        for (e, other) in edges.iter_mut().zip([&ends[1], &ends[0]]) {
            e.extend(other);
            e.sort_unstable();
            e.dedup();
        }
        let mut found = vec![];
        for &a in &edges[0] {
            for &b in &edges[1] {
                if !WIDE.contains(&((b - a) as f64 * CELL)) {
                    continue;
                }
                for r in self.empty_rows([a, b]) {
                    found.extend(self.hole([a, b], r));
                }
            }
        }
        found
    }

    fn hole(&self, c: [i64; 2], r: [i64; 2]) -> Option<Hole> {
        const LEAST: f64 = 0.6;
        /// Rows below the head that show both sides, if furniture hides the
        /// rest.
        const CLEAR: i64 = 16;
        /// Columns before the first bar of a window.
        const MIN_PANE: i64 = 12;
        let high = (r[1] - r[0]) as f64 * CELL;
        if high < MIN_HIGH || c[0] < 1 || c[1] >= self.wall.columns {
            return None;
        }
        let strips = [[c[0] - 3, c[0]], [c[1], c[1] + 3]];
        let to_floor = (r[0] as f64 * CELL) < FLOOR;
        // Share of an edge with wall behind it. What is hidden does not count
        // against it, but something has to be seen.
        let edge = |c: [i64; 2], r: [i64; 2]| {
            let [wall, open] = self.known(c, r);
            if open < 0.3 {
                0.0
            } else {
                wall
            }
        };
        // A frame can stand back a little from the face of the wall.
        let framed = |edge: f64, solid: usize, along: [i64; 2]| {
            let all = solid as f64 > 0.9 * (along[1] - along[0]) as f64;
            if edge > 0.4 && all {
                edge.max(CLEAR_EDGE)
            } else {
                edge
            }
        };
        // Frames and open doors throw small shadows next to it.
        let best = |far: i64, at: &dyn Fn(i64) -> f64| (0..far).map(at).fold(0.0, f64::max);
        let head = if r[1] >= self.wall.rows - 4 {
            1.0
        } else {
            let over = |k: &i64| self.is_solid([*k, *k + 1], [r[1], r[1] + 7]);
            let solid = (c[0]..c[1]).filter(over).count();
            let far = if solid as i64 * 10 > (c[1] - c[0]) * 9 {
                10
            } else {
                5
            };
            framed(best(far, &|k| edge(c, [r[1] + k, r[1] + k + 3])), solid, c)
        };
        let sill = if to_floor {
            1.0
        } else {
            best(4, &|k| edge(c, [r[0] - k - 3, r[0] - k]))
        };
        if head.min(sill) < LEAST {
            return None;
        }
        // The real edge can be a thin line with a shadow behind it.
        let near = MIN_PANE.min((c[1] - c[0]) / 3);
        let line = |k: i64| self.wall.share([k, k + 1], r) > 0.5;
        if (1..near).any(|k| line(c[0] + k) || line(c[1] - 1 - k)) {
            return None;
        }
        // Rows from the head down with nothing around that throws a shadow.
        let near = [c[0] - 4, c[1] + 4];
        let rows = (r[0]..r[1]).rev();
        let clear = rows.take_while(|&k| self.front.share(near, [k, k + 1]) < 0.1);
        let clear = clear.count() as i64;
        let below_head = [r[1] - clear, r[1]];
        let sides = strips.map(|s| {
            let out = if s[0] < c[0] { -1 } else { 1 };
            let moved = |k: i64| s.map(|v| v + k * out);
            let all = best(4, &|k| edge(moved(k), r));
            let top = best(4, &|k| self.wall.share(moved(k), below_head));
            let solid = (r[0]..r[1]).filter(|k| self.is_solid(s, [*k, *k + 1]));
            let all = framed(all, solid.count(), r);
            if clear >= CLEAR && top > 0.75 {
                all.max(LEAST)
            } else if all < LEAST && self.is_shared(s, out, r) {
                CLEAR_EDGE
            } else {
                all
            }
        });
        let worst = sides[0].min(sides[1]).min(head).min(sill);
        let wide = (c[1] - c[0]) as f64 * CELL;
        if worst < if wide > VERY_WIDE { CLEAR_EDGE } else { LEAST } {
            return None;
        }
        if self.hidden.share(c, r) > 0.45 && clear < CLEAR {
            return None;
        }
        let frame = [
            [[c[0], c[0] + 3], r],
            [[c[1] - 3, c[1]], r],
            [c, [r[1] - 3, r[1]]],
        ];
        let behind = |c: [i64; 2], r: [i64; 2]| {
            let shares = self.behind.iter().map(|b| b.share(c, r));
            shares.fold(1.0, f64::min)
        };
        let edge = (sides[0] + sides[1] + head + sill) / 4.0;
        let filled = behind(c, r) / (1.0 - self.hidden.share(c, r)).max(0.3);
        // Furniture can hide the lower end. Then a window is more likely than
        // a door, if there is no leaf.
        let hides = |k: &i64| self.hidden.share(c, [*k, *k + 1]) > 0.5;
        let hidden = (r[0]..r[1])
            .take_while(|k| *k < r[0] + 4 || hides(k))
            .count() as i64;
        let r = if to_floor && filled < 0.5 && hidden > 16 && hidden + 16 < r[1] - r[0] {
            [r[0] + hidden, r[1]]
        } else {
            r
        };
        Some(Hole {
            c,
            r,
            edge,
            filled,
            inside: behind([c[0] + 14, c[1] - 14], [r[0], r[1] - 14]),
            through: false,
            clear: worst >= CLEAR_EDGE && self.hidden.share(c, r) < 0.1,
            both: self.faces.len() == 2 && self.faces.iter().all(|f| shows(f, c, r)),
            frame: frame.iter().map(|f| behind(f[0], f[1])).sum::<f64>() / 3.0,
            good: edge * high * (c[1] - c[0]) as f64 * CELL,
        })
    }

    /// Wall or something right behind its face.
    fn is_solid(&self, c: [i64; 2], r: [i64; 2]) -> bool {
        let parts = self.behind.iter().chain([&self.wall]);
        parts.map(|g| g.share(c, r)).fold(0.0, f64::max) > 0.4
    }

    /// Whether an edge is a jamb in its lower part and above that a bar that a
    /// window has in common with the door next to it.
    fn is_shared(&self, strip: [i64; 2], out: i64, r: [i64; 2]) -> bool {
        const LOW: i64 = 12;
        const NEAR: i64 = 18;
        let edge = if out < 0 { strip[1] } else { strip[0] };
        // For the door the sill is outside, for the window inside.
        let below = |c: i64| {
            self.wall
                .share([c.min(c + 4 * out), c.max(c + 4 * out)], [r[0] - LOW, r[0]])
        };
        let is_window = r[0] > LOW && below(edge) < 0.1 && {
            let c = edge - 4 * out;
            self.wall
                .share([c.min(edge), c.max(edge)], [r[0] - LOW, r[0]])
                > 0.9
        };
        let is_door = r[0] as f64 * CELL < FLOOR && {
            let jamb = (r[0]..r[1]).filter(|k| self.wall.share(strip, [*k, *k + 1]) > 0.5);
            jamb.count() as i64 * 4 > r[1] - r[0]
        };
        if !is_window && !is_door {
            return false;
        }
        let bar = [edge - NEAR, edge + NEAR];
        let is_solid = |k: &i64| {
            let row = [*k, *k + 1];
            self.wall.share(strip, row) > 0.5
                || self.behind.iter().any(|b| b.share(bar, row) > 0.03)
        };
        let solid = (r[0]..r[1]).filter(is_solid).count() as f64;
        solid > 0.9 * (r[1] - r[0]) as f64
    }

    /// Rows without wall between two columns, in runs.
    fn empty_rows(&self, c: [i64; 2]) -> Vec<[i64; 2]> {
        const MOST: f64 = 0.12;
        /// Rows in between that may have something.
        const BREAK: i64 = 1;
        let inner = [c[0] + 1, c[1] - 1];
        let mut out: Vec<[i64; 2]> = vec![];
        for r in 0..self.wall.rows {
            if self.known(inner, [r, r + 1])[0] > MOST {
                continue;
            }
            match out.last_mut() {
                Some(l) if r - l[1] <= BREAK => l[1] = r + 1,
                _ => out.push([r, r + 1]),
            }
        }
        out
    }
}

fn floor_goes_through(w: &Wall, o: &Opening, storey: &Storey, h: Heights) -> bool {
    const PLACES: usize = 10;
    let seen = (0..PLACES).filter(|i| {
        let t = o.from + (o.to - o.from) * (*i as f64 + 0.5) / PLACES as f64;
        let (p, side) = (w.point(t), left(w.axis()));
        [-0.3, 0.0, 0.3].iter().any(|k| {
            let p = [0, 1].map(|i| p[i] + side[i] * k * w.thick);
            storey.has_plate(p, h.floor - 0.15, h.floor + 0.15)
        })
    });
    2 * seen.count() > PLACES
}

/// How many empty cells between points are normal here.
fn gaps(g: &Grid) -> i64 {
    /// Edge of the blocks that are looked at, in cells.
    const BLOCK: usize = 5;
    let (mut full, mut all) = (0usize, 0usize);
    for c in (0..g.columns.saturating_sub(BLOCK)).step_by(BLOCK) {
        for r in (0..g.rows.saturating_sub(BLOCK)).step_by(BLOCK) {
            let cells = (0..BLOCK * BLOCK).filter(|i| {
                let (dc, dr) = (i / BLOCK, i % BLOCK);
                g.on[(c + dc) * g.rows + r + dr]
            });
            let n = cells.count();
            if n >= 3 {
                full += n;
                all += BLOCK * BLOCK;
            }
        }
    }
    match full as f64 / all.max(1) as f64 {
        s if s > 0.9 => 1,
        s if s > 0.6 => 2,
        _ => 3,
    }
}

/// Columns where the wall ends (`sign` 1) or starts again (-1) over some
/// height, at the same place.
fn uprights(wall: &Sums, sign: i64) -> Vec<i64> {
    /// Rows a jamb needs.
    const LEAST: i64 = 10;
    let count = |c: i64| -> i64 {
        let rows = (0..wall.rows).filter(|&r| {
            let before = wall.share([c - 2, c], [r, r + 1]);
            let after = wall.share([c, c + 2], [r, r + 1]);
            let (on, off) = if sign > 0 {
                (before, after)
            } else {
                (after, before)
            };
            on >= 0.5 && off == 0.0
        });
        rows.count() as i64
    };
    let counts: Vec<i64> = (0..=wall.columns).map(count).collect();
    let at = |c: i64| usize::try_from(c).ok().and_then(|i| counts.get(i));
    (0..=wall.columns)
        .filter(|&c| {
            let own = counts[c as usize];
            let near = |d: i64| at(c + d).copied().unwrap_or(0);
            // Next to the edge it can look the same. The one at the hole counts.
            own >= LEAST && (1..=2).all(|d| own > near(-d * sign) && own >= near(d * sign))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A wall of 30 x 5 m, seen from the right, without `holes` in cells.
    fn wall(holes: &[([usize; 2], [usize; 2])]) -> View {
        let empty = Grid::new(1200, 200);
        let mut face = empty.clone();
        for c in 0..1200 {
            for r in 0..200 {
                let is_hole = |h: &([usize; 2], [usize; 2])| {
                    (h.0[0]..h.0[1]).contains(&c) && (h.1[0]..h.1[1]).contains(&r)
                };
                face.on[c * 200 + r] = !holes.iter().any(is_hole);
            }
        }
        View {
            wall: [empty.clone(), face],
            behind: [empty.clone(), empty.clone()],
            front: [empty.clone(), empty],
        }
    }

    fn upright(g: &mut Grid, c: [usize; 2], r: [usize; 2]) {
        for c in c[0]..c[1] {
            g.on[c * 200 + r[0]..c * 200 + r[1]].fill(true);
        }
    }

    /// The largest ones first, without those that overlap.
    fn holes(v: &View) -> Vec<Hole> {
        let hidden = Grid::new(1200, 200);
        let seen = Seen {
            wall: v.wall[1].sums(),
            hidden: hidden.sums(),
            front: hidden.sums(),
            behind: vec![v.behind[1].sums()],
            faces: vec![v.wall[1].sums()],
        };
        let mut found = seen.holes();
        found.sort_by(|a, b| b.good.total_cmp(&a.good));
        let mut out: Vec<Hole> = vec![];
        for h in found {
            if !out.iter().any(|o| h.c[0] < o.c[1] && o.c[0] < h.c[1]) {
                out.push(h);
            }
        }
        out.sort_by_key(|h| h.c[0]);
        out
    }

    #[test]
    fn a_door_ends_a_long_window() {
        // Both reach up to the same lintel, with only a bar in between.
        let mut v = wall(&[([100, 700], [80, 160]), ([700, 820], [0, 160])]);
        for c in (100..=700).step_by(60) {
            upright(&mut v.behind[1], [c.max(103) - 3, c], [80, 160]);
        }
        let found: Vec<_> = holes(&v).iter().map(|h| (h.c, h.sill() > 0.0)).collect();
        assert_eq!(found, [([100, 700], true), ([700, 820], false)]);
    }

    #[test]
    fn posts_behind_the_face_divide_loading_doors() {
        let mut v = wall(&[([100, 620], [0, 130])]);
        let found = holes(&v);
        assert_eq!(found.len(), 1);
        assert_eq!((found[0].c, found[0].clear), ([100, 620], true));
        // A cord hangs down, a post stands on the floor.
        upright(&mut v.front[0], [200, 202], [60, 130]);
        upright(&mut v.front[0], [350, 362], [0, 130]);
        let whole = Opening {
            from: 2.5,
            to: 15.5,
            sill: 0.0,
            head: 3.25,
            class: ItemType::Door,
            edge: 1.0,
            filled: 0.0,
        };
        let parts = v.between_posts(&found[0], &whole);
        let ends: Vec<_> = parts.iter().map(|p| (p.from, p.to)).collect();
        assert_eq!(
            ends,
            [(100.0 * CELL, 350.0 * CELL), (362.0 * CELL, 620.0 * CELL)]
        );
    }

    #[test]
    fn a_very_wide_hole_needs_clear_edges() {
        // Half of the lintel was not seen.
        let v = wall(&[([100, 620], [0, 130]), ([100, 330], [130, 200])]);
        assert!(holes(&v).iter().all(|h| h.wide() <= VERY_WIDE));
    }
}
