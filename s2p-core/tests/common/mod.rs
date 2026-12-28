//! Shared by the tests that search generated buildings.
#![allow(dead_code)]

use s2p_core::elements::{Element, ElementsFile, SCHEMA_VERSION};
use s2p_core::ingest::{ingest, IngestOptions};
use s2p_core::levels::levels;
use s2p_core::manifest::Manifest;
use s2p_core::progress::Progress;
use s2p_core::synth::{synth, truth_path, SynthOptions};
use s2p_core::thin::thin;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// 0 threads: as many as there are.
pub fn options(threads: usize) -> IngestOptions {
    let all = IngestOptions::default();
    IngestOptions {
        threads: if threads == 0 { all.threads } else { threads },
        ..all
    }
}

/// A generated building, ready for fitting. Returns the work folder and the
/// true elements.
pub fn prepared(name: &str, o: &SynthOptions, threads: usize) -> (PathBuf, ElementsFile) {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    if dir.exists() {
        fs::remove_dir_all(&dir).unwrap();
    }
    fs::create_dir_all(&dir).unwrap();
    let file = dir.join("in.e57");
    synth(&file, o, |_| ()).unwrap();
    let work = dir.join("work");
    let (options, progress) = (options(threads), Progress::new());
    ingest(&file, &work, &options, &progress).unwrap();
    fs::remove_file(&file).unwrap();
    thin(&work, &options, &progress).unwrap();
    levels(&work, &options, false, &progress).unwrap();
    (work, ElementsFile::load(&truth_path(&file)).unwrap())
}

/// Results in the form of a file, to compare them with the truth.
pub fn as_file(elements: Vec<Element>, manifest: &Manifest, truth: &ElementsFile) -> ElementsFile {
    ElementsFile {
        schema_version: SCHEMA_VERSION.into(),
        origin_shift: manifest.origin_shift,
        elements,
        ..truth.clone()
    }
}

/// Runs a check for every seed, four at a time.
pub fn for_seeds(seeds: std::ops::Range<u64>, check: impl Fn(u64) + Sync) {
    let next = AtomicU64::new(seeds.start);
    std::thread::scope(|s| {
        for _ in 0..4 {
            s.spawn(|| loop {
                let seed = next.fetch_add(1, Relaxed);
                if seed >= seeds.end {
                    break;
                }
                check(seed);
            });
        }
    });
}
