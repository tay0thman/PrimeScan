//! What an AI program can do here: look, measure, and change elements.

use s2p_core::beams::fit_beams;
use s2p_core::building::fit_building;
use s2p_core::detail::can_have_detail;
use s2p_core::ducts::fit_ducts;
use s2p_core::edit::{
    can_undo, keep_earlier, load_both, sort_changed, undo_review, Editor, NewRun,
};
use s2p_core::elements::{Basis, DetailBody, Element, Section, Shape};
use s2p_core::fitout::fit_fitout;
use s2p_core::hung::fit_hung;
use s2p_core::ingest::IngestOptions;
use s2p_core::items::{listed, tally, ItemType};
use s2p_core::look::{along, extent, open_to_look, picture, Colors, From, Mark, View};
use s2p_core::parts::{Form, Part, Wanted};
use s2p_core::pipes::fit_pipes;
use s2p_core::progress::{count, Progress};
use s2p_core::region::Region;
use s2p_core::Error;
use serde_json::{json, Value};
use std::fs::OpenOptions;
use std::io::Write;
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// The work folder, and what may be done in it.
pub struct Toolbox {
    pub(crate) work: PathBuf,
    /// Who uses it, such as `Claude`. Kept with every change.
    by: String,
    /// Changes are only allowed in here.
    pub(crate) area: Option<Region>,
    /// Calls that are left, if they are limited.
    calls_left: Option<usize>,
    /// What is done is written here, a line for each call.
    log: Option<PathBuf>,
    /// Search on the graphics card.
    card: bool,
}

/// What a tool answers.
pub struct Reply {
    pub text: String,
    /// PNG files.
    pub pngs: Vec<Vec<u8>>,
}

impl Reply {
    pub fn text(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            pngs: vec![],
        }
    }
}

pub(crate) type Answer = Result<Reply, String>;

/// Kept as the reason where a program gave none.
pub const CONFIRMED: &str = "confirmed";
/// Marks in one picture; more would hide it.
const MOST_MARKS: usize = 60;
/// Tools that `apply` can use.
const CHANGES: [&str; 10] = [
    "set_type",
    "confirm",
    "ask",
    "ask_at",
    "remove",
    "add_run",
    "add_object",
    "add_detail",
    "split",
    "join",
];
const MOST_LINES: usize = 150;
/// Outlines of what the search could not tell.
pub(crate) const UNCLEAR: [u8; 3] = [255, 0, 200];

impl Toolbox {
    /// Told to every program that connects.
    pub const GUIDE: &'static str = "\
PrimeScan turns laser scans of buildings into geometry. These tools let you look at the scan and \
correct what the search found. All coordinates and sizes are meters; z is up, x and y are the plan. \
Start with overview, then look at one area at a time with picture and list_elements. You decide what \
things are and where one ends and the next begins; exact positions and sizes are always measured by \
the tools from the scan points, so never invent them. Change only what you can see. Leave something \
as it is if a picture does not settle it, and ask the person about it with ask.";

    pub fn new(work: PathBuf, by: impl Into<String>) -> Self {
        Self {
            work,
            by: by.into(),
            area: None,
            calls_left: None,
            log: None,
            card: true,
        }
    }

    pub fn only_in(mut self, area: Option<Region>) -> Self {
        self.area = area;
        self
    }

    pub fn at_most(mut self, calls: Option<usize>) -> Self {
        self.calls_left = calls;
        self
    }

    pub fn log_to(mut self, file: Option<PathBuf>) -> Self {
        self.log = file;
        self
    }

    pub fn on_card(mut self, on: bool) -> Self {
        self.card = on;
        self
    }

    pub(crate) fn note(&self, text: &str) {
        let Some(path) = &self.log else {
            return;
        };
        // A missing log is no reason to fail.
        if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
            let line: String = text
                .chars()
                .map(|c| if c.is_control() { ' ' } else { c })
                .collect();
            let _ = file.write_all(format!("{line}\n").as_bytes());
        }
    }

    /// Names, descriptions and parameters of all tools.
    pub fn list(&self) -> Vec<Value> {
        let place = |what: &str| {
            json!({
                "type": "array", "items": {"type": "number"}, "minItems": 3, "maxItems": 3,
                "description": format!("[x, y, z] in meters: {what}")
            })
        };
        let of = |what: &str, kind: &str| json!({"type": kind, "description": what});
        let ids = of("names of elements, such as pipe-000012", "array");
        let mut ids = ids;
        ids["items"] = json!({"type": "string"});
        let types: Vec<&str> = ItemType::ALL
            .into_iter()
            .skip(1)
            .map(ItemType::id)
            .collect();
        let kind_of = json!({"type": "string", "enum": types, "description": "what it is"});
        let low = place("lowest corner of the box");
        let high = place("highest corner of the box");
        let turn = of("turns the box about its upright middle axis, in degrees counterclockwise; for things that are not square to x and y", "number");
        let sort = of("short free text for what sort it is, such as sprinkler main, exit sign or electrical panel", "string");
        let sure = of(
            "how sure you are, 0 to 1; below 0.7 a person has to check it, so give ask and or as well",
            "number",
        );
        let why = of("what you saw that tells it, in a few words", "string");
        let ask = of("a question for the architect or engineer who checks the model, if you are not sure: one plain sentence that they can answer by looking at it, such as: Is this a drain pipe, or a conduit that was painted?", "string");
        let or = json!({"type": "array", "items": {"type": "string", "enum": types}, "description": "with ask: what else it may be, the likeliest first"});
        let tool = |name: &str, about: &str, given: Value, needed: &[&str], reads: bool| {
            json!({
                "name": name,
                "description": about,
                "inputSchema": {"type": "object", "properties": given, "required": needed, "additionalProperties": false},
                "annotations": {"readOnlyHint": reads, "destructiveHint": false, "openWorldHint": false},
            })
        };
        vec![
            tool("overview", "Levels of the building with their heights, the size of the plan, and what was found so far on each level.", json!({}), &[], true),
            tool("brief", "The best start for one area: three pictures (what is overhead from below, the same with outlines, names and what was missed standing out, and what stands on the floor from above), all elements in it, and the open questions. Call it again after your changes to check them.", json!({
                "low": low, "high": high, "turn": turn,
            }), &[], true),
            tool("apply", "Several changes in one call, which is much faster than one by one. Each has do and the parameters of that tool, for example {\"do\": \"remove\", \"names\": [\"conduit-000003\"], \"reason\": \"rail of the cable tray\"}. They are done in this order; one that does not work does not stop the others.", json!({
                "changes": {"type": "array", "minItems": 1, "items": {
                    "type": "object",
                    "properties": {"do": {"type": "string", "enum": CHANGES}},
                    "required": ["do"],
                }},
            }), &["changes"], false),
            tool("confirm", "Says that elements marked TO CHECK are right as they are, after you saw it in a picture.", json!({
                "names": ids, "sure": sure, "ask": ask, "or": or, "reason": why,
            }), &["names", "sure"], false),
            tool("ask", "Leaves a question with elements or unclear things for a person to decide, when you have looked closely and still cannot tell. The person is taken to each of them, sees your question and reason, and confirms or corrects it. First make it what you think it is, then ask. Ask once for things that belong together.", json!({
                "names": ids, "ask": ask, "or": or, "reason": why,
            }), &["names", "ask", "reason"], false),
            tool("ask_at", "Leaves a question about something that you can see in a picture but that add_run and add_object cannot measure, since too few points show it. The person is taken to the box, sees it outlined, and says what it is. Try to add it first.", json!({
                "low": low, "high": high, "turn": turn, "ask": ask, "or": or, "reason": why,
            }), &["low", "high", "ask", "or", "reason"], false),
            tool("list_elements", "Elements in a box: name, type, level, shape and size, ends, how sure they are, and what they are joined to.", json!({
                "low": low, "high": high, "turn": turn,
                "types": {"type": "array", "items": {"type": "string", "enum": types}, "description": "only these types; all by default"},
                "only_to_check": of("only those the search was not sure of", "boolean"),
                "unclear": of("instead of elements, the long things that the search could not tell", "boolean"),
            }), &["low", "high"], true),
            tool("picture", "Draws the scan points in a box from one side, without perspective, with a grid that has the coordinates in meters. A thin box is a section. Use it as often as you need: a wide view first, then closer ones, from another side, or in other colors.", json!({
                "low": low, "high": high, "turn": turn,
                "from": {"type": "string", "enum": ["above", "below", "north", "south", "east", "west"], "description": "where you stand. y points north. From below, x and y are drawn as from above, as on a ceiling plan"},
                "colors": {"type": "string", "enum": ["scan", "depth", "items", "left"], "description": "scan: as photographed; depth: red is near to you, blue is far; items: by type of the element they are on, gray if none; left: pale where they are on an element, so that what was missed stands out"},
                "marks": of("draw the outlines of the elements with a number for each; the answer lists their names", "boolean"),
                "unclear": of("mark the unclear things instead of the elements", "boolean"),
                "types": {"type": "array", "items": {"type": "string", "enum": types}, "description": "mark only these types"},
                "pixels": of("size of the longer side, 200 to 1600; 1000 by default", "integer"),
            }), &["low", "high", "from"], true),
            tool("measure_box", "Where the points in a box begin and end in each direction, and at which coordinates there are flat faces.", json!({
                "low": low, "high": high, "turn": turn,
                "only_left": of("ignore points that are on an element already", "boolean"),
            }), &["low", "high"], true),
            tool("measure_run", "Measures one long thing along a line that you know roughly: exact ends, round or rectangular section and its size.", json!({
                "start": place("one end"), "end": place("other end"),
                "width": of("room across it in which nothing else is, in meters", "number"),
                "height": of("the same upward (for upright ones: along y); like width by default", "number"),
                "shape": {"type": "string", "enum": ["round", "box", "snug_box"], "description": "leave out to have it told from the points. box: ends at the faces where most points are; snug_box: ends where the points end, for things of which one face has far more points than the others, such as lights seen from below"},
            }), &["start", "end", "width"], true),
            tool("set_type", "Corrects what elements are, or turns unclear things into elements. Answers with their new names.", json!({
                "names": ids, "type": kind_of, "kind": sort, "sure": sure, "ask": ask, "or": or,
                "whole_line": of("also everything of the same type that is joined to it by elbows, tees and reducers", "boolean"),
                "reason": why,
            }), &["names", "type", "sure", "reason"], false),
            tool("remove", "Takes out elements that are not there, that are part of something else, or that are no part of the building, such as people and vehicles. Also drops unclear things that do not matter.", json!({"names": ids, "reason": why}), &["names", "reason"], false),
            tool("add_run", "Adds something long that was missed, such as a pipe, a duct, conduit, a tray, a channel, a beam or a light. It is measured along the line that you give.", json!({
                "start": place("one end"), "end": place("other end"),
                "width": of("room across it in which nothing else is, in meters", "number"),
                "height": of("the same upward (for upright ones: along y); like width by default", "number"),
                "shape": {"type": "string", "enum": ["round", "box", "snug_box"], "description": "leave out to have it told from the points. box: ends at the faces where most points are; snug_box: ends where the points end, for things of which one face has far more points than the others, such as lights seen from below"},
                "type": kind_of, "kind": sort, "sure": sure, "ask": ask, "or": or, "reason": why,
            }), &["start", "end", "width", "type", "sure", "reason"], false),
            tool("add_object", "Adds something compact that was missed, such as equipment, a panel, a diffuser, a sprinkler head or furniture. The box is drawn in to the points in it that are on no element.", json!({
                "low": low, "high": high, "turn": turn, "type": kind_of, "kind": sort, "sure": sure, "ask": ask, "or": or, "reason": why,
            }), &["low", "high", "type", "sure", "reason"], false),
            tool("add_detail", "Adds the real form of something for the detailed model; the plain element stays as it is. With part valve or flange: on a pipe, at a place near its middle that you read from a picture. Flanges, body, stem and handwheel or lever of a valve are measured together in one call, so do not add its flanges on their own. With part bodies: the solids that a piece of equipment is made of, all in one call, each in a box a little larger than it and without the others in it. Refused if the points do not show it.", json!({
                "name": of("name of the pipe or of the equipment", "string"),
                "part": {"type": "string", "enum": ["valve", "flange", "bodies"]},
                "at": place("with valve or flange: its middle, on the pipe"),
                "kind": of("with valve: which sort, such as gate valve, ball valve or butterfly valve, only if you can see it", "string"),
                "bodies": {"type": "array", "minItems": 1, "description": "with bodies: 2 to 12 main solids, large ones first", "items": {
                    "type": "object",
                    "properties": {
                        "role": of("what it is, such as housing, motor, casing, base, tank or duct collar", "string"),
                        "shape": {"type": "string", "enum": ["box", "cylinder", "cone"], "description": "cylinder: upright or lying along or across its box; cone: upright"},
                        "low": low, "high": high, "turn": turn,
                    },
                    "required": ["role", "shape", "low", "high"], "additionalProperties": false,
                }},
                "reason": why,
            }), &["name", "part", "reason"], false),
            tool("split", "Cuts a straight element in two at a place along it, for example where two different things were taken for one. Both parts are measured again.", json!({
                "name": of("name of the element", "string"), "at": place("where to cut"), "reason": why,
            }), &["name", "at", "reason"], false),
            tool("join", "Joins two straight elements with the same section: into one if they are in line, or with an elbow if they meet at an angle.", json!({
                "first": of("name of an element", "string"), "second": of("name of the other one", "string"), "reason": why,
            }), &["first", "second", "reason"], false),
            tool("search", "Runs the search of this tool again in a box, for example after a correction. Replaces what it found there before, but not what you decided. Takes from seconds up to some minutes for a whole floor.", json!({
                "low": low, "high": high, "turn": turn,
                "what": {"type": "string", "enum": ["ducts", "pipes", "building", "beams", "under_ceiling", "on_floor"], "description": "ducts: rectangular ones; pipes: everything round over 2 inches; building: walls, doors, windows, columns, slabs; beams: beams under slabs and ceilings; under_ceiling: lights, hangers, unistrut, trays, small pipes and conduit; on_floor: stairs, railings, equipment, vehicles, tables, parking spaces, and sprinklers"},
            }), &["low", "high", "what"], false),
            tool("sort_points", "Sorts the scan points by the elements as they are now, so that exported point clouds match. Call it once at the very end, if you were started by a person and not for one area.", json!({}), &[], false),
            tool("undo_review", "Takes back all changes since the last search. Only if the person asks for it.", json!({}), &[], false),
        ]
    }

    /// Runs a tool. An error is text for the program that called it.
    pub fn call(&mut self, name: &str, with: &Value) -> Answer {
        if let Some(left) = &mut self.calls_left {
            if *left == 0 {
                return Err("The limit of calls for this area is reached. Stop here and sum up what you did.".into());
            }
            *left -= 1;
        }
        let mut answer = match name {
            "apply" => self.apply(with),
            _ => self.run(name, with),
        };
        if let Err(text) = &answer {
            self.note(&format!("{name} did not work: {text}"));
        }
        if let (Some(left @ 0..=5), Ok(reply)) = (self.calls_left, &mut answer) {
            reply.text += &format!("\n({left} calls left for this area)");
        }
        answer
    }

    /// Several changes in one go. One that does not work does not stop the
    /// others.
    fn apply(&self, with: &Value) -> Answer {
        let list = with.get("changes").and_then(Value::as_array);
        let list = list
            .filter(|l| !l.is_empty())
            .ok_or("changes has to be a list")?;
        let mut text = String::new();
        for (n, change) in list.iter().enumerate() {
            let name = change.get("do").and_then(Value::as_str).unwrap_or_default();
            let done = if CHANGES.contains(&name) {
                self.run(name, change)
            } else {
                Err(format!("do has to be one of {}", CHANGES.join(", ")))
            };
            text += &match done {
                Ok(reply) => format!("{}. {}\n", n + 1, reply.text),
                Err(e) => {
                    self.note(&format!("{name} did not work: {e}"));
                    format!("{}. NOT DONE: {e}\n", n + 1)
                }
            };
        }
        Ok(Reply::text(text))
    }

    fn run(&self, name: &str, with: &Value) -> Answer {
        let with = Given(with);
        match name {
            "overview" => self.overview(),
            "brief" => self.brief(with),
            "confirm" => self.confirm(with),
            "ask" => self.ask(with),
            "ask_at" => self.ask_at(with),
            "list_elements" => self.list_elements(with),
            "picture" => self.picture(with),
            "measure_box" => self.measure_box(with),
            "measure_run" => self.measure_run(with),
            "set_type" => self.set_type(with),
            "remove" => self.remove(with),
            "add_run" => self.add_run(with),
            "add_object" => self.add_object(with),
            "add_detail" => self.add_detail(with),
            "split" => self.split(with),
            "join" => self.join(with),
            "search" => self.search(with),
            "sort_points" => self.sort_points(),
            "undo_review" => self.undo(),
            _ => Err(format!("there is no tool {name}")),
        }
    }

    fn options(&self) -> IngestOptions {
        IngestOptions {
            gpu: self.card,
            ..IngestOptions::default()
        }
    }

    /// Another program may be using the folder for a moment.
    pub(crate) fn patient<T>(
        &self,
        mut run: impl FnMut() -> Result<T, Error>,
    ) -> Result<T, String> {
        const LONGEST: Duration = Duration::from_secs(120);
        let started = Instant::now();
        loop {
            match run() {
                Err(Error::WorkFolder(text)) if text.starts_with("another s2p run") => {
                    if started.elapsed() > LONGEST {
                        return Err(text);
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
                done => return done.map_err(|e| e.to_string()),
            }
        }
    }

    fn overview(&self) -> Answer {
        let text = self.patient(|| {
            let (work, manifest) = open_to_look(&self.work)?;
            let [file, unclear] = load_both(&work, &manifest)?;
            let mut lo = [f64::INFINITY; 3];
            let mut hi = [f64::NEG_INFINITY; 3];
            for t in &manifest.tiles {
                let c = t.key.corner();
                for i in 0..3 {
                    lo[i] = lo[i].min(c[i]);
                    hi[i] = hi[i].max(c[i] + s2p_core::tile::TILE_SIZE_M);
                }
            }
            let mut text = format!(
                "The scan has {} points between {} and {}.\n",
                count(manifest.totals().kept),
                at(lo),
                at(hi)
            );
            for l in &file.levels {
                let mine = file.elements.iter().filter(|e| e.level == l.id);
                let check = mine.clone().filter(|e| e.needs_check()).count();
                let open = unclear.elements.iter().filter(|e| e.level == l.id).count();
                text += &format!(
                    "{} ({}): floor at z {:.2}{}. {}. {} to check, {} unclear long things.\n",
                    l.id,
                    l.name,
                    l.z_floor,
                    l.z_ceiling
                        .map_or(String::new(), |z| format!(", ceiling at z {z:.2}")),
                    listed(&tally(mine.map(|e| e.class))),
                    count(check as u64),
                    count(open as u64),
                );
            }
            Ok(text)
        })?;
        self.note("Read the overview");
        let area = self.area.map_or(String::new(), |r| {
            let (lo, hi) = r.bounds();
            format!("Your area is from {} to {}. You can look beyond it, but only change what is in it.\n", at(lo), at(hi))
        });
        Ok(Reply::text(text + &area))
    }

    fn list_elements(&self, with: Given) -> Answer {
        let region = with.region()?;
        let types = with.types()?;
        let [check, unclear] = ["only_to_check", "unclear"].map(|k| with.yes(k));
        let list = self.patient(|| {
            let (work, manifest) = open_to_look(&self.work)?;
            let [file, open] = load_both(&work, &manifest)?;
            Ok(if unclear {
                open.elements
            } else {
                file.elements
            })
        })?;
        let mut found: Vec<&Element> = (list.iter())
            .filter(|e| reaches(&region, e))
            .filter(|e| types.is_empty() || types.contains(&e.class))
            .filter(|e| !check || e.needs_check())
            .collect();
        let all = found.len();
        // The large ones matter most.
        found.sort_by(|a, b| b.shape.length().total_cmp(&a.shape.length()));
        found.truncate(MOST_LINES);
        found.sort_by_key(|e| e.class);
        let mut text = format!(
            "{} {} in this box",
            count(all as u64),
            if unclear {
                "unclear things"
            } else {
                "elements"
            }
        );
        if all > found.len() {
            text += &format!(
                "; these are the {} longest, use a smaller box for the others",
                found.len()
            );
        }
        text += "\n";
        for e in found {
            text += &describe(e);
            text += "\n";
        }
        self.note(&format!(
            "Listed the {} {}",
            if unclear {
                "unclear things"
            } else {
                "elements"
            },
            place(&region)
        ));
        Ok(Reply::text(text))
    }

    fn picture(&self, with: Given) -> Answer {
        let region = with.region()?;
        let from = match with.word("from")? {
            "above" => From::Above,
            "below" => From::Below,
            "north" => From::North,
            "south" => From::South,
            "east" => From::East,
            "west" => From::West,
            other => return Err(format!("from cannot be {other}")),
        };
        let colors = match with.word("colors").unwrap_or("scan") {
            "scan" => Colors::Scan,
            "depth" => Colors::Depth,
            "items" => Colors::Items,
            "left" => Colors::Left,
            other => return Err(format!("colors cannot be {other}")),
        };
        let view = View {
            region,
            from,
            colors,
            pixels: with.number("pixels").unwrap_or(1000.0).clamp(200.0, 1600.0) as usize,
        };
        let types = with.types()?;
        let (marks, unclear) = (with.yes("marks"), with.yes("unclear"));
        let (p, legend) = self.patient(|| {
            let (work, manifest) = open_to_look(&self.work)?;
            let [file, open] = load_both(&work, &manifest)?;
            let list = if unclear {
                &open.elements
            } else {
                &file.elements
            };
            let mut found: Vec<&Element> = (list.iter())
                .filter(|_| marks || unclear || !types.is_empty())
                .filter(|e| reaches(&region, e))
                .filter(|e| match types.is_empty() {
                    // Their outlines go around everything else.
                    true => !matches!(e.class, ItemType::Floor | ItemType::Ceiling),
                    false => types.contains(&e.class),
                })
                .collect();
            let all = found.len();
            found.sort_by(|a, b| b.shape.length().total_cmp(&a.shape.length()));
            found.truncate(MOST_MARKS);
            let marks: Vec<Mark> = (found.iter().enumerate())
                .map(|(n, e)| Mark {
                    shape: &e.shape,
                    parts: &e.parts,
                    color: if unclear { UNCLEAR } else { e.class.color() },
                    label: (n + 1).to_string(),
                })
                .collect();
            let mut legend = String::new();
            if all > found.len() {
                legend += &format!("Only the {MOST_MARKS} longest of {all} are marked.\n");
            }
            for (n, e) in found.iter().enumerate() {
                legend += &format!("{} = {}\n", n + 1, describe(e));
            }
            Ok((
                picture(&work, &manifest, &view, &file.elements, &marks)?,
                legend,
            ))
        })?;
        let [right, up] = match from {
            From::Above | From::Below => ["x to the right", "y up"],
            From::South => ["x to the right", "z up"],
            From::North => ["x to the left", "z up"],
            From::East => ["y to the right", "z up"],
            From::West => ["y to the left", "z up"],
        };
        let turned = if region.turn == 0.0 {
            ""
        } else {
            " (both along the turned box, from its middle; z is not turned)"
        };
        let text = format!(
            "Seen from {}: {right}, {up}{turned}. Lines every {} m, {:.1} mm per pixel, {} points.\n{legend}",
            with.word("from")?, p.grid, p.scale * 1000.0, count(p.points),
        );
        self.note(&format!(
            "Looked from {} {}",
            with.word("from")?,
            place(&region)
        ));
        let png = encode(p.width, p.height, &p.rgb).ok_or("the picture could not be made")?;
        Ok(Reply {
            text,
            pngs: vec![png],
        })
    }

    fn measure_box(&self, with: Given) -> Answer {
        let region = with.region()?;
        let left = with.yes("only_left");
        let x = self.patient(|| {
            let (work, manifest) = open_to_look(&self.work)?;
            let known = if left {
                let [file, _] = load_both(&work, &manifest)?;
                file.elements
            } else {
                vec![]
            };
            extent(&work, &manifest, &region, &known)
        })?;
        self.note(&format!("Measured a box {}", place(&region)));
        if x.points == 0 {
            return Ok(Reply::text("There are no points in this box."));
        }
        let mut text = format!("{} points, typical color {:?}.\n", count(x.points), x.color);
        for (i, name) in ["x", "y", "z"].into_iter().enumerate() {
            let shift = if region.turn == 0.0 || i == 2 {
                region.center[i]
            } else {
                0.0
            };
            let name = if shift == 0.0 && region.turn != 0.0 {
                format!("{name} along the turned box, from its middle")
            } else {
                name.to_owned()
            };
            let faces: Vec<String> = (x.faces[i].iter())
                .map(|(v, share)| format!("{:.3} ({:.0} %)", v + shift, share * 100.0))
                .collect();
            text += &format!(
                "{name}: from {:.3} to {:.3}, size {:.3}. Flat faces at {}.\n",
                x.from[i] + shift,
                x.to[i] + shift,
                x.to[i] - x.from[i],
                if faces.is_empty() {
                    "no place".into()
                } else {
                    faces.join(", ")
                },
            );
        }
        Ok(Reply::text(text))
    }

    fn measure_run(&self, with: Given) -> Answer {
        let (line, wide) = with.run()?;
        let (round, snug) = with.round()?;
        let found = self.patient(|| {
            let (work, manifest) = open_to_look(&self.work)?;
            along(&work, &manifest, line, wide, round, snug, &self.options())
        })?;
        self.note(&format!("Measured along a line at {}", at(line[0])));
        let Some(a) = found else {
            return Ok(Reply::text(
                "There is nothing long with enough points along this line.",
            ));
        };
        let size = if a.is_round {
            format!(
                "round, {:.1} mm in diameter, {:.0} degrees of it seen",
                a.size[0] * 1000.0,
                a.arc_deg
            )
        } else {
            let names = ["left", "right", "bottom", "top"];
            let sides: Vec<&str> = names
                .into_iter()
                .zip(a.sides)
                .filter(|s| s.1)
                .map(|s| s.0)
                .collect();
            format!(
                "rectangular, {:.1} mm wide and {:.1} mm high, seen sides: {}",
                a.size[0] * 1000.0,
                a.size[1] * 1000.0,
                if sides.is_empty() {
                    "none clearly".into()
                } else {
                    sides.join(", ")
                }
            )
        };
        Ok(Reply::text(format!(
            "{size}. From {} to {}. The points are {:.1} mm off this shape on average ({}). {} points, typical color {:?}.",
            at(a.start), at(a.end), a.rms * 1000.0,
            if a.rms < 0.004 { "a good fit" } else if a.rms < 0.007 { "a rough fit" } else { "a poor fit: probably something else or more than one thing" },
            count(a.points), a.color
        )))
    }

    /// Changes elements in one go. Others can look before and after.
    fn change<T>(&self, mut run: impl FnMut(&mut Editor) -> Result<T, Error>) -> Result<T, String> {
        self.patient(|| {
            let mut editor = Editor::open(&self.work, &self.by, &self.options())?;
            let done = run(&mut editor)?;
            editor.save()?;
            Ok(done)
        })
    }

    /// Refuses what is not in the area.
    fn allowed(&self, editor: &Editor, name: &str) -> Result<(), Error> {
        let Some(area) = &self.area else {
            return Ok(());
        };
        let mut all = editor
            .elements
            .elements
            .iter()
            .chain(&editor.unclear.elements);
        match all.find(|e| e.id == name) {
            Some(e) if !area.has(e) => Err(Error::Input(format!(
                "the middle of {name} is outside of your area; leave it to the review of that area"
            ))),
            _ => Ok(()),
        }
    }

    fn allowed_at(&self, p: [f64; 3]) -> Result<(), String> {
        match &self.area {
            Some(area) if !area.contains(p) => Err("this place is outside of your area".into()),
            _ => Ok(()),
        }
    }

    fn set_type(&self, with: Given) -> Answer {
        let names = with.names()?;
        let class = with.class()?;
        let (sure, why) = (with.sure()?, with.word("reason")?);
        let kind = with.word("kind").ok();
        let whole = with.yes("whole_line");
        let ask = with.question()?;
        let new = self.change(|e| {
            let mut new: Vec<String> = vec![];
            for name in &names {
                // It may have been changed along with one before.
                if whole && !new.is_empty() && !is_there(e, name) {
                    continue;
                }
                self.allowed(e, name)?;
                new.extend(e.set_type(name, class, kind, sure, whole, why)?);
            }
            ask.leave(e, &new, why)?;
            Ok(new)
        })?;
        self.note(&format!(
            "{} is {}: {why}",
            names.join(", "),
            named(class, kind)
        ));
        self.asks(&ask);
        Ok(Reply::text(format!("Done. Now: {}", new.join(", "))))
    }

    fn confirm(&self, with: Given) -> Answer {
        let names = with.names()?;
        let (sure, ask) = (with.sure()?, with.question()?);
        let why = with.word("reason").unwrap_or(CONFIRMED);
        self.change(|e| {
            for name in &names {
                self.allowed(e, name)?;
                let mut all = e.elements.elements.iter();
                let Some(x) = all.find(|x| x.id == *name) else {
                    return Err(Error::Input(format!("there is no element {name}")));
                };
                let (class, kind) = (x.class, x.kind.clone());
                e.set_type(name, class, kind.as_deref(), sure, false, why)?;
            }
            ask.leave(e, &names, "")
        })?;
        self.note(&format!("Confirmed {}", names.join(", ")));
        self.asks(&ask);
        Ok(Reply::text(format!("Confirmed {}.", names.join(", "))))
    }

    fn ask(&self, with: Given) -> Answer {
        let names = with.names()?;
        let (ask, why) = (with.question()?, with.word("reason")?);
        if ask.text.is_none() {
            return Err("ask is missing".into());
        }
        self.change(|e| {
            for name in &names {
                self.allowed(e, name)?;
            }
            ask.leave(e, &names, why)
        })?;
        self.asks(&ask);
        Ok(Reply::text(format!(
            "A person will be asked about {}.",
            names.join(", ")
        )))
    }

    fn ask_at(&self, with: Given) -> Answer {
        let region = with.region()?;
        self.allowed_at(region.center)?;
        let (ask, why) = (with.question()?, with.word("reason")?);
        let text = ask.text.ok_or("ask is missing")?;
        let id = self.change(|e| e.ask_at(&region, text, &ask.or, why))?;
        self.asks(&ask);
        Ok(Reply::text(format!(
            "A person will be asked about this place, as {id}."
        )))
    }

    /// Shows in the log what a person is asked.
    fn asks(&self, ask: &Question) {
        if let Some(text) = ask.text {
            self.note(&format!("Asks you: {text}"));
        }
    }

    fn remove(&self, with: Given) -> Answer {
        let names = with.names()?;
        let why = with.word("reason")?;
        self.change(|e| {
            for name in &names {
                self.allowed(e, name)?;
                e.remove(name)?;
            }
            Ok(())
        })?;
        self.note(&format!("Removed {}: {why}", names.join(", ")));
        Ok(Reply::text(format!("Removed {}.", names.join(", "))))
    }

    fn add_run(&self, with: Given) -> Answer {
        let (line, wide) = with.run()?;
        let class = with.class()?;
        let (sure, why) = (with.sure()?, with.word("reason")?);
        // Long things go through several areas.
        let on = |t: f64| [0, 1, 2].map(|i| line[0][i] + (line[1][i] - line[0][i]) * t);
        if !(0..=100).any(|k| self.allowed_at(on(f64::from(k) / 100.0)).is_ok()) {
            return Err("this line is outside of your area".into());
        }
        let (round, snug) = with.round()?;
        let new = NewRun {
            class,
            kind: with.word("kind").ok().map(Into::into),
            line,
            wide,
            round,
            snug,
        };
        let ask = with.question()?;
        let text = self.change(|e| {
            let id = e.add_run(&new, sure, why)?;
            ask.leave(e, std::slice::from_ref(&id), why)?;
            let made = e.elements.elements.iter().find(|x| x.id == id);
            Ok(made.map_or(id.clone(), describe))
        })?;
        self.note(&format!(
            "Added {}: {why}",
            named(class, new.kind.as_deref())
        ));
        self.asks(&ask);
        Ok(Reply::text(format!("Added {text}")))
    }

    fn add_object(&self, with: Given) -> Answer {
        let region = with.region()?;
        let class = with.class()?;
        let kind = with.word("kind").ok();
        let (sure, why) = (with.sure()?, with.word("reason")?);
        self.allowed_at(region.center)?;
        let ask = with.question()?;
        let text = self.change(|e| {
            let id = e.add_object(class, kind, &region, sure, why)?;
            ask.leave(e, std::slice::from_ref(&id), why)?;
            let made = e.elements.elements.iter().find(|x| x.id == id);
            Ok(made.map_or(id.clone(), describe))
        })?;
        self.note(&format!("Added {}: {why}", named(class, kind)));
        self.asks(&ask);
        Ok(Reply::text(format!("Added {text}")))
    }

    fn add_detail(&self, with: Given) -> Answer {
        let (name, why) = (with.word("name")?, with.word("reason")?);
        let part = match with.word("part")? {
            "valve" => Part::Valve,
            "flange" => Part::Flange,
            "bodies" => return self.add_bodies(name, &with.bodies()?, why),
            other => return Err(format!("part cannot be {other}")),
        };
        let place = with.place("at")?;
        self.allowed_at(place)?;
        let kind = with.word("kind").ok().filter(|_| part == Part::Valve);
        let bodies = self.change(|e| e.add_part(name, place, part, kind, why))?;
        let what = kind.unwrap_or(if part == Part::Valve {
            "valve"
        } else {
            "flange"
        });
        self.note(&format!("Added a {what} to {name}: {why}"));
        let list: Vec<String> = bodies.iter().map(said).collect();
        let bare = part == Part::Valve && !bodies.iter().any(|b| b.role == "stem");
        let more = if bare {
            ". No handwheel or lever shows in the points"
        } else {
            ""
        };
        Ok(Reply::text(format!(
            "Added to {name}: {}{more}",
            list.join("; ")
        )))
    }

    fn add_bodies(&self, name: &str, bodies: &[Wanted], why: &str) -> Answer {
        let (list, [before, after]) = self.change(|e| {
            self.allowed(e, name)?;
            let shares = e.add_bodies(name, bodies, why)?;
            let made = e.elements.elements.iter().find(|x| x.id == name);
            let list: Vec<String> = made
                .and_then(|x| x.detail.as_deref())
                .map_or(vec![], |d| d.bodies.iter().map(said).collect());
            Ok((list, shares))
        })?;
        self.note(&format!("Gave {name} {} solids: {why}", list.len()));
        Ok(Reply::text(format!(
            "{name} has these solids in the detailed model: {}. They explain {:.0} % of its points within 20 mm, the plain shape {:.0} %.",
            list.join("; "),
            after * 100.0,
            before * 100.0
        )))
    }

    fn split(&self, with: Given) -> Answer {
        let (name, why) = (with.word("name")?, with.word("reason")?);
        let place = with.place("at")?;
        let parts = self.change(|e| {
            self.allowed(e, name)?;
            let ids = e.split(name, place, why)?;
            let all = &e.elements.elements;
            Ok(ids.map(|id| all.iter().find(|x| x.id == id).map_or(id.clone(), describe)))
        })?;
        self.note(&format!("Cut {name} in two: {why}"));
        Ok(Reply::text(parts.join("\n")))
    }

    fn join(&self, with: Given) -> Answer {
        let [a, b, why] = ["first", "second", "reason"].map(|k| with.word(k));
        let (a, b, why) = (a?, b?, why?);
        let made = self.change(|e| {
            self.allowed(e, a)?;
            let ids = e.join(a, b, why)?;
            let all = &e.elements.elements;
            let made = ids.iter().map(|id| {
                all.iter()
                    .find(|x| x.id == *id)
                    .map_or(id.clone(), describe)
            });
            Ok(made.collect::<Vec<_>>())
        })?;
        self.note(&format!("Joined {a} and {b}: {why}"));
        Ok(Reply::text(made.join("\n")))
    }

    fn search(&self, with: Given) -> Answer {
        let region = with.region()?;
        self.allowed_at(region.center)?;
        let options = IngestOptions {
            region: Some(region),
            sort_later: false,
            in_review: true,
            ..self.options()
        };
        let what = with.word("what")?;
        let progress = Progress::new();
        self.note(&format!(
            "Searching again for {} {}",
            what.replace('_', " "),
            place(&region)
        ));
        let found = self.patient(|| {
            keep_earlier(&self.work)?;
            Ok(match what {
                "ducts" => fit_ducts(&self.work, &options, &progress)?.elements,
                "pipes" => fit_pipes(&self.work, &options, &progress)?.elements,
                "building" => fit_building(&self.work, &options, &progress)?.elements,
                "beams" => fit_beams(&self.work, &options, &progress)?.elements,
                "under_ceiling" => fit_hung(&self.work, &options, &progress)?.elements,
                "on_floor" => fit_fitout(&self.work, &options, &progress)?.elements,
                other => return Err(Error::Input(format!("what cannot be {other}"))),
            })
        })?;
        let text = listed(&tally(found.iter().map(|e| e.class)));
        let text = if text.is_empty() {
            "nothing".into()
        } else {
            text
        };
        self.note(&format!("Found {text}"));
        Ok(Reply::text(format!(
            "Found {text}. Use list_elements to see them."
        )))
    }

    fn sort_points(&self) -> Answer {
        self.note("Sorting the points");
        self.patient(|| sort_changed(&self.work, &self.options(), &Progress::new()))?;
        Ok(Reply::text(
            "The points are sorted by the elements as they are now.",
        ))
    }

    fn undo(&self) -> Answer {
        if self.area.is_some() {
            return Err("this is not allowed in the review of one area".into());
        }
        if !can_undo(&self.work) {
            return Err("there is no review to take back".into());
        }
        self.patient(|| undo_review(&self.work, &self.options(), &Progress::new()))?;
        self.note("Took back the review");
        Ok(Reply::text(
            "All changes since the last search are taken back.",
        ))
    }
}

fn is_there(e: &Editor, name: &str) -> bool {
    let mut all = e.elements.elements.iter().chain(&e.unclear.elements);
    all.any(|x| x.id == name)
}

/// Whether any part of an element is in a box.
pub(crate) fn reaches(region: &Region, e: &Element) -> bool {
    let (a, b) = e.shape.ends();
    let long = e.shape.length();
    let steps = (long / 0.1).ceil().clamp(1.0, 2000.0) as usize;
    let on = |k: usize| {
        let t = k as f64 / steps as f64;
        region.contains([0, 1, 2].map(|i| a[i] + (b[i] - a[i]) * t))
    };
    match &e.shape {
        Shape::Slab(s) => {
            let c = region.center;
            let (lo, hi) = region.bounds();
            s.top > lo[2] && s.top - s.thickness < hi[2] && s.covers([c[0], c[1]])
        }
        _ => (0..=steps).any(on),
    }
}

pub(crate) fn at(p: [f64; 3]) -> String {
    format!("({:.3}, {:.3}, {:.3})", p[0], p[1], p[2])
}

/// Short, for the log.
pub(crate) fn place(r: &Region) -> String {
    let (lo, hi) = r.bounds();
    format!(
        "at x {:.1} to {:.1}, y {:.1} to {:.1}, z {:.1} to {:.1} m",
        lo[0], hi[0], lo[1], hi[1], lo[2], hi[2]
    )
}

fn named(class: ItemType, kind: Option<&str>) -> String {
    let name = class.id().replace('_', " ");
    kind.map_or(name.clone(), |k| format!("{name} ({k})"))
}

/// One line about an element.
pub(crate) fn describe(e: &Element) -> String {
    let mm = |v: f64| format!("{:.0}", v * 1000.0);
    let section = |s: &Section| match s {
        Section::Round { radius } => format!("round {} mm", mm(2.0 * radius)),
        Section::Rect { width, height, .. } => format!("{} x {} mm", mm(*width), mm(*height)),
    };
    let shape = match &e.shape {
        Shape::Cylinder { radius, .. } => format!("round {} mm", mm(2.0 * radius)),
        Shape::Box { width, height, .. } => format!("{} x {} mm", mm(*width), mm(*height)),
        Shape::Bend { section: s, .. } => format!("elbow {}", section(s)),
        Shape::Taper { from, to, .. } => format!("from {} to {}", section(from), section(to)),
        Shape::Profile { .. } => "profile".into(),
        Shape::Slab(s) => format!("slab {} mm thick, {:.0} m2", mm(s.thickness), s.area()),
    };
    let (a, b) = e.shape.ends();
    let part = |s: &Shape| match s {
        Shape::Cylinder { radius, .. } => format!("round {} mm", mm(2.0 * radius)),
        Shape::Box { width, height, .. } => format!("{} x {} mm", mm(*width), mm(*height)),
        _ => "tapered".into(),
    };
    let mut text = format!("{} | {}", e.id, e.class.id());
    if let Some(k) = &e.kind {
        text += &format!(" ({k})");
    }
    text += &format!(
        " | {} | {shape} | {} to {} | {:.2} m long",
        e.level,
        at(a),
        at(b),
        e.shape.length()
    );
    if !e.parts.is_empty() {
        let all: Vec<String> = (e.parts.iter())
            .map(|p| {
                format!(
                    "{}, z {:.2} to {:.2}",
                    part(p),
                    p.ends().0[2],
                    p.ends().1[2]
                )
            })
            .collect();
        text += &format!(" | with its cap ({})", all.join("; "));
    }
    // What the search adds to doors and trays does not matter to a review.
    if let Some(d) = e.detail.as_deref().filter(|_| !can_have_detail(e)) {
        let all: Vec<String> = (d.bodies.iter())
            .map(|b| {
                let (p, q) = b.shape.ends();
                let middle = [0, 1, 2].map(|i| (p[i] + q[i]) / 2.0);
                format!("{} at {}", b.role, at(middle))
            })
            .collect();
        text += &format!(" | detail: {}", all.join(", "));
    }
    if let Some(c) = e.class_confidence {
        text += &format!(" | type {:.0} % sure", c * 100.0);
    }
    if let Some(f) = e.fit {
        text += &format!(
            " | shape {:.0} % sure, points {:.1} mm off",
            f.confidence * 100.0,
            f.rms * 1000.0
        );
    }
    if !e.unseen.is_empty() {
        let hidden: f64 = e.unseen.iter().map(|g| g[1] - g[0]).sum();
        text += &format!(" | {hidden:.2} m of it not seen");
    }
    if !e.connects.is_empty() {
        text += &format!(" | joined to {}", e.connects.join(", "));
    }
    if let Some(r) = &e.review {
        text += &format!(" | decided by {}", r.by);
        if r.checked {
            text += ", checked by a person, so leave it";
        }
    }
    if let Some(q) = e.question() {
        text += &format!(" | a person is asked: {q}");
    }
    if e.needs_check() {
        text += " | TO CHECK";
    }
    text
}

/// One body of a detail, in a few words.
fn said(b: &DetailBody) -> String {
    let mm = |v: f64| format!("{:.0}", v * 1000.0);
    let size = match &b.shape {
        Shape::Cylinder { radius, .. } => format!("round {} mm", mm(2.0 * radius)),
        Shape::Box { width, height, .. } => format!("{} x {} mm", mm(*width), mm(*height)),
        Shape::Taper { from, to, .. } => format!(
            "round {} to {} mm",
            mm(2.0 * from.half()[0]),
            mm(2.0 * to.half()[0])
        ),
        _ => "profile".into(),
    };
    let (p, q) = b.shape.ends();
    let hidden = if b.basis == Basis::Inferred {
        ", not seen"
    } else {
        ""
    };
    format!("{} {size} from {} to {}{hidden}", b.role, at(p), at(q))
}

/// What a program wants to know from a person.
struct Question<'a> {
    text: Option<&'a str>,
    or: Vec<ItemType>,
}

impl Question<'_> {
    fn leave(&self, editor: &mut Editor, names: &[String], why: &str) -> Result<(), Error> {
        for name in names {
            if let Some(text) = self.text {
                editor.ask(name, text, &self.or, why)?;
            }
        }
        Ok(())
    }
}

/// Parameters of a call.
#[derive(Clone, Copy)]
pub(crate) struct Given<'a>(&'a Value);

impl<'a> Given<'a> {
    fn word(&self, name: &str) -> Result<&'a str, String> {
        let text = self.0.get(name).and_then(Value::as_str);
        text.ok_or_else(|| format!("{name} is missing or no text"))
    }

    fn number(&self, name: &str) -> Option<f64> {
        self.0
            .get(name)
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite())
    }

    fn yes(&self, name: &str) -> bool {
        self.0.get(name).and_then(Value::as_bool).unwrap_or(false)
    }

    fn sure(&self) -> Result<f64, String> {
        let v = self.number("sure").filter(|v| (0.0..=1.0).contains(v));
        v.ok_or_else(|| "sure has to be a number from 0 to 1".into())
    }

    fn place(&self, name: &str) -> Result<[f64; 3], String> {
        let list = self.0.get(name).and_then(Value::as_array);
        let numbers: Vec<f64> = list
            .into_iter()
            .flatten()
            .filter_map(Value::as_f64)
            .collect();
        <[f64; 3]>::try_from(numbers).map_err(|_| format!("{name} has to be [x, y, z]"))
    }

    pub(crate) fn region(&self) -> Result<Region, String> {
        let (low, high) = (self.place("low")?, self.place("high")?);
        let r = Region {
            center: [0, 1, 2].map(|i| (low[i] + high[i]) / 2.0),
            half: [0, 1, 2].map(|i| (high[i] - low[i]) / 2.0),
            turn: self.number("turn").unwrap_or(0.0).to_radians(),
        };
        if !r.is_usable() {
            return Err("high has to be larger than low in all three directions".into());
        }
        Ok(r)
    }

    fn bodies(&self) -> Result<Vec<Wanted>, String> {
        let list = self.0.get("bodies").and_then(Value::as_array);
        let list = list.ok_or("bodies is missing or no list")?;
        let one = |v: &Value| {
            let with = Given(v);
            Ok(Wanted {
                role: with.word("role")?.chars().take(40).collect(),
                form: match with.word("shape")? {
                    "box" => Form::Box,
                    "cylinder" => Form::Cylinder,
                    "cone" => Form::Cone,
                    other => return Err(format!("shape cannot be {other}")),
                },
                region: with.region()?,
            })
        };
        list.iter().map(one).collect()
    }

    fn run(&self) -> Result<([[f64; 3]; 2], [f64; 2]), String> {
        let width = self.number("width").ok_or("width is missing")?;
        let height = self.number("height").unwrap_or(width);
        Ok(([self.place("start")?, self.place("end")?], [width, height]))
    }

    /// Whether it is round, if that is known, and whether the box is snug.
    fn round(&self) -> Result<(Option<bool>, bool), String> {
        match self.word("shape") {
            Ok("round") => Ok((Some(true), false)),
            Ok("box") => Ok((Some(false), false)),
            Ok("snug_box") => Ok((Some(false), true)),
            Ok(other) => Err(format!("shape cannot be {other}")),
            Err(_) => Ok((None, false)),
        }
    }

    fn class(&self) -> Result<ItemType, String> {
        type_of(self.word("type")?)
    }

    fn question(&self) -> Result<Question<'a>, String> {
        let text = self.word("ask").ok().filter(|t| !t.trim().is_empty());
        let or = self.types_in("or")?;
        Ok(Question { text, or })
    }

    fn types(&self) -> Result<Vec<ItemType>, String> {
        self.types_in("types")
    }

    fn types_in(&self, name: &str) -> Result<Vec<ItemType>, String> {
        let list = self.0.get(name).and_then(Value::as_array);
        let names = list.into_iter().flatten().filter_map(Value::as_str);
        names.map(type_of).collect()
    }

    fn names(&self) -> Result<Vec<String>, String> {
        let list = self.0.get("names").and_then(Value::as_array);
        let names: Vec<String> = (list.into_iter().flatten())
            .filter_map(|v| v.as_str().map(Into::into))
            .collect();
        if names.is_empty() {
            return Err("names has to be a list of names".into());
        }
        Ok(names)
    }
}

fn type_of(name: &str) -> Result<ItemType, String> {
    ItemType::named(name)
        .filter(|t| *t != ItemType::Unclassified)
        .ok_or_else(|| format!("there is no type {name}"))
}

/// A picture as a PNG file.
pub fn encode(width: usize, height: usize, rgb: &[u8]) -> Option<Vec<u8>> {
    let mut out = vec![];
    let mut e = png::Encoder::new(&mut out, width as u32, height as u32);
    e.set_color(png::ColorType::Rgb);
    e.set_depth(png::BitDepth::Eight);
    e.write_header().ok()?.write_image_data(rgb).ok()?;
    Some(out)
}
