//! End-to-end tests on small generated E57 files.

use e57::{
    CartesianBounds, E57Writer, Quaternion, Record, RecordDataType, RecordName, RecordValue,
    Transform, Translation,
};
use s2p_core::ingest::{check_crc, ingest, IngestOptions};
use s2p_core::manifest::{Manifest, WorkFolder};
use s2p_core::merge::merge;
use s2p_core::progress::Progress;
use s2p_core::rng::Rng;
use s2p_core::spill::{SpillFile, SpillWriter};
use s2p_core::synth::{synth, SynthOptions};
use s2p_core::tile::{PointRecord, RawRecord, TileKey, TileReader, HEADER_BYTES, RECORD_BYTES};
use s2p_core::verify::verify;
use s2p_core::Error;
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};

type V3 = [f64; 3];

/// Fresh folder per test, on the same drive as the build output.
fn folder(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    if dir.exists() {
        fs::remove_dir_all(&dir).unwrap();
    }
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn run(source: &Path, work: &Path) -> Result<Manifest, Error> {
    ingest(source, work, &IngestOptions::default(), &Progress::new())
}

fn stored(work: &Path, m: &Manifest) -> Vec<(TileKey, PointRecord)> {
    let mut out = Vec::new();
    for t in &m.tiles {
        let path = work.join("tiles").join(t.key.file_name());
        let mut r = TileReader::open(&path).unwrap();
        while let Some(chunk) = r.next_chunk().unwrap() {
            out.extend(chunk.iter().map(|b| (t.key, PointRecord::from_bytes(b))));
        }
    }
    out
}

fn world(m: &Manifest, key: TileKey, r: &PointRecord) -> V3 {
    let p = r.position(key);
    [0, 1, 2].map(|i| p[i] + m.origin_shift[i])
}

fn xyz(data_type: RecordDataType) -> Vec<Record> {
    [
        RecordName::CartesianX,
        RecordName::CartesianY,
        RecordName::CartesianZ,
    ]
    .map(|name| Record {
        name,
        data_type: data_type.clone(),
    })
    .to_vec()
}

fn color() -> [Record; 3] {
    [
        Record::COLOR_RED_U8,
        Record::COLOR_GREEN_U8,
        Record::COLOR_BLUE_U8,
    ]
}

/// Puts a number in the color so a stored point can be traced to its source.
fn id_color(id: u32) -> [RecordValue; 3] {
    let [r, g, b, _] = id.to_le_bytes();
    [r, g, b].map(|v| RecordValue::Integer(i64::from(v)))
}

fn id_of(r: &PointRecord) -> u32 {
    u32::from_le_bytes([r.rgb[0], r.rgb[1], r.rgb[2], 0])
}

fn doubles(p: V3) -> [RecordValue; 3] {
    p.map(RecordValue::Double)
}

struct Turn {
    axis: V3,
    angle: f64,
    shift: V3,
}

impl Turn {
    fn transform(&self, quaternion_length: f64) -> Transform {
        let (s, c) = (self.angle / 2.0).sin_cos();
        let q = [c, self.axis[0] * s, self.axis[1] * s, self.axis[2] * s];
        let [w, x, y, z] = q.map(|v| v * quaternion_length);
        Transform {
            rotation: Quaternion { w, x, y, z },
            translation: Translation {
                x: self.shift[0],
                y: self.shift[1],
                z: self.shift[2],
            },
        }
    }

    /// Rodrigues' formula: deliberately not quaternion math, so an error in
    /// the crate or in our use of it cannot cancel out here.
    fn apply(&self, p: V3) -> V3 {
        let k = self.axis;
        let (s, c) = self.angle.sin_cos();
        let kxp = [
            k[1] * p[2] - k[2] * p[1],
            k[2] * p[0] - k[0] * p[2],
            k[0] * p[1] - k[1] * p[0],
        ];
        let kp = k[0] * p[0] + k[1] * p[1] + k[2] * p[2];
        [0, 1, 2].map(|i| p[i] * c + kxp[i] * s + k[i] * kp * (1.0 - c) + self.shift[i])
    }
}

/// Half the storage step of 0.1 mm, plus room for float rounding.
const TOLERANCE_M: f64 = 0.000_050_1;

fn assert_close(expected: V3, got: V3) {
    for i in 0..3 {
        assert!(
            (expected[i] - got[i]).abs() <= TOLERANCE_M,
            "expected {expected:?}, got {got:?}"
        );
    }
}

fn check_poses(name: &str, data_type: RecordDataType, survey: V3, quaternion_length: f64) {
    const PER_SCAN: u32 = 20_000;
    let dir = folder(name);
    let file = dir.join("in.e57");
    let turns = [
        Turn {
            axis: [0.0, 0.0, 1.0],
            angle: 1.1,
            shift: [3.0, -7.0, 1.6],
        },
        Turn {
            axis: [0.6, 0.0, 0.8],
            angle: -2.5,
            shift: [-20.0, 11.0, 5.6],
        },
        Turn {
            axis: [0.0, 1.0, 0.0],
            angle: 0.03,
            shift: [0.0, 0.0, 0.0],
        },
    ]
    .map(|t| Turn {
        shift: [0, 1, 2].map(|i| t.shift[i] + survey[i]),
        ..t
    });

    let mut expected = HashMap::new();
    let mut rng = Rng::new(7);
    let mut writer = E57Writer::from_file(&file, "test").unwrap();
    for (scan, turn) in turns.iter().enumerate() {
        let mut proto = xyz(data_type.clone());
        proto.extend(color());
        let mut w = writer
            .add_pointcloud(&format!("scan{scan}"), proto)
            .unwrap();
        w.set_transform(Some(turn.transform(quaternion_length)));
        for i in 0..PER_SCAN {
            let id = scan as u32 * PER_SCAN + i;
            let p = [0; 3].map(|_| (rng.unit() - 0.5) * 60.0);
            // What the file really says after its own rounding.
            let (values, exact) = match data_type {
                RecordDataType::ScaledInteger { scale, .. } => {
                    let n = p.map(|v| (v / scale).round());
                    (
                        n.map(|v| RecordValue::ScaledInteger(v as i64)),
                        n.map(|v| v * scale),
                    )
                }
                RecordDataType::Single { .. } => (
                    p.map(|v| RecordValue::Single(v as f32)),
                    p.map(|v| f64::from(v as f32)),
                ),
                _ => (doubles(p), p),
            };
            w.add_point(values.into_iter().chain(id_color(id)).collect())
                .unwrap();
            expected.insert(id, (scan as u16, turn.apply(exact)));
        }
        w.finalize().unwrap();
    }
    writer.finalize().unwrap();

    let work = dir.join("work");
    let m = run(&file, &work).unwrap();
    let points = stored(&work, &m);
    assert_eq!(points.len(), expected.len());
    for (key, r) in &points {
        // Removing makes a duplicated point fail.
        let (scan, p) = expected
            .remove(&id_of(r))
            .expect("unknown or repeated point");
        assert_eq!(r.scan, scan);
        assert_close(p, world(&m, *key, r));
    }
    let shift = survey.map(|v| {
        if v.abs() < 10_000.0 {
            0.0
        } else {
            (v / 1000.0).floor() * 1000.0
        }
    });
    for i in 0..3 {
        // The first point decides, so it may fall in the next kilometer.
        assert!((m.origin_shift[i] - shift[i]).abs() <= 1000.0);
    }
    let corrected = m.scans.iter().all(|s| s.warnings.len() == 1);
    assert_eq!(corrected, quaternion_length != 1.0);
    verify(&work, &Progress::new()).unwrap();
}

#[test]
fn pose_applied_once_scaled_integers() {
    let t = RecordDataType::ScaledInteger {
        min: -400_000,
        max: 400_000,
        scale: 0.0001,
        offset: 0.0,
    };
    check_poses("pose_scaled", t, [0.0; 3], 1.0);
}

#[test]
fn pose_applied_once_f32() {
    check_poses("pose_f32", RecordDataType::F32, [0.0; 3], 1.0);
}

#[test]
fn pose_applied_once_survey_coordinates() {
    check_poses(
        "pose_survey",
        RecordDataType::F64,
        [512_345.6, -4_123_456.7, 85.0],
        1.0,
    );
}

#[test]
fn rotation_of_wrong_length_is_corrected() {
    check_poses("pose_length", RecordDataType::F64, [0.0; 3], 1.01);
}

#[test]
fn unusable_points_are_counted_not_stored() {
    let dir = folder("unusable");
    let file = dir.join("in.e57");
    let mut writer = E57Writer::from_file(&file, "test").unwrap();
    let mut proto = xyz(RecordDataType::F64);
    proto.push(Record::CARTESIAN_INVALID_STATE);
    proto.extend(color());
    let mut w = writer.add_pointcloud("scan", proto).unwrap();
    let nan = f64::NAN;
    let cases = [
        ([1.0, 2.0, 3.0], 0),
        ([1.0, 0.0, 0.0], 1),
        ([0.0, 0.0, 0.0], 2),
        ([0.0, 0.0, 0.0], 2),
        ([nan, 0.0, 0.0], 0),
        ([0.0, 1e12, 0.0], 0),
        ([0.0, 0.0, -200_000.0], 0),
        // Shared tile corner and just below it.
        ([4.0, 4.0, 4.0], 0),
        ([-0.0001, 0.0, 0.0], 0),
    ];
    for (i, (p, state)) in cases.into_iter().enumerate() {
        let mut v = doubles(p).to_vec();
        v.push(RecordValue::Integer(state));
        v.extend(id_color(i as u32));
        w.add_point(v).unwrap();
    }
    w.set_cartesian_bounds(Some(CartesianBounds::default()));
    w.finalize().unwrap();
    writer.finalize().unwrap();

    let work = dir.join("work");
    let m = run(&file, &work).unwrap();
    let t = m.totals();
    assert_eq!((t.read, t.kept), (9, 3));
    assert_eq!((t.invalid, t.direction_only, t.out_of_range), (2, 1, 3));
    let mut found: Vec<_> = stored(&work, &m)
        .iter()
        .map(|(k, r)| (id_of(r), k.x, r.pos[0]))
        .collect();
    found.sort_unstable();
    assert_eq!(found, [(0, 0, 10_000), (7, 1, 0), (8, -1, 39_999)]);
    verify(&work, &Progress::new()).unwrap();
}

#[test]
fn missing_color_is_reported_and_not_faked() {
    let dir = folder("no_color");
    let file = dir.join("in.e57");
    let mut writer = E57Writer::from_file(&file, "test").unwrap();
    let mut proto = xyz(RecordDataType::F32);
    proto.push(Record::INTENSITY_U16);
    let mut w = writer.add_pointcloud("scan", proto).unwrap();
    for i in 0..256 {
        let mut v = vec![RecordValue::Single(i as f32 * 0.01); 3];
        v.push(RecordValue::Integer(i * 257));
        w.add_point(v).unwrap();
    }
    w.finalize().unwrap();
    writer.finalize().unwrap();

    let work = dir.join("work");
    let m = run(&file, &work).unwrap();
    assert!(!m.scans[0].has_color && m.scans[0].has_intensity);
    assert!(m.scans[0].pose.is_none());
    let mut seen: Vec<u8> = stored(&work, &m)
        .iter()
        .map(|(_, r)| {
            assert_eq!(r.rgb, [0; 3], "gray must not be passed off as color");
            r.intensity
        })
        .collect();
    seen.sort_unstable();
    assert_eq!(seen, (0..=255).collect::<Vec<u8>>());
}

#[test]
fn float_intensity_without_range_gives_a_warning() {
    let dir = folder("intensity_range");
    let file = dir.join("in.e57");
    let mut writer = E57Writer::from_file(&file, "test").unwrap();
    let mut proto = xyz(RecordDataType::F32);
    proto.push(Record {
        name: RecordName::Intensity,
        data_type: RecordDataType::F32,
    });
    let mut w = writer.add_pointcloud("scan", proto).unwrap();
    w.set_intensity_limits(None);
    w.add_point(vec![RecordValue::Single(0.5); 4]).unwrap();
    w.finalize().unwrap();
    writer.finalize().unwrap();
    let m = run(&file, &dir.join("work")).unwrap();
    assert!(m.scans[0].warnings[0].contains("intensity"));
}

#[test]
fn spherical_scans_are_converted_and_posed() {
    let dir = folder("spherical");
    let file = dir.join("in.e57");
    let turn = Turn {
        axis: [0.0, 0.0, 1.0],
        angle: 0.7,
        shift: [5.0, 6.0, 1.5],
    };
    let mut writer = E57Writer::from_file(&file, "test").unwrap();
    let mut proto = vec![
        Record::SPHERICAL_RANGE_F64,
        Record::SPHERICAL_AZIMUTH_F64,
        Record::SPHERICAL_ELEVATION_F64,
    ];
    proto.extend(color());
    let mut w = writer.add_pointcloud("scan", proto).unwrap();
    w.set_transform(Some(turn.transform(1.0)));
    let mut expected = Vec::new();
    for i in 0..500u32 {
        let (range, az, el) = (
            1.0 + f64::from(i) * 0.03,
            f64::from(i) * 0.01 - 2.5,
            f64::from(i) * 0.004 - 1.0,
        );
        w.add_point(
            doubles([range, az, el])
                .into_iter()
                .chain(id_color(i))
                .collect(),
        )
        .unwrap();
        let flat = range * el.cos();
        expected.push(turn.apply([flat * az.cos(), flat * az.sin(), range * el.sin()]));
    }
    w.finalize().unwrap();
    writer.finalize().unwrap();
    let work = dir.join("work");
    let m = run(&file, &work).unwrap();
    let points = stored(&work, &m);
    assert_eq!(points.len(), 500);
    for (key, r) in points {
        assert_close(expected[id_of(&r) as usize], world(&m, key, &r));
    }
}

fn tile_bytes(work: &Path) -> BTreeMap<String, Vec<u8>> {
    fs::read_dir(work.join("tiles"))
        .unwrap()
        .map(|e| {
            let e = e.unwrap();
            (
                e.file_name().into_string().unwrap(),
                fs::read(e.path()).unwrap(),
            )
        })
        .collect()
}

fn small_synth(dir: &Path, scans: u16, points: u64) -> PathBuf {
    let file = dir.join("in.e57");
    let o = SynthOptions {
        scans,
        points,
        invalid_percent: 1.0,
        ..Default::default()
    };
    synth(&file, &o, |_| ()).unwrap();
    file
}

#[test]
fn result_does_not_depend_on_threads_or_memory() {
    let dir = folder("deterministic");
    let file = small_synth(&dir, 5, 400_000);
    let run_with = |name: &str, threads, max_ram| {
        let work = dir.join(name);
        let o = IngestOptions {
            threads,
            max_ram,
            ..Default::default()
        };
        let m = ingest(&file, &work, &o, &Progress::new()).unwrap();
        (m, tile_bytes(&work))
    };
    let a = run_with("a", 1, 256 << 20);
    let b = run_with("b", 16, 4 << 30);
    assert_eq!(a.0.tiles, b.0.tiles);
    assert!(a.1 == b.1, "tile files differ");
}

/// Budgets far below the size of the data force the paths that only very dense
/// scans reach: early flushes and tiles written in several parts.
#[test]
fn tiny_memory_loses_nothing_and_still_mixes_scans() {
    const PER_SCAN: u32 = 30_000;
    let dir = folder("tiny_memory");
    let work = WorkFolder::create(&dir.join("work")).unwrap();
    fs::create_dir_all(work.spill_dir()).unwrap();
    let key = TileKey { x: -1, y: 2, z: 0 };
    let mut spills = Vec::new();
    for scan in 0..3u16 {
        let path = work.spill_path(scan);
        let mut w = SpillWriter::create(&path, 1).unwrap();
        for i in 0..PER_SCAN {
            let id = (u32::from(scan) * PER_SCAN + i).to_le_bytes();
            let r = PointRecord {
                pos: [i as u16, 5, 6],
                scan,
                rgb: [id[0], id[1], id[2]],
                intensity: 9,
            };
            w.push(key, r).unwrap();
            // A second tile keeps the budget under pressure.
            w.push(
                TileKey {
                    x: i as i32 % 50,
                    y: 0,
                    z: 0,
                },
                r,
            )
            .unwrap();
        }
        w.finish().unwrap();
        spills.push(SpillFile::open(&path).unwrap());
    }
    let tiles = merge(&work, &spills, 200_000, &Progress::new()).unwrap();
    assert_eq!(
        tiles.iter().map(|t| t.count).sum::<u64>(),
        6 * u64::from(PER_SCAN)
    );

    let bytes = fs::read(work.tile_path(key)).unwrap();
    let records: &[RawRecord] = bytes[HEADER_BYTES..].as_chunks::<RECORD_BYTES>().0;

    let mut ids: Vec<u32> = records
        .iter()
        .map(|b| id_of(&PointRecord::from_bytes(b)))
        .collect();
    // The start of a tile must represent all of it: each scan has a third.
    for scan in 0..3 {
        let first = &ids[..3_000];
        let share = first.iter().filter(|&&id| id / PER_SCAN == scan).count();
        assert!(
            (850..1150).contains(&share),
            "scan {scan} has {share} of 3000"
        );
    }
    ids.sort_unstable();
    assert!(ids.into_iter().eq(0..3 * PER_SCAN));
}

#[test]
fn damaged_file_gives_a_clear_error() {
    let dir = folder("damaged");
    let file = small_synth(&dir, 3, 60_000);
    let mut bytes = fs::read(&file).unwrap();
    let middle = bytes.len() / 2;
    bytes[middle] ^= 0x10;
    fs::write(&file, &bytes).unwrap();

    let work = dir.join("work");
    let error = run(&file, &work).unwrap_err();
    assert_eq!(error.to_string(), "cannot read scan 2");
    let mut text = String::new();
    let mut cause: Option<&dyn std::error::Error> = Some(&error);
    while let Some(e) = cause {
        text += &format!("{e}; ");
        cause = e.source();
    }
    assert!(text.contains("invalid checksum"), "{text}");
    assert!(check_crc(&file).is_err());
    // Nothing may treat this folder as finished.
    assert!(matches!(
        verify(&work, &Progress::new()),
        Err(Error::WorkFolder(_))
    ));

    fs::write(&file, &bytes[..middle / 1024 * 1024]).unwrap();
    assert!(run(&file, &dir.join("cut")).is_err());
}

#[test]
fn verify_notices_changed_and_missing_tiles() {
    let dir = folder("verify");
    let file = small_synth(&dir, 2, 50_000);
    let work = dir.join("work");
    let m = run(&file, &work).unwrap();
    verify(&work, &Progress::new()).unwrap();

    let path = work.join("tiles").join(m.tiles[3].key.file_name());
    let good = fs::read(&path).unwrap();
    let mut bad = good.clone();
    bad[HEADER_BYTES + 100] ^= 1;

    fs::write(&path, &bad).unwrap();
    assert!(matches!(
        verify(&work, &Progress::new()),
        Err(Error::Corrupt(_))
    ));
    fs::write(&path, &good[..good.len() - RECORD_BYTES]).unwrap();
    assert!(matches!(
        verify(&work, &Progress::new()),
        Err(Error::Corrupt(_))
    ));
    fs::remove_file(&path).unwrap();
    assert!(verify(&work, &Progress::new()).is_err());
    fs::write(&path, &good).unwrap();
    verify(&work, &Progress::new()).unwrap();
}

#[test]
fn work_folder_is_protected() {
    let dir = folder("protect");
    let file = small_synth(&dir, 2, 20_000);

    // Someone else's files are never touched, even with --restart.
    let foreign = dir.join("foreign");
    fs::create_dir_all(&foreign).unwrap();
    fs::write(foreign.join("notes.txt"), "keep").unwrap();
    let restart = IngestOptions {
        restart: true,
        ..Default::default()
    };
    for o in [IngestOptions::default(), restart.clone()] {
        let e = ingest(&file, &foreign, &o, &Progress::new()).unwrap_err();
        assert!(matches!(e, Error::WorkFolder(_)));
    }
    assert_eq!(fs::read_dir(&foreign).unwrap().count(), 1);

    let work = dir.join("work");
    let first = run(&file, &work).unwrap();
    assert!(!work.join("spill").exists());

    // Only one run at a time.
    let held = WorkFolder::existing(&work).unwrap();
    assert!(matches!(run(&file, &work), Err(Error::WorkFolder(_))));
    drop(held);

    // A different scan needs its own folder, or --restart.
    let other = dir.join("other.e57");
    let o = SynthOptions {
        scans: 1,
        points: 5_000,
        seed: 9,
        ..Default::default()
    };
    synth(&other, &o, |_| ()).unwrap();
    assert!(matches!(run(&other, &work), Err(Error::WorkFolder(_))));
    assert_eq!(run(&file, &work).unwrap(), first);
    let second = ingest(&other, &work, &restart, &Progress::new()).unwrap();
    assert_eq!(second.totals().kept, 5_000);
    assert_eq!(tile_bytes(&work).len(), second.tiles.len());
    verify(&work, &Progress::new()).unwrap();
}

/// The generator is the ground truth of later stages, so check it too.
#[test]
fn synthetic_building_matches_its_truth() {
    let dir = folder("synth_truth");
    for (name, scans) in [("multi", 6), ("single", 1)] {
        let file = dir.join(format!("{name}.e57"));
        let o = SynthOptions {
            scans,
            points: 1_500_000,
            ..Default::default()
        };
        synth(&file, &o, |_| ()).unwrap();
        let work = dir.join(name);
        let m = run(&file, &work).unwrap();
        assert_eq!(m.totals().kept, 1_500_000);
        assert_eq!(m.scans[0].pose.is_some(), scans > 1);

        // 6" pipe on level 1: centerline y = 6, z = 3.1, radius 84.15 mm.
        let (mut n, mut sum) = (0u32, 0.0);
        for (key, r) in stored(&work, &m) {
            let p = world(&m, key, &r);
            for (v, max) in p.into_iter().zip([40.0, 24.0, 7.7]) {
                assert!(
                    (-0.01..=max + 0.01).contains(&v),
                    "outside the building: {p:?}"
                );
            }
            let radius = (p[1] - 6.0).hypot(p[2] - 3.1);
            // Skip the pipe that crosses below at x = 2 and the end walls.
            if radius < 0.12 && (3.0..19.0).contains(&p[0]) {
                n += 1;
                sum += radius;
            }
        }
        assert!(n > 500, "{name}: only {n} points on the pipe");
        let mean = sum / f64::from(n);
        assert!((mean - 0.084_15).abs() < 0.000_3, "{name}: radius {mean}");
    }
}
