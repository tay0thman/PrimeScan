//! Walls, doors, windows, columns, floors and ceilings of generated offices.
#![allow(clippy::unwrap_used)]

use s2p_core::analyze::{analyze, Step};
use s2p_core::elements::{Element, ElementsFile};
use s2p_core::ingest::{ingest, IngestOptions};
use s2p_core::items::ItemType;
use s2p_core::manifest::WorkFolder;
use s2p_core::progress::Progress;
use s2p_core::project::{save_project, GEOMETRY, SCAN};
use s2p_core::region::Region;
use s2p_core::score_building::{score_columns, score_openings, score_slabs, score_walls, Tally};
use s2p_core::synth::{synth, truth_path, BuildingKind, SynthOptions};
use s2p_core::verify::verify;
use std::fs;
use std::path::{Path, PathBuf};

fn folder(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    if dir.exists() {
        fs::remove_dir_all(&dir).unwrap();
    }
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// Scan and work folder of a made-up office floor.
fn offices(name: &str, seed: u64) -> (PathBuf, PathBuf) {
    let dir = folder(name);
    let (scan, work) = (dir.join("in.e57"), dir.join("work"));
    let o = SynthOptions {
        scans: 1,
        points: 9_000_000,
        seed,
        building: BuildingKind::Offices,
        ..Default::default()
    };
    synth(&scan, &o, |_| ()).unwrap();
    ingest(&scan, &work, &IngestOptions::default(), &Progress::new()).unwrap();
    (scan, work)
}

fn elements(work: &Path) -> ElementsFile {
    ElementsFile::load(&work.join("elements.json")).unwrap()
}

#[test]
fn offices_are_found() {
    let mut all: Vec<Tally> = vec![Tally::default(); 6];
    let run = |seed: u64| {
        let (scan, work) = offices(&format!("offices_{seed}"), seed);
        let told = analyze(&work, &IngestOptions::default(), &Progress::new()).unwrap();
        let (found, truth) = (
            elements(&work),
            ElementsFile::load(&truth_path(&scan)).unwrap(),
        );
        for t in ItemType::ALL {
            let n = found.elements.iter().filter(|e| e.class == t).count();
            assert_eq!(told.counts().get(&t).copied().unwrap_or(0), n, "{t:?}");
        }
        // Every opening knows its wall, and every id is used once.
        let ids: std::collections::HashSet<&str> =
            found.elements.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(ids.len(), found.elements.len());
        for e in &found.elements {
            let opening = [ItemType::Door, ItemType::Window].contains(&e.class);
            assert_eq!(opening, e.host.is_some(), "{}", e.id);
            assert!(e
                .host
                .as_ref()
                .is_none_or(|h| ids.contains(h.as_str()) && h.starts_with("wall")));
        }
        [
            score_walls(&found, &truth),
            score_openings(&found, &truth, ItemType::Door),
            score_openings(&found, &truth, ItemType::Window),
            score_columns(&found, &truth),
            score_slabs(&found, &truth, ItemType::Floor),
            score_slabs(&found, &truth, ItemType::Ceiling),
        ]
    };
    for seed in 1..=4 {
        for (sum, t) in all.iter_mut().zip(run(seed)) {
            sum.real += t.real;
            sum.found += t.found;
            sum.results += t.results;
            sum.right += t.right;
        }
    }
    let names = ["walls", "doors", "windows", "columns", "floors", "ceilings"];
    let least = [0.98, 0.88, 0.85, 0.95, 0.95, 0.9];
    for ((name, t), least) in names.iter().zip(&all).zip(least) {
        assert!(t.real > 0.0 && t.results > 0.0, "{t:?}");
        let (found, right) = (t.found / t.real, t.right / t.results);
        assert!(
            found >= least && right >= least,
            "{name} {found} {right} {t:?}"
        );
    }
}

#[test]
fn only_the_region_is_analyzed_and_the_rest_stays() {
    let (_, work) = offices("offices_region", 5);
    let everything = IngestOptions::default();
    let progress = Progress::new();
    analyze(&work, &everything, &progress).unwrap();
    // The log tells each step and what it found.
    let log = progress.notes(0);
    let steps: Vec<&str> = log
        .iter()
        .filter(|n| n.step)
        .map(|n| n.text.as_str())
        .collect();
    assert_eq!(steps, Step::ALL.map(Step::label));
    let found = |what: &str| {
        log.iter()
            .any(|n| n.text.starts_with("Found ") && n.text.contains(what))
    };
    assert!(found("walls") && found("doors"), "{log:?}");
    let whole = elements(&work);
    let walls = |f: &ElementsFile| -> Vec<Element> {
        let own = f.elements.iter().filter(|e| e.class == ItemType::Wall);
        own.cloned().collect()
    };
    let ends: Vec<[f64; 3]> = walls(&whole)
        .iter()
        .flat_map(|w| [w.shape.ends().0, w.shape.ends().1])
        .collect();
    let edge = |i: usize, sign: f64| {
        let far = ends.iter().map(|p| p[i] * sign);
        far.fold(f64::NEG_INFINITY, f64::max) * sign
    };
    // One half of the floor, turned a little.
    let (lo, hi) = ([edge(0, -1.0), edge(1, -1.0)], [edge(0, 1.0), edge(1, 1.0)]);
    let level = whole.levels[0].z_floor;
    let region = Region {
        center: [lo[0], (lo[1] + hi[1]) / 2.0, level + 1.5],
        half: [(hi[0] - lo[0]) / 2.0, hi[1] - lo[1], 3.0],
        turn: 0.1,
    };
    let within = IngestOptions {
        region: Some(region),
        ..everything.clone()
    };

    // Without earlier results there is nothing outside.
    fs::remove_file(work.join("elements.json")).unwrap();
    analyze(&work, &within, &Progress::new()).unwrap();
    let half = elements(&work);
    assert!(walls(&half).len() >= 3 && walls(&half).len() < walls(&whole).len());
    // The hidden half of a wall can be on the other side of the edge.
    let mut near = region;
    near.half = near.half.map(|v| v + 0.4);
    for e in &half.elements {
        assert!(near.has(e), "{} is outside", e.id);
    }
    verify(&work, &Progress::new()).unwrap();

    // The rest is added by a run on everything, and stays after another half.
    analyze(&work, &everything, &Progress::new()).unwrap();
    assert_eq!(elements(&work).elements, whole.elements);
    analyze(&work, &within, &Progress::new()).unwrap();
    let again = elements(&work);
    for e in whole.elements.iter().filter(|e| !region.has(e)) {
        assert!(again.elements.contains(e), "{} is gone", e.id);
    }
    let ids: std::collections::HashSet<&str> =
        again.elements.iter().map(|e| e.id.as_str()).collect();
    assert_eq!(ids.len(), again.elements.len());
    // Hardly anything is there twice or lost.
    let difference = again.elements.len().abs_diff(whole.elements.len());
    assert!(difference * 10 <= whole.elements.len(), "{difference}");
    verify(&work, &Progress::new()).unwrap();

    let nowhere = IngestOptions {
        region: Some(Region {
            center: [1e4, 0.0, 0.0],
            ..region
        }),
        ..everything
    };
    assert!(analyze(&work, &nowhere, &Progress::new()).is_err());
}

#[test]
fn projects_are_saved_with_and_without_the_scan() {
    let (scan, work) = offices("offices_saved", 6);
    let dir = work.parent().unwrap();
    let save = |out: &str, scan: Option<&Path>| {
        let scans: Vec<PathBuf> = scan.into_iter().map(Into::into).collect();
        save_project(&work, &dir.join(out), &scans, false, &Progress::new())
    };
    assert!(save("early", None).is_err());
    let options = IngestOptions::default();
    analyze(&work, &options, &Progress::new()).unwrap();
    let all = elements(&work);

    let small = save("small", None).unwrap();
    let out = dir.join("small");
    assert_eq!(small.elements, all.elements.len());
    assert_eq!(elements(&out), all);
    let mut names: Vec<String> = fs::read_dir(&out)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    assert_eq!(names, ["elements.json", "levels.json", "model.sat"]);
    let text = fs::read_to_string(out.join(GEOMETRY)).unwrap();
    assert_eq!(small.missing(), None);
    let bodies = text.lines().filter(|l| l.starts_with("body ")).count();
    // The lower side of a slab belongs to the slab.
    let seen =
        |e: &&Element| e.class != ItemType::Ceiling || e.kind.as_deref() == Some("suspended");
    assert!(bodies >= all.elements.iter().filter(seen).count());
    assert!(text.starts_with("400 0 ") && text.ends_with("End-of-ACIS-data\n"));

    // Saving again is fine, over something else it is not. Meshes of earlier
    // versions go, but not those of other programs.
    fs::write(out.join("model.obj"), "# scan2prim model. Units").unwrap();
    fs::write(out.join("model.mtl"), "newmtl pipe").unwrap();
    save("small", None).unwrap();
    assert!(!out.join("model.obj").exists() && !out.join("model.mtl").exists());
    fs::write(out.join("model.obj"), "# Something else").unwrap();
    save("small", None).unwrap();
    assert!(out.join("model.obj").exists());
    fs::create_dir(dir.join("mine")).unwrap();
    fs::write(dir.join("mine/notes.txt"), "keep").unwrap();
    assert!(save("mine", None).is_err());

    let full = save("full", Some(&scan)).unwrap();
    assert!(full.bytes > fs::metadata(&scan).unwrap().len());
    let copy = dir.join("full").join(SCAN).join("in.e57");
    assert!(fs::read(&copy).unwrap() == fs::read(&scan).unwrap());
    // It can be opened and analyzed like the first one.
    verify(&dir.join("full"), &Progress::new()).unwrap();
    analyze(&dir.join("full"), &options, &Progress::new()).unwrap();
    assert_eq!(elements(&dir.join("full")).elements, all.elements);
    // A smaller save would leave old points behind.
    assert!(save("full", None).is_err());

    // Another scan, and a stop halfway.
    let other = dir.join("other.e57");
    synth(&other, &SynthOptions::default(), |_| ()).unwrap();
    assert!(save("wrong", Some(&other)).is_err());
    let progress = Progress::new();
    progress.stop();
    assert!(save_project(
        &work,
        &dir.join("stopped"),
        std::slice::from_ref(&scan),
        false,
        &progress
    )
    .is_err());
    assert!(!dir.join("stopped/manifest.json").exists());
    assert!(WorkFolder::existing(&work).is_ok());
}
