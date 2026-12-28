//! Searching on the graphics card and on the processor, checked against each
//! other. Without a suitable card there is nothing to check.

mod common;

use common::{options, prepared};
use s2p_core::analyze::analyze;
use s2p_core::elements::ElementsFile;
use s2p_core::gpu;
use s2p_core::ingest::IngestOptions;
use s2p_core::items::ItemType;
use s2p_core::progress::Progress;
use s2p_core::score_types::score_types;
use s2p_core::synth::{BuildingKind, SynthOptions};
use std::path::Path;

fn floor() -> SynthOptions {
    SynthOptions {
        building: BuildingKind::Services,
        scans: 3,
        points: 10_000_000,
        seed: 21,
        noise_m: 0.001,
        ..SynthOptions::default()
    }
}

fn analyzed(work: &Path, options: &IngestOptions) -> ElementsFile {
    analyze(work, options, &Progress::new()).unwrap();
    ElementsFile::load(&work.join("elements.json")).unwrap()
}

#[test]
fn the_card_repeats_itself_and_agrees_with_the_processor() {
    let with = options(0);
    let Some(name) = gpu::name(&with) else {
        println!("no graphics card to check");
        return;
    };
    println!("checked on {name}");
    let (work, truth) = prepared("card", &floor(), 0);

    // The same to the last digit, over an earlier result and with fewer threads.
    let first = analyzed(&work, &with);
    let second = analyzed(&work, &options(3));
    assert_eq!(first.elements.len(), second.elements.len());
    for (a, b) in first.elements.iter().zip(&second.elements) {
        assert_eq!(a, b);
    }

    // The processor looks in a slightly different way, but finds the same things.
    let without = IngestOptions { gpu: false, ..with };
    assert_eq!(gpu::name(&without), None);
    let processor = analyzed(&work, &without);
    let scores = |f: ElementsFile| score_types(&f.relative_to(truth.origin_shift), &truth);
    let (card, processor) = (scores(second), scores(processor));
    use ItemType::*;
    for class in [Pipe, Duct, Conduit, CableTray, Unistrut, Hanger, Lighting] {
        let [c, p] = [&card, &processor].map(|s| s[&class]);
        let shares = [
            (c.found_share(), p.found_share()),
            (c.right_share(), p.right_share()),
        ];
        println!("{class:?} {shares:.3?}");
        for (c, p) in shares {
            assert!(c > 0.7 && c > p - 0.08, "{class:?}: {c:.3}, not {p:.3}");
        }
    }
}
