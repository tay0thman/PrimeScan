//! Valves, flanges and machines, added as a review does it: somebody points
//! roughly at the right places, and the tool measures.
#![allow(clippy::unwrap_used)]

#[path = "../../s2p-core/tests/common/mod.rs"]
mod common;

use common::{for_seeds, options, prepared};
use s2p_ai::tools::Toolbox;
use s2p_core::analyze::analyze;
use s2p_core::elements::{Basis, DetailBody, Element, ElementsFile, Shape};
use s2p_core::items::ItemType;
use s2p_core::look::open_to_look;
use s2p_core::parts::{bumps, score_parts, share_on, PartScore};
use s2p_core::progress::Progress;
use s2p_core::region::Region;
use s2p_core::synth::{BuildingKind, SynthOptions};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

type V3 = [f64; 3];

fn far(a: V3, b: V3) -> f64 {
    (0..3).map(|i| (a[i] - b[i]).powi(2)).sum::<f64>().sqrt()
}

fn middle(s: &Shape) -> V3 {
    let (a, b) = s.ends();
    [0, 1, 2].map(|i| (a[i] + b[i]) / 2.0)
}

fn off_line(e: &Element, p: V3) -> f64 {
    let (a, b) = e.shape.ends();
    let run = [0, 1, 2].map(|i| b[i] - a[i]);
    let long: f64 = run.iter().map(|v| v * v).sum();
    let t = (0..3).map(|i| (p[i] - a[i]) * run[i]).sum::<f64>() / long;
    // It may be a little past an end.
    let t = t.clamp(-0.3 / long.sqrt(), 1.0 + 0.3 / long.sqrt());
    far(p, [0, 1, 2].map(|i| a[i] + run[i] * t))
}

fn made(building: BuildingKind, seed: u64) -> SynthOptions {
    SynthOptions {
        building,
        scans: 5,
        points: 20_000_000,
        seed,
        noise_m: [0.001, 0.002][(seed % 2) as usize],
        detailed: true,
        ..SynthOptions::default()
    }
}

fn load(work: &Path, truth: &ElementsFile) -> ElementsFile {
    let file = ElementsFile::load(&work.join("elements.json")).unwrap();
    file.relative_to(truth.origin_shift)
}

fn floor(name: &str, building: BuildingKind, seed: u64) -> (PathBuf, ElementsFile) {
    let name = format!("{name}_{seed}");
    // Takes the same one again, to try something on it quickly.
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(&name);
    let work = dir.join("work");
    if std::env::var("S2P_AGAIN").is_ok() && work.join("elements.json").exists() {
        let _ = Toolbox::new(work.clone(), "Test").call("undo_review", &json!({}));
        let truth = ElementsFile::load(&s2p_core::synth::truth_path(&dir.join("in.e57")));
        return (work, truth.unwrap());
    }
    let (work, truth) = prepared(&name, &made(building, seed), 6);
    analyze(&work, &options(6), &Progress::new()).unwrap();
    (work, truth)
}

fn call(work: &Path, with: Value) -> Result<String, String> {
    let mut tools = Toolbox::new(work.to_path_buf(), "Test");
    tools.call("add_detail", &with).map(|r| r.text)
}

fn sum(all: &mut Vec<PartScore>, one: Vec<PartScore>) {
    for s in one {
        if let Some(a) = all.iter_mut().find(|a| a.what == s.what) {
            a.there += s.there;
            a.found += s.found;
            a.said += s.said;
            a.right += s.right;
        } else {
            all.push(s);
        }
    }
}

/// Points at what can be seen, up to 2 cm beside it.
fn valves(name: &str, seeds: std::ops::Range<u64>) -> (Vec<PartScore>, [usize; 3]) {
    let all = Mutex::new((vec![], [0; 3]));
    for_seeds(seeds, |seed| {
        let (work, truth) = floor(name, BuildingKind::Room, seed);
        let start = load(&work, &truth);
        let region: Region = "10,10,3,30,30,8".parse().unwrap();
        // Nobody can change anything while it is open.
        let hints = {
            let (folder, manifest) = open_to_look(&work).unwrap();
            bumps(&folder, &manifest, &region, &start.elements).unwrap()
        };
        let shows = |b: &DetailBody| b.basis == Basis::Measured;
        let (mut there, mut hinted) = (0, 0);
        let mut real: Vec<V3> = vec![];
        for e in &truth.elements {
            let Some(d) = &e.detail else { continue };
            if d.replaces {
                continue;
            }
            for (i, b) in d.bodies.iter().enumerate() {
                let next = d.bodies.get(i + 1).map(|b| b.role.as_str());
                let of_valve = b.role == "flange"
                    && (next == Some("valve") || i > 0 && d.bodies[i - 1].role == "valve");
                if of_valve || !["valve", "flange"].contains(&b.role.as_str()) {
                    continue;
                }
                let m = middle(&b.shape);
                real.push(m);
                if !shows(b) {
                    continue;
                }
                there += 1;
                let hit = hints.iter().any(|h| far(h.middle, m) < 0.1);
                hinted += usize::from(hit);
                let round = |e: &Element| matches!(e.shape, Shape::Cylinder { .. });
                let runs = [ItemType::Pipe, ItemType::Conduit];
                let near =
                    |e: &&Element| runs.contains(&e.class) && round(e) && off_line(e, m) < 0.03;
                let mut now = load(&work, &truth);
                if !now.elements.iter().any(|e| near(&e)) {
                    // The search missed the pipe, so it is added first.
                    let ((a, b), wide) = (e.shape.ends(), 2.0 * e.shape.reach() + 0.03);
                    let with = json!({"start": a, "end": b, "width": wide, "shape": "round", "type": "pipe", "sure": 1.0, "reason": "test"});
                    let mut tools = Toolbox::new(work.clone(), "Test");
                    while let Err(text) = tools.call("add_run", &with) {
                        // Taken for something else, which a review corrects.
                        let Some((other, _)) = text.split_once(" is there already") else {
                            println!("{seed}: pipe at {m:.2?} not added: {text}");
                            break;
                        };
                        let with = json!({"names": [other], "reason": "it is a pipe"});
                        tools.call("remove", &with).unwrap();
                    }
                    now = load(&work, &truth);
                }
                let Some(pipe) = now.elements.iter().find(near) else {
                    println!("{seed}: no pipe at {m:.2?}, hint {hit}");
                    continue;
                };
                let jitter =
                    |k: usize| ((seed as usize * 7 + i * 5 + k * 3) % 5) as f64 * 0.01 - 0.02;
                let at = [0, 1, 2].map(|k| m[k] + jitter(k));
                let with = json!({"name": pipe.id, "part": b.role, "at": at, "reason": "test"});
                if let Err(text) = call(&work, with) {
                    println!("{seed}: {} at {m:.2?} refused, hint {hit}: {text}", b.role);
                }
            }
        }
        let wrong = |h: &&s2p_core::parts::Bump| !real.iter().any(|m| far(h.middle, *m) < 0.15);
        let wrong = hints.iter().filter(wrong).count();
        let found = load(&work, &truth);
        for t in truth.elements.iter().flat_map(|e| e.detail.iter()) {
            for b in t.bodies.iter().filter(|b| shows(b) && !t.replaces) {
                let m = middle(&b.shape);
                let all = found.elements.iter().flat_map(|e| e.detail.iter());
                let near = (all.filter(|d| !d.replaces).flat_map(|d| &d.bodies))
                    .filter(|f| f.role == b.role)
                    .min_by(|p, q| far(middle(&p.shape), m).total_cmp(&far(middle(&q.shape), m)));
                let off = near.map(|f| (far(middle(&f.shape), m), f.shape.reach()));
                if off.is_none_or(|(d, r)| d > 0.05 || (r - b.shape.reach()).abs() > 0.0125) {
                    println!(
                        "{seed}: {} at {m:.2?} r {:.3} missed, closest {off:.3?}",
                        b.role,
                        b.shape.reach()
                    );
                }
            }
        }
        let mut all = all.lock().unwrap();
        sum(&mut all.0, score_parts(&found, &truth));
        for (a, b) in all.1.iter_mut().zip([there, hinted, wrong]) {
            *a += b;
        }
    });
    all.into_inner().unwrap()
}

/// A few rooms have so few of them that one mistake is allowed there.
fn check_valves(name: &str, seeds: std::ops::Range<u64>, slack: usize) {
    let (scores, [there, hinted, wrong]) = valves(name, seeds);
    println!("hints: {hinted} of {there}, and {wrong} at other places");
    scores.iter().for_each(|s| println!("{s}"));
    for s in &scores {
        // Often only a part of a wheel or a lever shows.
        let (found, right) = if s.what == "Handles" {
            (55, 80)
        } else {
            (80, 90)
        };
        assert!(100 * (s.found + slack) >= found * s.there, "{s}");
        assert!(100 * (s.right + slack) >= right * s.said, "{s}");
    }
    assert!(10 * hinted >= 8 * there);
}

/// Shares of the points on machines that are on the plain and on the detailed
/// solids.
fn machines(name: &str, seeds: std::ops::Range<u64>) -> Vec<[f64; 2]> {
    let all = Mutex::new(vec![]);
    for_seeds(seeds, |seed| {
        let (work, truth) = floor(name, BuildingKind::Halls, seed);
        for t in &truth.elements {
            let Some(d) = t.detail.as_ref().filter(|d| d.replaces) else {
                continue;
            };
            let now = load(&work, &truth);
            let m = middle(&t.shape);
            let near =
                |e: &&Element| e.class == ItemType::Equipment && far(middle(&e.shape), m) < 0.4;
            let Some(e) = now.elements.iter().find(near) else {
                println!("{seed}: no machine at {m:.2?}");
                continue;
            };
            let Shape::Box { up, .. } = &t.shape else {
                panic!()
            };
            // Its box is turned like the machine.
            let turn = up[1].atan2(up[0]) - std::f64::consts::FRAC_PI_2;
            let bodies: Vec<Value> = (d.bodies.iter())
                .map(|b| {
                    let c = middle(&b.shape);
                    let half = match &b.shape {
                        Shape::Box { width, height, .. } => {
                            [width / 2.0, height / 2.0, b.shape.length() / 2.0]
                        }
                        Shape::Cylinder { radius, .. } => {
                            [b.shape.length() / 2.0, *radius, *radius]
                        }
                        _ => panic!(),
                    };
                    let low = [0, 1, 2].map(|i| c[i] - half[i] - 0.03);
                    let high = [0, 1, 2].map(|i| c[i] + half[i] + 0.03);
                    let is_round = matches!(b.shape, Shape::Cylinder { .. });
                    json!({
                        "role": b.role, "shape": if is_round { "cylinder" } else { "box" },
                        "low": low, "high": high,
                        "turn": turn.to_degrees(),
                    })
                })
                .collect();
            let with = json!({"name": e.id, "part": "bodies", "bodies": bodies, "reason": "test"});
            match call(&work, with) {
                Ok(text) => println!("{seed}: {text}"),
                Err(text) => println!("{seed}: REFUSED {text}"),
            }
            let now = load(&work, &truth);
            let (folder, manifest) = open_to_look(&work).unwrap();
            let shares = share_on(&folder, &manifest, t, &now.elements, 0.02).unwrap();
            println!("{seed}: plain {:.2}, detailed {:.2}", shares[0], shares[1]);
            all.lock().unwrap().push(shares);
        }
    });
    all.into_inner().unwrap()
}

fn check_machines(name: &str, seeds: std::ops::Range<u64>) {
    let all = machines(name, seeds);
    let mean = |k: usize| all.iter().map(|s| s[k]).sum::<f64>() / all.len() as f64;
    let (plain, detailed) = (mean(0), mean(1));
    println!("machines: {}, {plain:.3} {detailed:.3}", all.len());
    assert!(all.len() > 1 && detailed > 0.85 && detailed > plain + 0.1);
}

#[test]
fn valves_and_flanges_are_measured_where_somebody_points() {
    check_valves("parts_rooms", 1..4, 1);
}

#[test]
fn machines_get_the_solids_they_are_made_of() {
    check_machines("parts_halls", 1..3);
}

#[test]
#[ignore = "slow"]
fn survey_of_many_rooms_with_valves() {
    check_valves("parts_rooms_survey", 600..612, 0);
}

#[test]
#[ignore = "slow"]
fn survey_of_many_machines() {
    check_machines("parts_halls_survey", 600..606);
}

/// What must not go wrong when a review changes its mind.
#[test]
fn details_follow_their_pipes_and_can_be_taken_back() {
    let (work, truth) = floor("parts_edits", BuildingKind::Room, 628);
    let start = std::fs::read(work.join("elements.json")).unwrap();
    let mut tools = Toolbox::new(work.clone(), "Test");
    let valves = || -> Vec<(String, V3)> {
        let file = load(&work, &truth);
        let of = |e: &Element| -> Vec<(String, V3)> {
            let d = e.detail.iter().filter(|d| !d.replaces);
            d.flat_map(|d| &d.bodies)
                .filter(|b| b.role.ends_with("valve"))
                .map(|b| (e.id.clone(), middle(&b.shape)))
                .collect()
        };
        file.elements.iter().flat_map(of).collect()
    };
    let real = |b: &&DetailBody| b.role == "valve" && b.basis == Basis::Measured;
    let mut at = None;
    for b in (truth.elements.iter())
        .flat_map(|e| e.detail.iter())
        .flat_map(|d| d.bodies.iter())
        .filter(real)
    {
        let m = middle(&b.shape);
        let now = load(&work, &truth);
        let on = |e: &&Element| e.class == ItemType::Pipe && off_line(e, m) < 0.03;
        if let Some(e) = now.elements.iter().find(on) {
            let (a, b) = e.shape.ends();
            if far(a, m) > 1.2 && far(b, m) > 1.2 {
                at = Some((e.id.clone(), m, a, b));
                break;
            }
        }
    }
    let (id, m, a, b) = at.unwrap();
    let with =
        |at: V3| json!({"name": id, "part": "valve", "at": at, "kind": "gate", "reason": "t"});

    // Not beside the pipe, and not where it is only a pipe.
    let run = [0, 1, 2].map(|i| (b[i] - a[i]) / far(a, b));
    assert!(call(&work, with(m.map(|v| v + 1.5))).is_err());
    assert!(call(&work, with([0, 1, 2].map(|i| m[i] - run[i] * 0.9))).is_err());
    assert!(valves().is_empty());

    call(&work, with(m)).unwrap();
    assert!(call(&work, with(m)).is_err(), "the same valve twice");
    let one = valves();
    assert!(one.len() == 1 && far(one[0].1, m) < 0.05, "{one:?}");
    let file = load(&work, &truth);
    let e = file.elements.iter().find(|e| e.id == id).unwrap();
    assert_eq!(e.detail.as_ref().unwrap().bodies[2].role, "gate valve");

    // Cut in two and joined again, the valve stays at its place.
    let cut = [0, 1, 2].map(|i| m[i] - run[i] * 0.9);
    tools
        .call("split", &json!({"name": id, "at": cut, "reason": "t"}))
        .unwrap();
    let two = valves();
    assert!(two.len() == 1 && far(two[0].1, one[0].1) < 0.001, "{two:?}");

    // Only the detailed model has it, as closed solids.
    let file = load(&work, &truth);
    let e = file.elements.iter().find(|e| e.id == two[0].0).unwrap();
    assert_eq!(e.bodies().count(), 1);
    assert!(e.detailed_bodies().count() >= 4);

    tools.call("undo_review", &json!({})).unwrap();
    assert_eq!(std::fs::read(work.join("elements.json")).unwrap(), start);
}
