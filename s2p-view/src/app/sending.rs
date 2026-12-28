//! The choices for sending the model to Revit.

use super::App;
use crate::layers::Layers;
use crate::revit::Sending;
use crate::scene::Scene;
use crate::tasks::Task;
use eframe::egui::{self, RichText};
use s2p_core::items::ItemType;

/// While they are on the screen.
#[derive(Clone, Copy, Debug)]
pub(super) struct Choices {
    native: bool,
    detailed: bool,
    /// Leaves everything outside of the limit box as it is.
    only_in_box: bool,
}

/// Types with elements whose model is switched off.
fn hidden_types(scene: &Scene, layers: &Layers) -> Vec<ItemType> {
    ItemType::ALL
        .into_iter()
        .filter(|t| !layers.item(*t).model && scene.element_count(*t) > 0)
        .collect()
}

/// Ids and names of the levels that are switched off.
fn hidden_levels(scene: &Scene, layers: &Layers) -> Vec<(String, String)> {
    let levels = scene.levels.iter().zip(&layers.levels);
    levels
        .filter(|(_, on)| !**on)
        .map(|(l, _)| (l.id.clone(), l.name.clone()))
        .collect()
}

impl App {
    pub(super) fn send_button(&mut self, ui: &mut egui::Ui, ready: bool) {
        if ui
            .add_enabled(ready, egui::Button::new("Send to Revit..."))
            .on_hover_text(
                "Brings the model into the project that is open in Revit, or updates what is \
                 there. Types and levels that are switched off are left out",
            )
            .clicked()
        {
            self.send = Some(Choices {
                native: self.settings.revit.native,
                detailed: self.settings.style.detailed,
                only_in_box: self.layers.limit.is_some(),
            });
        }
    }

    pub(super) fn send_window(&mut self, ui: &egui::Ui) {
        let Some(mut choice) = self.send else {
            return;
        };
        let scene = self.engine.scene();
        let types = hidden_types(scene, &self.layers);
        let levels = hidden_levels(scene, &self.layers);
        let limit = self.layers.limit.is_some();
        let (mut send, mut close) = (false, false);
        egui::Window::new("Send to Revit")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [-165.0, 0.0])
            .show(ui.ctx(), |ui| {
                ui.set_width(400.0);
                ui.label(
                    "Goes to the project that is open in Revit. What was sent before is \
                     updated and stays the same elements there.",
                );
                ui.add_space(4.0);
                ui.radio_value(&mut choice.native, false, "Shapes, exactly as measured");
                ui.radio_value(&mut choice.native, true, "Real pipes and ducts of Revit")
                    .on_hover_text("Everything else still comes in as shapes");
                ui.checkbox(&mut choice.detailed, "Real profiles and parts")
                    .on_hover_text("Where they are known. Otherwise the clean model");
                if limit {
                    ui.checkbox(&mut choice.only_in_box, "Only what is in the limit box")
                        .on_hover_text("Everything outside of it stays in Revit as it is");
                }
                ui.add_space(4.0);
                if types.is_empty() && levels.is_empty() {
                    ui.weak("Everything is sent. Switch off a type under Model to leave it out.");
                } else {
                    let names = types.iter().map(|t| t.label().to_owned());
                    let names: Vec<_> = names.chain(levels.iter().map(|l| l.1.clone())).collect();
                    ui.label(RichText::new(format!("Left out: {}", names.join(", "))).strong());
                    ui.label(
                        "They are switched off here. If they are in Revit, they are taken out.",
                    );
                }
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    send = ui.button("Send").clicked();
                    close = ui.button("Cancel").clicked();
                });
            });
        self.send = (!send && !close).then_some(choice);
        if !send {
            return;
        }
        self.settings.revit.native = choice.native;
        let origin = scene.origin;
        let limit = self.layers.limit.filter(|_| choice.only_in_box);
        let what = Sending {
            native: choice.native,
            detailed: choice.detailed,
            without: types.iter().map(|t| t.id().to_owned()).collect(),
            without_levels: levels.into_iter().map(|l| l.0).collect(),
            only_in: limit.map(|b| {
                let (c, s) = (b.center + origin, b.half * 2.0);
                [c.x, c.y, c.z, s.x, s.y, s.z, b.turn.to_degrees()]
            }),
        };
        if let Some(work) = self.folder.clone() {
            let python = self.settings.revit.python.clone();
            self.start(Task::Send { work, what, python });
        }
    }
}
