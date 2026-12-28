//! Made-up rooms with ductwork that differ per seed, to test how ducts are
//! found and told from pipes.
//!
//! They hold what makes ducts hard to find: insulation with round corners,
//! seams, hangers, reducers, sides that nobody could see, and boxes that are
//! not ducts, such as beams, soffits, cabinets, low walls and cable trays.

use crate::elements::Shape;
use crate::geom::{across, add, length, mul, sub, unit, V3};
use crate::items::ItemType;
use crate::rays::Solid;
use crate::rng::Rng;
use crate::synth::Building;
use crate::synth_rooms::{finish, Room, CLEARANCE};

const METAL: [u8; 3] = [175, 180, 184];
const WRAP: [u8; 3] = [205, 205, 200];
const UP: V3 = [0.0, 0.0, 1.0];
/// Widths and heights of ducts in inches.
const SIZES: [f64; 12] = [
    6.0, 8.0, 10.0, 12.0, 14.0, 16.0, 18.0, 20.0, 24.0, 30.0, 36.0, 48.0,
];
/// Outside diameters of round ducts in inches.
const ROUND: [f64; 9] = [8.0, 10.0, 12.0, 14.0, 16.0, 18.0, 20.0, 24.0, 28.0];

/// How a rectangular duct looks.
#[derive(Clone, Copy)]
struct Look {
    /// Radius of the corners, 0 for bare metal.
    corner: f64,
    rgb: [u8; 3],
    uneven_m: f64,
}

impl Room {
    fn inches(&mut self, sizes: &[f64]) -> f64 {
        sizes[self.rng.below(sizes.len() as u64) as usize] * 0.0254
    }

    /// A straight duct between two points, as the solids it is made of.
    fn box_solids(a: V3, b: V3, w: f64, h: f64, corner: f64) -> Vec<Solid> {
        if corner == 0.0 {
            return vec![Solid::bar(a, b, w, h)];
        }
        let (side, up) = across(unit(sub(b, a)));
        let r = corner;
        let mut all = vec![
            Solid::bar(a, b, w - 2.0 * r, h),
            Solid::bar(a, b, w, h - 2.0 * r),
        ];
        for (x, y) in [(-1.0, -1.0), (-1.0, 1.0), (1.0, -1.0), (1.0, 1.0)] {
            let off = add(mul(side, x * (w / 2.0 - r)), mul(up, y * (h / 2.0 - r)));
            all.push(Solid::tube(add(a, off), add(b, off), r));
        }
        all
    }

    /// Straps or a trapeze under a duct.
    fn hang(&mut self, p: V3, axis: V3, w: f64, h: f64, strap: bool) {
        const STEEL: [u8; 3] = [120, 120, 125];
        let (side, _) = across(axis);
        let half = mul(axis, 0.0125);
        for s in [-1.0, 1.0] {
            let at = add(
                p,
                mul(side, s * (w / 2.0 + if strap { 0.001 } else { 0.03 })),
            );
            let foot = [at[0], at[1], p[2] - h / 2.0];
            let top = [at[0], at[1], self.size[2]];
            if strap {
                // Flat against the side, up to the slab.
                let rod = Solid::Block {
                    center: mul(add(foot, top), 0.5),
                    axes: [axis, side, UP],
                    half: [0.0125, 0.001, (top[2] - foot[2]) / 2.0],
                };
                self.put(rod, STEEL);
            } else {
                self.put(Solid::tube(foot, top, 0.005), STEEL);
            }
        }
        let (thick, wide) = if strap { (0.002, w) } else { (0.041, w + 0.12) };
        let low = [p[0], p[1], p[2] - h / 2.0 - thick / 2.0];
        self.put(
            Solid::bar(sub(low, half), add(low, half), wide, thick),
            STEEL,
        );
    }

    /// Everything on a straight rectangular duct.
    fn dress_duct(&mut self, a: V3, b: V3, w: f64, h: f64, look: Look) {
        let (axis, long) = (unit(sub(b, a)), length(sub(b, a)));
        let at = |t: f64| add(a, mul(axis, t));
        if look.corner == 0.0 {
            let (step, lip) = (self.between(1.0, 1.5), self.between(0.012, 0.035));
            let mut t = step;
            while t < long - 0.1 {
                let ring = Solid::bar(at(t - 0.012), at(t + 0.012), w + 2.0 * lip, h + 2.0 * lip);
                self.put(ring, look.rgb);
                t += step;
            }
        }
        if self.chance(0.8) {
            let strap = self.chance(0.5);
            let mut t = self.between(0.3, 1.0);
            while t < long - 0.1 {
                self.hang(at(t), axis, w, h, strap);
                t += self.between(1.8, 3.0);
            }
        }
        // Branches with a boot on the side, and grilles.
        if self.chance(0.5) {
            let (side, _) = across(axis);
            let out = mul(side, if self.chance(0.5) { 1.0 } else { -1.0 });
            let mut t = self.between(0.8, 2.0);
            while t < long - 0.8 {
                let r = self.between(0.06, 0.12).min(h / 2.0 - 0.01);
                let start = add(at(t), mul(out, w / 2.0));
                let boot = Solid::bar(start, add(start, mul(out, 0.1)), 2.4 * r, 2.0 * r);
                let end = add(start, mul(out, self.between(0.4, 1.2)));
                let branch = Solid::tube(start, end, r);
                if self.is_free(&[branch], CLEARANCE) {
                    self.take(&[branch]);
                    self.put(boot, look.rgb);
                    self.put(branch, METAL);
                    let shape = Shape::Cylinder {
                        start: add(start, mul(out, 0.1)),
                        end,
                        radius: r,
                    };
                    self.b.element(ItemType::Duct, 0, shape, None);
                }
                t += self.between(1.5, 3.0);
            }
        }
    }

    /// One duct run, sometimes with a reducer in the middle.
    fn rect_duct(&mut self) {
        let (mut w, mut h) = (self.inches(&SIZES), self.inches(&SIZES[..9]));
        while w / h > 5.0 || h / w > 2.5 {
            (w, h) = (self.inches(&SIZES), self.inches(&SIZES[..9]));
        }
        let look = if self.chance(0.4) {
            let wrap = 2.0 * [0.025, 0.038, 0.05][self.rng.below(3) as usize];
            (w, h) = (w + wrap, h + wrap);
            Look {
                corner: self.between(0.015, 0.06),
                rgb: WRAP,
                uneven_m: self.between(0.001, 0.005),
            }
        } else {
            Look {
                corner: 0.0,
                rgb: METAL,
                uneven_m: 0.0005,
            }
        };
        let k = self.rng.below(2) as usize;
        let (long, wide) = (self.size[k], self.size[1 - k]);
        let low = self.between(2.1, (self.clear - h - 0.02).max(2.15));
        let c = self.between(w / 2.0 + 0.03, wide - w / 2.0 - 0.03);
        let turn = if self.chance(0.15) {
            self.between(-0.6, 0.6)
        } else {
            0.0
        };
        let (from, to) = if self.chance(0.4) {
            // Ducts do not hang in the air with both ends closed.
            let part = self.between(1.6, long);
            if self.chance(0.5) {
                (0.0, part)
            } else {
                (long - part, long)
            }
        } else {
            (0.0, long)
        };
        let mid = (from + to) / 2.0;
        let z = low + h / 2.0;
        let (s, cos) = turn.sin_cos();
        let p = |u: f64, z: f64| {
            let mut p = [0.0, 0.0, z];
            (p[k], p[1 - k]) = (mid + (u - mid) * cos, c + (u - mid) * s);
            p
        };
        let inside = |q: V3| (0..2).all(|i| q[i] > -0.01 && q[i] < self.size[i] + 0.01);
        if !(inside(p(from, z)) && inside(p(to, z))) {
            return;
        }
        // A reducer keeps the underside level, as is usual.
        let w2 = (w * self.between(0.45, 0.8)).max(0.15);
        let reduced = to - from > 5.0 && self.chance(0.4);
        let mut parts = vec![(p(from, z), p(to, z), w)];
        if reduced {
            let at = self.between(from + 1.8, to - 2.4);
            parts = vec![(p(from, z), p(at, z), w), (p(at + 0.5, z), p(to, z), w2)];
        }
        let mut solids: Vec<Solid> = vec![];
        for &(a, b, w) in &parts {
            solids.extend(Self::box_solids(a, b, w, h, look.corner));
        }
        if let [(_, a, _), (b, _, _)] = parts[..] {
            const STEPS: usize = 25;
            for i in 0..STEPS {
                let on = |i: usize| add(a, mul(sub(b, a), i as f64 / STEPS as f64));
                let w = w + (w2 - w) * (i as f64 + 0.5) / STEPS as f64;
                solids.push(Solid::bar(on(i), on(i + 1), w, h));
            }
        }
        if !self.is_free(&solids, CLEARANCE) {
            return;
        }
        self.take(&solids);
        for s in solids {
            self.put(s, look.rgb);
            if let Some(last) = self.items.last_mut() {
                last.uneven_m = look.uneven_m;
            }
        }
        for (a, b, w) in parts {
            let shape = Shape::Box {
                start: a,
                end: b,
                width: w,
                height: h,
                up: UP,
            };
            self.b.element(ItemType::Duct, 0, shape, None);
            self.dress_duct(a, b, w, h, look);
        }
    }

    /// A round duct with square boots where branches leave.
    fn round_duct(&mut self) {
        let wrapped = self.chance(0.3);
        let d = self.inches(&ROUND) + if wrapped { 0.076 } else { 0.0 };
        let k = self.rng.below(2) as usize;
        let c = self.between(d / 2.0 + 0.05, self.size[1 - k] - d / 2.0 - 0.05);
        let z = self.between(2.3, (self.clear - d - 0.02).max(2.35)) + d / 2.0;
        let long = self.size[k];
        let p = |u: f64| {
            let mut p = [0.0, 0.0, z];
            (p[k], p[1 - k]) = (u, c);
            p
        };
        let to = if self.chance(0.4) {
            self.between(long / 2.0, long)
        } else {
            long
        };
        if !self.place(&[Solid::tube(p(0.0), p(to), d / 2.0)], METAL) {
            return;
        }
        if !wrapped {
            // Spiral pipe has couplings; so do plain round ducts.
            let mut u = self.between(1.0, 3.0);
            while u < to - 0.1 {
                self.put(
                    Solid::tube(p(u - 0.03), p(u + 0.03), d / 2.0 + 0.003),
                    METAL,
                );
                u += 3.0;
            }
        }
        let shape = Shape::Cylinder {
            start: p(0.0),
            end: p(to),
            radius: d / 2.0,
        };
        self.b.element(ItemType::Duct, 0, shape, None);
        let (side, _) = across(unit(sub(p(1.0), p(0.0))));
        let mut u = self.between(0.8, 2.0);
        while u < to - 0.8 {
            for s in [-1.0, 1.0] {
                let r = self.between(0.08, 0.14).min(d / 2.0 - 0.02);
                let start = add(p(u), mul(side, s * d / 4.0));
                let far = add(p(u), mul(side, s * (d / 2.0 + 0.12)));
                let end = add(far, mul(side, s * self.between(0.3, 0.9)));
                if self.is_free(&[Solid::tube(far, end, r)], CLEARANCE) {
                    self.put(Solid::bar(start, far, 2.6 * r, 1.8 * r), METAL);
                    self.put(Solid::tube(far, end, r), METAL);
                    self.take(&[Solid::tube(far, end, r)]);
                    let shape = Shape::Cylinder {
                        start: far,
                        end,
                        radius: r,
                    };
                    self.b.element(ItemType::Duct, 0, shape, None);
                }
            }
            u += self.between(2.0, 4.0);
        }
    }

    /// Boxes along the edges of a room that are not ducts.
    fn lookalikes(&mut self) {
        const PAINT: [u8; 3] = [222, 222, 216];
        let [l, w, h] = self.size;
        if self.chance(0.5) {
            // Soffit under the ceiling, along a wall.
            let (deep, high) = (self.between(0.3, 0.9), self.between(0.3, 0.7));
            self.place(&[Solid::block([0.0, 0.0, h - high], [l, deep, h])], PAINT);
        }
        if self.chance(0.6) {
            // Wall cabinets.
            let x = self.between(0.5, l - 3.5);
            let z = self.between(1.35, 1.5);
            let long = self.between(1.8, 3.0);
            self.place(
                &[Solid::block([x, w - 0.33, z], [x + long, w, z + 0.75])],
                PAINT,
            );
        }
        if self.chance(0.4) {
            // Low wall.
            let y = self.between(2.0, w - 2.0);
            let long = self.between(2.0, 4.0);
            let high = self.between(0.9, 1.2);
            self.place(
                &[Solid::block([0.0, y, 0.0], [long, y + 0.15, high])],
                PAINT,
            );
        }
        if self.chance(0.5) {
            // Long lights on wires.
            for _ in 0..3 {
                let (x, y) = (self.between(0.5, l - 3.0), self.between(0.5, w - 0.5));
                let z = self.between(2.4, 2.9);
                let body = Solid::block([x, y - 0.05, z], [x + 2.4, y + 0.05, z + 0.08]);
                if self.place(&[body], [250, 250, 250]) {
                    let shape = Shape::Box {
                        start: [x, y, z + 0.04],
                        end: [x + 2.4, y, z + 0.04],
                        width: 0.1,
                        height: 0.08,
                        up: [0.0, 0.0, 1.0],
                    };
                    self.b.element(ItemType::Lighting, 0, shape, None);
                }
            }
        }
        // Bollards.
        for _ in 0..self.rng.below(4) {
            let (x, y) = (self.between(0.6, l - 0.6), self.between(0.6, w - 0.6));
            let r = [0.057, 0.084, 0.11][self.rng.below(3) as usize];
            let (start, end) = ([x, y, 0.0], [x, y, self.between(0.9, 1.2)]);
            if self.place(&[Solid::tube(start, end, r)], [230, 200, 40]) {
                let shape = Shape::Cylinder {
                    start,
                    end,
                    radius: r,
                };
                self.b.element(ItemType::Bollard, 0, shape, None);
            }
        }
    }
}

pub(crate) fn duct_room(seed: u64, world_offset: V3) -> Building {
    let mut rng = Rng::stream(seed, 80, 0);
    let mut between = |lo: f64, hi: f64| lo + rng.unit() * (hi - lo);
    let size = [between(10.0, 19.0), between(8.0, 14.0), between(3.5, 5.5)];
    let mut m = Room::new(rng, size, world_offset);
    m.shell();
    m.lookalikes();
    for i in 0..9 + m.rng.below(9) {
        let z = m.between(2.2, (m.clear - 0.35).max(2.3));
        match i % 7 {
            0 | 1 | 3 | 5 => m.rect_duct(),
            2 => m.round_duct(),
            4 => m.rack(z),
            _ => m.tray(z),
        }
    }
    m.lights();
    m.floor_things();
    finish(m)
}
