//! Made-up garages and plant halls that differ per seed, to test how beams,
//! sprinklers, stairs, railings, equipment and parking spaces are found.
//!
//! They hold what makes these hard to find: worn paint, walkway lines that are
//! no parking spaces, wheel stops, parked cars, clamps and smoke detectors
//! next to sprinklers, benches and goods next to machines.

use crate::elements::{Shape, Slab};
use crate::geom::{add, cross, length, mul, sub, V3};
use crate::items::ItemType;
use crate::rays::{Item, Solid};
use crate::rng::Rng;
use crate::synth::Building;
use crate::synth_rooms::{finish_with, Room, CLEARANCE};
use crate::synth_services::{boxed, line};

const UP: V3 = [0.0, 0.0, 1.0];
const CONCRETE: [u8; 3] = [150, 148, 142];
const STEEL: [u8; 3] = [128, 128, 132];
const YELLOW: [u8; 3] = [222, 184, 52];
const WHITE: [u8; 3] = [236, 236, 230];

/// A place on the floor with a direction, for things that stand anywhere.
#[derive(Clone, Copy)]
struct Spot {
    at: V3,
    /// Level directions: ahead, and to the left of it.
    ahead: V3,
    left: V3,
}

impl Spot {
    fn new(at: V3, turn: f64) -> Self {
        let ahead = [turn.cos(), turn.sin(), 0.0];
        Self {
            at,
            ahead,
            left: cross(UP, ahead),
        }
    }

    fn p(&self, a: f64, l: f64, z: f64) -> V3 {
        let flat = add(mul(self.ahead, a), mul(self.left, l));
        add(self.at, add(flat, [0.0, 0.0, z]))
    }

    /// A box between distances ahead, to the left and up.
    fn block(&self, a: [f64; 2], l: [f64; 2], z: [f64; 2]) -> Solid {
        let mid = |r: [f64; 2]| (r[0] + r[1]) / 2.0;
        let half = |r: [f64; 2]| (r[1] - r[0]) / 2.0;
        Solid::Block {
            center: self.p(mid(a), mid(l), mid(z)),
            axes: [self.ahead, self.left, UP],
            half: [half(a), half(l), half(z)],
        }
    }

    /// The same as an upright element.
    fn stands(&self, a: [f64; 2], l: [f64; 2], z: [f64; 2]) -> Shape {
        let mid = |r: [f64; 2]| (r[0] + r[1]) / 2.0;
        Shape::Box {
            start: self.p(mid(a), mid(l), z[0]),
            end: self.p(mid(a), mid(l), z[1]),
            width: a[1] - a[0],
            height: l[1] - l[0],
            up: self.left,
        }
    }
}

impl Room {
    fn paint(&mut self, solid: Solid, rgb: [u8; 3], wear: f64) {
        let mix = |a: u8, b: u8| (f64::from(a) * (1.0 - wear) + f64::from(b) * wear) as u8;
        self.items.push(Item {
            solid,
            rgb: [0, 1, 2].map(|i| mix(rgb[i], CONCRETE[i])),
            intensity: (55_000.0 - 22_000.0 * wear) as u16,
            uneven_m: 0.0,
        });
    }

    /// A painted line, in pieces of which some are worn off.
    fn stripe(&mut self, from: V3, to: V3, wide: f64, rgb: [u8; 3], worn: f64) {
        const PIECE: f64 = 0.2;
        let run = sub(to, from);
        let long = length(run);
        let n = (long / PIECE).ceil().max(1.0) as usize;
        let at = |k: usize| add(from, add(mul(run, k as f64 / n as f64), [0.0, 0.0, -0.004]));
        for k in 0..n {
            if self.chance(0.12 * worn) {
                continue;
            }
            let wear = self.between(0.0, worn);
            self.paint(Solid::bar(at(k), at(k + 1), wide, 0.0092), rgb, wear);
        }
    }

    /// A row of parking spaces along the wall at the end of y.
    fn parking(&mut self) -> Solid {
        let [l, w, _] = self.size;
        let wide = self.between(2.4, 2.9);
        let deep = self.between(4.9, 5.6);
        let slant = if self.chance(0.3) {
            self.between(0.9, 1.25)
        } else {
            std::f64::consts::FRAC_PI_2
        };
        let line = self.between(0.08, 0.12);
        let rgb = if self.chance(0.7) { WHITE } else { YELLOW };
        let worn = self.between(0.1, 0.65);
        // Along the wall, and from the wall to the lane.
        let step = wide / slant.sin();
        let out = [-deep / slant.tan(), -deep, 0.0];
        let first = 0.6 + (-out[0]).max(0.0);
        let n = (((l - first - 0.6) / step) as usize).min(8);
        let y = w - 0.12;
        let head = |k: f64| [first + k * step, y, 0.0];
        let aisle = self
            .chance(0.5)
            .then(|| 1 + self.rng.below(n as u64 - 2) as usize);
        for k in 0..=n {
            self.stripe(head(k as f64), add(head(k as f64), out), line, rgb, worn);
        }
        if self.chance(0.5) {
            self.stripe(head(0.0), head(n as f64), line, rgb, worn);
        }
        for k in 0..n {
            let (a, b) = (head(k as f64), head(k as f64 + 1.0));
            if aisle == Some(k) {
                // Hatched: nobody parks here.
                let mut t = 0.12;
                while t < 0.95 {
                    let from = add(a, mul(out, t));
                    let to = add(b, mul(out, (t - 0.2).max(0.02)));
                    self.stripe(from, to, line, rgb, worn);
                    t += 0.16;
                }
                continue;
            }
            let corners = [a, add(a, out), add(b, out), b].map(|p| [p[0], p[1]]);
            let slab = Slab {
                outline: corners.to_vec(),
                holes: vec![],
                top: 0.0,
                thickness: 0.005,
                relief: None,
                under: None,
            };
            self.know(ItemType::ParkingSpace, None, Shape::Slab(slab));
            let middle = add(mul(add(a, b), 0.5), mul(out, 0.5));
            let turn = out[1].atan2(out[0]);
            if self.chance(0.6) {
                let stop = Spot::new(add(mul(add(a, b), 0.5), mul(out, 0.11)), turn);
                self.put(
                    stop.block([-0.07, 0.07], [-0.9, 0.9], [0.0, 0.12]),
                    CONCRETE,
                );
            }
            if self.chance(0.35) {
                self.car(Spot::new(middle, turn));
            }
        }
        // Nothing else stands there.
        let zone = Solid::block([0.0, w - deep - 0.4, 0.0], [l, w, 2.0]);
        self.take(&[zone]);
        zone
    }

    fn car(&mut self, s: Spot) {
        let long = self.between(4.1, 4.9);
        let wide = self.between(1.75, 1.95);
        let (hood, roof) = (self.between(0.85, 1.05), self.between(1.42, 1.8));
        let rgb = [[190, 30, 34], [225, 225, 228], [38, 40, 46], [70, 100, 150]]
            [self.rng.below(4) as usize];
        let (a, l) = (long / 2.0, wide / 2.0);
        self.put(s.block([-a, a], [-l, l], [0.28, hood]), rgb);
        self.put(
            s.block([-0.5 * a, 0.62 * a], [-l + 0.12, l - 0.12], [hood, roof]),
            [52, 56, 64],
        );
        for (x, y) in [(-0.6, -1.0), (-0.6, 1.0), (0.6, -1.0), (0.6, 1.0)] {
            let c = |out: f64| s.p(x * a, y * (l - out), 0.33);
            self.put(Solid::tube(c(0.22), c(-0.01), 0.33), [30, 30, 32]);
        }
        self.take(&[s.block([-a, a], [-l, l], [0.0, roof])]);
        let shape = s.stands([-a, a], [-l, l], [0.0, roof]);
        self.know(ItemType::Vehicle, Some("car"), shape);
    }

    /// Lines on the floor that are no parking spaces.
    fn walkways(&mut self) {
        let [l, w, _] = self.size;
        let y = self.between(1.2, w * 0.35);
        for off in [0.0, 1.25] {
            self.stripe(
                [0.4, y + off, 0.0],
                [l - 0.4, y + off, 0.0],
                0.075,
                YELLOW,
                0.4,
            );
        }
        let (x, y) = (self.between(1.0, l - 3.0), self.between(0.4, w * 0.4));
        let (a, b) = ([x, y, 0.0], [x + 1.5, y + 1.2, 0.0]);
        for (p, q) in [
            (a, [b[0], a[1], 0.0]),
            ([b[0], a[1], 0.0], b),
            (b, [a[0], b[1], 0.0]),
            ([a[0], b[1], 0.0], a),
        ] {
            self.stripe(p, q, 0.05, YELLOW, 0.3);
        }
    }

    /// Beams along y, and often columns under them. Returns their places.
    fn beams(&mut self) -> Vec<f64> {
        let [l, w, h] = self.size;
        let steel = self.chance(0.5);
        let deep = if steel {
            self.between(0.2, 0.62)
        } else {
            self.between(0.3, 0.7)
        };
        let half = if steel {
            self.between(0.07, 0.15)
        } else {
            self.between(0.125, 0.3)
        };
        let (flange, web) = (self.between(0.011, 0.022), self.between(0.007, 0.013));
        let step = self.between(3.4, 6.2);
        self.clear = h - deep;
        let mut found = vec![];
        let mut x = self.between(1.2, step);
        while x < l - 0.6 {
            let bar = |half: f64, z0: f64, z1: f64| {
                Solid::block([x - half, 0.0, h - z0], [x + half, w, h - z1])
            };
            let parts = if steel {
                vec![
                    bar(half, deep, deep - flange),
                    bar(web / 2.0, deep, 0.0),
                    bar(half, flange, 0.0),
                ]
            } else {
                vec![bar(half, deep, 0.0)]
            };
            self.take(&parts);
            let rgb = if steel {
                [140, 92, 74]
            } else {
                [178, 176, 170]
            };
            for p in parts {
                self.put(p, rgb);
            }
            let (a, b) = ([x, 0.0, h - deep / 2.0], [x, w, h - deep / 2.0]);
            let kind = if steel { "steel" } else { "concrete" };
            self.know(ItemType::Beam, Some(kind), boxed(a, b, 2.0 * half, deep));
            if self.chance(0.6) {
                let y = self.between(0.3, 0.5) * w;
                let r = 0.2;
                let c = if steel {
                    Solid::block([x - 0.1, y - 0.1, 0.0], [x + 0.1, y + 0.1, h - deep])
                } else {
                    Solid::tube([x, y, 0.0], [x, y, h - deep], r)
                };
                self.place(&[c], CONCRETE);
            }
            found.push(x);
            x += step;
        }
        found
    }

    /// A main with branches and their heads.
    fn sprinklers(&mut self, beams: &[f64]) {
        const OD: [f64; 4] = [0.0334, 0.0422, 0.0483, 0.0603];
        let [l, w, h] = self.size;
        let red = self.chance(0.4);
        let rgb = if red { [176, 34, 30] } else { [122, 118, 112] };
        let hung = beams.is_empty() && self.chance(0.5) || self.chance(0.3);
        // Between the beams, or under them.
        let deep = h - self.clear;
        let drop = if hung {
            self.between(0.3, 0.6)
        } else {
            self.between(0.16, 0.24)
        };
        let z = if deep > 0.05 && self.chance(0.4) {
            self.clear - drop
        } else {
            h - drop
        };
        let main = z.min(self.clear) - self.between(0.2, 0.35);
        let r = 0.0889 / 2.0;
        let y = self.between(0.5, 0.9);
        if !self.round_run(&[[0.0, y, main], [l, y, main]], r, 0.2, ItemType::Pipe, rgb) {
            return;
        }
        let between = |a: f64, b: f64| (a + b) / 2.0;
        let mut lines: Vec<f64> = match beams {
            [] => vec![],
            [first, ..] => std::iter::once(0.0)
                .chain(beams.iter().copied())
                .zip(beams.iter().copied().chain([l]))
                .map(|(a, b)| between(a, b))
                .filter(|x| (x - first).abs() > 0.6)
                .collect(),
        };
        if lines.is_empty() {
            let step = self.between(2.8, 4.2);
            let mut x = self.between(1.0, 2.0);
            while x < l - 0.6 {
                lines.push(x);
                x += step;
            }
        }
        let od = OD[self.rng.below(4) as usize];
        let every = self.between(2.4, 3.9);
        let first = y + self.between(0.5, 1.4);
        for x in lines {
            // Up from the main, and along the bay.
            let foot = [x, y, main + r + 0.002];
            let path = [foot, [x, y, z], [x, w - 0.3, z]];
            let bend = if z - foot[2] > 0.25 { 0.06 } else { 0.05 };
            // The main itself is in the way at the foot.
            if !self.round_branch(&path, od / 2.0, bend, rgb) {
                continue;
            }
            let mut t = first;
            while t < w - 0.5 {
                self.head([x, t, z], od / 2.0, hung);
                t += every;
            }
        }
    }

    /// A sprinkler on or under a pipe.
    fn head(&mut self, on: V3, r: f64, hung: bool) {
        const BRASS: [u8; 3] = [176, 142, 82];
        let s = if hung { -1.0 } else { 1.0 };
        let at = |x: f64, d: f64| [on[0] + x, on[1], on[2] + s * (r - 0.004 + d)];
        self.put(Solid::tube(at(0.0, 0.0), at(0.0, 0.026), 0.0125), BRASS);
        for x in [-0.012, 0.012] {
            self.put(Solid::tube(at(x, 0.026), at(x, 0.058), 0.0025), BRASS);
        }
        self.put(Solid::tube(at(0.0, 0.034), at(0.0, 0.05), 0.004), BRASS);
        self.put(Solid::tube(at(0.0, 0.058), at(0.0, 0.061), 0.016), BRASS);
        let kind = if hung { "pendent" } else { "upright" };
        let shape = line(at(0.0, 0.004), at(0.0, 0.061), 0.016);
        self.know(ItemType::Sprinkler, Some(kind), shape);
    }

    /// Boxes on the slab and smoke detectors, which are no sprinklers.
    fn ceiling_things(&mut self) {
        let [l, w, h] = self.size;
        for k in 0..6 {
            let (x, y) = (self.between(1.0, l - 1.0), self.between(1.0, w - 1.0));
            let thing = if k % 2 == 0 {
                Solid::block([x - 0.05, y - 0.05, h - 0.054], [x + 0.05, y + 0.05, h])
            } else {
                Solid::tube([x, y, h - 0.05], [x, y, h], 0.055)
            };
            self.place(&[thing], [225, 225, 220]);
        }
    }

    /// Conduits to a pull box at the slab or on a wall.
    fn pull_box(&mut self) {
        let [l, _, _] = self.size;
        let half = [self.between(0.1, 0.3), self.between(0.1, 0.25)];
        let deep = self.between(0.1, 0.2);
        let (x, z) = (self.between(1.5, l - 1.5), self.between(1.6, 2.8));
        let lo = [x - half[0], 0.0, z - half[1]];
        let hi = [x + half[0], deep, z + half[1]];
        let r = 0.0295 / 2.0;
        let y = deep / 2.0;
        let runs = [
            Solid::tube([0.0, y, z], [lo[0], y, z], r),
            Solid::tube([hi[0], y, z], [(hi[0] + 4.0).min(l), y, z], r),
        ];
        let block = Solid::block(lo, hi);
        if !self.is_free(&[block, runs[0], runs[1]], CLEARANCE) {
            return;
        }
        self.place(&[block], [158, 160, 162]);
        for (run, a, b) in [
            (runs[0], 0.0, lo[0]),
            (runs[1], hi[0], (hi[0] + 4.0).min(l)),
        ] {
            self.take(&[run]);
            self.put(run, STEEL);
            self.know(ItemType::Conduit, None, line([a, y, z], [b, y, z], r));
        }
        let shape = Shape::Box {
            start: [x, y, lo[2]],
            end: [x, y, hi[2]],
            width: 2.0 * half[0],
            height: deep,
            up: [0.0, 1.0, 0.0],
        };
        self.know(ItemType::Equipment, Some("pull box"), shape);
    }

    /// A round or square bar of a railing.
    fn rail(&mut self, a: V3, b: V3, r: f64, square: bool, rgb: [u8; 3]) {
        let shape = if square {
            self.put(Solid::bar(a, b, 2.0 * r, 2.0 * r), rgb);
            boxed(a, b, 2.0 * r, 2.0 * r)
        } else {
            self.put(Solid::tube(a, b, r), rgb);
            line(a, b, r)
        };
        self.know(ItemType::Railing, None, shape);
    }

    /// Rails and posts from one place to another. They may go up a stair:
    /// the heights are those of the floor or of the edges of the steps.
    fn guard(&mut self, a: V3, b: V3, r: f64, square: bool, rgb: [u8; 3], high: f64) {
        let run = sub(b, a);
        let long = length(run);
        let lift = |p: V3, z: f64| add(p, [0.0, 0.0, z]);
        self.rail(lift(a, high), lift(b, high), r, square, rgb);
        self.rail(lift(a, high * 0.5), lift(b, high * 0.5), r, square, rgb);
        let n = (long / 1.7).ceil().max(1.0) as usize;
        for k in 0..=n {
            let p = add(a, mul(run, k as f64 / n as f64));
            self.rail(p, lift(p, high), r, square, rgb);
        }
    }

    /// A stair up to a platform, both with railings.
    fn stair(&mut self) {
        let [l, w, _] = self.size;
        let steel = self.chance(0.6);
        let (rise, run) = (self.between(0.15, 0.2), self.between(0.26, 0.31));
        let wide = self.between(0.85, 1.4);
        let most = ((self.clear - 2.3) / rise) as u64;
        let n = 4 + self.rng.below(most.clamp(5, 12) - 4) as usize;
        let top = n as f64 * rise;
        let long = (n - 1) as f64 * run;
        let deck = [self.between(1.3, 2.4), wide + 0.1];
        let turn = f64::from(self.rng.below(4) as u32) * std::f64::consts::FRAC_PI_2;
        let mut place = None;
        for _ in 0..60 {
            let at = [self.between(0.3, l - 0.3), self.between(0.3, w - 0.3), 0.0];
            let s = Spot::new(at, turn);
            let across = [-wide / 2.0 - 0.1, wide / 2.0 + 0.1];
            let whole = s.block([-0.8, long + deck[0]], across, [0.0, top + 1.2]);
            let (lo, hi) = whole.bounds();
            let inside = lo[0] > 0.1 && lo[1] > 0.1 && hi[0] < l - 0.1 && hi[1] < w - 0.1;
            if inside && self.is_free(&[whole], CLEARANCE) {
                place = Some((s, whole));
                break;
            }
        }
        let Some((s, whole)) = place else {
            return;
        };
        self.take(&[whole]);
        let half = wide / 2.0;
        let rgb = if steel { [96, 98, 104] } else { CONCRETE };
        for k in 1..n {
            let z = k as f64 * rise;
            let a = [(k - 1) as f64 * run, k as f64 * run];
            let thick = if steel { 0.035 } else { z };
            // The next step covers the back of a closed one.
            let back = if steel { a[1] + 0.02 } else { a[1] };
            self.put(s.block([a[0], back], [-half, half], [z - thick, z]), rgb);
            let c = a[0] + (back - a[0]) / 2.0;
            let shape = boxed(
                s.p(c, -half, z - thick / 2.0),
                s.p(c, half, z - thick / 2.0),
                back - a[0],
                thick,
            );
            self.know(ItemType::Stair, Some("step"), shape);
        }
        let ends = [long, long + deck[0]];
        let under = if steel { 0.12 } else { top };
        let d = deck[1] / 2.0;
        self.put(s.block(ends, [-d, d], [top - under, top]), rgb);
        let kind = Some("landing");
        let middle = top - under / 2.0;
        let shape = boxed(
            s.p(ends[0], 0.0, middle),
            s.p(ends[1], 0.0, middle),
            2.0 * d,
            under,
        );
        self.know(ItemType::Stair, kind, shape);
        if steel {
            for (a, e) in [
                (ends[0] + 0.05, -1.0),
                (ends[0] + 0.05, 1.0),
                (ends[1] - 0.05, -1.0),
            ] {
                let foot = s.p(a, e * (d - 0.05), 0.0);
                self.put(
                    Solid::tube(foot, add(foot, mul(UP, top - under)), 0.04),
                    rgb,
                );
            }
            for e in [-1.0, 1.0] {
                let side = |a: f64, z: f64| s.p(a, e * (half + 0.006), z);
                let bar = Solid::bar(side(0.0, 0.05), side(long, top - 0.13), 0.01, 0.2);
                self.put(bar, rgb);
            }
        }
        let square = self.chance(0.3);
        let r = [0.0168, 0.0211, 0.0241][self.rng.below(3) as usize];
        let color = if self.chance(0.6) {
            YELLOW
        } else {
            [92, 92, 96]
        };
        let high = self.between(0.9, 1.0);
        for e in [-1.0, 1.0] {
            let side = |a: f64, z: f64| s.p(a, e * (half + 0.05), z);
            self.guard(
                side(0.12, rise),
                side(long + 0.02, top),
                r,
                square,
                color,
                high,
            );
            let edge = |a: f64| s.p(a, e * (d - 0.03), top);
            self.guard(
                edge(long + 0.12),
                edge(ends[1] - 0.04),
                r,
                square,
                color,
                1.07,
            );
        }
        let end = |l: f64| s.p(ends[1] - 0.04, l, top);
        self.guard(end(-d + 0.09), end(d - 0.09), r, square, color, 1.07);
    }

    /// A guard rail that stands on the floor by itself.
    fn free_guard(&mut self) {
        let [l, w, _] = self.size;
        let long = self.between(2.0, 6.0);
        let (x, y) = (
            self.between(0.5, l - 0.5 - long),
            self.between(0.6, w - 0.6),
        );
        let (a, b) = ([x, y, 0.0], [x + long, y, 0.0]);
        let whole = Solid::block([x, y - 0.05, 0.0], [x + long, y + 0.05, 1.12]);
        if !self.is_free(&[whole], 0.3) {
            return;
        }
        self.take(&[whole]);
        let (r, square) = (
            [0.0211, 0.0241, 0.03][self.rng.below(3) as usize],
            self.chance(0.4),
        );
        self.guard(a, b, r, square, YELLOW, 1.05);
    }

    /// A handrail on brackets along the wall at y = 0.
    fn wall_rail(&mut self) {
        let long = self.between(2.0, 5.0);
        let x = self.between(0.5, self.size[0] - 0.5 - long);
        let whole = Solid::block([x, 0.0, 0.8], [x + long, 0.12, 1.0]);
        if !self.is_free(&[whole], 0.05) {
            return;
        }
        self.take(&[whole]);
        let p = |u: f64, y: f64| [x + u, y, 0.9];
        self.rail(p(0.0, 0.08), p(long, 0.08), 0.0191, false, [150, 150, 154]);
        let mut u = 0.2;
        while u < long {
            self.put(
                Solid::tube(add(p(u, 0.0), [0.0, 0.0, -0.05]), p(u, 0.08), 0.006),
                STEEL,
            );
            u += 1.1;
        }
    }

    /// Finds room for something that stands on the floor, and builds it.
    fn room_for(&mut self, half: [f64; 2], high: f64) -> Option<Spot> {
        let [l, w, _] = self.size;
        for _ in 0..40 {
            let at = [self.between(0.2, l - 0.2), self.between(0.2, w - 0.2), 0.0];
            let quarter = f64::from(self.rng.below(4) as u32) * std::f64::consts::FRAC_PI_2;
            let turn = if self.chance(0.2) {
                self.between(0.0, 6.2)
            } else {
                quarter
            };
            let s = Spot::new(at, turn);
            let whole = s.block([-half[0], half[0]], [-half[1], half[1]], [0.0, high]);
            let (lo, hi) = whole.bounds();
            let inside = lo[0] > 0.05 && lo[1] > 0.05 && hi[0] < l - 0.05 && hi[1] < w - 0.05;
            if inside && self.is_free(&[whole], 0.25) {
                self.take(&[whole]);
                return Some(s);
            }
        }
        None
    }

    /// A frame with a housing, a drum and a control panel on it.
    fn machine(&mut self) {
        let half = [self.between(0.7, 1.6), self.between(0.4, 0.8)];
        let high = self.between(1.2, 2.2);
        let Some(s) = self.room_for(half, high) else {
            return;
        };
        let rgb = [[118, 132, 128], [150, 154, 158], [60, 92, 140]][self.rng.below(3) as usize];
        let [a, b] = half;
        let body = self.between(0.45, 0.7) * high;
        self.put(s.block([-a, a], [-b, b], [0.08, body]), rgb);
        self.put(
            s.block([-a, -0.35 * a], [-0.8 * b, 0.8 * b], [body, high]),
            rgb,
        );
        let r = (0.3 * b).min((high - body) * 0.45);
        self.put(
            Solid::tube(
                s.p(-0.35 * a, 0.0, body + r),
                s.p(0.8 * a, 0.0, body + r),
                r,
            ),
            STEEL,
        );
        for (i, j) in [(-0.9, -0.9), (-0.9, 0.9), (0.9, -0.9), (0.9, 0.9)] {
            let foot = s.p(i * a, j * b, 0.0);
            self.put(Solid::tube(foot, add(foot, [0.0, 0.0, 0.08]), 0.03), STEEL);
        }
        let shape = s.stands([-a, a], [-b, b], [0.0, high]);
        self.know(ItemType::Equipment, Some("machine"), shape);
        self.details(|| {
            vec![
                ("housing", s.stands([-a, a], [-b, b], [0.08, body])),
                (
                    "cabinet",
                    s.stands([-a, -0.35 * a], [-0.8 * b, 0.8 * b], [body, high]),
                ),
                (
                    "drum",
                    line(
                        s.p(-0.35 * a, 0.0, body + r),
                        s.p(0.8 * a, 0.0, body + r),
                        r,
                    ),
                ),
            ]
        });
    }

    fn cabinet(&mut self) {
        let half = [self.between(0.3, 1.0), self.between(0.25, 0.5)];
        let high = self.between(1.0, 2.2);
        if let Some(s) = self.room_for(half, high) {
            let [a, b] = half;
            self.put(s.block([-a, a], [-b, b], [0.0, high]), [168, 170, 168]);
            let shape = s.stands([-a, a], [-b, b], [0.0, high]);
            self.know(ItemType::Equipment, Some("cabinet"), shape);
        }
    }

    /// A tank on legs, or right on the floor.
    fn tank(&mut self) {
        let r = self.between(0.3, 0.75);
        let high = self.between(1.3, 2.6);
        let Some(s) = self.room_for([r, r], high) else {
            return;
        };
        let legs = if self.chance(0.5) { 0.35 } else { 0.0 };
        self.put(
            Solid::tube(s.p(0.0, 0.0, legs), s.p(0.0, 0.0, high), r),
            [196, 198, 200],
        );
        if legs > 0.0 {
            for k in 0..3 {
                let t = f64::from(k) * std::f64::consts::TAU / 3.0;
                let foot = s.p(0.85 * r * t.cos(), 0.85 * r * t.sin(), 0.0);
                self.put(Solid::tube(foot, add(foot, [0.0, 0.0, legs]), 0.03), STEEL);
            }
        }
        let shape = line(s.p(0.0, 0.0, 0.0), s.p(0.0, 0.0, high), r);
        self.know(ItemType::Equipment, Some("tank"), shape);
    }

    /// Uprights, shelves and goods.
    fn pallet_rack(&mut self) {
        let (bay, bays) = (self.between(2.0, 2.7), 1 + self.rng.below(2) as usize);
        let half = [bay * bays as f64 / 2.0 + 0.04, 0.5];
        let high = self.between(2.2, (self.clear - 0.3).min(3.4));
        let Some(s) = self.room_for(half, high) else {
            return;
        };
        for k in 0..=bays {
            let x = -half[0] + 0.04 + k as f64 * bay;
            for y in [-0.46, 0.46] {
                self.put(
                    s.block([x - 0.04, x + 0.04], [y - 0.04, y + 0.04], [0.0, high]),
                    [40, 82, 150],
                );
            }
            self.put(
                s.block([x - 0.02, x + 0.02], [-0.46, 0.46], [0.5, 0.54]),
                [40, 82, 150],
            );
        }
        let mut z = 0.15;
        while z < high - 0.4 {
            for y in [-0.46, 0.46] {
                self.put(
                    s.block([-half[0], half[0]], [y - 0.025, y + 0.025], [z, z + 0.1]),
                    [214, 112, 36],
                );
            }
            for k in 0..2 * bays {
                if self.chance(0.7) {
                    let x = -half[0] + 0.1 + k as f64 * bay / 2.0;
                    let top = z + 0.1 + self.between(0.3, 0.7);
                    let long = self.between(0.7, bay / 2.0 - 0.1);
                    self.put(
                        s.block([x, x + long], [-0.42, 0.42], [z + 0.1, top.min(high)]),
                        [176, 142, 100],
                    );
                }
            }
            z += self.between(1.0, 1.4);
        }
        let shape = s.stands([-half[0], half[0]], [-0.5, 0.5], [0.0, high]);
        self.know(ItemType::Equipment, Some("rack"), shape);
    }

    /// Panels side by side on the wall at x = 0.
    fn panels(&mut self) {
        let mut y = self.between(0.8, self.size[1] * 0.4);
        for _ in 0..1 + self.rng.below(3) {
            let (wide, deep) = (self.between(0.4, 0.9), self.between(0.12, 0.25));
            let z = [self.between(0.5, 1.1), self.between(1.7, 2.1)];
            let block = Solid::block([0.0, y, z[0]], [deep, y + wide, z[1]]);
            if self.place(&[block], [152, 156, 160]) {
                let at = [deep / 2.0, y + wide / 2.0];
                let shape = Shape::Box {
                    start: [at[0], at[1], z[0]],
                    end: [at[0], at[1], z[1]],
                    width: wide,
                    height: deep,
                    up: [1.0, 0.0, 0.0],
                };
                self.know(ItemType::Equipment, Some("electrical panel"), shape);
            }
            y += wide + self.between(0.08, 0.3);
        }
    }

    /// A table and some loose things. Nobody models these.
    fn loose(&mut self) {
        let half = [self.between(0.6, 1.0), self.between(0.35, 0.5)];
        if let Some(s) = self.room_for(half, 1.0) {
            let [a, b] = half;
            self.put(s.block([-a, a], [-b, b], [0.86, 0.9]), [160, 120, 80]);
            for (i, j) in [(-1.0, -1.0), (-1.0, 1.0), (1.0, -1.0), (1.0, 1.0)] {
                let c = [i * (a - 0.04), j * (b - 0.04)];
                self.put(
                    s.block(
                        [c[0] - 0.02, c[0] + 0.02],
                        [c[1] - 0.02, c[1] + 0.02],
                        [0.0, 0.86],
                    ),
                    STEEL,
                );
            }
            self.know(
                ItemType::Furniture,
                Some("table"),
                s.stands([-a, a], [-b, b], [0.0, 0.9]),
            );
        }
        for _ in 0..3 {
            let half = [self.between(0.1, 0.25), self.between(0.1, 0.25)];
            let high = self.between(0.15, 0.45);
            if let Some(s) = self.room_for(half, high) {
                let [a, b] = half;
                self.put(s.block([-a, a], [-b, b], [0.0, high]), [176, 142, 100]);
            }
        }
    }
}

pub(crate) fn hall(seed: u64, world_offset: V3, detailed: bool) -> Building {
    let mut rng = Rng::stream(seed, 83, 0);
    let mut between = |lo: f64, hi: f64| lo + rng.unit() * (hi - lo);
    let size = [between(16.0, 24.0), between(13.0, 17.0), between(4.0, 5.8)];
    let mut m = Room::new(rng, size, world_offset);
    m.detailed = detailed;
    let [l, w, h] = size;
    for (lo, hi, rgb) in [
        ([-0.3, -0.3, -0.3], [l + 0.3, w + 0.3, 0.0], CONCRETE),
        (
            [-0.3, -0.3, h],
            [l + 0.3, w + 0.3, h + 0.3],
            [190, 190, 186],
        ),
        ([-0.3, -0.3, 0.0], [0.0, w + 0.3, h], [225, 225, 220]),
        ([l, -0.3, 0.0], [l + 0.3, w + 0.3, h], [225, 225, 220]),
        ([-0.3, -0.3, 0.0], [l + 0.3, 0.0, h], [225, 225, 220]),
        ([-0.3, w, 0.0], [l + 0.3, w + 0.3, h], [225, 225, 220]),
    ] {
        m.put(Solid::block(lo, hi), rgb);
    }
    let beams = if m.chance(0.75) { m.beams() } else { vec![] };
    let zone = m.parking();
    m.walkways();
    m.sprinklers(&beams);
    m.ceiling_things();
    m.panels();
    m.pull_box();
    m.wall_rail();
    m.stair();
    m.free_guard();
    m.pallet_rack();
    m.machine();
    m.machine();
    m.tank();
    m.cabinet();
    m.cabinet();
    m.loose();
    // Scanners may stand between the cars.
    m.release(&zone);
    let count = 6 + m.rng.below(3) as usize;
    finish_with(m, count)
}
