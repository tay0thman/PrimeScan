//! Opening a scan file: what kind it is, and in which units if it does not say.

use super::App;
use crate::tasks::{Outcome, Task};
use crate::units::Units;
use eframe::egui;
use s2p_core::clouds::{kind_of, Kind, Unit, ENDINGS};
use s2p_core::info::info;
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, TryRecvError};

/// Scan files that were chosen, and are not being loaded yet.
pub(super) enum Opening {
    /// Large files of text take a while to look through.
    Looking(Vec<PathBuf>, Receiver<Result<Found, String>>),
    /// Only the user can know their units.
    Asking {
        scans: Vec<PathBuf>,
        found: Found,
        unit: Unit,
    },
}

/// What the files say that do not say their units.
#[derive(Default)]
pub(super) struct Found {
    kinds: Vec<Kind>,
    /// Where the building begins and ends in the units of the files.
    span: Option<[[f64; 3]; 2]>,
    /// More that they say, such as the name of a coordinate system.
    remarks: Vec<String>,
}

impl Found {
    fn size(&self) -> Option<[f64; 3]> {
        let [lo, hi] = self.span?;
        Some([0, 1, 2].map(|i| hi[i] - lo[i]))
    }

    fn question(&self, all: usize) -> String {
        let text = match (self.kinds.as_slice(), all) {
            ([kind], 1) => format!("This {kind} file does not say in which units it is."),
            (some, n) if some.len() == n => {
                format!("These {n} files do not say in which units they are.")
            }
            (some, n) => format!(
                "{} of these {n} files do not say in which units they are.",
                some.len()
            ),
        };
        match self.span {
            Some(_) => format!("{text} Which size is right?"),
            None => text,
        }
    }
}

fn look(scans: &[PathBuf]) -> Result<Found, String> {
    let mut found = Found::default();
    for scan in scans {
        let name = scan.file_name().unwrap_or_default().to_string_lossy();
        let i = info(scan).map_err(|e| match scans.len() {
            1 => e.to_string(),
            _ => format!("{name}: {e}"),
        })?;
        if i.unit_m.is_some() {
            continue;
        }
        found.kinds.push(i.kind);
        if let Some([a, b]) = i.span {
            let [lo, hi] = found.span.unwrap_or([a, b]);
            found.span = Some([
                [0, 1, 2].map(|i| lo[i].min(a[i])),
                [0, 1, 2].map(|i| hi[i].max(b[i])),
            ]);
        }
        for text in i.scans.iter().flat_map(|s| &s.scan.warnings) {
            if found.remarks.len() < 3 && !found.remarks.contains(text) {
                found.remarks.push(text.clone());
            }
        }
    }
    Ok(found)
}

/// The first unit that makes a building of a usual size out of it.
fn likely(size: Option<[f64; 3]>) -> Unit {
    let Some([x, y, z]) = size else {
        return Unit::Meter;
    };
    let usual = |u: &Unit| {
        let (wide, high) = (x.max(y) * u.meters(), z * u.meters());
        (4.0..1500.0).contains(&wide) && (2.0..120.0).contains(&high)
    };
    Unit::ALL.into_iter().find(usual).unwrap_or(Unit::Meter)
}

/// The size of a building in one unit, for people.
fn as_size(size: [f64; 3], unit: Unit, units: Units) -> String {
    let [x, y, z] = size.map(|v| {
        let m = v * unit.meters();
        match units {
            Units::FeetInches => format!("{:.0}'", m / 0.3048),
            Units::Metric => format!("{m:.1} m"),
        }
    });
    format!("{x} x {y}, {z} high")
}

impl App {
    /// Asks for one or several scan files.
    pub(super) fn load_scan(&mut self) {
        let dialog = rfd::FileDialog::new()
            .set_title("Open a laser scan, one or several files")
            .add_filter("Point clouds", &ENDINGS)
            .add_filter("All files", &["*"]);
        if let Some(scans) = dialog.pick_files() {
            self.choose(scans);
        }
    }

    /// Looks what kinds of scans these are, then asks for what is missing.
    pub fn choose(&mut self, scans: Vec<PathBuf>) {
        self.outcome = None;
        let mut is_e57 = !scans.is_empty();
        for scan in &scans {
            match kind_of(scan) {
                Err(e) => {
                    let name = scan.file_name().unwrap_or_default().to_string_lossy();
                    self.outcome = Some(Outcome::Failed(format!("{name}: {e}")));
                    return;
                }
                Ok(kind) => is_e57 &= kind == Kind::E57,
            }
        }
        if is_e57 {
            self.load(scans, None);
            return;
        }
        let (send, found) = channel();
        let (paths, ctx) = (scans.clone(), self.ctx.clone());
        std::thread::spawn(move || {
            // Nobody listens any more if other files were chosen.
            let _ = send.send(look(&paths));
            ctx.request_repaint();
        });
        self.opening = Some(Opening::Looking(scans, found));
    }

    /// Asks for a folder for the prepared points, and starts.
    fn load(&mut self, scans: Vec<PathBuf>, unit: Option<Unit>) {
        // Several files often lie in a folder with the name of the building.
        let named = match scans.as_slice() {
            [one] => one.file_stem(),
            all => all.first().and_then(|s| s.parent()?.file_name()),
        };
        let name = named.unwrap_or_default().to_string_lossy();
        let dialog = rfd::FileDialog::new()
            .set_title("New folder for this project, on a fast local drive")
            .set_file_name(format!("{name} project"));
        if let Some(work) = dialog.save_file() {
            self.open(work.clone());
            self.scans.clone_from(&scans);
            self.start(Task::Load { scans, work, unit });
        }
    }

    pub(super) fn opening_window(&mut self, ui: &egui::Ui) {
        let window = |title: &str| {
            egui::Window::new(title.to_owned())
                .id(egui::Id::unique("opening"))
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, [-165.0, 0.0])
        };
        match self.opening.take() {
            None => {}
            Some(Opening::Looking(scans, found)) => match found.try_recv() {
                Ok(Ok(found)) if found.kinds.is_empty() => self.load(scans, None),
                Ok(Ok(found)) => {
                    let unit = likely(found.size());
                    self.opening = Some(Opening::Asking { scans, found, unit });
                    self.ctx.request_repaint();
                }
                Ok(Err(e)) => self.outcome = Some(Outcome::Failed(e)),
                Err(TryRecvError::Disconnected) => {
                    let text = "This file could not be looked through";
                    self.outcome = Some(Outcome::Failed(text.into()));
                }
                Err(TryRecvError::Empty) => {
                    let mut close = false;
                    window("Open scan").show(ui.ctx(), |ui| {
                        ui.set_width(300.0);
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label(match scans.len() {
                                1 => "Looking through the file".to_owned(),
                                n => format!("Looking through {n} files"),
                            });
                        });
                        close = ui.button("Cancel").clicked();
                    });
                    self.opening = (!close).then_some(Opening::Looking(scans, found));
                }
            },
            Some(Opening::Asking {
                scans,
                found,
                mut unit,
            }) => {
                let (mut go, mut close) = (false, false);
                window("Units of this scan").show(ui.ctx(), |ui| {
                    ui.set_width(380.0);
                    ui.label(found.question(scans.len()));
                    found.remarks.iter().for_each(|r| {
                        ui.weak(r);
                    });
                    egui::Grid::new("units").num_columns(2).show(ui, |ui| {
                        for u in Unit::ALL {
                            ui.radio_value(&mut unit, u, u.to_string());
                            if let Some(size) = found.size() {
                                ui.weak(as_size(size, u, self.settings.units));
                            }
                            ui.end_row();
                        }
                    });
                    ui.horizontal(|ui| {
                        go = ui.button("Continue...").clicked();
                        close = ui.button("Cancel").clicked();
                    });
                });
                if go {
                    self.load(scans, Some(unit));
                } else if !close {
                    self.opening = Some(Opening::Asking { scans, found, unit });
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_likely_unit_gives_a_building() {
        assert_eq!(likely(Some([60.0, 40.0, 12.0])), Unit::Meter);
        assert_eq!(likely(Some([4000.0, 900.0, 140.0])), Unit::Foot);
        assert_eq!(
            likely(Some([60_000.0, 40_000.0, 12_000.0])),
            Unit::Millimeter
        );
        assert_eq!(likely(Some([1e-3, 1e-3, 1e-3])), Unit::Meter);
        assert_eq!(likely(None), Unit::Meter);
        let text = as_size([100.0, 50.0, 30.0], Unit::Foot, Units::FeetInches);
        assert_eq!(text, "100' x 50', 30' high");
    }
}
