//! Scripted camera move that measures the viewer in its real window.

use crate::camera::Camera;
use crate::engine::Status;
use crate::layers::Layers;
use crate::scene::Scene;
use crate::vram::GB;
use glam::{DVec2, DVec3};
use s2p_core::items::ItemType;
use s2p_core::tile::RECORD_BYTES;
use std::fmt::Write;
use std::time::{Duration, Instant};

const ORBIT_FOR: Duration = Duration::from_secs(6);
/// Gives up waiting for full detail after this.
const PATIENCE: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, Debug, PartialEq)]
enum Step {
    FirstPicture,
    FullPicture,
    Orbit { inside: bool },
    Settle { inside: bool },
    BackOut,
    HidePoints,
    FillUp,
    Finished,
}

pub struct Bench {
    /// When the program started.
    started: Instant,
    step: Step,
    since: Instant,
    last: Option<Instant>,
    frames: Vec<f64>,
    gpu: Vec<f64>,
    drawn: u64,
    report: String,
}

impl Bench {
    pub fn new(started: Instant, card: &str) -> Self {
        Self {
            started,
            step: Step::FirstPicture,
            since: started,
            last: None,
            frames: Vec::new(),
            gpu: Vec::new(),
            drawn: 0,
            report: format!("{:<34}{card}\n", "Graphics card"),
        }
    }

    pub fn is_finished(&self) -> bool {
        self.step == Step::Finished
    }

    pub fn is_moving(&self) -> bool {
        matches!(self.step, Step::Orbit { .. })
    }

    pub fn report(&self) -> &str {
        &self.report
    }

    fn go(&mut self, step: Step) {
        self.step = step;
        self.since = Instant::now();
        self.last = None;
        self.frames.clear();
        self.gpu.clear();
        self.drawn = 0;
    }

    fn line(&mut self, name: &str, value: String) {
        // Writing to a string cannot fail.
        let _ = writeln!(self.report, "{name:<34}{value}");
    }

    /// Moves the view for the next frame.
    pub fn steer(&mut self, camera: &mut Camera) {
        if let Step::Orbit { inside } = self.step {
            let now = Instant::now();
            if let Some(last) = self.last {
                let dt = now - last;
                self.frames.push(dt.as_secs_f64() * 1e3);
                // One turn in about 10 seconds. The eye stays put inside.
                let drag = DVec2::new(dt.as_secs_f64() * 100.0, 0.0);
                let eye = camera.eye(0.0);
                camera.orbit(drag, if inside { eye } else { camera.target });
            }
            self.last = Some(now);
        }
    }

    /// Takes the result of a frame and decides what comes next.
    pub fn after(
        &mut self,
        status: &Status,
        scene: &Scene,
        size: [u32; 2],
        camera: &mut Camera,
        layers: &mut Layers,
        allowed_gb: f64,
    ) {
        let bounds = scene.bounds();

        let elapsed = self.since.elapsed();
        let seconds = |d: Duration| format!("{:.2} s", d.as_secs_f64());
        let full = !status.loading || elapsed > PATIENCE;
        match self.step {
            Step::FirstPicture if status.points_drawn > 0 => {
                self.line("First picture after start", seconds(self.started.elapsed()));
                self.go(Step::FullPicture);
            }
            Step::FullPicture if full => {
                let drawn = millions(status.points_drawn);
                self.line("Picture size", format!("{} x {}", size[0], size[1]));
                self.line("Full detail after start", seconds(self.started.elapsed()));

                self.line("  points drawn", drawn);
                self.go(Step::Orbit { inside: false });
            }
            Step::Orbit { inside } => {
                self.gpu.extend(status.gpu_ms);
                self.drawn = self.drawn.max(status.points_drawn);
                if elapsed > ORBIT_FOR {
                    let place = if inside { "inside" } else { "around" };
                    let (average, slowest) = summary(&mut self.frames);
                    let (gpu, _) = summary(&mut self.gpu);
                    self.line(
                        &format!("Turning {place} the building"),
                        format!("{:.0} frames per second", 1e3 / average),
                    );
                    self.line("  slowest 1 in 100", format!("{slowest:.0} ms"));
                    self.line("  graphics card per frame", format!("{gpu:.1} ms"));
                    let drawn = millions(self.drawn);
                    self.line("  points drawn, at most", drawn);
                    self.go(Step::Settle { inside });
                }
            }
            Step::Settle { inside } if full => {
                self.line("  full detail after stopping", seconds(elapsed));
                if inside {
                    *camera = Camera::default();
                    if let Some((lo, hi)) = bounds {
                        camera.fit(lo, hi, DVec2::new(size[0].into(), size[1].into()));
                    }
                    self.go(Step::BackOut);
                } else {
                    if let Some((lo, hi)) = bounds {
                        // Eye height in the middle of the ground floor.
                        let middle = (lo + hi) / 2.0;
                        camera.target = DVec3::new(middle.x, middle.y, lo.z + 1.6);
                        camera.distance = 2.0;
                        camera.pitch = 0.0;
                    }
                    self.go(Step::Orbit { inside: true });
                }
            }
            Step::BackOut if full => {
                layers.items[ItemType::Unclassified.code()].points = false;
                self.go(Step::HidePoints);
            }
            Step::HidePoints if full => {
                self.line("Hiding a layer, to full detail", seconds(elapsed));
                self.line("  points drawn", millions(status.points_drawn));
                layers.items[ItemType::Unclassified.code()].points = true;
                self.go(Step::FillUp);
            }
            Step::FillUp
                if (!status.loading && !status.loading_ahead) || elapsed > 3 * PATIENCE =>
            {
                self.line("Loaded ahead after start", seconds(self.started.elapsed()));

                let loaded = status.points_loaded;
                let gb = (loaded * RECORD_BYTES as u64) as f64 / GB as f64;
                self.line("  points on the card", millions(loaded));
                self.line("  memory used", format!("{gb:.1} of {allowed_gb:.1} GB"));
                self.go(Step::Finished);
            }
            _ => {}
        }
    }
}

fn millions(n: u64) -> String {
    format!("{:.1} M", n as f64 / 1e6)
}

/// Average and 99th percentile.
fn summary(values: &mut [f64]) -> (f64, f64) {
    if values.is_empty() {
        return (f64::NAN, f64::NAN);
    }
    values.sort_by(f64::total_cmp);
    let average = values.iter().sum::<f64>() / values.len() as f64;
    (average, values[(values.len() - 1) * 99 / 100])
}
