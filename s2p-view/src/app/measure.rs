//! The tape measure in the window: picking places, drawing and the list.

use super::{single, whole, App};
use crate::model::Body;
use crate::scene::Scene;
use crate::tape::{
    clear_height, clear_height_of_model, column, snap, Clear, Expected, Measure, Mode, NoClear,
    Overhead, Spot,
};
use crate::units::Units;
use eframe::egui::{self, Color32, Key, RichText};
use glam::{DVec2, DVec3};
use s2p_core::items::ItemType;
use std::sync::mpsc::{channel, Receiver, Sender};

/// A place in the picture.
#[derive(Clone, Copy, Debug)]
struct Place {
    at: DVec3,
    /// Exactly on a drawn element, so there is no scanned point to look for.
    exact: bool,
    /// The element that is there.
    element: Option<usize>,
}

/// What a background thread found in the scan.
enum Found {
    /// The scanned point for the first or second end of a tape.
    Point { id: u64, first: bool, at: DVec3 },
    Clear {
        id: u64,
        at: DVec2,
        clear: Result<Clear, NoClear>,
    },
}

pub struct Tape {
    pub on: bool,
    pub mode: Mode,
    /// Where the tape being pulled starts.
    pub start: Option<DVec3>,
    pub done: Vec<Measure>,
    /// Why the last click measured nothing.
    pub trouble: Option<NoClear>,
    /// The end of the tape at the mouse, and the place measured to.
    hover: Option<[DVec3; 2]>,
    /// Number of the measurement that is being made.
    next: u64,
    answers: (Sender<Found>, Receiver<Found>),
}

impl Default for Tape {
    fn default() -> Self {
        Self {
            on: false,
            mode: Mode::Free,
            start: None,
            done: vec![],
            trouble: None,
            hover: None,
            next: 0,
            answers: channel(),
        }
    }
}

impl Tape {
    fn set_mode(&mut self, mode: Mode) {
        self.mode = mode;
        self.trouble = None;
        if mode == Mode::Clearance {
            self.start = None;
        }
    }

    fn switch(&mut self, on: bool) {
        self.on = on;
        self.start = None;
        self.hover = None;
        self.trouble = None;
    }

    fn finish(&mut self, from: DVec3, picked: DVec3, overhead: Option<Overhead>) {
        self.done.push(Measure {
            id: self.next,
            mode: self.mode,
            from,
            picked,
            overhead,
        });
        self.start = None;
        self.next += 1;
    }
}

const FREE: Color32 = Color32::from_rgb(255, 214, 70);

fn color(mode: Mode) -> Color32 {
    match mode {
        Mode::Free => FREE,
        Mode::X => Color32::from_rgb(240, 105, 95),
        Mode::Y => Color32::from_rgb(110, 210, 110),
        Mode::Z => Color32::from_rgb(120, 170, 255),
        Mode::Clearance => Color32::from_rgb(120, 230, 230),
    }
}

impl App {
    /// What is drawn at a pixel, or a few pixels beside it.
    fn place_at(&self, px: DVec2) -> Option<Place> {
        let reach = self.engine.reach(&self.camera);
        let (eye, sight) = self.camera.ray(px, self.size_f(), reach);
        let ahead = sight.dot(self.camera.basis().forward);
        // Thin things and edges are hard to hit exactly.
        let depth = [2, 5, 8].into_iter().find_map(|r| {
            let ranges = self.engine.gpu.read_ranges(whole(px), r);
            let nearest = ranges.into_iter().fold(f32::INFINITY, f32::min);
            nearest.is_finite().then_some(f64::from(nearest))
        })?;
        let hit = crate::model::pick(
            self.engine.scene(),
            self.engine.bodies(),
            &self.layers,
            eye,
            sight,
        );
        // Elements are drawn 1 cm closer than they are.
        let behind = |t: f64| t * ahead - 0.01 - depth;
        if let Some((i, t)) = hit.filter(|(_, t)| behind(*t).abs() < 0.004) {
            return Some(Place {
                at: eye + sight * t,
                exact: true,
                element: Some(i),
            });
        }
        Some(Place {
            at: eye + sight * (depth / ahead),
            exact: false,
            element: hit.filter(|(_, t)| behind(*t).abs() < 0.06).map(|h| h.0),
        })
    }

    /// Looks for the scanned point closest to where the mouse is.
    fn find_point(&self, px: DVec2, at: DVec3, first: bool) {
        let scene = self.engine.scene();
        let reach = self.engine.reach(&self.camera);
        let (eye, sight) = self.camera.ray(px, self.size_f(), reach);
        let depth = if self.camera.parallel {
            1.0
        } else {
            at.distance(eye)
        };
        let near = (6.0 * depth / self.camera.focal_px(self.size_f().y)).clamp(0.01, 0.25);
        let (id, send) = (self.tape.next, self.tape.answers.0.clone());
        let (folder, ctx) = (scene.folder.join("tiles"), self.ctx.clone());
        let tiles = scene.tiles.clone();
        std::thread::spawn(move || {
            // The place in the picture is good enough if this fails.
            if let Ok(Some(at)) = snap(&folder, &tiles, at, sight, near) {
                let _ = send.send(Found::Point { id, first, at });
                ctx.request_repaint();
            }
        });
    }

    fn find_clearance(&mut self, px: DVec2, place: &Place) {
        let scene = self.engine.scene();
        let reach = self.engine.reach(&self.camera);
        let (_, sight) = self.camera.ray(px, self.size_f(), reach);
        let from_below = sight.z > 0.0;
        let elements = scene.elements.as_ref().map(|f| &f.elements);
        let element = place.element.and_then(|i| elements?.get(i));
        let spot = Spot {
            z: place.at.z,
            from_below,
            on_floor: element.is_some_and(|e| e.class == ItemType::Floor),
            hangs: element.is_some_and(|e| hangs(e.class)),
            floors: floors_under(scene, self.engine.bodies(), place.at, from_below),
        };
        let (id, at) = (self.tape.next, place.at.truncate());
        if scene.tiles.is_empty() {
            let up = |z: f64| {
                let hits = self.engine.bodies().iter();
                hits.filter_map(|b| b.hit(at.extend(z), DVec3::Z))
                    .min_by(f64::total_cmp)
            };
            let clear = clear_height_of_model(&spot, up);
            self.take(Found::Clear { id, at, clear });
            return;
        }
        let (send, ctx) = (self.tape.answers.0.clone(), self.ctx.clone());
        let (folder, tiles) = (scene.folder.join("tiles"), scene.tiles.clone());
        std::thread::spawn(move || {
            let clear = match column(&folder, &tiles, at) {
                Ok(z) => clear_height(&z, &spot),
                Err(_) => Err(NoClear::Unreadable),
            };
            let _ = send.send(Found::Clear { id, at, clear });
            ctx.request_repaint();
        });
    }

    /// The element whose lower side is at a place.
    fn element_over(&self, at: DVec3) -> Option<String> {
        const BACK: f64 = 0.15;
        let scene = self.engine.scene();
        let elements = &scene.elements.as_ref()?.elements;
        let beside = [(0.0, 0.0), (1.0, 0.0), (-1.0, 0.0), (0.0, 1.0), (0.0, -1.0)];
        let off = |i: usize| {
            let body = self.engine.bodies().get(i)?;
            let offs = beside.iter().filter_map(|(x, y)| {
                let from = at + DVec3::new(x * 0.03, y * 0.03, -BACK);
                Some((body.hit(from, DVec3::Z)? - BACK).abs())
            });
            offs.min_by(f64::total_cmp).filter(|d| *d < 0.06)
        };
        (0..elements.len())
            .filter_map(|i| Some((i, off(i)?)))
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(i, _)| match elements[i].class {
                ItemType::Floor => "slab above".into(),
                other => single(other).to_lowercase(),
            })
    }

    fn take(&mut self, found: Found) {
        match found {
            Found::Point { id, first, at } => {
                if id == self.tape.next {
                    if let (true, Some(start)) = (first, &mut self.tape.start) {
                        *start = at;
                    }
                } else if let Some(m) = self.tape.done.iter_mut().find(|m| m.id == id) {
                    *(if first { &mut m.from } else { &mut m.picked }) = at;
                }
            }
            Found::Clear { id, at, clear } => {
                // Only the last click counts.
                if id != self.tape.next || self.tape.mode != Mode::Clearance {
                    return;
                }
                match clear {
                    Ok(c) => {
                        let overhead = Overhead {
                            under: self.element_over(at.extend(c.above)),
                            floor_seen: c.floor_seen,
                        };
                        let ends = (at.extend(c.floor), at.extend(c.above));
                        self.tape.finish(ends.0, ends.1, Some(overhead));
                    }
                    Err(why) => self.tape.trouble = Some(why),
                }
            }
        }
    }

    pub(super) fn follow_tape(&mut self) {
        while let Ok(found) = self.tape.answers.1.try_recv() {
            self.take(found);
        }
    }

    /// Where the tape would end with the mouse at a pixel, and the place it
    /// would be measured to. True if that is a place in the scan.
    fn tape_end(&self, px: DVec2) -> Option<([DVec3; 2], bool)> {
        let place = self.place_at(px);
        let Some(start) = self.tape.start else {
            let at = place?.at;
            return Some(([at, at], !place?.exact));
        };
        if let Some(p) = place {
            return Some(([self.tape.mode.end(start, p.at), p.at], !p.exact));
        }
        let reach = self.engine.reach(&self.camera);
        let (eye, sight) = self.camera.ray(px, self.size_f(), reach);
        let end = self.tape.mode.in_the_open(start, eye, sight)?;
        Some(([end, end], false))
    }

    /// A click with the left button while measuring.
    pub(super) fn tape_click(&mut self, px: DVec2) {
        self.tape.trouble = None;
        if self.tape.mode == Mode::Clearance {
            if let Some(place) = self.place_at(px) {
                // An answer that is still on its way is for an earlier click.
                self.tape.next += 1;
                self.find_clearance(px, &place);
            }
            return;
        }
        let Some(([_, picked], scanned)) = self.tape_end(px) else {
            return;
        };
        let first = self.tape.start.is_none();
        if scanned {
            self.find_point(px, picked, first);
        }
        match self.tape.start {
            None => self.tape.start = Some(picked),
            Some(start) => self.tape.finish(start, picked, None),
        }
    }

    /// M starts and ends measuring; X, Y and Z lock the tape to an axis, and
    /// the same key again frees it.
    pub(super) fn tape_keys(&mut self, ui: &egui::Ui) {
        let pressed = |k: Key| ui.input(|i| i.modifiers.is_none() && i.key_pressed(k));
        if pressed(Key::M) {
            self.tape.switch(!self.tape.on);
        }
        if !self.tape.on {
            return;
        }
        for (key, mode) in [
            (Key::F, Mode::Free),
            (Key::X, Mode::X),
            (Key::Y, Mode::Y),
            (Key::Z, Mode::Z),
            (Key::C, Mode::Clearance),
        ] {
            if pressed(key) {
                let same = self.tape.mode == mode;
                self.tape.set_mode(if same { Mode::Free } else { mode });
            }
        }
    }

    /// Escape gives up the tape being pulled, or else ends measuring. False if
    /// there was nothing to give up.
    pub(super) fn tape_escape(&mut self) -> bool {
        if self.tape.start.take().is_none() {
            if !self.tape.on {
                return false;
            }
            self.tape.switch(false);
        }
        true
    }

    pub(super) fn tape_button(&mut self, ui: &mut egui::Ui) {
        let button = egui::Button::selectable(self.tape.on, "Measure");
        if ui
            .add(button)
            .on_hover_text("Tape measure and overhead clearance (M)")
            .clicked()
        {
            self.tape.switch(!self.tape.on);
        }
    }

    pub(super) fn tape_window(&mut self, ui: &egui::Ui) {
        let units = self.settings.units;
        let mut close = false;
        egui::Window::new("Measure")
            .id(egui::Id::unique("measure"))
            .title_bar(false)
            .resizable(false)
            .anchor(egui::Align2::LEFT_TOP, [12.0, 48.0])
            .show(ui.ctx(), |ui| {
                ui.horizontal(|ui| {
                    for mode in Mode::ALL {
                        let hint = match mode {
                            Mode::Free => "From one place to another (F)",
                            Mode::X => "Only along x (X)",
                            Mode::Y => "Only along y (Y)",
                            Mode::Z => "Only up or down (Z)",
                            Mode::Clearance => "From the floor up to the lowest thing over it (C)",
                        };
                        let on = self.tape.mode == mode;
                        let button = egui::Button::selectable(on, mode.label());
                        if ui.add(button).on_hover_text(hint).clicked() {
                            self.tape.set_mode(mode);
                        }
                    }
                    ui.add_space(12.0);
                    close = ui.small_button("Close").clicked();
                });
                match (self.tape.trouble, self.tape.mode, self.tape.start) {
                    (Some(why), ..) => ui.colored_label(ui.visuals().warn_fg_color, why.text()),
                    (_, Mode::Clearance, _) => {
                        ui.weak("Click the floor, or something overhead to measure down from")
                    }
                    (_, _, None) => ui.weak("Click where the tape starts"),
                    (_, _, Some(_)) => ui.weak("Click where it ends. Esc starts over"),
                };
                if !self.tape.done.is_empty() {
                    ui.separator();
                    self.tape_list(ui, units);
                }
            });
        if close {
            self.tape.switch(false);
        }
    }

    fn tape_list(&mut self, ui: &mut egui::Ui, units: Units) {
        let mut remove = None;
        egui::ScrollArea::vertical()
            .max_height(260.0)
            .show(ui, |ui| {
                egui::Grid::new("tapes")
                    .num_columns(7)
                    .striped(true)
                    .show(ui, |ui| {
                        for name in ["", "Length", "X", "Y", "Z", "On plan", ""] {
                            ui.weak(name);
                        }
                        ui.end_row();
                        // The latest on top, numbered as in the picture.
                        for (i, m) in self.tape.done.iter().enumerate().rev() {
                            let number = RichText::new(format!("{}", i + 1)).color(color(m.mode));
                            ui.label(number.strong());
                            ui.strong(units.length(m.length()));
                            if let Some(o) = &m.overhead {
                                let text = under(o);
                                ui.weak("");
                                ui.weak("");
                                ui.label(units.length(m.change().z));
                                ui.weak(text);
                            } else {
                                for v in m.change().to_array() {
                                    ui.label(units.length(v));
                                }
                                ui.label(units.length(m.level_length()));
                            }
                            let button = ui.small_button("✖").on_hover_text("Remove");
                            button.widget_info(|| {
                                let name = format!("Remove measurement {}", i + 1);
                                egui::WidgetInfo::labeled(egui::Role::Button, true, name)
                            });
                            if button.clicked() {
                                remove = Some(i);
                            }
                            ui.end_row();
                        }
                    });
            });
        if let Some(i) = remove {
            self.tape.done.remove(i);
        }
        ui.horizontal(|ui| {
            if ui
                .button("Copy")
                .on_hover_text("Copies the list, ready to paste into a spreadsheet")
                .clicked()
            {
                ui.ctx().copy_text(as_table(&self.tape.done, units));
            }
            if ui.button("Clear all").clicked() {
                self.tape.done.clear();
            }
        });
    }

    /// Looks at what is under the mouse, once the picture is drawn.
    pub(super) fn tape_hover(&mut self, px: Option<DVec2>, moving: bool) {
        let end = px.filter(|_| self.tape.on && !moving);
        self.tape.hover = end.and_then(|px| Some(self.tape_end(px)?.0));
    }

    pub(super) fn draw_tapes(
        &self,
        painter: &egui::Painter,
        rect: egui::Rect,
        to_pos: impl Fn(DVec2) -> egui::Pos2,
    ) {
        let (size, reach) = (self.size_f(), self.engine.reach(&self.camera));
        let on_screen = |a: DVec3, b: DVec3| {
            let line = self.camera.line_on_screen([a, b], size, reach)?;
            Some(line.map(&to_pos))
        };
        let units = self.settings.units;
        for (i, m) in self.tape.done.iter().enumerate() {
            let Some(line) = on_screen(m.from, m.to()) else {
                continue;
            };
            let color = color(m.mode);
            let dashed = m.overhead.as_ref().is_some_and(|o| !o.floor_seen);
            draw_line(painter, line, color, dashed);
            if m.picked.distance(m.to()) > 0.002 {
                if let Some(aside) = on_screen(m.to(), m.picked) {
                    dashes(painter, aside, color.gamma_multiply(0.7));
                }
            }
            let text = format!("{}:  {}", i + 1, tape_text(m, units));
            draw_label(painter, rect, line, &text, color);
        }

        let color = color(self.tape.mode);
        let Some([end, picked]) = self.tape.hover else {
            if let Some([at, _]) = self.tape.start.and_then(|s| on_screen(s, s)) {
                painter.circle_stroke(at, 4.0, egui::Stroke::new(2.0, color));
            }
            return;
        };
        if let Some([at, _]) = on_screen(picked, picked) {
            painter.circle_stroke(at, 4.0, egui::Stroke::new(2.0, color));
        }
        let Some(start) = self.tape.start else {
            return;
        };
        if let Some(line) = on_screen(start, end) {
            draw_line(painter, line, color, false);
            if let Some(aside) = on_screen(end, picked) {
                dashes(painter, aside, color.gamma_multiply(0.7));
            }
            let text = units.length(start.distance(end));
            draw_label(painter, rect, line, &text, color);
        }
    }
}

/// The floors below a place, the next one first. Fitted floors know best, as
/// one level can have steps and pits.
pub fn floors_under(scene: &Scene, bodies: &[Body], at: DVec3, from_below: bool) -> Vec<Expected> {
    // A duct right under the next level still belongs to the one below.
    let highest = at.z + if from_below { -0.3 } else { 0.15 };
    let floor = |z: f64, fitted: bool| Expected { z, fitted };
    let elements = scene.elements.iter().flat_map(|f| &f.elements);
    let mut floors: Vec<Expected> = (elements.zip(bodies))
        .filter(|(e, _)| e.class == ItemType::Floor)
        .filter_map(|(_, b)| b.hit(at.with_z(highest), DVec3::NEG_Z))
        .map(|down| floor(highest - down, true))
        .collect();
    let levels = scene.levels.iter().map(|l| l.z_floor);
    for z in levels.filter(|z| *z <= highest) {
        if !floors.iter().any(|f| (f.z - z).abs() < 2.0) {
            floors.push(floor(z, false));
        }
    }
    floors.sort_by(|a, b| b.z.total_cmp(&a.z));
    floors
}

/// Whether things of a type are mostly over one's head.
fn hangs(item: ItemType) -> bool {
    use ItemType::*;
    matches!(
        item,
        Pipe | Duct
            | Conduit
            | CableTray
            | Unistrut
            | Beam
            | Ceiling
            | Lighting
            | LightSupport
            | Hanger
            | AirTerminal
            | Sprinkler
    )
}

/// What a clear height ends at, and whether its floor was seen.
fn under(o: &Overhead) -> String {
    let what = match &o.under {
        Some(name) => format!("under {name}"),
        None => "under something unnamed".into(),
    };
    if o.floor_seen {
        what
    } else {
        format!("{what}, floor hidden, its height assumed")
    }
}

fn tape_text(m: &Measure, units: Units) -> String {
    let length = units.length(m.length());
    match (&m.overhead, m.mode) {
        (Some(o), _) => match &o.under {
            Some(name) => format!("{length} clear, under {name}"),
            None => format!("{length} clear"),
        },
        (None, Mode::Free) => length,
        (None, mode) => format!("{} {length}", mode.label()),
    }
}

/// Lines with tabs between the values.
fn as_table(all: &[Measure], units: Units) -> String {
    let mut out = String::from("No.\tType\tLength\tX\tY\tZ\tOn plan\tNote\n");
    for (i, m) in all.iter().enumerate() {
        let [x, y, z] = m.change().to_array().map(|v| units.length(v));
        let values = [
            (i + 1).to_string(),
            m.mode.label().into(),
            units.length(m.length()),
            x,
            y,
            z,
            units.length(m.level_length()),
            m.overhead.as_ref().map_or(String::new(), under),
        ];
        out += &values.join("\t");
        out.push('\n');
    }
    out
}

fn draw_line(painter: &egui::Painter, line: [egui::Pos2; 2], color: Color32, dashed: bool) {
    let dark = Color32::from_black_alpha(170);
    let across = (line[1] - line[0]).normalized().rot90() * 7.0;
    let ends = line.map(|p| [p - across, p + across]);
    for (width, color) in [(4.5, dark), (2.0, color)] {
        let stroke = egui::Stroke::new(width, color);
        if !dashed {
            painter.line_segment(line, stroke);
        } else if width < 4.0 {
            dashes(painter, line, color);
        }
        for end in ends {
            painter.line_segment(end, stroke);
        }
    }
}

fn dashes(painter: &egui::Painter, line: [egui::Pos2; 2], color: Color32) {
    // Zoomed in, the ends can be far outside of the window.
    if let Some(line) = inside(line, painter.clip_rect()) {
        painter.extend(egui::Shape::dashed_line(
            &line,
            egui::Stroke::new(1.5, color),
            6.0,
            5.0,
        ));
    }
}

/// The part of a line that is in the picture.
fn inside(line: [egui::Pos2; 2], rect: egui::Rect) -> Option<[egui::Pos2; 2]> {
    let d = line[1] - line[0];
    let (mut from, mut to) = (0.0f32, 1.0f32);
    for (at, step, lo, hi) in [
        (line[0].x, d.x, rect.min.x, rect.max.x),
        (line[0].y, d.y, rect.min.y, rect.max.y),
    ] {
        if step.abs() < 1e-6 {
            if at < lo || at > hi {
                return None;
            }
            continue;
        }
        let (a, b) = ((lo - at) / step, (hi - at) / step);
        from = from.max(a.min(b));
        to = to.min(a.max(b));
    }
    (from <= to).then(|| [line[0] + d * from, line[0] + d * to])
}

/// Writes on the middle of what can be seen of a line.
fn draw_label(
    painter: &egui::Painter,
    rect: egui::Rect,
    line: [egui::Pos2; 2],
    text: &str,
    color: Color32,
) {
    let Some([a, b]) = inside(line, rect) else {
        return;
    };
    let font = egui::FontId::proportional(14.0);
    let text = painter.layout_no_wrap(text.to_owned(), font, color);
    let at = a + (b - a) * 0.5 + egui::vec2(10.0, -text.size().y / 2.0);
    let back = egui::Rect::from_min_size(at, text.size()).expand2(egui::vec2(5.0, 2.0));
    painter.rect_filled(back, 3.0, Color32::from_black_alpha(190));
    painter.galley(at, text, color);
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use egui::pos2;

    #[test]
    fn only_the_visible_part_gets_a_label() {
        let rect = egui::Rect::from_min_max(pos2(0.0, 0.0), pos2(100.0, 50.0));
        let part = inside([pos2(-100.0, 25.0), pos2(300.0, 25.0)], rect).unwrap();
        assert_eq!(part, [pos2(0.0, 25.0), pos2(100.0, 25.0)]);
        let all = [pos2(10.0, 10.0), pos2(20.0, 40.0)];
        assert_eq!(inside(all, rect), Some(all));
        assert_eq!(inside([pos2(0.0, 60.0), pos2(9.0, 60.0)], rect), None);
        assert_eq!(inside([pos2(-9.0, 40.0), pos2(9.0, 70.0)], rect), None);
    }

    #[test]
    fn the_list_can_be_pasted() {
        let foot = 0.3048;
        let clear = Overhead {
            under: Some("duct".into()),
            floor_seen: true,
        };
        let m = Measure {
            id: 1,
            mode: Mode::Clearance,
            from: DVec3::ZERO,
            picked: DVec3::Z * 8.5 * foot,
            overhead: Some(clear),
        };
        let table = as_table(&[m], Units::FeetInches);
        let line = table.lines().nth(1).unwrap();
        let expected = "1\tOverhead clearance\t8'-6\"\t0\"\t0\"\t8'-6\"\t0\"\tunder duct";
        assert_eq!(line, expected);
    }
}
