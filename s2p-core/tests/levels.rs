//! Thinning and floor finding, checked against generated buildings.

use s2p_core::elements::ElementsFile;
use s2p_core::ingest::{ingest, IngestOptions};
use s2p_core::label::label;
use s2p_core::levels::{levels, LevelEntry, Levels, LevelsFile};
use s2p_core::manifest::{Manifest, WorkFolder};
use s2p_core::progress::Progress;
use s2p_core::synth::{synth, truth_path, BuildingKind, SynthOptions};
use s2p_core::thin::{read_thin, thin, ThinIndex};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

fn folder(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    if dir.exists() {
        fs::remove_dir_all(&dir).unwrap();
    }
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// Ingests a generated building. Returns its work folder and ground truth.
fn building(name: &str, o: &SynthOptions) -> (PathBuf, ElementsFile) {
    let dir = folder(name);
    let file = dir.join("in.e57");
    synth(&file, o, |_| ()).unwrap();
    let work = dir.join("work");
    ingest(&file, &work, &IngestOptions::default(), &Progress::new()).unwrap();
    (work, ElementsFile::load(&truth_path(&file)).unwrap())
}

fn thinned(work: &Path) -> ThinIndex {
    thin(work, &IngestOptions::default(), &Progress::new()).unwrap()
}

fn find(work: &Path, reset: bool) -> s2p_core::Result<Levels> {
    levels(work, &IngestOptions::default(), reset, &Progress::new())
}

/// Differences between found and true floors, in words. Empty if all match.
fn mistakes(found: &Levels, truth: &ElementsFile) -> Vec<String> {
    let shift = truth.origin_shift[2];
    let real: Vec<f64> = truth.levels.iter().map(|l| l.z_floor + shift).collect();
    let got: Vec<f64> = found.detected.levels.iter().map(|l| l.z_floor).collect();
    let near = |list: &[f64], z: f64| list.iter().any(|v| (v - z).abs() < 0.01);
    let missing = real.iter().filter(|&&z| !near(&got, z));
    let extra = got.iter().filter(|&&z| !near(&real, z));
    missing
        .map(|z| format!("missing {z:.3}"))
        .chain(extra.map(|z| format!("extra {z:.3}")))
        .collect()
}

fn try_varied(seed: u64, scans: u16, noise_m: f64, points: u64) -> Vec<String> {
    let name = format!("varied_{seed}_{scans}_{}", (noise_m * 1e4) as u32);
    let o = SynthOptions {
        building: BuildingKind::Varied,
        scans,
        points,
        seed,
        noise_m,
        ..Default::default()
    };
    let (work, truth) = building(&name, &o);
    thinned(&work);
    let result = match find(&work, false) {
        Ok(found) => {
            let m = mistakes(&found, &truth);
            if !m.is_empty() {
                println!("{name}: {m:?}\n  {:?}", found.detected);
            }
            m
        }
        Err(e) => vec![e.to_string()],
    };
    fs::remove_dir_all(work.parent().unwrap()).unwrap();
    result
}

/// Many more buildings than the normal test run:
/// `S2P_SEEDS=0..200 cargo test --release --test levels survey -- --ignored --nocapture`
#[test]
#[ignore = "takes minutes"]
fn survey() {
    let range = std::env::var("S2P_SEEDS").unwrap_or("0..40".into());
    let (a, b) = range.split_once("..").unwrap();
    let jobs: Vec<(u64, u16, f64)> = (a.parse().unwrap()..b.parse().unwrap())
        .flat_map(|seed| [(seed, 16, 0.0015), (seed, 1, 0.005)])
        .collect();
    let (next, wrong) = (AtomicUsize::new(0), AtomicUsize::new(0));
    std::thread::scope(|scope| {
        for _ in 0..16 {
            scope.spawn(|| {
                while let Some(&(seed, scans, noise)) = jobs.get(next.fetch_add(1, Relaxed)) {
                    let bad = !try_varied(seed, scans, noise, 3_000_000).is_empty();
                    wrong.fetch_add(usize::from(bad), Relaxed);
                }
            });
        }
    });
    let wrong = wrong.into_inner();
    println!("{} of {} buildings correct", jobs.len() - wrong, jobs.len());
}

#[test]
fn varied_buildings_have_the_right_floors() {
    // With and without scanner positions.
    let jobs = [
        (1, 16, 0.0015),
        (4, 1, 0.005),
        (7, 16, 0.0015),
        (24, 1, 0.005),
    ];
    std::thread::scope(|scope| {
        for (seed, scans, noise) in jobs {
            scope.spawn(move || {
                let m = try_varied(seed, scans, noise, 2_500_000);
                assert!(m.is_empty(), "building {seed}: {m:?}");
            });
        }
    });
}

fn standard(name: &str, scans: u16, world_offset: [f64; 3]) -> (PathBuf, ElementsFile) {
    let o = SynthOptions {
        scans,
        points: 1_500_000,
        world_offset,
        ..Default::default()
    };
    building(name, &o)
}

#[test]
fn heights_are_exact_even_in_survey_coordinates() {
    for (name, offset) in [
        ("levels_plain", [0.0; 3]),
        ("levels_survey", [512_345.678, 4_187_654.321, 1_609.344]),
        // A floor of the building and the edge of a tile at the same height.
        ("levels_edge", [2.0, 2.0, -4.0]),
    ] {
        let (work, truth) = standard(name, 4, offset);
        thinned(&work);
        let found = find(&work, false).unwrap();
        assert!(mistakes(&found, &truth).is_empty(), "{found:?}");
        for (l, t) in found.file.levels.iter().zip(&truth.levels) {
            assert!((l.z_floor - t.z_floor - offset[2]).abs() < 0.001, "{l:?}");
            let true_ceiling = t.z_ceiling.unwrap() + offset[2];
            assert!((l.z_ceiling.unwrap() - true_ceiling).abs() < 0.001, "{l:?}");
        }
    }
}

#[test]
fn changes_by_hand_always_win() {
    let (work, _) = standard("levels_by_hand", 3, [0.0; 3]);
    let path = work.join("levels.json");
    assert!(find(&work, false).is_err(), "not thinned yet");
    thinned(&work);
    let first = find(&work, false).unwrap();
    assert!(!first.file.edited());
    let as_found = fs::read_to_string(&path).unwrap();
    // Nothing changed, so nothing is written differently.
    find(&work, false).unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), as_found);

    // Someone renames a floor, moves one and adds a mezzanine.
    let mut file = LevelsFile::load(&path).unwrap();
    file.levels[0].name = "Basement".into();
    file.levels[1].z_floor = 4.05;
    file.levels.push(LevelEntry {
        id: None,
        name: "Mezzanine".into(),
        z_floor: 2.5,
        z_ceiling: None,
    });
    let text = serde_json::to_string(&file).unwrap();
    fs::write(&path, &text).unwrap();
    let kept = find(&work, false).unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), text, "file was touched");
    let l = kept.file.resolved([0.0; 3]);
    let names: Vec<&str> = l.iter().map(|l| l.name.as_str()).collect();
    assert_eq!(names, ["Basement", "Mezzanine", "Level 2"]);
    assert!(l.iter().all(|l| l.origin == "user"));
    assert_eq!(kept.detected, first.detected);
    // Also when the scan is thinned or labeled again.
    fs::remove_dir_all(work.join("thin")).unwrap();
    thinned(&work);
    find(&work, false).unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), text);

    // A mistake is reported, and the file stays as it is.
    let broken = text.replace("\"z_floor\"", "\"z_flor\"");
    fs::write(&path, &broken).unwrap();
    let e = find(&work, false).unwrap_err().to_string();
    assert!(e.contains("z_flor") && e.contains("--reset"), "{e}");
    assert_eq!(fs::read_to_string(&path).unwrap(), broken);

    // Only an explicit reset discards it.
    let reset = find(&work, true).unwrap();
    assert!(!reset.file.edited());
    assert_eq!(fs::read_to_string(&path).unwrap(), as_found);
}

#[test]
fn floors_changed_by_hand_are_not_used_for_another_scan() {
    let (work, _) = standard("levels_other", 3, [0.0; 3]);
    thinned(&work);
    find(&work, false).unwrap();
    let path = work.join("levels.json");
    let mut file = LevelsFile::load(&path).unwrap();
    file.levels[0].name = "Ground".into();
    fs::write(&path, serde_json::to_string(&file).unwrap()).unwrap();

    let (other, _) = standard("levels_other_2", 2, [0.0, 0.0, 1.0]);
    let source = other.parent().unwrap().join("in.e57");
    let restart = IngestOptions {
        restart: true,
        ..Default::default()
    };
    ingest(&source, &work, &restart, &Progress::new()).unwrap();
    thinned(&work);
    let e = find(&work, false).unwrap_err().to_string();
    assert!(e.contains("another scan"), "{e}");
    assert!(LevelsFile::load(&path).unwrap().edited(), "edits were lost");
    let new = find(&work, true).unwrap();
    assert!((new.file.levels[0].z_floor - 1.0).abs() < 0.001);
}

/// Distance of a point from the nearest surface of the outer walls, floors and
/// slabs, with the direction of that surface.
fn nearest_shell(p: [f64; 3]) -> (f64, usize) {
    let mut best = (f64::INFINITY, 0);
    for (axis, places) in [
        (0, vec![0.0, 19.88, 20.0, 40.0]),
        (1, vec![0.0, 24.0]),
        (2, vec![0.0, 2.74, 3.7, 4.0, 6.74, 7.7]),
    ] {
        for v in places {
            let d = (p[axis] - v).abs();
            if d < best.0 {
                best = (d, axis);
            }
        }
    }
    best
}

/// Smallest angle, in degrees, between a horizontal surface at `p` and the
/// line to a scanner on the same story.
fn flattest_view(manifest: &Manifest, p: [f64; 3]) -> f64 {
    let poses = manifest.scans.iter().filter_map(|s| s.pose);
    poses
        .map(|s| s.translation)
        .filter(|s| (s[2] > 3.9) == (p[2] > 3.9))
        .map(|s| {
            let across = (s[0] - p[0]).hypot(s[1] - p[1]);
            ((s[2] - p[2]).abs() / across).atan().to_degrees()
        })
        .fold(90.0, f64::min)
}

#[test]
fn thinned_points_lie_on_surfaces_and_face_the_scanner() {
    const POINTS: u64 = 4_000_000;
    let o = SynthOptions {
        scans: 6,
        points: POINTS,
        ..Default::default()
    };
    let (work, _) = building("thin_quality", &o);
    let index = thinned(&work);
    let folder = WorkFolder::existing(&work).unwrap();
    let manifest = folder.load_complete().unwrap();
    assert_eq!(index.tiles.len(), manifest.tiles.len());
    let (mut on_shell, mut right, mut with_normal) = (0u32, 0u32, 0u32);
    let (mut flat, mut wrong_side) = (0u32, 0u32);
    let mut averaged = 0u64;
    for t in &index.tiles {
        let corner = t.key.corner();
        let records = read_thin(&folder, t).unwrap();
        assert_eq!(records.len() as u64, t.count);
        let mut cells = std::collections::HashSet::new();
        for r in records {
            averaged += u64::from(r.points());
            assert!(cells.insert(r.pos.map(|v| v / 100)), "two points in a cell");
            let p = [0, 1, 2].map(|i| corner[i] + f64::from(r.pos[i]) / 1e4);
            let (d, axis) = nearest_shell(p);
            if d > 0.004 {
                continue;
            }
            on_shell += 1;
            let Some(n) = r.normal() else { continue };
            with_normal += 1;
            assert!(r.side_known());
            if n[axis].abs() > 0.985 {
                right += 1;
                // Floors face up, ceilings and slabs down.
                if axis == 2 && r.spread() < 0.003 {
                    let floor = [0.0, 4.0].iter().any(|z| (p[2] - z).abs() < 0.01);
                    flat += 1;
                    if (n[2] > 0.0) != floor {
                        wrong_side += 1;
                        let angle = flattest_view(&manifest, p);
                        assert!(angle < 10.0, "{p:?} {n:?} seen at {angle}");
                    }
                }
            }
        }
    }
    // Hardly any cell holds more than 127 points in this sparse scan.
    assert_eq!(averaged, POINTS);
    // Far away, a scanner sees a floor at so flat an angle that either side
    // can seem to face it.
    assert!(flat > 100_000 && wrong_side * 200 < flat, "{wrong_side}");
    assert!(on_shell > 500_000);
    assert!(f64::from(with_normal) > 0.95 * f64::from(on_shell));
    assert!(
        f64::from(right) > 0.9 * f64::from(with_normal),
        "{right} of {with_normal}"
    );
}

#[test]
fn thinning_does_not_depend_on_order_threads_or_memory() {
    let (work, truth) = standard("thin_repeat", 3, [0.0; 3]);
    let read = || {
        let mut all: Vec<_> = fs::read_dir(work.join("thin"))
            .unwrap()
            .map(|e| e.unwrap().path())
            .map(|p| (p.file_name().unwrap().to_owned(), fs::read(&p).unwrap()))
            .collect();
        all.sort();
        all
    };
    let index = thinned(&work);
    let first = read();
    // Labeling puts the points in another order, and leaves the copy valid.
    let o = IngestOptions::default();
    label(&work, truth, 0.02, &o, &Progress::new()).unwrap();
    let written = fs::metadata(work.join("thin/thin.json"))
        .unwrap()
        .modified();
    assert_eq!(thinned(&work), index);
    let after = fs::metadata(work.join("thin/thin.json"))
        .unwrap()
        .modified();
    assert_eq!(written.unwrap(), after.unwrap(), "made again without need");

    // As after a kill: no index, and something half-written.
    fs::remove_file(work.join("thin/thin.json")).unwrap();
    fs::write(work.join("thin/t_0_0_0.tmp"), b"half").unwrap();
    let small = IngestOptions {
        threads: 3,
        max_ram: 256 << 20,
        ..Default::default()
    };
    thin(&work, &small, &Progress::new()).unwrap();
    assert!(read() == first, "the result differs");
}
