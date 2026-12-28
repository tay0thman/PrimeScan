//! Made-up buildings that differ per seed, to test how floors are found.
//!
//! They contain what usually misleads a search for floors: desks, stairs with
//! landings, raised areas with ramps, mezzanines, openings, roofs, the ground
//! outside, and mirror images below a polished floor.

use crate::geom::V3;
use crate::rng::Rng;
use crate::synth::{Building, Zone};

const UP: V3 = [0.0, 0.0, 1.0];
const DOWN: V3 = [0.0, 0.0, -1.0];
const GRAY: [u8; 3] = [150, 150, 145];
const WHITE: [u8; 3] = [225, 225, 220];
const WOOD: [u8; 3] = [170, 130, 90];
const GRASS: [u8; 3] = [90, 130, 80];

/// Lowest and highest x and y.
#[derive(Clone, Copy, Debug)]
struct Area {
    x: [f64; 2],
    y: [f64; 2],
}

impl Area {
    fn new(x0: f64, y0: f64, x1: f64, y1: f64) -> Self {
        Self {
            x: [x0, x1],
            y: [y0, y1],
        }
    }

    fn length(&self) -> f64 {
        self.x[1] - self.x[0]
    }

    fn width(&self) -> f64 {
        self.y[1] - self.y[0]
    }

    fn zone(&self, z: f64) -> Zone {
        Zone {
            x: self.x,
            y: self.y,
            z,
        }
    }
}

struct Maker {
    b: Building,
    rng: Rng,
}

impl Maker {
    fn between(&mut self, lo: f64, hi: f64) -> f64 {
        lo + self.rng.unit() * (hi - lo)
    }

    fn chance(&mut self, share: f64) -> bool {
        self.rng.unit() < share
    }

    fn flat(&mut self, zone: usize, a: Area, z: f64, normal: V3, rgb: [u8; 3]) {
        if a.length() > 1e-6 && a.width() > 1e-6 {
            let u = [a.length(), 0.0, 0.0];
            let v = [0.0, a.width(), 0.0];
            self.b
                .rect(Some(zone), [a.x[0], a.y[0], z], u, v, normal, rgb);
        }
    }

    /// A flat area around an opening.
    fn flat_with_hole(&mut self, zone: usize, a: Area, hole: Area, z: f64, n: V3, rgb: [u8; 3]) {
        let (x, y) = (hole.x, hole.y);
        for part in [
            Area::new(a.x[0], a.y[0], x[0], a.y[1]),
            Area::new(x[1], a.y[0], a.x[1], a.y[1]),
            Area::new(x[0], a.y[0], x[1], y[0]),
            Area::new(x[0], y[1], x[1], a.y[1]),
        ] {
            self.flat(zone, part, z, n, rgb);
        }
    }

    /// Four walls seen from inside, or from outside if `sign` is -1.
    fn walls(&mut self, zone: usize, a: Area, z: f64, height: f64, sign: f64, rgb: [u8; 3]) {
        let tall = [0.0, 0.0, height];
        let (u, v) = ([a.length(), 0.0, 0.0], [0.0, a.width(), 0.0]);
        let [x0, x1] = a.x;
        let [y0, y1] = a.y;
        let l = Some(zone);
        self.b.rect(l, [x0, y0, z], u, tall, [0.0, sign, 0.0], rgb);
        self.b.rect(l, [x0, y1, z], u, tall, [0.0, -sign, 0.0], rgb);
        self.b.rect(l, [x0, y0, z], v, tall, [sign, 0.0, 0.0], rgb);
        self.b.rect(l, [x1, y0, z], v, tall, [-sign, 0.0, 0.0], rgb);
    }

    /// Two flights with a landing halfway, inside `shaft`.
    fn stairs(&mut self, zone: usize, shaft: Area, z: f64, rise: f64) {
        const TREAD: f64 = 0.28;
        let steps = (rise / 0.175).ceil();
        let riser = rise / steps;
        let half = (steps / 2.0).floor();
        let flight = shaft.width() / 2.0;
        let turn = shaft.x[0] + half * TREAD;
        for i in 1..half as i32 {
            let x = shaft.x[0] + f64::from(i - 1) * TREAD;
            let up = Area::new(x, shaft.y[0], x + TREAD, shaft.y[0] + flight);
            self.flat(zone, up, z + f64::from(i) * riser, UP, GRAY);
            let x = turn - f64::from(i) * TREAD;
            let on = Area::new(x, shaft.y[0] + flight, x + TREAD, shaft.y[1]);
            self.flat(zone, on, z + (half + f64::from(i)) * riser, UP, GRAY);
        }
        let landing = Area::new(turn, shaft.y[0], turn + 1.3, shaft.y[1]);
        self.flat(zone, landing, z + half * riser, UP, GRAY);
        self.flat(zone, landing, z + half * riser - 0.2, DOWN, WHITE);
    }
}

/// Stairwell size: two flights of 1.2 m, long enough for the tallest story.
const SHAFT: [f64; 2] = [6.0, 2.4];

pub(crate) fn varied(seed: u64, world_offset: V3) -> Building {
    let mut m = Maker {
        b: Building::new(world_offset),
        rng: Rng::stream(seed, 77, 0),
    };
    let plan = Area::new(0.0, 0.0, m.between(18.0, 34.0), m.between(12.0, 20.0));
    let shaft = Area::new(0.5, 0.5, 0.5 + SHAFT[0], 0.5 + SHAFT[1]);
    let stories = 1 + m.rng.below(5) as usize;
    let mut z = m.between(-9.0, 30.0);
    let ground_story = m.rng.below(2) as usize;
    let mut area = plan;

    for story in 0..stories {
        let tall = m.chance(0.3);
        let height = if tall {
            m.between(5.6, 7.0)
        } else {
            m.between(3.0, 4.8)
        };
        let slab = m.between(0.2, 0.45);
        let zone = m.b.zones.len();
        m.b.zones.push(area.zone(z));
        // Upper floors may be set back from the east.
        let above = if m.chance(0.3) {
            Area::new(0.0, 0.0, area.x[1] * m.between(0.6, 0.9), area.y[1])
        } else {
            area
        };

        let raised = m.chance(0.35);
        let split = area.x[1] * m.between(0.7, 0.9);
        let floor = if raised {
            // The east end is higher, reached by a 1:12 ramp.
            let up = m.between(0.15, 0.7);
            let high = Area::new(split, 0.0, area.x[1], area.y[1]);
            m.flat(zone, high, z + up, UP, GRAY);
            let run = 12.0 * up;
            let tilt = (1.0 + 1.0 / 144.0f64).sqrt();
            m.b.rect(
                Some(zone),
                [split - run, area.y[1] - 1.5, z],
                [run, 0.0, up],
                [0.0, 1.5, 0.0],
                [-1.0 / 12.0 / tilt, 0.0, 1.0 / tilt],
                GRAY,
            );
            Area::new(0.0, 0.0, split, area.y[1])
        } else {
            area
        };
        if story == 0 {
            m.flat(zone, floor, z, UP, GRAY);
        } else {
            m.flat_with_hole(zone, floor, shaft, z, UP, GRAY);
        }
        m.walls(zone, area, z, height - slab, 1.0, WHITE);

        // A hung ceiling over part of the story, the slab over the rest.
        let hung = z + (height - slab - m.between(0.3, 0.9)).max(2.4);
        let share = [0.0, 0.35, 0.8, 1.0][m.rng.below(4) as usize];
        let edge = area.x[1] * (1.0 - share);
        let covered = Area::new(edge.max(shaft.x[1] + 0.5), 0.0, area.x[1], area.y[1]);
        let bare = Area::new(0.0, 0.0, covered.x[0], area.y[1]);
        if share > 0.0 {
            m.flat(zone, covered, hung, DOWN, WHITE);
        }
        let open_to = if share > 0.0 { bare } else { area };
        let last = story + 1 == stories;
        if last {
            m.flat(zone, open_to, z + height - slab, DOWN, GRAY);
        } else {
            m.flat_with_hole(zone, open_to, shaft, z + height - slab, DOWN, GRAY);
            m.stairs(zone, shaft, z, height);
        }
        m.b.level(z, None);

        // Desks, in rows as in an open office.
        if m.chance(0.5) {
            let mut y = shaft.y[1] + 1.0;
            while y + 1.6 < area.y[1] - 2.0 {
                let row = Area::new(1.5, y, floor.x[1] - 5.0, y + 1.6);
                m.flat(zone, row, z + 0.74, UP, WOOD);
                m.flat(zone, row, z + 0.71, DOWN, WOOD);
                y += 3.6;
            }
        }
        // The ceiling mirrored in a polished floor, seen below that floor.
        if m.chance(0.3) {
            let part = Area::new(8.0, 4.0, 8.0 + (area.x[1] - 8.0) * 0.5, area.y[1]);
            m.flat(zone, part, 2.0 * z - hung, UP, WHITE);
        }
        // A mezzanine along the north wall.
        let top = z + m.between(2.7, 2.9);
        let overhead = if share > 0.0 { hung } else { z + height - slab };
        if tall && overhead - top > 2.1 && m.chance(0.6) {
            let part = Area::new(8.0, area.y[1] * 0.6, area.x[1], area.y[1]);

            m.flat(zone, part, top - 0.2, DOWN, GRAY);
            let own = m.b.zones.len();
            m.b.zones.push(part.zone(top));
            m.flat(own, part, top, UP, GRAY);
            m.b.level(top, None);
        }
        // The ground around the building, larger than the building.
        if story == ground_story && m.chance(0.5) {
            let ground = z - m.between(0.15, 0.6);
            let own = m.b.zones.len();
            let around = Area::new(-14.0, -14.0, plan.x[1] + 14.0, plan.y[1] + 14.0);
            let west = Area::new(-14.0, -14.0, 0.0, around.y[1]);
            m.b.zones.push(west.zone(ground));
            m.flat_with_hole(own, around, plan, ground, UP, GRASS);
            m.walls(own, plan, ground, height, -1.0, WHITE);
        }
        z += height;
        if last && m.chance(0.4) {
            let own = m.b.zones.len();
            m.b.zones.push(area.zone(z));
            m.flat(own, area, z, UP, GRAY);
            m.walls(own, area, z, 0.9, 1.0, GRAY);
            m.b.level(z, None);
        }
        area = above;
    }
    m.b
}
