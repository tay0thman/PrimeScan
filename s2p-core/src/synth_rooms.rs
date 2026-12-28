//! Made-up mechanical rooms that differ per seed, to test how pipes are found.
//!
//! They hold what makes pipes hard to find: racks close together, pipes near
//! walls and behind ducts, hangers, couplings, valves, insulation, and round
//! things that are not pipes. Scans are ray cast, so objects hide each other.

use crate::elements::{Basis, Detail, DetailBody, Shape, Size};
use crate::geom::{across, add, cross, dot, length, mul, sub, unit, V3};
use crate::items::ItemType;
use crate::rays::{Item, Scene, Solid};
use crate::rng::Rng;
use crate::synth::{Building, Zone, EYE_M};

/// Outside diameters of steel pipe, and the share of each in a building.
const STEEL: [(f64, &str, u64); 9] = [
    (0.0603, "NPS 2", 6),
    (0.0730, "NPS 2-1/2", 3),
    (0.0889, "NPS 3", 5),
    (0.1143, "NPS 4", 6),
    (0.1413, "NPS 5", 1),
    (0.1683, "NPS 6", 4),
    (0.2191, "NPS 8", 3),
    (0.2731, "NPS 10", 1),
    (0.3239, "NPS 12", 1),
];
/// Pipes and conduits below 2 inches, which are not looked for.
const SMALL: [f64; 6] = [0.0213, 0.0267, 0.0334, 0.0422, 0.0422, 0.0483];

/// Space kept free between objects.
pub(crate) const CLEARANCE: f64 = 0.03;

pub(crate) struct Room {
    pub b: Building,
    pub rng: Rng,
    pub size: V3,
    pub items: Vec<Item>,
    /// Upright boxes around everything placed so far.
    taken: Vec<(V3, V3)>,
    /// Underside of the beams.
    pub clear: f64,
    /// Whether the answer has details, and channels are real ones.
    pub detailed: bool,
}

/// Looks of a pipe run and what hangs on it.
#[derive(Clone, Copy)]
struct Style {
    od: f64,
    nominal: Option<&'static str>,
    insulated: bool,
    rgb: [u8; 3],
    hangers: bool,
    joints: bool,
}

fn overlap(a: (V3, V3), b: (V3, V3), space: f64) -> bool {
    (0..3).all(|i| a.0[i] < b.1[i] + space && b.0[i] < a.1[i] + space)
}

impl Room {
    pub fn new(rng: Rng, size: V3, world_offset: V3) -> Self {
        let mut b = Building::new(world_offset);
        b.level(0.0, Some(size[2]));
        Self {
            b,
            rng,
            size,
            items: vec![],
            taken: vec![],
            clear: size[2],
            detailed: false,
        }
    }

    pub fn between(&mut self, lo: f64, hi: f64) -> f64 {
        lo + self.rng.unit() * (hi - lo)
    }

    pub fn chance(&mut self, share: f64) -> bool {
        self.rng.unit() < share
    }

    /// Tells the bodies of the last element, if they are asked for.
    pub fn details(&mut self, bodies: impl FnOnce() -> Vec<(&'static str, Shape)>) {
        if !self.detailed {
            return;
        }
        if let Some(e) = self.b.truth.elements.last_mut() {
            let bodies = bodies().into_iter().map(|(role, shape)| DetailBody {
                role: role.into(),
                basis: Basis::Measured,
                source: None,
                shape,
            });
            e.detail = Some(Box::new(Detail {
                replaces: true,
                bodies: bodies.collect(),
                cut: None,
            }));
        }
    }

    /// Tells what sits on the last element, which is a pipe.
    fn attach(&mut self, bodies: Vec<(&'static str, Shape)>) {
        let Some(e) = self.b.truth.elements.last_mut() else {
            return;
        };
        let d = e.detail.get_or_insert_with(|| {
            Box::new(Detail {
                replaces: false,
                bodies: vec![],
                cut: None,
            })
        });
        d.bodies
            .extend(bodies.into_iter().map(|(role, shape)| DetailBody {
                role: role.into(),
                basis: Basis::Measured,
                source: None,
                shape,
            }));
    }

    pub fn put(&mut self, solid: Solid, rgb: [u8; 3]) {
        self.items.push(Item {
            solid,
            rgb,
            intensity: 30_000,
            uneven_m: 0.0,
        });
    }

    pub fn is_free(&self, solids: &[Solid], space: f64) -> bool {
        solids.iter().all(|s| {
            let b = s.bounds();
            !self.taken.iter().any(|t| overlap(b, *t, space))
        })
    }

    pub fn take(&mut self, solids: &[Solid]) {
        self.taken.extend(solids.iter().map(Solid::bounds));
    }

    /// Makes room again where something had been taken.
    pub fn release(&mut self, solid: &Solid) {
        let b = solid.bounds();
        self.taken.retain(|t| *t != b);
    }

    /// Places objects if there is room for all of them.
    pub fn place(&mut self, solids: &[Solid], rgb: [u8; 3]) -> bool {
        let free = self.is_free(solids, CLEARANCE);
        if free {
            self.take(solids);
            for s in solids {
                self.put(*s, rgb);
            }
        }
        free
    }

    fn style(&mut self, od: f64, nominal: Option<&'static str>) -> Style {
        const COLORS: [[u8; 3]; 5] = [
            [70, 70, 72],
            [165, 60, 45],
            [150, 150, 150],
            [60, 110, 70],
            [180, 110, 70],
        ];
        let insulated = nominal.is_some() && self.chance(0.3);
        let thick = [0.025, 0.038, 0.050][self.rng.below(3) as usize];
        Style {
            od: if insulated { od + 2.0 * thick } else { od },
            nominal: nominal.filter(|_| !insulated),
            insulated,
            rgb: if insulated {
                [228, 226, 218]
            } else {
                COLORS[self.rng.below(5) as usize]
            },
            hangers: self.chance(0.85),
            joints: !insulated && self.chance(0.5),
        }
    }

    fn steel(&mut self) -> Style {
        let mut pick = self.rng.below(STEEL.iter().map(|s| s.2).sum());
        for (od, name, share) in STEEL {
            if pick < share {
                return self.style(od, Some(name));
            }
            pick -= share;
        }
        self.style(STEEL[0].0, Some(STEEL[0].1))
    }

    /// A run through the given corners, with elbows. `from` is an object it
    /// may touch at its start. Returns false if something is in the way.
    fn run(&mut self, path: &[V3], style: Style, from: Option<usize>) -> bool {
        let r = style.od / 2.0;
        let mut straights = vec![];
        let mut bends = vec![];
        let mut start = path[0];
        for w in path.windows(3) {
            let (a, b) = (unit(sub(w[1], w[0])), unit(sub(w[2], w[1])));
            let angle = dot(a, b).clamp(-1.0, 1.0).acos();
            let bend = 1.5 * style.od;
            let cut = bend * (angle / 2.0).tan();
            let (enter, leave) = (add(w[1], mul(a, -cut)), add(w[1], mul(b, cut)));
            if dot(sub(enter, start), a) < 0.1 {
                return false;
            }
            straights.push((start, enter));
            // The elbow as short pieces around its center.
            let inward = unit(sub(b, mul(a, dot(a, b))));
            let center = add(enter, mul(inward, bend));
            let n = (angle.to_degrees() / 7.5).ceil().max(1.0) as usize;
            let at = |k: usize| {
                let (s, c) = (angle * k as f64 / n as f64).sin_cos();
                add(center, add(mul(inward, -bend * c), mul(a, bend * s)))
            };
            // Welded elbows are flush; threaded ones are thicker.
            let thick = if style.joints { r * 1.12 } else { r };
            bends.extend((0..n).map(|k| Solid::tube(at(k), at(k + 1), thick)));
            start = leave;
        }
        let last = path[path.len() - 1];
        if dot(sub(last, start), sub(last, path[path.len() - 2])) < 0.1 {
            return false;
        }
        straights.push((start, last));

        let mut solids: Vec<Solid> = straights
            .iter()
            .map(|&(a, b)| Solid::tube(a, b, r))
            .collect();
        solids.extend(&bends);
        let ignored = from.map(|i| self.taken[i]);
        if let Some(i) = from {
            // Cannot collide with anything while it is being connected.
            self.taken[i] = ([f64::INFINITY; 3], [f64::NEG_INFINITY; 3]);
        }
        let free = self.is_free(&solids, CLEARANCE);
        if let (Some(i), Some(t)) = (from, ignored) {
            self.taken[i] = t;
        }
        if !free {
            return false;
        }
        self.take(&solids);
        for s in solids {
            self.put(s, style.rgb);
            if let (true, Some(last)) = (style.insulated, self.items.last_mut()) {
                last.uneven_m = 0.002;
            }
        }
        for (a, b) in straights {
            let class = if style.od < 0.05 && style.nominal.is_none() && !style.insulated {
                ItemType::Conduit
            } else {
                ItemType::Pipe
            };
            let size = Size {
                measured_od: Some(style.od),
                nominal: style.nominal.map(Into::into),
                insulated: Some(style.insulated),
                ..Size::default()
            };
            let shape = Shape::Cylinder {
                start: a,
                end: b,
                radius: r,
            };
            self.b.element(class, 0, shape, Some(size));
            self.dress(a, b, style);
        }
        true
    }

    /// Hangers, couplings, flanges and valves on a straight run.
    fn dress(&mut self, a: V3, b: V3, style: Style) {
        const STRAP: [u8; 3] = [120, 120, 125];
        let (axis, long, r) = (unit(sub(b, a)), length(sub(b, a)), style.od / 2.0);
        let (side, _) = across(axis);
        if style.hangers && axis[2].abs() < 0.5 {
            let mut t = self.between(0.3, 1.2);
            while t < long - 0.1 {
                let p = add(a, mul(axis, t));
                let half = mul(axis, 0.015);
                self.put(Solid::tube(sub(p, half), add(p, half), r + 0.004), STRAP);
                let top = [p[0], p[1], self.size[2]];
                self.put(Solid::tube(add(p, [0.0, 0.0, r]), top, 0.005), STRAP);
                t += self.between(2.0, 3.5);
            }
        }
        if style.joints {
            let mut t = self.between(0.5, 4.0);
            while t < long - 0.4 {
                let p = add(a, mul(axis, t));
                let ring = |from: f64, to: f64, r: f64| {
                    Solid::tube(add(p, mul(axis, from)), add(p, mul(axis, to)), r)
                };
                if self.detailed && style.od < 0.05 {
                    // Nobody puts a valve on a conduit.
                } else if self.detailed {
                    self.fitted(p, axis, r, style.rgb);
                } else if self.chance(0.6) {
                    // Grooved coupling.
                    self.put(ring(-0.025, 0.025, r + 0.012), style.rgb);
                } else {
                    // A valve between two flanges.
                    let wide = r * 1.3 + 0.03;
                    self.put(ring(0.0, 0.05, wide), style.rgb);
                    self.put(ring(0.05, 0.05 + 2.0 * r, r * 1.2), style.rgb);
                    self.put(ring(0.05 + 2.0 * r, 0.1 + 2.0 * r, wide), style.rgb);
                    let mid = add(p, mul(axis, 0.05 + r));
                    let end = add(mid, mul(side, r * 1.2 + 0.15));
                    self.put(Solid::tube(mid, end, 0.015), style.rgb);
                    let rim = mul(side, 0.02);
                    self.put(Solid::tube(end, add(end, rim), 0.06 + r / 2.0), STRAP);
                }
                t += self.between(3.0, 7.0);
            }
        }
    }

    /// A coupling, a pair of flanges, or a valve, with the answer to it.
    fn fitted(&mut self, p: V3, axis: V3, r: f64, rgb: [u8; 3]) {
        const DARK: [u8; 3] = [120, 120, 125];
        let kind = self.rng.below(5);
        let turn = self.between(0.0, std::f64::consts::TAU);
        let (side, up) = across(axis);
        let out = add(mul(side, turn.cos()), mul(up, turn.sin()));
        let line = |from: f64, to: f64, r: f64| Shape::Cylinder {
            start: add(p, mul(axis, from)),
            end: add(p, mul(axis, to)),
            radius: r,
        };
        let mut bodies = vec![];
        let wide = r * 1.3 + 0.03;
        match kind {
            0 => {
                let (a, b) = (add(p, mul(axis, -0.025)), add(p, mul(axis, 0.025)));
                self.put(Solid::tube(a, b, r + 0.012), rgb);
                return;
            }
            1 => bodies.push(("flange", line(0.0, 0.05, wide))),
            2 | 3 => {
                let thick = 0.025 + 0.1 * r;
                let long = self.between(2.0, 3.2) * r + 0.03;
                let end = thick + long;
                let top = self.between(1.6, 2.4) * r + 0.12;
                let foot = add(p, mul(axis, thick + long / 2.0));
                let on = |h: f64| add(foot, mul(out, h));
                let tube = |a: f64, b: f64, radius: f64| Shape::Cylinder {
                    start: on(a),
                    end: on(b),
                    radius,
                };
                bodies.extend([
                    ("flange", line(0.0, thick, wide)),
                    ("valve", line(thick, end, 1.2 * r)),
                    ("flange", line(end, end + thick, wide)),
                    ("stem", tube(r, top, 0.012)),
                    ("handwheel", tube(top, top + 0.02, 0.05 + 0.6 * r)),
                ]);
            }
            _ => {
                let long = 2.0 * r + 0.06;
                let foot = add(p, mul(axis, long / 2.0));
                let top = 1.3 * r + 0.045;
                let on = |h: f64| add(foot, mul(out, h));
                bodies.extend([
                    ("valve", line(0.0, long, 1.3 * r + 0.006)),
                    (
                        "stem",
                        Shape::Cylinder {
                            start: on(r),
                            end: on(top),
                            radius: 0.01,
                        },
                    ),
                ]);
                let long = self.between(0.13, 0.2) + r;
                let from = add(on(top + 0.005), mul(axis, -0.02));
                bodies.push((
                    "lever",
                    Shape::Box {
                        start: from,
                        end: add(from, mul(axis, long)),
                        width: 0.03,
                        height: 0.01,
                        up: out,
                    },
                ));
            }
        }
        for (role, shape) in &bodies {
            let rgb = match *role {
                "handwheel" | "lever" => DARK,
                _ => rgb,
            };
            match shape {
                Shape::Cylinder { start, end, radius } => {
                    self.put(Solid::tube(*start, *end, *radius), rgb);
                }
                Shape::Box {
                    start,
                    end,
                    width,
                    height,
                    up,
                } => {
                    let run = sub(*end, *start);
                    let axis = unit(run);
                    self.put(
                        Solid::Block {
                            center: mul(add(*start, *end), 0.5),
                            axes: [axis, unit(cross(*up, axis)), *up],
                            half: [length(run) / 2.0, width / 2.0, height / 2.0],
                        },
                        rgb,
                    );
                }
                _ => {}
            }
        }
        self.attach(bodies);
    }

    /// Parallel pipes with their undersides at one height.
    pub fn rack(&mut self, z: f64) {
        let n = 1 + self.rng.below(5) as usize;
        let small = self.chance(0.25);
        let styles: Vec<Style> = (0..n)
            .map(|_| {
                if small || self.chance(0.15) {
                    let od = SMALL[self.rng.below(6) as usize];
                    self.style(od, None)
                } else {
                    self.steel()
                }
            })
            .collect();
        let spaces: Vec<f64> = (0..n).map(|_| self.between(0.035, 0.18)).collect();
        let width: f64 = styles.iter().map(|s| s.od).sum::<f64>() + spaces.iter().sum::<f64>();
        // Along x or y.
        let k = self.rng.below(2) as usize;
        let (long, wide) = (self.size[k], self.size[1 - k]);
        let mut at = self.between(0.05, wide - width - 0.05);
        let kind = self.rng.below(5);
        let (turn, drop) = (self.between(0.3, 0.7) * long, self.between(0.4, 1.0));
        let grade = if self.chance(0.2) { 0.01 } else { 0.0 };
        let away = if self.chance(0.5) { wide } else { 0.0 };
        for (style, space) in styles.iter().zip(&spaces) {
            let r = style.od / 2.0;
            let (c, h) = (at + r, z + r);
            let p = |u: f64, v: f64, z: f64| {
                let mut p = [0.0, 0.0, z];
                (p[k], p[1 - k]) = (u, v);
                p
            };
            // Elbows of a rack line up along its diagonal.
            let t = if away > 0.0 { turn - c } else { turn + c };
            let path = match kind {
                0 if t > 0.5 && t < long - 0.5 => {
                    vec![p(0.0, c, h), p(t, c, h), p(t, away, h)]
                }
                1 => vec![
                    p(0.0, c, h),
                    p(turn, c, h),
                    p(turn + drop, c, h - drop),
                    p(long, c, h - drop),
                ],
                2 if c > 0.3 && c < wide - 0.3 => {
                    vec![p(0.0, c, h), p(turn, c, h), p(turn, c, 0.0)]
                }
                _ => vec![p(0.0, c, h), p(long, c, h - grade * long)],
            };
            let mine = self.taken.len();
            if self.run(&path, *style, None) && self.chance(0.4) {
                self.branch(path[0], path[1], *style, mine);
            }
            at += style.od + space;
        }
    }

    /// A smaller pipe that leaves a straight run sideways or downward.
    fn branch(&mut self, a: V3, b: V3, main: Style, parent: usize) {
        let mut style = self.steel();
        if style.od > main.od || length(sub(b, a)) < 1.5 {
            return;
        }
        style.joints = false;
        let along = self.between(0.25, 0.75);
        let p = add(a, mul(sub(b, a), along));
        let axis = unit(sub(b, a));
        let out = if self.chance(0.4) {
            [0.0, 0.0, -1.0]
        } else {
            let (side, _) = across(axis);
            mul(side, if self.chance(0.5) { 1.0 } else { -1.0 })
        };
        // To the wall or the floor.
        let far = (0..3)
            .map(|i| match out[i] {
                v if v > 0.5 => self.size[i] - p[i],
                v if v < -0.5 => p[i],
                _ => f64::INFINITY,
            })
            .fold(f64::INFINITY, f64::min);
        let start = add(p, mul(out, main.od / 2.0));
        if far < main.od + 0.4 || !self.run(&[start, add(p, mul(out, far))], style, Some(parent)) {
            return;
        }
        let half = mul(axis, style.od / 2.0 + 0.04);
        let r = main.od / 2.0 + 0.004;
        self.put(Solid::tube(sub(p, half), add(p, half), r), main.rgb);
    }

    /// Vertical pipes close to a wall.
    fn risers(&mut self) {
        let k = self.rng.below(2) as usize;
        let far = self.chance(0.5);
        let mut u = self.between(0.4, self.size[k] - 1.5);
        for _ in 0..1 + self.rng.below(4) {
            let style = if self.chance(0.25) {
                let od = SMALL[self.rng.below(6) as usize];
                self.style(od, None)
            } else {
                self.steel()
            };
            let r = style.od / 2.0;
            let gap = self.between(0.03, 0.12);
            let off = if far {
                self.size[1 - k] - gap - r
            } else {
                gap + r
            };
            let mut p = [0.0; 3];
            (p[k], p[1 - k]) = (u + r, off);
            let top = add(p, [0.0, 0.0, self.size[2]]);
            self.run(&[p, top], style, None);
            u += style.od + self.between(0.04, 0.25);
        }
    }

    fn duct(&mut self, z: f64) {
        const METAL: [u8; 3] = [175, 180, 184];
        let k = self.rng.below(2) as usize;
        let round = self.chance(0.2);
        let (w, h) = if round {
            let d = [0.2032, 0.254, 0.3048, 0.4064][self.rng.below(4) as usize];
            (d, d)
        } else {
            (self.between(0.3, 1.2), self.between(0.2, 0.5))
        };
        let c = self.between(w / 2.0 + 0.1, self.size[1 - k] - w / 2.0 - 0.1);
        let p = |u: f64| {
            let mut p = [0.0, 0.0, z + h / 2.0];
            (p[k], p[1 - k]) = (u, c);
            p
        };
        let (start, end) = (p(0.0), p(self.size[k]));
        let solid = |a: V3, b: V3, more: f64| {
            if round {
                Solid::tube(a, b, w / 2.0 + more)
            } else {
                Solid::bar(a, b, w + 2.0 * more, h + 2.0 * more)
            }
        };
        if !self.place(&[solid(start, end, 0.0)], METAL) {
            return;
        }
        let mut u = 1.2;
        while u < self.size[k] {
            let joint = if round { 0.006 } else { 0.025 };
            self.put(solid(p(u - 0.012), p(u + 0.012), joint), METAL);
            u += if round { 1.5 } else { 1.2 };
        }
        let shape = if round {
            Shape::Cylinder {
                start,
                end,
                radius: w / 2.0,
            }
        } else {
            Shape::Box {
                start,
                end,
                width: w,
                height: h,
                up: [0.0, 0.0, 1.0],
            }
        };
        self.b.element(ItemType::Duct, 0, shape, None);
    }

    /// Ladder tray with cables.
    pub fn tray(&mut self, z: f64) {
        let k = self.rng.below(2) as usize;
        let c = self.between(0.4, self.size[1 - k] - 0.4);
        let w = self.between(0.15, 0.6);
        let p = |u: f64, v: f64, z: f64| {
            let mut p = [0.0, 0.0, z];
            (p[k], p[1 - k]) = (u, c + v);
            p
        };
        let long = self.size[k];
        let rail = |v: f64| Solid::bar(p(0.0, v, z + 0.05), p(long, v, z + 0.05), 0.02, 0.1);
        let whole = Solid::bar(p(0.0, 0.0, z + 0.05), p(long, 0.0, z + 0.05), w, 0.1);
        if !self.is_free(&[whole], CLEARANCE) {
            return;
        }
        self.take(&[whole]);
        // As wide and as high as its rails reach.
        let shape = Shape::Box {
            start: p(0.0, 0.0, z + 0.05),
            end: p(long, 0.0, z + 0.05),
            width: w + 0.02,
            height: 0.1,
            up: [0.0, 0.0, 1.0],
        };
        self.b.element(ItemType::CableTray, 0, shape, None);
        for v in [-w / 2.0, w / 2.0] {
            self.put(rail(v), [170, 172, 175]);
        }
        let mut u = 0.15;
        while u < long {
            let rung = Solid::bar(
                p(u, -w / 2.0, z + 0.015),
                p(u, w / 2.0, z + 0.015),
                0.03,
                0.02,
            );
            self.put(rung, [170, 172, 175]);
            u += 0.3;
        }
        let mut v = -w / 2.0 + 0.03;
        while v < w / 2.0 - 0.04 {
            let r = self.between(0.005, 0.022);
            let h = z + 0.025 + r;
            let cable = Solid::tube(p(0.0, v + r, h), p(long, v + r, h), r);
            self.put(cable, [40, 40, 42]);
            v += 2.0 * r + self.between(0.001, 0.05);
        }
    }

    pub fn lights(&mut self) {
        let z = self.between(2.6, 3.0);
        for _ in 0..4 {
            let (x, y) = (
                self.between(0.8, self.size[0] - 0.8),
                self.between(0.5, self.size[1] - 0.5),
            );
            let body = Solid::block([x - 0.6, y - 0.08, z], [x + 0.6, y + 0.08, z + 0.07]);
            if self.place(&[body], [240, 240, 235]) {
                let shape = Shape::Box {
                    start: [x - 0.6, y, z + 0.016],
                    end: [x + 0.6, y, z + 0.016],
                    width: 0.16,
                    height: 0.108,
                    up: [0.0, 0.0, 1.0],
                };
                self.b.element(ItemType::Lighting, 0, shape, None);
                for side in [-0.045, 0.045] {
                    let (a, b) = (
                        [x - 0.59, y + side, z - 0.025],
                        [x + 0.59, y + side, z - 0.025],
                    );
                    self.put(Solid::tube(a, b, 0.0127), [250, 250, 250]);
                }
            }
        }
    }

    /// Says what stands on the floor. `half` across, or a radius.
    fn stands(&mut self, kind: &str, foot: V3, high: f64, across: Result<[f64; 2], f64>) {
        let (start, end) = (foot, add(foot, [0.0, 0.0, high]));
        let shape = match across {
            Ok([x, y]) => Shape::Box {
                start,
                end,
                width: 2.0 * x,
                height: 2.0 * y,
                up: [0.0, 1.0, 0.0],
            },
            Err(radius) => Shape::Cylinder { start, end, radius },
        };
        self.b.element(ItemType::Equipment, 0, shape, None);
        if let Some(e) = self.b.truth.elements.last_mut() {
            e.kind = Some(kind.into());
        }
    }

    /// The plinth that was told last is a pump with all its bodies.
    fn whole_pump(&mut self, base: V3, r: f64) {
        let [x, y, _] = base;
        let z = 0.25 + r;
        let boxed = |high: f64| Shape::Box {
            start: base,
            end: [x, y, high],
            width: 1.0,
            height: 0.44,
            up: [0.0, 1.0, 0.0],
        };
        let round = |a: f64, b: f64, radius: f64| Shape::Cylinder {
            start: [x + a, y, z],
            end: [x + b, y, z],
            radius,
        };
        if let Some(e) = self.b.truth.elements.last_mut() {
            e.kind = Some("pump".into());
            e.shape = boxed(z + 1.3 * r);
        }
        self.details(|| {
            vec![
                ("plinth", boxed(0.2)),
                ("motor", round(-0.4, 0.05, r)),
                ("casing", round(0.15, 0.3, 1.3 * r)),
            ]
        });
    }

    /// Equipment and loose things on the floor.
    pub fn floor_things(&mut self) {
        for _ in 0..4 + self.rng.below(5) {
            let kind = self.rng.below(6);
            let (x, y) = (
                self.between(0.8, self.size[0] - 0.8),
                self.between(0.8, self.size[1] - 0.8),
            );
            let base = [x, y, 0.0];
            match kind {
                0 | 1 => {
                    let half = [self.between(0.3, 1.2), self.between(0.3, 0.7)];
                    let h = self.between(0.7, 2.0);
                    let (lo, hi) = (
                        [x - half[0], y - half[1], 0.0],
                        [x + half[0], y + half[1], h],
                    );
                    if self.place(&[Solid::block(lo, hi)], [150, 160, 165]) {
                        self.stands("cabinet", base, h, Ok(half));
                    }
                }
                2 => {
                    // Tank.
                    let (r, h) = (self.between(0.25, 0.6), self.between(1.2, 2.0));
                    let tank = Solid::tube(base, add(base, [0.0, 0.0, h]), r);
                    if self.place(&[tank], [200, 200, 205]) {
                        self.stands("tank", base, h, Err(r));
                    }
                }
                3 => {
                    // Drum, or a bin.
                    let (r, h) = if self.chance(0.5) {
                        (0.29, 0.88)
                    } else {
                        (0.2, 0.6)
                    };
                    let drum = Solid::tube(base, add(base, [0.0, 0.0, h]), r);
                    // Goods that are stored here, not a part of the building.
                    self.place(&[drum], [50, 80, 150]);
                }
                4 => {
                    // Pump: a motor and a casing on a plinth.
                    let r = self.between(0.09, 0.16);
                    let z = 0.25 + r;
                    let plinth = Solid::block([x - 0.5, y - 0.22, 0.0], [x + 0.5, y + 0.22, 0.2]);
                    let motor = Solid::tube([x - 0.4, y, z], [x + 0.05, y, z], r);
                    let casing = Solid::tube([x + 0.15, y, z], [x + 0.3, y, z], r * 1.3);
                    if self.place(&[plinth], [160, 160, 155]) {
                        self.stands("plinth", base, 0.2, Ok([0.5, 0.22]));
                    }
                    if self.is_free(&[motor, casing], 0.0) {
                        let there = self.place(&[motor, casing], [40, 70, 120]);
                        if self.detailed && there {
                            self.whole_pump(base, r);
                        }
                    }
                }
                _ => {
                    // Handrail, 1-1/2 inch pipe.
                    let long = self.between(1.5, 3.0);
                    let at = |u: f64, z: f64| [x + u, y, z];
                    let mut rail = vec![
                        Solid::tube(at(0.0, 1.07), at(long, 1.07), 0.0241),
                        Solid::tube(at(0.0, 0.55), at(long, 0.55), 0.0241),
                    ];
                    rail.extend([0.0, long].map(|u| Solid::tube(at(u, 0.0), at(u, 1.07), 0.0241)));
                    if x + long < self.size[0] - 0.2 && self.place(&rail, [220, 190, 40]) {
                        let ends = [
                            (at(0.0, 1.07), at(long, 1.07)),
                            (at(0.0, 0.55), at(long, 0.55)),
                            (at(0.0, 0.0), at(0.0, 1.07)),
                            (at(long, 0.0), at(long, 1.07)),
                        ];
                        for (start, end) in ends {
                            let shape = Shape::Cylinder {
                                start,
                                end,
                                radius: 0.0241,
                            };
                            self.b.element(ItemType::Railing, 0, shape, None);
                        }
                    }
                }
            }
        }
    }

    pub fn shell(&mut self) {
        let [l, w, h] = self.size;
        let (gray, white) = ([150, 150, 145], [225, 225, 220]);
        let t = 0.3;
        let bounds = [
            ([-t, -t, -t], [l + t, w + t, 0.0], gray),
            ([-t, -t, h], [l + t, w + t, h + t], gray),
            ([-t, -t, 0.0], [0.0, w + t, h], white),
            ([l, -t, 0.0], [l + t, w + t, h], white),
            ([-t, -t, 0.0], [l + t, 0.0, h], white),
            ([-t, w, 0.0], [l + t, w + t, h], white),
        ];
        for (lo, hi, rgb) in bounds {
            self.put(Solid::block(lo, hi), rgb);
        }
        // Steel or concrete beams.
        let deep = self.between(0.25, 0.55);
        self.clear = h - deep;
        let steel = self.chance(0.6);
        let mut x = self.between(1.0, 3.0);
        while x < l - 0.5 {
            let bar =
                |half: f64, z0: f64, z1: f64| Solid::block([x - half, 0.0, z0], [x + half, w, z1]);
            let parts = if steel {
                vec![
                    bar(0.1, h - deep, h - deep + 0.015),
                    bar(0.005, h - deep, h),
                    bar(0.1, h - 0.015, h),
                ]
            } else {
                vec![bar(0.15, h - deep, h)]
            };
            self.take(&parts);
            for p in parts {
                self.put(p, [135, 120, 110]);
            }
            x += self.between(3.0, 5.0);
        }
        for _ in 0..self.rng.below(3) {
            let (x, y) = (self.between(2.0, l - 2.0), self.between(2.0, w - 2.0));
            let r = self.between(0.16, 0.3);
            let column = if self.chance(0.6) {
                Solid::tube([x, y, 0.0], [x, y, h - deep], r)
            } else {
                Solid::block([x - r, y - r, 0.0], [x + r, y + r, h - deep])
            };
            self.place(&[column], gray);
        }
    }

    /// Spots for scanners with some space around them.
    fn stations(&mut self, wanted: usize) -> Vec<V3> {
        let mut found: Vec<V3> = vec![];
        for _ in 0..4000 {
            let p = [
                self.between(0.7, self.size[0] - 0.7),
                self.between(0.7, self.size[1] - 0.7),
                self.between(1.4, 1.9),
            ];
            // Apart from each other at first, then anywhere.
            let apart = 3.0 - self.rng.unit() * 2.5;
            let around = Solid::block(add(p, [-0.3; 3]), add(p, [0.3; 3]));
            if self.is_free(&[around], 0.0) && found.iter().all(|q| length(sub(p, *q)) > apart) {
                found.push(p);
            }
            if found.len() == wanted {
                break;
            }
        }
        found
    }
}

pub(crate) fn room(seed: u64, world_offset: V3, detailed: bool) -> Building {
    let mut rng = Rng::stream(seed, 78, 0);
    let mut between = |lo: f64, hi: f64| lo + rng.unit() * (hi - lo);
    let size = [between(9.0, 18.0), between(6.0, 12.0), between(3.4, 5.2)];
    let mut m = Room::new(rng, size, world_offset);
    m.detailed = detailed;
    m.shell();
    let low = 2.2;
    for i in 0..10 + m.rng.below(12) {
        let top = (m.clear - 0.35).max(low + 0.1);
        let z = m.between(low, top);
        match i % 4 {
            0 | 1 => m.rack(z),
            2 if m.rng.below(2) == 0 => m.tray(z),
            2 => m.duct(z),
            _ => m.risers(),
        }
    }
    m.lights();
    m.floor_things();
    finish(m)
}

/// Places the scanners and notes what they cannot see.
pub(crate) fn finish(mut m: Room) -> Building {
    let wanted = 3 + m.rng.below(3) as usize;
    finish_with(m, wanted)
}

pub(crate) fn finish_with(mut m: Room, wanted: usize) -> Building {
    let stations = m.stations(wanted);
    let [l, w, h] = m.size;
    let scene = Scene::new(m.items, [0.0; 3], [l, w, h]);
    mark_unseen(&mut m.b, &scene, &stations);
    mark_hidden(&mut m.b, &scene, &stations);
    m.b.zones = stations
        .iter()
        .map(|s| Zone::spot([s[0], s[1], s[2] - EYE_M]))
        .collect();
    m.b.scene = Some(scene);
    m.b
}

/// Notes on every pipe and duct which stretches no scanner could see well
/// enough.
fn mark_unseen(b: &mut Building, scene: &Scene, stations: &[V3]) {
    const STEP: f64 = 0.05;
    /// Shorter stretches are hidden by hangers and couplings.
    const MIN_GAP: f64 = 0.15;
    for e in &mut b.truth.elements {
        let (start, end) = e.shape.ends();
        match e.class {
            // A panel on a wall never shows on both sides.
            ItemType::Equipment | ItemType::Vehicle | ItemType::Furniture => continue,
            ItemType::ParkingSpace => continue,
            // Small: seen or not.
            ItemType::Sprinkler | ItemType::Stair => {
                if !shows(&e.shape, |p, out| {
                    stations.iter().any(|s| scene.sees(*s, p, out))
                }) {
                    e.unseen = vec![[0.0, length(sub(end, start))]];
                }
                continue;
            }
            _ => {}
        }
        let (axis, long) = (unit(sub(end, start)), length(sub(end, start)));
        let steps = (long / STEP).ceil() as usize;
        let mut gaps: Vec<[f64; 2]> = vec![];
        for k in 0..steps {
            let from = k as f64 * STEP;
            let to = (from + STEP).min(long);
            let center = add(start, mul(axis, (from + to) / 2.0));
            let sees = |p: V3, normal: V3| stations.iter().any(|s| scene.sees(*s, p, normal));
            let seen = match e.shape {
                Shape::Cylinder { radius, .. } => round_is_seen(center, axis, radius, &sees),
                Shape::Box { width, height, .. } => {
                    box_is_seen(center, axis, [width / 2.0, height / 2.0], &sees)
                }
                _ => true,
            };
            if seen {
                continue;
            }
            match gaps.last_mut() {
                Some(g) if g[1] >= from - 1e-9 => g[1] = to,
                _ => gaps.push([from, to]),
            }
        }
        gaps.retain(|g| g[1] - g[0] >= MIN_GAP);
        e.unseen = gaps;
    }
}

/// Marks what sits on pipes and what no scanner could see well enough.
fn mark_hidden(b: &mut Building, scene: &Scene, stations: &[V3]) {
    let details = b
        .truth
        .elements
        .iter_mut()
        .filter_map(|e| e.detail.as_mut());
    for b in details.filter(|d| !d.replaces).flat_map(|d| &mut d.bodies) {
        let (start, end) = b.shape.ends();
        let (axis, middle) = (unit(sub(end, start)), mul(add(start, end), 0.5));
        let sees = |p: V3, out: V3| stations.iter().any(|s| scene.sees(*s, p, out));
        let shown = match b.shape {
            Shape::Cylinder { radius, .. } => {
                let (side, up) = across(axis);
                let around = |k: usize| {
                    let (s, c) = (k as f64 * std::f64::consts::TAU / 24.0).sin_cos();
                    add(mul(side, c), mul(up, s))
                };
                let rim = (0..24).filter(|k| {
                    let out = around(*k);
                    sees(add(middle, mul(out, radius)), out)
                });
                let face = |p: V3, out: V3| {
                    let on = |k: &usize| sees(add(p, mul(around(*k), 0.8 * radius)), out);
                    (0..24).filter(on).count()
                };
                let flat = face(start, mul(axis, -1.0)).max(face(end, axis));
                rim.count() >= 7 || b.role == "handwheel" && flat >= 16
            }
            Shape::Box { height, up, .. } => {
                let far = mul(up, height / 2.0);
                let on = |k: i32| add(middle, mul(axis, f64::from(k) * 0.015));
                let top = (-4..=4).filter(|k| sees(add(on(*k), far), up)).count();
                let down = mul(up, -1.0);
                let low = (-4..=4).filter(|k| sees(sub(on(*k), far), down)).count();
                top.max(low) >= 7
            }
            _ => true,
        };
        if !shown {
            b.basis = Basis::Inferred;
        }
    }
}

/// Whether a good part of a short round thing, or of the top or a side of a
/// step, can be seen.
fn shows(shape: &Shape, sees: impl Fn(V3, V3) -> bool) -> bool {
    let (start, end) = shape.ends();
    let (axis, long) = (unit(sub(end, start)), length(sub(end, start)));
    let at = |t: f64| add(start, mul(axis, t * long));
    match shape {
        Shape::Cylinder { radius, .. } => {
            // The plate at the end tells most.
            let (side, up) = across(axis);
            let seen = (0..48).filter(|i| {
                let (s, c) = (f64::from(*i) * std::f64::consts::TAU / 12.0).sin_cos();
                let out = add(mul(side, c), mul(up, s));
                let t = [0.1, 0.35, 0.95, 1.0][*i as usize / 12];
                sees(add(at(t), mul(out, *radius)), out)
            });
            seen.count() >= 6
        }
        Shape::Box { width, height, .. } => {
            let (side, up) = across(axis);
            let part = |out: V3, far: f64, along: V3, reach: f64| {
                let seen = (0..30).filter(|i| {
                    let (t, k) = (f64::from(i / 3) / 10.0 + 0.05, f64::from(i % 3 - 1));
                    let p = add(at(t), add(mul(out, far), mul(along, 0.8 * k * reach)));
                    sees(p, out)
                });
                seen.count() >= 10
            };
            let (w, h) = (width / 2.0, height / 2.0);
            part(up, h, side, w) || part(side, w, up, h) || part(mul(side, -1.0), w, up, h)
        }
        _ => true,
    }
}

fn round_is_seen(center: V3, axis: V3, radius: f64, sees: &impl Fn(V3, V3) -> bool) -> bool {
    const SIDES: usize = 24;
    /// A third of a half circle; a narrower strip could be anything.
    const MIN_SIDES: usize = 4;
    let (side, _) = across(axis);
    let up = cross(side, axis);
    let seen = (0..SIDES).filter(|i| {
        let (s, c) = (*i as f64 / SIDES as f64 * std::f64::consts::TAU).sin_cos();
        let normal = add(mul(side, c), mul(up, s));
        sees(add(center, mul(normal, radius)), normal)
    });
    seen.count() >= MIN_SIDES
}

/// Needs half of the top or the underside, and half of a side next to it.
fn box_is_seen(center: V3, axis: V3, half: [f64; 2], sees: &impl Fn(V3, V3) -> bool) -> bool {
    const PLACES: usize = 8;
    let (side, up) = across(axis);
    let face = |out: V3, far: f64, along: V3, reach: f64| {
        let seen = (0..PLACES).filter(|i| {
            let k = (*i as f64 + 0.5) / PLACES as f64 * 2.0 - 1.0;
            let p = add(center, add(mul(out, far), mul(along, k * reach)));
            sees(p, out)
        });
        2 * seen.count() >= PLACES
    };
    let either = |out: V3, far: f64, along: V3, reach: f64| {
        face(out, far, along, reach) || face(mul(out, -1.0), far, along, reach)
    };
    either(up, half[1], side, half[0]) && either(side, half[0], up, half[1])
}
