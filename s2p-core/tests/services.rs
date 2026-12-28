//! Finding everything that hangs under a slab, checked against generated
//! floors.

mod common;

use common::{for_seeds, options, prepared};
use s2p_core::analyze::analyze;
use s2p_core::elements::ElementsFile;
use s2p_core::items::ItemType;
use s2p_core::progress::Progress;
use s2p_core::score_types::{mistakes, score_types, table, TypeScore};
use s2p_core::synth::{BuildingKind, SynthOptions};
use std::collections::BTreeMap;
use std::sync::Mutex;

fn floor(seed: u64) -> SynthOptions {
    SynthOptions {
        building: BuildingKind::Services,
        scans: if seed.is_multiple_of(2) { 1 } else { 5 },
        points: 20_000_000,
        seed,
        noise_m: [0.001, 0.002][(seed / 2 % 2) as usize],
        ..SynthOptions::default()
    }
}

/// A room with beams under its slab and trays that show no hangers.
fn room(seed: u64) -> SynthOptions {
    SynthOptions {
        building: BuildingKind::Room,
        scans: if seed.is_multiple_of(2) { 1 } else { 5 },
        points: 3_000_000 + 1_000_000 * (seed % 4),
        seed,
        noise_m: [0.001, 0.002, 0.003][(seed / 2 % 3) as usize],
        ..SynthOptions::default()
    }
}

fn survey(
    name: &str,
    seeds: std::ops::Range<u64>,
    made: fn(u64) -> SynthOptions,
) -> BTreeMap<ItemType, TypeScore> {
    let all = Mutex::new(BTreeMap::new());
    for_seeds(seeds, |seed| {
        let (work, truth) = prepared(&format!("{name}_{seed}"), &made(seed), 6);
        analyze(&work, &options(6), &Progress::new()).unwrap();
        let found = ElementsFile::load(&work.join("elements.json")).unwrap();
        let found = found.relative_to(truth.origin_shift);
        if std::env::var("S2P_WRONG").is_ok() {
            for line in mistakes(&found, &truth) {
                println!("{seed} {line}");
            }
        }
        let mut all = all.lock().unwrap();
        for (class, s) in score_types(&found, &truth) {
            all.entry(class).or_insert_with(TypeScore::default).add(s);
        }
    });
    let all = all.into_inner().unwrap();
    print!("{}", table(&all));
    all
}

/// Least share that is found, and least share of the results that is right.
fn check(all: &BTreeMap<ItemType, TypeScore>, least: &[(ItemType, f64, f64)]) {
    for (class, found, right) in least {
        let s = all[class];
        assert!(
            s.found_share() >= *found,
            "{class:?} found {:.3}",
            s.found_share()
        );
        assert!(
            s.right_share() >= *right,
            "{class:?} right {:.3}",
            s.right_share()
        );
    }
}

#[test]
fn everything_under_a_slab_is_found_and_told_apart() {
    use ItemType::*;
    let least = [
        (Pipe, 0.94, 0.94),
        (Duct, 0.97, 0.92),
        (Column, 0.97, 0.97),
        (CableTray, 0.97, 0.97),
        (Conduit, 0.88, 0.94),
        (Unistrut, 0.94, 0.94),
        (Lighting, 0.86, 0.89),
        (Hanger, 0.83, 0.92),
        (LightSupport, 0.72, 0.92),
    ];
    check(&survey("services", 1..5, floor), &least);
}

/// The underside of a beam is no row of conduits and its edge no light, and
/// the cables in a tray are not listed one by one.
#[test]
fn beams_and_cables_are_not_taken_for_something_else() {
    use ItemType::*;
    let all = survey("service_rooms", 400..410, room);
    // Small pipes count as conduit in these rooms, so not all can be right.
    check(&all, &[(CableTray, 0.6, 0.8), (Conduit, 0.25, 0.45)]);
    let lights = all[&Lighting];
    let wrong = lights.said - lights.right;
    assert!(wrong < 15.0, "{wrong:.0} m of lights that are not there");
}

/// Takes about a minute: `cargo test --release -- --ignored survey`.
#[test]
#[ignore = "slow"]
fn survey_of_many_floors() {
    use ItemType::*;
    let least = [
        (Pipe, 0.88, 0.85),
        (Duct, 0.94, 0.95),
        (Column, 0.97, 0.97),
        (CableTray, 0.86, 0.9),
        (Conduit, 0.88, 0.93),
        (Unistrut, 0.87, 0.95),
        (Lighting, 0.89, 0.92),
        // Rods of fan units are missed: equipment is not searched for yet.
        (Hanger, 0.83, 0.92),
        (LightSupport, 0.87, 0.93),
    ];
    check(&survey("services_survey", 100..120, floor), &least);
}
