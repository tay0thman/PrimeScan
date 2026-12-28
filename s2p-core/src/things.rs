//! What stands on the floors or hangs from a slab and is no part of the
//! building: machines, cabinets, tanks, racks, panels, parked cars, tables.
//!
//! Points that are on nothing else are put together where they touch. What a
//! thing is follows from its size and from which sides of its box are closed.

use crate::elements::{Element, Fit, Shape};
use crate::fit::METHOD;
use crate::geom::{add, dot, sub, V3};
use crate::ground::Ground;
use crate::hung::Scene;
use crate::items::ItemType;
use crate::label::{Surfaces, UNEVEN};
use crate::rest::Free;
use crate::tile::UNITS_PER_M;
use rayon::prelude::*;
use std::collections::HashMap;

/// Edge of the cells that have to touch.
const CELL: f64 = 0.08;
/// Edge of the cells on the sides of a box.
const FACE: f64 = 0.1;
/// Below this height over the floor are its bumps and curbs.
const LOW: f64 = 0.1;
/// Things that stand out less from a wall are a part of it.
const FLAT: f64 = 0.06;

/// Points of one thing, and the upright box around it.
struct Thing {
    points: Vec<V3>,
    /// Corner, directions along and across, and size with the height.
    corner: V3,
    axes: [V3; 2],
    size: [f64; 3],
    /// Height of its lower end over the floor.
    foot: f64,
    /// Share of each side that has points: the two ends, the two long sides,
    /// and the top.
    closed: [f64; 5],
}

/// What was found, and pipes that turned out to be a part of it.
pub(crate) struct Things {
    pub elements: Vec<Element>,
    pub gone: Vec<usize>,
    /// Large ones that could be anything.
    pub unclear: Vec<Element>,
}

pub(crate) fn things(
    free: Free,
    scene: &Scene,
    ground: &Ground,
    main: [V3; 2],
    found: &[Element],
) -> Things {
    let mut out = Things {
        elements: vec![],
        gone: vec![],
        unclear: vec![],
    };
    // What is around a stair and was not seen as a part of it.
    let stairs = found.iter().filter(|e| e.class == ItemType::Stair);
    let stairs: Vec<V3> = stairs
        .flat_map(Element::bodies)
        .map(|s| {
            let (a, b) = s.ends();
            [0, 1, 2].map(|i| (a[i] + b[i]) / 2.0)
        })
        .collect();
    let all: Vec<(Thing, Option<Told>)> = clusters(free, scene, ground, found)
        .into_par_iter()
        .flat_map_iter(|points| {
            let whole = boxed(points, ground, main).map(|mut t| (t.meet_walls(scene), t));
            let Some((true, t)) = whole else {
                return whole.into_iter().collect();
            };
            let mut parts = t.split();
            if t.foot < 0.2 || parts.len() < 2 {
                return vec![(true, t)];
            }
            parts.retain(|p| p.len() > 40);
            let parts = parts.into_iter();
            parts
                .filter_map(|p| boxed(p, ground, main))
                .map(|mut t| (t.meet_walls(scene), t))
                .collect()
        })
        .map(|(on_wall, t)| {
            let told = tell(&t, scene, on_wall).filter(|_| !stairs.iter().any(|p| t.holds(*p)));
            (t, told)
        })
        .collect();
    for (t, told) in all {
        let Some(told) = told else {
            let big = t.size.iter().product::<f64>() > 0.25 && t.size[2] > 0.5;
            if big && t.size[1] > 0.3 {
                let e = element(scene, &t, &Told::new(ItemType::Equipment, "unclear", 0.3));
                out.unclear.push(e);
            }
            continue;
        };
        let e = element(scene, &t, &told);
        // Uprights of a rack and legs look like pipes.
        for (i, o) in scene.others.iter().enumerate() {
            let piped = matches!(
                o.class,
                ItemType::Pipe
                    | ItemType::Conduit
                    | ItemType::Bollard
                    | ItemType::Hanger
                    | ItemType::Unistrut
            );
            let (a, b) = o.shape.ends();
            if piped && o.review.is_none() && t.holds(a) && t.holds(b) {
                out.gone.push(i);
            }
        }
        out.elements.push(e);
    }
    out
}

/// What something is, and how sure that is.
struct Told {
    class: ItemType,
    kind: &'static str,
    sure: f64,
    /// Radius if it is round, with its center.
    round: Option<([f64; 2], f64)>,
}

impl Told {
    fn new(class: ItemType, kind: &'static str, sure: f64) -> Self {
        Self {
            class,
            kind,
            sure,
            round: None,
        }
    }
}

/// Points that touch each other, for all that is large enough.
fn clusters(free: Free, scene: &Scene, ground: &Ground, found: &[Element]) -> Vec<Vec<V3>> {
    /// Steps in which the places of points are stored, by cell.
    const STEPS: i32 = (CELL * UNITS_PER_M + 0.5) as i32;
    const LEAST: usize = 60;
    let walls: Vec<Element> = (scene.others.iter())
        .filter(|e| matches!(e.class, ItemType::Wall | ItemType::Column))
        .cloned()
        .collect();
    let (walls, own) = (Surfaces::of(&walls), Surfaces::of(found));
    // There are a lot of them, so they are kept small.
    let mut points: Vec<[i32; 3]> = free
        .par_iter()
        .flat_map_iter(|(key, list)| {
            let corner = key.corner();
            let off_wall = walls.free(*key, FLAT);
            let off_own = own.free(*key, 0.035);
            let mut near = vec![];
            for q in list {
                let q = q.offset();
                let p = add(corner, q);
                if p[2] - ground.floor(p) > LOW && off_wall(q) && off_own(q) {
                    near.push(p.map(|v| (v * UNITS_PER_M).round() as i32));
                }
            }
            near
        })
        .collect();
    drop(free);
    let cell = |p: &[i32; 3]| p.map(|v| v.div_euclid(STEPS));
    points.par_sort_unstable_by(|a, b| cell(a).cmp(&cell(b)).then_with(|| a.cmp(b)));
    // Slabs and what is right under them stay out.
    let mut cells: HashMap<[i32; 3], (u32, u32)> = HashMap::new();
    for (i, p) in points.iter().enumerate() {
        cells.entry(cell(p)).or_insert((i as u32, 0)).1 += 1;
    }
    cells.retain(|_, n| n.1 >= 2);
    let kept: Vec<([i32; 3], bool)> = cells
        .par_iter()
        .map(|(c, _)| {
            let p = c.map(|v| (f64::from(v) + 0.5) * CELL);
            let up = scene.above(p);
            (*c, up.is_none_or(|(up, _)| up > 0.1))
        })
        .collect();
    for (c, _) in kept.into_iter().filter(|k| !k.1) {
        cells.remove(&c);
    }
    let mut keys: Vec<[i32; 3]> = cells.keys().copied().collect();
    keys.sort_unstable();
    let mut out = vec![];
    for first in keys {
        let Some(n) = cells.remove(&first) else {
            continue;
        };
        let mut own = vec![n];
        let mut open = vec![first];
        while let Some(c) = open.pop() {
            for k in 0..27 {
                let next = [c[0] + k / 9 - 1, c[1] + k / 3 % 3 - 1, c[2] + k % 3 - 1];
                if let Some(n) = cells.remove(&next) {
                    own.push(n);
                    open.push(next);
                }
            }
        }
        if own.iter().map(|n| n.1 as usize).sum::<usize>() < LEAST || own.len() < 12 {
            continue;
        }
        own.sort_unstable();
        let all = own.iter().flat_map(|(i, n)| *i as usize..(i + n) as usize);
        let place = |i: usize| points[i].map(|v| f64::from(v) / UNITS_PER_M);
        out.push(all.map(place).collect());
    }
    out
}

fn part(sorted: &[f64], share: f64) -> f64 {
    sorted[((sorted.len() - 1) as f64 * share).round() as usize]
}

/// The box around most of the points: along the building if that fits about
/// as well as any other direction.
fn boxed(points: Vec<V3>, ground: &Ground, main: [V3; 2]) -> Option<Thing> {
    const STRAY: f64 = 0.004;
    let few: Vec<V3> = points
        .iter()
        .step_by(points.len().div_ceil(3000).max(1))
        .copied()
        .collect();
    let span = |list: &[V3], axis: V3| {
        let mut t: Vec<f64> = list.iter().map(|p| dot(*p, axis)).collect();
        t.sort_by(f64::total_cmp);
        [part(&t, STRAY), part(&t, 1.0 - STRAY)]
    };
    let turned = |turn: f64| {
        let (s, c) = turn.sin_cos();
        let along = [0, 1, 2].map(|i| main[0][i] * c + main[1][i] * s);
        [along, [-along[1], along[0], 0.0]]
    };
    let area = |turn: f64| {
        let [a, b] = turned(turn).map(|x| span(&few, x));
        (a[1] - a[0]) * (b[1] - b[0])
    };
    let straight = area(0.0);
    let best = (1..45)
        .map(|k| f64::from(k) * 2f64.to_radians())
        .map(|t| (t, area(t)))
        .min_by(|a, b| a.1.total_cmp(&b.1))?;
    let turn = if best.1 < 0.88 * straight {
        best.0
    } else {
        0.0
    };
    let mut axes = turned(turn);
    let mut spans = axes.map(|x| span(&points, x));
    if spans[0][1] - spans[0][0] < spans[1][1] - spans[1][0] {
        axes = [axes[1], axes[0].map(|v| -v)];
        spans = axes.map(|x| span(&points, x));
    }
    let [z0, z1] = span(&points, [0.0, 0.0, 1.0]);
    let at = |a: f64, b: f64| add(axes[0].map(|v| v * a), axes[1].map(|v| v * b));
    let middle = at(
        (spans[0][0] + spans[0][1]) / 2.0,
        (spans[1][0] + spans[1][1]) / 2.0,
    );
    let floor = ground.floor(middle);
    let foot = z0 - floor;
    // What starts right over the floor stands on it.
    let low = if foot < 0.25 { floor } else { z0 };
    let mut corner = at(spans[0][0], spans[1][0]);
    corner[2] = low;
    let size = [
        spans[0][1] - spans[0][0],
        spans[1][1] - spans[1][0],
        z1 - low,
    ];
    let mut t = Thing {
        points,
        corner,
        axes,
        size,
        foot: low - floor,
        closed: [0.0; 5],
    };
    t.closed = t.sides();
    Some(t)
}

impl Thing {
    /// Place in the box.
    fn local(&self, p: V3) -> V3 {
        let d = sub(p, self.corner);
        [dot(d, self.axes[0]), dot(d, self.axes[1]), d[2]]
    }

    fn holds(&self, p: V3) -> bool {
        let q = self.local(p);
        (0..3).all(|i| q[i] > -0.08 && q[i] < self.size[i] + 0.08)
    }

    fn middle(&self) -> V3 {
        let [a, b, c] = self.size.map(|v| v / 2.0);
        let q = add(self.axes[0].map(|v| v * a), self.axes[1].map(|v| v * b));
        add(self.corner, [q[0], q[1], c])
    }

    /// Share of every side with points on it.
    fn sides(&self) -> [f64; 5] {
        let n = self.size.map(|v| (v / FACE).ceil().max(1.0) as usize);
        let grids = [(1, 2), (1, 2), (0, 2), (0, 2), (0, 1)];
        let mut on: Vec<Vec<bool>> = grids
            .iter()
            .map(|(a, b)| vec![false; n[*a] * n[*b]])
            .collect();
        let near = |v: f64, size: f64| v.abs() < 0.05f64.min(0.2 * size);
        for p in &self.points {
            let q = self.local(*p);
            let c = [0, 1, 2].map(|i| ((q[i] / FACE).max(0.0) as usize).min(n[i] - 1));
            for (k, (a, b)) in grids.iter().enumerate() {
                let axis = [0, 0, 1, 1, 2][k];
                let from = if k % 2 == 1 || k == 4 {
                    self.size[axis]
                } else {
                    0.0
                };
                if near(q[axis] - from, self.size[axis]) {
                    on[k][c[*a] * n[*b] + c[*b]] = true;
                }
            }
        }
        let share = |v: &Vec<bool>| v.iter().filter(|x| **x).count() as f64 / v.len() as f64;
        [0, 1, 2, 3, 4].map(|k| share(&on[k]))
    }

    /// Lowest and highest place along the long side of points between heights.
    fn reach(&self, from: f64, to: f64) -> Option<[f64; 2]> {
        let mut t: Vec<f64> = (self.points.iter())
            .map(|p| self.local(*p))
            .filter(|q| (from..to).contains(&q[2]))
            .map(|q| q[0])
            .collect();
        t.sort_by(f64::total_cmp);
        (t.len() > 20).then(|| [part(&t, 0.02), part(&t, 0.98)])
    }

    /// Whether what is seen at the height of doors is around the outside, as
    /// with a car. Furniture put close together has points all over.
    fn is_shell(&self) -> bool {
        const DOORS: std::ops::Range<f64> = 0.3..0.8;
        /// Edge of the cells along a side, and how far in they reach.
        const ALONG: f64 = 0.1;
        const IN: f64 = 0.25;
        let [l, w, _] = self.size;
        let sizes = [l, w];
        // Both long sides, then both ends.
        let mut on = [l, l, w, w].map(|v| vec![false; (v / ALONG).ceil().max(1.0) as usize]);
        let (mut all, mut deep) = (0u32, 0u32);
        for q in self.points.iter().map(|p| self.local(*p)) {
            if !DOORS.contains(&q[2]) {
                continue;
            }
            all += 1;
            let off = [q[1], w - q[1], q[0], l - q[0]];
            deep += u32::from(off.iter().all(|v| *v > 0.4));
            for (k, side) in on.iter_mut().enumerate().filter(|(k, _)| off[*k] < IN) {
                let i = (q[k / 2] / ALONG).clamp(0.0, sizes[k / 2] / ALONG) as usize;
                let last = side.len() - 1;
                side[i.min(last)] = true;
            }
        }
        if all < 100 {
            return false;
        }
        let share = |v: &Vec<bool>| v.iter().filter(|x| **x).count() as f64 / v.len() as f64;
        let [long, end] = [0, 2].map(|k| share(&on[k]).max(share(&on[k + 1])));
        let deep = f64::from(deep) / f64::from(all);
        // The seats show through open doors.
        long > 0.45 && (deep < 0.25 || deep < 0.45 && long > 0.85 && end > 0.7)
    }

    /// Whether a conduit ends at it or goes through it. Screens, dispensers and
    /// exit signs have the shape of a panel, too.
    fn is_wired(&self, scene: &Scene) -> bool {
        const NEAR: f64 = 0.15;
        let at = |p: V3| {
            let q = self.local(p);
            (0..3).all(|i| q[i] > -NEAR && q[i] < self.size[i] + NEAR)
        };
        let wires = |e: &&Element| matches!(e.class, ItemType::Conduit | ItemType::CableTray);
        scene.others.iter().filter(wires).any(|e| {
            let (a, b) = e.shape.ends();
            at(a) || at(b)
        })
    }

    /// Whether a wall or a column goes through it.
    fn is_built_on(&self, scene: &Scene) -> bool {
        const STEP: f64 = 0.2;
        let within = |p: V3| {
            let q = self.local(p);
            let off = |i: usize| q[i].min(self.size[i] - q[i]);
            off(0) > 0.25 && off(1) > 0.25 && off(2) > 0.1
        };
        let built = |e: &&Element| matches!(e.class, ItemType::Wall | ItemType::Column);
        scene.others.iter().filter(built).any(|e| {
            let (a, b) = e.shape.ends();
            let d = sub(b, a);
            let n = (dot(d, d).sqrt() / STEP).ceil().max(1.0);
            (0..=n as usize).any(|k| within(add(a, d.map(|v| v * k as f64 / n))))
        })
    }

    /// Center and radius seen from above, if most of it is on a circle.
    fn circle(&self) -> Option<([f64; 2], f64)> {
        let [l, w, h] = self.size;
        if l > 1.35 * w || h < 0.7 || !(0.18..3.5).contains(&(l / 2.0)) {
            return None;
        }
        let own: Vec<[f64; 2]> = (self.points.iter())
            .filter(|p| (0.3..0.9).contains(&((p[2] - self.corner[2]) / h)))
            .map(|p| [p[0], p[1]])
            .collect();
        if own.len() < 60 {
            return None;
        }
        let few: Vec<[f64; 2]> = own
            .iter()
            .step_by(own.len().div_ceil(60).max(1))
            .copied()
            .collect();
        let mut best: Option<(usize, [f64; 2], f64)> = None;
        let n = few.len();
        for i in 0..n {
            for step in [n / 3, n / 4, n / 5] {
                let (a, b, c) = (few[i], few[(i + step) % n], few[(i + 2 * step) % n]);
                let Some((center, r)) = through(a, b, c) else {
                    continue;
                };
                if !(0.18..3.5).contains(&r) {
                    continue;
                }
                let on = |p: &&[f64; 2]| {
                    ((p[0] - center[0]).hypot(p[1] - center[1]) - r).abs() < 0.012 + 0.01 * r
                };
                let count = few.iter().filter(on).count();
                if best.is_none_or(|b| count > b.0) {
                    best = Some((count, center, r));
                }
            }
        }
        let (count, center, r) = best?;
        // Flat sides are only near a circle in the middle.
        let sides: std::collections::HashSet<i32> = own
            .iter()
            .filter(|p| ((p[0] - center[0]).hypot(p[1] - center[1]) - r).abs() < 0.012 + 0.01 * r)
            .map(|p| {
                let t = (p[1] - center[1]).atan2(p[0] - center[0]);
                (t / std::f64::consts::TAU * 24.0).floor() as i32
            })
            .collect();
        let fits = 10 * count > 7 * n && sides.len() >= 8 && (l - 2.0 * r).abs() < 0.3 * r;
        fits.then_some((center, r))
    }
}

/// Center and radius of the circle through three places.
fn through(a: [f64; 2], b: [f64; 2], c: [f64; 2]) -> Option<([f64; 2], f64)> {
    let (b, c) = ([b[0] - a[0], b[1] - a[1]], [c[0] - a[0], c[1] - a[1]]);
    let d = 2.0 * (b[0] * c[1] - b[1] * c[0]);
    if d.abs() < 1e-3 {
        return None;
    }
    let (bb, cc) = (b[0] * b[0] + b[1] * b[1], c[0] * c[0] + c[1] * c[1]);
    let x = (c[1] * bb - b[1] * cc) / d;
    let y = (b[0] * cc - c[0] * bb) / d;
    Some(([a[0] + x, a[1] + y], x.hypot(y)))
}

impl Thing {
    /// Its points where there are gaps from top to bottom: panels side by side.
    fn split(&self) -> Vec<Vec<V3>> {
        const STEP: f64 = 0.01;
        /// Steps with next to nothing that make a gap.
        const GAP: usize = 4;
        let n = (self.size[0] / STEP).ceil().max(1.0) as usize;
        let bin = |p: &V3| ((self.local(*p)[0] / STEP).max(0.0) as usize).min(n - 1);
        let mut count = vec![0usize; n];
        for p in &self.points {
            count[bin(p)] += 1;
        }
        let few = self.points.len() / n / 12 + 1;
        let empty: Vec<bool> = count.iter().map(|c| *c <= few).collect();
        // Number of the part that each step belongs to.
        let (mut part, mut gap) = (0, 0);
        let of: Vec<usize> = (empty.iter())
            .map(|e| {
                gap = if *e { gap + 1 } else { 0 };
                part += usize::from(gap == GAP);
                part
            })
            .collect();
        let mut out = vec![vec![]; part + 1];
        for p in &self.points {
            let k = bin(p);
            if !empty[k] {
                out[of[k]].push(*p);
            }
        }
        out
    }

    /// The back of what stands at a wall is out of sight: the box goes on to
    /// the wall. Tells whether there is one.
    fn meet_walls(&mut self, scene: &Scene) -> bool {
        // Often only the front of a panel is seen.
        let near = if self.foot > 0.2 { 0.32 } else { 0.15 };
        let wall = |e: usize| scene.others[e].class != ItemType::Wall;
        let mut any = false;
        for (k, s) in [(1, -1.0), (1, 1.0), (0, -1.0), (0, 1.0)] {
            let out = self.axes[k].map(|v| v * s);
            let at = self.size[k] / 2.0;
            let p = add(self.middle(), out.map(|v| v * at));
            let Some((_, gap)) = scene.surfaces.nearest(p, near * UNEVEN, wall) else {
                continue;
            };
            let gap = gap / UNEVEN;
            // Not along the side of something.
            let ahead = add(p, out.map(|v| v * gap));
            let hit = scene.surfaces.nearest(ahead, 0.02, wall).is_some();
            if !hit {
                continue;
            }
            any = true;
            self.size[k] += gap;
            if s < 0.0 {
                self.corner = add(self.corner, out.map(|v| v * gap));
            }
        }
        any
    }
}

fn tell(t: &Thing, scene: &Scene, on_wall: bool) -> Option<Told> {
    use ItemType::{Equipment, Furniture, Vehicle};
    let [l, w, h] = t.size;
    let top = t.foot + h;
    let round = |v: f64| (v * 100.0).round() / 100.0;
    let told = |class, kind, sure: f64| Some(Told::new(class, kind, round(sure)));
    let stands = t.foot < 0.05;
    if l > 14.0 || l < 0.2 || h < 0.2 {
        return None;
    }
    // Longer below than above, and closed on the sides that are seen.
    if stands && (3.2..6.8).contains(&l) && (1.35..2.5).contains(&w) && (1.15..2.6).contains(&h) {
        let low = t.reach(0.3 * h, 0.55 * h);
        let high = t.reach(0.86 * h, 1.01 * h);
        if let (Some(a), Some(b)) = (low, high) {
            let share = (b[1] - b[0]) / (a[1] - a[0]);
            // The hood and the glass of a car lean.
            let ends = t.closed[0].min(t.closed[1]);
            if share < 0.86 && ends < 0.55 && t.is_shell() && !on_wall && !t.is_built_on(scene) {
                let sure = 0.62 + 0.3 * ((0.86 - share) / 0.3).min(1.0);
                return told(Vehicle, "car", sure);
            }
        }
    }
    if let Some(circle) = t.circle().filter(|_| stands || h > 0.8) {
        return Some(Told {
            round: Some(circle),
            ..Told::new(Equipment, "tank", 0.8)
        });
    }
    let side = t.closed[2].max(t.closed[3]);
    let end = t.closed[0].max(t.closed[1]);
    let lid = t.closed[4];
    if on_wall && t.foot > 0.2 && w < 0.55 && (0.2..1.6).contains(&l) {
        let front = t.closed[..4].iter().copied().fold(0.0, f64::max);
        if front > 0.55 {
            if h > 0.55 && top > 1.2 && top < 2.6 && l > 0.28 && w > 0.07 {
                let kind = if t.is_wired(scene) {
                    "electrical panel"
                } else {
                    "wall box"
                };
                return told(Equipment, kind, 0.45 + 0.4 * front);
            }
            if h > 0.15 && w > 0.07 && t.foot > 0.3 {
                let kind = if t.is_wired(scene) {
                    "pull box"
                } else {
                    "wall box"
                };
                return told(Equipment, kind, 0.4 + 0.35 * front);
            }
        }
    }
    if !stands {
        // Hanging from the slab: fan units and boxes.
        let solid = side > 0.5 && end > 0.4 || lid > 0.5 && side > 0.5;
        let sized = l < 6.0 && w > 0.25 && h > 0.2;
        let up = scene.above(add(t.middle(), [0.0, 0.0, h / 2.0 - 0.02]));
        let hangs = up.is_some_and(|(up, _)| up < 1.0);
        if t.foot > 1.9 && solid && sized && hangs {
            let kind = if w > 0.5 && h > 0.3 {
                "fan unit"
            } else {
                "box"
            };
            return told(Equipment, kind, 0.55);
        }
        return None;
    }
    // A plate on legs.
    if (0.55..1.15).contains(&h) && lid > 0.55 && side < 0.45 && end < 0.45 && w > 0.4 && l < 4.0 {
        return told(Furniture, "table", 0.55 + 0.4 * (lid - side).max(0.0));
    }
    if h > 1.7 && (0.4..1.7).contains(&w) && l > 1.5 && is_rack(t) {
        return told(Equipment, "rack", 0.8);
    }
    let big = l * w * h;
    if h < 0.6 || w < 0.3 || big < 0.15 {
        return None;
    }
    let seen = side > 0.72 && (end > 0.72 || lid > 0.72);
    if seen && t.closed.iter().filter(|c| **c > 0.7).count() >= 2 {
        return told(Equipment, "cabinet", 0.55 + 0.3 * side.min(1.0));
    }
    (h > 0.8 && w > 0.5 && big > 0.6 && side > 0.3 && l < 10.0)
        .then(|| Told::new(Equipment, "machine", round(0.45 + 0.3 * side)))
}

/// Uprights at the corners, and gaps between the shelves.
fn is_rack(t: &Thing) -> bool {
    let [l, w, h] = t.size;
    let steps = (h / 0.15).ceil() as usize;
    let mut posts = vec![[false; 4]; steps];
    let mut front = vec![vec![false; steps]; 2];
    let bays = (l / 0.15).ceil() as usize;
    let mut open = [vec![false; steps * bays], vec![false; steps * bays]];
    for p in &t.points {
        let q = t.local(*p);
        let k = ((q[2] / h * steps as f64).max(0.0) as usize).min(steps - 1);
        let ends = [q[0], l - q[0]].map(|v| v < 0.12);
        let sides = [q[1], w - q[1]].map(|v| v < 0.12);
        for i in 0..4 {
            posts[k][i] |= ends[i / 2] && sides[i % 2];
        }
        for (s, f) in sides.iter().zip(0..2) {
            if *s {
                front[f][k] = true;
                let u = ((q[0] / l * bays as f64).max(0.0) as usize).min(bays - 1);
                open[f][k * bays + u] = true;
            }
        }
    }
    let full = |i: usize| posts.iter().filter(|p| p[i]).count() * 10 >= 7 * steps;
    let corners = (0..4).filter(|i| full(*i)).count();
    let share = |f: usize| {
        let on = open[f].iter().filter(|v| **v).count();
        on as f64 / open[f].len() as f64
    };
    // Rows that go from end to end are the beams of the shelves.
    let shelves = |f: usize| {
        let row = |k: &usize| {
            let on = &open[f][k * bays..(k + 1) * bays];
            10 * on.iter().filter(|v| **v).count() >= 8 * bays
        };
        (0..steps).filter(row).count()
    };
    corners >= 2 && (0..2).any(|f| (0.15..0.93).contains(&share(f)) && shelves(f) >= 2)
}

fn element(scene: &Scene, t: &Thing, told: &Told) -> Element {
    let [l, w, h] = t.size;
    let middle = t.middle();
    let (low, high) = (t.corner[2], t.corner[2] + h);
    let shape = match told.round {
        Some((c, radius)) => Shape::Cylinder {
            start: [c[0], c[1], low],
            end: [c[0], c[1], high],
            radius,
        },
        None => Shape::Box {
            start: [middle[0], middle[1], low],
            end: [middle[0], middle[1], high],
            width: l,
            height: w,
            up: t.axes[1],
        },
    };
    let round = |v: f64| (v * 100.0).round() / 100.0;
    let sides = t.closed.iter().filter(|c| **c > 0.25).count();
    Element {
        detail: None,
        id: String::new(),
        class: told.class,
        class_confidence: Some(told.sure),
        level: scene.level(add(middle, [0.0, 0.0, 0.1 - h / 2.0])),
        host: None,
        connects: vec![],
        kind: Some(told.kind.into()),
        shape,
        parts: vec![],
        size: None,
        observed_faces: None,
        fit: Some(Fit {
            rms: 0.01,
            inliers: t.points.len() as u64,
            arc_deg: None,
            confidence: round((0.4 + 0.1 * sides as f64).min(0.9)),
        }),
        unseen: vec![],
        method: METHOD.into(),
        review: None,
    }
}
