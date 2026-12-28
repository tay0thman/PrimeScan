//! Profiles and parts for a detailed model, checked against generated
//! buildings.

mod common;

use common::{for_seeds, options, prepared};
use s2p_core::analyze::analyze;
use s2p_core::detail::detail;
use s2p_core::edit::Editor;
use s2p_core::elements::{Basis, Detail, Element, ElementsFile, Shape};
use s2p_core::items::ItemType;
use s2p_core::progress::Progress;
use s2p_core::project::write_geometry;
use s2p_core::synth::{BuildingKind, SynthOptions};
use std::collections::BTreeMap;
use std::sync::Mutex;

type V3 = [f64; 3];

fn made(building: BuildingKind, seed: u64) -> SynthOptions {
    SynthOptions {
        building,
        scans: if seed.is_multiple_of(2) { 1 } else { 5 },
        points: 20_000_000,
        seed,
        noise_m: [0.001, 0.002][(seed / 2 % 2) as usize],
        detailed: true,
        ..SynthOptions::default()
    }
}

fn dot(a: V3, b: V3) -> f64 {
    (0..3).map(|i| a[i] * b[i]).sum()
}

fn sub(a: V3, b: V3) -> V3 {
    [0, 1, 2].map(|i| a[i] - b[i])
}

fn cross(a: V3, b: V3) -> V3 {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn unit(a: V3) -> V3 {
    let l = dot(a, a).sqrt();
    a.map(|v| v / l)
}

/// Direction, side and up of a straight body.
fn frame(s: &Shape) -> (V3, V3, V3) {
    let (a, b) = s.ends();
    let axis = unit(sub(b, a));
    let (Shape::Box { up, .. } | Shape::Profile { up, .. }) = s else {
        panic!("{s:?}");
    };
    let side = unit(cross(*up, axis));
    (axis, side, cross(axis, side))
}

fn corners(s: &Shape) -> Vec<V3> {
    let (_, side, up) = frame(s);
    let ring = match s {
        Shape::Box { width, height, .. } => {
            let (w, h) = (width / 2.0, height / 2.0);
            vec![[-w, -h], [w, -h], [w, h], [-w, h]]
        }
        Shape::Profile { outline, .. } => outline.clone(),
        _ => panic!(),
    };
    let (a, b) = s.ends();
    let at = |e: V3, p: &[f64; 2]| [0, 1, 2].map(|i| e[i] + side[i] * p[0] + up[i] * p[1]);
    let both = ring.iter().flat_map(|p| [at(a, p), at(b, p)]);
    both.collect()
}

/// Lowest and highest place along a direction.
fn span<'a>(shapes: impl Iterator<Item = &'a Shape>, from: V3, d: V3) -> [f64; 2] {
    let all = shapes.flat_map(corners).map(|p| dot(sub(p, from), d));
    all.fold([f64::INFINITY, f64::NEG_INFINITY], |s, v| {
        [s[0].min(v), s[1].max(v)]
    })
}

fn middle(e: &Shape) -> V3 {
    let (a, b) = e.ends();
    [0, 1, 2].map(|i| (a[i] + b[i]) / 2.0)
}

fn role<'a>(d: &'a Detail, name: &'a str) -> impl Iterator<Item = &'a Shape> + Clone {
    let own = d.bodies.iter().filter(move |b| b.role == name);
    own.map(|b| &b.shape)
}

/// How often something was right, of how many.
type Tally = BTreeMap<String, (usize, usize)>;

fn say(t: &mut Tally, what: &str, right: bool) {
    let s = t.entry(what.into()).or_default();
    *s = (s.0 + usize::from(right), s.1 + 1);
}

fn compare(found: &Element, truth: &Element, t: &mut Tally) {
    let (Some(f), Some(k)) = (found.detail.as_deref(), truth.detail.as_deref()) else {
        say(t, &format!("{:?} has a detail", found.class), false);
        return;
    };
    let (axis, side, up) = frame(&truth.shape);
    let from = truth.shape.ends().0;
    let wrong = std::env::var("S2P_WRONG").is_ok();
    let near = |t: &mut Tally, what: &str, a: f64, b: f64, by: f64| {
        let right = (a - b).abs() <= by;
        if wrong && !right {
            println!(
                "{} {what}: {a:.4}, really {b:.4} at {:?} L{:.3}, edges {:?}",
                truth.id,
                found.shape.ends().0.map(|v| (v * 100.0).round() / 100.0),
                found.shape.length(),
                span(std::iter::once(&found.shape), from, axis)
            );
        }
        say(t, what, right);
    };
    match truth.class {
        ItemType::Unistrut => {
            let c = middle(&truth.shape);
            let opens = unit(sub(c, middle(&k.bodies[0].shape)));
            // Most of a channel is on its closed side.
            let (_, s, u) = frame(&f.bodies[0].shape);
            let Shape::Profile { outline, .. } = &f.bodies[0].shape else {
                panic!();
            };
            let n = outline.len() as f64;
            let sum = |i: usize| outline.iter().map(|p| p[i]).sum::<f64>() / n;
            let to = [0, 1, 2].map(|i| s[i] * sum(0) + u[i] * sum(1));
            let right = dot(to, opens) > 0.9 * dot(to, to).sqrt();
            let seen = f.bodies[0].basis != Basis::Inferred;
            say(t, "channel: open side shows in the scan", seen);
            say(
                t,
                if seen {
                    "channel: open side right where it shows"
                } else {
                    "channel: open side right where it does not"
                },
                right,
            );
        }
        ItemType::Door | ItemType::Window => {
            let name = if truth.class == ItemType::Door {
                "door"
            } else {
                "window"
            };
            let basis = f.bodies[0].basis;
            say(t, &format!("{name}: frame shows"), basis != Basis::Inferred);
            for (what, d) in [("along", axis), ("through", side), ("up", up)] {
                let a = span(role(f, "frame"), from, d);
                let b = span(role(k, "frame"), from, d);
                // One side of a wall does not tell how thick it is.
                let source = f.bodies[0].source.as_deref();
                if what == "through" && source.is_some_and(|s| s.contains("far side")) {
                    say(t, &format!("{name}: far side does not show"), true);
                    continue;
                }
                for i in [0, 1] {
                    near(t, &format!("{name}: frame {what}"), a[i], b[i], 0.025);
                }
            }
            if truth.class == ItemType::Window {
                // The same number of panes, and as wide.
                let own = role(f, "frame").next().unwrap();
                let Shape::Profile { holes, .. } = own else {
                    panic!();
                };
                let upright = role(k, "frame").filter(|s| {
                    let [a, b] = span(std::iter::once(*s), from, axis);
                    b - a < 0.1
                });
                let panes = upright.count() - 1;
                near(t, "window: panes", holes.len() as f64, panes as f64, 0.0);
                let mut wide: Vec<[i64; 2]> = holes
                    .iter()
                    .map(|h| {
                        let xs = h.iter().map(|p| (p[0] * 1e4).round() as i64);
                        [xs.clone().min().unwrap(), xs.max().unwrap()]
                    })
                    .collect();
                wide.sort();
                wide.dedup();
                let clear = wide.iter().map(|w| (w[1] - w[0]) as f64 / 1e4).sum::<f64>();
                let long = span(role(k, "frame"), from, axis);
                let bars = 0.1 + 0.04 * (panes as f64 - 1.0);
                near(
                    t,
                    "window: width of the frame and bars",
                    long[1] - long[0] - clear,
                    bars,
                    0.025 * (panes as f64 + 1.0),
                );
            } else {
                let wide = |d: &Detail| {
                    let a = span(role(d, "frame"), from, axis);
                    a[1] - a[0]
                };
                near(t, "door: width over the frame", wide(f), wide(k), 0.05);
                for leaf in role(k, "leaf") {
                    let off = |s: &Shape| {
                        let d = sub(middle(s), middle(leaf));
                        dot(d, d).sqrt()
                    };
                    let best = role(f, "leaf").map(off).fold(f64::INFINITY, f64::min);
                    say(t, "door: leaf found", best < 0.5);
                    if best < 0.5 {
                        near(t, "door: leaf in place", best, 0.0, 0.05);
                    }
                }
            }
        }
        ItemType::CableTray => {
            for i in [0, 1] {
                let a = span(role(f, "rail"), from, side);
                let b = span(role(k, "rail"), from, side);
                near(t, "tray: rails", a[i], b[i], 0.025);
            }
            let places = |d: &Detail| -> Vec<f64> {
                role(d, "rung")
                    .map(|s| {
                        let [a, b] = span(std::iter::once(s), from, axis);
                        (a + b) / 2.0
                    })
                    .collect()
            };
            let (a, b) = (places(f), places(k));
            let [lo, hi] = span(std::iter::once(&found.shape), from, axis);
            for p in b.iter().filter(|p| **p > lo + 0.02 && **p < hi - 0.02) {
                let hit = a.iter().any(|q| (p - q).abs() < 0.025);
                say(t, "tray: rungs found", hit);
            }
            for q in &a {
                let hit = b.iter().any(|p| (p - q).abs() < 0.025);
                say(t, "tray: rungs right", hit);
            }
        }
        _ => {}
    }
}

fn survey(name: &str, kind: BuildingKind, seeds: std::ops::Range<u64>) -> Tally {
    let all = Mutex::new(Tally::new());
    for_seeds(seeds, |seed| {
        let (work, truth) = prepared(&format!("{name}_{seed}"), &made(kind, seed), 6);
        analyze(&work, &options(6), &Progress::new()).unwrap();
        let path = work.join("elements.json");
        let file = ElementsFile::load(&path).unwrap();

        // Everything is a closed solid, in the clean and the detailed model.
        for detailed in [false, true] {
            let out = work.join(format!("geometry_{detailed}"));
            std::fs::create_dir_all(&out).unwrap();
            let g = write_geometry(&file, &out, detailed).unwrap();
            assert_eq!(g.not_built, Vec::<String>::new(), "{seed} {detailed}");
        }
        // Once more gives the same, and the clean model does not change.
        detail(&work, &options(6), &Progress::new()).unwrap();
        assert!(ElementsFile::load(&path).unwrap() == file, "{seed}");

        let found = file.relative_to(truth.origin_shift);
        let mut own = Tally::new();
        for e in &found.elements {
            let far = |o: &&Element| {
                let d = sub(middle(&o.shape), middle(&e.shape));
                dot(d, d).sqrt()
            };
            let same = truth.elements.iter().filter(|o| o.class == e.class);
            let Some(best) = same.min_by(|a, b| far(a).total_cmp(&far(b))) else {
                continue;
            };
            let limit = if e.class == ItemType::CableTray {
                1.0
            } else {
                0.15
            };
            if far(&best) < limit && best.detail.is_some() {
                compare(e, best, &mut own);
            }
        }
        let mut all = all.lock().unwrap();
        for (what, (right, of)) in own {
            let s = all.entry(what).or_default();
            *s = (s.0 + right, s.1 + of);
        }
    });
    let all = all.into_inner().unwrap();
    for (what, (right, of)) in &all {
        let share = 100.0 * *right as f64 / *of as f64;
        println!("{what:<45} {right:>5} of {of:>5} {share:>6.1}%");
    }
    all
}

/// Least share that has to be right.
fn check(all: &Tally, least: &[(&str, f64)]) {
    for (what, least) in least {
        let (right, of) = all[*what];
        let share = right as f64 / of as f64;
        assert!(share >= *least, "{what}: {right} of {of}");
    }
}

const SERVICES: [(&str, f64); 4] = [
    ("channel: open side right where it shows", 0.9),
    // As wide as the search found them, and there are only a few.
    ("tray: rails", 0.8),
    ("tray: rungs found", 0.95),
    ("tray: rungs right", 0.95),
];
const OFFICES: [(&str, f64); 11] = [
    // The end of an open leaf looks like the edge of a frame.
    ("door: frame along", 0.93),
    ("door: frame through", 0.95),
    ("door: frame up", 0.95),
    ("door: width over the frame", 0.95),
    ("door: leaf found", 0.9),
    ("door: leaf in place", 0.9),
    ("window: frame along", 0.95),
    ("window: frame through", 0.95),
    ("window: frame up", 0.95),
    ("window: panes", 0.95),
    ("window: width of the frame and bars", 0.95),
];

/// A door that becomes something else keeps no frame, and the others do.
#[test]
fn a_change_takes_the_detail_away() {
    let o = SynthOptions {
        points: 8_000_000,
        ..made(BuildingKind::Offices, 7)
    };
    let (work, _) = prepared("detail_change", &o, 6);
    analyze(&work, &options(6), &Progress::new()).unwrap();
    let load = || ElementsFile::load(&work.join("elements.json")).unwrap();
    let doors = |f: &ElementsFile| -> Vec<String> {
        let all = f.elements.iter();
        let own = all.filter(|e| e.class == ItemType::Door && e.detail.is_some());
        own.map(|e| e.id.clone()).collect()
    };
    let before = doors(&load());
    assert!(before.len() > 1);
    let mut editor = Editor::open(&work, "test", &options(6)).unwrap();
    let new = editor
        .set_type(&before[0], ItemType::Window, None, 1.0, false, "test")
        .unwrap();
    editor.save().unwrap();
    let after = load();
    assert_eq!(doors(&after).len(), before.len() - 1);
    let changed = after.elements.iter().find(|e| e.id == new[0]).unwrap();
    assert_eq!((changed.class, &changed.detail), (ItemType::Window, &None));
}

#[test]
fn channels_and_trays_get_their_profiles() {
    let all = survey("detail_services", BuildingKind::Services, 1..5);
    check(&all, &SERVICES);
}

#[test]
fn doors_and_windows_get_their_frames() {
    let all = survey("detail_offices", BuildingKind::Offices, 1..5);
    check(&all, &OFFICES);
}

/// Takes about two minutes, on buildings that nothing was tuned on: `cargo test --release -- --ignored survey`.
#[test]
#[ignore = "slow"]
fn survey_of_many_details() {
    let services = survey("detail_services_survey", BuildingKind::Services, 500..510);
    let offices = survey("detail_offices_survey", BuildingKind::Offices, 500..510);
    check(&services, &SERVICES);
    check(&offices, &OFFICES);
}
