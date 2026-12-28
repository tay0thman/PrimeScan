//! Finding pipes, checked against generated mechanical rooms.

mod common;

use common::{as_file, for_seeds, options, prepared};
use s2p_core::elements::{Element, ElementsFile, Shape, SCHEMA_VERSION};
use s2p_core::ingest::ingest;
use s2p_core::items::ItemType;
use s2p_core::manifest::WorkFolder;
use s2p_core::pipes::{find_pipes, fit_pipes, open, MIN_OD_M};
use s2p_core::progress::Progress;
use s2p_core::score::{score, Score, CENTER_M};
use s2p_core::synth::{synth, BuildingKind, SynthOptions};
use std::fs;
use std::path::Path;
use std::sync::Mutex;

fn room(seed: u64, points: u64, noise_m: f64) -> SynthOptions {
    SynthOptions {
        building: BuildingKind::Room,
        scans: if seed.is_multiple_of(2) { 1 } else { 5 },
        points,
        seed,
        noise_m,
        ..SynthOptions::default()
    }
}

fn found(work: &Path, truth: &ElementsFile, threads: usize) -> ElementsFile {
    let (folder, manifest) = open(work).unwrap();
    let options = options(threads);
    let pipes = find_pipes(&folder, &manifest, &[], &options, &Progress::new()).unwrap();
    as_file(pipes.elements, &manifest, truth)
}

/// Scores the rooms with these seeds together.
fn survey(name: &str, seeds: std::ops::Range<u64>) -> Score {
    let all = Mutex::new(Score::default());
    for_seeds(seeds, |seed| {
        let noise = [0.001, 0.002, 0.003][(seed / 2 % 3) as usize];
        let o = room(seed, 3_000_000 + 1_000_000 * (seed % 4), noise);
        let (work, truth) = prepared(&format!("{name}_{seed}"), &o, 4);
        let found = found(&work, &truth, 4);
        let s = score(&found, &truth, ItemType::Pipe, MIN_OD_M, &[]);
        println!(
            "room {seed}: found {:.0}% of {:.0} m, {} of {} right",
            100.0 * s.found(),
            s.true_m,
            s.right,
            s.results
        );
        all.lock().unwrap().add(s);
    });
    all.into_inner().unwrap()
}

/// The targets of milestone 3.
fn check(s: &Score) {
    println!(
        "found {:.1}%, right {:.1}%, center {:.1} mm",
        100.0 * s.found(),
        100.0 * s.correct(),
        1000.0 * s.center_within(0.95)
    );
    assert!(s.found() >= 0.75, "found {:.3}", s.found());
    assert!(s.correct() >= 0.8, "right {:.3}", s.correct());
    assert!(s.center_within(0.95) <= CENTER_M);
}

#[test]
fn pipes_in_generated_rooms_meet_the_targets() {
    check(&survey("room", 300..306));
}

/// Takes about a minute: `cargo test --release -- --ignored survey`.
#[test]
#[ignore = "slow"]
fn survey_of_many_rooms() {
    check(&survey("survey", 400..430));
}

fn length(e: &Element) -> f64 {
    let (a, b) = e.shape.ends();
    (0..3).map(|i| (b[i] - a[i]).powi(2)).sum::<f64>().sqrt()
}

#[test]
fn results_are_written_and_other_elements_kept() {
    let (work, truth) = prepared("written", &room(301, 4_000_000, 0.002), 0);
    let path = WorkFolder::existing(&work).unwrap().elements_path();
    // As if ducts and pipes had been modeled by hand before.
    truth.save(&path).unwrap();
    let hand_made = fs::read(&path).unwrap();
    // Everything this search does not look for.
    let others = |f: &ElementsFile| -> Vec<Element> {
        let round = |e: &Element| matches!(e.shape, Shape::Cylinder { .. }) || e.is_fitting();
        let others = f.elements.iter().filter(|e| !round(e));
        others.cloned().collect()
    };
    assert!(!others(&truth).is_empty());

    let first = fit_pipes(&work, &options(0), &Progress::new()).unwrap();
    assert!(first.elements.len() >= 5);
    assert_eq!(first.kept_in, Some("elements.previous.json"));
    let copy = path.with_file_name("elements.previous.json");
    assert_eq!(fs::read(&copy).unwrap(), hand_made);

    let file = ElementsFile::load(&path).unwrap();
    assert_eq!(file.schema_version, SCHEMA_VERSION);
    assert_eq!(others(&file).len(), others(&truth).len());
    assert!(!file.levels.is_empty());
    let mut ids: Vec<&str> = file.elements.iter().map(|e| e.id.as_str()).collect();
    ids.sort_unstable();
    ids.dedup();
    assert_eq!(ids.len(), file.elements.len());
    // Elbows join two pipes, and nobody measured a size for them.
    let is_pipe = |e: &&Element| e.class == ItemType::Pipe;
    for e in file
        .elements
        .iter()
        .filter(is_pipe)
        .filter(|e| e.is_fitting())
    {
        assert_eq!(e.connects.len(), 2, "{e:?}");
        assert!(e
            .connects
            .iter()
            .all(|id| ids.binary_search(&id.as_str()).is_ok()));
    }
    for e in file
        .elements
        .iter()
        .filter(is_pipe)
        .filter(|e| !e.is_fitting())
    {
        let Shape::Cylinder { radius, .. } = e.shape else {
            panic!("a pipe has to be a cylinder");
        };
        let size = e.size.clone().unwrap();
        // The measured size stays, whatever the name says.
        assert_eq!(size.measured_od, Some(2.0 * radius));
        assert!(2.0 * radius >= MIN_OD_M);
        let fit = e.fit.unwrap();
        assert!((0.0..=1.0).contains(&fit.confidence));
        assert!(fit.inliers > 0 && fit.arc_deg.unwrap() >= 90.0);
        assert_eq!(e.method, "geometry");
        assert!(file.levels.iter().any(|l| l.id == e.level));
        let mut last = 0.0;
        for [from, to] in &e.unseen {
            assert!(*from >= last && to > from && *to <= length(e) + 1e-6);
            last = *to;
        }
    }
    let points = |work: &Path| {
        let manifest = WorkFolder::existing(work).unwrap().load_complete().unwrap();
        let of = |t: ItemType| -> u64 {
            let tiles = manifest.tiles.iter();
            tiles.filter_map(|tile| tile.items.get(&t)).sum()
        };
        of(ItemType::Pipe)
    };
    assert!(points(&work) > 10_000);

    // Again, with fewer threads: the same pipes, and no other copy.
    fs::remove_file(&copy).unwrap();
    let second = fit_pipes(&work, &options(3), &Progress::new()).unwrap();
    // Exactly the same, to the last digit.
    assert!(second.elements == first.elements);
    assert_eq!(second.kept_in, None);
    assert!(!copy.exists());
    assert!(ElementsFile::load(&path).unwrap().elements == file.elements);
}

#[test]
fn a_building_without_pipes_gives_hardly_any() {
    let o = SynthOptions {
        building: BuildingKind::Varied,
        scans: 3,
        points: 4_000_000,
        seed: 12,
        noise_m: 0.003,
        ..SynthOptions::default()
    };
    let (work, truth) = prepared("no_pipes", &o, 0);
    assert!(truth.elements.iter().all(|e| e.class != ItemType::Pipe));
    let found = found(&work, &truth, 0);
    assert!(found.elements.len() <= 2, "{:?}", found.elements);
}

#[test]
fn the_scan_has_to_be_thinned_first() {
    let o = SynthOptions {
        points: 50_000,
        ..SynthOptions::default()
    };
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("not_thinned");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let file = dir.join("in.e57");
    synth(&file, &o, |_| ()).unwrap();
    let work = dir.join("work");
    ingest(&file, &work, &options(0), &Progress::new()).unwrap();
    let error = fit_pipes(&work, &options(0), &Progress::new()).unwrap_err();
    assert!(error.to_string().contains("thinned"), "{error}");
}
