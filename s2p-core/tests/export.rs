//! Exported files hold every point once, in place, with color and intensity.

use s2p_core::elements::ElementsFile;
use s2p_core::export::{export, ExportOptions, Exported};
use s2p_core::ingest::{ingest, IngestOptions};
use s2p_core::items::ItemType;
use s2p_core::label::{label, DEFAULT_TOLERANCE_M};
use s2p_core::levels::levels;
use s2p_core::manifest::Manifest;
use s2p_core::progress::Progress;
use s2p_core::rng::mix;
use s2p_core::synth::{synth, truth_path, SynthOptions};
use s2p_core::thin::thin;
use s2p_core::tile::{PointRecord, TileReader, UNITS_PER_M};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

/// Number of points and a sum over their contents, in any order.
type Sums = BTreeMap<ItemType, (u64, u64)>;

fn add(sums: &mut (u64, u64), at: [f64; 3], rgb: [u8; 3], intensity: u8) {
    let mut h = u64::from(intensity);
    for v in at.map(|v| (v * UNITS_PER_M).round() as i64 as u64) {
        h = mix(h ^ v);
    }
    for c in rgb {
        h = mix(h ^ u64::from(c));
    }
    sums.0 += 1;
    sums.1 = sums.1.wrapping_add(h);
}

fn in_tiles(work: &Path, m: &Manifest, within: impl Fn(f64) -> bool) -> Sums {
    let mut out = Sums::new();
    for t in &m.tiles {
        let mut reader = TileReader::open(&work.join("tiles").join(t.key.file_name())).unwrap();
        for item in t.items.keys() {
            let bytes = reader.read_group(*item, 0, u64::MAX).unwrap();
            for r in bytes.as_chunks().0 {
                let r = PointRecord::from_bytes(r);
                let at = r.position(t.key);
                if within(at[2]) {
                    add(out.entry(*item).or_default(), at, r.rgb, r.intensity);
                }
            }
        }
    }
    out
}

fn in_files(folder: &Path, files: &[Exported], origin: [f64; 3]) -> Sums {
    let mut out = Sums::new();
    for f in files {
        let mut e57 = e57::E57Reader::from_file(folder.join(&f.file)).unwrap();
        let clouds = e57.pointclouds();
        assert_eq!(clouds.len(), 1);
        assert_eq!(clouds[0].records, f.points);
        for p in e57.pointcloud_simple(&clouds[0]).unwrap() {
            let p = p.unwrap();
            let e57::CartesianCoordinate::Valid { x, y, z } = p.cartesian else {
                panic!("a point without a position");
            };
            let c = p.color.unwrap();
            let byte = |v: f32| (v * 255.0).round() as u8;
            let at = [x - origin[0], y - origin[1], z - origin[2]];
            let rgb = [c.red, c.green, c.blue].map(byte);
            let sums = out.entry(f.item).or_default();
            add(sums, at, rgb, byte(p.intensity.unwrap()));
        }
    }
    out
}

fn prepared() -> (PathBuf, PathBuf, Manifest) {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("export");
    if dir.exists() {
        fs::remove_dir_all(&dir).unwrap();
    }
    fs::create_dir_all(&dir).unwrap();
    let file = dir.join("in.e57");
    let o = SynthOptions {
        scans: 2,
        points: 600_000,
        // As with state plane coordinates.
        world_offset: [512_345.25, 4_123_456.5, 12.0],
        ..Default::default()
    };
    synth(&file, &o, |_| ()).unwrap();
    let work = dir.join("work");
    let run = IngestOptions::default();
    ingest(&file, &work, &run, &Progress::new()).unwrap();
    thin(&work, &run, &Progress::new()).unwrap();
    levels(&work, &run, false, &Progress::new()).unwrap();
    let truth = ElementsFile::load(&truth_path(&file)).unwrap();
    let m = label(&work, truth, DEFAULT_TOLERANCE_M, &run, &Progress::new()).unwrap();
    (dir, work, m)
}

#[test]
fn every_point_once_and_in_place() {
    let (dir, work, m) = prepared();
    assert_ne!(m.origin_shift, [0.0; 3]);
    let run = IngestOptions::default();
    let write = |folder: &Path, o: &ExportOptions| export(&work, folder, o, &run, &Progress::new());

    // Everything, a file per type.
    let all = dir.join("all");
    let files = write(&all, &ExportOptions::default()).unwrap();
    let names: Vec<&str> = files.iter().map(|f| f.file.as_str()).collect();
    assert_eq!(names, ["unclassified.e57", "pipes.e57", "ducts.e57"]);
    let expected = in_tiles(&work, &m, |_| true);
    assert_eq!(expected.values().map(|v| v.0).sum::<u64>(), 600_000);
    assert_eq!(in_files(&all, &files, m.origin_shift), expected);
    // No half-written files stay behind.
    assert_eq!(fs::read_dir(&all).unwrap().count(), 3);

    // A second run does not replace them unless told to.
    let pipes = ExportOptions {
        types: vec![ItemType::Pipe],
        ..Default::default()
    };
    assert!(write(&all, &pipes).is_err());
    let again = ExportOptions {
        overwrite: true,
        ..pipes.clone()
    };
    assert_eq!(write(&all, &again).unwrap(), files[1..2]);

    // One level, and a file per level.
    let found = s2p_core::levels::LevelsFile::load(&work.join("levels.json")).unwrap();
    let found = found.resolved(m.origin_shift);
    assert_eq!(found.len(), 2);
    let floor = found[1].z_floor - 0.1;
    let upper = ExportOptions {
        levels: vec!["l2".into()],
        ..pipes.clone()
    };
    let files = write(&dir.join("upper"), &upper).unwrap();
    let upper = in_files(&dir.join("upper"), &files, m.origin_shift);
    let mut expected = in_tiles(&work, &m, |z| z >= floor);
    expected.retain(|t, _| *t == ItemType::Pipe);
    assert_eq!(upper, expected);

    let split = ExportOptions {
        by_level: true,
        ..pipes.clone()
    };
    let files = write(&dir.join("split"), &split).unwrap();
    let names: Vec<&str> = files.iter().map(|f| f.file.as_str()).collect();
    assert_eq!(names, ["L1_pipes.e57", "L2_pipes.e57"]);
    let total: u64 = files.iter().map(|f| f.points).sum();
    assert_eq!(total, in_tiles(&work, &m, |_| true)[&ItemType::Pipe].0);

    let wrong = ExportOptions {
        levels: vec!["attic".into()],
        ..pipes
    };
    let e = write(&dir.join("wrong"), &wrong).unwrap_err().to_string();
    assert!(e.contains("attic") && e.contains("L1, L2"), "{e}");
}
