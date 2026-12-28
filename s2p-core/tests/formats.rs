//! Point clouds other than E57, generated here in every format, and read back
//! from the tiles.

mod common;

use common::prepared;
use s2p_core::analyze::analyze;
use s2p_core::clouds::{kind_of, Kind, Unit};
use s2p_core::elements::{ElementsFile, ElementsSource, SCHEMA_VERSION};
use s2p_core::info::info;
use s2p_core::ingest::{ingest, ingest_all, IngestOptions};
use s2p_core::items::ItemType;
use s2p_core::manifest::{Manifest, WorkFolder};
use s2p_core::progress::Progress;
use s2p_core::project::save_project;
use s2p_core::rng::Rng;
use s2p_core::score_types::score_types;
use s2p_core::synth::{BuildingKind, SynthOptions};
use s2p_core::tile::{PointRecord, TileReader};
use s2p_core::verify::verify;
use s2p_core::Error;
use std::collections::HashMap;
use std::fmt::Write as _;
use std::fs;
use std::io::{Cursor, Write as _};
use std::path::{Path, PathBuf};

type V3 = [f64; 3];

/// Enough for more than one piece of every kind.
const POINTS: u32 = 150_000;

fn folder(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("formats_{name}"));
    if dir.exists() {
        fs::remove_dir_all(&dir).unwrap();
    }
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// A generated point. Its color holds its number, so it can be found again.
#[derive(Clone, Copy)]
struct Point {
    at: V3,
    rgb: [u8; 3],
    intensity: u8,
}

fn points(seed: u64) -> Vec<Point> {
    let mut rng = Rng::new(seed);
    (0..POINTS)
        .map(|i| {
            let [r, g, b, _] = i.to_le_bytes();
            // In steps of a tenth of a millimeter, as text files have them.
            let mut at = |size: f64| ((rng.unit() - 0.3) * size * 1e4).round() / 1e4;
            Point {
                at: [at(60.0), at(40.0), at(12.0)],
                rgb: [r, g, b.max(if i == 0 { 255 } else { 0 })],
                intensity: (i % 256) as u8,
            }
        })
        .collect()
}

fn number(rgb: [u8; 3]) -> usize {
    let n = u32::from_le_bytes([rgb[0], rgb[1], rgb[2], 0]) as usize;
    // The first one is the brightest, to show how colors are stored.
    if n == 255 << 16 {
        0
    } else {
        n
    }
}

fn stored(work: &Path, m: &Manifest) -> Vec<(V3, PointRecord)> {
    let mut out = Vec::new();
    for t in &m.tiles {
        let path = work.join("tiles").join(t.key.file_name());
        let mut r = TileReader::open(&path).unwrap();
        while let Some(chunk) = r.next_chunk().unwrap() {
            for b in chunk {
                let p = PointRecord::from_bytes(b);
                let at = p.position(t.key);
                out.push(([0, 1, 2].map(|i| at[i] + m.origin_shift[i]), p));
            }
        }
    }
    out
}

fn run(file: &Path, options: &IngestOptions) -> Result<(PathBuf, Manifest), Error> {
    let work = file.with_extension("work");
    let m = ingest(file, &work, options, &Progress::new())?;
    verify(&work, &Progress::new()).unwrap();
    Ok((work, m))
}

/// Checks that every point is there once, in place, with its color and its
/// intensity. `off` is how much the format itself rounds.
fn check(file: &Path, options: &IngestOptions, all: &[Point], off: f64) -> Manifest {
    let (work, m) = run(file, options).unwrap();
    let found = stored(&work, &m);
    assert_eq!(found.len(), all.len(), "{file:?}");
    let totals = m.totals();
    assert_eq!(totals.kept, all.len() as u64);
    let mut seen = vec![false; all.len()];
    for (at, p) in found {
        let n = number(p.rgb);
        assert!(
            !std::mem::replace(&mut seen[n], true),
            "{file:?}: {n} twice"
        );
        for i in 0..3 {
            let d = (at[i] - all[n].at[i]).abs();
            assert!(d <= 0.000_050_1 + off, "{file:?}: {n} is off by {d}");
        }
        if m.scans[0].has_intensity {
            let d = i32::from(p.intensity) - i32::from(all[n].intensity);
            assert!(d.abs() <= 1, "{file:?}: {n} has intensity {}", p.intensity);
        }
    }
    m
}

fn default() -> IngestOptions {
    IngestOptions::default()
}

#[test]
fn plain_text_in_many_dresses() {
    let dir = folder("text");
    let all = points(1);
    let mut a = String::from("// X Y Z R G B\n");
    let mut b = String::from("\"Intensity\";\"X[ft]\";\"Y[ft]\";\"Z[ft]\";\"R\";\"G\";\"B\"\r\n");
    let mut c = String::new();
    for p in &all {
        let ([x, y, z], [r, g, bl], i) = (p.at, p.rgb, p.intensity);
        writeln!(a, "{x:.4} {y:.4} {z:.4} {r} {g} {bl}").unwrap();
        let [fx, fy, fz] = p.at.map(|v| format!("{:.6}", v / 0.3048).replace('.', ","));
        write!(b, "{i};{fx};{fy};{fz};{r};{g};{bl}\r\n").unwrap();
        // Color first, and the intensity as a share.
        let share = f64::from(i) / 255.0;
        writeln!(c, "{x:.4},{y:.4},{z:.4},{r},{g},{bl},{share:.4}").unwrap();
    }
    let write = |name: &str, text: &str| {
        let file = dir.join(name);
        fs::write(&file, text).unwrap();
        file
    };
    let m = check(&write("a.xyz", &a), &default(), &all, 0.0);
    assert!(m.scans[0].has_color && !m.scans[0].has_intensity);
    assert!(m.scans[0].warnings[0].contains("read as meters"));
    // The last line of the third has no end.
    let file = write("c.csv", c.trim_end());
    let m = check(&file, &default(), &all, 0.0);
    assert!(m.scans[0].has_intensity);
    assert_eq!(m.scans[0].points, u64::from(POINTS));
    let feet = IngestOptions {
        unit: Some(Unit::Foot),
        ..default()
    };
    let file = write("b.txt", &b);
    let m = check(&file, &feet, &all, 1e-6);
    assert!(m.scans[0].warnings.is_empty());
    // Going on in another unit would mix two sizes.
    let again = ingest(
        &file,
        &file.with_extension("work"),
        &default(),
        &Progress::new(),
    );
    assert!(matches!(again, Err(Error::WorkFolder(_))));
}

#[test]
fn pts_files_with_leica_intensities() {
    let dir = folder("pts");
    let all = points(2);
    let mut text = format!("{POINTS}\r\n");
    for p in &all {
        let ([x, y, z], [r, g, b]) = (p.at, p.rgb);
        let i = (f64::from(p.intensity) / 255.0 * 4095.0).round() as i32 - 2048;
        write!(text, "{x:.4} {y:.4} {z:.4} {i} {r} {g} {b}\r\n").unwrap();
    }
    let file = dir.join("a.pts");
    fs::write(&file, &text).unwrap();
    check(&file, &default(), &all, 0.0);

    // Cut off in the middle: the first line says how many there should be.
    let file = dir.join("cut.pts");
    fs::write(&file, &text[..text.len() / 2]).unwrap();
    let e = run(&file, &default()).unwrap_err().to_string();
    assert!(e.contains("150000"), "{e}");
}

#[test]
fn ptx_files_with_several_moved_scans() {
    let dir = folder("ptx");
    let all = points(3);
    let mut text = String::new();
    let part = all.len() / 3;
    let mut none = 0;
    for (k, own) in all.chunks(part).enumerate() {
        // Far away, as with survey coordinates.
        let (s, c) = (0.4 + k as f64).sin_cos();
        let shift = [5.0 * k as f64, -3.0, 1.5];
        let every = 1000;
        let rows = own.len() + own.len().div_ceil(every);
        writeln!(text, "{rows}\n1").unwrap();
        writeln!(text, "{} {} {}", shift[0], shift[1], shift[2]).unwrap();
        writeln!(text, "{c} {s} 0\n{} {c} 0\n0 0 1", -s).unwrap();
        writeln!(text, "{c} {s} 0 0\n{} {c} 0 0\n0 0 1 0", -s).unwrap();
        writeln!(text, "{} {} {} 1", shift[0], shift[1], shift[2]).unwrap();
        for (i, p) in own.iter().enumerate() {
            if i % every == 0 {
                writeln!(text, "0 0 0 0.500000 0 0 0").unwrap();
                none += 1;
            }
            let d = [0, 1, 2].map(|i| p.at[i] - shift[i]);
            let own = [d[0] * c + d[1] * s, -d[0] * s + d[1] * c, d[2]];
            let ([x, y, z], [r, g, b]) = (own, p.rgb);
            let i = f64::from(p.intensity) / 255.0;
            writeln!(text, "{x:.6} {y:.6} {z:.6} {i:.6} {r} {g} {b}").unwrap();
        }
    }
    let file = dir.join("a.ptx");
    fs::write(&file, &text).unwrap();
    let m = check(&file, &default(), &all, 2e-6);
    assert_eq!((m.scans.len(), m.totals().invalid), (3, none));
    let pose = m.scans[2].pose.unwrap();
    assert_eq!(pose.translation, [10.0, -3.0, 1.5]);
    let half = 2.4f64 / 2.0;
    let q = [half.cos(), 0.0, 0.0, half.sin()];
    let sign = pose.rotation[0].signum() * q[0].signum();
    for (a, b) in pose.rotation.iter().zip(q) {
        assert!((a - b * sign).abs() < 1e-9, "{pose:?}");
    }
    // Its units are always meters, so there is nothing to ask.
    assert!(info(&file).unwrap().unit_m.is_some());

    fs::write(&file, &text[..text.len() - 5000]).unwrap();
    fs::remove_dir_all(file.with_extension("work")).unwrap();
    let e = run(&file, &default()).unwrap_err().to_string();
    assert!(e.contains("scan 3"), "{e}");
}

#[test]
fn ply_files_of_three_forms() {
    let dir = folder("ply");
    let all = points(4);
    let of = |format: &str, number: &str, before: &str, rgb: &str| {
        format!(
            "ply\nformat {format} 1.0\ncomment generated\n{before}element vertex {POINTS}\n\
             property {number} x\nproperty {number} y\nproperty {number} z\n\
             property {rgb} red\nproperty {rgb} green\nproperty {rgb} blue\n\
             property float scalar_Intensity\n\
             element face 1\nproperty list uchar int vertex_indices\nend_header\n"
        )
    };
    let camera = "element camera 2\nproperty float a\nproperty uchar b\n";
    let mut text = of("ascii", "float", camera, "uchar");
    text.push_str("1.5 2\n1.5 2\n");
    let mut little = of("binary_little_endian", "double", "", "uchar").into_bytes();
    let mut big = of("binary_big_endian", "float", camera, "ushort").into_bytes();
    big.extend([7; 10]);
    for p in &all {
        let ([x, y, z], [r, g, b]) = (p.at, p.rgb);
        let i = f32::from(p.intensity) / 255.0;
        writeln!(text, "{x} {y} {z} {r} {g} {b} {i}").unwrap();
        p.at.iter().for_each(|v| little.extend(v.to_le_bytes()));
        little.extend(p.rgb);
        little.extend(i.to_le_bytes());
        p.at.iter()
            .for_each(|v| big.extend((*v as f32).to_be_bytes()));
        p.rgb
            .iter()
            .for_each(|v| big.extend((u16::from(*v) * 257).to_be_bytes()));
        big.extend(i.to_be_bytes());
    }
    text.push_str("3 0 1 2\n");
    for b in [&mut little, &mut big] {
        b.push(3);
        b.extend([0; 12]);
    }
    let files = [
        ("a.ply", text.into_bytes()),
        ("b.ply", little),
        ("c.ply", big),
    ];
    for (name, bytes) in files {
        let file = dir.join(name);
        fs::write(&file, &bytes).unwrap();
        // Floats hold 60 m to about 2 thousandths of a millimeter.
        let m = check(&file, &default(), &all, 4e-6);
        assert!(m.scans[0].has_color && m.scans[0].has_intensity);
        fs::write(&file, &bytes[..bytes.len() * 2 / 3]).unwrap();
        fs::remove_dir_all(file.with_extension("work")).unwrap();
        let e = run(&file, &default()).unwrap_err().to_string();
        assert!(e.contains("150000"), "{e}");
    }
}

#[test]
fn pcd_files_of_three_forms() {
    let dir = folder("pcd");
    let all = points(5);
    let head = |data: &str| {
        format!(
            "# .PCD v0.7 - Point Cloud Data file format\nVERSION 0.7\n\
             FIELDS x y z normal rgb intensity\nSIZE 4 4 4 4 4 4\nTYPE F F F F U F\n\
             COUNT 1 1 1 2 1 1\nWIDTH {}\nHEIGHT 2\nVIEWPOINT 1 2 3 1 0 0 0\n\
             POINTS {POINTS}\nDATA {data}\n",
            POINTS / 2
        )
    };
    let packed = |p: &Point| u32::from_le_bytes([p.rgb[2], p.rgb[1], p.rgb[0], 0]);
    let numbers = |p: &Point| -> [[u8; 4]; 7] {
        let [x, y, z] = p.at.map(|v| (v as f32).to_le_bytes());
        let i = f32::from(p.intensity).to_le_bytes();
        [x, y, z, [1; 4], [2; 4], packed(p).to_le_bytes(), i]
    };
    let mut text = head("ascii");
    let mut together = head("binary").into_bytes();
    for p in &all {
        let [x, y, z] = p.at;
        writeln!(text, "{x} {y} {z} 0.1 0.2 {} {}", packed(p), p.intensity).unwrap();
        together.extend(numbers(p).concat());
    }
    let mut columns = Vec::new();
    // The two numbers of the direction stay together.
    for own in [&[0][..], &[1], &[2], &[3, 4], &[5], &[6]] {
        for p in &all {
            own.iter().for_each(|k| columns.extend(numbers(p)[*k]));
        }
    }
    // The simplest that LZF allows: nothing is shortened.
    let mut plain = Vec::new();
    for c in columns.chunks(32) {
        plain.push(c.len() as u8 - 1);
        plain.extend(c);
    }
    let mut compressed = head("binary_compressed").into_bytes();
    compressed.extend((plain.len() as u32).to_le_bytes());
    compressed.extend((columns.len() as u32).to_le_bytes());
    compressed.extend(plain);
    let files = [
        ("a.pcd", text.into_bytes()),
        ("b.pcd", together),
        ("c.pcd", compressed),
    ];
    for (name, bytes) in files {
        let file = dir.join(name);
        fs::write(&file, &bytes).unwrap();
        let m = check(&file, &default(), &all, 4e-6);
        assert_eq!(m.scans[0].pose.unwrap().translation, [1.0, 2.0, 3.0]);
        // Nothing temporary is left.
        assert!(!file.with_extension("work").join("spill").exists());
    }
}

/// A LAS file, or a LAZ file with chunks of that many points.
fn las(all: &[Point], format: u8, chunk: Option<u32>, survey: V3, wkt: &str) -> Vec<u8> {
    let long = format >= 6;
    let (size, color_at) = [(26, 20), (34, 28), (36, 30)][match format {
        2 => 0,
        3 => 1,
        _ => 2,
    }];
    // Two more bytes at the end of each point, as some programs add.
    let length = size + 2;
    let mut records = Vec::new();
    for (i, p) in all.iter().enumerate() {
        let mut r = vec![0u8; length];
        for k in 0..3 {
            let v = (p.at[k] * 1e4).round() as i32;
            r[4 * k..4 * k + 4].copy_from_slice(&v.to_le_bytes());
        }
        r[12..14].copy_from_slice(&(u16::from(p.intensity) * 257).to_le_bytes());
        for k in 0..3 {
            let v = u16::from(p.rgb[k]) * 257;
            r[color_at + 2 * k..color_at + 2 * k + 2].copy_from_slice(&v.to_le_bytes());
        }
        records.extend(&r);
        if i % 5000 == 0 {
            // The same again, but deleted.
            r[15] |= if long { 0x04 } else { 0x80 };
            records.extend(&r);
        }
    }
    let count = (records.len() / length) as u64;
    let mut extras: Vec<(&str, u16, Vec<u8>)> = vec![("LASF_Projection", 2112, wkt.into())];
    let mut packed = None;
    if let Some(chunk) = chunk {
        let vlr = laz::LazVlrBuilder::default()
            .with_point_format(format, 2)
            .unwrap()
            .with_fixed_chunk_size(chunk)
            .build();
        let mut data = Vec::new();
        vlr.write_to(&mut data).unwrap();
        extras.push(("laszip encoded", 22204, data));
        packed = Some(vlr);
    }
    let head_size: u16 = if long { 375 } else { 227 };
    let extra: usize = extras.iter().map(|e| 54 + e.2.len()).sum();
    let start = usize::from(head_size) + extra;
    let mut h = vec![0u8; usize::from(head_size)];
    let mut put = |at: usize, b: &[u8]| h[at..at + b.len()].copy_from_slice(b);
    put(0, b"LASF");
    put(24, &[1, if long { 4 } else { 2 }]);
    put(94, &head_size.to_le_bytes());
    put(96, &(start as u32).to_le_bytes());
    put(100, &(extras.len() as u32).to_le_bytes());
    put(104, &[format | if chunk.is_some() { 0x80 } else { 0 }]);
    put(105, &(length as u16).to_le_bytes());
    if long {
        put(247, &count.to_le_bytes());
    } else {
        put(107, &(count as u32).to_le_bytes());
    }
    for (k, shift) in survey.iter().enumerate() {
        put(131 + 8 * k, &1e-4f64.to_le_bytes());
        put(155 + 8 * k, &shift.to_le_bytes());
    }
    for (user, id, data) in extras {
        let mut v = vec![0u8; 54];
        v[2..2 + user.len()].copy_from_slice(user.as_bytes());
        v[18..20].copy_from_slice(&id.to_le_bytes());
        v[20..22].copy_from_slice(&(data.len() as u16).to_le_bytes());
        h.extend(v);
        h.extend(data);
    }
    let Some(vlr) = packed else {
        h.extend(records);
        return h;
    };
    let mut out = Cursor::new(h);
    out.set_position(start as u64);
    let mut packer = laz::LasZipCompressor::new(&mut out, vlr).unwrap();
    packer.compress_many(&records).unwrap();
    packer.done().unwrap();
    drop(packer);
    out.into_inner()
}

#[test]
fn las_and_laz_files_of_old_and_new_kinds() {
    let dir = folder("las");
    let all = points(6);
    let survey = [431_000.0, 98_000.0, 0.0];
    let moved = |scale: f64| -> Vec<Point> {
        let at = |p: V3| [0, 1, 2].map(|i| (p[i] + survey[i]) * scale);
        all.iter().map(|p| Point { at: at(p.at), ..*p }).collect()
    };
    let feet = r#"PROJCS["x",GEOGCS["y",UNIT["degree",0.017453]],UNIT["US survey foot",0.304800609601219]]"#;
    for (format, chunk, wkt) in [
        (2, None, ""),
        (3, None, feet),
        (7, None, feet),
        (2, Some(4_999), ""),
        (3, Some(50_000), feet),
        (7, Some(50_000), ""),
        // One chunk that is larger than everything.
        (7, Some(1_000_000), ""),
    ] {
        let kind = if chunk.is_some() { "laz" } else { "las" };
        let bytes = las(&all, format, chunk, survey, wkt);
        let file = dir.join(format!("{format}_{}.{kind}", chunk.unwrap_or(0)));
        fs::write(&file, &bytes).unwrap();
        let expected = [Kind::Las, Kind::Laz][usize::from(chunk.is_some())];
        assert_eq!(kind_of(&file).unwrap(), expected);
        let i = info(&file).unwrap();
        assert_eq!(i.unit_m.is_some(), !wkt.is_empty());
        let size = i.size().unwrap();
        assert!(
            (55.0..60.0).contains(&size[0]) && (11.0..12.0).contains(&size[2]),
            "{size:?}"
        );
        let scale = if wkt.is_empty() {
            1.0
        } else {
            0.304_800_609_601_219
        };
        let m = check(&file, &default(), &moved(scale), 1e-9);
        assert_eq!(m.totals().invalid, u64::from(POINTS.div_ceil(5000)));
        assert!(m.origin_shift[0] >= 100_000.0);

        let cut = dir.join(format!("cut_{format}_{}.{kind}", chunk.unwrap_or(0)));
        fs::write(&cut, &bytes[..bytes.len() * 2 / 3]).unwrap();
        assert!(run(&cut, &default()).is_err());
    }
}

#[test]
fn result_does_not_depend_on_threads_or_memory() {
    let dir = folder("threads");
    let file = dir.join("a.laz");
    fs::write(&file, las(&points(7), 7, Some(10_000), [0.0; 3], "")).unwrap();
    let mut tiles = Vec::new();
    for (threads, max_ram) in [(1, 256 << 20), (3, 1 << 30), (16, 6 << 30)] {
        let options = IngestOptions {
            threads,
            max_ram,
            restart: true,
            ..default()
        };
        tiles.push(run(&file, &options).unwrap().1.tiles);
    }
    assert!(!tiles[0].is_empty() && tiles[0] == tiles[1] && tiles[0] == tiles[2]);
}

#[test]
fn what_cannot_be_read_is_said_clearly() {
    let dir = folder("refused");
    let says = |name: &str, content: &[u8]| {
        let file = dir.join(name);
        let mut f = fs::File::create(&file).unwrap();
        f.write_all(content).unwrap();
        drop(f);
        let e = run(&file, &default()).unwrap_err().to_string();
        assert!(!file.with_extension("work").exists(), "{name}");
        e
    };
    assert!(says("a.rcs", b"x").contains("export the project as E57"));
    assert!(says("a.docx", b"PK\x03\x04").contains("LAS"));
    assert!(says("a.xyz", b"").contains("E57"));
    assert!(says("b.xyz", b"some words\nand more of them\n").contains("no points"));
    assert!(says("c.ply", b"ply\nformat ascii 1.0\nend_header\n").contains("no points"));
}

fn nothing_found(work: &Path, m: &Manifest) {
    let file = ElementsFile {
        schema_version: SCHEMA_VERSION.into(),
        source: ElementsSource {
            file: m.source.file.clone(),
            scan_count: m.scans.len(),
            points_read: 0,
        },
        units: "m".into(),
        origin_shift: m.origin_shift,
        levels: vec![],
        elements: vec![],
    };
    file.save(&work.join("elements.json")).unwrap();
}

/// One export with a file for each scan, and of different programs.
#[test]
fn several_files_become_one_project() {
    let dir = folder("several");
    let all = points(8);
    let third = all.len() / 3;
    let parts: Vec<&[Point]> = all.chunks(third).collect();
    let text = |points: &[Point], unit: f64| {
        let mut out = String::new();
        for p in points {
            let ([x, y, z], [r, g, b]) = (p.at.map(|v| v / unit), p.rgb);
            writeln!(out, "{x:.6} {y:.6} {z:.6} {r} {g} {b}").unwrap();
        }
        out.into_bytes()
    };
    // Scan 10 comes after scan 2. The two others do not say their units.
    let wkt = "PROJCS[\"x\",UNIT[\"metre\",1]]";
    let files = [
        ("scan 2.xyz", text(parts[0], 0.3048)),
        ("scan 10.txt", text(parts[1], 0.3048)),
        ("scan 11.las", las(parts[2], 7, None, [0.0; 3], wkt)),
    ];
    let files = files.map(|(name, bytes)| {
        let file = dir.join(name);
        fs::write(&file, bytes).unwrap();
        file
    });
    let feet = IngestOptions {
        unit: Some(Unit::Foot),
        ..default()
    };
    let work = dir.join("work");
    let load = |files: &[PathBuf], work: &Path, o: &IngestOptions| {
        ingest_all(files, work, o, &Progress::new())
    };
    let m = load(&files, &work, &feet).unwrap();
    verify(&work, &Progress::new()).unwrap();
    let names: Vec<_> = m.scans.iter().filter_map(|s| s.name.as_deref()).collect();
    assert_eq!(names, ["scan 2", "scan 10", "scan 11"]);
    let from: Vec<_> = m.sources().iter().map(|s| s.file.as_str()).collect();
    assert_eq!(from, ["scan 2.xyz", "scan 10.txt", "scan 11.las"]);
    assert_eq!(m.source.file, "scan 2.xyz and 2 more");
    let units: Vec<_> = m.files.iter().map(|f| f.unit_m[0]).collect();
    assert_eq!(units, [0.3048, 0.3048, 1.0]);

    let found = stored(&work, &m);
    assert_eq!(found.len(), all.len());
    // Every point, in place, and from the right file.
    let mut left: HashMap<([i64; 3], [u8; 3]), usize> = HashMap::new();
    let place = |at: V3| at.map(|v| (v * 1e3).round() as i64);
    for (k, part) in parts.iter().enumerate() {
        for p in part.iter() {
            left.insert((place(p.at), p.rgb), k);
        }
    }
    let far = found.iter().filter(|(at, p)| {
        let near = (0..27).any(|n| {
            let mut q = place(*at);
            let step = [n % 3, n / 3 % 3, n / 9];
            (0..3).for_each(|i| q[i] += step[i] - 1);
            left.get(&(q, p.rgb)) == Some(&usize::from(p.scan))
        });
        !near
    });
    assert_eq!(far.count(), 0);

    // In any order it is the same project, and there is nothing left to do.
    let turned = [files[2].clone(), files[0].clone(), files[1].clone()];
    assert_eq!(load(&turned, &work, &feet).unwrap(), m);
    let e = load(&files[..2], &work, &feet).unwrap_err();
    assert!(matches!(e, Error::WorkFolder(_)));
    assert!(matches!(
        load(&files, &work, &default()),
        Err(Error::WorkFolder(_))
    ));

    // Saved with all of them, and not with some.
    let out = dir.join("saved");
    nothing_found(&work, &m);
    let e = save_project(&work, &out, &files[..1], false, &Progress::new()).unwrap_err();
    assert!(e.to_string().contains("scan 10.txt, scan 11.las"), "{e}");
    save_project(&work, &out, &turned, false, &Progress::new()).unwrap();
    for f in &files {
        assert!(out.join("scan").join(f.file_name().unwrap()).exists());
    }

    // The same scan twice, and one of another place.
    let twin = dir.join("copy of 2.xyz");
    fs::copy(&files[0], &twin).unwrap();
    let nowhere = dir.join("nowhere");
    let e = load(&[files[0].clone(), twin], &nowhere, &feet).unwrap_err();
    assert!(e.to_string().contains("the same scan"), "{e}");
    let away = dir.join("away.las");
    fs::write(&away, las(parts[0], 7, None, [500_000.0, 4e6, 0.0], wkt)).unwrap();
    let e = load(&[files[0].clone(), away], &nowhere, &feet).unwrap_err();
    assert!(e.to_string().contains("km away"), "{e}");
    let broken = dir.join("broken.las");
    fs::write(&broken, b"LASF and nothing else").unwrap();
    let e = load(&[files[0].clone(), broken], &dir.join("no"), &feet).unwrap_err();
    assert!(e.to_string().contains("broken.las: "), "{e}");
}

/// Files with the same name, one of them compressed, stopped halfway.
#[test]
fn several_files_go_on_after_a_stop() {
    let dir = folder("resumed");
    let all = points(9);
    let halves: Vec<&[Point]> = all.chunks(all.len() / 2).collect();
    let mut files = vec![];
    for (k, half) in halves.iter().enumerate() {
        let sub = dir.join(format!("{k}"));
        fs::create_dir_all(&sub).unwrap();
        let file = sub.join("scan.laz");
        fs::write(&file, las(half, 7, Some(10_000), [0.0; 3], "")).unwrap();
        files.push(file);
    }
    let whole = dir.join("whole");
    let one = ingest_all(&files, &whole, &default(), &Progress::new()).unwrap();
    // One scan is done, the other one is not.
    let work = dir.join("work");
    ingest_all(&files, &work, &default(), &Progress::new()).unwrap();
    let mut m: serde_json::Value =
        serde_json::from_slice(&fs::read(work.join("manifest.json")).unwrap()).unwrap();
    m["complete"] = false.into();
    m["tiles"] = serde_json::json!([]);
    m["scans"][1]["result"] = serde_json::Value::Null;
    fs::write(work.join("manifest.json"), m.to_string()).unwrap();
    let again = ingest_all(&files, &work, &default(), &Progress::new()).unwrap();
    verify(&work, &Progress::new()).unwrap();
    assert_eq!(one.tiles, again.tiles);

    let out = dir.join("saved");
    nothing_found(&whole, &one);
    save_project(&whole, &out, &files, false, &Progress::new()).unwrap();
    // Both are there although they have the same name.
    let n = fs::read_dir(out.join("scan")).unwrap().count();
    assert_eq!(n, 2);
}

/// No scanner positions and other units: the same building has to come out.
#[test]
fn a_building_from_another_format_is_analyzed_and_saved() {
    let made = SynthOptions {
        building: BuildingKind::Services,
        points: 12_000_000,
        seed: 2,
        ..SynthOptions::default()
    };
    let (first, truth) = prepared("formats_whole", &made, 0);
    let m = WorkFolder::existing(&first)
        .unwrap()
        .load_complete()
        .unwrap();
    let points = stored(&first, &m);
    let mut ply = format!(
        "ply\nformat binary_little_endian 1.0\nelement vertex {}\n\
         property double x\nproperty double y\nproperty double z\n\
         property uchar red\nproperty uchar green\nproperty uchar blue\nend_header\n",
        points.len()
    )
    .into_bytes();
    for (at, p) in points {
        at.iter()
            .for_each(|v| ply.extend((v / 0.3048).to_le_bytes()));
        ply.extend(p.rgb);
    }
    let file = folder("other").join("building.ply");
    fs::write(&file, ply).unwrap();
    let feet = IngestOptions {
        unit: Some(Unit::Foot),
        ..default()
    };
    let (second, _) = run(&file, &feet).unwrap();

    let scores = [&first, &second].map(|work| {
        analyze(work, &default(), &Progress::new()).unwrap();
        let found = ElementsFile::load(&work.join("elements.json")).unwrap();
        score_types(&found.relative_to(truth.origin_shift), &truth)
    });
    use ItemType::{Conduit, Duct, Hanger, Pipe};
    for class in [Pipe, Duct, Conduit, Hanger] {
        let [a, b] = [&scores[0], &scores[1]].map(|s| s[&class]);
        let (a, b) = (
            [a.found_share(), a.right_share()],
            [b.found_share(), b.right_share()],
        );
        println!("{class:?} {a:.3?} {b:.3?}");
        assert!(b[0] > a[0] - 0.05 && b[1] > a[1] - 0.05, "{class:?}");
    }

    let out = file.with_file_name("saved");
    save_project(
        &second,
        &out,
        std::slice::from_ref(&file),
        false,
        &Progress::new(),
    )
    .unwrap();
    assert!(out.join("scan").join("building.ply").exists());
    assert!(out.join("model.sat").exists());
    let other = file.with_file_name("other.ply");
    fs::write(
        &other,
        "ply\nformat ascii 1.0\nelement vertex 1\nproperty float x\n",
    )
    .unwrap();
    let refused = save_project(
        &second,
        &out,
        std::slice::from_ref(&other),
        false,
        &Progress::new(),
    );
    assert!(refused.is_err());
}
