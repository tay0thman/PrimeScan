//! Made-up office floors that differ per seed, to test how walls, doors,
//! windows, columns, floors and ceilings are found.
//!
//! They hold what makes these hard to find: furniture in front of walls, open
//! and closed doors, glass, window frames, ceilings of different heights,
//! columns at walls, a slanted wall, and outer walls seen from inside only.

use crate::elements::{Shape, Slab};
use crate::geom::{add, cross, mul, V3};
use crate::items::ItemType;
use crate::rays::{Scene, Solid};
use crate::rng::Rng;
use crate::synth::{Building, Zone, EYE_M};
use crate::synth_rooms::{Room, CLEARANCE};

/// Two opposite corners.
type Corners = ([f64; 2], [f64; 2]);

const UP: V3 = [0.0, 0.0, 1.0];
const PAINT: [u8; 3] = [226, 224, 216];
const WOOD: [u8; 3] = [150, 100, 60];
const METAL: [u8; 3] = [120, 122, 126];
const GRAY: [u8; 3] = [150, 150, 145];
/// Ground around the building.
const YARD: f64 = 9.0;

/// Distances are along the wall and above the floor.
#[derive(Clone, Copy)]
struct Opening {
    from: f64,
    to: f64,
    sill: f64,
    head: f64,
    class: ItemType,
}

struct Wall {
    /// Ends of the centerline.
    a: V3,
    b: V3,
    thick: f64,
    openings: Vec<Opening>,
}

impl Wall {
    fn new(a: [f64; 2], b: [f64; 2], thick: f64) -> Self {
        let (a, b) = ([a[0], a[1], 0.0], [b[0], b[1], 0.0]);
        Self {
            a,
            b,
            thick,
            openings: vec![],
        }
    }

    fn long(&self) -> f64 {
        (self.b[0] - self.a[0]).hypot(self.b[1] - self.a[1])
    }

    fn axis(&self) -> V3 {
        let l = self.long();
        [
            (self.b[0] - self.a[0]) / l,
            (self.b[1] - self.a[1]) / l,
            0.0,
        ]
    }

    /// A piece of it, with distances along, to the left of the centerline and
    /// up.
    fn piece(&self, along: [f64; 2], left: [f64; 2], z: [f64; 2]) -> Solid {
        let axis = self.axis();
        let side = cross(UP, axis);
        let mid = |r: [f64; 2]| (r[0] + r[1]) / 2.0;
        let half = |r: [f64; 2]| (r[1] - r[0]) / 2.0;
        let flat = add(mul(axis, mid(along)), mul(side, mid(left)));
        Solid::Block {
            center: add(self.a, add(flat, mul(UP, mid(z)))),
            axes: [axis, side, UP],
            half: [half(along), half(left), half(z)],
        }
    }

    fn solids(&self, high: f64) -> Vec<Solid> {
        let across = [-self.thick / 2.0, self.thick / 2.0];
        let mut out = vec![];
        let mut at = 0.0;
        for o in &self.openings {
            out.push(self.piece([at, o.from], across, [0.0, high]));
            if o.sill > 0.0 {
                out.push(self.piece([o.from, o.to], across, [0.0, o.sill]));
            }
            out.push(self.piece([o.from, o.to], across, [o.head, high]));
            at = o.to;
        }
        out.push(self.piece([at, self.long()], across, [0.0, high]));
        out
    }

    fn shape(&self, along: [f64; 2], z: [f64; 2]) -> Shape {
        let axis = self.axis();
        let mid = (z[0] + z[1]) / 2.0;
        let at = |t: f64| add(self.a, add(mul(axis, t), mul(UP, mid)));
        Shape::Box {
            start: at(along[0]),
            end: at(along[1]),
            width: self.thick,
            height: z[1] - z[0],
            up: UP,
        }
    }
}

fn rectangle(lo: [f64; 2], hi: [f64; 2]) -> Vec<[f64; 2]> {
    vec![lo, [hi[0], lo[1]], hi, [lo[0], hi[1]]]
}

impl Room {
    /// Frame and leaf of a door, open or closed.
    fn door(&mut self, w: &Wall, o: Opening) {
        let frame = 0.05;
        let deep = [-w.thick / 2.0 - 0.012, w.thick / 2.0 + 0.012];
        let (f, t, h) = (o.from, o.to, o.head);
        let mut parts = vec![];
        for (along, z) in [
            ([f - frame, f], [0.0, h + frame]),
            ([t, t + frame], [0.0, h + frame]),
            ([f, t], [h, h + frame]),
        ] {
            let piece = w.piece(along, deep, z);
            self.put(piece, METAL);
            parts.push(("frame", piece));
        }
        // Real doors as wide as this have two leaves.
        if self.detailed && t - f > 1.35 {
            let middle = (f + t) / 2.0;
            let side = if self.chance(0.5) { 1.0 } else { -1.0 };
            parts.push(("leaf", self.leaf(w, [f, middle], h, side, false)));
            parts.push(("leaf", self.leaf(w, [middle, t], h, side, true)));
        } else {
            let side = if self.chance(0.5) { 1.0 } else { -1.0 };
            parts.push(("leaf", self.leaf(w, [f, t], h, side, false)));
        }
        self.tell(parts);
    }

    /// A leaf of a door, closed or open, with its hinge at the start or at the
    /// end.
    fn leaf(&mut self, w: &Wall, [f, t]: [f64; 2], h: f64, side: f64, at_end: bool) -> Solid {
        const LEAF: f64 = 0.045;
        let face = side * (w.thick / 2.0 - 0.015);
        if self.chance(0.4) {
            // Closed: the leaf sits a little behind one face.
            let left = [face.min(face - side * LEAF), face.max(face - side * LEAF)];
            let leaf = w.piece([f + 0.003, t - 0.003], left, [0.01, h - 0.003]);
            self.put(leaf, WOOD);
            return leaf;
        }
        let turn = self.between(1.2, 1.8);
        let axis = w.axis();
        let out = mul(cross(UP, axis), side);
        let (from, way) = if at_end {
            (t - 0.02, -1.0)
        } else {
            (f + 0.02, 1.0)
        };
        let along = add(mul(axis, way * turn.cos()), mul(out, turn.sin()));
        let hinge = add(w.a, add(mul(axis, from), mul(out, w.thick / 2.0)));
        let long = t - f;
        let center = add(hinge, add(mul(along, long / 2.0 + 0.02), mul(UP, h / 2.0)));
        let leaf = Solid::Block {
            center,
            axes: [along, cross(UP, along), UP],
            half: [long / 2.0, LEAF / 2.0, h / 2.0 - 0.01],
        };
        self.put(leaf, WOOD);
        self.take(&[leaf]);
        leaf
    }

    fn tell(&mut self, parts: Vec<(&'static str, Solid)>) {
        self.details(|| {
            let all = parts.iter().map(|(role, s)| Some((*role, s.shape()?)));
            all.flatten().collect()
        });
    }

    /// Frame of a window with clear glass, sometimes with a blind.
    fn window(&mut self, w: &Wall, o: Opening) {
        let deep = self.between(0.05, 0.09).min(w.thick * 0.7);
        let at = self.between(-1.0, 1.0) * (w.thick / 2.0 - deep / 2.0 - 0.01).max(0.0);
        let left = [at - deep / 2.0, at + deep / 2.0];
        let bar = 0.05;
        let (f, t) = (o.from, o.to);
        let mut parts = vec![
            ([f, f + bar], [o.sill, o.head]),
            ([t - bar, t], [o.sill, o.head]),
            ([f, t], [o.sill, o.sill + bar]),
            ([f, t], [o.head - bar, o.head]),
        ];
        let panes = 1 + ((t - f) / 1.1) as usize;
        for i in 1..panes {
            let m = f + (t - f) * i as f64 / panes as f64;
            parts.push(([m - 0.02, m + 0.02], [o.sill, o.head]));
        }
        if self.chance(0.25) {
            let low = self.between(o.sill, o.head - 0.3);
            self.put(
                w.piece(
                    [f + 0.06, t - 0.06],
                    [at - 0.004, at + 0.004],
                    [low, o.head],
                ),
                [210, 205, 190],
            );
        }
        let parts: Vec<Solid> = (parts.iter())
            .map(|(along, z)| w.piece(*along, left, *z))
            .collect();
        parts.iter().for_each(|p| self.put(*p, METAL));
        self.tell(parts.into_iter().map(|p| ("frame", p)).collect());
    }

    fn wall(&mut self, w: Wall, high: f64, truth_top: f64) {
        let solids = w.solids(high);
        for s in &solids {
            self.put(*s, PAINT);
        }
        self.take(&solids);
        let shape = w.shape([0.0, w.long()], [0.0, truth_top]);
        self.b.element(ItemType::Wall, 0, shape, None);
        let host = self.b.truth.elements.last().map(|e| e.id.clone());
        for &o in &w.openings {
            let shape = w.shape([o.from, o.to], [o.sill, o.head]);
            self.b.element(o.class, 0, shape, None);
            if let Some(e) = self.b.truth.elements.last_mut() {
                e.host.clone_from(&host);
            }
            if o.class == ItemType::Door {
                self.door(&w, o);
            } else {
                self.window(&w, o);
            }
        }
    }

    fn furniture(&mut self, lo: [f64; 2], hi: [f64; 2]) {
        let [l, w] = [hi[0] - lo[0], hi[1] - lo[1]];
        for _ in 0..2 + (l * w / 9.0) as usize {
            let kind = self.rng.below(5);
            let k = self.rng.below(2) as usize;
            let far = self.chance(0.5);
            let (mut a, mut b) = ([0.0; 3], [0.0; 3]);
            // Along a wall: `long` in direction k, `deep` away from it.
            let long = self.between(0.6, 2.2);
            let (deep, high) = match kind {
                0 | 1 => (self.between(0.35, 0.65), self.between(0.72, 1.2)),
                2 => (self.between(0.35, 0.6), self.between(1.5, 2.1)),
                _ => (self.between(0.6, 0.9), 0.74),
            };
            let room = [l, w];
            if long + 0.2 > room[k] || deep + 0.6 > room[1 - k] {
                continue;
            }
            a[k] = lo[k] + self.between(0.05, room[k] - long - 0.05);
            b[k] = a[k] + long;
            let gap = self.between(0.035, 0.06);
            a[1 - k] = if kind == 4 {
                lo[1 - k] + self.between(gap, room[1 - k] - deep - gap)
            } else if far {
                hi[1 - k] - deep - gap
            } else {
                lo[1 - k] + gap
            };
            b[1 - k] = a[1 - k] + deep;
            b[2] = high;
            let whole = Solid::block(a, b);
            if !self.is_free(&[whole], CLEARANCE) {
                continue;
            }
            self.take(&[whole]);
            if kind < 3 {
                self.put(whole, [170, 150, 125]);
                continue;
            }
            // A desk with things on it.
            self.put(Solid::block([a[0], a[1], high - 0.03], b), WOOD);
            for (x, y) in [
                (a[0], a[1]),
                (b[0] - 0.05, a[1]),
                (a[0], b[1] - 0.05),
                (b[0] - 0.05, b[1] - 0.05),
            ] {
                let leg = Solid::block([x, y, 0.0], [x + 0.05, y + 0.05, high - 0.03]);
                self.put(leg, METAL);
            }
            let screen = Solid::block(
                [a[0] + 0.2, a[1] + 0.2, high],
                [a[0] + 0.5, a[1] + 0.24, high + 0.4],
            );
            self.put(screen, [40, 40, 45]);
        }
    }

    /// Spots for scanners in a room.
    fn stand(&mut self, lo: [f64; 2], hi: [f64; 2], wanted: usize, out: &mut Vec<V3>) {
        let mut found = 0;
        for _ in 0..400 {
            if found == wanted {
                return;
            }
            let p = [
                self.between(lo[0] + 0.5, hi[0] - 0.5),
                self.between(lo[1] + 0.5, hi[1] - 0.5),
                EYE_M,
            ];
            let around = Solid::block(add(p, [-0.25; 3]), add(p, [0.25; 3]));
            let apart = |q: &V3| (q[0] - p[0]).hypot(q[1] - p[1]) > 1.8;
            if self.is_free(&[around], 0.0) && out.iter().all(apart) {
                out.push(p);
                found += 1;
            }
        }
    }
}

pub(crate) fn offices(seed: u64, world_offset: V3, detailed: bool) -> Building {
    let mut rng = Rng::stream(seed, 81, 0);
    let mut between = |lo: f64, hi: f64| lo + rng.unit() * (hi - lo);
    let [l, w, h] = [between(20.0, 32.0), between(13.0, 18.0), between(3.2, 4.4)];
    let mut m = Room::new(rng, [l, w, h], world_offset);
    m.detailed = detailed;
    let out = m.between(0.22, 0.4);
    let slab = 0.25;
    let far = [l + YARD, w + YARD];
    m.put(Solid::block([0.0, 0.0, -slab], [l, w, 0.0]), GRAY);
    m.put(
        Solid::block([-YARD, -YARD, -0.6], [far[0], far[1], -0.15]),
        [105, 120, 90],
    );
    m.put(
        Solid::block([-out, -out, h], [l + out, w + out, h + slab]),
        GRAY,
    );
    let floor = Slab {
        outline: rectangle([0.0; 2], [l, w]),
        holes: vec![],
        top: 0.0,
        thickness: slab,
        relief: None,
        under: None,
    };
    m.b.element(ItemType::Floor, 0, Shape::Slab(floor), None);

    // A corridor along the building with rooms on both sides.
    let c0 = m.between(4.5, 6.5);
    let c1 = c0 + m.between(1.7, 2.6);
    let thin = m.between(0.1, 0.2);
    let hall = [c0 + thin, c1 - thin];
    let mut rooms: Vec<Corners> = vec![];
    // Places where walls end at the corridor, on either side of it.
    let mut meets = [vec![], vec![]];
    let mut cross_walls = vec![];
    for (side, meets) in meets.iter_mut().enumerate() {
        let (lo, hi) = if side == 0 { (0.0, c0) } else { (c1, w) };
        let open_plan = side == 1 && m.chance(0.4);
        let mut at = 0.0;
        while at < l {
            let mut next = at
                + if open_plan {
                    m.between(9.0, 14.0)
                } else {
                    m.between(3.0, 6.5)
                };
            if l - next < 2.8 {
                next = l;
            }
            let t = m.between(0.09, 0.2);
            rooms.push(([at, lo], [next.min(l), hi]));
            if next < l {
                let slant = if m.chance(0.12) {
                    m.between(0.4, 1.0)
                } else {
                    0.0
                };
                let mid = next + t / 2.0;
                // Slanted walls reach into the ones they meet.
                let into = if slant > 0.0 { 0.04 } else { 0.0 };
                let (a, b) = ([mid, lo - into], [mid + slant, hi + into]);
                cross_walls.push(Wall::new(a, b, t));
                let x = if side == 0 { b[0] } else { a[0] };
                meets.push((x - t / 2.0 - 0.02, x + t / 2.0 + 0.02));
                if slant > 0.0 {
                    // The rooms next to it are not square; keep out of there.
                    if let Some(r) = rooms.last_mut() {
                        r.1[0] = next;
                    }
                    next += slant;
                }
            }
            at = next + if next < l { t } else { 0.0 };
        }
    }
    // Ceilings: dropped or the slab itself.
    let mut spaces = rooms.clone();
    spaces.push(([0.0, hall[0]], [l, hall[1]]));
    let mut tops = vec![];
    for &(lo, hi) in &spaces {
        let dropped = m.chance(0.65);
        let z = m.between(2.55, 2.8);
        tops.push(if dropped { z } else { h });
        if dropped {
            let tile = Solid::block([lo[0], lo[1], z], [hi[0], hi[1], z + 0.02]);
            m.put(tile, [238, 238, 234]);
        }
        let (top, thickness) = if dropped {
            (z + 0.02, 0.02)
        } else {
            (h + slab, slab)
        };
        let ceiling = Slab {
            outline: rectangle(lo, hi),
            holes: vec![],
            top,
            thickness,
            relief: None,
            under: None,
        };
        m.b.element(ItemType::Ceiling, 0, Shape::Slab(ceiling), None);
        if let Some(e) = m.b.truth.elements.last_mut() {
            e.kind = Some(if dropped { "suspended" } else { "exposed" }.into());
        }
    }
    let highest = |test: &dyn Fn(&Corners) -> bool| {
        let near = spaces.iter().zip(&tops).filter(|(s, _)| test(s));
        near.map(|(_, t)| *t).fold(0.0, f64::max)
    };

    // Doors from the corridor into every room.
    for (side, meets) in meets.iter().enumerate() {
        let y = if side == 0 {
            c0 + thin / 2.0
        } else {
            c1 - thin / 2.0
        };
        let mut wall = Wall::new([0.0, y], [l, y], thin);
        for (lo, hi) in rooms.iter().filter(|r| (r.0[1] == 0.0) == (side == 0)) {
            let wide = [0.76, 0.81, 0.91, 0.91, 1.07, 1.83][m.rng.below(6) as usize];
            if hi[0] - lo[0] < wide + 0.6 {
                continue;
            }
            let from = m.between(lo[0] + 0.25, hi[0] - wide - 0.25);
            let hits = |a: f64, b: f64| meets.iter().any(|c| a - 0.08 < c.1 && c.0 < b + 0.08);
            if hits(from, from + wide) {
                continue;
            }
            wall.openings.push(Opening {
                from,
                to: from + wide,
                sill: 0.0,
                head: m.between(2.03, 2.2),
                class: ItemType::Door,
            });
            // A window next to the door.
            let start = from + wide + 0.3;
            let wide = m.between(0.6, 1.5);
            if m.chance(0.3) && start + wide < hi[0] - 0.2 && !hits(start, start + wide) {
                wall.openings.push(Opening {
                    from: start,
                    to: start + wide,
                    sill: m.between(0.85, 1.1),
                    head: m.between(2.0, 2.2),
                    class: ItemType::Window,
                });
            }
        }
        let is_near =
            |s: &([f64; 2], [f64; 2])| (s.0[1] == 0.0) == (side == 0) || s.0[1] == hall[0];
        let top = highest(&is_near);
        m.wall(wall, h, top);
    }
    for wall in cross_walls {
        let x = wall.a[0];
        let y = (wall.a[1] + wall.b[1]) / 2.0;
        let next_to = |s: &([f64; 2], [f64; 2])| {
            s.0[1] < y && y < s.1[1] && (s.0[0] - x).abs().min((s.1[0] - x).abs()) < 1.3
        };
        let top = highest(&next_to);
        m.wall(wall, h, top);
    }
    // Outer walls. The long ones reach over the corners.
    let [o, i] = [out / 2.0, out];
    for (k, (a, b)) in [
        ([-i, -o], [l + i, -o]),
        ([-i, w + o], [l + i, w + o]),
        ([-o, 0.0], [-o, w]),
        ([l + o, 0.0], [l + o, w]),
    ]
    .into_iter()
    .enumerate()
    {
        let mut wall = Wall::new(a, b, out);
        let shift = if k < 2 { i } else { 0.0 };
        let same_side = |s: &&([f64; 2], [f64; 2])| match k {
            0 => s.0[1] == 0.0,
            1 => s.1[1] == w,
            2 => s.0[0] == 0.0 && s.0[1] != hall[0],
            _ => s.1[0] == l && s.0[1] != hall[0],
        };
        let axis = usize::from(k >= 2);
        let mut along: Vec<[f64; 2]> = rooms
            .iter()
            .filter(same_side)
            .map(|s| [s.0[axis], s.1[axis]])
            .collect();
        along.sort_by(|a, b| a[0].total_cmp(&b[0]));
        for [from, to] in along {
            let mut at = from + m.between(0.3, 1.0);
            let (sill, head) = (m.between(0.7, 1.1), m.between(2.05, 2.4));
            while m.chance(0.85) {
                let wide = m.between(0.8, 2.2);
                if at + wide > to - 1.3 {
                    break;
                }
                wall.openings.push(Opening {
                    from: at + shift,
                    to: at + wide + shift,
                    sill,
                    head,
                    class: ItemType::Window,
                });
                at += wide + m.between(0.4, 1.6);
            }
        }
        let top = highest(&|s| same_side(&s));
        m.wall(wall, h, top);
    }
    // Columns in the larger rooms, and piers at the outer walls.
    for (&(lo, hi), &top) in spaces.iter().zip(&tops) {
        let (dx, dy) = (hi[0] - lo[0], hi[1] - lo[1]);
        if dx > 5.5 && dy > 4.0 {
            let (x, y) = (
                m.between(lo[0] + 1.5, hi[0] - 1.5),
                m.between(lo[1] + 1.4, hi[1] - 1.4),
            );
            let r = m.between(0.15, 0.33);
            let round = m.chance(0.6);
            let solid = if round {
                Solid::tube([x, y, 0.0], [x, y, h], r)
            } else {
                Solid::block([x - r, y - r, 0.0], [x + r, y + r, h])
            };
            if m.place(&[solid], GRAY) {
                let (start, end) = ([x, y, 0.0], [x, y, top]);
                let shape = if round {
                    Shape::Cylinder {
                        start,
                        end,
                        radius: r,
                    }
                } else {
                    Shape::Box {
                        start,
                        end,
                        width: 2.0 * r,
                        height: 2.0 * r,
                        up: [1.0, 0.0, 0.0],
                    }
                };
                m.b.element(ItemType::Column, 0, shape, None);
            }
        }
    }
    for (&(lo, hi), &top) in spaces.iter().zip(&tops) {
        if lo[1] != hall[0] {
            m.furniture(lo, hi);
            if top == h {
                // A pipe and a duct below the slab.
                let y = lo[1] + (hi[1] - lo[1]) * 0.3;
                let duct = Solid::block([lo[0], y, h - 0.6], [hi[0], y + 0.5, h - 0.25]);
                m.place(&[duct], [175, 180, 184]);
                let pipe = Solid::tube([lo[0], y + 0.8, h - 0.3], [hi[0], y + 0.8, h - 0.3], 0.057);
                m.place(&[pipe], [165, 60, 45]);
            }
        }
    }
    let mut stations = vec![];
    for &(lo, hi) in &spaces {
        let wanted = 1 + ((hi[0] - lo[0]) * (hi[1] - lo[1]) / 16.0) as usize;
        m.stand(lo, hi, wanted.min(5), &mut stations);
    }
    if m.chance(0.5) {
        // Around the building.
        for x in [0.25, 0.75] {
            stations.push([l * x, -5.0, EYE_M - 0.15]);
            stations.push([l * x, w + 5.0, EYE_M - 0.15]);
        }
    }
    let lo = [-YARD, -YARD, -1.0];
    let scene = Scene::new(m.items, lo, [far[0], far[1], h + 1.0]);
    mark_unseen(&mut m.b, &scene, &stations);
    m.b.zones = stations
        .iter()
        .map(|s| Zone::spot([s[0], s[1], s[2] - EYE_M]))
        .collect();
    m.b.scene = Some(scene);
    m.b
}

/// Notes which stretches of each wall no scanner could see, and which of its
/// sides were mostly seen. Drops doors, windows and columns nobody saw.
fn mark_unseen(b: &mut Building, scene: &Scene, stations: &[V3]) {
    const STEP: f64 = 0.05;
    const MIN_GAP: f64 = 0.15;
    const HEIGHTS: usize = 8;
    let sees = |p: V3, n: V3| stations.iter().any(|s| scene.sees(*s, p, n));
    // Seen in at least this share of places.
    let face = |p: V3, n: V3, low: f64, high: f64| {
        let z = |i: usize| low + (high - low) * (i as f64 + 0.5) / HEIGHTS as f64;
        let seen = (0..HEIGHTS).filter(|&i| sees([p[0], p[1], z(i)], n));
        3 * seen.count() >= HEIGHTS
    };
    for e in &mut b.truth.elements {
        let Shape::Box {
            start,
            end,
            width,
            height,
            ..
        } = e.shape
        else {
            continue;
        };
        if e.class == ItemType::Column {
            continue;
        }
        let long = (end[0] - start[0]).hypot(end[1] - start[1]);
        let axis = [(end[0] - start[0]) / long, (end[1] - start[1]) / long, 0.0];
        let left = cross(UP, axis);
        let (low, high) = (start[2] - height / 2.0, start[2] + height / 2.0);
        let steps = (long / STEP).ceil() as usize;
        let mut count = [0usize; 2];
        let mut gaps: Vec<[f64; 2]> = vec![];
        for k in 0..steps {
            let (from, to) = (k as f64 * STEP, ((k + 1) as f64 * STEP).min(long));
            let at = add(start, mul(axis, (from + to) / 2.0));
            let sides = [1.0, -1.0].map(|s| {
                let out = mul(left, s);
                face(add(at, mul(out, width / 2.0)), out, low, high)
            });
            for (n, seen) in count.iter_mut().zip(sides) {
                *n += usize::from(seen);
            }
            if sides == [false; 2] {
                match gaps.last_mut() {
                    Some(g) if g[1] >= from - 1e-9 => g[1] = to,
                    _ => gaps.push([from, to]),
                }
            }
        }
        if e.class != ItemType::Wall {
            // Behind furniture there is nothing to find.
            if 3 * count[0].max(count[1]) < 2 * steps {
                e.unseen = vec![[0.0, long]];
            }
            continue;
        }
        gaps.retain(|g| g[1] - g[0] >= MIN_GAP);
        e.unseen = gaps;
        let names = ["left", "right"].into_iter().zip(count);
        let seen = names.filter(|(_, n)| 2 * n > steps);
        e.observed_faces = Some(seen.map(|(s, _)| s.to_string()).collect());
    }
}
