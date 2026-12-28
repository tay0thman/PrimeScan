//! Changes to the elements after the search, by a person or by a program that
//! looks at pictures. They decide what something is and where it ends; its
//! exact place and size are always measured on the points.

use crate::checks::{is_decided, respect, PERSON};
use crate::curved::Arc;
use crate::elements::{
    Detail, DetailBody, Element, ElementsFile, Fit, Review, Section, Shape, Size, PLACE,
    SCHEMA_VERSION,
};
use crate::error::{Context, Error, Result};
use crate::fit::{around, is_backward, level_at, removed, rename, METHOD};
use crate::geom::{add, cross, dot, length, mul, sub, unit, V3};
use crate::hung::shaped;
use crate::ingest::IngestOptions;
use crate::items::ItemType;
use crate::label::{label_in, DEFAULT_TOLERANCE_M};
use crate::look::{along, extent, seen_share, Along};
use crate::manifest::{Labels, Manifest, WorkFolder};
use crate::parts::{machine, part_on, Part, Wanted};
use crate::progress::Progress;
use crate::region::{overlaps, Region};
use crate::sizes::nominal;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

/// Copies of both files from before the first change of a review.
const EARLIER: [&str; 2] = ["elements.before-review.json", "unclear.before-review.json"];
/// Boxes that a review has finished since the last search.
const FINISHED: &str = "reviewed.json";
/// Longest box around something that a review only asks about, in meters.
const MOST_OF_A_PLACE: f64 = 15.0;
/// Longest note that is kept with an element.
const NOTE: usize = 200;

/// The elements of a work folder, opened to change them. Nothing is written
/// before `save`.
pub struct Editor {
    work: WorkFolder,
    manifest: Manifest,
    /// Relative to the origin of the manifest.
    pub elements: ElementsFile,
    /// What was found but could not be told.
    pub unclear: ElementsFile,
    /// What a person took out, so that it does not come back.
    pub removed: ElementsFile,
    /// Who makes the changes.
    by: String,
    /// A person decides, not a program.
    is_person: bool,
    before: Option<[Vec<Element>; 3]>,
    changed: Vec<[V3; 2]>,
    /// Elements as they were when they got a detail here.
    detailed: HashMap<String, Element>,
    options: IngestOptions,
}

/// What one decision of a person changed, to take it back.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Change {
    /// Names of what it left behind, and what was there instead: elements,
    /// unclear things, and what was taken out.
    lists: [(Vec<String>, Vec<Element>); 3],
}

impl Change {
    fn between(before: &[Vec<Element>; 3], after: [&[Element]; 3]) -> Self {
        let mut lists: [(Vec<String>, Vec<Element>); 3] = Default::default();
        for ((old, new), (ids, gone)) in before.iter().zip(after).zip(&mut lists) {
            let was: HashMap<&str, &Element> = old.iter().map(|e| (e.id.as_str(), e)).collect();
            let is: HashMap<&str, &Element> = new.iter().map(|e| (e.id.as_str(), e)).collect();
            let other = |e: &&Element, all: &HashMap<&str, &Element>| {
                all.get(e.id.as_str()).is_none_or(|o| o != e)
            };
            ids.extend(new.iter().filter(|e| other(e, &was)).map(|e| e.id.clone()));
            gone.extend(old.iter().filter(|e| other(e, &is)).cloned());
        }
        Self { lists }
    }

    /// Names of the elements that are back once it is taken back.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        let [elements, unclear, _] = &self.lists;
        elements.1.iter().chain(&unclear.1).map(|e| e.id.as_str())
    }
}

/// Something to add.
#[derive(Clone, Debug)]
pub struct NewRun {
    pub class: ItemType,
    pub kind: Option<String>,
    /// Roughly where it is.
    pub line: [V3; 2],
    /// Room for it across and up, in which nothing else should be.
    pub wide: [f64; 2],
    pub round: Option<bool>,
    /// A box that ends where the points end.
    pub snug: bool,
}

/// Adds bodies that go with an element.
fn attach(e: &mut Element, bodies: Vec<DetailBody>) {
    let d = e.detail.get_or_insert_with(|| {
        Box::new(Detail {
            replaces: false,
            bodies: vec![],
            cut: None,
        })
    });
    d.bodies.extend(bodies);
}

/// Whether a pipe goes on where another one was, past a place next to it.
fn carries(e: &Element, was: &Element, at: V3) -> bool {
    let (Shape::Cylinder { start, end, radius }, Shape::Cylinder { radius: old, .. }) =
        (&e.shape, &was.shape)
    else {
        return false;
    };
    let run = sub(*end, *start);
    let axis = unit(run);
    let d = sub(at, *start);
    let t = dot(d, axis);
    let off = length(sub(d, mul(axis, t)));
    let (a, b) = was.shape.ends();
    let along = dot(unit(sub(b, a)), axis).abs() > 0.99;
    along
        && e.detail.as_deref().is_none_or(|d| !d.replaces)
        && (radius - old).abs() < 0.005 + 0.1 * old
        && (-0.6..length(run) + 0.6).contains(&t)
        && off < 2.0 * radius + 0.5
}

fn unknown(id: &str) -> Error {
    Error::Input(format!("there is no element {id}"))
}

fn decided(id: &str) -> Error {
    Error::Input(format!(
        "a person has decided about {id}; leave it as it is"
    ))
}

fn text(t: &str, most: usize) -> Option<String> {
    let t: String = t.chars().filter(|c| !c.is_control()).take(most).collect();
    let t = t.trim();
    (!t.is_empty()).then(|| t.to_owned())
}

/// Reads the elements and the unclear things of a folder, relative to the
/// origin of the scan.
pub fn load_both(work: &WorkFolder, manifest: &Manifest) -> Result<[ElementsFile; 2]> {
    let path = work.elements_path();
    if !path.exists() {
        return Err(Error::WorkFolder(
            "nothing has been searched yet in this folder; analyze the scan first".into(),
        ));
    }
    let elements = ElementsFile::load(&path)?.relative_to(manifest.origin_shift);
    let path = work.unclear_path();
    let unclear = if path.exists() {
        ElementsFile::load(&path)?.relative_to(manifest.origin_shift)
    } else {
        ElementsFile {
            elements: vec![],
            ..elements.clone()
        }
    };
    Ok([elements, unclear])
}

impl Editor {
    pub fn open(work: &Path, by: &str, options: &IngestOptions) -> Result<Self> {
        let work = WorkFolder::existing(work)?;
        let manifest = work.load_complete()?;
        let [elements, unclear] = load_both(&work, &manifest)?;
        let removed = ElementsFile {
            elements: removed(&work, &manifest)?,
            ..unclear.clone()
        };
        Ok(Self {
            work,
            manifest,
            elements,
            unclear,
            removed,
            is_person: false,
            before: None,
            by: text(by, 40).unwrap_or_else(|| "review".into()),
            changed: vec![],
            detailed: HashMap::new(),
            options: options.clone(),
        })
    }

    /// The same for a person. What they decide is not changed any more by a
    /// program or a search.
    pub fn for_person(work: &Path, options: &IngestOptions) -> Result<Self> {
        let mut e = Self::open(work, PERSON, options)?;
        e.is_person = true;
        e.before = Some([&e.elements, &e.unclear, &e.removed].map(|f| f.elements.clone()));
        Ok(e)
    }

    /// Says that elements are right as they are.
    pub fn confirm(&mut self, ids: &[String]) -> Result<()> {
        for id in ids {
            let i = self.at(id)?;
            let e = &mut self.elements.elements[i];
            e.class_confidence = Some(1.0);
            // Who had decided stays, so that this can be seen later.
            let by = || Review {
                by: PERSON.into(),
                ..Review::default()
            };
            let r = e.review.get_or_insert_with(by);
            r.checked = true;
            (r.question, r.or) = (None, vec![]);
        }
        Ok(())
    }

    /// Leaves a question for a person, with elements or unclear things.
    pub fn ask(&mut self, id: &str, question: &str, or: &[ItemType], why: &str) -> Result<()> {
        let question = text(question, NOTE)
            .ok_or_else(|| Error::Input("the question for the person has no words".into()))?;
        let mut all = (self.elements.elements.iter_mut()).chain(&mut self.unclear.elements);
        let e = all.find(|e| e.id == id).ok_or_else(|| unknown(id))?;
        if e.is_checked() {
            return Err(decided(id));
        }
        let class = e.class;
        let r = e.review.get_or_insert_default();
        r.by.clone_from(&self.by);
        if let Some(why) = text(why, NOTE) {
            r.why = Some(why);
        }
        r.question = Some(question);
        r.or = vec![];
        for o in or {
            if *o != class && !r.or.contains(o) {
                r.or.push(*o);
            }
        }
        Ok(())
    }

    /// Asks about something that can be seen in a box, but not measured.
    pub fn ask_at(
        &mut self,
        region: &Region,
        question: &str,
        or: &[ItemType],
        why: &str,
    ) -> Result<String> {
        if !region.is_usable() || region.half.iter().any(|h| *h > MOST_OF_A_PLACE / 2.0) {
            return Err(Error::Input(format!(
                "the box has to be close around the thing, and at most {MOST_OF_A_PLACE} m long"
            )));
        }
        let half = region.half.map(|h| h.max(0.01));
        let (sin, cos) = region.turn.sin_cos();
        let along = [[cos, sin, 0.0], [-sin, cos, 0.0], [0.0, 0.0, 1.0]];
        let k = (0..3).fold(0, |a, b| if half[b] > half[a] { b } else { a });
        let (side, up) = [(1, 2), (0, 2), (0, 1)][k];
        let out = mul(along[k], half[k]);
        let e = Element {
            detail: None,
            id: self.new_place(),
            class: ItemType::Unclassified,
            class_confidence: None,
            level: self.level(region.center),
            host: None,
            connects: vec![],
            kind: Some(PLACE.into()),
            shape: Shape::Box {
                start: sub(region.center, out),
                end: add(region.center, out),
                width: 2.0 * half[side],
                height: 2.0 * half[up],
                up: along[up],
            },
            parts: vec![],
            size: None,
            observed_faces: None,
            fit: None,
            unseen: vec![[0.0, 2.0 * half[k]]],
            method: "review".into(),
            review: None,
        };
        self.is_wanted(&e)?;
        let twin = |o: &&Element| o.is_place() && overlaps(&o.shape, &e.shape);
        if let Some(o) = self.unclear.elements.iter().find(twin) {
            return Err(Error::Input(format!(
                "there is a question about this place already: {}",
                o.id
            )));
        }
        let id = e.id.clone();
        self.unclear.elements.push(e);
        self.ask(&id, question, or, why)?;
        Ok(id)
    }

    fn new_place(&self) -> String {
        let number = |e: &Element| e.id.strip_prefix("place-")?.parse::<u32>().ok();
        let last = self.unclear.elements.iter().filter_map(number).max();
        format!("place-{:06}", last.unwrap_or(0) + 1)
    }

    /// Makes an element of a place that a review asked about. It is measured
    /// if there are enough points after all. If not, it gets the outline that
    /// the review gave, and all of it is marked as inferred.
    fn make_of_place(
        &mut self,
        place: Element,
        class: ItemType,
        kind: Option<String>,
        is_round: bool,
        why: &str,
    ) -> Result<String> {
        let Shape::Box {
            start,
            end,
            width,
            height,
            ..
        } = place.shape
        else {
            return Err(Error::Input(format!("{} is no place", place.id)));
        };
        let new = NewRun {
            class,
            kind: kind.clone(),
            line: [start, end],
            wide: [width, height],
            round: is_round.then_some(true),
            snug: false,
        };
        if length(sub(end, start)) > 2.0 * width.max(height) {
            if let Ok(id) = self.add_run(&new, 1.0, why) {
                return Ok(id);
            }
        }
        let mut e = place;
        if is_round {
            e.shape = Shape::Cylinder {
                start,
                end,
                radius: width.min(height) / 2.0,
            };
        }
        let mut all = self.elements.elements.iter();
        if let Some(twin) = all.find(|o| o.class == class && same_place(o, &e)) {
            return Err(Error::Input(format!("{} is there already", twin.id)));
        }
        e.id = self.new_id(class, "");
        e.review = self.review(None, why);
        (e.class, e.class_confidence, e.kind) = (class, Some(1.0), kind);
        e.fit = Some(Fit {
            rms: 0.0,
            inliers: 0,
            arc_deg: None,
            confidence: 0.0,
        });
        size_of(&mut e);
        self.touch(&e);
        let id = e.id.clone();
        self.elements.elements.push(e);
        Ok(id)
    }

    /// Takes back one decision of a person, as far as nothing else has changed
    /// there since.
    pub fn take_back(&mut self, change: &Change) {
        let mut touched = vec![];
        let files = [&mut self.elements, &mut self.unclear, &mut self.removed];
        for (k, (file, (new, old))) in files.into_iter().zip(&change.lists).enumerate() {
            let is_new = |e: &Element| new.contains(&e.id);
            let gone: Vec<Element> = file.elements.extract_if(.., |e| is_new(e)).collect();
            file.elements.retain(|e| old.iter().all(|o| o.id != e.id));
            file.elements.extend(old.iter().cloned());
            if k == 0 {
                touched.extend(gone);
                touched.extend(old.iter().cloned());
            }
        }
        touched.iter().for_each(|e| self.touch(e));
    }

    /// Programs do not change what a person has decided.
    fn is_free(&self, e: &Element) -> Result<()> {
        if self.is_person || !e.is_checked() {
            Ok(())
        } else {
            Err(decided(&e.id))
        }
    }

    /// Nor do they add what a person took out.
    fn is_wanted(&self, e: &Element) -> Result<()> {
        let mut all = self.removed.elements.iter();
        if self.is_person || !all.any(|r| is_decided(r, e)) {
            Ok(())
        } else {
            Err(Error::Input(
                "a person has taken out what was at this place; leave it out".into(),
            ))
        }
    }

    /// Writes the changes. The points are still sorted as before; see
    /// [`sort_changed`].
    pub fn save(mut self) -> Result<Change> {
        let paths = [
            self.work.elements_path(),
            self.work.unclear_path(),
            self.work.removed_path(),
        ];
        // A person takes back single steps instead.
        if !self.is_person {
            keep_copies(&self.work)?;
        }
        let ids: HashSet<&str> = self
            .elements
            .elements
            .iter()
            .map(|e| e.id.as_str())
            .collect();
        let gone: Vec<String> = (self.elements.elements.iter())
            .flat_map(|e| e.connects.iter().chain(&e.host))
            .filter(|id| !ids.contains(id.as_str()))
            .cloned()
            .collect();
        // A detail does not fit any more if its element was changed. One of
        // another type has a new name too.
        let mut old = HashMap::new();
        if paths[0].exists() {
            let file = ElementsFile::load(&paths[0])?.relative_to(self.elements.origin_shift);
            old.extend(file.elements.into_iter().map(|e| (e.id.clone(), e)));
        }
        old.extend(self.detailed.drain());
        // Valves stay where they are, if there is still a pipe.
        let mut loose: Vec<(Element, Vec<DetailBody>)> = vec![];
        for e in &mut self.elements.elements {
            let same = |o: &Element| o.shape == e.shape && o.class == e.class && o.parts == e.parts;
            if old.get(&e.id).is_some_and(same) {
                old.remove(&e.id);
            } else {
                e.detail = None;
            }
        }
        for (_, o) in old {
            if let Some(d) = o.detail.clone().filter(|d| !d.replaces) {
                loose.push((o, d.bodies));
            }
        }
        for (o, bodies) in loose {
            for b in bodies {
                let (p, q) = b.shape.ends();
                let middle = mul(add(p, q), 0.5);
                let carries = |e: &&mut Element| carries(e, &o, middle);
                if let Some(e) = self.elements.elements.iter_mut().find(carries) {
                    attach(e, vec![b]);
                }
            }
        }
        for e in &mut self.elements.elements {
            e.connects.retain(|id| !gone.contains(id));
            e.host = e.host.take().filter(|id| !gone.contains(id));
        }
        // First, so that a stop in between is not missed.
        if self.manifest.labels == Labels::Done {
            self.manifest.changed.append(&mut self.changed);
        } else {
            self.manifest.labels = Labels::InProgress;
        }
        self.work.save(&self.manifest)?;
        self.elements.elements.sort_by_key(|e| e.class);
        self.elements.schema_version = SCHEMA_VERSION.into();
        self.elements.save(&paths[0])?;
        // It is large, and seldom changes.
        let same = (self.before.as_ref()).is_some_and(|b| b[1] == self.unclear.elements);
        if !same {
            self.unclear.save(&paths[1])?;
        }
        if !self.removed.elements.is_empty() || paths[2].exists() {
            self.removed.save(&paths[2])?;
        }
        let after = [&self.elements, &self.unclear, &self.removed].map(|f| f.elements.as_slice());
        let change = self.before.as_ref().map(|b| Change::between(b, after));
        Ok(change.unwrap_or_default())
    }

    fn at(&self, id: &str) -> Result<usize> {
        let mut all = self.elements.elements.iter();
        all.position(|e| e.id == id).ok_or_else(|| unknown(id))
    }

    fn touch(&mut self, e: &Element) {
        self.changed
            .extend(e.bodies().map(around).map(|(lo, hi)| [lo, hi]));
    }

    /// The next free name for a class.
    fn new_id(&self, class: ItemType, what: &str) -> String {
        let name = format!("{}{what}", class.id());
        let number = |e: &Element| {
            let (start, n) = e.id.rsplit_once('-')?;
            (start == name).then(|| n.parse::<u32>().ok()).flatten()
        };
        let last = self.elements.elements.iter().filter_map(number).max();
        format!("{name}-{:06}", last.unwrap_or(0) + 1)
    }

    fn review(&self, was: Option<ItemType>, why: &str) -> Option<Review> {
        Some(Review {
            by: self.by.clone(),
            was: was.map(|c| c.id().to_owned()),
            why: text(why, NOTE),
            checked: self.is_person,
            ..Review::default()
        })
    }

    /// Everything that is joined to an element through fittings, and is of the
    /// same class.
    fn line_of(&self, start: usize) -> Vec<usize> {
        let all = &self.elements.elements;
        let mut found = BTreeSet::from([start]);
        let mut open = vec![start];
        while let Some(i) = open.pop() {
            for (k, e) in all.iter().enumerate() {
                let joined = e.connects.contains(&all[i].id) || all[i].connects.contains(&e.id);
                let run = e.is_fitting() || all[i].is_fitting();
                if joined && run && e.class == all[start].class && found.insert(k) {
                    open.push(k);
                }
            }
        }
        found.into_iter().collect()
    }

    /// Makes something another type; also what is joined to it by elbows and
    /// the like if `whole_line`. Unclear things become elements. Returns the
    /// new names.
    pub fn set_type(
        &mut self,
        id: &str,
        class: ItemType,
        kind: Option<&str>,
        sure: f64,
        whole_line: bool,
        why: &str,
    ) -> Result<Vec<String>> {
        let round_only = matches!(
            class,
            ItemType::Pipe | ItemType::Conduit | ItemType::Bollard
        );
        let is_person = self.is_person;
        let may = |e: &Element| {
            let flat =
                matches!(e.shape, Shape::Box { .. }) && e.kind.as_deref() != Some("inline unit");
            if round_only && flat && is_person {
                return Err(Error::Input(format!(
                    "This was measured as a box, and a {} is round. Take it out, or choose another type",
                    class.id()
                )));
            }
            if round_only && flat {
                return Err(Error::Input(format!(
                    "{} was measured as a box, and a {} is round; use add_run with shape round at its place, then remove {}",
                    e.id, class.id(), e.id
                )));
            }
            Ok(())
        };
        let sure = Some((sure.clamp(0.0, 1.0) * 100.0).round() / 100.0);
        let kind = kind.and_then(|k| text(k, 40));
        if let Some(k) = self.unclear.elements.iter().position(|e| e.id == id) {
            if self.unclear.elements[k].is_place() {
                if !self.is_person {
                    return Err(Error::Input(format!(
                        "{id} is only a place with a question; use add_run or add_object there"
                    )));
                }
                let place = self.unclear.elements.remove(k);
                let made = self.make_of_place(place, class, kind, round_only, why)?;
                return Ok(vec![made]);
            }
            may(&self.unclear.elements[k])?;
            let mut e = self.unclear.elements.remove(k);
            e.id = self.new_id(class, "");
            e.review = self.review(None, why);
            (e.class, e.class_confidence, e.kind) = (class, sure, kind);
            size_of(&mut e);
            self.touch(&e);
            let id = e.id.clone();
            self.elements.elements.push(e);
            return Ok(vec![id]);
        }
        let first = self.at(id)?;
        self.is_free(&self.elements.elements[first])?;
        let mut list = if whole_line {
            self.line_of(first)
        } else {
            vec![first]
        };
        list.retain(|i| self.is_free(&self.elements.elements[*i]).is_ok());
        for &i in &list {
            may(&self.elements.elements[i])?;
        }
        let mut names = vec![];
        for i in list {
            let old = self.elements.elements[i].clone();
            let what = if old.is_fitting() { "-fitting" } else { "" };
            let id = if old.class == class {
                old.id.clone()
            } else {
                self.new_id(class, what)
            };
            // What the search had said stays known, however often it changes.
            let first = old.review.as_ref().and_then(|r| r.was.as_deref());
            let was = first.map_or(Some(old.class), ItemType::named);
            let review = self.review(was.filter(|w| *w != class), why);
            self.touch(&old);
            let e = &mut self.elements.elements[i];
            e.id.clone_from(&id);
            (e.class, e.class_confidence, e.review) = (class, sure, review);
            if !old.is_fitting() {
                e.kind = kind.clone();
            }
            size_of(e);
            self.renamed(&old.id, &id);
            names.push(id);
        }
        Ok(names)
    }

    fn renamed(&mut self, old: &str, new: &str) {
        for e in &mut self.elements.elements {
            for id in e.connects.iter_mut().chain(&mut e.host) {
                if id == old {
                    *id = new.to_owned();
                }
            }
        }
    }

    /// Takes something out that is not there, or is no building element.
    pub fn remove(&mut self, id: &str) -> Result<()> {
        let e = if let Some(k) = self.unclear.elements.iter().position(|e| e.id == id) {
            self.unclear.elements.remove(k)
        } else {
            let i = self.at(id)?;
            self.is_free(&self.elements.elements[i])?;
            let e = self.elements.elements.remove(i);
            self.touch(&e);
            e
        };
        if self.is_person {
            self.removed.elements.push(e);
        }
        Ok(())
    }

    fn level(&self, p: V3) -> String {
        let levels = &self.elements.levels;
        levels
            .get(level_at(levels, p[2]))
            .map_or(String::new(), |l| l.id.clone())
    }

    fn measured(
        &self,
        line: [V3; 2],
        wide: [f64; 2],
        round: Option<bool>,
        snug: bool,
    ) -> Result<Along> {
        along(
            &self.work,
            &self.manifest,
            line,
            wide,
            round,
            snug,
            &self.options,
        )?
        .filter(|a| a.points >= 30)
        .ok_or_else(|| {
            Error::Input("there is nothing long with enough points along this line".into())
        })
    }

    /// Adds something long that was missed, measured along the line. Refuses
    /// what is there already.
    pub fn add_run(&mut self, new: &NewRun, sure: f64, why: &str) -> Result<String> {
        let found = self.measured(new.line, new.wide, new.round, new.snug)?;
        if new.round == Some(true) && !found.is_round {
            return Err(Error::Input(
                "the points along this line are not on a round surface".into(),
            ));
        }
        // Stray points fill any box evenly, and thinly.
        let around = 2.0 * (found.bar.size[0] + found.bar.size[1]);
        let dense = found.points as f64 / (around * length(sub(found.end, found.start))).max(1e-3);
        if found.bar.rms > 0.007 && dense < 500.0 {
            return Err(Error::Input(
                "there are only a few stray points along this line".into(),
            ));
        }
        let middle = mul(add(found.start, found.end), 0.5);
        let mut e = shaped(new.class, &found.bar, self.level(middle));
        if let Some(twin) = self.elements.elements.iter().find(|o| same_place(o, &e)) {
            return Err(Error::Input(format!("{} is there already", twin.id)));
        }
        self.is_wanted(&e)?;
        e.id = self.new_id(new.class, "");
        e.kind = new.kind.as_deref().and_then(|k| text(k, 40));
        e.class_confidence = Some((sure.clamp(0.0, 1.0) * 100.0).round() / 100.0);
        e.review = self.review(None, why);
        size_of(&mut e);
        self.touch(&e);
        // It is not unclear any more.
        self.unclear.elements.retain(|o| !same_place(o, &e));
        let id = e.id.clone();
        self.elements.elements.push(e);
        Ok(id)
    }

    /// Adds something compact, such as a panel or a diffuser. The box is drawn
    /// in to the points in it that are on nothing else.
    pub fn add_object(
        &mut self,
        class: ItemType,
        kind: Option<&str>,
        region: &Region,
        sure: f64,
        why: &str,
    ) -> Result<String> {
        let x = extent(&self.work, &self.manifest, region, &self.elements.elements)?;
        if x.points < 50 {
            return Err(Error::Input(
                "there are too few points in this box that are on no other element".into(),
            ));
        }
        let (sin, cos) = region.turn.sin_cos();
        let world = |q: V3| {
            let turned = [q[0] * cos - q[1] * sin, q[0] * sin + q[1] * cos, q[2]];
            add(region.center, turned)
        };
        let middle = [0, 1].map(|i| (x.from[i] + x.to[i]) / 2.0);
        let least = |i: usize| (x.to[i] - x.from[i]).max(0.005);
        let shape = Shape::Box {
            start: world([middle[0], middle[1], x.from[2]]),
            end: world([middle[0], middle[1], x.from[2] + least(2)]),
            width: least(0),
            height: least(1),
            up: [-sin, cos, 0.0],
        };
        // Lights and channels lie along their longer side, like those found.
        let size = [0, 1, 2].map(least);
        let k = usize::from(size[1] > size[0]);
        let lies = matches!(
            class,
            ItemType::Lighting | ItemType::Unistrut | ItemType::Beam
        ) && size[k] > 1.3 * size[1 - k]
            && size[k] > size[2];
        let shape = if lies {
            let height = (x.from[2] + x.to[2]) / 2.0;
            let end = |v: f64| {
                let mut p = [middle[0], middle[1], height];
                p[k] = v;
                world(p)
            };
            let (start, end) = (end(x.from[k]), end(x.to[k]));
            let (start, end) = if is_backward(start, end) {
                (end, start)
            } else {
                (start, end)
            };
            Shape::Box {
                start,
                end,
                width: size[1 - k],
                height: size[2],
                up: [0.0, 0.0, 1.0],
            }
        } else {
            shape
        };
        // A cap belongs to its column, it is no column of its own.
        if let Some(i) = (class == ItemType::Column)
            .then(|| self.column_under(&shape))
            .flatten()
        {
            self.is_free(&self.elements.elements[i])?;
            let review = self.review(None, why);
            let e = &mut self.elements.elements[i];
            e.parts.push(shape);
            e.review = review;
            let e = e.clone();
            self.touch(&e);
            return Ok(e.id);
        }
        let e = Element {
            detail: None,
            id: self.new_id(class, ""),
            class,
            class_confidence: Some((sure.clamp(0.0, 1.0) * 100.0).round() / 100.0),
            level: self.level(world([middle[0], middle[1], (x.from[2] + x.to[2]) / 2.0])),
            host: None,
            connects: vec![],
            kind: kind.and_then(|k| text(k, 40)),
            shape,
            parts: vec![],
            size: None,
            observed_faces: None,
            fit: None,
            unseen: vec![],
            method: METHOD.into(),
            review: self.review(None, why),
        };
        self.is_wanted(&e)?;
        self.touch(&e);
        let id = e.id.clone();
        self.elements.elements.push(e);
        Ok(id)
    }

    /// Measures a valve or a flange on a pipe near a place, and adds it to the
    /// detail of the pipe.
    pub fn add_part(
        &mut self,
        id: &str,
        at: V3,
        part: Part,
        kind: Option<&str>,
        why: &str,
    ) -> Result<Vec<DetailBody>> {
        let i = self.at(id)?;
        self.is_free(&self.elements.elements[i])?;
        let kind = kind.and_then(|k| text(k, 40));
        let bodies = part_on(
            &self.work,
            &self.manifest,
            &self.elements.elements,
            &self.elements.elements[i],
            at,
            part,
            kind.as_deref(),
        )?;
        let middle = |b: &DetailBody| {
            let (p, q) = b.shape.ends();
            mul(add(p, q), 0.5)
        };
        let new: Vec<(V3, &str)> = bodies
            .iter()
            .map(|b| (middle(b), b.role.as_str()))
            .collect();
        // One valve can be reached from the pipes on both sides of it.
        let twin = |b: &DetailBody| {
            let is = |(p, _): &(V3, &str)| length(sub(*p, middle(b))) < 0.02;
            new.iter().any(is)
        };
        for e in &mut self.elements.elements {
            let Some(d) = e.detail.as_mut().filter(|d| !d.replaces) else {
                continue;
            };
            let known = d.bodies.iter().filter(|b| twin(b)).count();
            if known == bodies.len() || part == Part::Flange && known > 0 {
                return Err(Error::Input(format!("this is a part of {} already", e.id)));
            }
            // Flanges that were added before the valve between them.
            d.bodies.retain(|b| !twin(b));
            if d.bodies.is_empty() {
                e.detail = None;
            }
        }
        attach(&mut self.elements.elements[i], bodies.clone());
        self.decided_on(i, why);
        Ok(bodies)
    }

    /// Measures the bodies that a machine is made of, in place of its plain
    /// shape in the detailed model. Returns the shares of its points within
    /// 20 mm of the plain shape, and of these bodies.
    pub fn add_bodies(&mut self, id: &str, wanted: &[Wanted], why: &str) -> Result<[f64; 2]> {
        let i = self.at(id)?;
        let e = &self.elements.elements[i];
        self.is_free(e)?;
        let kinds = [ItemType::Equipment, ItemType::Furniture, ItemType::Vehicle];
        if !kinds.contains(&e.class) {
            return Err(Error::Input(format!("{id} is no equipment")));
        }
        let all = &self.elements.elements;
        let m = machine(&self.work, &self.manifest, all, e, wanted)?;
        self.elements.elements[i].detail = Some(Box::new(Detail {
            replaces: true,
            bodies: m.bodies,
            cut: None,
        }));
        self.decided_on(i, why);
        Ok([m.before, m.after])
    }

    fn decided_on(&mut self, i: usize, why: &str) {
        let e = &mut self.elements.elements[i];
        let r = e.review.get_or_insert_default();
        r.by.clone_from(&self.by);
        if r.why.is_none() {
            r.why = text(why, NOTE);
        }
        self.detailed.insert(e.id.clone(), e.clone());
    }

    /// The column that carries a flat body wider than itself.
    fn column_under(&self, cap: &Shape) -> Option<usize> {
        let Shape::Box {
            start,
            end,
            width,
            height,
            ..
        } = cap
        else {
            return None;
        };
        let (wide, high) = (width.max(*height), end[2] - start[2]);
        self.elements.elements.iter().position(|e| {
            let (a, b) = e.shape.ends();
            let off = (a[0] - start[0]).hypot(a[1] - start[1]);
            let top = a[2].max(b[2]);
            e.class == ItemType::Column
                && !matches!(e.shape, Shape::Slab(_))
                && high < 1.2
                && wide > 2.0 * e.shape.reach()
                && off < 0.25 * wide
                && (start[2] - 0.3..end[2] + 0.3).contains(&top)
        })
    }

    /// Cuts something straight at a place along it, and measures both parts
    /// again. Returns their names; the first one keeps the old name.
    pub fn split(&mut self, id: &str, at: V3, why: &str) -> Result<[String; 2]> {
        let i = self.at(id)?;
        let old = self.elements.elements[i].clone();
        self.is_free(&old)?;
        if !matches!(old.shape, Shape::Cylinder { .. } | Shape::Box { .. }) || !old.parts.is_empty()
        {
            return Err(Error::Input(format!("{id} is not one straight body")));
        }
        let (a, b) = old.shape.ends();
        let run = sub(b, a);
        let long = length(run);
        let t = dot(sub(at, a), run) / (long * long);
        if t * long < 0.05 || (1.0 - t) * long < 0.05 {
            return Err(Error::Input(format!(
                "this place is not between the ends of {id}, or too close to one"
            )));
        }
        let middle = add(a, mul(run, t));
        self.touch(&old);
        let mut parts = [
            ([a, middle], [0.0, t * long]),
            ([middle, b], [t * long, long]),
        ]
        .map(|(line, [from, to])| {
            let mut e = old.clone();
            set_ends(&mut e.shape, line);
            let inside = old
                .unseen
                .iter()
                .map(|g| [g[0].max(from) - from, g[1].min(to) - from]);
            e.unseen = inside.filter(|g| g[1] - g[0] > 0.01).collect();
            e
        });
        parts[1].id = self.new_id(old.class, "");
        for e in &mut parts {
            self.measure_again(e);
            let (a, b) = e.shape.ends();
            e.level = self.level(mul(add(a, b), 0.5));
            e.review = self.review(None, why);
        }
        // What was joined to it is joined to the closer part now.
        let [first, second] = &mut parts;
        let near = |e: &Element, o: &Element| {
            let (a, b) = o.shape.ends();
            [a, b]
                .map(|p| off_line(e, p))
                .into_iter()
                .fold(f64::INFINITY, f64::min)
        };
        let ids = [first.id.clone(), second.id.clone()];
        let mut mine = [vec![], vec![]];
        for o in &mut self.elements.elements {
            let second = usize::from(near(second, o) < near(first, o));
            if old.connects.contains(&o.id) {
                mine[second].push(o.id.clone());
            }
            for c in o.connects.iter_mut().filter(|c| **c == ids[0]) {
                c.clone_from(&ids[second]);
            }
        }
        [first.connects, second.connects] = mine;
        let [first, second] = parts;
        self.elements.elements[i] = first;
        self.elements.elements.push(second);
        Ok(ids)
    }

    /// Takes over what the points say about its shape, if they say anything.
    fn measure_again(&self, e: &mut Element) {
        let (a, b) = e.shape.ends();
        let (size, round) = match e.shape {
            Shape::Cylinder { radius, .. } => ([2.0 * radius; 2], true),
            Shape::Box { width, height, .. } => ([width, height], false),
            _ => return,
        };
        let line = if is_backward(a, b) { [b, a] } else { [a, b] };
        let wide = size.map(|s| s * 1.1 + 0.02);
        let Ok(found) = self.measured(line, wide, Some(round), e.class == ItemType::Lighting)
        else {
            return;
        };
        let most = if round {
            0.004 + 0.15 * size[0]
        } else {
            0.01 + 0.3 * size[0].min(size[1])
        };
        let alike = (0..2).all(|i| (found.size[i] - size[i]).abs() < most);
        let as_long = length(sub(found.end, found.start)) > 0.8 * length(sub(b, a));
        if alike && as_long && found.is_round == round {
            let mut new = shaped(e.class, &found.bar, String::new());
            // Points a little beyond its ends belong to what goes on there.
            let (p, q) = new.shape.ends();
            let axis = unit(sub(q, p));
            let limits = line.map(|end| dot(sub(end, p), axis));
            let within = |v: V3| {
                let t = dot(sub(v, p), axis);
                add(
                    p,
                    mul(
                        axis,
                        t.clamp(limits[0].min(limits[1]), limits[0].max(limits[1])),
                    ),
                )
            };
            set_ends(&mut new.shape, [within(p), within(q)]);
            (e.shape, e.fit, e.observed_faces) = (new.shape, new.fit, new.observed_faces);
            e.unseen.clear();
            size_of(e);
        }
    }

    /// Joins two straight things: one that goes on as the other becomes one,
    /// and an elbow goes between two that meet at an angle. Returns the names
    /// of what is there now.
    pub fn join(&mut self, one: &str, other: &str, why: &str) -> Result<Vec<String>> {
        let (i, k) = (self.at(one)?, self.at(other)?);
        let [a, b] = [i, k].map(|i| self.elements.elements[i].clone());
        if i == k {
            return Err(Error::Input("these are the same element".into()));
        }
        self.is_free(&a)?;
        self.is_free(&b)?;
        let (Some(sa), Some(sb)) = (section(&a.shape), section(&b.shape)) else {
            return Err(Error::Input(
                "only straight pipes, ducts and the like can be joined".into(),
            ));
        };
        let alike = sa
            .half()
            .iter()
            .zip(sb.half())
            .all(|(x, y)| (x - y).abs() < 0.005 + 0.15 * x.max(y));
        if !alike || matches!(sa, Section::Round { .. }) != matches!(sb, Section::Round { .. }) {
            return Err(Error::Input(format!(
                "{one} and {other} have different sections, so they stay two"
            )));
        }
        let ends = |e: &Element| {
            let (p, q) = e.shape.ends();
            [p, q]
        };
        let (ea, eb) = (ends(&a), ends(&b));
        // The ends that are close to each other.
        let pairs = [(0, 0), (0, 1), (1, 0), (1, 1)];
        let gap = |(x, y): (usize, usize)| length(sub(ea[x], eb[y]));
        let Some((x, y)) = pairs.into_iter().min_by(|p, q| gap(*p).total_cmp(&gap(*q))) else {
            return Err(unknown(other));
        };
        let (from, to) = (ea[1 - x], eb[1 - y]);
        let (u, v) = (unit(sub(ea[x], from)), unit(sub(to, eb[y])));
        let turn = dot(u, v).clamp(-1.0, 1.0).acos();
        let off = {
            let d = sub(eb[y], ea[x]);
            length(sub(d, mul(u, dot(d, u))))
        };
        if turn < 0.06 && off < 0.03 + 0.2 * sa.half()[0] {
            return self.join_in_line(
                a,
                b,
                [from, to],
                gap((x, y)),
                dot(sub(eb[y], ea[x]), u),
                why,
            );
        }
        if !(0.06..2.7).contains(&turn) {
            return Err(Error::Input(format!("{one} and {other} lie side by side")));
        }
        let (corner, apart) = meeting(ea[x], u, eb[y], v);
        let cut = [dot(sub(corner, ea[x]), u), dot(sub(eb[y], corner), v)];
        let size = 2.0 * sa.half()[0].max(sa.half()[1]);
        if apart > 0.05 + 0.3 * size || cut.iter().any(|c| *c < -0.5 * size) {
            return Err(Error::Input(format!(
                "the lines of {one} and {other} do not meet"
            )));
        }
        // Both tangents have to be of the same length.
        let cut = cut[0]
            .min(cut[1])
            .max(0.55 * size * (turn / 2.0).tan())
            .max(0.02);
        let (start, end) = (sub(corner, mul(u, cut)), add(corner, mul(v, cut)));
        if Arc::new(start, corner, end).is_none()
            || dot(sub(start, from), u) < 0.02
            || dot(sub(to, end), v) < 0.02
        {
            return Err(Error::Input(format!(
                "there is no room for an elbow between {one} and {other}"
            )));
        }
        let shape = Shape::Bend {
            start,
            end,
            corner,
            section: sa,
        };
        let seen = seen_share(&self.work, &self.manifest, &shape)?;
        let id = self.new_id(a.class, "-fitting");
        let elbow = Element {
            id: id.clone(),
            connects: vec![a.id.clone(), b.id.clone()],
            kind: Some("elbow".into()),
            unseen: if seen < 0.5 {
                vec![[0.0, shape.length()]]
            } else {
                vec![]
            },
            shape,
            fit: None,
            observed_faces: None,
            review: self.review(None, why),
            ..a.clone()
        };
        for (i, e, at, p) in [(i, a, x, start), (k, b, y, end)] {
            let mut e = e;
            let mut line = ends(&e);
            let more = length(sub(p, line[1 - at])) - length(sub(line[at], line[1 - at]));
            let long = e.shape.length();
            line[at] = p;
            // What was added has not been measured.
            if at == 0 {
                e.unseen
                    .iter_mut()
                    .flatten()
                    .for_each(|v| *v = (*v + more).max(0.0));
                if more > 0.05 {
                    e.unseen.insert(0, [0.0, more]);
                }
            } else if more > 0.05 {
                e.unseen.push([long, long + more]);
            }
            set_ends(&mut e.shape, line);
            e.connects.push(id.clone());
            self.touch(&e);
            self.elements.elements[i] = e;
        }
        self.touch(&elbow);
        self.elements.elements.push(elbow);
        Ok(vec![one.to_owned(), id, other.to_owned()])
    }

    fn join_in_line(
        &mut self,
        a: Element,
        b: Element,
        [from, to]: [V3; 2],
        gap: f64,
        ahead: f64,
        why: &str,
    ) -> Result<Vec<String>> {
        let mut whole = a.clone();
        set_ends(&mut whole.shape, [from, to]);
        // Where the first one ends and the other one begins.
        let long = a.shape.length();
        let (first, last) = a.shape.ends();
        let turned = length(sub(from, first)) > length(sub(from, last));
        let along = |g: &[f64; 2], turned: bool, long: f64, shift: f64| {
            let [p, q] = if turned {
                [long - g[1], long - g[0]]
            } else {
                *g
            };
            [p + shift, q + shift]
        };
        whole.unseen = a
            .unseen
            .iter()
            .map(|g| along(g, turned, long, 0.0))
            .collect();
        if ahead > 0.0 && gap > 0.05 {
            whole.unseen.push([long, long + ahead]);
        }
        let (first, last) = b.shape.ends();
        let other = length(sub(to, last)) > length(sub(to, first));
        let more = b
            .unseen
            .iter()
            .map(|g| along(g, other, b.shape.length(), long + ahead));
        whole.unseen.extend(more);
        if is_backward(from, to) {
            let long = length(sub(to, from));
            set_ends(&mut whole.shape, [to, from]);
            whole.unseen = whole
                .unseen
                .iter()
                .rev()
                .map(|g| along(g, true, long, 0.0))
                .collect();
        }
        whole
            .connects
            .extend(b.connects.iter().filter(|c| **c != a.id).cloned());
        whole.connects.retain(|c| *c != b.id);
        whole.connects.sort();
        whole.connects.dedup();
        whole.review = self.review(None, why);
        self.touch(&whole);
        self.touch(&b);
        self.elements.elements.retain(|e| e.id != b.id);
        self.renamed(&b.id, &a.id);
        let i = self.at(&a.id)?;
        let id = whole.id.clone();
        self.elements.elements[i] = whole;
        Ok(vec![id])
    }
}

/// The section of something straight.
fn section(shape: &Shape) -> Option<Section> {
    match shape {
        Shape::Cylinder { radius, .. } => Some(Section::Round { radius: *radius }),
        Shape::Box {
            width, height, up, ..
        } => Some(Section::Rect {
            width: *width,
            height: *height,
            up: *up,
        }),
        _ => None,
    }
}

fn set_ends(shape: &mut Shape, line: [V3; 2]) {
    if let Shape::Cylinder { start, end, .. } | Shape::Box { start, end, .. } = shape {
        [*start, *end] = line;
    }
}

/// Where two lines come closest, and how far they are apart there.
fn meeting(p: V3, u: V3, q: V3, v: V3) -> (V3, f64) {
    let d = sub(q, p);
    let c = dot(u, v);
    let den = (1.0 - c * c).max(1e-9);
    let s = (dot(d, u) - c * dot(d, v)) / den;
    let t = (c * dot(d, u) - dot(d, v)) / den;
    let (a, b) = (add(p, mul(u, s)), add(q, mul(v, t)));
    (mul(add(a, b), 0.5), length(sub(a, b)))
}

/// How far a place is from the centerline between the ends.
fn off_line(e: &Element, p: V3) -> f64 {
    let (a, b) = e.shape.ends();
    let run = sub(b, a);
    let t = (dot(sub(p, a), run) / dot(run, run).max(1e-12)).clamp(0.0, 1.0);
    length(sub(p, add(a, mul(run, t))))
}

/// Whether two long things are the same one.
fn same_place(old: &Element, new: &Element) -> bool {
    if section(&old.shape).is_none() {
        return false;
    }
    let ((a, b), (c, d)) = (old.shape.ends(), new.shape.ends());
    let (Some(u), Some(v)) = (direction(a, b), direction(c, d)) else {
        return false;
    };
    let thin = section(&old.shape).map_or(0.0, |s| s.half()[0].min(s.half()[1]));
    length(cross(u, v)) < 0.15 && off_line(old, mul(add(c, d), 0.5)) < (0.5 * thin).max(0.015)
}

fn direction(a: V3, b: V3) -> Option<V3> {
    let d = sub(b, a);
    (length(d) > 1e-6).then(|| unit(d))
}

/// Only pipes have standard sizes, next to the measured one.
fn size_of(e: &mut Element) {
    let Shape::Cylinder { radius, .. } = e.shape else {
        return;
    };
    let piped = matches!(e.class, ItemType::Pipe | ItemType::Conduit | ItemType::Duct);
    let insulated = e.size.as_ref().and_then(|s| s.insulated);
    e.size = piped.then(|| Size {
        measured_od: Some(2.0 * radius),
        nominal: (e.class == ItemType::Pipe)
            .then(|| nominal(2.0 * radius).map(Into::into))
            .flatten(),
        insulated,
        ..Size::default()
    });
}

/// Sorts the points again where elements were changed.
pub fn sort_changed(work: &Path, options: &IngestOptions, progress: &Progress) -> Result<()> {
    let file = {
        let work = WorkFolder::reading(work)?;
        let manifest = work.load_complete()?;
        if manifest.is_sorted() || !work.elements_path().exists() {
            return Ok(());
        }
        ElementsFile::load(&work.elements_path())?
    };
    label_in(
        work,
        file,
        DEFAULT_TOLERANCE_M,
        Some(vec![]),
        options,
        progress,
    )?;
    Ok(())
}

/// Copies the elements, unless there are copies from an earlier change.
fn keep_copies(work: &WorkFolder) -> Result<()> {
    let paths = [work.elements_path(), work.unclear_path()];
    for (path, copy) in paths.iter().zip(earlier(work.root())) {
        if path.exists() && !copy.exists() {
            fs::copy(path, copy).context(|| "cannot keep the earlier elements".into())?;
        }
    }
    Ok(())
}

/// Keeps the elements as they are now, so that whatever follows can be taken
/// back.
pub fn keep_earlier(work: &Path) -> Result<()> {
    keep_copies(&WorkFolder::existing(work)?)
}

/// Boxes that a review has finished since the last search.
pub fn finished(work: &Path) -> Vec<Region> {
    let text = fs::read(work.join(FINISHED)).unwrap_or_default();
    let all: Vec<String> = serde_json::from_slice(&text).unwrap_or_default();
    all.iter().filter_map(|r| r.parse().ok()).collect()
}

/// Remembers that a box is finished.
pub fn add_finished(work: &Path, region: &Region) -> Result<()> {
    let all = finished(work).into_iter().chain([*region]);
    let all: Vec<String> = all.map(|r| r.to_string()).collect();
    let text = serde_json::to_vec(&all).unwrap_or_default();
    let new = work.join("reviewed.part");
    fs::write(&new, text)
        .and_then(|()| fs::rename(&new, work.join(FINISHED)))
        .context(|| "cannot remember what was reviewed".into())
}

/// Lets the next review look at everything again.
pub fn forget_finished(work: &Path) -> Result<()> {
    remove(&work.join(FINISHED))
}

fn remove(path: &Path) -> Result<()> {
    if path.exists() {
        fs::remove_file(path).context(|| "cannot delete an old copy".into())?;
    }
    Ok(())
}

fn earlier(work: &Path) -> [PathBuf; 2] {
    EARLIER.map(|name| work.join(name))
}

/// Whether there is a review that can be taken back.
pub fn can_undo(work: &Path) -> bool {
    earlier(work)[0].exists()
}

/// Goes back to the elements from before the review, except for what a person
/// has decided since.
pub fn undo_review(work: &Path, options: &IngestOptions, progress: &Progress) -> Result<()> {
    if !can_undo(work) {
        return Err(Error::Input("there is no review to take back".into()));
    }
    let mut file = ElementsFile::load(&earlier(work)[0])?;
    {
        let work = WorkFolder::existing(work)?;
        let manifest = work.load_complete()?;
        let [now, _] = load_both(&work, &manifest)?;
        let mut keep = now.elements;
        keep.retain(Element::is_checked);
        let removed = removed(&work, &manifest)?;
        file = file.relative_to(manifest.origin_shift);
        merge(&mut file.elements, keep, &removed);
        let copy = &earlier(work.root())[1];
        if copy.exists() {
            let mut open = ElementsFile::load(copy)?.relative_to(manifest.origin_shift);
            let decided: Vec<&Element> = file.elements.iter().filter(|e| e.is_checked()).collect();
            respect(&mut open.elements, &decided, &removed);
            open.save(&work.unclear_path())?;
        }
    }
    let changed = differences(work, &file)?;
    label_in(
        work,
        file,
        DEFAULT_TOLERANCE_M,
        Some(changed),
        options,
        progress,
    )?;
    forget_earlier(work)
}

/// Puts what a person has decided into earlier elements.
fn merge(all: &mut Vec<Element>, mut decided: Vec<Element>, removed: &[Element]) {
    let known: Vec<&Element> = decided.iter().collect();
    respect(all, &known, removed);
    let taken: HashSet<&str> = all.iter().map(|e| e.id.as_str()).collect();
    let mut same: Vec<Element> = decided
        .extract_if(.., |e| taken.contains(e.id.as_str()))
        .collect();
    all.extend(decided);
    rename(&mut same, all);
    all.extend(same);
    let ids: HashSet<String> = all.iter().map(|e| e.id.clone()).collect();
    for e in all {
        e.connects.retain(|id| ids.contains(id));
        e.host = e.host.take().filter(|id| ids.contains(id));
    }
}

/// Boxes around everything that is different in another file.
fn differences(work: &Path, other: &ElementsFile) -> Result<Vec<(V3, V3)>> {
    let work = WorkFolder::reading(work)?;
    let manifest = work.load_complete()?;
    let now = ElementsFile::load(&work.elements_path())?.relative_to(manifest.origin_shift);
    let other = other.clone().relative_to(manifest.origin_shift);
    let by_id = |f: &ElementsFile| -> HashMap<String, Element> {
        f.elements
            .iter()
            .map(|e| (e.id.clone(), e.clone()))
            .collect()
    };
    let (a, b) = (by_id(&now), by_id(&other));
    let differ = |x: &Element, y: Option<&Element>| {
        y.is_none_or(|y| x.shape != y.shape || x.class != y.class || x.parts != y.parts)
    };
    let one = a.values().filter(|e| differ(e, b.get(&e.id)));
    let two = b.values().filter(|e| differ(e, a.get(&e.id)));
    Ok(one
        .chain(two)
        .flat_map(|e| e.bodies().map(around))
        .collect())
}

/// Accepts the changes of a review for good.
pub fn forget_earlier(work: &Path) -> Result<()> {
    for path in earlier(work) {
        remove(&path)?;
    }
    forget_finished(work)
}
