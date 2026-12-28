//! Goes through what a person should look at, one after the other: zooms in on
//! it, says what is doubtful, and keeps what the person decides.

use super::{by_name, describe, single, App};
use crate::layers::Layers;
use crate::limit::LimitBox;
use crate::scene::SceneTile;
use crate::sight::{seen, Way};
use crate::tasks::Task;
use eframe::egui::{self, Color32, Key, RichText};
use glam::{DVec2, DVec3};
use s2p_ai::tools::CONFIRMED;
use s2p_core::checks::{checks, often_taken_for, one, sort, Check, Doubt, Order, PERSON};
use s2p_core::edit::{Change, Editor};
use s2p_core::elements::{Element, Shape};
use s2p_core::ingest::IngestOptions;
use s2p_core::items::ItemType;
use s2p_core::look::edges;
use s2p_core::Error;
use std::collections::{HashMap, HashSet};
use std::f64::consts::PI;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::time::{Duration, Instant};

const WIDE: f32 = 360.0;
/// Only the middle of something longer is shown.
const LONGEST_M: f64 = 12.0;
/// What is higher over its floor is looked at from below, as it was scanned.
const OVERHEAD_M: f64 = 1.9;
const ASKED: Color32 = Color32::from_rgb(255, 170, 60);
const DOUBTFUL: Color32 = Color32::from_rgb(255, 235, 60);
/// As in the pictures that a review sees.
const UNCLEAR: Color32 = Color32::from_rgb(255, 0, 200);

#[derive(Clone, Debug, PartialEq)]
struct Filter {
    asked_only: bool,
    unclear: bool,
    level: Option<String>,
    class: Option<ItemType>,
    in_box: bool,
    order: Order,
}

/// What a person decided about some elements.
#[derive(Clone, Debug)]
enum Decision {
    Confirm,
    Make {
        class: ItemType,
        kind: Option<String>,
        whole_line: bool,
    },
    Remove,
    TakeBack(Change),
}

struct Answer {
    ids: Vec<String>,
    was_back: bool,
    result: Result<Change, String>,
}

/// Writes decisions one after the other, so that the window never waits.
struct Worker {
    jobs: Sender<(Vec<String>, Decision)>,
    answers: Receiver<Answer>,
}

/// Something to look at, and the ways to do so with what each is worth less.
struct Sight {
    id: String,
    folder: PathBuf,
    tiles: Vec<SceneTile>,
    shapes: Vec<Shape>,
    region: (DVec3, DVec3),
    ways: Vec<(Way, f64)>,
}

/// Finds out from where things can be seen.
struct Watcher {
    jobs: Sender<Sight>,
    answers: Receiver<(String, Vec<(Way, f64)>)>,
}

impl Watcher {
    fn start(ctx: egui::Context) -> Self {
        let (jobs, todo) = channel::<Sight>();
        let (send, answers) = channel();
        std::thread::spawn(move || {
            while let Ok(first) = todo.recv() {
                // Who steps on quickly only needs the last one and the next.
                let mut all = vec![first];
                all.extend(todo.try_iter());
                for s in all.split_off(all.len().saturating_sub(2)) {
                    let ways: Vec<Way> = s.ways.iter().map(|w| w.0).collect();
                    let shares = seen(&s.folder, &s.tiles, &s.shapes, s.region, &ways);
                    let shares = shares.unwrap_or_else(|_| vec![1.0; ways.len()]);
                    let worth = s.ways.iter().zip(shares);
                    let worth = worth.map(|((way, less), seen)| (*way, seen - less));
                    if send.send((s.id, worth.collect())).is_err() {
                        return;
                    }
                    ctx.request_repaint();
                }
            }
        });
        Self { jobs, answers }
    }
}

/// The corners of what is shown of something: all of it, or its middle.
fn place(c: &Check) -> (DVec3, DVec3) {
    let (lo, hi) = (DVec3::from_array(c.low), DVec3::from_array(c.high));
    let half = ((hi - lo) / 2.0).min(DVec3::splat(LONGEST_M / 2.0));
    let middle = (lo + hi) / 2.0;
    (middle - half, middle + half)
}

pub struct Checks {
    pub on: bool,
    /// Everything that is open, and of that what the person wants to see.
    all: Vec<Check>,
    list: Vec<Check>,
    pub now: Option<Check>,
    /// It was clicked in the picture and may not be on the list.
    is_picked: bool,
    filter: Filter,
    /// How much is shown around it, unless everything is.
    around: f64,
    cut: bool,
    /// Otherwise only an outline marks it, and the points stay in view.
    model: bool,
    kind: String,
    whole_line: bool,
    /// Not open any more, even if the folder still says so.
    decided: HashSet<String>,
    steps: Vec<Change>,
    /// Shown as soon as it is there again.
    go_to: Option<String>,
    worker: Option<Worker>,
    watcher: Option<Watcher>,
    /// How well each can be seen from which side, by its first name.
    sights: HashMap<String, Vec<(Way, f64)>>,
    /// The view turns to it as soon as that is known.
    aiming: Option<String>,
    /// Decisions that are being written.
    waiting: usize,
    trouble: Option<String>,
    /// The points still belong to what was there before.
    unsorted: bool,
    is_stale: bool,
    /// Asked whether all shall be confirmed.
    all_of_them: bool,
}

impl Default for Checks {
    fn default() -> Self {
        Self {
            on: false,
            all: vec![],
            list: vec![],
            now: None,
            is_picked: false,
            filter: Filter {
                asked_only: false,
                unclear: false,
                level: None,
                class: None,
                in_box: false,
                order: Order::Near,
            },
            around: 1.0,
            cut: true,
            model: false,
            kind: String::new(),
            whole_line: true,
            decided: HashSet::new(),
            steps: vec![],
            go_to: None,
            worker: None,
            watcher: None,
            sights: HashMap::new(),
            aiming: None,
            waiting: 0,
            trouble: None,
            unsorted: false,
            is_stale: true,
            all_of_them: false,
        }
    }
}

impl Checks {
    /// After the folder has changed.
    pub(super) fn look_again(&mut self) {
        self.is_stale = true;
    }

    /// Before the search or a review gives new names.
    pub(super) fn forget(&mut self) {
        self.decided.clear();
        self.steps.clear();
        self.sights.clear();
        self.go_to = None;
        self.trouble = None;
        self.is_stale = true;
    }

    pub fn questions(&self) -> usize {
        self.all.iter().filter(|c| c.is_asked()).count()
    }

    /// How many the search was not sure of, without questions.
    fn doubtful(&self) -> usize {
        let doubtful = |c: &&Check| !c.is_asked() && !c.is_unclear();
        self.all.iter().filter(doubtful).count()
    }

    pub fn left(&self) -> usize {
        self.list.len()
    }

    /// Whether the view is about to turn.
    pub fn is_aiming(&self) -> bool {
        self.aiming.is_some()
    }

    /// Whether everything is written.
    pub fn is_saved(&self) -> bool {
        self.waiting == 0
    }

    /// Where the current one is in the list.
    fn place(&self) -> Option<usize> {
        let id = self.now.as_ref()?.ids.first()?;
        self.list.iter().position(|c| c.ids.contains(id))
    }

    fn is_wanted(&self, c: &Check, limit: Option<&LimitBox>) -> bool {
        let f = &self.filter;
        (c.is_asked() || !f.asked_only && (f.unclear || !c.is_unclear()))
            && f.level.as_ref().is_none_or(|l| *l == c.level)
            && f.class.is_none_or(|t| t == c.class)
            && limit.is_none_or(|b| !f.in_box || c.is_in(&b.region()))
    }
}

fn write(work: &Path, ids: &[String], what: &Decision) -> Result<Change, Error> {
    let mut e = Editor::for_person(work, &IngestOptions::default())?;
    match what {
        Decision::Confirm => e.confirm(ids)?,
        Decision::Make {
            class,
            kind,
            whole_line,
        } => {
            for id in ids {
                // It may have changed along with the one before.
                let mut all = e.elements.elements.iter().chain(&e.unclear.elements);
                if all.any(|x| x.id == *id) {
                    e.set_type(id, *class, kind.as_deref(), 1.0, *whole_line, "")?;
                }
            }
        }
        Decision::Remove => {
            for id in ids {
                e.remove(id)?;
            }
        }
        Decision::TakeBack(change) => e.take_back(change),
    }
    e.save()
}

impl Worker {
    fn start(work: PathBuf, ctx: egui::Context) -> Self {
        const LONGEST: Duration = Duration::from_secs(20);
        let (jobs, todo) = channel::<(Vec<String>, Decision)>();
        let (send, answers) = channel();
        std::thread::spawn(move || {
            for (ids, what) in todo {
                let started = Instant::now();
                let result = loop {
                    match write(&work, &ids, &what) {
                        // The viewer or another program reads it right now.
                        Err(Error::WorkFolder(_)) if started.elapsed() < LONGEST => {
                            std::thread::sleep(Duration::from_millis(50));
                        }
                        done => break done.map_err(|e| e.to_string()),
                    }
                };
                let answer = Answer {
                    ids,
                    was_back: matches!(what, Decision::TakeBack(_)),
                    result,
                };
                if send.send(answer).is_err() {
                    return;
                }
                ctx.request_repaint();
            }
        });
        Self { jobs, answers }
    }
}

impl App {
    pub(super) fn checks_button(&mut self, ui: &mut egui::Ui) {
        let scene = self.engine.scene();
        let can = scene.elements.is_some() && !scene.tiles.is_empty();
        let (asked, doubtful) = (self.checks.questions(), self.checks.doubtful());
        let text = match (asked, doubtful) {
            (0, 0) => "Check items".to_owned(),
            (0, n) => format!("Check items ({n})"),
            (1, _) => "Check items (1 question)".to_owned(),
            (n, _) => format!("Check items ({n} questions)"),
        };
        let about = "Goes through everything that is doubtful: zooms in on it, says why, and lets \
                     you confirm or correct it";
        if ui
            .add_enabled(can, egui::Button::selectable(self.checks.on, text))
            .on_hover_text(about)
            .clicked()
        {
            if self.checks.on {
                self.close_checks();
            } else {
                self.open_checks();
            }
        }
    }

    pub fn open_checks(&mut self) {
        self.checks.on = true;
        self.checks.filter.asked_only = self.checks.questions() > 0;
        self.checks.now = None;
        self.checks.is_picked = false;
        self.checks.is_stale = true;
        self.tape.on = false;
    }

    fn close_checks(&mut self) {
        self.checks.on = false;
        self.checks.now = None;
        self.checks.trouble = None;
        self.selected = None;
    }

    /// The selected element, whether it is on the list or not.
    pub(super) fn check_selected(&mut self) {
        let scene = self.engine.scene();
        let element = (self.selected).and_then(|i| scene.elements.as_ref()?.elements.get(i));
        let Some(e) = element else {
            // A click beside everything does not lose the place in the list.
            self.select_checked();
            return;
        };
        let listed = self.checks.list.iter().find(|c| c.ids.contains(&e.id));
        let c = listed.cloned().unwrap_or_else(|| one(e, false));
        self.checks.is_picked = listed.is_none();
        self.checks.on = true;
        self.tape.on = false;
        self.take_up(Some(c));
    }

    /// Makes something the current one, without moving the view.
    fn take_up(&mut self, c: Option<Check>) {
        self.checks.kind = (c.as_ref().and_then(|c| c.kind.clone())).unwrap_or_default();
        self.checks.whole_line = true;
        self.checks.now = c;
        self.select_checked();
    }

    fn select_checked(&mut self) {
        let id = self.checks.now.as_ref().and_then(|c| c.ids.first());
        let file = self.engine.scene().elements.as_ref();
        self.selected = id
            .zip(file)
            .and_then(|(id, f)| f.elements.iter().position(|e| e.id == *id));
    }

    /// The elements that the current one is about.
    fn checked(&self) -> Vec<&Element> {
        let now = self.checks.now.as_ref().filter(|_| self.checks.on);
        now.map_or(vec![], |c| self.elements_of(c))
    }

    fn elements_of(&self, c: &Check) -> Vec<&Element> {
        let scene = self.engine.scene();
        let file = if c.is_unclear() {
            &scene.unclear
        } else {
            &scene.elements
        };
        let Some(file) = file else {
            return vec![];
        };
        if let [id] = c.ids.as_slice() {
            return file.elements.iter().filter(|e| e.id == *id).collect();
        }
        let ids: HashSet<&String> = c.ids.iter().collect();
        let mine = file.elements.iter().filter(|e| ids.contains(&e.id));
        mine.collect()
    }

    /// Moves on by some places in the list.
    fn step_to(&mut self, by: isize) {
        let n = self.checks.list.len();
        self.checks.trouble = None;
        self.checks.is_picked = false;
        if n == 0 {
            self.take_up(None);
            return;
        }
        let k = match self.checks.place() {
            Some(k) => (k as isize + by).rem_euclid(n as isize) as usize,
            None => 0,
        };
        let c = self.checks.list.get(k).cloned();
        self.take_up(c);
        self.aim();
    }

    /// Lowest and highest corner of what to look at.
    pub(super) fn checked_place(&self) -> Option<(DVec3, DVec3)> {
        let c = self.checks.now.as_ref().filter(|_| self.checks.on)?;
        let (lo, hi) = place(c);
        let room = DVec3::splat(0.25 + 0.06 * (hi - lo).max_element());
        Some((lo - room, hi + room))
    }

    /// Fits a box into the part of the picture that the window leaves free.
    pub(super) fn fit_beside(&mut self, lo: DVec3, hi: DVec3) {
        let size = self.size_f();
        let covered = f64::from((WIDE + 40.0) * self.ctx.pixels_per_point());
        let covered = covered.min(0.5 * size.x);
        self.camera.fit(lo, hi, size - DVec2::new(covered, 0.0));
        self.camera.pan(DVec2::new(covered / 2.0, 0.0), size.y);
    }

    /// The ways from which it could be looked at, best ones first.
    fn sight_of(&self, c: &Check) -> Option<Sight> {
        let elements = self.elements_of(c);
        let along = elements.first().and_then(|e| {
            let (a, b) = match e.shape {
                Shape::Slab(_) => return None,
                ref s => s.ends(),
            };
            let d = DVec3::from_array(b) - DVec3::from_array(a);
            (d.truncate().length() > 0.5 * d.length()).then(|| d.truncate())
        });
        let scene = self.engine.scene();
        let floor = scene.levels.iter().find(|l| l.id == c.level);
        let height = floor.map_or(0.0, |l| c.middle()[2] - l.z_floor);
        let from_below = c.class == ItemType::Ceiling
            || height > OVERHEAD_M && !matches!(c.class, ItemType::Floor | ItemType::Wall);
        // From the side, and a little along it. Else from anywhere. What is
        // liked less counts less, if it is seen as well.
        let yaws: Vec<(f64, f64)> = match along {
            Some(d) => {
                let line = d.y.atan2(d.x);
                let slanted = |t: f64, less: f64| [t, -t, PI - t, t - PI].map(|t| (line + t, less));
                let square = [PI / 2.0, -PI / 2.0].map(|t| (line + t, 0.03));
                [&slanted(1.05, 0.0)[..], &square, &slanted(0.5, 0.12)].concat()
            }
            None => (0..8)
                .map(|k| (f64::from(k) * PI / 4.0 + 0.4, 0.0))
                .collect(),
        };
        let pitches = match (&c.class, from_below) {
            (ItemType::Floor, _) => vec![(-0.7, 0.0)],
            (ItemType::Ceiling, _) => vec![(0.6, 0.0)],
            (_, true) => vec![(0.4, 0.0), (1.0, 0.1), (-0.5, 0.1), (-1.0, 0.2)],
            (_, false) => vec![(-0.5, 0.0), (0.3, 0.08), (-1.0, 0.1), (1.0, 0.2)],
        };
        let ways = (pitches.into_iter())
            .flat_map(|(pitch, a)| {
                let each = yaws.iter();
                each.map(move |(yaw, b)| (Way { yaw: *yaw, pitch }, a + b))
            })
            .collect();
        let (lo, hi) = place(c);
        let room = if self.checks.cut {
            self.checks.around
        } else {
            4.0
        };
        Some(Sight {
            id: c.ids.first()?.clone(),
            folder: scene.folder.join("tiles"),
            tiles: scene.tiles.clone(),
            shapes: elements.iter().flat_map(|e| e.bodies().cloned()).collect(),
            region: (lo - room, hi + room),
            ways,
        })
    }

    /// Turns the view so that the current one shows well, and zooms in. Where
    /// it can be seen from is found out first, which takes a moment.
    fn aim(&mut self) {
        let Some(now) = self.checks.now.clone() else {
            return;
        };
        let after = self.checks.place().and_then(|k| {
            let list = &self.checks.list;
            list.get(k + 1).or(list.first()).cloned()
        });
        let is_known = |c: &Check| {
            let id = c.ids.first();
            id.is_none_or(|id| self.checks.sights.contains_key(id))
        };
        let missing: Vec<Sight> = ([Some(now.clone()), after].into_iter().flatten())
            .filter(|c| !is_known(c))
            .filter_map(|c| self.sight_of(&c))
            .collect();
        let ctx = self.ctx.clone();
        let watcher = (self.checks.watcher).get_or_insert_with(|| Watcher::start(ctx));
        for sight in missing {
            // Without an answer, the first way is as good as any.
            let _ = watcher.jobs.send(sight);
        }
        self.checks.aiming = now.ids.first().cloned();
        self.turn();
    }

    /// Turns to the current one, once it is known from where it can be seen.
    fn turn(&mut self) {
        let known = &self.checks.sights;
        let Some(ways) = self.checks.aiming.as_ref().and_then(|id| known.get(id)) else {
            return;
        };
        let yaw = self.camera.yaw;
        let worth = |(way, seen): &(Way, f64)| {
            let turn = (way.yaw - yaw).sin().atan2((way.yaw - yaw).cos());
            // The least turn, if there is a choice.
            seen - 0.06 * turn.abs() / PI
        };
        let best = (ways.iter()).max_by(|a, b| worth(a).total_cmp(&worth(b)));
        if let Some((way, _)) = best {
            (self.camera.yaw, self.camera.pitch) = (way.yaw.rem_euclid(2.0 * PI), way.pitch);
        }
        self.checks.aiming = None;
        self.camera.parallel = false;
        if let Some((lo, hi)) = self.checked_place() {
            self.fit_beside(lo, hi);
        }
        self.moved();
    }

    /// Whether only the surroundings of the current one are shown.
    pub(super) fn is_cut(&self) -> bool {
        self.checks.on && self.checks.cut && self.checks.now.is_some()
    }

    /// The layers, so that the current one can be seen whatever they are.
    pub(super) fn shown_layers(&self) -> Layers {
        let mut layers = self.layers.clone();
        let Some(c) = self.checks.now.as_ref().filter(|_| self.checks.on) else {
            return layers;
        };
        layers.items[c.class.code()].model = true;
        if !self.checks.model {
            // The points decide, so nothing may hide them.
            layers.points = true;
            for l in &mut layers.items {
                (l.points, l.model, l.ghost) = (true, false, false);
            }
        }
        if self.checks.cut {
            let room = DVec3::splat(self.checks.around);
            let (lo, hi) = (DVec3::from_array(c.low), DVec3::from_array(c.high));
            layers.limit = Some(LimitBox::around(lo - room, hi + room));
            layers.slice = None;
            layers.levels.fill(true);
        }
        layers
    }

    /// The layers for what can be clicked.
    pub(super) fn clickable_layers(&self) -> Layers {
        let mut layers = self.shown_layers();
        if self.checks.on && !self.checks.model {
            layers.items.iter_mut().for_each(|l| l.model = true);
        }
        layers
    }

    pub(super) fn draw_checked(
        &self,
        painter: &egui::Painter,
        to_pos: impl Fn(DVec2) -> egui::Pos2,
    ) {
        let Some(c) = &self.checks.now else {
            return;
        };
        let color = checked_color(c);
        let (size, reach) = (self.size_f(), self.engine.reach(&self.camera));
        for e in self.checked() {
            for (a, b) in e.bodies().flat_map(edges) {
                let line = [a, b].map(DVec3::from_array);
                if let Some(line) = self.camera.line_on_screen(line, size, reach) {
                    painter.line_segment(line.map(&to_pos), egui::Stroke::new(1.5, color));
                }
            }
        }
    }

    pub(super) fn follow_checks(&mut self) {
        let answers: Vec<Answer> = (self.checks.worker.iter())
            .flat_map(|w| w.answers.try_iter())
            .collect();
        for a in answers {
            let c = &mut self.checks;
            c.waiting = c.waiting.saturating_sub(1);
            match a.result {
                Ok(change) if a.was_back => {
                    c.unsorted |= change != Change::default();
                }
                Ok(change) => {
                    c.unsorted = true;
                    c.steps.push(change);
                }
                Err(why) => {
                    // Still open, so back to it.
                    c.decided.retain(|id| !a.ids.contains(id));
                    c.go_to = a.ids.into_iter().next();
                    c.trouble = Some(why);
                    c.is_stale = true;
                }
            }
        }
        let sights: Vec<_> = (self.checks.watcher.iter())
            .flat_map(|w| w.answers.try_iter())
            .collect();
        self.checks.sights.extend(sights);
        self.turn();
        if self.checks.is_stale {
            self.list_checks();
        }
        // Once, after all decisions.
        let c = &self.checks;
        if !c.on && c.unsorted && c.waiting == 0 && self.task.is_none() {
            if let Some(work) = self.folder.clone() {
                self.checks.unsorted = false;
                self.start(Task::Sort { work });
            }
        }
    }

    /// Makes the list again and stays at the same place in it.
    fn list_checks(&mut self) {
        self.checks.is_stale = false;
        let place = self.checks.place();
        let scene = self.engine.scene();
        let Some(file) = scene.elements.clone() else {
            (self.checks.all, self.checks.list) = (vec![], vec![]);
            return;
        };
        let none = || {
            let mut empty = (*file).clone();
            empty.elements.clear();
            empty.into()
        };
        let unclear = scene.unclear.clone().unwrap_or_else(none);
        let mut all = checks(&file, &unclear);
        let c = &mut self.checks;
        for one in &mut all {
            one.ids.retain(|id| !c.decided.contains(id));
        }
        all.retain(|one| !one.ids.is_empty());
        sort(&mut all, &file, c.filter.order);
        c.all = all;
        let limit = self.layers.limit;
        let wanted = |one: &&Check| c.is_wanted(one, limit.as_ref());
        c.list = c.all.iter().filter(wanted).cloned().collect();
        if !c.on {
            return;
        }
        if let Some(id) = c.go_to.clone() {
            let mut every = c.all.iter();
            if let Some(found) = every.find(|o| o.ids.contains(&id)).cloned() {
                c.go_to = None;
                let trouble = c.trouble.take();
                self.take_up(Some(found));
                self.checks.trouble = trouble;
                self.aim();
                return;
            }
        }
        if self.checks.is_picked {
            self.select_checked();
        } else if self.checks.place().is_some() {
            // It can have changed, and its number has.
            self.select_checked();
        } else {
            let k = place.unwrap_or(0).min(self.checks.list.len().max(1) - 1);
            let next = self.checks.list.get(k).cloned();
            self.take_up(next);
            self.aim();
        }
    }

    fn decide(&mut self, ids: Vec<String>, what: Decision) {
        let Some(work) = self.folder.clone() else {
            return;
        };
        let ctx = self.ctx.clone();
        let c = &mut self.checks;
        let w = c.worker.get_or_insert_with(|| Worker::start(work, ctx));
        if w.jobs.send((ids.clone(), what)).is_err() {
            c.worker = None;
            c.trouble = Some("something went wrong inside the program".into());
            return;
        }
        c.waiting += 1;
        c.trouble = None;
        c.decided.extend(ids);
    }

    /// Decides about the current one and goes on with the next.
    fn decide_now(&mut self, what: Decision) {
        let Some(now) = self.checks.now.clone() else {
            return;
        };
        let next = self.checks.place().map(|k| {
            let list = &self.checks.list;
            list.get(k + 1).or(list.first()).cloned()
        });
        self.decide(now.ids.clone(), what);
        let gone = |c: &Check| c.ids.iter().all(|id| now.ids.contains(id));
        self.checks.list.retain(|c| !gone(c));
        self.checks.all.retain(|c| !gone(c));
        self.checks.is_picked = false;
        match next {
            Some(next) => {
                let next = next.filter(|c| !gone(c));
                self.take_up(next);
                self.aim();
            }
            // It was not on the list.
            None => self.step_to(0),
        }
    }

    fn confirm_now(&mut self) {
        let Some(now) = &self.checks.now else {
            return;
        };
        if now.is_unclear() && now.class == ItemType::Unclassified {
            return;
        }
        let kind = self.checks.kind.trim();
        let same = kind == now.kind.as_deref().unwrap_or_default();
        let class = now.class;
        if same && !now.is_unclear() {
            self.decide_now(Decision::Confirm);
        } else {
            self.make_now(class);
        }
    }

    fn make_now(&mut self, class: ItemType) {
        let Some(now) = &self.checks.now else {
            return;
        };
        let kind = self.checks.kind.trim().to_owned();
        // What sort it is rarely fits another type.
        let old = now.kind.as_deref() == Some(kind.as_str()) && class != now.class;
        self.decide_now(Decision::Make {
            class,
            kind: (!kind.is_empty() && !old).then_some(kind),
            whole_line: self.checks.whole_line,
        });
    }

    fn take_back(&mut self) {
        let Some(change) = self.checks.steps.pop() else {
            return;
        };
        let names: Vec<String> = change.names().map(Into::into).collect();
        self.checks.go_to = names.first().cloned();
        self.checks.is_picked = false;
        self.decide(vec![], Decision::TakeBack(change));
        self.checks.decided.retain(|id| !names.contains(id));
    }

    fn may_decide(&self) -> bool {
        self.task.is_none() && self.engine.scene().settled
    }

    /// N, B, Enter, Delete and Ctrl+Z, while the window is open.
    pub(super) fn check_keys(&mut self, ui: &egui::Ui) {
        if !self.checks.on || self.tape.on {
            return;
        }
        let pressed = |key: Key| ui.input(|i| i.modifiers.is_none() && i.key_pressed(key));
        if pressed(Key::N) {
            self.step_to(1);
        } else if pressed(Key::B) {
            self.step_to(-1);
        } else if self.may_decide() {
            if pressed(Key::Enter) {
                self.confirm_now();
            } else if pressed(Key::Delete) {
                self.decide_now(Decision::Remove);
            } else if ui.input(|i| i.modifiers.command && i.key_pressed(Key::Z)) {
                self.take_back();
            }
        }
    }

    pub(super) fn checks_window(&mut self, ui: &egui::Ui) {
        let mut open = true;
        let height = (self.picture_area.height() - 110.0).max(200.0);
        egui::Window::new("Check items")
            .id(egui::Id::unique("checks"))
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::LEFT_TOP, [12.0, 48.0])
            .show(ui.ctx(), |ui| {
                ui.set_width(WIDE);
                egui::ScrollArea::vertical()
                    .max_height(height)
                    .min_scrolled_height(height)
                    .show(ui, |ui| self.check_page(ui));
            });
        if !open {
            self.close_checks();
        }
    }

    fn check_page(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            let any = self.checks.left() > 0;
            for (name, by, key) in [("Back", -1, "B"), ("Next", 1, "N")] {
                let button = egui::Button::new(name);
                if ui
                    .add_enabled(any, button)
                    .on_hover_text(format!("On the {key} key. Decides nothing"))
                    .clicked()
                {
                    self.step_to(by);
                }
            }
            let left = self.checks.left();
            match self.checks.place() {
                Some(k) => ui.label(format!("{} of {left}", k + 1)),
                None if self.checks.now.is_some() => ui.weak("Not on the list"),
                None => ui.weak("Nothing on the list"),
            };
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let can = self.may_decide() && !self.checks.steps.is_empty();
                if ui
                    .add_enabled(can, egui::Button::new("Undo"))
                    .on_hover_text("Takes back your last decision (Ctrl+Z)")
                    .clicked()
                {
                    self.take_back();
                }
            });
        });
        ui.separator();
        match self.checks.now.clone() {
            Some(c) => self.check_one(ui, &c),
            None => {
                ui.label(if self.checks.all.is_empty() {
                    "Everything is checked"
                } else if self.checks.filter.asked_only {
                    "All questions are answered. The list below has more to check"
                } else {
                    "Nothing is left in this list. Choose below what else to go through"
                });
            }
        }
        if let Some(why) = &self.checks.trouble {
            ui.colored_label(ui.visuals().warn_fg_color, why);
        }
        ui.separator();
        self.check_filters(ui);
    }

    fn check_one(&mut self, ui: &mut egui::Ui, c: &Check) {
        let scene = self.engine.scene();
        let level = scene.levels.iter().find(|l| l.id == c.level);
        let level = level.map_or(c.level.as_str(), |l| l.name.as_str());
        let elements = self.checked();
        // Nothing about a guess is worth a table.
        let measured = elements.first().filter(|_| !c.is_unmeasured());
        let rows = measured.map_or(vec![], |e| {
            describe(e, level, self.settings.units, scene.origin)
        });
        let is_line = c.ids.len() > 1 || elements.iter().any(|e| !e.connects.is_empty());
        let seen = (elements.first()).and_then(|e| e.fit?.arc_deg);
        let is_known = c.class != ItemType::Unclassified;
        let name = match (&c.kind, is_known) {
            (_, false) => "Unknown".to_owned(),
            (Some(k), _) => format!("{} ({k})", single(c.class)),
            (None, _) => single(c.class).to_owned(),
        };
        let more = match c.ids.len() {
            1 => String::new(),
            n => format!(", {n} pieces"),
        };
        ui.horizontal_wrapped(|ui| {
            let color = checked_color(c);
            let (rect, _) = ui.allocate_exact_size(egui::vec2(12.0, 12.0), egui::Sense::hover());
            ui.painter()
                .rect_stroke(rect, 2.0, (2.0, color), egui::StrokeKind::Inside);
            ui.label(RichText::new(&name).strong().size(16.0));
            ui.weak(format!("{level}{more}"));
        });
        let fact = |name: &str| rows.iter().find(|r| r.0 == name).map(|r| r.1.as_str());
        for name in ["Size", "Length", "Thickness", "Height", "Area"] {
            if let Some(text) = fact(name) {
                ui.label(format!("{name}: {text}"));
            }
        }
        ui.add_space(4.0);
        if let Some(q) = &c.question {
            let who = c.by.as_deref().unwrap_or("The review");
            ui.label(RichText::new(format!("{who} asks")).color(asked_text(ui)));
            ui.label(RichText::new(q).strong());
        }
        let who = c.by.as_deref().filter(|by| *by != PERSON);
        for text in c.doubts.iter().filter_map(|d| doubt(d, who, &name, seen)) {
            ui.label(text);
        }
        if let Some(why) = c.why.as_ref().filter(|w| *w != CONFIRMED) {
            ui.label(format!("Reason: {why}"));
        }
        if c.doubts.is_empty() {
            ui.weak("Nothing speaks against this one");
        }
        ui.add_space(6.0);

        let free = self.may_decide();
        if !free {
            ui.weak("You can decide as soon as the current work is done");
        }
        ui.add_enabled_ui(free, |ui| {
            if is_known {
                let right = RichText::new(format!("Confirm: {}", single(c.class))).strong();
                if ui
                    .button(right)
                    .on_hover_text("It is right as it is (Enter)")
                    .clicked()
                {
                    self.confirm_now();
                }
            }
            // What does not belong in the model is taken out instead.
            let mut offers = c.options.clone();
            offers.retain(is_type);
            if offers.is_empty() {
                offers.extend(often_taken_for(c.class));
            }
            let mut new = None;
            ui.horizontal_wrapped(|ui| {
                ui.label(if is_known { "Change to" } else { "It is" });
                for t in offers {
                    if ui.button(single(t)).clicked() {
                        new = Some(t);
                    }
                }
                egui::ComboBox::from_id_salt("other type")
                    .selected_text("Other type")
                    .height(320.0)
                    .show_ui(ui, |ui| {
                        for t in by_name() {
                            let fits = t != c.class && is_type(&t);
                            if fits && ui.selectable_label(false, single(t)).clicked() {
                                new = Some(t);
                            }
                        }
                    });
            });
            ui.horizontal(|ui| {
                let name = ui.label("Kind").id;
                let field = egui::TextEdit::singleline(&mut self.checks.kind);
                ui.add(
                    field
                        .hint_text("such as sprinkler main")
                        .desired_width(220.0),
                )
                .labelled_by(name);
            });
            if is_line {
                ui.checkbox(&mut self.checks.whole_line, "Change the whole line")
                    .on_hover_text(
                        "Also everything of the same type that is joined to it by elbows and tees",
                    );
            }
            if let Some(t) = new {
                self.make_now(t);
            }
            if ui
                .button("Take it out")
                .on_hover_text(
                    "It is not there, or no part of the building. The search will not bring it \
                     back (Delete)",
                )
                .clicked()
            {
                self.decide_now(Decision::Remove);
            }
        });
        if rows.is_empty() {
            return;
        }
        egui::CollapsingHeader::new("More about it").show(ui, |ui| {
            egui::Grid::new("check facts")
                .num_columns(2)
                .show(ui, |ui| {
                    for (name, value) in rows {
                        ui.weak(name);
                        ui.add(egui::Label::new(value).wrap());
                        ui.end_row();
                    }
                });
        });
    }

    fn check_filters(&mut self, ui: &mut egui::Ui) {
        let units = self.settings.units;
        ui.horizontal(|ui| {
            ui.checkbox(&mut self.checks.cut, "Hide the rest")
                .on_hover_text("Shows only the surroundings, so that nothing is in front of it");
            let field = egui::DragValue::new(&mut self.checks.around)
                .range(0.1..=10.0)
                .speed(0.02)
                .custom_formatter(move |v, _| units.length(v))
                .custom_parser(move |t| units.parse(t));
            ui.add_enabled(self.checks.cut, field)
                .on_hover_text("How much is shown around it. Drag, or click to type");
            if ui
                .button("Zoom to it")
                .on_hover_text("Shows it as at the start")
                .clicked()
            {
                self.aim();
            }
        });
        ui.checkbox(&mut self.checks.model, "Show the model")
            .on_hover_text("Otherwise only the points, and an outline of what is asked about");
        let before = self.checks.filter.clone();
        let (asked, doubtful) = (self.checks.questions(), self.checks.doubtful());
        let open = self.checks.all.len() - asked - doubtful;
        egui::CollapsingHeader::new("The list")
            .default_open(true)
            .show(ui, |ui| {
                let levels: Vec<(String, String)> = (self.engine.scene().levels.iter())
                    .map(|l| (l.id.clone(), l.name.clone()))
                    .collect();
                let limited = self.layers.limit.is_some();
                let f = &mut self.checks.filter;
                ui.horizontal_wrapped(|ui| {
                    ui.radio_value(&mut f.asked_only, true, format!("Questions ({asked})"))
                        .on_hover_text("What the AI review could not settle");
                    let all = asked + doubtful;
                    ui.radio_value(&mut f.asked_only, false, format!("All doubtful ({all})"))
                        .on_hover_text("Also what the search was not sure of");
                });
                let text = format!("Also what could not be told ({open})");
                ui.add_enabled(!f.asked_only, egui::Checkbox::new(&mut f.unclear, text))
                    .on_hover_text(
                        "Long things that the search found without knowing what they are",
                    );
                egui::Grid::new("check filters")
                    .num_columns(2)
                    .show(ui, |ui| {
                        let name = ui.label("Level").id;
                        let shown = f.level.as_ref();
                        let shown = shown.and_then(|id| levels.iter().find(|l| l.0 == *id));
                        egui::ComboBox::from_id_salt("check level")
                            .selected_text(shown.map_or("All", |l| l.1.as_str()))
                            .show_ui(ui, |ui| {
                                ui.selectable_value(&mut f.level, None, "All");
                                for (id, name) in &levels {
                                    ui.selectable_value(&mut f.level, Some(id.clone()), name);
                                }
                            })
                            .response
                            .labelled_by(name);
                        ui.end_row();
                        let name = ui.label("Type").id;
                        egui::ComboBox::from_id_salt("check type")
                            .selected_text(f.class.map_or("All", single))
                            .height(320.0)
                            .show_ui(ui, |ui| {
                                ui.selectable_value(&mut f.class, None, "All");
                                let here: HashSet<ItemType> =
                                    self.checks.all.iter().map(|c| c.class).collect();
                                for t in by_name().into_iter().filter(|t| here.contains(t)) {
                                    ui.selectable_value(&mut f.class, Some(t), single(t));
                                }
                            })
                            .response
                            .labelled_by(name);
                        ui.end_row();
                        let name = ui.label("Order").id;
                        let orders = [
                            (Order::Near, "Next to each other"),
                            (Order::Largest, "Longest first"),
                            (Order::LeastSure, "Least sure first"),
                        ];
                        let shown = orders.iter().find(|o| o.0 == f.order);
                        egui::ComboBox::from_id_salt("check order")
                            .selected_text(shown.map_or("", |o| o.1))
                            .show_ui(ui, |ui| {
                                for (order, name) in orders {
                                    ui.selectable_value(&mut f.order, order, name);
                                }
                            })
                            .response
                            .labelled_by(name);
                        ui.end_row();
                    });
                ui.add_enabled(
                    limited,
                    egui::Checkbox::new(&mut f.in_box, "Only in the limit box"),
                );
            });
        if self.checks.filter != before {
            self.checks.is_stale = true;
            self.checks.all_of_them = false;
            self.checks.is_picked = false;
        }
        self.confirm_all(ui);
    }

    /// For a list that was looked through as a whole, such as all hangers of a
    /// level.
    fn confirm_all(&mut self, ui: &mut egui::Ui) {
        let sure = |c: &&Check| !c.is_unclear() && !c.is_asked();
        let ids: Vec<String> = (self.checks.list.iter().filter(sure))
            .flat_map(|c| c.ids.clone())
            .collect();
        if ids.len() < 2 || !self.may_decide() {
            return;
        }
        if !self.checks.all_of_them {
            let text = format!("Confirm all {} in this list...", ids.len());
            if ui
                .button(text)
                .on_hover_text("Questions stay open. Choose a level or a type first")
                .clicked()
            {
                self.checks.all_of_them = true;
            }
            return;
        }
        ui.label(format!("Are all {} right as they are?", ids.len()));
        ui.horizontal(|ui| {
            if ui.button("Yes, confirm all").clicked() {
                self.checks.all_of_them = false;
                self.decide(ids, Decision::Confirm);
                self.checks.is_stale = true;
            }
            if ui.button("No").clicked() {
                self.checks.all_of_them = false;
            }
        });
    }
}

/// Whether something can be made this.
fn is_type(t: &ItemType) -> bool {
    !matches!(t, ItemType::Unclassified | ItemType::Junk)
}

fn checked_color(c: &Check) -> Color32 {
    if c.is_asked() {
        ASKED
    } else if c.is_unclear() {
        UNCLEAR
    } else {
        DOUBTFUL
    }
}

/// Readable on the window in both themes.
fn asked_text(ui: &egui::Ui) -> Color32 {
    if ui.visuals().dark_mode {
        ASKED
    } else {
        Color32::from_rgb(165, 80, 0)
    }
}

/// Why something is on the list. `who` looked at it before, and `seen` is how
/// much of its round was seen.
fn doubt(d: &Doubt, who: Option<&str>, name: &str, seen: Option<f64>) -> Option<String> {
    let name = name.to_lowercase();
    let percent = |v: f64| format!("{:.0} %", v * 100.0);
    Some(match d {
        // Its words are shown.
        Doubt::Asked => return None,
        Doubt::Type(s) => match who {
            Some(who) => format!("{who} takes it for: {name}, {} sure", percent(*s)),
            None => format!("Only {} sure that this is: {name}", percent(*s)),
        },
        Doubt::Shape(s) => match seen {
            Some(arc) => format!(
                "Its shape is only {} sure: {arc:.0} of 360 degrees were seen",
                percent(*s)
            ),
            None => format!("Its shape is only {} sure: few points show it", percent(*s)),
        },
        Doubt::Hidden => "No points show this fitting. It is inferred from what it joins".into(),
        Doubt::Unclear => "The search found this but could not tell what it is".into(),
        Doubt::Unmeasured => format!(
            "Too few points show this to measure it, so the outline is a guess of {}. If you give \
             it a type, it gets this size and is marked as inferred",
            who.unwrap_or("the review")
        ),
    })
}
