//! The tools that change results, used on a generated floor as a review does.
#![allow(clippy::unwrap_used)]

#[path = "../../s2p-core/tests/common/mod.rs"]
mod common;

use common::{options, prepared};
use s2p_ai::tools::Toolbox;
use s2p_core::analyze::analyze;
use s2p_core::checks::{bounds, checks, sort, Check, Order};
use s2p_core::edit::{add_finished, can_undo, finished, load_both, Editor};
use s2p_core::elements::{Element, ElementsFile, Shape};
use s2p_core::items::ItemType;
use s2p_core::look::open_to_look;
use s2p_core::progress::Progress;
use s2p_core::region::Region;
use s2p_core::synth::{BuildingKind, SynthOptions};
use s2p_core::verify::verify;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

type V3 = [f64; 3];

struct Floor {
    work: PathBuf,
    truth: ElementsFile,
}

impl Floor {
    fn all(&self) -> Vec<Element> {
        let file = ElementsFile::load(&self.work.join("elements.json")).unwrap();
        file.relative_to(self.truth.origin_shift).elements
    }

    fn call(&self, name: &str, with: Value) -> Result<String, String> {
        let mut tools = Toolbox::new(self.work.clone(), "Test");
        tools.call(name, &with).map(|r| r.text)
    }

    /// What is there after a change and was not before, and what is gone.
    fn change(&self, name: &str, with: Value) -> (Vec<Element>, Vec<Element>) {
        let before = self.all();
        self.call(name, with).unwrap();
        let after = self.all();
        let not_in = |a: &[Element], b: &[Element]| -> Vec<Element> {
            let there = |e: &&Element| !b.iter().any(|o| o.id == e.id);
            a.iter().filter(there).cloned().collect()
        };
        (not_in(&after, &before), not_in(&before, &after))
    }
}

fn length(e: &Element) -> f64 {
    e.shape.length()
}

fn between(a: V3, b: V3, t: f64) -> V3 {
    [0, 1, 2].map(|i| a[i] + (b[i] - a[i]) * t)
}

fn far(a: V3, b: V3) -> f64 {
    (0..3).map(|i| (a[i] - b[i]).powi(2)).sum::<f64>().sqrt()
}

fn radius(e: &Element) -> f64 {
    match e.shape {
        Shape::Cylinder { radius, .. } => radius,
        _ => 0.0,
    }
}

/// The longest one of a type for which something holds.
fn longest(all: &[Element], class: ItemType, holds: impl Fn(&Element) -> bool) -> Element {
    let list = all.iter().filter(|e| e.class == class && holds(e));
    list.max_by(|a, b| length(a).total_cmp(&length(b)))
        .unwrap()
        .clone()
}

fn floor(name: &str, seed: u64) -> Floor {
    let o = SynthOptions {
        building: BuildingKind::Services,
        scans: 5,
        points: 12_000_000,
        seed,
        noise_m: 0.001,
        ..SynthOptions::default()
    };
    let (work, truth) = prepared(name, &o, 0);
    analyze(&work, &options(0), &Progress::new()).unwrap();
    Floor { work, truth }
}

#[test]
fn changes_are_measured_and_can_be_taken_back() {
    let floor = floor("tools", 1);
    let start = std::fs::read_to_string(floor.work.join("elements.json")).unwrap();
    assert!(!can_undo(&floor.work));
    assert!(floor.call("undo_review", json!({})).is_err());

    lines(&floor);
    corners(&floor);
    caps(&floor);
    objects(&floor);
    lamps(&floor);
    only_in_its_area(&floor);
    questions(&floor);

    // Searching again within a review does not lose the way back.
    let all = floor.all();
    let run = longest(&all, ItemType::Conduit, |_| true);
    let (a, b) = run.shape.ends();
    let middle = between(a, b, 0.5);
    let low = middle.map(|v| v - 0.7);
    let high = middle.map(|v| v + 0.7);
    floor
        .call(
            "search",
            json!({"low": low, "high": high, "what": "under_ceiling"}),
        )
        .unwrap();
    assert!(can_undo(&floor.work));

    let region: Region = "0,0,0,2,2,2".parse().unwrap();
    add_finished(&floor.work, &region).unwrap();
    assert_eq!(finished(&floor.work).len(), 1);
    floor.call("sort_points", json!({})).unwrap();
    floor.call("undo_review", json!({})).unwrap();
    assert_eq!(
        std::fs::read_to_string(floor.work.join("elements.json")).unwrap(),
        start
    );
    assert!(!can_undo(&floor.work) && finished(&floor.work).is_empty());
}

/// Take out and add again, cut and join.
fn lines(floor: &Floor) {
    let straight = |e: &Element| !e.is_fitting() && e.connects.is_empty();
    let old = longest(&floor.all(), ItemType::Conduit, straight);
    let (a, b) = old.shape.ends();
    let (new, gone) = floor.change("remove", json!({"names": [old.id], "reason": "test"}));
    assert!(new.is_empty() && gone.len() == 1);

    // Roughly where it was, and a little too short.
    let given = json!({
        "start": between(a, b, 0.02), "end": between(a, b, 0.98), "width": 2.0 * radius(&old) + 0.02,
        "type": "conduit", "kind": "feeder", "shape": "round", "sure": 0.9, "reason": "test",
    });
    let (new, _) = floor.change("add_run", given.clone());
    let [added] = &new[..] else { panic!("{new:?}") };
    assert_eq!(
        (added.class, added.kind.as_deref()),
        (ItemType::Conduit, Some("feeder"))
    );
    assert!(
        (radius(added) - radius(&old)).abs() < 0.0025,
        "{} {}",
        radius(added),
        radius(&old)
    );
    assert_eq!(added.review.as_ref().map(|r| r.by.as_str()), Some("Test"));
    let twice = floor.call("add_run", given).unwrap_err();
    assert!(twice.contains("there already"), "{twice}");
    // Nothing is made up where the scan shows nothing.
    let empty = json!({
        "start": [a[0], a[1], a[2] - 0.6], "end": [b[0], b[1], b[2] - 0.6], "width": 0.05,
        "type": "pipe", "sure": 0.9, "reason": "test",
    });
    assert!(floor.call("add_run", empty).is_err());

    let (a, b) = added.shape.ends();
    let cut = json!({"name": added.id, "at": between(a, b, 0.4), "reason": "test"});
    let (parts, gone) = floor.change("split", cut);
    let whole = parts.iter().map(length).sum::<f64>();
    // One of the parts may keep the name.
    let kept = floor
        .all()
        .iter()
        .filter(|e| e.id == added.id)
        .map(length)
        .sum::<f64>();
    assert!((whole + kept - length(added)).abs() < 0.1, "{whole} {kept}");
    let mut names: Vec<String> = parts.iter().map(|e| e.id.clone()).collect();
    if gone.is_empty() {
        names.push(added.id.clone());
    }
    assert_eq!(names.len(), 2);
    let join = json!({"first": names[0], "second": names[1], "reason": "test"});
    floor.call("join", join).unwrap();
    let all = floor.all();
    let near = |e: &&Element| e.class == ItemType::Conduit && far(e.shape.ends().0, a) < 0.05;
    let joined = all
        .iter()
        .filter(near)
        .max_by(|a, b| length(a).total_cmp(&length(b)))
        .unwrap();
    assert!((length(joined) - length(added)).abs() < 0.05);
}

/// A line with elbows is changed as a whole, and an elbow can be made again.
fn corners(floor: &Floor) {
    let all = floor.all();
    let elbow = all.iter().find(|e| {
        let round = [ItemType::Pipe, ItemType::Duct].contains(&e.class);
        round && matches!(e.shape, Shape::Bend { .. }) && e.connects.len() == 2
    });
    let elbow = elbow.unwrap().clone();
    let count = |class: ItemType| floor.all().iter().filter(|e| e.class == class).count();
    let (from, to) = (elbow.class, ItemType::Conduit);
    let before = count(to);
    let line = |names: &[String], to: &str| {
        json!({
            "names": names, "type": to, "sure": 0.8, "whole_line": true, "reason": "test",
        })
    };
    let (new, gone) = floor.change("set_type", line(&elbow.connects[..1], to.id()));
    assert!(
        gone.len() >= 3 && new.len() == gone.len(),
        "{} {}",
        gone.len(),
        new.len()
    );
    assert_eq!(count(to), before + new.len());
    assert!(new
        .iter()
        .all(|e| e.review.as_ref().unwrap().was.as_deref() == Some(from.id())));
    let one = new.iter().find(|e| !e.is_fitting()).unwrap();
    floor
        .call("set_type", line(std::slice::from_ref(&one.id), from.id()))
        .unwrap();
    assert_eq!(count(to), before);

    let all = floor.all();
    let same = |e: &&Element| e.is_fitting() && far(e.shape.ends().0, elbow.shape.ends().0) < 0.01;
    let elbow = all.iter().find(same).unwrap().clone();
    floor
        .call("remove", json!({"names": [elbow.id], "reason": "test"}))
        .unwrap();
    let [first, second] = &elbow.connects[..] else {
        panic!()
    };
    let join = json!({"first": first, "second": second, "reason": "test"});
    let (new, _) = floor.change("join", join);
    let again = new.iter().find(|e| e.is_fitting()).unwrap();
    assert!(far(again.shape.ends().0, elbow.shape.ends().0) < 0.05);
}

/// A cap that was missed becomes a part of its column.
fn caps(floor: &Floor) {
    let all = floor.all();
    let Some(column) = all
        .iter()
        .find(|e| e.class == ItemType::Column && !e.parts.is_empty())
    else {
        panic!("no column with a cap");
    };
    let path = floor.work.join("elements.json");
    let mut file = ElementsFile::load(&path).unwrap();
    for e in file.elements.iter_mut().filter(|e| e.id == column.id) {
        e.parts.clear();
    }
    file.save(&path).unwrap();
    let cap = &column.parts[0];
    let (a, b) = cap.ends();
    let half = cap.reach() + 0.05;
    let low = [
        a[0].min(b[0]) - half,
        a[1].min(b[1]) - half,
        a[2].min(b[2]) - 0.03,
    ];
    let high = [
        a[0].max(b[0]) + half,
        a[1].max(b[1]) + half,
        a[2].max(b[2]) + 0.03,
    ];
    let given = json!({"low": low, "high": high, "type": "column", "sure": 0.9, "reason": "test"});
    let (new, gone) = floor.change("add_object", given);
    assert!(new.is_empty() && gone.is_empty(), "{new:?}");
    let all = floor.all();
    let again = all.iter().find(|e| e.id == column.id).unwrap();
    assert_eq!(again.parts.len(), 1);
}

/// Equipment gets the size of its points, whatever box was given.
fn objects(floor: &Floor) {
    let known =
        |e: &&Element| e.class == ItemType::Equipment && e.kind.as_deref() == Some("cabinet");
    let cabinet = floor
        .truth
        .elements
        .iter()
        .find(known)
        .expect("a cabinet")
        .clone();
    let Shape::Box {
        start,
        end,
        width,
        height,
        ..
    } = cabinet.shape
    else {
        panic!("not a box");
    };
    // The search has found it, too.
    let all = floor.all();
    let own = all.iter().filter(|e| {
        let (a, b) = e.shape.ends();
        e.class == ItemType::Equipment && far(between(a, b, 0.5), between(start, end, 0.5)) < 0.3
    });
    let own: Vec<&str> = own.map(|e| e.id.as_str()).collect();
    if !own.is_empty() {
        let taken = json!({"names": own, "reason": "test"});
        floor.call("remove", taken).unwrap();
    }
    let half = [width / 2.0 + 0.12, height / 2.0 + 0.12];
    let given = json!({
        "low": [start[0] - half[0], start[1] - half[1], start[2] + 0.03],
        "high": [start[0] + half[0], start[1] + half[1], end[2] + 0.15],
        "type": "equipment", "kind": "cabinet", "sure": 0.6, "reason": "test",
    });
    let (new, _) = floor.change("add_object", given);
    let [e] = &new[..] else { panic!("{new:?}") };
    assert!(e.needs_check(), "it is not sure");
    let Shape::Box {
        width: w,
        height: h,
        end: top,
        ..
    } = e.shape
    else {
        panic!("not a box");
    };
    let sizes = |a: f64, b: f64| [a.min(b), a.max(b)];
    let (found, there) = (sizes(w, h), sizes(width, height));
    assert!(
        (0..2).all(|i| (found[i] - there[i]).abs() < 0.04),
        "{found:?} {there:?}"
    );
    assert!((top[2].max(end[2]) - end[2]).abs() < 0.04);
}

/// A light that is added as a box lies along its length, like those found.
fn lamps(floor: &Floor) {
    let lies = |e: &Element| {
        let (a, b) = e.shape.ends();
        (a[2] - b[2]).abs() < 0.01 && (a[0] - b[0]).abs().min((a[1] - b[1]).abs()) < 0.02
    };
    let lamp = longest(&floor.all(), ItemType::Lighting, lies);
    let (a, b) = lamp.shape.ends();
    let Shape::Box { width, height, .. } = lamp.shape else {
        panic!("not a box");
    };
    let remove = json!({"names": [lamp.id], "reason": "test"});
    let (_, gone) = floor.change("remove", remove);
    assert_eq!(gone.len(), 1);
    let along = usize::from((a[1] - b[1]).abs() > (a[0] - b[0]).abs());
    let half = [0, 1, 2].map(|i| match i {
        2 => height / 2.0,
        i if i == along => 0.0,
        _ => width / 2.0,
    });
    let low = [0, 1, 2].map(|i| a[i].min(b[i]) - half[i] - 0.02);
    let high = [0, 1, 2].map(|i| a[i].max(b[i]) + half[i] + 0.02);
    let given =
        json!({"low": low, "high": high, "type": "lighting", "sure": 0.9, "reason": "test"});
    let (new, _) = floor.change("add_object", given);
    let [e] = &new[..] else { panic!("{new:?}") };
    let (p, q) = e.shape.ends();
    let ends = far(p, a).max(far(q, b)).min(far(p, b).max(far(q, a)));
    assert!(lies(e) && ends < 0.06, "{:?} {:?}", e.shape, lamp.shape);
}

fn only_in_its_area(floor: &Floor) {
    let e = longest(&floor.all(), ItemType::Duct, |_| true);
    let (a, b) = e.shape.ends();
    let m = between(a, b, 0.5);
    let area: Region = format!(
        "{},{},{},{},{},{}",
        m[0] + 50.0,
        m[1],
        m[2],
        m[0] + 52.0,
        m[1] + 2.0,
        m[2] + 2.0
    )
    .parse()
    .unwrap();
    let mut tools = Toolbox::new(floor.work.clone(), "Test")
        .only_in(Some(area))
        .at_most(Some(1));
    let remove = json!({"names": [e.id], "reason": "test"});
    assert!(tools.call("remove", &remove).is_err());
    let text = tools.call("overview", &json!({})).err().unwrap();
    assert!(text.contains("limit"), "{text}");
    assert!(floor.all().iter().any(|o| o.id == e.id));
}

fn list_of(floor: &Floor) -> Vec<Check> {
    let (work, manifest) = open_to_look(&floor.work).unwrap();
    let [file, unclear] = load_both(&work, &manifest).unwrap();
    let mut list = checks(&file, &unclear);
    sort(&mut list, &file, Order::Near);
    list
}

/// A program asks a person about what it could not settle.
fn questions(floor: &Floor) {
    let e = longest(&floor.all(), ItemType::Pipe, |_| true);
    let ask = "Is this a drain or a conduit?";
    let with = json!({"names": [e.id], "sure": 0.4, "ask": ask, "or": ["conduit", "pipe", "duct"]});
    floor.call("confirm", with).unwrap();
    let lamp = longest(&floor.all(), ItemType::Lighting, |_| true);
    let changes = json!({"changes": [
        {"do": "ask", "names": [lamp.id], "ask": "Is this a light?", "reason": "it is dark"},
        {"do": "ask", "names": [lamp.id], "ask": " ", "reason": "no words"},
        {"do": "ask", "names": ["pipe-999999"], "ask": "Which?", "reason": "not there"},
    ]});
    let said = floor.call("apply", changes).unwrap();
    assert_eq!(said.matches("NOT DONE").count(), 2, "{said}");
    let list = list_of(floor);
    let asked: Vec<&Check> = list.iter().filter(|c| c.is_asked()).collect();
    assert_eq!(asked.len(), 2);
    // They come first.
    assert!(list[0].is_asked() && list[1].is_asked());
    let c = asked.iter().find(|c| c.ids[0] == e.id).unwrap();
    assert_eq!(c.question.as_deref(), Some(ask));
    assert_eq!(c.options, [ItemType::Conduit, ItemType::Duct]);
    assert_eq!(c.by.as_deref(), Some("Test"));
    let (low, high) = bounds(&e);
    assert!((0..3).all(|i| c.low[i] <= low[i] && c.high[i] >= high[i]));
    let lines = floor.call(
        "list_elements",
        json!({"low": low, "high": high.map(|v| v + 0.01)}),
    );
    assert!(lines.unwrap().contains(ask));
}

/// What can be seen but not measured is asked about as a place.
#[test]
fn places_without_a_measure_are_asked_about() {
    let floor = floor("places", 4);
    let person = || Editor::for_person(&floor.work, &options(0)).unwrap();
    let column = longest(&floor.all(), ItemType::Column, |_| true);
    let (low, high) = bounds(&column);
    // Beside it, over the floor, where nothing is.
    let low = [high[0] + 0.3, low[1], low[2] + 1.0];
    let high = [low[0] + 1.2, low[1] + 0.05, low[2] + 0.04];
    let ask = "Is this a railing? I see only one end.";
    let with =
        json!({"low": low, "high": high, "ask": ask, "or": ["railing", "pipe"], "reason": "thin"});
    floor.call("ask_at", with.clone()).unwrap();
    assert!(floor.call("ask_at", with.clone()).is_err(), "only once");
    let place = |floor: &Floor| {
        let list = list_of(floor);
        list.into_iter()
            .find(|c| c.question.as_deref() == Some(ask))
    };
    let c = place(&floor).unwrap();
    assert!(c.is_unmeasured() && c.is_unclear() && c.kind.is_none());
    assert_eq!(c.options, [ItemType::Railing, ItemType::Pipe]);
    let around = |a: f64, b: f64| (-1e-6..0.05).contains(&(a - b));
    assert!((0..3).all(|i| around(low[i], c.low[i]) && around(c.high[i], high[i])));
    // A program cannot turn its guess into an element.
    let make = json!({"names": c.ids, "type": "railing", "sure": 0.9, "reason": "x"});
    assert!(floor.call("set_type", make).is_err());
    // It is no part of the model, and a search does not lose it.
    assert!(floor.all().iter().all(|e| e.id != c.ids[0]));
    let search = json!({"low": low.map(|v| v - 0.5), "high": high.map(|v| v + 0.5), "what": "under_ceiling"});
    floor.call("search", search).unwrap();
    assert!(place(&floor).is_some());

    let mut e = person();
    let made = e
        .set_type(&c.ids[0], ItemType::Pipe, None, 1.0, true, "")
        .unwrap();
    let change = e.save().unwrap();
    assert!(place(&floor).is_none());
    let all = floor.all();
    let e = all.iter().find(|e| e.id == made[0]).unwrap();
    assert!(e.is_checked() && !e.needs_check());
    let Shape::Cylinder { radius, .. } = e.shape else {
        panic!("{:?}", e.shape);
    };
    assert!((radius - 0.02).abs() < 1e-6 && (length(e) - 1.2).abs() < 1e-6);
    assert_eq!(e.fit.unwrap().inliers, 0);
    assert_eq!(e.unseen, [[0.0, length(e)]], "all of it is inferred");
    let mut e = person();
    e.take_back(&change);
    e.save().unwrap();
    let back = place(&floor).unwrap();
    // Taken out, it is not asked about again.
    let mut e = person();
    e.remove(&back.ids[0]).unwrap();
    e.save().unwrap();
    assert!(place(&floor).is_none());
    let said = floor.call("ask_at", with).unwrap_err();
    assert!(said.contains("a person has taken out"), "{said}");
}

/// What a person decides is not changed by a program, by a new search or by
/// taking back a review.
#[test]
fn a_person_has_the_last_word() {
    let floor = floor("person", 3);
    let whole = |floor: &Floor| ElementsFile::load(&floor.work.join("elements.json")).unwrap();
    let person = || Editor::for_person(&floor.work, &options(0)).unwrap();
    let start = whole(&floor);
    let all = floor.all();
    let sort_all = |all: &mut ElementsFile| all.elements.sort_by(|a, b| a.id.cmp(&b.id));

    let kept = longest(&all, ItemType::Duct, |_| true);
    let other = longest(&all, ItemType::Pipe, |_| true);
    let gone = longest(&all, ItemType::Conduit, |_| true);
    let mut e = person();
    e.confirm(std::slice::from_ref(&kept.id)).unwrap();
    let first = e.save().unwrap();
    let mut e = person();
    let new = e
        .set_type(
            &other.id,
            ItemType::Conduit,
            Some("test"),
            1.0,
            false,
            "seen",
        )
        .unwrap();
    let second = e.save().unwrap();
    let mut e = person();
    e.remove(&gone.id).unwrap();
    let third = e.save().unwrap();
    assert!(!can_undo(&floor.work), "a person takes back single steps");
    let decided = |all: &[Element]| {
        let find = |class: ItemType, like: &Element| {
            all.iter()
                .filter(|e| e.class == class && e.shape == like.shape)
                .count()
        };
        let near = |e: &&Element| {
            let (a, b) = gone.shape.ends();
            let (c, d) = e.shape.ends();
            far(between(a, b, 0.5), between(c, d, 0.5)) < 0.02 && length(e) > 0.5 * length(&gone)
        };
        assert_eq!(find(ItemType::Duct, &kept), 1);
        assert_eq!(find(ItemType::Conduit, &other), 1);
        assert_eq!(find(ItemType::Pipe, &other), 0);
        assert_eq!(all.iter().filter(near).count(), 0);
        assert_eq!(all.iter().filter(|e| e.is_checked()).count(), 2);
        let ids: std::collections::HashSet<_> = all.iter().map(|e| &e.id).collect();
        assert_eq!(ids.len(), all.len(), "a name is there twice");
    };
    decided(&floor.all());

    // A program is told to leave them.
    for (name, with) in [
        ("remove", json!({"names": [kept.id], "reason": "x"})),
        ("confirm", json!({"names": new, "sure": 0.2})),
        (
            "ask",
            json!({"names": new, "ask": "What is it?", "reason": "x"}),
        ),
        (
            "set_type",
            json!({"names": new, "type": "pipe", "sure": 1.0, "reason": "x"}),
        ),
    ] {
        let e = floor.call(name, with).unwrap_err();
        assert!(e.contains("a person has decided"), "{name}: {e}");
    }
    let (a, b) = gone.shape.ends();
    let again = json!({
        "start": a, "end": b, "width": 0.08, "type": "conduit", "sure": 1.0, "reason": "x"
    });
    let e = floor.call("add_run", again).unwrap_err();
    assert!(e.contains("taken out"), "{e}");

    // Nor does it change with the review, if that is taken back.
    let light = longest(&floor.all(), ItemType::Lighting, |_| true);
    let remove = json!({"names": [light.id], "reason": "x"});
    floor.call("remove", remove).unwrap();
    let mut e = person();
    let hanger = longest(&floor.all(), ItemType::Hanger, |_| true);
    e.confirm(std::slice::from_ref(&hanger.id)).unwrap();
    let fourth = e.save().unwrap();
    floor.call("undo_review", json!({})).unwrap();
    let now = floor.all();
    assert!(now.iter().any(|e| e.id == light.id));
    assert!(now.iter().any(|e| e.id == hanger.id && e.is_checked()));
    let mut e = person();
    e.take_back(&fourth);
    e.save().unwrap();
    decided(&floor.all());

    // And a new search of everything, or of a part, finds the rest again.
    analyze(&floor.work, &options(0), &Progress::new()).unwrap();
    let found = floor.all();
    decided(&found);
    assert!(
        found.len().abs_diff(all.len()) < 3,
        "{} {}",
        found.len(),
        all.len()
    );
    let m = between(a, b, 0.5);
    let here = json!({
        "low": m.map(|v| v - 2.0), "high": m.map(|v| v + 2.0), "what": "under_ceiling"
    });
    floor.call("search", here).unwrap();
    decided(&floor.all());
    floor.call("undo_review", json!({})).unwrap();
    verify(&floor.work, &Progress::new()).unwrap();

    // One step after the other is taken back.
    for change in [third, second, first] {
        let mut e = person();
        e.take_back(&change);
        e.save().unwrap();
    }
    analyze(&floor.work, &options(0), &Progress::new()).unwrap();
    let [mut before, mut after] = [start, whole(&floor)];
    sort_all(&mut before);
    sort_all(&mut after);
    assert_eq!(before.elements, after.elements);
}

#[test]
fn a_folder_without_results_is_told_plainly() {
    let mut tools = Toolbox::new(Path::new("no-such-folder").into(), "Test");
    assert!(tools.call("overview", &json!({})).is_err());
}
