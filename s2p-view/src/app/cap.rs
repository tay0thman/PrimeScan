//! Moving through the building with the cap of a 3D mouse.

use super::App;
use crate::camera::Preset;
use crate::spacemouse::Button;
use eframe::egui;
use glam::{DVec2, DVec3};
use s2p_core::elements::Element;
use serde::{Deserialize, Serialize};
use std::time::{Duration, Instant};

/// Remembered between runs.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CapSettings {
    pub speed: f64,
    /// The cap moves the viewer instead of the building.
    pub fly: bool,
    /// Sideways, up and down, nearer and farther, turning, tilting.
    pub reverse: [bool; 5],
}

impl Default for CapSettings {
    fn default() -> Self {
        Self {
            speed: 1.0,
            fly: false,
            reverse: [false; 5],
        }
    }
}

/// A movement that is going on.
#[derive(Clone, Copy)]
pub(super) struct Gesture {
    last: Instant,
    /// When the distance to the middle of the picture was last looked up.
    looked: Instant,
    ahead: f64,
    /// What it turns about, as long as the cap is turned.
    pivot: Option<DVec3>,
}

/// Pushed all the way, the cap moves by the distance to what is in the middle
/// of the picture in one second, and turns by this many radians.
const TURN: f64 = 1.4;
/// Slower than this near a surface, nobody would get through a wall.
const CLOSEST: f64 = 0.7;

impl App {
    pub(super) fn follow_cap(&mut self, ui: &egui::Ui) {
        let measuring_speed = self.bench.as_ref().is_some_and(|b| !b.is_finished());
        // The cap also moves Rhino, Revit and others. Only one at a time.
        let ours = ui.input(|i| i.focused) && !measuring_speed;
        for button in self.space_mouse.pressed() {
            if ours {
                match button {
                    Button::Fit => self.fitted = true,
                    Button::Top => self.look(Preset::Top),
                    Button::Front => self.look(Preset::Front),
                    Button::Right => self.look(Preset::Right),
                    Button::Perspective => self.look(Preset::Perspective),
                }
            }
        }
        let motion = self.space_mouse.motion();
        if !ours || motion.is_still() {
            self.gesture = None;
            return;
        }
        ui.ctx().request_repaint();

        let now = Instant::now();
        let before = self.gesture;
        let mut g = before.unwrap_or(Gesture {
            last: now - Duration::from_millis(16),
            looked: now,
            ahead: self.camera.distance,
            pivot: None,
        });
        let middle = self.size_f() / 2.0;
        let reach = self.engine.reach(&self.camera);
        if before.is_none() || g.looked.elapsed() > Duration::from_millis(150) {
            g.looked = now;
            if let Some(depth) = self.depth_near(middle) {
                self.camera.focus_at_depth(depth, reach);
            }
            // In a parallel view, this is the size of the picture.
            g.ahead = self.camera.distance;
        }
        let CapSettings {
            speed,
            fly,
            reverse,
        } = self.settings.cap;
        let sign = reverse.map(|r| if r == fly { 1.0 } else { -1.0 });
        // After a hitch, it must not jump.
        let seconds = (now - g.last).as_secs_f64().min(0.05) * speed;
        g.last = now;

        let shift = motion.shift * DVec3::new(sign[0], sign[1], sign[2]);
        let turn = DVec2::new(motion.turn.x * sign[4], motion.turn.y * sign[3]);
        if turn == DVec2::ZERO {
            g.pivot = None;
        } else if g.pivot.is_none() {
            g.pivot = Some(self.turning_point());
        }
        let pivot = match g.pivot {
            Some(_) if fly => self.camera.eye(reach),
            Some(p) => p,
            None => self.camera.target,
        };
        self.camera.follow_cap(
            shift * g.ahead.max(CLOSEST) * seconds,
            turn * TURN * seconds,
            pivot,
        );
        self.gesture = Some(g);
        self.moved();
    }

    /// The selected element if it is in the picture, or what is in its middle.
    fn turning_point(&self) -> DVec3 {
        let elements = self.engine.scene().elements.as_ref();
        let selected = self.selected.and_then(|i| elements?.elements.get(i));
        let middle = |e: &Element| {
            let (a, b) = e.shape.ends();
            (DVec3::from_array(a) + DVec3::from_array(b)) / 2.0
        };
        let size = self.size_f();
        let reach = self.engine.reach(&self.camera);
        let in_picture = |p: &DVec3| {
            let line = self.camera.line_on_screen([*p; 2], size, reach);
            line.is_some_and(|[a, _]| a.cmpge(DVec2::ZERO).all() && a.cmple(size).all())
        };
        let selected = selected.map(middle).filter(in_picture);
        // The target was just moved to what is in the middle.
        selected.unwrap_or(self.camera.target)
    }

    pub(super) fn cap_settings(&mut self, ui: &mut egui::Ui) {
        if !self.space_mouse.is_connected() {
            return;
        }
        let cap = &mut self.settings.cap;
        egui::CollapsingHeader::new("3D mouse").show(ui, |ui| {
            ui.horizontal(|ui| {
                let name = ui.label("Speed").id;
                let slider = egui::Slider::new(&mut cap.speed, 0.2..=5.0).logarithmic(true);
                ui.add(slider.show_value(false)).labelled_by(name);
            });
            ui.horizontal(|ui| {
                ui.label("The cap moves");
                ui.radio_value(&mut cap.fly, false, "the building")
                    .on_hover_text("As if it were in your hand, like in Rhino and Revit");
                ui.radio_value(&mut cap.fly, true, "me")
                    .on_hover_text("Flies through the building");
            });
            ui.label("Reverse");
            ui.horizontal_wrapped(|ui| {
                let names = ["Sideways", "Up/down", "Near/far", "Turn", "Tilt"];
                for (on, name) in cap.reverse.iter_mut().zip(names) {
                    ui.checkbox(on, name);
                }
            });
            if ui.button("Usual settings").clicked() {
                *cap = CapSettings::default();
            }
        });
    }
}
