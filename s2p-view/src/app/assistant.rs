//! What the window has to do with Claude Code and Codex: the switch, the
//! question before anything is sent, and the help if they cannot be reached.

use super::App;
use crate::limit::LimitBox;
use crate::tasks::{Task, With};
use eframe::egui::{self, Color32, RichText};
use glam::DVec2;
use s2p_ai::program::{check, Kind, State, Trouble};
use s2p_core::edit::can_undo;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver};

/// More areas than this are only started after a question.
pub const MOST_AREAS: usize = 24;
/// Areas looked at at the same time.
pub const TOGETHER: usize = 4;
/// Measured on generated floors.
const SECONDS_PER_AREA: usize = 80;

/// Remembered between runs. Nothing is sent before a person switches it on.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AiSettings {
    pub on: bool,
    pub kind: Kind,
    /// Where the programs are, if they are not found by themselves.
    pub paths: [Option<PathBuf>; 2],
    /// Models to use. Their own choice if empty.
    pub models: [String; 2],
    /// Projects whose pictures may be sent, and to which one.
    pub allowed: Vec<(Kind, PathBuf)>,
}

impl AiSettings {
    pub fn with(&self) -> With {
        let k = self.kind as usize;
        let model = self.models[k].trim();
        With {
            kind: self.kind,
            path: self.paths[k].clone(),
            model: (!model.is_empty()).then(|| model.to_owned()),
            most: MOST_AREAS,
        }
    }
}

/// What to start once everything is clear.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Plan {
    /// Search first, or only review what is there.
    pub search: bool,
}

/// The question before anything is sent.
#[derive(Clone, Debug)]
struct Ask {
    plan: Plan,
    /// How many areas there are, if that is why it asks.
    areas: Option<usize>,
    remember: bool,
}

#[derive(Default)]
pub struct Assistant {
    ask: Option<Ask>,
    /// The help is open, with what to start afterwards.
    wizard: Option<Option<Plan>>,
    /// What was last found out about each, and whether it was asked something.
    found: [Option<(State, bool)>; 2],
    checking: Option<(Kind, Receiver<(State, bool)>)>,
    /// What went wrong while it worked, which a short check does not notice.
    trouble: Option<Trouble>,
    /// Whether the folder has a review that can be taken back.
    pub can_undo: bool,
}

/// Where the pictures go.
fn maker(kind: Kind) -> &'static str {
    match kind {
        Kind::Claude => "Anthropic",
        Kind::Codex => "OpenAI",
    }
}

/// One for each of the areas that are looked at together.
pub fn area_color(n: usize, dark: bool) -> Color32 {
    const BRIGHT: [[u8; 3]; 6] = [
        [255, 170, 90],
        [120, 215, 140],
        [235, 150, 235],
        [250, 220, 100],
        [120, 200, 255],
        [255, 140, 140],
    ];
    const DEEP: [[u8; 3]; 6] = [
        [165, 80, 0],
        [20, 115, 45],
        [140, 40, 140],
        [120, 95, 0],
        [0, 90, 160],
        [175, 35, 35],
    ];
    let [r, g, b] = if dark { BRIGHT } else { DEEP }[n % 6];
    Color32::from_rgb(r, g, b)
}

/// The number of the area in a name such as `Claude, area 3`.
pub fn area_of(who: &str) -> usize {
    let n = who.rsplit(' ').next().and_then(|n| n.parse::<usize>().ok());
    n.map_or(0, |n| n.saturating_sub(1))
}

impl App {
    /// Searches, and lets the program review it if that is switched on.
    pub(super) fn analyze(&mut self) {
        let Some(work) = self.folder.clone() else {
            return;
        };
        if self.settings.ai.on {
            self.review(Plan { search: true });
            return;
        }
        let region = self.layers.limit.map(|b| b.region());
        self.start(Task::Analyze {
            work,
            region,
            card: self.settings.search_on_card,
            review: None,
        });
    }

    /// Starts right away only if that is allowed for this project.
    fn review(&mut self, plan: Plan) {
        let Some(work) = &self.folder else {
            return;
        };
        let ai = &self.settings.ai;
        if ai.allowed.iter().any(|(k, w)| *k == ai.kind && w == work) {
            self.start_review(plan, MOST_AREAS);
        } else {
            self.ai.ask = Some(Ask {
                plan,
                areas: None,
                remember: true,
            });
        }
    }

    fn start_review(&mut self, plan: Plan, most: usize) {
        let Some(work) = self.folder.clone() else {
            return;
        };
        let region = self.layers.limit.map(|b| b.region());
        let with = With {
            most,
            ..self.settings.ai.with()
        };
        let card = self.settings.search_on_card;
        self.start(if plan.search {
            Task::Analyze {
                work,
                region,
                card,
                review: Some(with),
            }
        } else {
            Task::Review {
                work,
                region,
                card,
                with,
            }
        });
    }

    /// After a search that left more than was expected.
    pub(super) fn ask_about(&mut self, areas: usize) {
        self.ai.ask = Some(Ask {
            plan: Plan { search: false },
            areas: Some(areas),
            remember: true,
        });
    }

    /// Shows the help, as a task could not reach the program.
    pub(super) fn unreachable(&mut self, kind: Kind, trouble: Trouble, plan: Plan) {
        self.settings.ai.kind = kind;
        self.ai.found[kind as usize] = None;
        self.ai.wizard = Some(Some(plan));
        self.check_program(false);
        // Its limit or silence only shows if it is asked.
        let asked = matches!(trouble, Trouble::Limit(_) | Trouble::NoAnswer(_));
        self.ai.trouble = asked.then_some(trouble);
    }

    pub(super) fn look_for_undo(&mut self) {
        self.ai.can_undo = self.folder.as_deref().is_some_and(can_undo);
    }

    /// Looks for the chosen program next to the window. With `ask`, it has to
    /// answer something.
    fn check_program(&mut self, ask: bool) {
        let kind = self.settings.ai.kind;
        let path = self.settings.ai.paths[kind as usize].clone();
        let (send, found) = channel();
        let ctx = self.ctx.clone();
        std::thread::spawn(move || {
            let _ = send.send((check(kind, path.as_deref(), ask), ask));
            ctx.request_repaint();
        });
        self.ai.checking = Some((kind, found));
        self.ai.trouble = None;
    }

    fn follow_check(&mut self) {
        let Some((kind, found)) = &self.ai.checking else {
            return;
        };
        if let Ok(mut state) = found.try_recv() {
            if let (Some(t), None) = (self.ai.trouble.take(), &state.0.trouble) {
                state = (
                    State {
                        trouble: Some(t),
                        ..state.0
                    },
                    true,
                );
            }
            self.ai.found[*kind as usize] = Some(state);
            self.ai.checking = None;
        }
    }

    pub(super) fn ai_panel(&mut self, ui: &mut egui::Ui) {
        self.follow_check();
        if self.engine.scene().tiles.is_empty() {
            return;
        }
        ui.heading("AI review");
        let ai = &mut self.settings.ai;
        let name = ai.kind.name();
        ui.horizontal(|ui| {
            ui.checkbox(&mut ai.on, format!("{name} reviews the result"))
                .on_hover_text(format!(
                    "After the search, {name} looks at pictures and sections of the scan, corrects \
                     types, adds what was missed and removes what is not there. All sizes are \
                     still measured on this computer"
                ));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .button("Set up...")
                    .on_hover_text("Choose between Claude and Codex, and check the connection")
                    .clicked()
                {
                    self.ai.wizard = Some(None);
                }
            });
        });
        let free = self.task.is_none();
        let settled = self.engine.scene().settled;
        let found = self.engine.scene().elements.is_some();
        ui.horizontal(|ui| {
            let part = match self.layers.limit {
                Some(_) => "in the limit box",
                None => "in the whole scan",
            };
            if ui
                .add_enabled(free && found && settled, egui::Button::new("Review now"))
                .on_hover_text(format!(
                    "{name} looks at what was found {part}, without a new search. What it has \
                     finished already is left out"
                ))
                .clicked()
            {
                self.review(Plan { search: false });
            }
            if ui
                .add_enabled(
                    free && self.ai.can_undo && settled,
                    egui::Button::new("Undo review"),
                )
                .on_hover_text("Takes back all changes of the review")
                .clicked()
            {
                if let Some(work) = self.folder.clone() {
                    self.start(Task::UndoReview { work });
                }
            }
        });
        ui.separator();
    }

    /// Nothing is sent before this was answered.
    pub(super) fn ask_window(&mut self, ui: &egui::Ui) {
        let Some(mut ask) = self.ai.ask.clone() else {
            return;
        };
        let kind = self.settings.ai.kind;
        let (name, product, maker) = (kind.name(), kind.product(), maker(kind));
        let (mut start, mut alone, mut close) = (false, false, false);
        egui::Window::new(format!("Let {name} look at this scan?"))
            .id(egui::Id::unique("ask"))
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [-165.0, 0.0])
            .show(ui.ctx(), |ui| {
                ui.set_width(430.0);
                if let Some(n) = ask.areas {
                    let minutes = (n * SECONDS_PER_AREA / TOGETHER).div_ceil(60);
                    let time = match minutes {
                        0..=90 => format!("{minutes} minutes"),
                        _ => format!("{} hours", (minutes as f64 / 60.0).round()),
                    };
                    ui.label(format!(
                        "There are {n} areas to look at, which takes roughly {time}. With a \
                         smaller limit box there are fewer. You can stop at any time; the next \
                         review goes on where this one ended."
                    ));
                    ui.add_space(4.0);
                }
                ui.label(format!(
                    "Pictures, sections and measurements of this scan go to {maker} through the \
                     account that is signed in to {product} on this computer. The scan file and \
                     its points stay here."
                ));
                ui.add_space(4.0);
                ui.label(format!(
                    "It counts toward the plan of that account. Every step of {name} shows in the \
                     log, and you can take the whole review back."
                ));
                ui.checkbox(&mut ask.remember, "Do not ask again for this project");
                ui.horizontal(|ui| {
                    start = ui.button(format!("Start with {name}")).clicked();
                    if ask.plan.search {
                        alone = ui
                            .button("Only search")
                            .on_hover_text("Nothing leaves this computer")
                            .clicked();
                    }
                    close = ui.button("Cancel").clicked();
                });
            });
        if start {
            if let (true, Some(work)) = (ask.remember, self.folder.clone()) {
                let allowed = &mut self.settings.ai.allowed;
                if !allowed.contains(&(kind, work.clone())) {
                    allowed.push((kind, work));
                }
            }
            let most = if ask.areas.is_some() {
                usize::MAX
            } else {
                MOST_AREAS
            };
            self.start_review(ask.plan, most);
        } else if alone {
            self.search_alone();
        }
        self.ai.ask = (!start && !alone && !close).then_some(ask);
    }

    fn search_alone(&mut self) {
        if let Some(work) = self.folder.clone() {
            let region = self.layers.limit.map(|b| b.region());
            self.start(Task::Analyze {
                work,
                region,
                card: self.settings.search_on_card,
                review: None,
            });
        }
    }

    /// Step by step to a program that answers.
    pub(super) fn wizard(&mut self, ui: &egui::Ui) {
        let Some(plan) = self.ai.wizard else {
            return;
        };
        self.follow_check();
        let kind = self.settings.ai.kind;
        if self.ai.found[kind as usize].is_none() && self.ai.checking.is_none() {
            self.check_program(false);
        }
        let busy = self.ai.checking.is_some();
        let found = self.ai.found[kind as usize].clone();
        let product = kind.product();
        let mut close = false;
        egui::Window::new("Connect Claude or Codex")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [-165.0, 0.0])
            .show(ui.ctx(), |ui| {
                ui.set_width(480.0);
                ui.label(
                    "PrimeScan uses the program that is installed on this computer, with the \
                     account that is signed in there. It needs no key.",
                );
                ui.horizontal(|ui| {
                    for k in Kind::ALL {
                        ui.selectable_value(&mut self.settings.ai.kind, k, k.product());
                    }
                });
                ui.separator();
                let Some((state, asked)) = found else {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(format!("Looking for {product}"));
                    });
                    close = ui.button("Close").clicked();
                    return;
                };
                let trouble = state.trouble.as_ref();
                let installed = !matches!(
                    trouble,
                    Some(Trouble::NotInstalled | Trouble::CannotStart(_))
                );
                let signed_in = installed && trouble != Some(&Trouble::NotSignedIn);
                let answers = signed_in && asked && trouble.is_none();

                step(ui, 1, "Installed", Some(installed));
                ui.indent("installed", |ui| {
                    if let Some(p) = &state.program {
                        let version = state.version.as_deref().unwrap_or_default();
                        ui.weak(format!("{} {version}", p.path.display()));
                    }
                    if let (false, Some(t)) = (installed, trouble) {
                        ui.label(t.text(kind));
                    }
                    ui.horizontal(|ui| {
                        if !installed && ui.button("How to install it").clicked() {
                            ui.ctx().open_url(egui::OpenUrl::new_tab(kind.page()));
                        }
                        if ui.small_button("Choose the program...").clicked() {
                            let dialog = rfd::FileDialog::new()
                                .set_title(format!("Where is {product}?"))
                                .add_filter("Programs", &["exe", "cmd"]);
                            if let Some(path) = dialog.pick_file() {
                                self.settings.ai.paths[kind as usize] = Some(path);
                                self.ai.found[kind as usize] = None;
                            }
                        }
                        let chosen = &mut self.settings.ai.paths[kind as usize];
                        if chosen.is_some() && ui.small_button("Find it by itself").clicked() {
                            *chosen = None;
                            self.ai.found[kind as usize] = None;
                        }
                    });
                });

                step(ui, 2, "Signed in", installed.then_some(signed_in));
                if installed && !signed_in {
                    ui.indent("signed in", |ui| {
                        ui.label(format!(
                            "{product} opens its own window, where you sign in to your account. \
                             PrimeScan sees nothing of it. Come back when it is done."
                        ));
                        if let (true, Some(p)) = (ui.button("Sign in...").clicked(), &state.program)
                        {
                            if let Err(e) = p.open_sign_in() {
                                let mut state = state.clone();
                                state.trouble = Some(Trouble::CannotStart(e.to_string()));
                                self.ai.found[kind as usize] = Some((state, false));
                            }
                        }
                    });
                }

                step(ui, 3, "Answers", (signed_in && asked).then_some(answers));
                if signed_in {
                    ui.indent("answers", |ui| {
                        if let (true, Some(t)) = (asked, trouble) {
                            ui.label(t.text(kind));
                        }
                        if !answers
                            && ui
                                .add_enabled(!busy, egui::Button::new("Test the connection"))
                                .on_hover_text(
                                    "Asks one short question, which uses a little of your plan",
                                )
                                .clicked()
                        {
                            self.check_program(true);
                        }
                    });
                }
                ui.separator();
                ui.horizontal(|ui| {
                    let label = ui.label("Model").id;
                    let hint = format!("chosen by {product}");
                    let model = &mut self.settings.ai.models[kind as usize];
                    ui.add(
                        egui::TextEdit::singleline(model)
                            .hint_text(hint)
                            .desired_width(220.0),
                    )
                    .labelled_by(label);
                });
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    let ready = signed_in && !busy && (trouble.is_none());
                    match plan {
                        Some(plan) => {
                            if ui.add_enabled(ready, egui::Button::new("Start")).clicked() {
                                close = true;
                                self.review(plan);
                            }
                            if plan.search
                                && ui
                                    .button("Only search")
                                    .on_hover_text("Analyzes the scan without a review")
                                    .clicked()
                            {
                                close = true;
                                self.search_alone();
                            }
                        }
                        None => {
                            let text = format!("Use {}", kind.name());
                            if ui.add_enabled(ready, egui::Button::new(text)).clicked() {
                                close = true;
                                self.settings.ai.on = true;
                            }
                        }
                    }
                    if ui
                        .add_enabled(!busy, egui::Button::new("Check again"))
                        .clicked()
                    {
                        self.check_program(false);
                    }
                    close |= ui.button("Close").clicked();
                    if busy {
                        ui.spinner();
                        ui.weak("Checking");
                    }
                });
            });
        if close {
            self.ai.wizard = None;
        }
    }

    /// Outlines of the areas that are looked at in this moment, in the colors
    /// of their lines in the log.
    pub(super) fn draw_areas(&self, painter: &egui::Painter, to_pos: impl Fn(DVec2) -> egui::Pos2) {
        let Some(task) = &self.task else {
            return;
        };
        let size = self.size_f();
        let reach = self.engine.reach(&self.camera);
        for (n, region) in task.looked_at() {
            let color = area_color(n, true);
            let mut top: Option<egui::Pos2> = None;
            for edge in LimitBox::from(region).edges() {
                let Some(line) = self.camera.line_on_screen(edge, size, reach) else {
                    continue;
                };
                let line = line.map(&to_pos);
                painter.line_segment(line, egui::Stroke::new(2.0, color));
                for p in line {
                    if top.is_none_or(|t| p.y < t.y) {
                        top = Some(p);
                    }
                }
            }
            if let Some(at) = top {
                painter.text(
                    at + egui::vec2(0.0, -4.0),
                    egui::Align2::CENTER_BOTTOM,
                    format!("Area {}", n + 1),
                    egui::FontId::proportional(13.0),
                    color,
                );
            }
        }
    }
}

/// A heading with a mark: done, not done, or not known yet.
fn step(ui: &mut egui::Ui, n: usize, text: &str, done: Option<bool>) {
    ui.horizontal(|ui| {
        let dark = ui.visuals().dark_mode;
        let (mark, color) = match done {
            Some(true) => ("✔", area_color(1, dark)),
            Some(false) => ("✖", area_color(5, dark)),
            None => ("–", ui.visuals().weak_text_color()),
        };
        ui.label(RichText::new(mark).color(color));
        ui.strong(format!("{n}. {text}"));
    });
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn nothing_is_sent_unless_a_person_wants_it() {
        let s = AiSettings::default();
        assert!(!s.on && s.allowed.is_empty());
        // Also with settings from before there was a review.
        let old: AiSettings = serde_json::from_str("{}").unwrap();
        assert_eq!(old, s);
    }

    #[test]
    fn an_empty_model_leaves_the_choice_to_the_program() {
        let mut s = AiSettings::default();
        s.models[0] = "  ".into();
        assert_eq!(s.with().model, None);
        s.models[0] = " opus ".into();
        assert_eq!(s.with().model.as_deref(), Some("opus"));
        s.kind = Kind::Codex;
        assert_eq!(s.with().model, None);
    }

    #[test]
    fn a_name_tells_its_area() {
        assert_eq!(area_of("Claude, area 3"), 2);
        assert_eq!(area_of("Claude"), 0);
    }
}
