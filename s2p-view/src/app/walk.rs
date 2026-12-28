//! Walking through the building with the arrow keys, at eye height.

use super::{floors_under, App};
use eframe::egui::{self, Key};
use glam::{DVec2, DVec3};
use s2p_core::items::ItemType;
use std::time::Instant;

/// From the floor to the eyes.
pub const EYES: f64 = 1.65;
/// In a second, in meters and radians.
const PACE: f64 = 2.0;
const LIFT: f64 = 1.0;
const TURN: f64 = 1.4;
/// With Shift.
const FASTER: f64 = 3.0;
/// Highest step up, and deepest one down.
const STEP: [f64; 2] = [0.55, 1.2];
/// Someone this high over a floor flies over the building.
const FLYING: f64 = 3.5;
/// The eyes stay this high over the floor, and this far under the next one.
const LOWEST: f64 = 0.2;
const HIGHEST: f64 = 0.4;
/// Highest one over a floor with none above it.
const HIGH: f64 = 15.0;
/// Part of the window that a drawing moves in a second.
const PAN: f64 = 0.5;
/// How fast the eyes follow the feet, in seconds.
const SMOOTH: f64 = 0.15;

/// A walk that is going on.
#[derive(Clone, Copy)]
pub(super) struct Walk {
    last: Instant,
    /// Where the eyes are going to be, and how far they are from it.
    at: DVec3,
    off: DVec3,
    /// How far the eyes are over their usual height.
    lift: f64,
    /// Follows the floor. Not while only turning on the spot.
    on_foot: bool,
    /// Looks straight ahead again after looking down on the building.
    level: bool,
}

/// What the keys say.
#[derive(Clone, Copy, Default, PartialEq)]
struct Keys {
    ahead: f64,
    /// To the right, and up.
    side: f64,
    up: f64,
    /// Counterclockwise as seen from above.
    turn: f64,
    floors: i32,
    fast: bool,
}

impl Keys {
    fn read(ui: &egui::Ui) -> Self {
        ui.input(|i| {
            if !i.focused || i.modifiers.alt {
                return Self::default();
            }
            let both = |a: Key, b: Key| f64::from(i.key_down(a)) - f64::from(i.key_down(b));
            let (up, left) = (
                both(Key::ArrowUp, Key::ArrowDown),
                both(Key::ArrowLeft, Key::ArrowRight),
            );
            let fast = i.modifiers.shift;
            if i.modifiers.command {
                return Self {
                    side: -left,
                    up,
                    fast,
                    ..Self::default()
                };
            }
            Self {
                ahead: up,
                turn: left,
                floors: i32::from(i.key_pressed(Key::PageUp))
                    - i32::from(i.key_pressed(Key::PageDown)),
                fast,
                ..Self::default()
            }
        })
    }

    fn is_still(&self) -> bool {
        self.turn == 0.0 && !self.goes()
    }

    fn goes(&self) -> bool {
        self.ahead != 0.0 || self.floors != 0 || self.shifts()
    }

    /// Moves without turning, as with Ctrl.
    fn shifts(&self) -> bool {
        self.side != 0.0 || self.up != 0.0
    }

    fn pace(&self) -> f64 {
        if self.fast {
            FASTER
        } else {
            1.0
        }
    }
}

impl App {
    pub(super) fn walk(&mut self, ui: &egui::Ui) {
        // A field that is being edited uses the same keys.
        let typing = ui.ctx().memory(|m| m.focused().is_some());
        let busy = self.bench.as_ref().is_some_and(|b| !b.is_finished());
        let keys = if typing || busy {
            Keys::default()
        } else {
            Keys::read(ui)
        };
        // Whatever else moved the view ends the walk.
        let eye = self.camera.eye(0.0);
        let mut going = self.walk.take().filter(|w| {
            let mine = eye.distance(w.at + w.off) < 1e-3 && !self.camera.parallel;
            mine && (w.on_foot || !keys.goes())
        });
        if going.is_none() && keys.shifts() && self.standing().is_none() {
            // From outside and in a drawing, there is nothing to stand on.
            let seconds = ui.input(|i| f64::from(i.stable_dt)).min(0.05);
            let height = self.size_f().y;
            let way = DVec2::new(-keys.side, keys.up) * keys.pace();
            self.camera.pan(way * PAN * height * seconds, height);
            self.moved();
            ui.ctx().request_repaint();
            return;
        }
        if going.is_none() && !keys.is_still() {
            going = Some(self.set_out(keys));
        }
        let Some(mut w) = going else {
            return;
        };
        let now = Instant::now();
        // After a hitch, it must not jump.
        let seconds = (now - w.last).as_secs_f64().min(0.05);
        w.last = now;

        self.camera.yaw += keys.turn * TURN * seconds;
        if w.on_foot {
            let far = keys.pace() * seconds;
            // Negative to the right, as angles go the other way around.
            let way = DVec2::from_angle(self.camera.yaw).rotate(DVec2::new(keys.ahead, -keys.side));
            w.at += (way * PACE * far).extend(0.0);
            let feet = w.at.z - EYES - w.lift;
            let next = match keys.floors {
                0 => self.ground(w.at.with_z(feet)).unwrap_or(feet),
                n => self.other_floor(w.at.with_z(feet), n).unwrap_or(feet),
            };
            // The eyes do not jump with every step.
            w.off.z -= next - feet;
            if keys.up != 0.0 {
                let most = self.next_floor(next).map_or(HIGH, |z| z - next - HIGHEST);
                let eyes = EYES + w.lift + keys.up * LIFT * far;
                w.lift = eyes.clamp(LOWEST, most.max(EYES)) - EYES;
            }
            w.at.z = next + EYES + w.lift;
            self.lift = w.lift;
        }
        let left = (-seconds / SMOOTH).exp();
        w.off *= left;
        if w.level {
            self.camera.pitch *= left;
        }
        let there = w.off.length() < 2e-3 && !(w.level && self.camera.pitch.abs() > 2e-3);
        if there {
            w.off = DVec3::ZERO;
            w.level = false;
        }
        self.camera.stand(w.at + w.off);
        self.moved();
        if !(there && keys.is_still()) {
            self.walk = Some(w);
            ui.ctx().request_repaint();
        }
    }

    /// The floor right here and how far the eyes are over their usual height,
    /// unless this is a drawing or far above the building.
    fn standing(&self) -> Option<(f64, f64)> {
        if self.camera.parallel {
            return None;
        }
        let eye = self.camera.eye(0.0);
        let off = |z: f64, lift: f64| (eye.z - z - EYES - lift).abs();
        // Still as high as the last walk went, more or less.
        let raised = self.ground(eye.with_z(eye.z - EYES - self.lift));
        if let Some(z) = raised.filter(|z| off(*z, self.lift) < off(*z, 0.0)) {
            return Some((z, self.lift));
        }
        let feet = eye.with_z(eye.z - EYES);
        let floors = floors_under(self.engine.scene(), self.engine.bodies(), eye, false);
        let known = self.ground(feet).or(floors.first().map(|f| f.z));
        let floor = match known {
            Some(z) => (eye.z - z < FLYING).then_some(z),
            // Nothing is known of floors yet.
            None => self.engine.scene().levels.is_empty().then_some(feet.z),
        };
        floor.map(|z| (z, 0.0))
    }

    /// On the floor right here, or if this is far above the building or a
    /// drawing, on what is in the middle of the picture.
    fn set_out(&mut self, keys: Keys) -> Walk {
        /// A hair more than a frame, so that a short press does something.
        const FIRST: std::time::Duration = std::time::Duration::from_millis(16);
        let last = Instant::now() - FIRST;
        let on_foot = keys.goes() || self.camera.parallel;
        let eye = self.camera.eye(0.0);
        let mut w = Walk {
            last,
            at: eye,
            off: DVec3::ZERO,
            lift: 0.0,
            on_foot,
            level: false,
        };
        if !on_foot {
            return w;
        }
        // What was far away is not what the next turn of the wheel is about.
        const AHEAD: f64 = 5.0;
        if let Some((z, lift)) = self.standing() {
            w.lift = lift;
            w.at.z = z + EYES + lift;
            w.off.z = eye.z - w.at.z;
            self.camera.distance = self.camera.distance.min(AHEAD);
            self.camera.stand(eye);
            return w;
        }
        let (size, reach) = (self.size_f(), self.engine.reach(&self.camera));
        let middle = size / 2.0;
        let seen = self.depth_near(middle);
        let place = seen.map(|d| self.camera.point_at(middle, size, reach, d));
        let place = place.unwrap_or(self.camera.target);
        let floors = floors_under(self.engine.scene(), self.engine.bodies(), place, false);
        w.at = place.with_z(floors.first().map_or(place.z, |f| f.z) + EYES);
        w.off = if self.camera.parallel {
            DVec3::ZERO
        } else {
            eye - w.at
        };
        w.level = true;
        if self.camera.parallel {
            (self.camera.parallel, self.camera.pitch) = (false, 0.0);
        }
        self.camera.distance = self.camera.distance.min(AHEAD);
        self.camera.stand(w.at + w.off);
        w
    }

    /// Height of the floor or the tread that the next step at a place is on.
    fn ground(&self, feet: DVec3) -> Option<f64> {
        let scene = self.engine.scene();
        let from = feet.z + STEP[0];
        let elements = scene.elements.iter().flat_map(|f| &f.elements);
        let trodden = |c: ItemType| matches!(c, ItemType::Floor | ItemType::Stair);
        let near = |z: &f64| *z > feet.z - STEP[1] && *z < from;
        let fitted = (elements.zip(self.engine.bodies()))
            .filter(|(e, _)| trodden(e.class))
            .filter_map(|(_, b)| b.hit(feet.with_z(from), DVec3::NEG_Z))
            .map(|down| from - down)
            .filter(near)
            .max_by(f64::total_cmp);
        // Over a shaft, one stays on the level.
        let levels = scene.levels.iter().map(|l| l.z_floor).filter(near);
        fitted.or(levels.max_by(f64::total_cmp))
    }

    /// The next level over a floor.
    fn next_floor(&self, floor: f64) -> Option<f64> {
        let levels = self.engine.scene().levels.iter().map(|l| l.z_floor);
        levels.filter(|z| *z > floor + 2.0).min_by(f64::total_cmp)
    }

    /// The floor some levels up or down from a place.
    fn other_floor(&self, feet: DVec3, steps: i32) -> Option<f64> {
        let scene = self.engine.scene();
        let mut levels: Vec<f64> = scene.levels.iter().map(|l| l.z_floor).collect();
        levels.sort_by(f64::total_cmp);
        let own = levels.iter().rposition(|z| *z < feet.z + STEP[0]);
        let next = own.map_or(-1, |i| i as i32) + steps;
        let z = *levels.get(usize::try_from(next).ok()?)?;
        Some(self.ground(feet.with_z(z)).unwrap_or(z))
    }
}
