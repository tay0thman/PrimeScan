//! Finding beams, sprinklers, stairs, railings, equipment and parking spaces,
//! checked against generated halls.

mod common;

use common::{for_seeds, options, prepared};
use s2p_core::analyze::analyze;
use s2p_core::elements::ElementsFile;
use s2p_core::items::ItemType;
use s2p_core::progress::Progress;
use s2p_core::score_things::{self, score_things};
use s2p_core::score_types::{self, score_types, table, TypeScore};
use s2p_core::synth::{BuildingKind, SynthOptions};
use std::collections::BTreeMap;
use std::sync::Mutex;

fn hall(seed: u64) -> SynthOptions {
    SynthOptions {
        building: BuildingKind::Halls,
        scans: if seed.is_multiple_of(2) { 1 } else { 7 },
        points: 20_000_000,
        seed,
        noise_m: [0.001, 0.002][(seed / 2 % 2) as usize],
        ..SynthOptions::default()
    }
}

type Scores = BTreeMap<ItemType, TypeScore>;

/// By length, and by number.
fn survey(name: &str, seeds: std::ops::Range<u64>, made: fn(u64) -> SynthOptions) -> [Scores; 2] {
    let all = Mutex::new([Scores::new(), Scores::new()]);
    for_seeds(seeds, |seed| {
        let (work, truth) = prepared(&format!("{name}_{seed}"), &made(seed), 6);
        analyze(&work, &options(6), &Progress::new()).unwrap();
        let found = ElementsFile::load(&work.join("elements.json")).unwrap();
        let found = found.relative_to(truth.origin_shift);
        if std::env::var("S2P_WRONG").is_ok() {
            let mut lines = score_types::mistakes(&found, &truth);
            lines.extend(score_things::mistakes(&found, &truth));
            for line in lines {
                println!("{seed} {line}");
            }
        }
        let mut all = all.lock().unwrap();
        let scores = [score_types(&found, &truth), score_things(&found, &truth)];
        for (all, scores) in all.iter_mut().zip(scores) {
            for (class, s) in scores {
                all.entry(class).or_default().add(s);
            }
        }
    });
    let all = all.into_inner().unwrap();
    println!(
        "{}By number:\n{}",
        table(&all[0]),
        table(&all[1]).replace(" m,", ",").replace(" m\n", "\n")
    );
    all
}

/// Least share that is found, and least share of the results that is right.
fn check(all: &Scores, least: &[(ItemType, f64, f64)]) {
    for (class, found, right) in least {
        let s = all[class];
        let (f, r) = (s.found_share(), s.right_share());
        assert!(f >= *found, "{class:?} found {f:.3}");
        assert!(r >= *right, "{class:?} right {r:.3}");
    }
}

#[test]
fn what_stands_in_a_hall_is_found_and_told_apart() {
    use ItemType::*;
    let [long, things] = survey("halls", 604..608, hall);
    check(&long, &[(Beam, 0.97, 0.97), (Railing, 0.6, 0.85)]);
    let least = [
        (Equipment, 0.8, 0.85),
        (Vehicle, 0.85, 0.9),
        (ParkingSpace, 0.85, 0.9),
        // One of them is half hidden and comes out too narrow.
        (Stair, 0.65, 0.65),
        (Sprinkler, 0.7, 0.9),
    ];
    check(&things, &least);
}

/// Takes about a minute: `cargo test --release -- --ignored survey`. Other
/// seeds: `S2P_SEEDS=600..608`.
#[test]
#[ignore = "slow"]
fn survey_of_many_halls() {
    use ItemType::*;
    let seeds = std::env::var("S2P_SEEDS").unwrap_or("700..712".into());
    let (a, b) = seeds.split_once("..").unwrap();
    let seeds = a.parse().unwrap()..b.parse().unwrap();
    let [long, things] = survey("halls_survey", seeds, hall);
    check(&long, &[(Beam, 0.95, 0.95), (Railing, 0.45, 0.85)]);
    let least = [
        (Equipment, 0.85, 0.9),
        (Vehicle, 0.85, 0.9),
        (ParkingSpace, 0.8, 0.95),
        (Stair, 0.75, 0.8),
        (Sprinkler, 0.7, 0.95),
    ];
    check(&things, &least);
}
