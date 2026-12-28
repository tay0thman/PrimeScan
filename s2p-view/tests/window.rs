//! Uses the window the way a person does: mouse, checkboxes and typing.

mod common;

use common::*;
use eframe::egui::{self, pos2, vec2, Event, Key, Modifiers, MouseWheelUnit, PointerButton, Pos2};
use egui_kittest::kittest::Queryable;
use egui_kittest::Harness;
use glam::{DVec2, DVec3};
use s2p_ai::program::{Kind, Trouble};
use s2p_ai::tools::Toolbox;
use s2p_core::analyze::analyze;
use s2p_core::elements::{Element, ElementsFile};
use s2p_core::ingest::{ingest, IngestOptions};
use s2p_core::items::ItemType;
use s2p_core::manifest::WorkFolder;
use s2p_core::progress::Progress;
use s2p_core::synth::{synth, BuildingKind, SynthOptions};
use s2p_view::app::{App, Options};
use s2p_view::camera::Preset;
use s2p_view::layers::Layers;
use s2p_view::tape::{Measure, Mode, NoClear};
use s2p_view::tasks::{Outcome, Task};
use s2p_view::units::Units;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const MIDDLE: Pos2 = pos2(500.0, 400.0);

fn window(folder: PathBuf) -> Harness<'static, App> {
    let mut h = Harness::builder()
        .with_size(vec2(1300.0, 850.0))
        .wgpu_setup(s2p_view::gpu::window_setup())
        .build_eframe(|cc| {
            let options = Options {
                folder: Some(folder),
                benchmark: false,
                started: Instant::now(),
            };
            App::new(cc, options).unwrap()
        });
    let start = Instant::now();
    while h.state().status.points_drawn == 0 {
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "nothing appeared"
        );
        std::thread::sleep(Duration::from_millis(5));
        h.step();
    }
    calm(&mut h);
    h
}

/// Waits until the view is still and complete.
fn calm(h: &mut Harness<'_, App>) {
    let start = Instant::now();
    loop {
        std::thread::sleep(Duration::from_millis(5));
        h.step();
        let app = h.state();
        let is_still = !app.status.loading && !app.checks.is_aiming();
        if start.elapsed() > Duration::from_millis(250) && is_still {
            return;
        }
        assert!(start.elapsed() < Duration::from_secs(20), "never finished");
    }
}

fn save(h: &mut Harness<'_, App>, name: &str) {
    let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}.png"));
    h.render().unwrap().save(path).unwrap();
}

fn click(h: &mut Harness<'_, App>, label: &str) {
    h.get_by_label(label).click();
    h.step();
    h.step();
}

fn drag(h: &mut Harness<'_, App>, button: PointerButton, modifiers: Modifiers, by: egui::Vec2) {
    let press = |pos, pressed| Event::PointerButton {
        pos,
        button,
        pressed,
        modifiers,
    };
    h.event(Event::ModifiersChanged(modifiers));
    h.event(Event::PointerMoved(MIDDLE));
    h.event(press(MIDDLE, true));
    h.step();
    for i in 1..=5 {
        h.event(Event::PointerMoved(MIDDLE + by * (i as f32 / 5.0)));
        h.step();
    }
    h.event(press(MIDDLE + by, false));
    h.step();
    h.event(Event::ModifiersChanged(Modifiers::NONE));
    h.step();
}

fn drag_from(h: &mut Harness<'_, App>, from: Pos2, by: egui::Vec2) {
    let press = |pos, pressed| Event::PointerButton {
        pos,
        button: PointerButton::Primary,
        pressed,
        modifiers: Modifiers::NONE,
    };
    h.event(Event::PointerMoved(from));
    h.step();
    h.event(press(from, true));
    h.step();
    for i in 1..=8 {
        h.event(Event::PointerMoved(from + by * (i as f32 / 8.0)));
        h.step();
    }
    h.event(press(from + by, false));
    h.step();
    h.step();
}

/// All points off and on again, by mouse and by key.
#[test]
fn one_switch_hides_all_point_clouds() {
    let o = SynthOptions {
        points: 2_000_000,
        ..Default::default()
    };
    let mut h = window(building("window_points", &o));
    click(&mut h, "Pipes: points");
    let choices = h.state().layers.items;
    click(&mut h, "Show point clouds");
    calm(&mut h);
    save(&mut h, "window_no_points");
    assert!(!h.state().layers.points);
    assert_eq!(h.state().status.points_drawn, 0);
    assert_eq!(h.state().layers.items, choices);
    h.key_press(Key::P);
    h.step();
    calm(&mut h);
    assert!(h.state().layers.points);
    assert!(h.state().status.points_drawn > 0);
    assert_eq!(h.state().layers.items, choices);
}

/// Types are in the order of the alphabet, and each can be made see-through.
#[test]
fn types_become_ghosts() {
    let o = SynthOptions {
        points: 2_000_000,
        ..Default::default()
    };
    let mut h = window(building("window_ghosts", &o));
    let height = |h: &Harness<'_, App>, name: &str| {
        let label = format!("{name}: ghost");
        h.get_by_label(&label).rect().center().y
    };
    let order = ["Ducts", "Pipes", "Unclassified"].map(|t| height(&h, t));
    assert!(order.is_sorted(), "{order:?}");

    let before = h.state().layers.clone();
    let color = |h: &mut Harness<'_, App>| h.render().unwrap().get_pixel(430, 380).0;
    let solid = color(&mut h);
    click(&mut h, "Unclassified: ghost");
    let ghosts = |h: &Harness<'_, App>| {
        let on = |t: &ItemType| h.state().layers.item(*t).ghost;
        ItemType::ALL.into_iter().filter(on).collect::<Vec<_>>()
    };
    assert_eq!(ghosts(&h), [ItemType::Unclassified]);
    calm(&mut h);
    save(&mut h, "window_ghosts");
    let ghost = color(&mut h);
    assert!(ghost[0] + 60 < solid[0], "{solid:?} {ghost:?}");
    click(&mut h, "Ghost");
    assert!(ghosts(&h).len() >= order.len());
    click(&mut h, "Ghost");
    assert_eq!(h.state().layers, before);
}

fn click_at(h: &mut Harness<'_, App>, pos: Pos2) {
    h.event(Event::PointerMoved(pos));
    h.step();
    for pressed in [true, false] {
        h.event(Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        });
        h.step();
    }
}

/// Stands at a place and looks at another one.
fn stand(h: &mut Harness<'_, App>, eye: DVec3, at: DVec3) {
    let d = at - eye;
    let camera = &mut h.state_mut().camera;
    camera.parallel = false;
    camera.target = at;
    camera.distance = d.length();
    camera.yaw = d.y.atan2(d.x);
    camera.pitch = (d.z / d.length()).asin();
    // The view must not be fitted again.
    drag(h, PointerButton::Secondary, Modifiers::NONE, vec2(8.0, 0.0));
    let camera = &mut h.state_mut().camera;
    (camera.target, camera.distance) = (at, d.length());
    camera.yaw = d.y.atan2(d.x);
    calm(h);
}

/// Where a place appears in the window.
fn on_screen(h: &Harness<'_, App>, place: DVec3) -> Pos2 {
    let app = h.state();
    // The picture fills what the panels leave free.
    let area = app.picture_area;
    let scale = f64::from(h.ctx.pixels_per_point());
    let size = DVec2::new(area.width().into(), area.height().into()) * scale;
    let line = app.camera.line_on_screen([place; 2], size, 0.0).unwrap();
    area.min + vec2((line[0].x / scale) as f32, (line[0].y / scale) as f32)
}

/// The next measurement, or why there is none.
fn measured(h: &mut Harness<'_, App>, before: usize) -> Result<Measure, NoClear> {
    let start = Instant::now();
    loop {
        // Gives the search for the scanned point time as well.
        std::thread::sleep(Duration::from_millis(20));
        h.run_steps(2);
        let tape = &h.state().tape;
        if let Some(why) = tape.trouble {
            return Err(why);
        }
        if tape.done.len() > before && start.elapsed() > Duration::from_millis(300) {
            return Ok(tape.done[tape.done.len() - 1].clone());
        }
        assert!(start.elapsed() < Duration::from_secs(10), "no answer");
    }
}

/// Known heights and lengths, measured with the mouse in a room.
#[test]
fn the_tape_measures_what_is_there() {
    let o = SynthOptions {
        points: 6_000_000,
        ..Default::default()
    };
    let work = building("window_tape", &o);
    let truth = ElementsFile::load(&work.join("elements.json")).unwrap();
    let mut h = window(work);
    let near = |a: f64, b: f64| assert!((a - b).abs() < 0.003, "{a} is not {b}");

    // A duct of the ground floor, and a place beside it to stand.
    let level = &truth.levels[0];
    let (floor, ceiling) = (level.z_floor, level.z_ceiling.unwrap());
    let duct = (truth.elements.iter())
        .find(|e| e.class == ItemType::Duct && e.level == level.id)
        .unwrap();
    let (a, b) = duct.shape.ends();
    let (a, b) = (DVec3::from_array(a), DVec3::from_array(b));
    let middle = (a + b) / 2.0;
    let aside = DVec3::Z.cross((b - a).normalize());
    let eye = (middle + aside * 2.0).truncate().extend(floor + 1.6);
    // What is lowest over a place, by the model.
    let lowest = |h: &Harness<'_, App>, at: DVec3| {
        let bodies = h.state().engine().bodies().iter();
        let from = at.truncate().extend(floor + 0.1);
        let hit = bodies.filter_map(|b| b.hit(from, DVec3::Z));
        hit.min_by(f64::total_cmp).unwrap() + from.z
    };

    // From the floor up, and from the duct down.
    let under = middle.truncate().extend(floor);
    stand(&mut h, eye, under);
    h.key_press(Key::M);
    h.key_press(Key::C);
    h.run_steps(2);
    assert_eq!(h.state().tape.mode, Mode::Clearance);
    let at = on_screen(&h, under);
    click_at(&mut h, at);
    let up = measured(&mut h, 0).unwrap();
    near(up.from.z, floor);
    near(up.to().z, lowest(&h, up.from));
    let over = up.overhead.clone().unwrap();
    assert!(
        over.floor_seen && over.under.as_deref() == Some("duct"),
        "{over:?}"
    );
    save(&mut h, "window_tape_up");

    let bottom = middle.truncate().extend(up.to().z);
    stand(&mut h, eye, bottom);
    let at = on_screen(&h, bottom);
    click_at(&mut h, at);
    let down = measured(&mut h, 1).unwrap();
    near(down.length(), up.length());
    save(&mut h, "window_tape_down");

    // Room height in the half with a ceiling: two places not over each other.
    let office = DVec3::new(24.0, 6.0, floor + 1.6);
    stand(&mut h, office, office + DVec3::Y * 5.0);
    let (low, high) = (
        DVec3::new(24.0, 11.0, floor),
        DVec3::new(24.6, 10.0, ceiling),
    );
    h.key_press(Key::Z);
    h.run_steps(2);
    let at = on_screen(&h, low);
    click_at(&mut h, at);
    assert!(h.state().tape.start.is_some());
    let at = on_screen(&h, high);
    h.event(Event::PointerMoved(at));
    h.run_steps(3);
    save(&mut h, "window_tape_pulled");
    click_at(&mut h, at);
    let height = measured(&mut h, 2).unwrap();
    near(height.length(), ceiling - floor);
    assert_eq!(height.change().truncate(), DVec2::ZERO);

    // Free: the same two places. The key pressed again frees the tape.
    h.key_press(Key::Z);
    h.run_steps(2);
    assert_eq!(h.state().tape.mode, Mode::Free);
    for place in [low, high] {
        let at = on_screen(&h, place);
        click_at(&mut h, at);
    }
    let free = measured(&mut h, 3).unwrap();
    assert!(
        (free.length() - low.distance(high)).abs() < 0.03,
        "{free:?}"
    );
    near(free.change().z, ceiling - floor);
    save(&mut h, "window_tape_list");

    // The model alone, without its points.
    h.key_press(Key::P);
    calm(&mut h);
    stand(&mut h, eye, middle);
    h.key_press(Key::X);
    h.run_steps(2);
    for i in [-0.3, 0.3] {
        let side = middle + aside * 0.305;
        let at = on_screen(&h, side + (b - a).normalize() * i);
        click_at(&mut h, at);
    }
    let along = measured(&mut h, 4).unwrap();
    assert_eq!((along.change().y, along.change().z), (0.0, 0.0));
    // Sideways, the mouse is as exact as a pixel is large.
    let length = 0.6 * (b - a).normalize().x.abs();
    assert!((along.length() - length).abs() < 0.01, "{along:?}");
    save(&mut h, "window_tape_model");
    assert_eq!(h.state().selected, None, "a click must not select");

    // Removing one, giving up a tape, and leaving.
    click(&mut h, "Remove measurement 2");
    assert_eq!(h.state().tape.done.len(), 4);
    let at = on_screen(&h, middle);
    click_at(&mut h, at);
    assert!(h.state().tape.start.is_some());
    h.key_press(Key::Escape);
    h.run_steps(2);
    assert!(h.state().tape.on && h.state().tape.start.is_none());
    h.key_press(Key::Escape);
    h.run_steps(2);
    assert!(!h.state().tape.on && h.state().tape.done.len() == 4);
    click(&mut h, "Measure");
    click(&mut h, "Clear all");
    assert!(h.state().tape.done.is_empty());
}

/// Plays what a 3D mouse reports while its cap is held, and lets it go.
fn hold_cap(h: &mut Harness<'_, App>, axes: [i16; 6]) {
    let report = |axes: [i16; 6]| {
        let mut bytes = vec![1u8];
        bytes.extend(axes.iter().flat_map(|v| v.to_le_bytes()));
        bytes
    };
    for _ in 0..12 {
        h.state().space_mouse.report(&report(axes));
        std::thread::sleep(Duration::from_millis(10));
        h.step();
    }
    h.state().space_mouse.report(&report([0; 6]));
    h.run_steps(2);
}

#[test]
fn a_3d_mouse_moves_the_view() {
    let o = SynthOptions {
        points: 2_000_000,
        ..Default::default()
    };
    let mut h = window(building("window_cap", &o));
    let start = h.state().camera;
    let size = DVec2::new(970.0, 800.0);
    // The place in the middle of the picture, which the cap seems to hold.
    let held = {
        let app = h.state();
        let ranges = app.engine().gpu.read_ranges([485, 400], 6);
        let depth = ranges.into_iter().fold(f32::INFINITY, f32::min);
        app.camera.point_at(size / 2.0, size, 0.0, depth.into())
    };
    let seen = |h: &Harness<'_, App>| {
        let camera = h.state().camera;
        camera.line_on_screen([held; 2], size, 0.0).unwrap()[0] - size / 2.0
    };
    let away = |h: &Harness<'_, App>| h.state().camera.eye(0.0).distance(held);

    // Right, up and closer, as the device counts: right, toward me, down.
    let reset = |h: &mut Harness<'_, App>| {
        h.state_mut().camera = start;
        // What the cap holds is looked up in the picture.
        calm(h);
    };
    hold_cap(&mut h, [350, 0, 0, 0, 0, 0]);
    let at = seen(&h);
    assert!(at.x > 8.0 && at.y.abs() < 5.0, "{at}");
    let stopped = h.state().camera;
    h.run_steps(5);
    assert_eq!(h.state().camera, stopped, "it must stop with the cap");
    reset(&mut h);
    hold_cap(&mut h, [0, 0, -350, 0, 0, 0]);
    let at = seen(&h);
    assert!(at.y < -8.0 && at.x.abs() < 5.0, "{at}");
    reset(&mut h);
    let before = away(&h);
    hold_cap(&mut h, [0, 350, 0, 0, 0, 0]);
    assert!(away(&h) < 0.99 * before, "{} {before}", away(&h));

    // Turned, it stays in the middle. Counterclockwise as seen from above is
    // clockwise for the device, whose axis points down.
    reset(&mut h);
    hold_cap(&mut h, [0, 0, 0, 0, 0, -350]);
    assert!(seen(&h).length() < 5.0, "{}", seen(&h));
    let turned = (start.yaw - h.state().camera.yaw).rem_euclid(std::f64::consts::TAU);
    assert!((0.01..0.6).contains(&turned), "{turned}");
    assert_eq!(h.state().camera.pitch, start.pitch);
    reset(&mut h);
    hold_cap(&mut h, [0, 0, 0, 350, 0, 0]);
    assert!(h.state().camera.pitch < start.pitch - 0.01);

    // Flying, everything goes the other way, and turning is on the spot.
    h.state_mut().settings.cap.fly = true;
    reset(&mut h);
    hold_cap(&mut h, [350, 0, 0, 0, 0, 0]);
    assert!(seen(&h).x < -8.0, "{}", seen(&h));
    reset(&mut h);
    hold_cap(&mut h, [0, 0, 0, 0, 0, -350]);
    let eye = h.state().camera.eye(0.0);
    assert!(eye.distance(start.eye(0.0)) < 0.01, "{eye}");
    // One direction reversed.
    h.state_mut().settings.cap.reverse[0] = true;
    reset(&mut h);
    hold_cap(&mut h, [350, 0, 0, 0, 0, 0]);
    assert!(seen(&h).x > 8.0, "{}", seen(&h));

    // The driver's own wheel does not count while the cap is held.
    let wheel = || egui::RawInput {
        events: vec![Event::MouseWheel {
            unit: MouseWheelUnit::Line,
            source: egui::MouseWheelSource::Wheel,
            delta: vec2(0.0, 1.0),
            phase: egui::TouchPhase::Move,
            modifiers: Modifiers::NONE,
        }],
        ..Default::default()
    };
    let ctx = h.ctx.clone();
    let mut input = wheel();
    eframe::App::raw_input_hook(h.state_mut(), &ctx, &mut input);
    assert!(input.events.is_empty());
    std::thread::sleep(Duration::from_millis(450));
    let mut input = wheel();
    eframe::App::raw_input_hook(h.state_mut(), &ctx, &mut input);
    assert_eq!(input.events.len(), 1);

    click(&mut h, "3D mouse");
    calm(&mut h);
    save(&mut h, "window_cap");
    h.get_by_label("Usual settings").scroll_to_me();
    calm(&mut h);
    click(&mut h, "Usual settings");
    assert_eq!(h.state().settings.cap, Default::default());
    // Its button to see everything again.
    assert_ne!(h.state().camera.target, start.target);
    h.state().space_mouse.report(&[3, 2, 0]);
    h.run_steps(3);
    assert!(h.state().camera.target.distance(start.target) < 1e-9);
}

/// Holds a key for some pictures, and says for how many seconds.
fn hold_key(h: &mut Harness<'_, App>, modifiers: Modifiers, key: Key) -> f64 {
    let start = Instant::now();
    h.event(Event::ModifiersChanged(modifiers));
    h.key_down(key);
    for _ in 0..15 {
        std::thread::sleep(Duration::from_millis(10));
        h.step();
    }
    h.key_up(key);
    h.event(Event::ModifiersChanged(Modifiers::NONE));
    h.step();
    let seconds = start.elapsed().as_secs_f64();
    arrive(h);
    seconds
}

/// Waits until the eyes have followed the feet.
fn arrive(h: &mut Harness<'_, App>) {
    let start = Instant::now();
    loop {
        let before = h.state().camera;
        calm(h);
        if h.state().camera == before {
            return;
        }
        assert!(start.elapsed() < Duration::from_secs(10), "never arrives");
    }
}

#[test]
fn arrow_keys_walk_through_the_building() {
    const EYES: f64 = 1.65;
    let o = SynthOptions {
        points: 2_000_000,
        ..Default::default()
    };
    let mut h = window(building("window_walk", &o));
    let floors: Vec<f64> = {
        let scene = h.state().engine().scene();
        scene.levels.iter().map(|l| l.z_floor).collect()
    };
    assert!(floors.len() >= 2, "{floors:?}");
    let eye = |h: &Harness<'_, App>| h.state().camera.eye(0.0);
    let none = Modifiers::NONE;

    // From above the building, down to a floor, looking straight ahead.
    let above = eye(&h);
    assert!(above.z > floors[1] + 5.0);
    hold_key(&mut h, none, Key::ArrowUp);
    let at = eye(&h);
    let feet = at.z - EYES;
    assert!(floors.iter().any(|z| (z - feet).abs() < 0.05), "{at}");
    assert!(h.state().camera.pitch.abs() < 0.01);

    // Forward and back at the same height, no matter where one looks.
    let (from, to) = (DVec3::new(12.0, 8.0, 1.9), DVec3::new(20.0, 8.0, 0.9));
    stand(&mut h, from, to);
    let ahead = DVec2::from_angle(h.state().camera.yaw);
    let pitch = h.state().camera.pitch;
    let start = eye(&h);
    let seconds = hold_key(&mut h, none, Key::ArrowUp);
    let at = eye(&h);
    let way = (at - start).truncate();
    assert!(way.dot(ahead) > 0.1 && way.dot(ahead) < 2.2 * seconds + 0.1);
    assert!(way.perp_dot(ahead).abs() < 0.01, "{way}");
    assert!((at.z - floors[0] - EYES).abs() < 0.03, "{at}");
    assert_eq!(h.state().camera.pitch, pitch);
    save(&mut h, "window_walk");
    h.run_steps(5);
    assert_eq!(eye(&h), at, "it must stop with the key");
    hold_key(&mut h, none, Key::ArrowDown);
    assert!((eye(&h) - at).truncate().dot(ahead) < -0.1);

    // Shift is faster.
    let speed = |h: &mut Harness<'_, App>, modifiers| {
        stand(h, from, to);
        let start = eye(h);
        let seconds = hold_key(h, modifiers, Key::ArrowUp);
        (eye(h) - start).truncate().length() / seconds
    };
    let (slow, fast) = (speed(&mut h, none), speed(&mut h, Modifiers::SHIFT));
    assert!(fast > 1.8 * slow, "{slow} {fast}");

    // Left turns to the left, on the spot.
    let (start, yaw) = (eye(&h), h.state().camera.yaw);
    hold_key(&mut h, none, Key::ArrowLeft);
    let turned = h.state().camera.yaw - yaw;
    assert!((0.05..0.6).contains(&turned), "{turned}");
    assert!(eye(&h).distance(start) < 0.01);
    hold_key(&mut h, none, Key::ArrowRight);
    assert!(h.state().camera.yaw - yaw < turned - 0.05);

    // Ctrl steps sideways and moves the eyes up and down, without turning.
    let ctrl = Modifiers {
        ctrl: true,
        command: true,
        ..none
    };
    stand(&mut h, from, to);
    hold_key(&mut h, none, Key::ArrowUp);
    let (start, look) = (eye(&h), [h.state().camera.yaw, h.state().camera.pitch]);
    let ahead = DVec2::from_angle(look[0]);
    hold_key(&mut h, ctrl, Key::ArrowRight);
    let way = eye(&h) - start;
    assert!(way.truncate().perp_dot(ahead) > 0.1, "{way}");
    assert!(
        way.truncate().dot(ahead).abs() < 0.01 && way.z.abs() < 0.01,
        "{way}"
    );
    hold_key(&mut h, ctrl, Key::ArrowLeft);
    let back = (eye(&h) - start).truncate().perp_dot(ahead);
    assert!(back < way.truncate().perp_dot(ahead) - 0.1, "{back}");
    let start = eye(&h);
    hold_key(&mut h, ctrl, Key::ArrowUp);
    let way = eye(&h) - start;
    assert!(way.z > 0.05 && way.truncate().length() < 0.01, "{way}");
    // It stays that high while walking on.
    let start = eye(&h);
    hold_key(&mut h, none, Key::ArrowUp);
    let way = eye(&h) - start;
    assert!(
        way.z.abs() < 0.01 && way.truncate().dot(ahead) > 0.1,
        "{way}"
    );
    // Not through the slab or the floor.
    for (key, range) in [(Key::ArrowUp, 2.0..4.0), (Key::ArrowDown, 0.15..0.25)] {
        for _ in 0..12 {
            hold_key(&mut h, ctrl | Modifiers::SHIFT, key);
        }
        let high = eye(&h).z - floors[0];
        assert!(range.contains(&high), "{key:?} {high}");
    }
    assert_eq!([h.state().camera.yaw, h.state().camera.pitch], look);
    stand(&mut h, from, to);
    hold_key(&mut h, none, Key::ArrowUp);
    assert!((eye(&h).z - floors[0] - EYES).abs() < 0.03, "{}", eye(&h));

    // Up and down a floor, and no further than there are any.
    let on = |h: &Harness<'_, App>| eye(h).z - EYES;
    for (key, floor) in [(Key::PageUp, 1), (Key::PageDown, 0), (Key::PageDown, 0)] {
        h.key_press(key);
        h.run_steps(2);
        arrive(&mut h);
        assert!((on(&h) - floors[floor]).abs() < 0.05, "{key:?} {}", on(&h));
    }

    // From a drawing into the place in its middle.
    click(&mut h, "Top");
    calm(&mut h);
    assert!(h.state().camera.parallel);
    // In a drawing, Ctrl moves the paper.
    let start = h.state().camera;
    hold_key(&mut h, ctrl, Key::ArrowRight);
    let now = h.state().camera;
    assert!(now.parallel && now.target != start.target);
    assert_eq!(
        [now.yaw, now.pitch, now.distance],
        [start.yaw, start.pitch, start.distance]
    );
    hold_key(&mut h, none, Key::ArrowUp);
    assert!(!h.state().camera.parallel && h.state().camera.pitch == 0.0);
}

/// Pushes every side of the limit box inward by its arrow.
fn limit_box_by_mouse(h: &mut Harness<'_, App>) {
    click(h, "Limit box");
    calm(h);
    let start = h.state().layers.limit.unwrap();
    let camera = h.state().camera;
    save(h, "window_box");
    assert_eq!(h.state().arrows.len(), 6);
    for i in 0..6 {
        let before = h.state().layers.limit.unwrap();
        let a = h.state().arrows[i];
        let inward = (a.from - a.to).normalized() * 40.0;
        drag_from(h, a.from + (a.to - a.from) * 0.5, inward);
        let after = h.state().layers.limit.unwrap();
        // One size shrinks, by what the mouse moved on that line.
        let change = (before.half - after.half).to_array();
        assert_eq!(
            change.iter().filter(|c| **c > 0.02).count(),
            1,
            "{change:?}"
        );
        assert_eq!(
            change.iter().filter(|c| **c == 0.0).count(),
            2,
            "{change:?}"
        );
        let b = h.state().arrows[i];
        let off = (b.from - a.from - inward).length();
        assert!(off < 2.0, "side {i} is {off} pixels from the mouse");
    }
    assert_eq!(h.state().camera, camera, "the view must stay");
    calm(h);
    save(h, "window_box_small");

    // Off and on again keeps the box; a drag elsewhere does nothing.
    let small = h.state().layers.limit;
    click(h, "Limit box");
    assert_eq!(h.state().layers.limit, None);
    assert!(h.state().arrows.is_empty());
    click(h, "Limit box");
    assert_eq!(h.state().layers.limit, small);
    drag_from(h, pos2(200.0, 700.0), vec2(60.0, -20.0));
    assert_eq!(h.state().layers.limit, small);
    click(h, "Zoom to fit");
    calm(h);
    save(h, "window_box_fitted");
    assert!(h.state().camera.distance < camera.distance);
    click(h, "Whole scan");
    assert_eq!(h.state().layers.limit, Some(start));
    click(h, "Limit box");
    click(h, "Zoom to fit");
    calm(h);
}

#[test]
fn a_person_can_use_the_window() {
    let o = SynthOptions {
        scans: 3,
        points: 3_000_000,
        ..Default::default()
    };
    let mut h = window(building("window", &o));
    save(&mut h, "window_start");

    // Layers.
    click(&mut h, "Pipes: points");
    assert!(!h.state().layers.item(ItemType::Pipe).points);
    assert!(h.state().layers.item(ItemType::Pipe).model);
    click(&mut h, "Pipes: model");
    assert!(!h.state().layers.item(ItemType::Pipe).model);
    click(&mut h, "Level 2");
    assert_eq!(h.state().layers.levels, [true, false]);
    click(&mut h, "None");
    assert_eq!(h.state().layers.scans, [false; 3]);
    click(&mut h, "Show everything");
    let mut all = Layers::default();
    all.follow(h.state().engine().scene());
    assert_eq!(h.state().layers, all);

    // Height slice, typed in feet and inches.
    click(&mut h, "Limit height");
    let top = h.state().layers.slice.unwrap()[1];
    let shown = Units::FeetInches.length(top);
    h.get_by_value(&shown).click();
    h.run_steps(2);
    h.key_press_modifiers(Modifiers::COMMAND, Key::A);
    h.event(Event::Text("8'-6\"".into()));
    h.key_press(Key::Enter);
    h.run_steps(3);
    let top = h.state().layers.slice.unwrap()[1];
    assert!((top - 8.5 * 0.3048).abs() < 1e-9, "{top}");
    calm(&mut h);
    save(&mut h, "window_slice");

    // Units.
    assert!(h.query_by_label("Metric").is_some());
    click(&mut h, "Metric");
    assert_eq!(h.state().settings.units, Units::Metric);
    assert!(h.query_by_value("2.591 m").is_some());
    click(&mut h, "Feet and inches");
    click(&mut h, "Limit height");

    limit_box_by_mouse(&mut h);

    // Mouse in a perspective view.
    let before = h.state().camera;
    drag(
        &mut h,
        PointerButton::Secondary,
        Modifiers::NONE,
        vec2(80.0, 20.0),
    );
    let turned = h.state().camera;
    assert!(turned.yaw != before.yaw && turned.pitch != before.pitch);
    drag(
        &mut h,
        PointerButton::Secondary,
        Modifiers::SHIFT,
        vec2(80.0, 20.0),
    );
    let panned = h.state().camera;
    assert!(panned.yaw == turned.yaw && panned.target != turned.target);
    drag(
        &mut h,
        PointerButton::Middle,
        Modifiers::NONE,
        vec2(-40.0, 0.0),
    );
    assert!(h.state().camera.yaw == turned.yaw && h.state().camera.target != panned.target);
    let far = h.state().camera.eye(0.0).distance(h.state().camera.target);
    for _ in 0..4 {
        h.event(Event::PointerMoved(MIDDLE));
        h.event(Event::MouseWheel {
            unit: MouseWheelUnit::Line,
            source: egui::MouseWheelSource::Wheel,
            delta: vec2(0.0, 1.0),
            phase: egui::TouchPhase::Move,
            modifiers: Modifiers::NONE,
        });
        h.run_steps(8);
    }
    let near = h.state().camera.eye(0.0).distance(h.state().camera.target);
    assert!(near < far * 0.8, "{near} {far}");

    // In a parallel view the right button pans, as in Rhino.
    click(&mut h, "Top");
    assert!(h.state().camera.parallel);
    let before = h.state().camera;
    drag(
        &mut h,
        PointerButton::Secondary,
        Modifiers::NONE,
        vec2(30.0, 30.0),
    );
    let after = h.state().camera;
    assert!(after.yaw == before.yaw && after.target != before.target);
}

#[test]
fn clicking_a_pipe_shows_its_size() {
    let o = SynthOptions {
        points: 2_000_000,
        ..Default::default()
    };
    let mut h = window(building("window_pick", &o));
    // Look at the pipes of the ground floor from below.
    let app = h.state_mut();
    app.camera.look(Preset::Top);
    app.camera.pitch = std::f64::consts::FRAC_PI_2;
    app.layers.only(ItemType::Pipe);
    app.layers.levels[1] = false;
    calm(&mut h);
    save(&mut h, "window_pipes");
    let image = h.render().unwrap();
    let scale = h.ctx.pixels_per_point();
    let pipe = (60..700)
        .flat_map(|y| (60..900).map(move |x| (x, y)))
        .find(|&(x, y)| {
            // Two orange pixels below each other: not just an outline.
            [0, 1].iter().all(|d| {
                let p = image.get_pixel(x, y + d).0;
                p[0] > 150 && p[2] < 80 && p[1] < 140
            })
        });
    let (x, y) = pipe.expect("no pipe on screen");
    let at = pos2(x as f32 + 0.5, y as f32 + 0.5) / scale;
    for pressed in [true, false] {
        h.event(Event::PointerMoved(at));
        h.event(Event::PointerButton {
            pos: at,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        });
        h.step();
    }
    h.run_steps(3);
    assert!(h.state().selected.is_some());
    assert!(h.query_by_label_contains("NPS").is_some());
    save(&mut h, "window_selected");
    h.key_press(Key::Escape);
    h.run_steps(2);
    assert!(h.state().selected.is_none());
}

/// Waits for the task that was started, and returns what it said.
fn finish(h: &mut Harness<'_, App>) -> Outcome {
    let start = Instant::now();
    assert!(h.state().task.is_some(), "nothing was started");
    while h.state().task.is_some() {
        assert!(start.elapsed() < Duration::from_secs(120), "never finished");
        std::thread::sleep(Duration::from_millis(20));
        h.step();
    }
    h.state().outcome.clone().unwrap()
}

/// Waits until the window shows what the folder holds.
fn follow(h: &mut Harness<'_, App>, ready: impl Fn(&App) -> bool) {
    let start = Instant::now();
    while !ready(h.state()) {
        assert!(start.elapsed() < Duration::from_secs(20), "never shown");
        std::thread::sleep(Duration::from_millis(20));
        h.step();
    }
    calm(h);
}

fn has_model(app: &App) -> bool {
    let scene = app.engine().scene();
    scene.settled && scene.elements.is_some()
}

#[test]
fn a_scan_is_analyzed_in_the_limit_box_and_saved() {
    let dir = folder("window_analyze");
    let (scan, work) = (dir.join("in.e57"), dir.join("work"));
    let o = SynthOptions {
        scans: 1,
        points: 9_000_000,
        seed: 2,
        building: BuildingKind::Offices,
        ..Default::default()
    };
    synth(&scan, &o, |_| ()).unwrap();
    ingest(&scan, &work, &IngestOptions::default(), &Progress::new()).unwrap();
    let mut h = window(work.clone());
    assert!(!has_model(h.state()));

    // Only one half, as set by the limit box.
    click(&mut h, "Limit box");
    let limit = h.state_mut().layers.limit.as_mut().unwrap();
    limit.half.x /= 2.0;
    limit.center.x -= limit.half.x;
    let mut region = limit.region();
    // The hidden half of a wall can be on the other side of the edge.
    region.half = region.half.map(|v| v + 0.4);
    h.step();
    click(&mut h, "Analyze current scan");
    assert!(h.query_by_label("Stop").is_some());
    // The log can be followed while it works, up to the last step.
    let start = Instant::now();
    let mut seen = 0;
    while seen < 2 && h.state().task.is_some() {
        assert!(start.elapsed() < Duration::from_secs(120), "no log");
        std::thread::sleep(Duration::from_millis(10));
        h.step();
        let line = ["Searching", "Telling lights"][seen];
        if h.query_all_by_label_contains(line).next().is_some() {
            save(&mut h, ["window_working", "window_working_late"][seen]);
            seen += 1;
        }
    }
    assert_eq!(seen, 2);
    let Outcome::Done(told) = finish(&mut h) else {
        panic!("{:?}", h.state().outcome);
    };
    assert!(
        told.starts_with("Found") && told.contains("walls"),
        "{told}"
    );
    follow(&mut h, has_model);
    let found = ElementsFile::load(&work.join("elements.json")).unwrap();
    assert!(found.elements.len() > 5);
    assert!(found.elements.iter().all(|e| region.has(e)));
    save(&mut h, "window_analyzed");
    click(&mut h, "Log");
    assert!(h.query_by_label_contains("Finding ducts").is_some());
    save(&mut h, "window_log");
    click(&mut h, "OK");
    assert!(h.state().outcome.is_none());

    // Then everything.
    click(&mut h, "Limit box");
    click(&mut h, "Analyze current scan");
    assert!(matches!(finish(&mut h), Outcome::Done(_)));
    let all = ElementsFile::load(&work.join("elements.json")).unwrap();
    assert!(all.elements.len() > found.elements.len());
    let n = all.elements.len();
    follow(&mut h, |a| {
        let file = &a.engine().scene().elements;
        has_model(a) && file.as_ref().is_some_and(|f| f.elements.len() == n)
    });
    save(&mut h, "window_analyzed_all");

    // The choices for saving. The dialogs of Windows can not be used here.
    click(&mut h, "Save project...");
    assert!(h
        .query_by_label_contains("opens with the model only")
        .is_some());
    click(&mut h, "Include the original scan");
    assert!(h
        .query_by_label_contains("opens with all its points")
        .is_some());
    save(&mut h, "window_save");
    click(&mut h, "Cancel");
    for (name, scans) in [("small", vec![]), ("full", vec![scan.clone()])] {
        let out = dir.join(name);
        let task = Task::Save {
            work: work.clone(),
            out: out.clone(),
            scans,
            detailed: false,
        };
        h.state_mut().start(task);
        assert!(matches!(finish(&mut h), Outcome::Done(_)));
    }

    // Both can be opened: one shows only the model.
    h.state_mut().open(dir.join("small"));
    follow(&mut h, |a| {
        has_model(a) && a.engine().scene().tiles.is_empty()
    });
    assert_eq!(h.state().status.points_drawn, 0);
    save(&mut h, "window_model_only");
    let colored = |h: &mut Harness<'_, App>| {
        let image = h.render().unwrap();
        let pixels = image.pixels().map(|p| p.0);
        pixels
            .filter(|p| p[0] > 90 && p[0] > p[2].saturating_add(10))
            .count()
    };
    assert!(colored(&mut h) > 20_000);
    h.state_mut().open(dir.join("full"));
    follow(&mut h, |a| {
        has_model(a) && !a.engine().scene().tiles.is_empty()
    });
    assert!(h.state().status.points_drawn > 100_000);

    // A stopped task says so, and the folder stays usable.
    h.state_mut().start(Task::Load {
        scans: vec![scan.clone()],
        work: dir.join("again"),
        unit: None,
    });
    // A new window has its place after the second picture.
    h.step();
    h.step();
    click(&mut h, "Stop");
    assert_eq!(finish(&mut h), Outcome::Stopped);
    let task = Task::Load {
        scans: vec![dir.join("missing.e57")],
        work: dir.join("none"),
        unit: None,
    };
    h.state_mut().start(task);
    assert!(matches!(finish(&mut h), Outcome::Failed(_)));
}

/// Two files of one building are loaded, analyzed and saved as one.
#[test]
fn several_files_become_one_building() {
    let dir = folder("window_several");
    let scans: Vec<PathBuf> = (0..2).map(|k| dir.join(format!("part {k}.e57"))).collect();
    for (seed, scan) in scans.iter().enumerate() {
        let o = SynthOptions {
            scans: 2,
            points: 1_500_000,
            seed: seed as u64 + 1,
            ..Default::default()
        };
        synth(scan, &o, |_| ()).unwrap();
    }
    let start = building("window_several_start", &SynthOptions::default());
    let mut h = window(start);
    let work = dir.join("work");
    h.state_mut().open(work.clone());
    h.state_mut().start(Task::Load {
        scans: scans.clone(),
        work: work.clone(),
        unit: None,
    });
    let Outcome::Done(told) = finish(&mut h) else {
        panic!("{:?}", h.state().outcome);
    };
    assert!(told.contains("from 2 files"), "{told}");
    follow(&mut h, |a| {
        a.engine().scene().settled && a.engine().scene().files == 2
    });
    let names: Vec<String> = (h.state().engine().scene().scans.iter())
        .map(|s| s.name.clone())
        .collect();
    assert_eq!(names.len(), 4, "{names:?}");
    assert!(names.iter().any(|n| n.starts_with("part 0")), "{names:?}");
    assert!(names.iter().any(|n| n.starts_with("part 1")), "{names:?}");
    save(&mut h, "window_several");

    h.state_mut().start(Task::Analyze {
        work: work.clone(),
        region: None,
        card: true,
        review: None,
    });
    assert!(matches!(finish(&mut h), Outcome::Done(_)));
    let out = dir.join("saved");
    let save_with = |h: &mut Harness<'_, App>, scans: &[PathBuf]| {
        h.state_mut().start(Task::Save {
            work: work.clone(),
            out: out.clone(),
            scans: scans.to_vec(),
            detailed: false,
        });
        finish(h)
    };
    // Half of the scan is not the scan.
    assert!(matches!(save_with(&mut h, &scans[..1]), Outcome::Failed(_)));
    assert!(matches!(save_with(&mut h, &scans), Outcome::Done(_)));
    let saved = std::fs::read_dir(out.join("scan")).unwrap();
    assert_eq!(saved.count(), 2);
}

fn now_id(h: &Harness<'_, App>) -> String {
    h.state().checks.now.clone().unwrap().ids[0].clone()
}

/// Waits until all decisions are written and shown.
fn written(h: &mut Harness<'_, App>) {
    let start = Instant::now();
    while !h.state().checks.is_saved() || h.state().task.is_some() {
        assert!(start.elapsed() < Duration::from_secs(30), "never written");
        std::thread::sleep(Duration::from_millis(10));
        h.step();
    }
    // The folder is looked at a little later.
    let until = Instant::now() + Duration::from_millis(1200);
    while Instant::now() < until {
        std::thread::sleep(Duration::from_millis(20));
        h.step();
    }
    calm(h);
}

/// A professional answers a question, corrects something, takes something out
/// and takes that back.
#[test]
fn doubtful_items_are_gone_through_one_by_one() {
    let dir = folder("window_checks");
    let (scan, work) = (dir.join("in.e57"), dir.join("work"));
    let o = SynthOptions {
        scans: 5,
        points: 12_000_000,
        seed: 1,
        noise_m: 0.001,
        building: BuildingKind::Services,
        ..Default::default()
    };
    synth(&scan, &o, |_| ()).unwrap();
    let options = IngestOptions::default();
    ingest(&scan, &work, &options, &Progress::new()).unwrap();
    analyze(&work, &options, &Progress::new()).unwrap();
    let load = || ElementsFile::load(&work.join("elements.json")).unwrap();
    let longest = |class| {
        let all = load().elements;
        let list = all.into_iter().filter(|e| e.class == class);
        list.max_by(|a, b| a.shape.length().total_cmp(&b.shape.length()))
            .unwrap()
    };
    let (duct, pipe) = (longest(ItemType::Duct), longest(ItemType::Pipe));
    let mut claude = Toolbox::new(work.clone(), "Claude");
    let ask = "Is this a supply duct or the housing of a fan?";
    let changes = serde_json::json!({"changes": [
        {"do": "confirm", "names": [duct.id], "sure": 0.5, "ask": ask, "reason": "round and long, but its end is hidden", "or": ["equipment", "beam"]},
        {"do": "confirm", "names": [pipe.id], "sure": 0.4},
    ]});
    let said = claude.call("apply", &changes).unwrap().text;
    assert!(!said.contains("NOT DONE"), "{said}");
    let seen = "Is there a second railing? Only one end shows.";
    let place = serde_json::json!({
        "low": [2.0, 4.0, 0.9], "high": [3.5, 4.05, 0.95], "ask": seen,
        "or": ["railing"], "reason": "a thin rail at hand height",
    });
    claude.call("ask_at", &place).unwrap();

    let mut h = window(work.clone());
    follow(&mut h, has_model);
    save(&mut h, "checks_before");
    click(&mut h, "Check items (2 questions)");
    calm(&mut h);
    // One is only a place. It is given a type, and gets the size asked about.
    if now_id(&h).starts_with("duct") || now_id(&h).starts_with("round") {
        h.key_press(Key::N);
        h.step();
        calm(&mut h);
    }
    assert!(h.query_by_label(seen).is_some());
    save(&mut h, "checks_place");
    h.get_by_role_and_label(egui::accesskit::Role::Button, "Railing")
        .click();
    h.step();
    h.step();
    written(&mut h);
    let made = load().elements.into_iter();
    let made = made.filter(|e| e.class == ItemType::Railing && e.is_checked());
    let made: Vec<Element> = made.collect();
    assert_eq!(made.len(), 1);
    assert!((made[0].shape.length() - 1.5).abs() < 1e-6 && !made[0].unseen.is_empty());
    let now = |h: &Harness<'_, App>| h.state().checks.now.clone().unwrap();
    assert_eq!(now(&h).ids[0], duct.id);
    assert!(h.query_by_label(ask).is_some());
    assert!(h.query_by_label("Claude asks").is_some());
    save(&mut h, "checks_question");
    // It is in view, and near.
    let (a, b) = duct.shape.ends();
    let middle = (DVec3::from_array(a) + DVec3::from_array(b)) / 2.0;
    assert!(h.state().camera.distance < 20.0);
    // In the middle of what the window leaves free.
    let shown = on_screen(&h, middle);
    assert!((shown - pos2(650.0, 437.0)).length() < 40.0, "{shown}");
    assert!(h.state().picture_area.contains(on_screen(&h, middle)));

    click(&mut h, "Confirm: Duct");
    written(&mut h);
    let of = |id: &str| load().elements.into_iter().find(|e| e.id == id);
    assert!(of(&duct.id).unwrap().is_checked());
    assert!(h
        .query_by_label_contains("All questions are answered")
        .is_some());

    // The others, by the keys as well.
    h.get_by_label_contains("All doubtful").click();
    h.step();
    h.step();
    let left = h.state().checks.left();
    assert!(left >= 1);
    while now(&h).ids[0] != pipe.id {
        h.key_press(Key::N);
        h.step();
    }
    calm(&mut h);
    save(&mut h, "checks_doubtful");
    if left > 1 {
        h.key_press(Key::N);
        h.step();
        assert_ne!(now(&h).ids[0], pipe.id);
        h.key_press(Key::B);
        h.step();
    }
    assert_eq!(now(&h).ids[0], pipe.id);
    h.key_press(Key::Delete);
    h.step();
    written(&mut h);
    assert!(of(&pipe.id).is_none());
    assert_eq!(h.state().checks.left(), left - 1);
    click(&mut h, "Undo");
    written(&mut h);
    assert_eq!(now(&h).ids[0], pipe.id);
    assert_eq!(h.state().checks.left(), left);
    assert!(!of(&pipe.id).unwrap().is_checked());

    h.get_by_label("Kind").focus();
    h.step();
    h.get_by_label("Kind").type_text("power feed");
    h.step();
    h.get_by_role_and_label(egui::accesskit::Role::Button, "Conduit")
        .click();
    h.step();
    h.step();
    written(&mut h);
    assert!(of(&pipe.id).is_none());
    let made = load().elements.into_iter().find(|e| {
        let was = e.review.as_ref().and_then(|r| r.was.as_deref());
        e.is_checked() && was == Some("pipe") && e.shape.length() == pipe.shape.length()
    });
    let made = made.unwrap();
    assert_eq!(made.class, ItemType::Conduit);
    assert_eq!(made.kind.as_deref(), Some("power feed"));

    // A later search leaves alone what was decided, window open or not.
    let decided = |all: &[Element]| {
        let mine = all.iter().filter(|e| e.is_checked() && e.kind == made.kind);
        mine.map(|e| (e.class, e.shape.length()))
            .collect::<Vec<_>>()
    };
    let before = decided(&load().elements);
    assert!(!before.is_empty());
    h.state_mut().start(Task::Analyze {
        work: work.clone(),
        region: None,
        card: true,
        review: None,
    });
    assert!(matches!(finish(&mut h), Outcome::Done(_)));
    written(&mut h);
    let all = load().elements;
    assert_eq!(decided(&all), before, "the conduit was decided");
    assert!(!all.iter().any(|e| {
        let (a, b) = (e.shape.ends(), pipe.shape.ends());
        let apart = |a: [f64; 3], b| DVec3::from_array(a).distance(DVec3::from_array(b));
        e.class == ItemType::Pipe && apart(a.0, b.0).min(apart(a.0, b.1)) < 0.05
    }));
    click(&mut h, "OK");

    // Anything else can be corrected as well.
    h.state_mut().selected = None;
    h.get_by_label_contains("Check items (").click();
    h.step();
    h.step();
    written(&mut h);
    assert!(!h.state().checks.on);
    let sorted = WorkFolder::existing(&work).unwrap().load_complete();
    assert!(
        sorted.unwrap().is_sorted(),
        "the points are sorted at the end"
    );
    let scene = h.state().engine().scene();
    let all = &scene.elements.as_ref().unwrap().elements;
    let longest = longest(ItemType::Duct);
    assert!(longest.is_checked() && longest.shape == duct.shape);
    let i = all.iter().position(|e| e.id == longest.id);
    h.state_mut().selected = i;
    calm(&mut h);
    click(&mut h, "Correct...");
    calm(&mut h);
    assert_eq!(now(&h).ids[0], longest.id);
    assert!(h.query_by_label("Not on the list").is_some());
    save(&mut h, "checks_clicked");
}

#[test]
fn units_are_asked_for_where_a_file_does_not_say_them() {
    let o = SynthOptions {
        points: 200_000,
        ..SynthOptions::default()
    };
    let work = building("window_units", &o);
    let dir = work.parent().unwrap().to_owned();
    // A hall of 200 x 100 x 30 feet.
    let mut text = String::new();
    for i in 0..20_000 {
        let (a, b) = ((i % 200) as f64, (i / 200) as f64);
        text += &format!("{a:.3} {b:.3} {:.3}\n", (i % 31) as f64);
    }
    let scan = dir.join("hall.xyz");
    std::fs::write(&scan, text).unwrap();
    let mut h = window(work);
    h.state_mut().choose(vec![scan.clone()]);
    until(&mut h, "does not say in which units");
    // Both meters and feet are possible. Their sizes tell them apart.
    assert!(h.query_by_label("meters").is_some());
    assert_eq!(h.query_all_by_label_contains(" high").count(), 6);
    click(&mut h, "feet");
    save(&mut h, "window_units");
    click(&mut h, "Cancel");
    assert!(h.query_by_label("feet").is_none());

    // Two parts of a building: the size is that of both together.
    let next = dir.join("next.xyz");
    let text = "0 100 0\n200 100 0\n200 200 30\n0 200 30\n".repeat(20);
    std::fs::write(&next, text).unwrap();
    let e57 = dir.join("in.e57");
    h.state_mut().choose(vec![scan.clone(), next.clone()]);
    until(&mut h, "These 2 files do not say");
    save(&mut h, "window_units_two");
    // The first one alone is 100 feet deep.
    assert!(h.query_all_by_label_contains("200' x 199'").count() == 2);
    click(&mut h, "Cancel");
    h.state_mut().choose(vec![scan, e57, next]);
    until(&mut h, "2 of these 3 files do not say");
    click(&mut h, "Cancel");

    // What cannot be read is said right away.
    let scan = dir.join("hall.rcp");
    std::fs::write(&scan, "x").unwrap();
    h.state_mut().choose(vec![scan]);
    let said = |h: &Harness<'_, App>| match &h.state().outcome {
        Some(Outcome::Failed(text)) => text.clone(),
        o => panic!("{o:?}"),
    };
    assert!(said(&h).contains("ReCap Pro"));
}

/// Types that are switched off are left out, and Revit is only touched after a
/// clear yes. A small program stands in for Python and writes down its words.
#[cfg(windows)]
#[test]
fn the_model_is_sent_to_revit_without_what_is_switched_off() {
    let dir = folder("window_revit");
    let (scan, work) = (dir.join("in.e57"), dir.join("work"));
    let o = SynthOptions {
        scans: 1,
        points: 4_000_000,
        seed: 2,
        building: BuildingKind::Offices,
        ..Default::default()
    };
    synth(&scan, &o, |_| ()).unwrap();
    ingest(&scan, &work, &IngestOptions::default(), &Progress::new()).unwrap();
    analyze(&work, &IngestOptions::default(), &Progress::new()).unwrap();
    let python = dir.join("python.cmd");
    let lines = [
        "@echo off",
        "echo %* > \"%~dp0words.txt\"",
        "if exist \"%~dp0closed\" (echo {\"good\": false, \"text\": \"Open Revit\"}) else \
         (echo {\"good\": true, \"text\": \"9 elements\"})",
        "",
    ];
    std::fs::write(&python, lines.join("\r\n")).unwrap();
    let words = || std::fs::read_to_string(dir.join("words.txt")).unwrap();

    let mut h = window(work.clone());
    follow(&mut h, has_model);
    h.state_mut().settings.revit.python = Some(python);
    click(&mut h, "Send to Revit...");
    h.run_steps(4);
    assert!(h.query_by_label_contains("Everything is sent").is_some());
    click(&mut h, "Cancel");
    assert!(h.state().task.is_none() && !dir.join("words.txt").exists());

    h.state_mut().layers.items[ItemType::Wall.code()].model = false;
    click(&mut h, "Limit box");
    let limit = h.state_mut().layers.limit.as_mut().unwrap();
    limit.half = DVec3::new(2.0, 3.0, 1.0);
    let at = limit.center + h.state().engine().scene().origin;
    click(&mut h, "Send to Revit...");
    h.run_steps(4);
    assert!(h.query_by_label("Left out: Walls").is_some());
    save(&mut h, "window_revit");
    click(&mut h, "Real pipes and ducts of Revit");
    click(&mut h, "Send");
    assert_eq!(finish(&mut h), Outcome::Done("9 elements".into()));
    let told = words();
    for word in [
        "import_to_revit.py",
        "--answer",
        "--as native",
        "--model clean",
        "--without=wall",
    ] {
        assert!(told.contains(word), "{word}: {told}");
    }
    // Commas would be cut by a script, but not by Python.
    let center = format!("{},{},{},4,6,2,0", at.x, at.y, at.z);
    assert!(told.contains(&center), "{center}: {told}");
    assert!(h.state().settings.revit.native);

    // What Revit needs first is told.
    std::fs::write(dir.join("closed"), "").unwrap();
    click(&mut h, "Send to Revit...");
    h.run_steps(4);
    click(&mut h, "Only what is in the limit box");
    click(&mut h, "Send");
    assert_eq!(finish(&mut h), Outcome::Failed("Open Revit".into()));
    assert!(!words().contains("--box"));
}

/// Stands in for Claude Code: says a few words, slowly, and changes nothing.
#[cfg(windows)]
fn stand_in(dir: &Path) -> PathBuf {
    let say = |text: &str| {
        let part = serde_json::json!({"type": "stream_event", "event": {
            "type": "content_block_delta", "index": 0,
            "delta": {"type": "text_delta", "text": text},
        }});
        format!("{part}\r\n")
    };
    let end = serde_json::json!({
        "type": "result", "subtype": "success", "is_error": false, "result": "Done.",
        "usage": {"input_tokens": 10, "output_tokens": 5},
    });
    std::fs::write(dir.join("one.jsonl"), say("Overhead I see ")).unwrap();
    std::fs::write(
        dir.join("two.jsonl"),
        say("a row of pipes.") + &format!("{end}\r\n"),
    )
    .unwrap();
    let program = dir.join("claude.cmd");
    let lines = [
        "@echo off",
        "if \"%1\"==\"--version\" (echo 9.9.9 stand-in& exit /b 0)",
        "if \"%1\"==\"auth\" goto auth",
        "type \"%~dp0one.jsonl\"",
        "ping -n 3 127.0.0.1 >nul",
        "type \"%~dp0two.jsonl\"",
        "exit /b 0",
        ":auth",
        "if exist \"%~dp0signed-in\" (echo {\"loggedIn\": true}) else (echo {\"loggedIn\": false})",
        "",
    ];
    std::fs::write(&program, lines.join("\r\n")).unwrap();
    program
}

/// Steps the window until something with this text shows.
fn until(h: &mut Harness<'_, App>, text: &str) {
    let start = Instant::now();
    while h.query_all_by_label_contains(text).next().is_none() {
        assert!(start.elapsed() < Duration::from_secs(60), "no {text}");
        std::thread::sleep(Duration::from_millis(15));
        h.step();
    }
    // A window with new content finds its size and place first.
    h.run_steps(4);
}

/// Asked first, helped if the program is not ready, and then every word shows
/// while it is said.
#[cfg(windows)]
#[test]
fn a_review_asks_first_and_shows_its_words_live() {
    let o = SynthOptions {
        points: 2_000_000,
        ..Default::default()
    };
    let work = building("window_review", &o);
    let dir = folder("window_review_program");
    let program = stand_in(&dir);
    let before = std::fs::read(work.join("elements.json")).unwrap();
    let mut h = window(work.clone());
    assert!(!h.state().settings.ai.on, "off until switched on");
    h.state_mut().settings.ai.paths[0] = Some(program);

    // Nothing starts without a yes.
    click(&mut h, "Review now");
    assert!(h.state().task.is_none());
    until(&mut h, "go to Anthropic");
    save(&mut h, "window_review_ask");
    click(&mut h, "Cancel");
    assert!(h.state().task.is_none() && h.state().settings.ai.allowed.is_empty());

    // Not signed in: the help opens and says so.
    click(&mut h, "Review now");
    until(&mut h, "go to Anthropic");
    click(&mut h, "Start with Claude");
    let end = finish(&mut h);
    assert!(matches!(end, Outcome::Unreachable { .. }), "{end:?}");
    until(&mut h, "opens its own window");
    save(&mut h, "window_wizard");
    std::fs::write(dir.join("signed-in"), "").unwrap();
    click(&mut h, "Check again");
    until(&mut h, "Test the connection");
    save(&mut h, "window_wizard_ready");
    // It was allowed before, so it starts.
    click(&mut h, "Start");
    assert!(h.state().task.is_some());
    until(&mut h, "Overhead I see");
    // Not the whole sentence yet.
    assert!(h.query_by_label_contains("a row of pipes").is_none());
    // Whichever area speaks first.
    assert!(h.query_all_by_label_contains("area ").next().is_some());
    let task = h.state().task.as_ref().unwrap();
    assert!(!task.looked_at().is_empty());
    save(&mut h, "window_review_live");
    // The window keeps its size while the log grows.
    let stop = |h: &Harness<'_, App>| h.get_by_label("Stop").rect().min;
    let first = stop(&h);
    h.run_steps(30);
    assert!(stop(&h).distance(first) < 1.0, "{first} {}", stop(&h));
    until(&mut h, "Overhead I see a row of pipes.");
    let Outcome::Done(text) = finish(&mut h) else {
        panic!("{:?}", h.state().outcome);
    };
    assert!(text.contains("Review by Claude"), "{text}");
    assert_eq!(std::fs::read(work.join("elements.json")).unwrap(), before);

    // All of it is finished now.
    click(&mut h, "OK");
    click(&mut h, "Review now");
    let end = finish(&mut h);
    assert!(
        matches!(&end, Outcome::Done(t) if t.contains("nothing left")),
        "{end:?}"
    );
}

/// A missing program is noticed before the search, and the search can still be
/// done without it.
#[test]
fn without_a_program_the_search_still_works() {
    let o = SynthOptions {
        points: 1_500_000,
        ..Default::default()
    };
    let work = building("window_no_program", &o);
    let mut h = window(work.clone());
    let ai = &mut h.state_mut().settings.ai;
    ai.on = true;
    ai.paths[0] = Some("does-not-exist/claude.exe".into());
    ai.allowed.push((ai.kind, work));
    h.step();
    click(&mut h, "Analyze current scan");
    // Noticed at once, before the search.
    until(&mut h, "How to install it");
    let end = h.state().outcome.clone();
    let before = Some(Outcome::Unreachable {
        text: "Claude Code was not found on this computer".into(),
        kind: Kind::Claude,
        trouble: Trouble::NotInstalled,
        search: true,
    });
    assert_eq!(end, before);
    save(&mut h, "window_wizard_missing");
    click(&mut h, "Only search");
    assert!(matches!(finish(&mut h), Outcome::Done(_)));
}
