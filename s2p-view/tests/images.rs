//! Checks what is really on the picture.

mod common;

use common::*;
use glam::{DVec2, DVec3};
use s2p_core::items::ItemType;
use s2p_core::synth::SynthOptions;
use s2p_view::camera::Preset;
use s2p_view::engine::{Engine, View};
use s2p_view::layers::{ColorMode, ItemLayer};
use s2p_view::limit::{LimitBox, Side};
use s2p_view::model::pick;

/// Pixels in the hue of an item type, however bright.
fn count_item(p: &Picture, item: ItemType) -> usize {
    let c = item.color().map(f64::from);
    p.count(|px| {
        let px = px.map(f64::from);
        let scale = px.iter().sum::<f64>() / c.iter().sum::<f64>();
        scale > 0.3 && (0..3).all(|i| (px[i] - c[i] * scale).abs() < 6.0)
    })
}

/// Looks up at the pipes and ducts from below, where nothing hides them.
fn below_the_ceiling(view: &mut View) {
    view.layers.slice = Some([2.0, 3.6]);
    view.camera.look(Preset::Top);
    view.camera.pitch = std::f64::consts::FRAC_PI_2;
    view.style.color = ColorMode::ByItem;
}

fn small() -> SynthOptions {
    SynthOptions {
        points: 3_000_000,
        ..Default::default()
    }
}

fn set(view: &mut View, item: ItemType, points: bool, model: bool) {
    view.layers.items[item.code()] = ItemLayer {
        points,
        model,
        ghost: false,
    };
}

#[test]
fn hidden_items_are_gone_from_the_next_picture() {
    let (mut e, mut view) = open("img_items", &small());
    below_the_ceiling(&mut view);
    for item in ItemType::ALL {
        set(&mut view, item, true, false);
    }
    let all = picture(&mut e, &view);
    all.save("items_all");
    assert!(count_item(&all, ItemType::Pipe) > 1_000);
    assert!(count_item(&all, ItemType::Duct) > 1_000);

    set(&mut view, ItemType::Pipe, false, false);
    // One call only: the layer must be gone at once.
    assert!(e.frame(&view).drew);
    let (size, bytes) = e.gpu.read_picture().unwrap();
    let no_pipes = Picture {
        size,
        px: bytes.as_chunks::<4>().0.to_vec(),
    };
    assert_eq!(count_item(&no_pipes, ItemType::Pipe), 0);
    assert!(count_item(&no_pipes, ItemType::Duct) > 1_000);

    // Model only, then points only: each switch works on its own.
    view.layers.only(ItemType::Pipe);
    set(&mut view, ItemType::Pipe, false, true);
    let model = picture(&mut e, &view);
    model.save("items_pipe_model");
    set(&mut view, ItemType::Pipe, true, false);
    let points = picture(&mut e, &view);
    assert!(model.filled() > 1_000 && points.filled() > 1_000);
    set(&mut view, ItemType::Pipe, false, false);
    assert_eq!(picture(&mut e, &view).filled(), 0);
}

#[test]
fn ghosts_let_through_what_is_behind_them() {
    let (mut e, mut view) = open("img_ghost", &small());
    view.camera.look(Preset::Top);
    view.camera.pitch = std::f64::consts::FRAC_PI_2;
    view.style.color = ColorMode::ByItem;
    // The floor, among others.
    let floor = ItemType::Unclassified;
    let mut ranges = vec![];
    let mut with = |view: &View| {
        let p = picture(&mut e, view);
        let middle = [SIZE[0] / 2, SIZE[1] / 2];
        ranges.push(e.gpu.read_ranges(middle, 60));
        p
    };
    let solid = with(&view);
    set(&mut view, floor, false, false);
    let without = with(&view);
    set(&mut view, floor, true, true);
    view.layers.items[floor.code()].ghost = true;
    view.style.ghost = 0.75;
    let ghost = with(&view);
    ghost.save("ghost_floor");
    solid.save("solid_floor");
    assert!(solid.difference(&without) > 0.2);

    // A quarter of the floor, and the rest of what is behind it.
    let mixed = |i: usize| {
        (0..3).all(|c| {
            let [s, w, g] = [&solid, &without, &ghost].map(|p| f64::from(p.px[i][c]));
            (g - 0.25 * s - 0.75 * w).abs() < 4.0
        })
    };
    let changed = (0..solid.px.len()).filter(|&i| solid.px[i] != without.px[i]);
    let (all, right) = changed.fold((0, 0), |n, i| (n.0 + 1, n.1 + usize::from(mixed(i))));
    assert!(right * 10 > all * 9, "{right} of {all}");

    // Distances are those of solid things, and of ghosts where there is nothing else.
    let mut through = [0, 0];
    for ((s, w), g) in ranges[0].iter().zip(&ranges[1]).zip(&ranges[2]) {
        let expected = if w.is_finite() { w } else { s };
        assert!(
            g == expected || (g - expected).abs() < 1e-3,
            "{g} {expected}"
        );
        through[usize::from(w.is_finite())] += 1;
    }
    assert!(through[1] > 100, "{through:?}");

    // All the way through is the same as not there.
    view.style.ghost = 1.0;
    assert!(picture(&mut e, &view).difference(&without) < 0.001);
}

#[test]
fn clicks_go_through_ghosts() {
    let (e, mut view) = open("img_ghost_pick", &small());
    // Straight up through a pipe and the duct above it.
    let from = DVec3::new(2.0, 12.0, 2.0);
    let class = |view: &View| {
        let (i, _) = pick(e.scene(), e.bodies(), &view.layers, from, DVec3::Z).unwrap();
        e.scene().elements.as_ref().unwrap().elements[i].class
    };
    let first = class(&view);
    view.layers.items[first.code()].model = false;
    let next = class(&view);
    view.layers.items[first.code()] = ItemLayer {
        ghost: true,
        ..Default::default()
    };
    assert_ne!(first, next);
    assert_eq!(class(&view), next);
    // With nothing solid behind it, a ghost can be clicked.
    view.layers.items.iter_mut().for_each(|l| l.ghost = true);
    assert_eq!(class(&view), first);
}

#[test]
fn hidden_scans_and_levels_and_slices_are_gone() {
    let (mut e, mut view) = open(
        "img_layers",
        &SynthOptions {
            scans: 3,
            ..small()
        },
    );
    view.camera.look(Preset::Front);
    let size = DVec2::new(SIZE[0].into(), SIZE[1].into());
    let (lo, hi) = e.scene().bounds().unwrap();
    view.camera.fit(lo, hi, size);
    let all = picture(&mut e, &view);
    all.save("front_all");

    view.style.color = ColorMode::ByScan;
    let colors = (0..3).map(|i| {
        let mut v = view.clone();
        v.layers.scans = (0..3).map(|k| k == i).collect();
        for item in ItemType::ALL {
            v.layers.items[item.code()].model = false;
        }
        let p = picture(&mut e, &v);
        assert!(p.filled() > 1_000, "scan {i} is missing");
        p.px
    });
    let colors: Vec<_> = colors.collect();
    assert!(colors[0] != colors[1] && colors[1] != colors[2]);
    let mut none = view.clone();
    none.layers.scans.fill(false);
    view.layers.items.iter_mut().for_each(|l| l.model = false);
    none.layers.items = view.layers.items;
    assert_eq!(picture(&mut e, &none).filled(), 0);

    // One switch hides all points; the model stays.
    let mut hidden = view.clone();
    hidden.layers.points = false;
    assert_eq!(picture(&mut e, &hidden).filled(), 0);
    hidden.layers.items.iter_mut().for_each(|l| l.model = true);
    assert!(picture(&mut e, &hidden).filled() > 1_000);

    // Front view: rows of pixels are heights.
    let heights = |e: &mut Engine, v: &View| {
        let p = picture(e, v);
        let used: Vec<f64> =
            p.px.chunks(SIZE[0] as usize)
                .enumerate()
                .filter(|(_, row)| row.iter().any(|c| c[..3] != BACKGROUND))
                .map(|(y, _)| {
                    v.camera
                        .point_at(DVec2::new(0.0, y as f64 + 0.5), size, 50.0, 1.0)
                        .z
                })
                .collect();
        (used[used.len() - 1], used[0])
    };
    let mut v = view.clone();
    v.layers.levels = vec![true, false];
    let floors: Vec<f64> = e.scene().levels.iter().map(|l| l.z_floor).collect();
    let (lowest, highest) = heights(&mut e, &v);
    assert!(
        lowest < floors[0] + 0.1 && highest < floors[1],
        "{lowest} {highest} {floors:?}"
    );
    v.layers.levels = vec![false, true];
    let (lowest, _) = heights(&mut e, &v);
    assert!(lowest > floors[1] - 0.2, "{lowest}");
    v.layers.levels = vec![true, true];
    v.layers.slice = Some([1.0, 1.5]);
    let (lowest, highest) = heights(&mut e, &v);
    assert!(
        (lowest - 1.0).abs() < 0.05 && (highest - 1.5).abs() < 0.05,
        "{lowest} {highest}"
    );
}

#[test]
fn only_what_is_in_the_limit_box_is_left() {
    let (mut e, mut view) = open("img_box", &small());
    let size = DVec2::new(SIZE[0].into(), SIZE[1].into());
    let (lo, hi) = e.scene().bounds().unwrap();
    view.camera.look(Preset::Top);
    view.camera.fit(lo, hi, size);
    let all = picture(&mut e, &view).filled();
    let whole = LimitBox::around(lo - 0.01, hi + 0.01);
    view.layers.limit = Some(whole);
    assert_eq!(picture(&mut e, &view).filled(), all);

    let limit = LimitBox {
        center: DVec3::new(9.0, 7.0, 2.0),
        half: DVec3::new(5.0, 3.0, 1.5),
        turn: 0.4,
    };
    view.layers.limit = Some(limit);
    // Points and pipes together, then each alone.
    for (points, model) in [(true, true), (true, false), (false, true)] {
        for item in ItemType::ALL {
            set(&mut view, item, points, model);
        }
        let p = picture(&mut e, &view);
        p.save(if model { "box_model" } else { "box_points" });
        let pixel = 1.5 / view.camera.focal_px(size.y);
        let grown = LimitBox {
            half: limit.half + DVec3::new(pixel, pixel, 0.0),
            ..limit
        };
        let mut reached = [0.0f64; 2];
        for (i, _) in (p.px.iter().enumerate()).filter(|(_, c)| c[..3] != BACKGROUND) {
            let px = DVec2::new((i % SIZE[0] as usize) as f64, (i / SIZE[0] as usize) as f64);
            let mut at = view.camera.point_at(px + 0.5, size, 50.0, 1.0);
            at.z = limit.center.z;
            assert!(grown.contains(at), "{at} is outside");
            let d = (at - limit.center).truncate();
            let h = limit.heading();
            reached[0] = reached[0].max(d.dot(h).abs());
            reached[1] = reached[1].max(d.dot(h.perp()).abs());
        }
        assert!(p.filled() > 500, "{points} {model}");
        if points {
            // The floor fills the box to its sides.
            assert!(reached[0] > 4.9 && reached[1] > 2.9, "{reached:?}");
        }
    }

    // Cut-off parts can not be clicked either.
    view.layers.limit = None;
    let from = DVec3::new(6.0, 4.0, 2.0);
    let hit = pick(e.scene(), e.bodies(), &view.layers, from, DVec3::Z);
    assert!(hit.is_some());
    view.layers.limit = Some(whole.pushed(Side::ALL[0], -12.0, 100.0));
    assert!(pick(e.scene(), e.bodies(), &view.layers, from, DVec3::Z) != hit);
}

#[test]
fn survey_coordinates_look_the_same_as_local_ones() {
    let (mut a, mut view_a) = open("img_local", &small());
    let offset = [612_345.25, 4_200_111.5, 310.0];
    let (mut b, mut view_b) = open(
        "img_survey",
        &SynthOptions {
            world_offset: offset,
            ..small()
        },
    );
    let shift = DVec3::from_array(offset) + a.scene().origin - b.scene().origin;
    // Close to a pipe, where a millimeter is about a pixel.
    let target = DVec3::new(6.0, 6.0, 2.9);
    for (view, target) in [(&mut view_a, target), (&mut view_b, target + shift)] {
        view.camera.target = target;
        view.camera.distance = 1.2;
        view.style.color = ColorMode::ByItem;
    }
    let mut models = [view_a.clone(), view_b.clone()];
    for v in &mut models {
        for l in &mut v.layers.items {
            l.points = false;
        }
        v.camera.distance = 3.0;
    }
    let (m, n) = (picture(&mut a, &models[0]), picture(&mut b, &models[1]));
    m.save("survey_model");
    assert!(m.filled() > 1_000);
    assert!(m.difference(&n) < 0.001, "{}", m.difference(&n));
    let (p, q) = (picture(&mut a, &view_a), picture(&mut b, &view_b));
    p.save("survey_points");
    // The random order of points differs, so allow some difference.
    assert!(p.difference(&q) < 0.12, "{}", p.difference(&q));
}

#[test]
fn clicking_finds_the_element_that_is_drawn_there() {
    let (mut e, mut view) = open("img_pick", &small());
    below_the_ceiling(&mut view);
    view.layers.items.iter_mut().for_each(|l| l.points = false);
    let size = DVec2::new(SIZE[0].into(), SIZE[1].into());
    let p = picture(&mut e, &view);
    let (mut hits, mut wrong) = (0, 0);
    for y in (2..SIZE[1]).step_by(4) {
        for x in (2..SIZE[0]).step_by(4) {
            let px = DVec2::new(f64::from(x) + 0.5, f64::from(y) + 0.5);
            let (from, dir) = view.camera.ray(px, size, e.reach(&view.camera));
            let hit = pick(e.scene(), e.bodies(), &view.layers, from, dir);
            let color = p.px[(y * SIZE[0] + x) as usize];
            let shown = color[..3] != BACKGROUND;
            hits += usize::from(shown);
            wrong += usize::from(shown != hit.is_some());
            if let (Some((_, t)), true) = (hit, shown) {
                let depth = f64::from(e.gpu.read_ranges([x, y], 0)[0]);
                let expected = t * dir.dot(view.camera.basis().forward);
                assert!((depth - expected).abs() < 0.03, "{depth} {expected}");
            }
        }
    }
    // Only on outlines may the two disagree.
    assert!(hits > 200 && wrong * 50 < hits, "{wrong} of {hits}");
}
