//! Loading from disk: memory limit, speed control, and folders that change
//! while the viewer is open.

mod common;

use common::*;
use glam::{DVec2, DVec3};
use s2p_core::elements::ElementsFile;
use s2p_core::ingest::{ingest, IngestOptions};
use s2p_core::items::ItemType;
use s2p_core::label::{label, DEFAULT_TOLERANCE_M};
use s2p_core::levels::{levels, LevelEntry, LevelsFile};
use s2p_core::manifest::WorkFolder;
use s2p_core::progress::Progress;
use s2p_core::synth::{synth, truth_path, SynthOptions};
use s2p_core::thin::thin;
use s2p_core::verify::verify;
use s2p_view::engine::{Engine, Limits, Status, View};
use s2p_view::layers::Layers;
use s2p_view::scene::Scene;
use s2p_view::watch::{read, Update, Watcher};
use std::fs;
use std::time::{Duration, Instant};

#[test]
fn memory_limit_holds_while_moving_around() {
    let work = building(
        "stream_limit",
        &SynthOptions {
            points: 6_000_000,
            ..Default::default()
        },
    );
    let scene = read(&work).unwrap();
    let limits = Limits {
        loaded_points: 2_000_000,
        still_points: 500_000,
        ..Default::default()
    };
    let mut e = engine(limits);
    let mut view = view_of(&scene);
    e.set_scene(scene);
    let first = settle(&mut e, &view);
    assert!(first.points_drawn > 300_000, "{first:?}");
    let start = picture(&mut e, &view);
    // Walk through the building, so that far more is needed than fits.
    view.camera.distance = 3.0;
    let home = view.camera;
    for i in 0..60 {
        let t = f64::from(i) / 60.0;
        view.camera.target = DVec3::new(2.0 + 36.0 * t, 2.0 + 20.0 * t, 1.5);
        view.camera.orbit(DVec2::new(40.0, 0.0), view.camera.target);
        view.moving = i % 7 != 0;
        let s = if view.moving {
            e.frame(&view)
        } else {
            settle(&mut e, &view)
        };
        assert!(s.points_loaded <= limits.loaded_points, "{s:?}");
    }
    // Back at the start the picture is the same, though parts were dropped.
    view.camera = home;
    view.moving = false;
    settle(&mut e, &view);
    view.camera.distance = view_of(e.scene()).camera.distance;
    let end = picture(&mut e, &view);
    assert!(start.difference(&end) < 0.001, "{}", start.difference(&end));
    // Nothing more to do: no endless loading and dropping.
    for _ in 0..20 {
        let s = e.frame(&view);
        assert!(!s.loading && !s.drew);
    }
}

#[test]
fn slow_cards_get_fewer_points_while_moving_and_all_when_still() {
    let work = building(
        "stream_slow",
        &SynthOptions {
            points: 6_000_000,
            ..Default::default()
        },
    );
    let scene = read(&work).unwrap();
    // Asking for the impossible is the same as having a slow card.
    let mut e = engine(Limits {
        moving_ms: 0.02,
        ..Default::default()
    });
    let mut view = view_of(&scene);
    e.set_scene(scene);
    let still = settle(&mut e, &view).points_drawn;
    assert!(still > 5_000_000);
    if e.gpu.take_frame_ms().is_none() && e.frame(&view).gpu_ms.is_none() {
        e.gpu.wait();
    }
    view.moving = true;
    let mut last = still;
    for _ in 0..60 {
        view.camera.yaw += 0.01;
        last = e.frame(&view).points_drawn;
        e.gpu.wait();
    }
    assert!(last < still / 4, "{last} of {still}");
    view.moving = false;
    // Everything is still in memory, so one call brings it all back.
    assert!(e.frame(&view).points_drawn > 5_000_000);
}

fn total(s: &Scene) -> u64 {
    s.tiles.iter().map(|t| t.count()).sum()
}

#[test]
fn the_viewer_follows_ingest_and_labeling_without_getting_in_the_way() {
    let dir = folder("stream_live");
    let file = dir.join("in.e57");
    synth(
        &file,
        &SynthOptions {
            points: 4_000_000,
            ..Default::default()
        },
        |_| (),
    )
    .unwrap();
    let elements = ElementsFile::load(&truth_path(&file)).unwrap();
    let work = dir.join("work");
    let watcher = Watcher::start(work.clone(), || ());
    let hello = watcher
        .updates
        .recv_timeout(Duration::from_secs(5))
        .unwrap();
    assert!(matches!(hello, Update::Waiting(_)));

    let writer = std::thread::spawn({
        let work = work.clone();
        move || {
            let o = IngestOptions::default();
            ingest(&file, &work, &o, &Progress::new()).unwrap();
            // Replaces the tiles over and over while the viewer reads them.
            let mut none = elements.clone();
            none.elements.clear();
            for e in [&elements, &none, &elements, &none, &elements] {
                label(&work, e.clone(), DEFAULT_TOLERANCE_M, &o, &Progress::new()).unwrap();
                std::thread::sleep(Duration::from_millis(300));
            }
        }
    });
    let mut e = engine(Limits::default());
    // A second viewer with little memory keeps the disk busy.
    let mut busy = engine(Limits {
        loaded_points: 1_500_000,
        still_points: 500_000,
        ..Default::default()
    });
    let mut updates = 0;
    let start = Instant::now();
    let mut done_at = None;
    // Goes on for two more checks after the writer has finished.
    while done_at.is_none_or(|t: Instant| t.elapsed() < Duration::from_millis(1800)) {
        assert!(start.elapsed() < Duration::from_secs(60));
        if done_at.is_none() && writer.is_finished() {
            done_at = Some(Instant::now());
        }
        for u in watcher.updates.try_iter() {
            if let Update::Scene(s) = u {
                updates += 1;
                busy.set_scene((*s).clone());
                e.set_scene(*s);
            }
        }
        if !e.scene().tiles.is_empty() {
            let mut view = view_of(e.scene());
            // Keeps the disk busy.
            view.camera.yaw = start.elapsed().as_secs_f64();
            e.frame(&view);
            view.camera.distance = 5.0;
            busy.frame(&view);
        }
        std::thread::sleep(Duration::from_millis(3));
    }
    writer.join().unwrap();
    assert!(updates >= 2, "only {updates} updates");

    // What the viewer ended up with is what the folder holds.
    let now = read(&work).unwrap();
    assert!(e.scene().settled);
    assert_eq!(total(e.scene()), 4_000_000);
    assert_eq!(e.scene().item_totals(), now.item_totals());
    assert!(now.item_totals()[ItemType::Pipe.code()] > 0);
    let view = view_of(&now);
    let mut fresh = engine(Limits::default());
    fresh.set_scene(now);
    let (a, b) = (picture(&mut e, &view), picture(&mut fresh, &view));
    assert!(a.difference(&b) < 0.001, "{}", a.difference(&b));
    verify(&work, &Progress::new()).unwrap();
}

#[test]
fn tiles_show_up_before_ingest_has_finished() {
    let work = building(
        "stream_partial",
        &SynthOptions {
            points: 500_000,
            ..Default::default()
        },
    );
    let folder = WorkFolder::existing(&work).unwrap();
    let mut m = folder.load().unwrap().unwrap();
    let all = m.tiles.len();
    m.complete = false;
    let gone: Vec<_> = m.tiles.drain(..all / 2).collect();
    m.tiles.clear();
    folder.save(&m).unwrap();
    for t in &gone {
        fs::remove_file(folder.tile_path(t.key)).unwrap();
    }
    let scene = read(&work).unwrap();
    assert!(!scene.settled);
    assert_eq!(scene.tiles.len(), all - gone.len());
    assert_eq!(
        total(&scene),
        500_000 - gone.iter().map(|t| t.count).sum::<u64>()
    );
}

#[test]
fn unreadable_elements_are_reported_and_points_still_shown() {
    let work = building(
        "stream_bad",
        &SynthOptions {
            points: 200_000,
            ..Default::default()
        },
    );
    fs::write(work.join("elements.json"), "{ not json").unwrap();
    let scene = read(&work).unwrap();
    assert!(scene.elements.is_none());
    assert!(scene.notice.unwrap().contains("elements file"));
    assert_eq!(scene.tiles.iter().map(|t| t.count()).sum::<u64>(), 200_000);
}

#[test]
fn pieces_of_replaced_tiles_are_never_mixed() {
    let o = SynthOptions {
        points: 4_000_000,
        ..Default::default()
    };
    let work = building("stream_mixed", &o);
    let scene = read(&work).unwrap();
    let mut e = engine(Limits::default());
    let mut view = view_of(&scene);
    view.style.point_scale = 0.3;
    e.set_scene(scene);
    // A tiny picture needs only the first piece of each tile.
    let tiny = View {
        size: [96, 64],
        ..view.clone()
    };
    let s = settle(&mut e, &tiny);
    assert!(s.points_loaded < 3_000_000, "{s:?}");

    // Same grouping in the end, but every tile is written anew, with its
    // points in another order.
    let elements = ElementsFile::load(&work.join("elements.json")).unwrap();
    let mut none = elements.clone();
    none.elements.clear();
    for l in [none, elements] {
        let o = IngestOptions::default();
        label(&work, l, DEFAULT_TOLERANCE_M, &o, &Progress::new()).unwrap();
    }
    // With every point drawn, the order makes no difference, but a point
    // that is missing because another one is there twice does.
    let mut fresh = engine(Limits::default());
    fresh.set_scene(read(&work).unwrap());
    let (a, b) = (picture(&mut e, &view), picture(&mut fresh, &view));
    assert_eq!(settle(&mut e, &view).points_drawn, 4_000_000);
    assert!(a.difference(&b) < 0.001, "{}", a.difference(&b));
}

/// Runs until the view is complete and nothing more is loaded ahead.
fn fill(e: &mut Engine, view: &View, limit: u64) -> Status {
    let start = Instant::now();
    loop {
        let s = e.frame(view);
        assert!(s.points_loaded <= limit, "{s:?}");
        if !s.loading && !s.loading_ahead {
            return s;
        }
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "never finished: {s:?}"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn free_memory_is_filled_and_given_back() {
    const ALL: u64 = 6_000_000;
    let work = building(
        "stream_ahead",
        &SynthOptions {
            points: ALL,
            ..Default::default()
        },
    );
    let scene = read(&work).unwrap();
    let limits = |loaded_points| Limits {
        loaded_points,
        still_points: 400_000,
        load_ahead: true,
        ..Default::default()
    };
    // Room for everything: every point ends up in memory.
    let mut e = engine(limits(9_000_000));
    let mut view = view_of(&scene);
    e.set_scene(scene);
    assert_eq!(fill(&mut e, &view, 9_000_000).points_loaded, ALL);
    // The picture is complete, so what comes on top changes nothing.
    let before = picture(&mut e, &view);
    for _ in 0..20 {
        assert!(!e.frame(&view).drew);
    }

    // Another program needs memory: gives some back at once and keeps going.
    e.set_limits(limits(3_000_000));
    let s = fill(&mut e, &view, 3_000_000);
    assert!(s.points_loaded > 2_000_000, "{s:?}");
    assert!(before.difference(&picture(&mut e, &view)) < 0.001);

    // Moving around with full memory neither exceeds it nor goes in circles.
    for i in 0..40 {
        view.camera.distance = 4.0;
        view.camera.target = DVec3::new(2.0 + f64::from(i) * 0.9, 12.0, 1.5);
        view.moving = i % 5 != 0;
        let s = if view.moving {
            e.frame(&view)
        } else {
            fill(&mut e, &view, 3_000_000)
        };
        assert!(s.points_loaded <= 3_000_000);
    }
    view.moving = false;
    let s = fill(&mut e, &view, 3_000_000);
    for _ in 0..20 {
        std::thread::sleep(Duration::from_millis(2));
        assert_eq!(e.frame(&view).points_loaded, s.points_loaded);
    }
    // And memory that becomes free again is used again.
    e.set_limits(limits(9_000_000));
    assert_eq!(fill(&mut e, &view, 9_000_000).points_loaded, ALL);
}

#[test]
fn levels_changed_by_hand_appear_while_the_viewer_is_open() {
    let o = SynthOptions {
        points: 2_000_000,
        ..Default::default()
    };
    let work = building("stream_levels", &o);
    let options = IngestOptions::default();
    thin(&work, &options, &Progress::new()).unwrap();
    let watcher = Watcher::start(work.clone(), || ());
    let next = || match watcher.updates.recv_timeout(Duration::from_secs(10)) {
        Ok(Update::Scene(s)) => s,
        Ok(Update::Waiting(why)) => panic!("{why}"),
        Err(e) => panic!("no update: {e}"),
    };
    let names = |s: &Scene| -> Vec<String> { s.levels.iter().map(|l| l.name.clone()).collect() };
    // From the elements, as long as no floors were looked for.
    let first = next();
    assert_eq!(names(&first), ["Level 1", "Level 2"]);
    let mut layers = Layers::default();
    layers.follow(&first);
    levels(&work, &options, false, &Progress::new()).unwrap();
    assert_eq!(names(&next()), ["Level 1", "Level 2"]);

    let path = work.join("levels.json");
    let text = fs::read_to_string(&path).unwrap();
    let mut file = LevelsFile::load(&path).unwrap();
    file.levels[0].name = "Ground".into();
    file.levels.push(LevelEntry {
        id: None,
        name: "Mezzanine".into(),
        z_floor: 2.5,
        z_ceiling: None,
    });
    layers.levels = vec![true, false];
    fs::write(&path, serde_json::to_string(&file).unwrap()).unwrap();
    let s = next();
    assert_eq!(names(&s), ["Ground", "Mezzanine", "Level 2"]);
    assert_eq!(s.levels[0].origin, "user");
    assert_eq!(s.levels[2].origin, "auto");
    // The choice of what to show stays with its level.
    layers.follow(&s);
    assert_eq!(layers.levels, [true, true, false]);

    // A mistake is reported, and the levels stay.
    fs::write(&path, &text[..text.len() / 2]).unwrap();
    let s = next();
    assert_eq!(names(&s), ["Ground", "Mezzanine", "Level 2"]);
    assert!(s.notice.unwrap().contains("levels.json"));
    fs::write(&path, &text).unwrap();
    let s = next();
    assert_eq!(names(&s), ["Level 1", "Level 2"]);
    assert_eq!(s.notice, None);
}
