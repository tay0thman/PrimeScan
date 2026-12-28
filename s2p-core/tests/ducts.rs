//! Finding ducts and telling types apart, checked against generated rooms.

mod common;

use common::{as_file, for_seeds, options, prepared};
use s2p_core::ducts::{find_ducts, fit_ducts, MIN_SIZE_M};
use s2p_core::elements::{Element, ElementsFile, Shape, SCHEMA_VERSION};
use s2p_core::items::ItemType;
use s2p_core::manifest::WorkFolder;
use s2p_core::pipes::{find_pipes, fit_pipes, open, MIN_OD_M};
use s2p_core::progress::Progress;
use s2p_core::score::{score, Score, BOX_CENTER_M};
use s2p_core::synth::{BuildingKind, SynthOptions};
use std::path::Path;
use std::sync::Mutex;

fn room(seed: u64) -> SynthOptions {
    SynthOptions {
        building: BuildingKind::Ducts,
        scans: if seed.is_multiple_of(2) { 1 } else { 5 },
        points: 4_000_000 + 2_000_000 * (seed % 4),
        seed,
        noise_m: [0.001, 0.002, 0.003][(seed / 2 % 3) as usize],
        ..SynthOptions::default()
    }
}

fn is_box(e: &Element) -> bool {
    matches!(e.shape, Shape::Box { .. })
}

/// Everything that `fit all` would find.
fn found(work: &Path, truth: &ElementsFile, threads: usize) -> ElementsFile {
    let (folder, manifest) = open(work).unwrap();
    let (options, progress) = (options(threads), Progress::new());
    let ducts = find_ducts(&folder, &manifest, &options, &progress).unwrap();
    let round = find_pipes(&folder, &manifest, &ducts.elements, &options, &progress).unwrap();
    let all = [ducts.elements, round.elements].concat();
    as_file(all, &manifest, truth)
}

#[derive(Default)]
struct Totals {
    boxes: Score,
    pipes: Score,
    round_ducts: Score,
    bollards: Score,
}

fn survey(name: &str, seeds: std::ops::Range<u64>) -> Totals {
    let all = Mutex::new(Totals::default());
    for_seeds(seeds, |seed| {
        let (work, truth) = prepared(&format!("{name}_{seed}"), &room(seed), 4);
        let found = found(&work, &truth, 4);
        let part = |keep: fn(&Element) -> bool, class, least| {
            let only = |f: &ElementsFile| {
                let mut f = f.clone();
                f.elements.retain(keep);
                f
            };
            score(&only(&found), &only(&truth), class, least, &[])
        };
        let round = |e: &Element| !is_box(e);
        let mut all = all.lock().unwrap();
        all.boxes.add(part(is_box, ItemType::Duct, MIN_SIZE_M));
        all.round_ducts.add(part(round, ItemType::Duct, MIN_OD_M));
        all.pipes.add(part(round, ItemType::Pipe, MIN_OD_M));
        all.bollards.add(part(round, ItemType::Bollard, MIN_OD_M));
    });
    let all = all.into_inner().unwrap();
    for (name, s) in [
        ("ducts", &all.boxes),
        ("round ducts", &all.round_ducts),
        ("pipes", &all.pipes),
        ("bollards", &all.bollards),
    ] {
        println!(
            "{name}: found {:.1}% of {:.0} m, {} of {} right, center {:.1} mm",
            100.0 * s.found(),
            s.true_m,
            s.right,
            s.results,
            1000.0 * s.center_within(0.95)
        );
    }
    all
}

fn check(all: &Totals) {
    let ducts = &all.boxes;
    assert!(ducts.found() >= 0.65, "found {:.3}", ducts.found());
    assert!(ducts.correct() >= 0.75, "right {:.3}", ducts.correct());
    assert!(ducts.center_within(0.95) <= BOX_CENTER_M);
    // Found, and with the right name.
    assert!(all.round_ducts.found() >= 0.65);
    assert!(all.bollards.found() >= 0.6);
    assert!(all.bollards.correct() >= 0.9);
}

#[test]
fn ducts_in_generated_rooms_are_found_and_named() {
    check(&survey("ducts", 600..606));
}

/// Takes about a minute: `cargo test --release -- --ignored survey`.
#[test]
#[ignore = "slow"]
fn survey_of_many_duct_rooms() {
    check(&survey("duct_survey", 700..730));
}

#[test]
fn results_are_written_next_to_other_elements() {
    let (work, _) = prepared("ducts_written", &room(706), 0);
    let path = WorkFolder::existing(&work).unwrap().elements_path();
    let run = |threads: usize| {
        let ducts = fit_ducts(&work, &options(threads), &Progress::new()).unwrap();
        let pipes = fit_pipes(&work, &options(threads), &Progress::new()).unwrap();
        assert_eq!((ducts.kept_in, pipes.kept_in), (None, None));
        (
            ducts.elements,
            pipes.elements,
            ElementsFile::load(&path).unwrap(),
        )
    };
    let (ducts, round, file) = run(0);
    assert!(ducts.len() >= 3 && !round.is_empty());
    assert_eq!(file.schema_version, SCHEMA_VERSION);
    // Neither search removes what the other one found.
    assert_eq!(file.elements.len(), ducts.len() + round.len());
    let mut ids: Vec<&str> = file.elements.iter().map(|e| e.id.as_str()).collect();
    ids.sort_unstable();
    ids.dedup();
    assert_eq!(ids.len(), file.elements.len());
    for e in &ducts {
        let Shape::Box { width, height, .. } = e.shape else {
            panic!("a rectangular duct has to be a box");
        };
        assert!(width >= MIN_SIZE_M && height >= MIN_SIZE_M);
        // One upright and one level side at least, or it could be anything.
        let seen = e.observed_faces.clone().unwrap();
        let any = |names: [&str; 2]| seen.iter().any(|s| names.contains(&s.as_str()));
        assert!(any(["left", "right"]) && any(["top", "bottom"]), "{seen:?}");
        assert!((0.0..=1.0).contains(&e.fit.unwrap().confidence));
    }
    for e in round.iter().filter(|e| !e.is_fitting()) {
        assert!((0.5..=1.0).contains(&e.class_confidence.unwrap()), "{e:?}");
        // Only pipes come in the sizes of pipes.
        let named = e.size.clone().unwrap().nominal.is_some();
        assert!(!named || e.class == ItemType::Pipe);
    }
    // Again, with fewer threads: exactly the same.
    assert!(run(3).2.elements == file.elements);
}

#[test]
fn a_building_without_ducts_gives_hardly_any() {
    let o = SynthOptions {
        building: BuildingKind::Varied,
        scans: 3,
        points: 4_000_000,
        seed: 12,
        noise_m: 0.003,
        ..SynthOptions::default()
    };
    let (work, truth) = prepared("no_ducts", &o, 0);
    assert!(truth.elements.iter().all(|e| e.class != ItemType::Duct));
    let mut found = found(&work, &truth, 0).elements;
    found.retain(is_box);
    assert!(found.len() <= 2, "{found:?}");
}
