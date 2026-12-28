//! Made-up storage and mechanical floors with everything that hangs under a
//! bare slab: round ducts with elbows and reducers, pipes, conduit on
//! channels, cable tray, lights with their stems, and columns with drop
//! panels. To test how these are found and told apart.

use crate::elements::{Section, Shape};
use crate::geom::{across, add, cross, dot, length, mul, sub, unit, V3};
use crate::items::ItemType;
use crate::rays::{Item, Solid};
use crate::rng::Rng;
use crate::synth::Building;
use crate::synth_rooms::{finish, Room, CLEARANCE};

const STEEL: [u8; 3] = [128, 128, 132];
const ZINC: [u8; 3] = [176, 180, 184];
const UP: V3 = [0.0, 0.0, 1.0];
/// Outside diameters of conduit (EMT), 1/2 to 2 inches.
const EMT: [f64; 6] = [0.0179, 0.0234, 0.0295, 0.0384, 0.0442, 0.0558];
/// Outside diameters of steel pipe, 1 to 6 inches.
const PIPES: [f64; 7] = [0.0334, 0.0422, 0.0483, 0.0603, 0.0889, 0.1143, 0.1683];
/// Outside diameters of round ducts, in inches.
const DUCTS: [f64; 5] = [8.0, 10.0, 12.0, 14.0, 16.0];

/// A way along x or y at a height: `k` is the direction, `c` the place across.
#[derive(Clone, Copy)]
struct Way {
    k: usize,
    c: f64,
    z: f64,
}

impl Way {
    fn at(&self, along: f64, off: f64, up: f64) -> V3 {
        let mut p = [0.0, 0.0, self.z + up];
        (p[self.k], p[1 - self.k]) = (along, self.c + off);
        p
    }
}

pub(crate) fn line(a: V3, b: V3, radius: f64) -> Shape {
    // Results go from low to high coordinates.
    let (start, end) = if crate::fit::is_backward(a, b) {
        (b, a)
    } else {
        (a, b)
    };
    Shape::Cylinder { start, end, radius }
}

pub(crate) fn boxed(a: V3, b: V3, width: f64, height: f64) -> Shape {
    let (start, end) = if crate::fit::is_backward(a, b) {
        (b, a)
    } else {
        (a, b)
    };
    let (_, up) = across(unit(sub(end, start)));
    Shape::Box {
        start,
        end,
        width,
        height,
        up,
    }
}

/// Real strut of a square section, first the web, then its sides and lips. It
/// is open up, down, to the side or to the other side.
fn strut(a: V3, b: V3, size: f64, open: usize) -> Vec<Solid> {
    const T: f64 = 0.0027;
    const SLOT: f64 = 0.0222;
    const LIP: f64 = 0.0071;
    let axis = unit(sub(b, a));
    let (side, up) = across(axis);
    let (x, y) = match open {
        0 => (side, up),
        1 => (side, mul(up, -1.0)),
        2 => (up, side),
        _ => (up, mul(side, -1.0)),
    };
    let (h, s) = (size / 2.0, SLOT / 2.0);
    let piece = |xs: [f64; 2], ys: [f64; 2]| {
        let to = add(mul(x, (xs[0] + xs[1]) / 2.0), mul(y, (ys[0] + ys[1]) / 2.0));
        Solid::Block {
            center: add(mul(add(a, b), 0.5), to),
            axes: [axis, x, y],
            half: [
                length(sub(b, a)) / 2.0,
                (xs[1] - xs[0]) / 2.0,
                (ys[1] - ys[0]) / 2.0,
            ],
        }
    };
    vec![
        piece([-h, h], [-h, -h + T]),
        piece([-h, -h + T], [-h, h]),
        piece([h - T, h], [-h, h]),
        piece([-h, -s], [h - T, h]),
        piece([s, h], [h - T, h]),
        piece([-s - T, -s], [h - LIP, h]),
        piece([s, s + T], [h - LIP, h]),
    ]
}

impl Room {
    fn pick(&mut self, sizes: &[f64]) -> f64 {
        sizes[self.rng.below(sizes.len() as u64) as usize]
    }

    pub(crate) fn know(&mut self, class: ItemType, kind: Option<&str>, shape: Shape) {
        self.b.element(class, 0, shape, None);
        if let Some(e) = self.b.truth.elements.last_mut() {
            e.kind = kind.map(Into::into);
        }
    }

    /// A rod from something up to the slab.
    fn rod(&mut self, foot: V3, class: ItemType, r: f64) {
        let top = [foot[0], foot[1], self.size[2]];
        self.put(Solid::tube(foot, top, r), STEEL);
        let kind = if class == ItemType::Hanger {
            "rod"
        } else {
            "stem"
        };
        self.know(class, Some(kind), line(foot, top, r));
    }

    /// A round run through corners, with its elbows. False if there is no
    /// room for it.
    pub(crate) fn round_run(
        &mut self,
        path: &[V3],
        r: f64,
        bend: f64,
        class: ItemType,
        rgb: [u8; 3],
    ) -> bool {
        self.round_run_with(path, r, bend, (class, rgb), CLEARANCE)
    }

    /// The same for a branch that starts right at another one.
    pub(crate) fn round_branch(&mut self, path: &[V3], r: f64, bend: f64, rgb: [u8; 3]) -> bool {
        self.round_run_with(path, r, bend, (ItemType::Pipe, rgb), 0.0)
    }

    fn round_run_with(
        &mut self,
        path: &[V3],
        r: f64,
        bend: f64,
        (class, rgb): (ItemType, [u8; 3]),
        space: f64,
    ) -> bool {
        let mut straight: Vec<(V3, V3)> = vec![];
        let mut elbows: Vec<Shape> = vec![];
        let mut solids: Vec<Solid> = vec![];
        let mut start = path[0];
        for w in path.windows(3) {
            let (a, b) = (unit(sub(w[1], w[0])), unit(sub(w[2], w[1])));
            let angle = dot(a, b).clamp(-1.0, 1.0).acos();
            let cut = bend * (angle / 2.0).tan();
            let (enter, leave) = (add(w[1], mul(a, -cut)), add(w[1], mul(b, cut)));
            if dot(sub(enter, start), a) < 0.3 {
                return false;
            }
            straight.push((start, enter));
            let inward = unit(sub(b, mul(a, dot(a, b))));
            let center = add(enter, mul(inward, bend));
            let n = (angle.to_degrees() / 7.5).ceil().max(1.0) as usize;
            let at = |k: usize| {
                let (s, c) = (angle * k as f64 / n as f64).sin_cos();
                add(center, add(mul(inward, -bend * c), mul(a, bend * s)))
            };
            solids.extend((0..n).map(|k| Solid::tube(at(k), at(k + 1), r)));
            elbows.push(Shape::Bend {
                start: enter,
                end: leave,
                corner: w[1],
                section: Section::Round { radius: r },
            });
            start = leave;
        }
        let last = path[path.len() - 1];
        if length(sub(last, start)) < 0.3 {
            return false;
        }
        straight.push((start, last));
        solids.extend(straight.iter().map(|&(a, b)| Solid::tube(a, b, r)));
        if !self.is_free(&solids, space) {
            return false;
        }
        self.take(&solids);
        for s in solids {
            self.put(s, rgb);
        }
        for &(a, b) in &straight {
            self.know(class, None, line(a, b, r));
            let axis = unit(sub(b, a));
            let mut t = self.between(0.4, 1.2);
            // A ring around it, and a rod to the slab.
            while axis[2].abs() < 0.1 && t < length(sub(b, a)) - 0.2 {
                let p = add(a, mul(axis, t));
                let half = mul(axis, 0.014);
                self.put(Solid::tube(sub(p, half), add(p, half), r + 0.003), STEEL);
                self.rod(add(p, [0.0, 0.0, r + 0.003]), ItemType::Hanger, 0.005);
                t += self.between(2.0, 3.0);
            }
        }
        for e in elbows {
            self.know(class, Some("elbow"), e);
        }
        true
    }

    /// Conduits side by side on channels that hang from rods.
    fn conduit_rack(&mut self, k: usize, z: f64) {
        let n = 2 + self.rng.below(5) as usize;
        let sizes: Vec<f64> = (0..n).map(|_| self.pick(&EMT)).collect();
        let gap = self.between(0.02, 0.05);
        let wide = sizes.iter().sum::<f64>() + gap * (n + 1) as f64;
        let c = self.between(0.6 + wide, self.size[1 - k] - 0.6 - wide);
        let way = Way { k, c, z };
        let long = self.size[k];
        let whole = Solid::bar(
            way.at(0.0, 0.0, 0.0),
            way.at(long, 0.0, 0.0),
            wide + 0.12,
            0.14,
        );
        if !self.is_free(&[whole], CLEARANCE) {
            return;
        }
        self.take(&[whole]);
        let mut off = -wide / 2.0 + gap;
        for od in sizes {
            off += od / 2.0;
            let (a, b) = (way.at(0.0, off, od / 2.0), way.at(long, off, od / 2.0));
            self.put(Solid::tube(a, b, od / 2.0), ZINC);
            self.know(ItemType::Conduit, None, line(a, b, od / 2.0));
            off += od / 2.0 + gap;
        }
        self.channels(way, long, wide + 0.1, 0.0);
    }

    /// Channels across a way, each on two rods.
    fn channels(&mut self, way: Way, long: f64, wide: f64, top: f64) {
        const SIZE: f64 = 0.0413;
        let mut t = self.between(0.6, 1.4);
        while t < long - 0.3 {
            let z = top - SIZE / 2.0;
            let (a, b) = (way.at(t, -wide / 2.0, z), way.at(t, wide / 2.0, z));
            if self.detailed {
                // Mostly open to the top or the bottom.
                let way_out = self.pick(&[0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 2.0, 3.0]);
                let parts = strut(a, b, SIZE, way_out as usize);
                parts.iter().for_each(|s| self.put(*s, STEEL));
                self.know(ItemType::Unistrut, None, boxed(a, b, SIZE, SIZE));
                self.details(|| {
                    let all = parts.iter().filter_map(Solid::shape);
                    all.map(|s| ("channel", s)).collect()
                });
            } else {
                self.put(Solid::bar(a, b, SIZE, SIZE), STEEL);
                self.know(ItemType::Unistrut, None, boxed(a, b, SIZE, SIZE));
            }
            for s in [-1.0, 1.0] {
                self.rod(
                    way.at(t, s * (wide / 2.0 - 0.02), top),
                    ItemType::Hanger,
                    0.005,
                );
            }
            t += self.between(1.5, 2.6);
        }
    }

    /// A ladder tray with cables, on channels.
    fn ladder(&mut self, k: usize, z: f64) {
        let wide = self.pick(&[0.3048, 0.4572, 0.6096]);
        let high = self.pick(&[0.1, 0.127]);
        let c = self.between(0.8, self.size[1 - k] - 0.8);
        let way = Way { k, c, z };
        let long = self.size[k];
        let whole = Solid::bar(
            way.at(0.0, 0.0, high / 2.0),
            way.at(long, 0.0, high / 2.0),
            wide + 0.16,
            high + 0.1,
        );
        if !self.is_free(&[whole], CLEARANCE) {
            return;
        }
        self.take(&[whole]);
        let mut parts = vec![];
        for s in [-1.0, 1.0] {
            let off = s * (wide / 2.0 - 0.01);
            let rail = Solid::bar(
                way.at(0.0, off, high / 2.0),
                way.at(long, off, high / 2.0),
                0.02,
                high,
            );
            self.put(rail, ZINC);
            parts.push(("rail", rail));
        }
        let mut t = 0.12;
        while t < long {
            let half = wide / 2.0 - 0.02;
            let rung = Solid::bar(way.at(t, -half, 0.02), way.at(t, half, 0.02), 0.025, 0.025);
            self.put(rung, ZINC);
            parts.push(("rung", rung));
            t += 0.2286;
        }
        let mut off = -wide / 2.0 + 0.05;
        while off < wide / 2.0 - 0.06 {
            let r = self.between(0.006, 0.016);
            let (a, b) = (way.at(0.0, off, 0.033 + r), way.at(long, off, 0.033 + r));
            self.put(Solid::tube(a, b, r), [45, 45, 48]);
            off += 2.0 * r + self.between(0.0, 0.04);
        }
        let (a, b) = (way.at(0.0, 0.0, high / 2.0), way.at(long, 0.0, high / 2.0));
        self.know(ItemType::CableTray, None, boxed(a, b, wide, high));
        self.details(|| {
            let all = parts.iter().map(|(role, s)| Some((*role, s.shape()?)));
            all.flatten().collect()
        });
        self.channels(way, long, wide + 0.12, 0.0);
    }

    /// Rows of lights, on stems or right under the slab.
    fn rows_of_lights(&mut self) {
        let long = self.pick(&[1.2192, 2.4384]);
        let (wide, high) = (self.pick(&[0.11, 0.15]), self.pick(&[0.06, 0.08]));
        let hung = self.chance(0.7);
        let top = self.size[2];
        let z = if hung {
            self.between(2.6, top - 0.5)
        } else {
            top - high / 2.0
        };
        let lens = Item {
            solid: Solid::tube([0.0; 3], UP, 1.0),
            rgb: [252, 252, 250],
            intensity: 60_000,
            uneven_m: 0.0,
        };
        let mut y = self.between(1.0, 1.8);
        while y < self.size[1] - 0.6 {
            let mut x = self.between(0.6, 1.4);
            while x + long < self.size[0] - 0.4 {
                let (a, b) = ([x, y, z], [x + long, y, z]);
                let body = Solid::bar(a, b, wide, high);
                if self.is_free(&[body], CLEARANCE) {
                    self.take(&[body]);
                    self.put(body, [232, 232, 230]);
                    let low = |p: V3| add(p, [0.0, 0.0, -high / 2.0 - 0.001]);
                    self.items.push(Item {
                        solid: Solid::bar(low(a), low(b), wide - 0.02, 0.004),
                        ..lens
                    });
                    let kind = if hung { "pendant" } else { "surface" };
                    // The lens sticks out by 3 mm.
                    let whole = |p: V3| add(p, [0.0, 0.0, -0.0015]);
                    let shape = boxed(whole(a), whole(b), wide, high + 0.003);
                    self.know(ItemType::Lighting, Some(kind), shape);
                    for u in [0.12, long - 0.12] {
                        if hung {
                            self.rod([x + u, y, z + high / 2.0], ItemType::LightSupport, 0.006);
                        }
                    }
                }
                x += long + self.between(0.8, 1.6);
            }
            y += self.between(2.4, 3.4);
        }
    }

    /// A round duct with corners and a reducer.
    fn duct_line(&mut self, z: f64) {
        let [l, w, _] = self.size;
        let r = self.pick(&DUCTS) * 0.0127;
        let (x, y) = (self.between(2.0, l - 2.0), self.between(1.5, w - 1.5));
        let end = if self.chance(0.5) {
            [x, 0.0, z]
        } else {
            [x, w, z]
        };
        self.round_run(
            &[[0.0, y, z], [x, y, z], end],
            r,
            3.0 * r,
            ItemType::Duct,
            ZINC,
        );
    }

    /// A straight round duct that gets smaller on its way.
    fn reduced_duct(&mut self, z: f64) {
        let [l, w, _] = self.size;
        let (r, y) = (self.between(0.14, 0.2), self.between(1.0, w - 1.0));
        let (small, x) = (r * 0.7, self.between(0.35, 0.65) * l);
        let whole = Solid::tube([0.0, y, z], [l, y, z], r);
        if !self.is_free(&[whole], CLEARANCE) {
            return;
        }
        self.take(&[whole]);
        let (a, b) = ([x, y, z], [x + 0.3, y, z]);
        self.put(Solid::tube([0.0, y, z], a, r), ZINC);
        self.put(Solid::tube(b, [l, y, z], small), ZINC);
        const STEPS: usize = 40;
        for k in 0..STEPS {
            let at = |k: usize| add(a, mul(sub(b, a), k as f64 / STEPS as f64));
            let r = r + (small - r) * (k as f64 + 0.5) / STEPS as f64;
            self.put(Solid::tube(at(k), at(k + 1), r), ZINC);
        }
        self.know(ItemType::Duct, None, line([0.0, y, z], a, r));
        self.know(ItemType::Duct, None, line(b, [l, y, z], small));
        self.know(
            ItemType::Duct,
            Some("reducer"),
            Shape::Taper {
                start: a,
                end: b,
                axis: [1.0, 0.0, 0.0],
                from: Section::Round { radius: r },
                to: Section::Round { radius: small },
            },
        );
    }

    /// A pipe that goes around a corner, and often down to another height.
    fn pipe_line(&mut self, z: f64) {
        let [l, w, _] = self.size;
        let r = self.pick(&PIPES) / 2.0;
        let rgb = [[165, 60, 45], [70, 70, 72], [225, 224, 216], [184, 115, 80]];
        let rgb = rgb[self.rng.below(4) as usize];
        let (x, y) = (self.between(1.0, l - 1.0), self.between(0.4, w - 0.4));
        let far = if self.chance(0.5) { w } else { 0.0 };
        let mut path = vec![[0.0, y, z], [x, y, z]];
        if self.chance(0.4) {
            let low = z - self.between(0.4, 0.7);
            path.push([x, y, low]);
            path.push([x, far, low]);
        } else {
            path.push([x, far, z]);
        }
        self.round_run(&path, r, (3.0 * r).max(0.06), ItemType::Pipe, rgb);
    }

    /// Columns with a drop panel under the slab.
    fn columns(&mut self) {
        let [l, w, h] = self.size;
        for x in [l / 3.0, 2.0 * l / 3.0] {
            let y = w / 2.0;
            let r = 0.25;
            let shaft = Solid::tube([x, y, 0.0], [x, y, h - 0.15], r);
            let panel = Solid::block([x - 0.9, y - 0.9, h - 0.15], [x + 0.9, y + 0.9, h]);
            self.place(&[shaft, panel], [205, 205, 200]);
            self.know(
                ItemType::Column,
                None,
                line([x, y, 0.0], [x, y, h - 0.15], r),
            );
        }
    }

    /// Things that nothing here looks for, but that a person would see.
    fn extras(&mut self) {
        let [l, w, h] = self.size;
        // Electrical panels on a wall.
        let x = self.between(1.0, l - 2.5);
        for k in 0..2 {
            let x = x + f64::from(k) * 0.65;
            let lo = [x, w - 0.15, 1.1];
            let hi = [x + 0.5, w, 2.0];
            if self.place(&[Solid::block(lo, hi)], [150, 155, 158]) {
                let (a, b) = ([x + 0.25, w - 0.075, 1.1], [x + 0.25, w - 0.075, 2.0]);
                self.know(
                    ItemType::Equipment,
                    Some("electrical panel"),
                    Shape::Box {
                        start: a,
                        end: b,
                        width: 0.5,
                        height: 0.15,
                        up: [0.0, 1.0, 0.0],
                    },
                );
            }
        }
        // A fan unit under the slab, on four rods.
        let (x, y) = (self.between(1.5, l - 1.5), self.between(1.5, w - 1.5));
        let (lo, hi) = ([x - 0.5, y - 0.4, h - 1.2], [x + 0.5, y + 0.4, h - 0.7]);
        if self.place(&[Solid::block(lo, hi)], [90, 110, 135]) {
            for (i, j) in [(-1.0, -1.0), (-1.0, 1.0), (1.0, -1.0), (1.0, 1.0)] {
                let foot = [x + i * 0.45, y + j * 0.35, h - 0.7];
                self.rod(foot, ItemType::Hanger, 0.006);
            }
            let side = cross(UP, [0.0, 1.0, 0.0]);
            debug_assert!(side[0].abs() > 0.9);
            self.know(
                ItemType::Equipment,
                Some("fan unit"),
                Shape::Box {
                    start: [x, y, h - 1.2],
                    end: [x, y, h - 0.7],
                    width: 1.0,
                    height: 0.8,
                    up: [0.0, 1.0, 0.0],
                },
            );
        }
    }
}

pub(crate) fn services(seed: u64, world_offset: V3, detailed: bool) -> Building {
    let mut rng = Rng::stream(seed, 82, 0);
    let mut between = |lo: f64, hi: f64| lo + rng.unit() * (hi - lo);
    let size = [between(11.0, 16.0), between(8.0, 11.0), between(3.7, 4.6)];
    let mut m = Room::new(rng, size, world_offset);
    m.detailed = detailed;
    let [l, w, h] = size;
    for (lo, hi, rgb) in [
        ([-0.3, -0.3, -0.3], [l + 0.3, w + 0.3, 0.0], [150, 150, 145]),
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
    m.columns();
    let (low, high) = (2.4, h - 0.3);
    let first = m.between(high - 0.5, high - 0.25);
    m.duct_line(first);
    let z = m.between(low + 0.2, high - 0.3);
    m.reduced_duct(z);
    for k in [0, 1] {
        let z = m.between(low + 0.2, high - 0.1);
        m.conduit_rack(k, z);
    }
    let (k, z) = (m.rng.below(2) as usize, m.between(low + 0.2, high - 0.2));
    m.ladder(k, z);
    m.extras();
    for _ in 0..7 {
        let z = m.between(low + 0.5, high);
        m.pipe_line(z);
    }
    m.rows_of_lights();
    m.floor_things();
    finish(m)
}
