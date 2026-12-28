//! Draws a generated building off screen.
#![allow(dead_code)]

use glam::DVec2;
use s2p_core::elements::ElementsFile;
use s2p_core::ingest::{ingest, IngestOptions};
use s2p_core::label::{label, DEFAULT_TOLERANCE_M};
use s2p_core::progress::Progress;
use s2p_core::synth::{synth, truth_path, SynthOptions};
use s2p_view::camera::Camera;
use s2p_view::engine::{Engine, Limits, Status, View};
use s2p_view::gpu::headless;
use s2p_view::layers::{Layers, Style};
use s2p_view::scene::Scene;
use s2p_view::watch::read;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub const SIZE: [u32; 2] = [1200, 800];
pub const BACKGROUND: [u8; 3] = [255, 0, 255];

pub fn folder(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    if dir.exists() {
        fs::remove_dir_all(&dir).unwrap();
    }
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// A labeled work folder.
pub fn building(name: &str, o: &SynthOptions) -> PathBuf {
    let dir = folder(name);
    let file = dir.join("in.e57");
    synth(&file, o, |_| ()).unwrap();
    let work = dir.join("work");
    let options = IngestOptions::default();
    ingest(&file, &work, &options, &Progress::new()).unwrap();
    let elements = ElementsFile::load(&truth_path(&file)).unwrap();
    label(
        &work,
        elements,
        DEFAULT_TOLERANCE_M,
        &options,
        &Progress::new(),
    )
    .unwrap();
    work
}

pub fn engine(limits: Limits) -> Engine {
    let (device, queue, _) = headless().expect("these tests need a graphics card");
    Engine::new(device, queue, limits, Arc::new(|| ()))
}

pub fn view_of(scene: &Scene) -> View {
    let mut layers = Layers::default();
    layers.follow(scene);
    let mut camera = Camera::default();
    let (lo, hi) = scene.bounds().unwrap();
    camera.fit(lo, hi, DVec2::new(SIZE[0].into(), SIZE[1].into()));
    View {
        camera,
        layers,
        style: Style {
            shading: false,
            ..Default::default()
        },
        size: SIZE,
        moving: false,
        selected: None,
        background: BACKGROUND,
    }
}

pub fn open(name: &str, o: &SynthOptions) -> (Engine, View) {
    let scene = read(&building(name, o)).unwrap();
    let mut e = engine(Limits::default());
    let view = view_of(&scene);
    e.set_scene(scene);
    (e, view)
}

/// Draws until all detail has arrived.
pub fn settle(e: &mut Engine, view: &View) -> Status {
    let start = Instant::now();
    loop {
        let s = e.frame(view);
        if !s.loading {
            return s;
        }
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "never finished loading: {s:?}"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
}

pub struct Picture {
    pub size: [u32; 2],
    pub px: Vec<[u8; 4]>,
}

impl Picture {
    pub fn count(&self, test: impl Fn([u8; 3]) -> bool) -> usize {
        self.px.iter().filter(|p| test([p[0], p[1], p[2]])).count()
    }

    /// Pixels that show anything at all.
    pub fn filled(&self) -> usize {
        self.count(|p| p != BACKGROUND)
    }

    /// Share of pixels that differ clearly from another picture.
    pub fn difference(&self, other: &Picture) -> f64 {
        assert_eq!(self.size, other.size);
        let clear = |(a, b): &(&[u8; 4], &[u8; 4])| (0..3).any(|i| a[i].abs_diff(b[i]) > 24);
        let n = self.px.iter().zip(&other.px).filter(clear).count();
        n as f64 / self.px.len() as f64
    }

    pub fn save(&self, name: &str) {
        let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}.png"));
        let file = fs::File::create(path).unwrap();
        let mut e = png::Encoder::new(file, self.size[0], self.size[1]);
        e.set_color(png::ColorType::Rgba);
        let mut w = e.write_header().unwrap();
        w.write_image_data(self.px.as_flattened()).unwrap();
    }
}

pub fn picture(e: &mut Engine, view: &View) -> Picture {
    settle(e, view);
    let (size, bytes) = e.gpu.read_picture().unwrap();
    let px = bytes.as_chunks::<4>().0.to_vec();
    Picture { size, px }
}
