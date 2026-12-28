//! Labeling checked against the generated building, where the color of a point
//! tells which surface it came from.

use s2p_core::elements::{ElementsFile, Shape};
use s2p_core::ingest::{ingest, IngestOptions};
use s2p_core::items::ItemType;
use s2p_core::label::{label, DEFAULT_TOLERANCE_M};
use s2p_core::manifest::{Labels, Manifest, WorkFolder};
use s2p_core::progress::Progress;
use s2p_core::synth::{synth, truth_path, SynthOptions};
use s2p_core::tile::{PointRecord, RawRecord, TileReader};
use s2p_core::verify::verify;
use s2p_core::Error;
use std::fs;
use std::path::{Path, PathBuf};

fn prepared(name: &str, o: &SynthOptions) -> (PathBuf, ElementsFile) {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    if dir.exists() {
        fs::remove_dir_all(&dir).unwrap();
    }
    fs::create_dir_all(&dir).unwrap();
    let file = dir.join("in.e57");
    synth(&file, o, |_| ()).unwrap();
    let work = dir.join("work");
    ingest(&file, &work, &IngestOptions::default(), &Progress::new()).unwrap();
    (work, ElementsFile::load(&truth_path(&file)).unwrap())
}

fn run(work: &Path, e: &ElementsFile, max_ram: u64) -> Result<Manifest, Error> {
    let o = IngestOptions {
        max_ram,
        ..Default::default()
    };
    label(work, e.clone(), DEFAULT_TOLERANCE_M, &o, &Progress::new())
}

fn count(m: &Manifest, item: ItemType) -> u64 {
    m.tiles.iter().filter_map(|t| t.items.get(&item)).sum()
}

/// The surface a point was generated on, from its color.
fn painted(r: &PointRecord) -> ItemType {
    let near = |c: [u8; 3]| (0..3).all(|i| r.rgb[i].abs_diff(c[i]) <= 8);
    if near([190, 90, 50]) {
        ItemType::Pipe
    } else if near([170, 175, 180]) {
        ItemType::Duct
    } else {
        ItemType::Unclassified
    }
}

fn check(name: &str, world_offset: [f64; 3]) {
    let o = SynthOptions {
        scans: 4,
        points: 1_500_000,
        world_offset,
        ..Default::default()
    };
    let (work, elements) = prepared(name, &o);
    let m = run(&work, &elements, 1 << 30).unwrap();
    assert_eq!(m.labels, Labels::Done);
    // Checksums and counts prove that grouping lost nothing.
    assert_eq!(verify(&work, &Progress::new()).unwrap(), m);
    assert_eq!(m.totals().kept, 1_500_000);

    let mut table = [[0u64; 3]; 3];
    for t in &m.tiles {
        let mut reader = TileReader::open(&work.join("tiles").join(t.key.file_name())).unwrap();
        for item in [ItemType::Unclassified, ItemType::Pipe, ItemType::Duct] {
            let expected = t.items.get(&item).copied().unwrap_or(0);
            let bytes = reader.read_group(item, 0, u64::MAX).unwrap();
            let records: &[RawRecord] = bytes.as_chunks().0;
            assert_eq!(records.len() as u64, expected);
            for r in records {
                table[item.code()][painted(&PointRecord::from_bytes(r)).code()] += 1;
            }
        }
    }
    for item in [ItemType::Pipe, ItemType::Duct] {
        let i = item.code();
        let right = table[i][i];
        let painted: u64 = table.iter().map(|row| row[i]).sum();
        let labeled: u64 = table[i].iter().sum();
        assert!(right > 5_000, "{table:?}");
        assert!(
            right as f64 > 0.999 * painted as f64,
            "missed too many: {table:?}"
        );
        // Walls touch the pipe ends, so a few of their points are close enough.
        assert!(
            right as f64 > 0.98 * labeled as f64,
            "took too many: {table:?}"
        );
    }

    // The stored elements line up with the stored points.
    let stored = ElementsFile::load(&work.join("elements.json")).unwrap();
    assert_eq!(stored.origin_shift, m.origin_shift);
    for (a, b) in stored.elements.iter().zip(&elements.elements) {
        for i in 0..3 {
            let world = a.shape.ends().0[i] + stored.origin_shift[i];
            let expected = b.shape.ends().0[i] + elements.origin_shift[i];
            assert!((world - expected).abs() < 1e-6);
        }
    }
}

#[test]
fn labels_match_the_building() {
    check("label", [0.0; 3]);
}

#[test]
fn labels_match_in_survey_coordinates() {
    check("label_survey", [612_345.25, 4_200_111.5, 310.0]);
}

#[test]
fn labeling_can_be_repeated_undone_and_run_in_little_memory() {
    let o = SynthOptions {
        points: 600_000,
        ..Default::default()
    };
    let (work, elements) = prepared("label_again", &o);
    let first = run(&work, &elements, 1 << 30).unwrap();
    // Small enough to force writing each tile in parts.
    let small = run(&work, &elements, 200_000).unwrap();
    assert_eq!(first, small);
    verify(&work, &Progress::new()).unwrap();

    let mut none = elements.clone();
    none.elements.clear();
    let cleared = run(&work, &none, 1 << 30).unwrap();
    assert_eq!(count(&cleared, ItemType::Unclassified), 600_000);
    assert_eq!(count(&cleared, ItemType::Pipe), 0);
    verify(&work, &Progress::new()).unwrap();

    // An interrupted run is recognised and can simply be repeated.
    let folder = WorkFolder::existing(&work).unwrap();
    let mut m = folder.load().unwrap().unwrap();
    m.labels = Labels::InProgress;
    folder.save(&m).unwrap();
    drop(folder);
    assert!(matches!(
        verify(&work, &Progress::new()),
        Err(Error::WorkFolder(_))
    ));
    assert_eq!(run(&work, &elements, 1 << 30).unwrap(), first);
    verify(&work, &Progress::new()).unwrap();
}

#[test]
fn bad_elements_files_are_refused() {
    let o = SynthOptions {
        scans: 1,
        points: 1_000,
        ..Default::default()
    };
    let (work, elements) = prepared("label_bad", &o);
    let path = work.with_file_name("bad.json");
    let refused = |change: &dyn Fn(&mut ElementsFile)| {
        let mut e = elements.clone();
        change(&mut e);
        e.save(&path).unwrap();
        ElementsFile::load(&path).is_err()
    };
    assert!(!refused(&|_| ()));
    assert!(refused(&|e| e.units = "ft".into()));
    assert!(refused(&|e| e.schema_version = "0.2.0".into()));
    assert!(refused(&|e| {
        e.elements[0].shape = Shape::Cylinder {
            start: [0.0; 3],
            end: [0.0; 3],
            radius: 0.1,
        };
    }));
}
