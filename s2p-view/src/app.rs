//! The window: picture, layer panel and mouse.

mod assistant;
mod cap;
mod checks;
mod measure;
mod opening;
mod sending;
mod walk;

use crate::bench::Bench;
use crate::camera::{Camera, Preset};
use crate::engine::{Engine, Limits, Status, View};
use crate::layers::{scan_color, ColorMode, Layers, Style};
use crate::limit::{place_on_line, LimitBox, Side};
use crate::model::{is_background, pick};
use crate::revit::RevitSettings;
use crate::spacemouse::SpaceMouse;
use crate::tasks::{Outcome, Running, Task};
use crate::units::Units;
use crate::vram::{allowance, system_memory_left, CardMemory, GB};
use crate::watch::{Update, Watcher};
use assistant::{area_color, area_of, Assistant, Plan};
pub use assistant::{AiSettings, TOGETHER};
pub use cap::CapSettings;
pub use checks::Checks;
use eframe::egui::{self, Color32, PointerButton, RichText};
use eframe::egui_wgpu;
use eframe::wgpu;
use glam::{DVec2, DVec3};
pub use measure::{floors_under, Tape};
use s2p_core::checks::PERSON;
use s2p_core::clouds::ENDINGS;
use s2p_core::elements::{Element, Section, Shape};
use s2p_core::items::ItemType;
use s2p_core::progress::Note;
use s2p_core::project::SCAN;
use s2p_core::tile::{TileKey, RECORD_BYTES, TILE_SIZE_M};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

const BACKGROUND: [u8; 3] = [38, 40, 44];
/// The view counts as moving for this long after the last movement.
const CALM_AFTER: Duration = Duration::from_millis(180);

/// Remembered between runs.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub units: Units,
    pub style: Style,
    /// Graphics memory left for other programs.
    pub keep_free_gb: f64,
    /// Otherwise the processor searches.
    pub search_on_card: bool,
    pub ai: AiSettings,
    /// For 3D mice.
    pub cap: CapSettings,
    pub revit: RevitSettings,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            units: Units::default(),
            style: Style::default(),
            keep_free_gb: 4.0,
            search_on_card: true,
            ai: AiSettings::default(),
            cap: CapSettings::default(),
            revit: RevitSettings::default(),
        }
    }
}

pub struct Options {
    pub folder: Option<PathBuf>,

    pub benchmark: bool,
    pub started: Instant,
}

#[derive(Clone, Copy)]
enum Drag {
    Orbit(DVec3),
    Pan,
    Zoom,
}

/// Pushes or pulls one side of the limit box.
#[derive(Clone, Copy, Debug)]
pub struct Arrow {
    side: Side,
    pub from: egui::Pos2,
    pub to: egui::Pos2,
}

/// The side being dragged, the box at the start, and where the mouse took it.
#[derive(Clone, Copy)]
struct BoxDrag {
    side: Side,
    before: LimitBox,
    grabbed: f64,
}

pub struct App {
    render_state: egui_wgpu::RenderState,
    memory: CardMemory,
    /// Bytes of it that may be used, and when that was last checked.
    allowed: u64,
    memory_checked: Option<Instant>,
    engine: Engine,

    texture: Option<(egui::TextureId, [u32; 2])>,
    ctx: egui::Context,
    folder: Option<PathBuf>,
    watcher: Option<Watcher>,
    /// Why there is nothing to see.
    waiting: String,
    pub camera: Camera,
    pub layers: Layers,
    pub settings: Settings,
    pub selected: Option<usize>,
    pub status: Status,
    /// Follows the scene until the user moves the view.
    fitted: bool,
    drag: Option<Drag>,
    /// The limit box as it was when last switched off.
    last_limit: Option<LimitBox>,
    /// As last drawn.
    pub arrows: Vec<Arrow>,
    box_drag: Option<BoxDrag>,
    moved_at: Option<Instant>,
    wheel_at: Option<Instant>,
    size: [u32; 2],
    /// Where the picture is in the window.
    pub picture_area: egui::Rect,
    bench: Option<Bench>,
    /// Loading, analyzing, saving or exporting.
    pub task: Option<Running>,
    /// How the last one ended, until the user closes the message.
    pub outcome: Option<Outcome>,
    /// What the last one did.
    log: Vec<Note>,
    /// The choices for saving, while they are on the screen.
    save: Option<SaveChoice>,
    /// The same for sending to Revit.
    send: Option<sending::Choices>,
    /// The scan files of the open folder, if they were chosen here.
    scans: Vec<PathBuf>,
    opening: Option<opening::Opening>,
    ai: Assistant,
    pub checks: Checks,
    pub tape: Tape,
    pub space_mouse: SpaceMouse,
    gesture: Option<cap::Gesture>,
    walk: Option<walk::Walk>,
    /// How far the eyes were over their usual height on the last walk.
    lift: f64,
}

/// What to put into a saved project.
#[derive(Clone, Copy, Debug)]
struct SaveChoice {
    with_scan: bool,
    detailed: bool,
    /// Size of the scan and the prepared points.
    bytes: u64,
}

impl App {
    const SETTINGS: &str = "settings";

    pub fn new(cc: &eframe::CreationContext<'_>, options: Options) -> Result<Self, String> {
        let render_state = cc
            .wgpu_render_state
            .clone()
            .filter(|r| r.adapter.get_info().device_type != wgpu::DeviceType::Cpu)
            .ok_or("Windows offers no graphics card here, only slow software drawing")?;

        let info = render_state.adapter.get_info();
        let memory = CardMemory::find(info.vendor, info.device)
            .ok_or("Windows does not say how much memory the graphics card has")?;
        if !memory.is_big_enough() {
            return Err(format!(
                "The viewer needs a graphics card with at least 8 GB of memory. \
                 This one, {}, has {:.1} GB.",
                info.name,
                memory.total as f64 / GB as f64
            ));
        }
        cc.egui_ctx.set_fonts(fonts());
        let ctx = cc.egui_ctx.clone();
        let wake = {
            let ctx = ctx.clone();
            Arc::new(move || ctx.request_repaint())
        };
        let space_mouse = {
            let ctx = ctx.clone();
            SpaceMouse::start(move || ctx.request_repaint())
        };
        let engine = Engine::new(
            render_state.device.clone(),
            render_state.queue.clone(),
            Limits::default(),
            wake,
        );
        let bench = options.benchmark.then(|| {
            let card = format!("{} ({})", info.name, info.backend);
            Bench::new(options.started, &card)
        });
        let settings = cc
            .storage
            .and_then(|s| eframe::get_value(s, Self::SETTINGS))
            .unwrap_or_default();
        let mut app = Self {
            memory,
            allowed: 0,
            memory_checked: None,
            render_state,

            engine,
            texture: None,
            ctx,
            folder: None,
            watcher: None,
            waiting: "Open a work folder to start".into(),
            camera: Camera::default(),
            layers: Layers::default(),
            settings,
            selected: None,
            status: Status::default(),
            fitted: true,
            drag: None,
            last_limit: None,
            arrows: Vec::new(),
            box_drag: None,
            moved_at: None,
            wheel_at: None,
            size: [1, 1],
            picture_area: egui::Rect::ZERO,
            bench,
            task: None,
            outcome: None,
            log: vec![],
            save: None,
            send: None,
            scans: vec![],
            opening: None,
            ai: Assistant::default(),
            checks: Checks::default(),
            tape: Tape::default(),
            space_mouse,
            gesture: None,
            walk: None,
            lift: 0.0,
        };
        if let Some(folder) = options.folder {
            app.open(folder);
        }
        Ok(app)
    }

    pub fn open(&mut self, folder: PathBuf) {
        let ctx = self.ctx.clone();
        self.watcher = Some(Watcher::start(folder.clone(), move || {
            ctx.request_repaint();
        }));
        let name = folder.file_name().unwrap_or(folder.as_os_str());
        self.ctx
            .send_viewport_cmd(egui::ViewportCommand::Title(format!(
                "{} - PrimeScan",
                name.to_string_lossy()
            )));
        self.waiting = "Opening".into();
        self.scans.clear();
        self.save = None;
        self.send = None;
        self.ai = Assistant::default();
        self.checks = Checks::default();
        self.folder = Some(folder);
    }

    pub fn engine(&self) -> &Engine {
        &self.engine
    }

    fn follow_folder(&mut self) {
        let Some(watcher) = &self.watcher else {
            return;
        };
        let Some(update) = watcher.updates.try_iter().last() else {
            return;
        };
        let scene = match update {
            Update::Scene(scene) => *scene,
            Update::Waiting(why) => {
                self.waiting = why;
                Default::default()
            }
        };
        let old = self.engine.scene();
        if old.folder != scene.folder || old.origin != scene.origin {
            self.layers = Layers::default();
            self.camera = Camera::default();
            self.fitted = true;
            self.last_limit = None;
            self.box_drag = None;
            self.tape = Tape::default();
        }
        self.selected = None;
        self.layers.follow(&scene);
        self.look_for_undo();
        self.engine.set_scene(scene);
        self.checks.look_again();
    }

    /// Adjusts the memory limit to the setting and to other programs.
    fn follow_memory(&mut self) {
        let recent = |t: Instant| t.elapsed() < Duration::from_secs(1);
        if self.memory_checked.is_some_and(recent) {
            return;
        }
        self.memory_checked = Some(Instant::now());
        let keep_free = (self.settings.keep_free_gb.clamp(0.5, 1000.0) * GB as f64) as u64;
        let used = self.status.points_loaded * RECORD_BYTES as u64;
        let available = self.memory.available();
        let allowed = allowance(available, keep_free, used, system_memory_left());

        // Ignores small changes, which happen all the time.
        if allowed.abs_diff(self.allowed) > GB / 8 {
            self.allowed = allowed;
            self.engine.set_limits(Limits::for_memory(allowed));
        }
    }

    fn size_f(&self) -> DVec2 {
        DVec2::new(f64::from(self.size[0]), f64::from(self.size[1]))
    }

    /// Fits what is left by the limit box, or the whole building.
    fn fit(&mut self) {
        if let Some((lo, hi)) = self.checked_place() {
            self.fit_beside(lo, hi);
            return;
        }
        let limit = self.layers.limit.map(|b| b.bounds());
        if let Some((lo, hi)) = limit.or(self.engine.scene().bounds()) {
            self.camera.fit(lo, hi, self.size_f());
        }
    }

    fn look(&mut self, preset: Preset) {
        self.camera.look(preset);
        self.fitted = true;
    }

    fn moved(&mut self) {
        self.fitted = false;
        self.moved_at = Some(Instant::now());
    }

    // ---- Tasks ----

    pub fn start(&mut self, task: Task) {
        let ctx = self.ctx.clone();
        self.outcome = None;
        self.save = None;
        self.send = None;
        if !matches!(
            task,
            Task::Sort { .. } | Task::Save { .. } | Task::Send { .. } | Task::Export { .. }
        ) {
            // Names are given anew.
            self.checks.forget();
        }
        self.task = Some(Running::start(task, move || ctx.request_repaint()));
    }

    fn follow_task(&mut self) {
        let Some(task) = &mut self.task else {
            return;
        };
        if let Some(outcome) = task.outcome() {
            self.log = task.log();
            self.task = None;
            self.look_for_undo();
            match &outcome {
                Outcome::Many { areas, .. } => self.ask_about(*areas),
                Outcome::Unreachable {
                    kind,
                    trouble,
                    search,
                    ..
                } => self.unreachable(*kind, trouble.clone(), Plan { search: *search }),
                _ => {}
            }
            let says = |o: &Outcome| !matches!(o, Outcome::Done(text) if text.is_empty());
            self.outcome = Some(outcome).filter(says);
        } else {
            // Words should appear as they are said.
            let wait = if task.has_review() { 60 } else { 200 };
            self.ctx.request_repaint_after(Duration::from_millis(wait));
        }
    }

    /// Types whose points are shown, which are the ones to export.
    fn shown_types(&self) -> Vec<ItemType> {
        let totals = self.engine.scene().item_totals();
        by_name()
            .into_iter()
            .filter(|t| totals[t.code()] > 0 && self.layers.item(*t).points)
            .collect()
    }

    fn export(&mut self) {
        let dialog = rfd::FileDialog::new().set_title("Folder for the E57 files");
        if let (Some(work), Some(out)) = (self.folder.clone(), dialog.pick_folder()) {
            let types = self.shown_types();
            self.start(Task::Export { work, out, types });
        }
    }

    /// Asks what is still missing, then saves.
    fn save_project(&mut self, with_scan: bool, detailed: bool) {
        let Some(work) = self.folder.clone() else {
            return;
        };
        let mut scans = vec![];
        if with_scan {
            scans.clone_from(&self.scans);
            if scans.is_empty() {
                scans = scans_in(&work);
            }
            if scans.is_empty() || scans.iter().any(|s| !s.exists()) {
                let several = self.engine.scene().files > 1;
                let dialog = rfd::FileDialog::new()
                    .set_title(if several {
                        "Choose all original scan files of this project"
                    } else {
                        "Where is the original scan of this project?"
                    })
                    .add_filter("Point clouds", &ENDINGS);
                scans = dialog.pick_files().unwrap_or_default();
            }
            if scans.is_empty() {
                return;
            }
            self.scans.clone_from(&scans);
        }
        let dialog = rfd::FileDialog::new()
            .set_title("Save the project as a new folder")
            .set_file_name("PrimeScan project");
        if let Some(out) = dialog.save_file() {
            self.start(Task::Save {
                work,
                out,
                scans,
                detailed,
            });
        }
    }

    /// Where a part of the scan is, for people.
    fn place_name(&self, key: TileKey) -> String {
        let scene = self.engine.scene();
        let middle = DVec3::from_array(key.corner()) + DVec3::splat(TILE_SIZE_M / 2.0);
        let ranges = scene.level_ranges();
        let level = ranges
            .iter()
            .position(|(lo, hi)| (*lo..*hi).contains(&middle.z))
            .and_then(|i| scene.levels.get(i))
            .map_or(String::new(), |l| format!("{}, ", l.name));
        let at = middle + scene.origin;
        // Parts of the scan are larger than this.
        let whole = |v: f64| (v / 0.3048).round() * 0.3048;
        let [x, y] = [at.x, at.y].map(|v| self.settings.units.length(whole(v)));
        format!("Now at {level}x {x}, y {y}")
    }

    fn task_window(&mut self, ui: &egui::Ui) {
        const WIDE: f32 = 460.0;
        let window = |title: &str| {
            egui::Window::new(title.to_owned())
                .id(egui::Id::unique("task"))
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_BOTTOM, [-165.0, -48.0])
        };
        if let Some(task) = self.task.as_ref().filter(|t| t.has_review()) {
            self.review_window(ui, task);
            return;
        }
        if let Some(task) = &self.task {
            let (since, share) = task.state();
            let log = task.log();
            let step = log.iter().rfind(|n| n.step);
            let place = task.place().map(|key| self.place_name(key));
            window("Working").show(ui.ctx(), |ui| {
                ui.set_width(WIDE);
                ui.label(step.map_or("Starting", |n| n.text.as_str()));
                let bar = egui::ProgressBar::new(share.unwrap_or(0.0));
                let bar = match share {
                    Some(s) => bar.text(format!("{:.0}%", s * 100.0)),
                    None => bar.animate(true),
                };
                ui.add(bar);
                ui.weak(place.unwrap_or_default());
                log_lines(ui, &log, 170.0);
                ui.horizontal(|ui| {
                    ui.weak(format!("{} so far", clock(since)));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if task.is_stopping() {
                            ui.weak("Stopping");
                        } else if ui.button("Stop").clicked() {
                            task.stop();
                        }
                    });
                });
            });
            return;
        }
        let Some(outcome) = &self.outcome else {
            return;
        };
        let (title, text) = match outcome {
            Outcome::Done(text) => ("Done", text.as_str()),
            // The question or the help is open, too.
            Outcome::Many { text, .. } => ("The search is done", text.as_str()),
            Outcome::Unreachable { text, .. } => ("The review could not go on", text.as_str()),
            Outcome::Stopped => (
                "Stopped",
                "You can start it again; loading goes on where it was",
            ),
            Outcome::Failed(why) => ("That did not work", why.as_str()),
        };
        let mut close = false;
        let (questions, mut check) = (self.checks.questions(), false);
        window(title).show(ui.ctx(), |ui| {
            ui.set_width(WIDE);
            ui.label(text);
            egui::CollapsingHeader::new("Log").show(ui, |ui| {
                log_lines(ui, &self.log, 240.0);
            });
            ui.horizontal(|ui| {
                close = ui.button("OK").clicked();
                let answer = match questions {
                    1 => "Answer the question".to_owned(),
                    n => format!("Answer the {n} questions"),
                };
                check = questions > 0 && ui.button(answer).clicked();
                if ui.button("Copy log").clicked() {
                    let lines: Vec<String> = self.log.iter().map(log_line).collect();
                    ui.ctx().copy_text(lines.join("\n"));
                }
            });
        });
        if close || check {
            self.outcome = None;
        }
        if check {
            self.open_checks();
        }
    }

    /// Like the one for other tasks, but large enough to follow what is said.
    fn review_window(&self, ui: &egui::Ui, task: &Running) {
        let (since, share) = task.state();
        let log = task.log();
        let step = log.iter().rfind(|n| n.step);
        let looking = task.looked_at().len();
        let screen = ui.ctx().content_rect();
        egui::Window::new("Analyzing")
            .id(egui::Id::unique("review"))
            .collapsible(true)
            .resizable(true)
            .pivot(egui::Align2::LEFT_BOTTOM)
            .default_pos(screen.left_bottom() + egui::vec2(12.0, -44.0))
            .default_size([620.0, 420.0])
            .min_size([360.0, 220.0])
            .show(ui.ctx(), |ui| {
                ui.label(step.map_or("Starting", |n| n.text.as_str()));
                let bar = egui::ProgressBar::new(share.unwrap_or(0.0));
                ui.add(match share {
                    Some(s) => bar.text(format!("{:.0}%", s * 100.0)),
                    None => bar.animate(true),
                });
                // Room for the line with the button, and a little less than there
                // is, or else the window grows with every frame.
                let height = (ui.available_height() - 40.0).max(80.0);
                log_lines(ui, &log, height);
                ui.horizontal(|ui| {
                    ui.weak(format!("{} so far", clock(since)));
                    match looking {
                        0 => {}
                        1 => _ = ui.weak("Looking at 1 area"),
                        n => _ = ui.weak(format!("Looking at {n} areas at the same time")),
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if task.is_stopping() {
                            ui.weak("Stopping");
                        } else if ui
                            .button("Stop")
                            .on_hover_text("What was done so far is kept")
                            .clicked()
                        {
                            task.stop();
                        }
                    });
                });
            });
    }

    fn save_window(&mut self, ui: &egui::Ui) {
        let Some(mut choice) = self.save else {
            return;
        };
        let (mut save, mut close) = (false, false);
        egui::Window::new("Save project")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [-165.0, 0.0])
            .show(ui.ctx(), |ui| {
                ui.set_width(380.0);
                ui.label(
                    "Saves the analysis (elements.json) and solids of all elements (model.sat).",
                );
                ui.checkbox(&mut choice.detailed, "Detailed solids")
                    .on_hover_text("Real profiles and parts, where they are known");
                ui.checkbox(&mut choice.with_scan, "Include the original scan");
                ui.weak(if choice.with_scan {
                    format!(
                        "Needs about {:.1} GB. The project opens with all its points.",
                        choice.bytes as f64 / 1e9
                    )
                } else {
                    "Small. The project opens with the model only.".to_owned()
                });
                ui.horizontal(|ui| {
                    save = ui.button("Save as...").clicked();
                    close = ui.button("Cancel").clicked();
                });
            });
        self.save = (!save && !close).then_some(choice);
        if save {
            self.save_project(choice.with_scan, choice.detailed);
        }
    }

    // ---- Panels ----

    fn toolbar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            let free = self.task.is_none() && self.opening.is_none();
            if ui
                .add_enabled(free, egui::Button::new("Open scan..."))
                .on_hover_text(
                    "Loads E57, LAS, LAZ, PLY, PCD, PTS and PTX files, or points as text. \
                     Choose several files of one building with Ctrl or Shift",
                )
                .clicked()
            {
                self.load_scan();
            }
            if ui
                .add_enabled(free, egui::Button::new("Open project..."))
                .on_hover_text("Opens a folder with a scan that was loaded or saved before")
                .clicked()
            {
                let mut dialog = rfd::FileDialog::new().set_title("Open a PrimeScan project");
                if let Some(parent) = self.folder.as_ref().and_then(|f| f.parent()) {
                    dialog = dialog.set_directory(parent);
                }
                if let Some(folder) = dialog.pick_folder() {
                    self.open(folder);
                }
            }
            self.task_buttons(ui, free);
            ui.separator();
            for (name, preset) in [
                ("Perspective", Preset::Perspective),
                ("Top", Preset::Top),
                ("Front", Preset::Front),
                ("Right", Preset::Right),
            ] {
                if ui.button(name).clicked() {
                    self.look(preset);
                }
            }
            if ui
                .button("Zoom to fit")
                .on_hover_text(
                    "Show the whole building, or the limit box, without turning the view",
                )
                .clicked()
            {
                self.fitted = true;
            }
            self.tape_button(ui);
            ui.separator();
            ui.selectable_value(
                &mut self.settings.units,
                Units::FeetInches,
                "Feet and inches",
            );
            ui.selectable_value(&mut self.settings.units, Units::Metric, "Metric");
        });
    }

    fn task_buttons(&mut self, ui: &mut egui::Ui, free: bool) {
        let scene = self.engine.scene();
        let (loaded, found) = (!scene.tiles.is_empty(), scene.elements.is_some());
        let settled = scene.settled;
        ui.separator();
        let button = egui::Button::new(RichText::new("Analyze current scan").strong());
        let limited = self.layers.limit.is_some();
        if ui
            .add_enabled(free && loaded, button)
            .on_hover_text(if limited {
                "Finds pipes, ducts, walls and more inside the limit box. What was found \
                 outside of it stays. Reviewed by Claude or Codex if that is switched on"
            } else {
                "Finds pipes, ducts, walls and more in the whole scan. Switch on the limit \
                 box to analyze only a part"
            })
            .clicked()
        {
            self.analyze();
        }
        self.checks_button(ui);
        if ui
            .add_enabled(
                free && found && settled,
                egui::Button::new("Save project..."),
            )
            .on_hover_text("Saves the analysis and the geometry, with or without the scan")
            .clicked()
        {
            let tiles: u64 = self.engine.scene().tiles.iter().map(|t| t.count()).sum();
            let prepared = tiles * RECORD_BYTES as u64;
            let scan = self.engine.scene().scan_bytes;
            self.save = Some(SaveChoice {
                with_scan: false,
                detailed: self.settings.style.detailed,
                bytes: prepared + scan,
            });
        }
        self.send_button(ui, free && found && settled);
        if ui
            .add_enabled(
                free && loaded && settled,
                egui::Button::new("Export E57..."),
            )
            .on_hover_text("One E57 file for each item type whose points are shown")
            .clicked()
        {
            self.export();
        }
    }

    fn status_bar(&self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            let scene = self.engine.scene();
            let total: u64 = scene.tiles.iter().map(|t| t.count()).sum();
            if total > 0 {
                ui.label(if self.layers.points {
                    let drawn = count(self.status.points_drawn);
                    format!("Showing {drawn} of {} points", count(total))
                } else {
                    "Point clouds hidden".into()
                });
                let loaded = self.status.points_loaded;
                let amount = if loaded >= total {
                    "All".into()
                } else {
                    count(loaded)
                };
                let used = (loaded * RECORD_BYTES as u64) as f64 / GB as f64;
                let allowed = self.allowed as f64 / GB as f64;
                ui.weak(format!(
                    "{amount} on the graphics card, {used:.1} of {allowed:.1} GB"
                ));
                if self.status.loading || self.status.loading_ahead {
                    ui.weak("Loading");
                }

                if !scene.settled {
                    ui.label(RichText::new("Folder is being updated").strong());
                }
            }
            if let Some(notice) = &scene.notice {
                ui.colored_label(ui.visuals().warn_fg_color, notice);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let keys = "Right-drag to turn, Shift to pan, wheel to zoom, arrow keys to walk";
                ui.label(RichText::new(keys).weak()).on_hover_text(
                    "Up and down arrow walk forward and back at eye height, left and right turn. \
                     With Ctrl, the arrows step sideways and move the eyes up and down without \
                     turning. Shift is faster. Page Up and Page Down go to the next floor.",
                );
            });
        });
    }

    fn side_panel(&mut self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical()
            .auto_shrink(false)
            .show(ui, |ui| {
                self.ai_panel(ui);
                self.all_points(ui);
                self.item_layers(ui);
                self.level_layers(ui);
                self.scan_layers(ui);
                ui.separator();
                self.height_slice(ui);
                self.limit_box(ui);
                ui.separator();
                self.display(ui);
            });
    }

    /// One switch for all point clouds, also on the P key.
    fn all_points(&mut self, ui: &mut egui::Ui) {
        if self.engine.scene().tiles.is_empty() {
            return;
        }
        let text = RichText::new("Show point clouds").strong();
        ui.checkbox(&mut self.layers.points, text).on_hover_text(
            "Shows or hides all points at once (P). The model stays, and so do the choices below",
        );
        ui.separator();
    }

    fn item_layers(&mut self, ui: &mut egui::Ui) {
        ui.heading("Items");
        let scene = self.engine.scene();
        let totals = scene.item_totals();
        let present: Vec<(ItemType, u64, usize)> = by_name()
            .into_iter()
            .map(|i| (i, totals[i.code()], scene.element_count(i)))
            .filter(|(_, points, elements)| *points > 0 || *elements > 0)
            .collect();
        if present.is_empty() {
            ui.weak("Nothing yet");
            return;
        }
        ui.horizontal(|ui| {
            let name = ui.label("Ghost transparency").id;
            let percent =
                |v: f64, _: std::ops::RangeInclusive<usize>| format!("{:.0} %", v * 100.0);
            let typed = |t: &str| Some(t.trim_end_matches([' ', '%']).parse::<f64>().ok()? / 100.0);
            let slider = egui::Slider::new(&mut self.settings.style.ghost, 0.0..=0.95)
                .custom_formatter(percent)
                .custom_parser(typed);
            ui.add(slider)
                .on_hover_text("How much shows through all types that are switched to ghost")
                .labelled_by(name);
        });
        egui::Grid::new("items")
            .num_columns(6)
            .spacing([10.0, 5.0])
            .show(ui, |ui| {
                ui.label("");
                ui.weak("Points");
                ui.weak("Model");
                let all = present.iter().all(|p| self.layers.item(p.0).ghost);
                if ui
                    .small_button("Ghost")
                    .on_hover_text("Makes all types see-through, or all solid again")
                    .clicked()
                {
                    for (item, ..) in &present {
                        self.layers.items[item.code()].ghost = !all;
                    }
                }
                ui.end_row();
                for (item, points, elements) in present {
                    let shown = self.layers.points;
                    let layer = &mut self.layers.items[item.code()];
                    swatch(ui, item.color(), item.label());
                    toggle(
                        ui,
                        points > 0 && shown,
                        &mut layer.points,
                        &format!("{}: points", item.label()),
                    )
                    .on_hover_text(format!("{} points", count(points)))
                    .on_disabled_hover_text(if points > 0 {
                        "All point clouds are hidden"
                    } else {
                        "No points of this type"
                    });
                    toggle(
                        ui,
                        elements > 0,
                        &mut layer.model,
                        &format!("{}: model", item.label()),
                    )
                    .on_hover_text(format!("{elements} fitted"));
                    toggle(
                        ui,
                        true,
                        &mut layer.ghost,
                        &format!("{}: ghost", item.label()),
                    )
                    .on_hover_text("See-through. Clicks go to what is solid behind it");
                    let amount = if elements > 0 {
                        format!("{elements} fitted")
                    } else {
                        count(points)
                    };
                    ui.weak(amount);
                    if ui
                        .small_button("Only")
                        .on_hover_text("Show only this. Click again to show everything")
                        .clicked()
                    {
                        self.layers.only(item);
                    }
                    ui.end_row();
                }
            });
        if ui.button("Show everything").clicked() {
            self.layers.items = Layers::default().items;
            self.layers.points = true;
            self.layers.levels.fill(true);
            self.layers.scans.fill(true);
            self.layers.slice = None;
            self.switch_limit_box(false);
        }
    }

    fn level_layers(&mut self, ui: &mut egui::Ui) {
        let scene = self.engine.scene();
        if scene.levels.is_empty() {
            return;
        }
        ui.separator();
        ui.heading("Levels");
        for (level, on) in scene.levels.iter().zip(&mut self.layers.levels) {
            ui.horizontal(|ui| {
                ui.checkbox(on, &level.name);
                let z = level.z_floor + scene.origin.z;
                ui.weak(self.settings.units.length(z));
                if level.origin == "user" {
                    ui.weak("edited")
                        .on_hover_text("Changed by hand in levels.json");
                }
            });
        }
    }

    fn scan_layers(&mut self, ui: &mut egui::Ui) {
        let scans = &self.engine.scene().scans;
        if scans.is_empty() {
            return;
        }
        ui.separator();
        ui.horizontal(|ui| {
            ui.heading("Scans");
            if scans.len() > 1 {
                if ui.small_button("All").clicked() {
                    self.layers.scans.fill(true);
                }
                if ui.small_button("None").clicked() {
                    self.layers.scans.fill(false);
                }
            }
        });
        let row = ui.spacing().interact_size.y;
        egui::ScrollArea::vertical()
            .id_salt("scans")
            .max_height(220.0)
            .auto_shrink([false, true])
            .show_rows(ui, row, scans.len(), |ui, rows| {
                for i in rows {
                    let (scan, Some(on)) = (&scans[i], self.layers.scans.get_mut(i)) else {
                        continue;
                    };
                    ui.horizontal(|ui| {
                        if self.settings.style.color == ColorMode::ByScan {
                            swatch(ui, scan_color(i), "");
                        }
                        ui.checkbox(on, &scan.name);
                        ui.weak(count(scan.points));
                    });
                }
            });
    }

    fn height_slice(&mut self, ui: &mut egui::Ui) {
        let scene = self.engine.scene();
        let (lo, hi) = scene
            .bounds()
            .map_or((0.0, 3.0), |(lo, hi)| (lo.z - 0.05, hi.z + 0.05));
        let mut on = self.layers.slice.is_some();
        if ui
            .checkbox(&mut on, "Limit height")
            .on_hover_text("Shows only what lies between two heights")
            .changed()
        {
            self.layers.slice = on.then_some([lo, hi]);
        }
        let units = self.settings.units;
        let base = scene.origin.z;
        if let Some([from, to]) = &mut self.layers.slice {
            ui.horizontal(|ui| {
                ui.label("From");
                height_field(ui, from, base, units, "Lowest height");
                ui.label("to");
                height_field(ui, to, base, units, "Greatest height");
            });
            *to = to.max(*from);
        }
    }

    fn switch_limit_box(&mut self, on: bool) {
        if on {
            let bounds = self.engine.scene().bounds();
            let whole = bounds.map(|(lo, hi)| LimitBox::around(lo - 0.05, hi + 0.05));
            self.layers.limit = self.last_limit.or(whole);
        } else if let Some(limit) = self.layers.limit.take() {
            self.last_limit = Some(limit);
        }
        self.box_drag = None;
    }

    fn limit_box(&mut self, ui: &mut egui::Ui) {
        let mut on = self.layers.limit.is_some();
        if ui
            .checkbox(&mut on, "Limit box")
            .on_hover_text(
                "Shows only what lies inside a box. Drag its arrows with the left mouse \
                 button. Nothing is deleted",
            )
            .changed()
        {
            self.switch_limit_box(on);
        }
        let units = self.settings.units;
        let Some(limit) = &mut self.layers.limit else {
            return;
        };
        let [x, y, z] = (limit.half * 2.0).to_array().map(|v| units.length(v));
        ui.weak(format!("{x} x {y} x {z} high"));
        let mut reset = false;
        ui.horizontal(|ui| {
            let name = ui.label("Turn").id;
            let mut degrees = limit.turn.to_degrees();
            let field = egui::DragValue::new(&mut degrees)
                .range(-90.0..=90.0)
                .speed(0.2)
                .max_decimals(1)
                .suffix("°");
            if ui
                .add(field)
                .on_hover_text("Turns the box to line up with the building. Drag, or click to type")
                .labelled_by(name)
                .changed()
            {
                limit.turn = degrees.to_radians();
                self.fitted = false;
            }
            reset = ui
                .button("Whole scan")
                .on_hover_text("Makes the box as large as the scan again")
                .clicked();
        });
        if reset {
            (self.layers.limit, self.last_limit) = (None, None);
            self.switch_limit_box(true);
        }
    }

    fn display(&mut self, ui: &mut egui::Ui) {
        ui.heading("Display");
        let style = &mut self.settings.style;
        egui::Grid::new("display")
            .num_columns(2)
            .spacing([10.0, 6.0])
            .show(ui, |ui| {
                let name = ui.label("Color by").id;
                egui::ComboBox::from_id_salt("color")
                    .selected_text(style.color.label())
                    .show_ui(ui, |ui| {
                        for mode in ColorMode::ALL {
                            ui.selectable_value(&mut style.color, mode, mode.label());
                        }
                    })
                    .response
                    .labelled_by(name);
                ui.end_row();
                let name = ui.label("Point size").id;
                ui.add(egui::Slider::new(&mut style.point_scale, 0.3..=3.0).show_value(false))
                    .labelled_by(name);
                ui.end_row();
            });
        ui.checkbox(&mut style.detailed, "Detailed model")
            .on_hover_text("Shows real profiles and parts, where they are known");
        ui.checkbox(&mut style.shading, "Depth shading")
            .on_hover_text("Darkens edges, which makes depth easier to read");
        ui.horizontal(|ui| {
            let name = ui.label("Keep free on the graphics card").id;
            let most = (self.memory.total / GB) as f64 - 1.0;
            let field = egui::DragValue::new(&mut self.settings.keep_free_gb)
                .range(1.0..=most)
                .speed(0.1)
                .max_decimals(1)
                .suffix(" GB");
            if ui
                .add(field)
                .on_hover_text("Memory left for Rhino, Revit and other programs")
                .labelled_by(name)
                .changed()
            {
                self.memory_checked = None;
            }
        });
        ui.checkbox(
            &mut self.settings.search_on_card,
            "Search on the graphics card",
        )
        .on_hover_text("Much faster, and leaves the processor free. The result is about the same");
        self.cap_settings(ui);
    }

    fn selection_panel(&mut self, ui: &mut egui::Ui) {
        let scene = self.engine.scene();
        let element = self
            .selected
            .and_then(|i| scene.elements.as_ref()?.elements.get(i));
        let Some(e) = element else {
            return;
        };
        let level = scene.levels.iter().find(|l| l.id == e.level);
        let level = level.map_or(e.level.as_str(), |l| l.name.as_str());
        let rows = describe(e, level, self.settings.units, scene.origin);

        let (mut close, mut correct) = (false, false);
        let can = !scene.tiles.is_empty();
        egui::Window::new(e.class.label())
            .id(egui::Id::unique("selection"))
            .title_bar(false)
            .resizable(false)
            .anchor(egui::Align2::LEFT_TOP, [12.0, 48.0])
            .show(ui.ctx(), |ui| {
                ui.horizontal(|ui| {
                    ui.strong(single(e.class));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        close = ui.small_button("Close").clicked();
                        correct = can
                            && ui
                                .small_button("Correct...")
                                .on_hover_text("Confirm it, change its type or take it out")
                                .clicked();
                    });
                });
                egui::Grid::new("facts").num_columns(2).show(ui, |ui| {
                    for (name, value) in rows {
                        ui.weak(name);
                        ui.label(value);
                        ui.end_row();
                    }
                });
            });
        if close {
            self.selected = None;
        }
        if correct {
            self.check_selected();
        }
    }

    // ---- Picture ----

    fn picture(&mut self, ui: &mut egui::Ui) {
        let scale = ui.pixels_per_point();
        let (rect, response) =
            ui.allocate_exact_size(ui.available_size(), egui::Sense::click_and_drag());
        let size = [rect.width(), rect.height()].map(|v| ((v * scale) as u32).clamp(8, 8192));
        self.size = size;
        self.picture_area = rect;
        if self.engine.scene().is_empty() {
            // Keeps the engine in step, so nothing of an earlier folder stays.
            self.status = Status::default();
            ui.painter().text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                &self.waiting,
                egui::FontId::proportional(18.0),
                ui.visuals().weak_text_color(),
            );
            return;
        }
        if self.fitted {
            self.fit();
        }
        let to_px = |p: egui::Pos2| {
            let v = (p - rect.min) * scale;
            DVec2::new(f64::from(v.x), f64::from(v.y))
        };
        self.drag_box(ui, &response, to_px);
        self.mouse(ui, &response, f64::from(scale), to_px);
        self.follow_cap(ui);
        self.walk(ui);
        if let Some(bench) = &mut self.bench {
            bench.steer(&mut self.camera);
            if bench.is_moving() {
                self.fitted = false;
            }
        }

        let calm_in = self
            .moved_at
            .and_then(|t| CALM_AFTER.checked_sub(t.elapsed()));
        let turning = self.bench.as_ref().is_some_and(Bench::is_moving);
        let view = View {
            camera: self.camera,
            layers: self.shown_layers(),
            style: self.settings.style,
            size: self.size,
            moving: calm_in.is_some() || turning,
            // An outline marks what is being checked, so its points stay visible.
            selected: self.selected.filter(|_| !self.checks.on),
            background: BACKGROUND,
        };
        self.status = self.engine.frame(&view);
        if let Some(wait) = calm_in {
            ui.request_repaint_after(wait);
        }
        if self.status.loading {
            ui.request_repaint_after(Duration::from_millis(15));
        }
        if let Some(bench) = &mut self.bench {
            let scene = self.engine.scene();
            let before = bench.is_finished();
            bench.after(
                &self.status,
                scene,
                self.size,
                &mut self.camera,
                &mut self.layers,
                self.allowed as f64 / GB as f64,
            );

            if bench.is_finished() && !before {
                println!("{}", bench.report());
            }
            if !bench.is_finished() {
                ui.request_repaint();
            }
        }
        if let Some(id) = self.texture_id() {
            let shown = egui::vec2(self.size[0] as f32, self.size[1] as f32) / scale;
            let uv = egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0));
            let area = egui::Rect::from_min_size(rect.min, shown);
            ui.painter().image(id, area, uv, Color32::WHITE);
        }
        self.draw_checked(&ui.painter().with_clip_rect(rect), |px| {
            rect.min + egui::vec2(px.x as f32, px.y as f32) / scale
        });
        self.draw_box(
            &ui.painter().with_clip_rect(rect),
            response.hover_pos(),
            |px| rect.min + egui::vec2(px.x as f32, px.y as f32) / scale,
        );
        self.draw_areas(&ui.painter().with_clip_rect(rect), |px| {
            rect.min + egui::vec2(px.x as f32, px.y as f32) / scale
        });
        self.tape_hover(response.hover_pos().map(to_px), view.moving);
        self.draw_tapes(&ui.painter().with_clip_rect(rect), rect, |px| {
            rect.min + egui::vec2(px.x as f32, px.y as f32) / scale
        });
        axes(ui.painter(), rect, &self.camera);
    }

    /// The arrow under the mouse.
    fn arrow_at(&self, at: egui::Pos2) -> Option<Side> {
        const NEAR: f32 = 10.0;
        self.arrows
            .iter()
            .map(|a| {
                let along = a.to - a.from;
                let t = ((at - a.from).dot(along) / along.length_sq().max(1.0)).clamp(0.0, 1.0);
                (a.side, at.distance(a.from + along * t))
            })
            .filter(|(_, d)| *d <= NEAR)
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(side, _)| side)
    }

    /// Moves a side of the limit box with the left mouse button.
    fn drag_box(
        &mut self,
        ui: &egui::Ui,
        response: &egui::Response,
        to_px: impl Fn(egui::Pos2) -> DVec2,
    ) {
        let Some(limit) = self.layers.limit else {
            return;
        };
        let size = self.size_f();
        let reach = self.engine.reach(&self.camera);
        let camera = self.camera;
        // Where the mouse is on the line that a side moves along.
        let place = |b: &LimitBox, side: Side, at: egui::Pos2| {
            let (eye, sight) = camera.ray(to_px(at), size, reach);
            place_on_line(b.middle_of(side), b.normal(side), eye, sight)
        };
        if response.drag_started_by(PointerButton::Primary) {
            // The drag is only noticed after a few pixels of movement.
            let pressed = ui.input(|i| i.pointer.press_origin());
            self.box_drag = pressed.and_then(|at| {
                let side = self.arrow_at(at)?;
                Some(BoxDrag {
                    side,
                    before: limit,
                    grabbed: place(&limit, side, at)?,
                })
            });
        }
        if !response.dragged_by(PointerButton::Primary) {
            self.box_drag = None;
        }
        let over = response.hover_pos().and_then(|at| self.arrow_at(at));
        if self.box_drag.is_some() {
            ui.set_cursor_icon(egui::CursorIcon::Grabbing);
        } else if over.is_some() {
            ui.set_cursor_icon(egui::CursorIcon::Grab);
        }
        let (Some(drag), Some(at)) = (self.box_drag, response.interact_pointer_pos()) else {
            return;
        };
        let longest = (self.engine.scene().bounds()).map_or(1.0, |(lo, hi)| 1.2 * lo.distance(hi));
        if let Some(now) = place(&drag.before, drag.side, at) {
            let pushed = (drag.before).pushed(drag.side, now - drag.grabbed, longest);
            if pushed != limit {
                self.layers.limit = Some(pushed);
                self.moved();
            }
        }
    }

    fn draw_box(
        &mut self,
        painter: &egui::Painter,
        mouse: Option<egui::Pos2>,
        to_pos: impl Fn(DVec2) -> egui::Pos2,
    ) {
        const LINE: Color32 = Color32::from_rgb(120, 200, 255);
        const ACTIVE: Color32 = Color32::from_rgb(255, 235, 60);
        const LENGTH: f32 = 34.0;
        self.arrows.clear();
        let Some(limit) = self.layers.limit.filter(|_| !self.is_cut()) else {
            return;
        };
        let size = self.size_f();
        let reach = self.engine.reach(&self.camera);
        for edge in limit.edges() {
            if let Some(line) = self.camera.line_on_screen(edge, size, reach) {
                painter.line_segment(line.map(&to_pos), egui::Stroke::new(1.5, LINE));
            }
        }
        let eye = self.camera.eye(reach);
        let forward = self.camera.basis().forward;
        for side in Side::ALL {
            let (middle, normal) = (limit.middle_of(side), limit.normal(side));
            let sight = if self.camera.parallel {
                forward
            } else {
                (middle - eye).normalize_or(forward)
            };
            // Seen from its end, a side can not be dragged.
            if place_on_line(middle, normal, eye, sight).is_none() {
                continue;
            }
            let tip = middle + normal * (0.01 * self.camera.distance);
            let line = self.camera.line_on_screen([middle, tip], size, reach);
            let Some([from, to]) = line.map(|l| l.map(&to_pos)) else {
                continue;
            };
            self.arrows.push(Arrow {
                side,
                from,
                to: from + (to - from).normalized() * LENGTH,
            });
        }
        let active = (self.box_drag.map(|d| d.side)).or(mouse.and_then(|at| self.arrow_at(at)));
        for a in &self.arrows {
            let color = if active == Some(a.side) { ACTIVE } else { LINE };
            let along = (a.to - a.from).normalized();
            let across = along.rot90() * 7.0;
            let neck = a.to - along * 14.0;
            painter.line_segment([a.from, neck], egui::Stroke::new(4.0, color));
            painter.add(egui::Shape::convex_polygon(
                vec![a.to, neck + across, neck - across],
                color,
                egui::Stroke::NONE,
            ));
        }
    }

    fn texture_id(&mut self) -> Option<egui::TextureId> {
        let picture = self.engine.gpu.picture()?;
        let state = &self.render_state;
        let filter = wgpu::FilterMode::Nearest;
        match &mut self.texture {
            Some((id, size)) => {
                if *size != self.size {
                    state
                        .renderer
                        .write()
                        .update_egui_texture_from_wgpu_texture(&state.device, picture, filter, *id);
                    *size = self.size;
                }
                Some(*id)
            }
            none => {
                let id =
                    state
                        .renderer
                        .write()
                        .register_native_texture(&state.device, picture, filter);
                *none = Some((id, self.size));
                Some(id)
            }
        }
    }

    /// Nearest distance shown around a pixel, along the view direction.
    fn depth_near(&self, px: DVec2) -> Option<f64> {
        let ranges = self.engine.gpu.read_ranges(whole(px), 6);
        let nearest = ranges.into_iter().fold(f32::INFINITY, f32::min);
        nearest.is_finite().then_some(f64::from(nearest))
    }

    fn mouse(
        &mut self,
        ui: &egui::Ui,
        response: &egui::Response,
        scale: f64,
        to_px: impl Fn(egui::Pos2) -> DVec2,
    ) {
        let size = self.size_f();
        let modifiers = ui.input(|i| i.modifiers);
        // Right button as in Rhino, middle button as in Revit.
        for (button, turns) in [
            (PointerButton::Secondary, !modifiers.shift),
            (PointerButton::Middle, modifiers.shift),
        ] {
            if !response.drag_started_by(button) {
                continue;
            }
            let Some(px) = response.interact_pointer_pos().map(&to_px) else {
                continue;
            };
            let reach = self.engine.reach(&self.camera);
            let depth = self.depth_near(px);
            self.drag = Some(if modifiers.command {
                Drag::Zoom
            } else if turns && !self.camera.parallel {
                let pivot = depth.map(|d| self.camera.point_at(px, size, reach, d));
                Drag::Orbit(pivot.unwrap_or(self.camera.target))
            } else {
                // The point under the mouse should follow it.
                if let Some(d) = depth {
                    self.camera.focus_at_depth(d, reach);
                }
                Drag::Pan
            });
        }
        let dragged = response.dragged_by(PointerButton::Secondary)
            || response.dragged_by(PointerButton::Middle);
        if let (true, Some(drag)) = (dragged, self.drag) {
            let d = response.drag_delta();
            let d = DVec2::new(f64::from(d.x), f64::from(d.y));
            if d != DVec2::ZERO {
                match drag {
                    // Turning depends on the hand, not on screen resolution.
                    // Who walks looks around on the spot.
                    Drag::Orbit(_) if self.walk.is_some() => {
                        self.camera.orbit(d, self.camera.eye(0.0));
                    }
                    Drag::Orbit(pivot) => self.camera.orbit(d, pivot),
                    Drag::Pan => self.camera.pan(d * scale, size.y),
                    Drag::Zoom => self.camera.zoom((d.y * 0.006).exp(), size / 2.0, size),
                }
                self.moved();
            }
        } else {
            self.drag = None;
        }

        let wheel = ui.input(|i| {
            let pinch = f64::from(i.zoom_delta());
            (-f64::from(i.smooth_scroll_delta().y) * 0.0026).exp() / pinch
        });
        if let (Some(at), true) = (response.hover_pos(), wheel != 1.0) {
            let px = to_px(at);
            // Look up what is under the mouse once per turn of the wheel.
            if self
                .wheel_at
                .is_none_or(|t| t.elapsed() > Duration::from_millis(250))
            {
                if let Some(d) = self.depth_near(px) {
                    self.camera
                        .focus_at_depth(d, self.engine.reach(&self.camera));
                }
            }
            self.wheel_at = Some(Instant::now());
            // Right in front of a surface, go through it instead of stopping.
            if !self.camera.parallel && wheel < 1.0 && self.camera.distance < 0.5 {
                let (_, dir) = self.camera.ray(px, size, 0.0);
                self.camera.target += dir * (1.0 - wheel) * 2.0;
            } else {
                self.camera.zoom(wheel, px, size);
            }
            self.moved();
        }

        if let (true, Some(at)) = (response.clicked(), response.interact_pointer_pos()) {
            if self.tape.on {
                self.tape_click(to_px(at));
            } else {
                self.selected = self.element_near(to_px(at));
                if self.checks.on {
                    self.check_selected();
                }
            }
        }
        if self.tape.on && response.hovered() && self.box_drag.is_none() {
            ui.set_cursor_icon(egui::CursorIcon::Crosshair);
        }
        if ui.input(|i| i.key_pressed(egui::Key::Escape)) && !self.tape_escape() {
            self.selected = None;
        }
        // Not while typing a height or a name.
        let typing = ui.ctx().memory(|m| m.focused().is_some());
        let plain = |i: &egui::InputState| i.modifiers.is_none() && i.key_pressed(egui::Key::P);
        if !typing && ui.input(plain) {
            self.layers.points = !self.layers.points;
        }
        if !typing {
            self.tape_keys(ui);
            self.check_keys(ui);
        }
    }

    /// The element at a pixel. Pipes can be thin, so one of those a few pixels
    /// away goes before the wall or floor behind it.
    fn element_near(&self, px: DVec2) -> Option<usize> {
        let elements = self.engine.scene().elements.as_ref()?;
        let thin = |i: &usize| !is_background(&elements.elements[*i]);
        let exact = self.element_at(px);
        if exact.as_ref().is_some_and(thin) {
            return exact;
        }
        let scale = f64::from(self.ctx.pixels_per_point());
        let around = [0.0, 2.0, 4.0, 6.0].into_iter().flat_map(|r| {
            (0..8).map(move |i| DVec2::from_angle(f64::from(i) * std::f64::consts::FRAC_PI_4) * r)
        });
        around
            .map(|d| px + d * scale)
            .find_map(|p| self.element_at(p).filter(thin))
            .or(exact)
    }

    /// The element visible at a pixel.
    fn element_at(&self, px: DVec2) -> Option<usize> {
        let reach = self.engine.reach(&self.camera);
        let (from, dir) = self.camera.ray(px, self.size_f(), reach);
        let (i, t) = pick(
            self.engine.scene(),
            self.engine.bodies(),
            &self.clickable_layers(),
            from,
            dir,
        )?;
        // Not if something else is in front of it everywhere nearby.
        let depth = t * dir.dot(self.camera.basis().forward);
        let ranges = self.engine.gpu.read_ranges(whole(px), 2);
        let visible = ranges.iter().any(|r| f64::from(*r) > depth - 0.05);
        visible.then_some(i)
    }

    fn bench_window(&self, ui: &egui::Ui) {
        let Some(bench) = &self.bench else {
            return;
        };
        egui::Window::new("Benchmark")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::LEFT_BOTTOM, [12.0, -40.0])
            .show(ui.ctx(), |ui| {
                ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
                ui.monospace(bench.report().trim_end());

                if bench.is_finished() {
                    if ui.button("Copy results").clicked() {
                        ui.ctx().copy_text(bench.report().to_owned());
                    }
                } else {
                    ui.weak("Running, please do not touch the mouse");
                }
            });
    }

    pub fn benchmark_report(&self) -> Option<&str> {
        let bench = self.bench.as_ref().filter(|b| b.is_finished())?;
        Some(bench.report())
    }
}

impl eframe::App for App {
    fn raw_input_hook(&mut self, _: &egui::Context, input: &mut egui::RawInput) {
        // The driver of a 3D mouse also turns the wheel for programs that it
        // does not know, which would move the view twice.
        if self.space_mouse.is_in_use() {
            let is_wheel = |e: &egui::Event| matches!(e, egui::Event::MouseWheel { .. });
            input.events.retain(|e| !is_wheel(e));
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _: &mut eframe::Frame) {
        self.follow_memory();
        self.follow_folder();
        self.follow_task();
        self.follow_tape();
        self.follow_checks();
        egui::Panel::top("toolbar").show(ui, |ui| self.toolbar(ui));
        egui::Panel::bottom("status").show(ui, |ui| self.status_bar(ui));
        egui::Panel::right("layers")
            .default_size(330.0)
            .show(ui, |ui| self.side_panel(ui));
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE)
            .show(ui, |ui| self.picture(ui));
        if self.tape.on {
            self.tape_window(ui);
        } else if self.checks.on {
            self.checks_window(ui);
        } else {
            self.selection_panel(ui);
        }
        self.bench_window(ui);
        self.save_window(ui);
        self.send_window(ui);
        self.opening_window(ui);
        self.task_window(ui);
        self.ask_window(ui);
        self.wizard(ui);
    }

    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        eframe::set_value(storage, Self::SETTINGS, &self.settings);
    }
}

/// The usual fonts, and those of Windows for signs that they lack, as nobody
/// knows which ones an AI program uses.
fn fonts() -> egui::FontDefinitions {
    let mut all = egui::FontDefinitions::default();
    let windows = std::env::var_os("WINDIR").map_or("C:/Windows".into(), PathBuf::from);
    for name in ["segoeui.ttf", "seguisym.ttf"] {
        let Ok(bytes) = std::fs::read(windows.join("Fonts").join(name)) else {
            continue;
        };
        let font = egui::FontData::from_owned(bytes);
        all.font_data.insert(name.into(), Arc::new(font));
        for family in all.families.values_mut() {
            family.push(name.into());
        }
    }
    all
}

fn whole(px: DVec2) -> [u32; 2] {
    [px.x.max(0.0) as u32, px.y.max(0.0) as u32]
}

/// The scan files that were saved with a project.
fn scans_in(folder: &Path) -> Vec<PathBuf> {
    let files = std::fs::read_dir(folder.join(SCAN)).into_iter().flatten();
    let mut paths: Vec<PathBuf> = files.flatten().map(|f| f.path()).collect();
    paths.retain(|p| {
        let ending = p.extension().unwrap_or_default().to_string_lossy();
        ENDINGS.contains(&ending.to_ascii_lowercase().as_str())
    });
    paths
}

/// A colored square and a name.
fn swatch(ui: &mut egui::Ui, [r, g, b]: [u8; 3], name: &str) {
    ui.horizontal(|ui| {
        let (rect, _) = ui.allocate_exact_size(egui::vec2(12.0, 12.0), egui::Sense::hover());
        ui.painter()
            .rect_filled(rect, 2.0, Color32::from_rgb(r, g, b));
        if !name.is_empty() {
            ui.label(name);
        }
    });
}

/// A checkbox without visible text; `name` is for screen readers.
fn toggle(ui: &mut egui::Ui, enabled: bool, on: &mut bool, name: &str) -> egui::Response {
    let mut off = false;
    let value = if enabled { on } else { &mut off };
    let response = ui.add_enabled(enabled, egui::Checkbox::without_text(value));
    let checked = *value;
    response
        .widget_info(|| egui::WidgetInfo::selected(egui::Role::CheckBox, enabled, checked, name));
    response
}

/// Minutes and seconds, such as 2:07.
fn clock(d: Duration) -> String {
    let s = d.as_secs();
    format!("{}:{:02}", s / 60, s % 60)
}

fn log_line(n: &Note) -> String {
    let indent = if n.step { "" } else { "  " };
    let who = n.who.as_ref().map_or(String::new(), |w| format!("{w}: "));
    format!("{:>6}  {indent}{who}{}", clock(n.after), n.text)
}

/// The same with colors: who speaks stands out, and what they say more than
/// what they do.
fn log_text(ui: &egui::Ui, n: &Note) -> egui::text::LayoutJob {
    let v = ui.visuals();
    let mut job = egui::text::LayoutJob::default();
    let mut put = |text: &str, color: Color32| {
        let font = match n.who {
            Some(_) => egui::FontId::proportional(13.0),
            None => egui::FontId::monospace(11.5),
        };
        job.append(text, 0.0, egui::TextFormat::simple(font, color));
    };
    let indent = if n.step { "" } else { "  " };
    put(
        &format!("{:>6}  {indent}", clock(n.after)),
        v.weak_text_color(),
    );
    if let Some(who) = &n.who {
        put(&format!("{who}: "), area_color(area_of(who), v.dark_mode));
    }
    let color = match (n.step || n.said, n.who.is_some()) {
        (true, _) => v.strong_text_color(),
        (false, true) => v.weak_text_color(),
        (false, false) => v.text_color(),
    };
    put(&n.text, color);
    if n.open {
        put(" ...", v.weak_text_color());
    }
    job
}

/// The log, with its latest lines in view.
fn log_lines(ui: &mut egui::Ui, log: &[Note], height: f32) {
    // Copying the log still gives all of it.
    const MOST: usize = 800;
    let log = &log[log.len().saturating_sub(MOST)..];
    egui::Frame::canvas(ui.style()).show(ui, |ui| {
        egui::ScrollArea::vertical()
            .id_salt("log")
            .max_height(height)
            .min_scrolled_height(height)
            .auto_shrink(false)
            .stick_to_bottom(true)
            .show(ui, |ui| {
                for n in log {
                    ui.add(egui::Label::new(log_text(ui, n)).wrap());
                }
            });
    });
}

/// Drag or type a height. Shown as an elevation, stored relative to `base`.
fn height_field(ui: &mut egui::Ui, z: &mut f64, base: f64, units: Units, name: &str) {
    let mut elevation = *z + base;
    let field = egui::DragValue::new(&mut elevation)
        .speed(0.01)
        .custom_formatter(move |v, _| units.length(v))
        .custom_parser(move |t| units.parse(t));
    let response = ui
        .add(field)
        .on_hover_text(format!("{name}. Drag, or click to type"));
    if response.changed() {
        *z = elevation - base;
    }
}

/// All types in the order of the alphabet.
fn by_name() -> [ItemType; ItemType::ALL.len()] {
    let mut all = ItemType::ALL;
    all.sort_by_key(|t| t.label().to_lowercase());
    all
}

fn single(item: ItemType) -> &'static str {
    match item {
        ItemType::Pipe => "Pipe",
        ItemType::Duct => "Duct",
        ItemType::Floor => "Floor",
        ItemType::Wall => "Wall",
        ItemType::Column => "Column",
        ItemType::Beam => "Beam",
        ItemType::Bollard => "Bollard",
        ItemType::Mullion => "Mullion",
        ItemType::Ceiling => "Ceiling",
        ItemType::Window => "Window",
        ItemType::Door => "Door",
        ItemType::Lighting => "Light",
        ItemType::Hanger => "Hanger",
        ItemType::LightSupport => "Light support",
        ItemType::AirTerminal => "Air terminal",
        ItemType::Sprinkler => "Sprinkler",
        ItemType::Railing => "Railing",
        ItemType::ParkingSpace => "Parking space",
        ItemType::Stair => "Stair",
        ItemType::Vehicle => "Vehicle",
        other => other.label(),
    }
}

/// What is known about an element, as pairs of name and value.
pub fn describe(
    e: &Element,
    level: &str,
    units: Units,
    origin: DVec3,
) -> Vec<(&'static str, String)> {
    let mut rows = vec![];
    let size = e.size.clone().unwrap_or_default();
    if let Some(kind) = &e.kind {
        rows.push(("Kind", kind.clone()));
    }
    if let Some(r) = &e.review {
        let was = r
            .was
            .as_ref()
            .map(|w| format!(", was {}", w.replace('_', " ")));
        rows.push(("Reviewed by", r.by.clone() + &was.unwrap_or_default()));
        if r.checked && r.by != PERSON {
            rows.push(("Confirmed by", PERSON.into()));
        }
        if let Some(why) = &r.why {
            rows.push(("Reason", why.clone()));
        }
    }
    let flat = |a: [f64; 3], b: [f64; 3]| (b[0] - a[0]).hypot(b[1] - a[1]);
    let section = |s: &Section| match *s {
        Section::Round { radius } => format!("{} OD", units.length(2.0 * radius)),
        Section::Rect { width, height, .. } => format!(
            "{} wide, {} high",
            units.length(width),
            units.length(height)
        ),
    };
    let upright = {
        let (a, b) = e.shape.ends();
        flat(a, b) < 0.01
    };
    let things = [ItemType::Equipment, ItemType::Vehicle, ItemType::Furniture];
    let stands = upright && things.contains(&e.class);
    match e.shape {
        Shape::Bend { section: ref s, .. } => rows.push(("Size", section(s))),
        Shape::Taper {
            ref from, ref to, ..
        } => rows.push(("Size", format!("{} to {}", section(from), section(to)))),
        Shape::Cylinder { radius, .. } => {
            let measured = units.length(size.measured_od.unwrap_or(radius * 2.0));
            rows.push((
                "Size",
                match size.nominal {
                    Some(nominal) => format!("{nominal}, measured {measured} OD"),
                    None => format!("{measured} OD, measured"),
                },
            ));
        }
        Shape::Box {
            start,
            end,
            width,
            height,
            ..
        } if e.class == ItemType::Wall => {
            rows.push(("Thickness", units.length(width)));
            rows.push(("Height", units.length(height)));
            rows.push(("Length", units.length(flat(start, end))));
        }
        Shape::Box {
            start, end, height, ..
        } if [ItemType::Door, ItemType::Window].contains(&e.class) => {
            rows.push(("Width", units.length(flat(start, end))));
            rows.push(("Height", units.length(height)));
        }
        Shape::Slab(ref s) if e.class == ItemType::ParkingSpace && s.outline.len() == 4 => {
            let side = |i: usize| {
                let (a, b) = (s.outline[i], s.outline[(i + 1) % 4]);
                (b[0] - a[0]).hypot(b[1] - a[1])
            };
            let mut sides = [side(0).midpoint(side(2)), side(1).midpoint(side(3))];
            sides.sort_by(f64::total_cmp);
            let [wide, long] = sides.map(|v| units.length(v));
            rows.push(("Size", format!("{wide} wide, {long} long")));
        }
        Shape::Slab(ref s) => {
            rows.push(("Area", units.area(s.area())));
            let side = if e.class == ItemType::Ceiling {
                ("Height of lower side", s.top - s.thickness)
            } else {
                ("Height of upper side", s.top)
            };
            rows.push((side.0, units.length(side.1 + origin.z)));
            if let Some(r) = &s.relief {
                let mm = r.mm.iter().flatten();
                let ends = (mm.clone().min(), mm.max());
                if let (Some(lo), Some(hi)) = ends {
                    let uneven = f64::from(hi - lo) / 1000.0;
                    rows.push(("Lowest to highest", units.length(uneven)));
                }
            }
        }
        Shape::Box { width, .. } if e.class == ItemType::Stair => {
            rows.push(("Width", units.length(width)));
            rows.push(("Steps", (e.parts.len() + 1).to_string()));
            if let (Some(rise), Some(run)) = (size.rise, size.run) {
                let each = format!("{} high, {} deep", units.length(rise), units.length(run));
                rows.push(("Each step", each));
            }
        }
        Shape::Box {
            start,
            end,
            width,
            height,
            ..
        } if stands => rows.push((
            "Size",
            format!(
                "{} wide, {} deep, {} high",
                units.length(width.max(height)),
                units.length(width.min(height)),
                units.length((end[2] - start[2]).abs())
            ),
        )),
        Shape::Profile { .. } => {}
        Shape::Box { width, height, .. } => rows.push((
            "Size",
            format!(
                "{} wide, {} high",
                units.length(width),
                units.length(height)
            ),
        )),
    }
    if size.insulated == Some(true) {
        rows.push(("Insulation", "Yes, size is over the insulation".into()));
    }
    let (start, end) = e.shape.ends();
    let (start, end) = (DVec3::from_array(start), DVec3::from_array(end));
    let run = !matches!(e.shape, Shape::Slab(_))
        && !stands
        && ![
            ItemType::Wall,
            ItemType::Door,
            ItemType::Window,
            ItemType::Stair,
        ]
        .contains(&e.class);
    if run {
        rows.push(("Length", units.length(e.shape.length())));
        let (a, b) = (
            units.length(start.z + origin.z),
            units.length(end.z + origin.z),
        );
        let center = if a == b { a } else { format!("{a} to {b}") };
        rows.push(("Center height", center));
    }
    rows.push(("Level", level.to_owned()));

    if !e.connects.is_empty() {
        rows.push(("Connects to", e.connects.join(", ")));
    }
    if e.is_fitting() && !e.unseen.is_empty() {
        rows.push(("Seen", "No, it is inferred from what it connects".into()));
    }
    if let Some(seen) = &e.observed_faces {
        rows.push((
            "Sides seen",
            format!("{}; the rest is inferred", seen.join(", ")),
        ));
    }
    if let Some(fit) = e.fit {
        rows.push(("Confidence", format!("{:.0}%", fit.confidence * 100.0)));
        rows.push(("Average error", units_small(units, fit.rms)));
        if let Some(arc) = fit.arc_deg {
            rows.push(("Part seen", format!("{arc:.0} of 360 degrees")));
        }
    }
    rows.push(("Found by", e.method.replace('_', " ")));
    rows.push(("ID", e.id.clone()));
    rows
}

/// Fitting errors are far below 1/16 inch, so show decimals.
fn units_small(units: Units, meters: f64) -> String {
    match units {
        Units::FeetInches => format!("{:.3}\"", meters / 0.0254),
        Units::Metric => format!("{:.1} mm", meters * 1000.0),
    }
}

/// `1,234`, `12.3 M` or `1.93 B`.
fn count(n: u64) -> String {
    let f = n as f64;
    match n {
        0..=999 => n.to_string(),
        1_000..=999_999 => format!("{},{:03}", n / 1000, n % 1000),
        1_000_000..=999_949_999 => format!("{:.1} M", f / 1e6),
        _ => format!("{:.2} B", f / 1e9),
    }
}

/// Small axes in the corner of the picture.
fn axes(painter: &egui::Painter, rect: egui::Rect, camera: &Camera) {
    let b = camera.basis();
    let center = rect.left_bottom() + egui::vec2(44.0, -44.0);
    let mut lines = [
        (DVec3::X, "x", Color32::from_rgb(225, 85, 80)),
        (DVec3::Y, "y", Color32::from_rgb(95, 190, 95)),
        (DVec3::Z, "z", Color32::from_rgb(95, 150, 235)),
    ];
    // Farthest first.
    lines.sort_by(|p, q| q.0.dot(b.forward).total_cmp(&p.0.dot(b.forward)));
    for (axis, name, color) in lines {
        let d = egui::vec2(axis.dot(b.right) as f32, -axis.dot(b.up) as f32);
        if d.length() < 0.05 {
            continue;
        }
        painter.line_segment([center, center + d * 26.0], egui::Stroke::new(2.0, color));
        painter.text(
            center + d * 35.0,
            egui::Align2::CENTER_CENTER,
            name,
            egui::FontId::proportional(13.0),
            color,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use s2p_core::elements::{Fit, Size};

    #[test]
    fn a_two_inch_pipe_reads_like_one() {
        let mut e = Element {
            detail: None,
            id: "pipe-000001".into(),
            class: ItemType::Pipe,
            class_confidence: None,
            level: "L1".into(),
            host: None,
            kind: None,
            connects: vec![],
            parts: vec![],
            shape: Shape::Cylinder {
                start: [0.0, 0.0, 3.0],
                end: [3.048, 0.0, 3.0],
                radius: 0.0302,
            },
            size: Some(Size {
                measured_od: Some(0.0604),
                nominal: Some("NPS 2".into()),
                insulated: Some(false),
                ..Size::default()
            }),
            observed_faces: None,
            fit: Some(Fit {
                rms: 0.0011,
                inliers: 900,
                arc_deg: Some(150.0),
                confidence: 0.92,
            }),
            unseen: vec![],
            method: "slice_ransac".into(),
            review: None,
        };
        let row = |e: &Element, u, name| {
            let rows = describe(e, "Level 1", u, DVec3::new(0.0, 0.0, 100.0));

            rows.into_iter().find(|r| r.0 == name).map(|r| r.1)
        };
        let feet = Units::FeetInches;
        assert_eq!(
            row(&e, feet, "Size").as_deref(),
            Some("NPS 2, measured 2 3/8\" OD")
        );
        assert_eq!(row(&e, feet, "Length").as_deref(), Some("10'-0\""));
        assert_eq!(row(&e, feet, "Average error").as_deref(), Some("0.043\""));
        assert_eq!(
            row(&e, Units::Metric, "Center height").as_deref(),
            Some("103.000 m")
        );
        assert_eq!(row(&e, feet, "Confidence").as_deref(), Some("92%"));
        e.size = None;
        assert_eq!(
            row(&e, Units::Metric, "Size").as_deref(),
            Some("60.4 mm OD, measured")
        );
    }

    #[test]
    fn counts_are_short() {
        for (n, text) in [
            (12, "12"),
            (12_034, "12,034"),
            (12_340_000, "12.3 M"),
            (999_960_000, "1.00 B"),
            (1_930_000_000, "1.93 B"),
        ] {
            assert_eq!(count(n), text);
        }
    }
}
