//! Generates E57 files of made-up buildings, for tests.
//!
//! The standard building has two stories. The west half is a mechanical area
//! with exposed pipes and ducts; the east half has a hung ceiling. The varied
//! buildings of [`crate::synth_varied`] test how floors are found, the rooms
//! of [`crate::synth_rooms`] how pipes are found, and those of
//! [`crate::synth_ducts`] how ducts are found.
//!
//! Sizes and positions are known exactly and are written to a `.truth.json`
//! file in the format of `elements.json`, so later stages can be scored
//! against them.
//!
//! Simplification: a scan sees every surface that faces it on its own level.
//! Objects do not hide each other, except in the rooms.

use crate::elements::{Element, ElementsFile, ElementsSource, Level, Shape, Size, SCHEMA_VERSION};
use crate::error::{Context, Error, Result};
use crate::geom::{across, add, cross, dot, length, mul, sub, unit, V3};
use crate::items::ItemType;
use crate::rays::{Misfit, Scene};
use crate::rng::Rng;
use crate::synth_ducts::duct_room;
use crate::synth_halls::hall;
use crate::synth_offices::offices;
use crate::synth_rooms::room;
use crate::synth_services::services;
use crate::synth_varied::varied;
use e57::{
    E57Writer, Quaternion, Record, RecordDataType, RecordName, RecordValue, Transform, Translation,
};
use rayon::prelude::*;
use std::path::{Path, PathBuf};

const LENGTH: f64 = 40.0;
const WIDTH: f64 = 24.0;
const STORY: f64 = 4.0;
const CLEAR_HEIGHT: f64 = 3.7;
const CEILING: f64 = 2.74;
/// Standard deviation of the noise of a scanner on a tripod.
pub const NOISE_M: f64 = 0.0015;
const CHUNK: u64 = 1 << 17;
/// Distance between a scanner and the walls around it.
const FROM_WALL_M: f64 = 1.5;
/// Height of a scanner above the floor.
pub(crate) const EYE_M: f64 = 1.6;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BuildingKind {
    /// Always the same two stories.
    #[default]
    Standard,
    /// A different building for every seed.
    Varied,
    /// A different mechanical room for every seed, with pipes of known size.
    /// A unified cloud then holds several scans joined together.
    Room,
    /// A different room for every seed, mostly with ducts, bare and insulated.
    Ducts,
    /// A different office floor for every seed, with walls, doors and windows.
    Offices,
    /// A different floor for every seed with a bare slab, under which ducts,
    /// pipes, conduit, cable tray and lights hang.
    Services,
    /// A different hall for every seed, with beams, sprinklers, a stair,
    /// railings, equipment and parking spaces.
    Halls,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum XyzStorage {
    /// Integers in steps of 0.1 mm.
    Scaled,
    F32,
    F64,
}

#[derive(Clone, Debug)]
pub struct SynthOptions {
    /// 1 gives a unified cloud without a pose; more give posed scans.
    pub scans: u16,
    /// Total over all scans.
    pub points: u64,
    pub xyz: XyzStorage,
    pub seed: u64,
    /// Share of points without a usable position, 0 to 100.
    pub invalid_percent: f64,
    pub color: bool,
    /// Moves the whole building, as in survey coordinates.
    pub world_offset: V3,
    pub building: BuildingKind,
    /// Standard deviation of the distance to the true surface.
    pub noise_m: f64,
    /// Services get real channels instead of bars, and the answer tells the
    /// profiles and parts of things.
    pub detailed: bool,
}

impl Default for SynthOptions {
    fn default() -> Self {
        Self {
            scans: 3,
            points: 1_000_000,
            xyz: XyzStorage::Scaled,
            seed: 1,
            invalid_percent: 0.0,
            color: true,
            world_offset: [0.0; 3],
            building: BuildingKind::Standard,
            noise_m: NOISE_M,
            detailed: false,
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum Surface {
    /// Corner and two perpendicular edges; seen from the side of `normal`.
    Rect {
        corner: V3,
        u: V3,
        v: V3,
        normal: V3,
    },
    Cylinder {
        start: V3,
        end: V3,
        radius: f64,
        side: V3,
        up: V3,
    },
}

#[derive(Clone, Copy, Debug)]
struct Patch {
    surface: Surface,
    /// The zone it can be seen from, or `None` for all of them.
    level: Option<usize>,

    rgb: [u8; 3],
    intensity: u16,
}

#[derive(Clone, Copy, Debug)]
struct Sample {
    xyz: V3,
    rgb: [u8; 3],
    intensity: u16,
}

impl Surface {
    fn cylinder(start: V3, end: V3, radius: f64) -> Self {
        let (side, up) = across(unit(sub(end, start)));
        Surface::Cylinder {
            start,
            end,
            radius,
            side,
            up,
        }
    }

    fn area(&self) -> f64 {
        match self {
            Surface::Rect { u, v, .. } => length(*u) * length(*v),
            Surface::Cylinder {
                start, end, radius, ..
            } => length(sub(*end, *start)) * radius * std::f64::consts::TAU,
        }
    }

    /// Random exact point on the surface and its outward normal.
    fn sample(&self, rng: &mut Rng) -> (V3, V3) {
        let (a, b) = (rng.unit(), rng.unit());
        match self {
            Surface::Rect {
                corner,
                u,
                v,
                normal,
            } => (add(*corner, add(mul(*u, a), mul(*v, b))), *normal),
            Surface::Cylinder {
                start,
                end,
                radius,
                side,
                up,
            } => {
                let (s, c) = (b * std::f64::consts::TAU).sin_cos();
                let normal = add(mul(*side, c), mul(*up, s));
                let on_axis = add(*start, mul(sub(*end, *start), a));
                (add(on_axis, mul(normal, *radius)), normal)
            }
        }
    }
}

/// A floor area where scanners stand.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Zone {
    /// Lowest and highest x, then y.
    pub x: [f64; 2],
    pub y: [f64; 2],
    pub z: f64,
}

impl Zone {
    /// Room for a scanner in exactly one place, above `p`.
    pub fn spot(p: V3) -> Self {
        let around = |v: f64| [v - FROM_WALL_M, v + FROM_WALL_M];
        Self {
            x: around(p[0]),
            y: around(p[1]),
            z: p[2],
        }
    }
}

pub(crate) struct Building {
    patches: Vec<Patch>,
    /// Solids that hide each other, instead of `patches`.
    pub scene: Option<Scene>,
    pub zones: Vec<Zone>,
    pub truth: ElementsFile,
}

impl Building {
    pub fn new(world_offset: V3) -> Self {
        Self {
            patches: Vec::new(),
            scene: None,
            zones: Vec::new(),
            truth: ElementsFile {
                schema_version: SCHEMA_VERSION.into(),
                source: ElementsSource {
                    file: String::new(),
                    scan_count: 0,
                    points_read: 0,
                },
                units: "m".into(),
                origin_shift: world_offset,
                levels: Vec::new(),
                elements: Vec::new(),
            },
        }
    }

    /// Adds a level to the ground truth. Levels go from low to high.
    pub fn level(&mut self, z_floor: f64, z_ceiling: Option<f64>) {
        let n = self.truth.levels.len() + 1;
        self.truth.levels.push(Level {
            id: format!("L{n}"),
            name: format!("Level {n}"),
            z_floor,
            z_ceiling,
            origin: "auto".into(),
        });
    }

    pub fn rect(
        &mut self,
        level: Option<usize>,
        corner: V3,
        u: V3,
        v: V3,
        normal: V3,
        rgb: [u8; 3],
    ) {
        self.patches.push(Patch {
            surface: Surface::Rect {
                corner,
                u,
                v,
                normal,
            },
            level,
            rgb,
            intensity: 30_000,
        });
    }

    fn pipe(&mut self, level: Option<usize>, start: V3, end: V3, od: f64, nominal: &'static str) {
        self.patches.push(Patch {
            surface: Surface::cylinder(start, end, od / 2.0),
            level,
            rgb: [190, 90, 50],
            intensity: 45_000,
        });
        let shape = Shape::Cylinder {
            start,
            end,
            radius: od / 2.0,
        };
        let size = Size {
            measured_od: Some(od),
            nominal: Some(nominal.into()),
            insulated: Some(false),
            ..Size::default()
        };
        // The riser belongs to the level it starts on.
        self.element(ItemType::Pipe, level.unwrap_or(0), shape, Some(size));
    }

    pub fn element(&mut self, class: ItemType, level: usize, shape: Shape, size: Option<Size>) {
        let name = class.id();
        let elements = &mut self.truth.elements;
        let number = elements.iter().filter(|e| e.class == class).count() + 1;
        elements.push(Element {
            detail: None,
            id: format!("{name}-{number:06}"),
            class,
            class_confidence: None,
            level: format!("L{}", level + 1),
            host: None,
            kind: None,
            connects: vec![],
            parts: vec![],
            shape,
            size,
            observed_faces: None,
            fit: None,
            method: "synthetic".into(),
            review: None,
            unseen: vec![],
        });
    }

    /// Horizontal rectangular duct along x or y.
    fn duct(&mut self, level: usize, start: V3, end: V3, width: f64, height: f64) {
        const UP: V3 = [0.0, 0.0, 1.0];
        const RGB: [u8; 3] = [170, 175, 180];
        let run = sub(end, start);
        let side = cross(UP, mul(run, 1.0 / length(run)));
        let (w, h) = (mul(side, width), mul(UP, height));
        let low = sub(sub(start, mul(w, 0.5)), mul(h, 0.5));
        let l = Some(level);
        self.rect(l, low, run, w, mul(UP, -1.0), RGB);
        self.rect(l, add(low, h), run, w, UP, RGB);
        self.rect(l, low, run, h, mul(side, -1.0), RGB);
        self.rect(l, add(low, w), run, h, side, RGB);
        let shape = Shape::Box {
            start,
            end,
            width,
            height,
            up: UP,
        };
        self.element(ItemType::Duct, level, shape, None);
    }
}

fn building(world_offset: V3) -> Building {
    let mut b = Building::new(world_offset);
    let (gray, white) = ([150, 150, 145], [225, 225, 220]);
    let half = LENGTH / 2.0;
    for level in 0..2 {
        let z = level as f64 * STORY;
        let l = Some(level);
        let (x, y, up) = ([LENGTH, 0.0, 0.0], [0.0, WIDTH, 0.0], [0.0, 0.0, 1.0]);
        let tall = [0.0, 0.0, CLEAR_HEIGHT];
        b.rect(l, [0.0, 0.0, z], x, y, up, gray);
        // Slab underside, visible only in the mechanical half.
        let half_x = [half, 0.0, 0.0];
        let down = [0.0, 0.0, -1.0];
        b.rect(l, [0.0, 0.0, z + CLEAR_HEIGHT], half_x, y, down, gray);
        b.rect(l, [half, 0.0, z + CEILING], half_x, y, down, white);
        // Outer walls, seen from inside.
        b.rect(l, [0.0, 0.0, z], x, tall, [0.0, 1.0, 0.0], white);
        b.rect(l, [0.0, WIDTH, z], x, tall, [0.0, -1.0, 0.0], white);
        b.rect(l, [0.0, 0.0, z], y, tall, [1.0, 0.0, 0.0], white);
        b.rect(l, [LENGTH, 0.0, z], y, tall, [-1.0, 0.0, 0.0], white);
        // Partition between the halves, 120 mm thick.
        b.rect(l, [half - 0.12, 0.0, z], y, tall, [-1.0, 0.0, 0.0], white);
        b.rect(l, [half, 0.0, z], y, tall, [1.0, 0.0, 0.0], white);

        let end = half - 0.12;
        let along = |y: f64, h: f64| ([0.0, y, z + h], [end, y, z + h]);
        for (y, od, nominal) in [
            (4.0, 0.0603, "NPS 2"),
            (5.0, 0.1143, "NPS 4"),
            (6.0, 0.1683, "NPS 6"),
        ] {
            let (s, e) = along(y, 3.1);
            b.pipe(l, s, e, od, nominal);
        }
        b.pipe(
            l,
            [2.0, 0.0, z + 2.8],
            [2.0, WIDTH, z + 2.8],
            0.0889,
            "NPS 3",
        );
        let (s, e) = along(12.0, 3.3);
        b.duct(level, s, e, 0.61, 0.305);
        b.duct(
            level,
            [10.0, 13.0, z + 3.2],
            [10.0, WIDTH, z + 3.2],
            1.0,
            0.5,
        );
        b.level(z, Some(z + CEILING));
        b.zones.push(Zone {
            x: [0.0, LENGTH],
            y: [0.0, WIDTH],
            z,
        });
    }

    let top = STORY + CLEAR_HEIGHT;
    b.pipe(None, [1.0, 1.0, 0.0], [1.0, 1.0, top], 0.1143, "NPS 4");
    b
}

/// Where a scan stood and which way it faced.
#[derive(Clone, Copy, Debug)]
struct Station {
    position: V3,
    /// Unit quaternion w, x, y, z turning scanner axes into building axes.
    rotation: [f64; 4],
    level: usize,
}

impl Station {
    fn new(seed: u64, index: u16, zones: &[Zone]) -> Self {
        let mut rng = Rng::stream(seed, u64::from(index), u64::MAX);
        let level = usize::from(index) % zones.len();
        let zone = zones[level];
        let mut within = |[lo, hi]: [f64; 2]| {
            lo + FROM_WALL_M + rng.unit() * (hi - lo - 2.0 * FROM_WALL_M).max(0.0)
        };
        let position = [within(zone.x), within(zone.y), zone.z + EYE_M];

        // Any heading, and up to about 2 degrees off level. Quaternions use half
        // angles, and this range keeps the scalar part non-negative.
        let half_yaw = (rng.unit() - 0.5) * std::f64::consts::PI;
        let half_tilt = (rng.unit() - 0.5) * 0.035;
        let (sy, cy) = half_yaw.sin_cos();
        let (st, ct) = half_tilt.sin_cos();
        // Tilt about x, then heading about z.
        let rotation = [cy * ct, cy * st, sy * st, sy * ct];
        Self {
            position,
            rotation,
            level,
        }
    }

    fn to_scanner(self, p: V3) -> V3 {
        let [w, x, y, z] = self.rotation;
        // The inverse of a unit quaternion is its conjugate.
        rotate([w, -x, -y, -z], sub(p, self.position))
    }
}

fn rotate([w, x, y, z]: [f64; 4], p: V3) -> V3 {
    let q = [x, y, z];
    let t = mul(cross(q, p), 2.0);
    add(add(p, mul(t, w)), cross(q, t))
}

/// Surfaces a scan can see, with running totals for area-weighted picking.
struct View<'a> {
    patches: Vec<&'a Patch>,
    cumulative: Vec<f64>,
    station: Option<Station>,
    noise_m: f64,
    /// For ray casting: the solids, and the scanners with their small errors.
    rays: Option<(&'a Scene, Vec<(V3, Misfit)>)>,
}

impl<'a> View<'a> {
    fn new(b: &'a Building, station: Option<Station>, o: &SynthOptions) -> Self {
        let rays = b.scene.as_ref().map(|scene| {
            let all = (0..b.zones.len() as u16).map(|i| Station::new(o.seed, i, &b.zones));
            let stations: Vec<Station> = station.map_or_else(|| all.collect(), |s| vec![s]);
            let scanners = stations.iter().map(|s| {
                let mut rng = Rng::stream(o.seed, 79, s.level as u64);
                (s.position, Misfit::new(o.noise_m, &mut rng))
            });
            (scene, scanners.collect())
        });
        let visible = |p: &&Patch| {
            let Some(s) = station else { return true };
            if p.level.is_some_and(|l| l != s.level) {
                return false;
            }
            match p.surface {
                Surface::Rect { corner, normal, .. } => dot(normal, sub(s.position, corner)) > 0.0,
                Surface::Cylinder { .. } => true,
            }
        };
        let patches: Vec<&Patch> = b.patches.iter().filter(visible).collect();
        let mut sum = 0.0;
        let cumulative = patches
            .iter()
            .map(|p| {
                sum += p.surface.area();
                sum
            })
            .collect();
        Self {
            patches,
            cumulative,
            station,
            noise_m: o.noise_m,
            rays,
        }
    }

    fn sample(&self, rng: &mut Rng) -> Sample {
        let total = self.cumulative.last().copied().unwrap_or(0.0);
        loop {
            if let Some((scene, scanners)) = &self.rays {
                let (scanner, misfit) = scanners[rng.below(scanners.len() as u64) as usize];
                let Some((p, hit)) = scene.shoot(scanner, self.noise_m, rng) else {
                    continue;
                };
                let item = scene.items[hit.item];
                return colored(misfit.apply(scanner, p), item.rgb, item.intensity, rng);
            }
            let pick = rng.unit() * total;
            let i = self.cumulative.partition_point(|&c| c <= pick);
            let patch = self.patches[i.min(self.patches.len() - 1)];
            let (p, normal) = patch.surface.sample(rng);
            // The far side of a pipe is out of sight.
            if let Some(s) = self.station {
                if dot(normal, sub(s.position, p)) <= 0.0 {
                    continue;
                }
            }
            // The order of random numbers must stay, or generated files change.
            let shade = rng.next_u64();
            let xyz = add(p, mul(normal, rng.normal() * self.noise_m));
            return shaded(xyz, patch.rgb, patch.intensity, shade, rng);
        }
    }
}

fn colored(xyz: V3, rgb: [u8; 3], intensity: u16, rng: &mut Rng) -> Sample {
    let shade = rng.next_u64();
    shaded(xyz, rgb, intensity, shade, rng)
}

fn shaded(xyz: V3, rgb: [u8; 3], intensity: u16, shade: u64, rng: &mut Rng) -> Sample {
    let shade = (shade % 17) as i16 - 8;
    Sample {
        xyz,
        rgb: rgb.map(|c| (i16::from(c) + shade).clamp(0, 255) as u8),
        intensity: intensity + (rng.next_u64() % 4000) as u16,
    }
}

/// Path of the ground-truth file that goes with a generated scan.
pub fn truth_path(e57: &Path) -> PathBuf {
    e57.with_extension("truth.json")
}

/// Writes the scan file and its ground truth. `on_points` is told how many
/// points were just written.
pub fn synth(path: &Path, o: &SynthOptions, on_points: impl Fn(u64)) -> Result<()> {
    if o.scans == 0 || o.points == 0 {
        return Err(Error::Input("need at least one scan and one point".into()));
    }
    if !(0.0..=100.0).contains(&o.invalid_percent) {
        return Err(Error::Input("--invalid-pct must be 0 to 100".into()));
    }
    let what = || "cannot write synthetic E57 file".to_string();
    let mut b = match o.building {
        BuildingKind::Standard => building(o.world_offset),
        BuildingKind::Varied => varied(o.seed, o.world_offset),
        BuildingKind::Room => room(o.seed, o.world_offset, o.detailed),
        BuildingKind::Ducts => duct_room(o.seed, o.world_offset),
        BuildingKind::Offices => offices(o.seed, o.world_offset, o.detailed),
        BuildingKind::Services => services(o.seed, o.world_offset, o.detailed),
        BuildingKind::Halls => hall(o.seed, o.world_offset, o.detailed),
    };

    b.truth.source = ElementsSource {
        file: path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned(),
        scan_count: usize::from(o.scans),
        points_read: o.points,
    };

    let mut file = E57Writer::from_file(path, "s2p-synth").context(what)?;
    for scan in 0..o.scans {
        let n = u64::from(o.scans);
        let points = o.points / n + u64::from(u64::from(scan) < o.points % n);
        let station = (o.scans > 1).then(|| Station::new(o.seed, scan, &b.zones));
        let view = View::new(&b, station, o);

        let offset = if station.is_some() {
            [0.0; 3]
        } else {
            o.world_offset
        };

        let mut w = file
            .add_pointcloud(&format!("s2p-synth-{scan}"), prototype(o, offset))
            .context(what)?;
        w.set_name(Some(format!("Synthetic {:03}", scan + 1)));
        w.set_sensor_vendor(Some("PrimeScan".into()));
        w.set_sensor_model(Some("synthetic".into()));
        w.set_transform(station.map(|s| pose(s, o.world_offset)));

        let mut done = 0;
        while done < points {
            // A few chunks at a time keeps memory flat at any file size.
            let batch = (points - done).min(CHUNK * 16);
            let chunks: Vec<Vec<Option<Sample>>> = (0..batch.div_ceil(CHUNK))
                .into_par_iter()
                .map(|c| {
                    let first = done + c * CHUNK;
                    let count = CHUNK.min(done + batch - first);
                    let mut rng = Rng::stream(o.seed, u64::from(scan), first);
                    (0..count)
                        .map(|_| {
                            let bad = rng.unit() * 100.0 < o.invalid_percent;
                            let mut s = view.sample(&mut rng);
                            s.xyz = match station {
                                Some(st) => st.to_scanner(s.xyz),
                                None => add(s.xyz, offset),
                            };
                            (!bad).then_some(s)
                        })
                        .collect()
                })
                .collect();
            for (i, sample) in chunks.iter().flatten().enumerate() {
                w.add_point(values(o, offset, *sample, i % 2 == 0))
                    .context(what)?;
            }
            done += batch;
            on_points(batch);
        }
        w.finalize().context(what)?;
    }
    file.finalize().context(what)?;

    b.truth.save(&truth_path(path))
}

fn pose(s: Station, world_offset: V3) -> Transform {
    let [w, x, y, z] = s.rotation;
    let t = add(s.position, world_offset);
    Transform {
        rotation: Quaternion { w, x, y, z },
        translation: Translation {
            x: t[0],
            y: t[1],
            z: t[2],
        },
    }
}

const SCALE: f64 = 0.0001;
/// Enough for the building from any station: +-100 m.
const SCALED_LIMIT: i64 = 1_000_000;

fn prototype(o: &SynthOptions, offset: V3) -> Vec<Record> {
    let xyz = |name: RecordName, axis: usize| Record {
        name,
        data_type: match o.xyz {
            XyzStorage::F32 => RecordDataType::F32,
            XyzStorage::F64 => RecordDataType::F64,
            XyzStorage::Scaled => RecordDataType::ScaledInteger {
                min: -SCALED_LIMIT,
                max: SCALED_LIMIT,
                scale: SCALE,
                offset: offset[axis],
            },
        },
    };
    let mut p = vec![
        xyz(RecordName::CartesianX, 0),
        xyz(RecordName::CartesianY, 1),
        xyz(RecordName::CartesianZ, 2),
    ];
    if o.invalid_percent > 0.0 {
        p.push(Record::CARTESIAN_INVALID_STATE);
    }
    if o.color {
        p.extend([
            Record::COLOR_RED_U8,
            Record::COLOR_GREEN_U8,
            Record::COLOR_BLUE_U8,
        ]);
    }
    p.push(Record::INTENSITY_U16);
    p
}

fn values(
    o: &SynthOptions,
    offset: V3,
    sample: Option<Sample>,
    direction_only: bool,
) -> Vec<RecordValue> {
    let valid = sample.is_some();
    let s = sample.unwrap_or(Sample {
        xyz: add(offset, [0.0, 0.0, 1.0]),
        rgb: [0; 3],
        intensity: 0,
    });
    let mut v = Vec::with_capacity(8);
    for axis in 0..3 {
        v.push(match o.xyz {
            XyzStorage::F32 => RecordValue::Single(s.xyz[axis] as f32),
            XyzStorage::F64 => RecordValue::Double(s.xyz[axis]),
            XyzStorage::Scaled => {
                let steps = ((s.xyz[axis] - offset[axis]) / SCALE).round() as i64;
                RecordValue::ScaledInteger(steps.clamp(-SCALED_LIMIT, SCALED_LIMIT))
            }
        });
    }
    if o.invalid_percent > 0.0 {
        let state = match (valid, direction_only) {
            (true, _) => 0,
            (false, true) => 1,
            (false, false) => 2,
        };
        v.push(RecordValue::Integer(state));
    }
    if o.color {
        v.extend(s.rgb.map(|c| RecordValue::Integer(i64::from(c))));
    }
    v.push(RecordValue::Integer(i64::from(s.intensity)));
    v
}
