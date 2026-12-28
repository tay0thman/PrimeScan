//! Decides what to load and draw. Shared by the window, the benchmark and the
//! image tests.

use crate::camera::{Camera, NEAR_M};
use crate::gpu::{CellUniform, Draw, Globals, Gpu, Layer, MeshInstance, MeshVertex};
use crate::gpu::{ScanUniform, SolidInstance, MAX_HIDDEN_LEVELS};
use crate::layers::{scan_color, Layers, Style};
use crate::limit::LimitBox;
use crate::loader::{CellId, Job, Loader};
use crate::lod::{chunk_start, chunks_for, share_out, Candidate};
use crate::model::{bodies, is_shown, Body};
use crate::scene::{Scene, SceneTile};
use eframe::wgpu;
use glam::{DVec2, DVec3, DVec4};
use s2p_core::items::ItemType;
use s2p_core::tile::{PointRecord, RECORD_BYTES, TILE_SIZE_M, UNITS_PER_M};
use std::collections::HashMap;
use std::ops::Range;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

/// Size of a point compared to the distance between points, as in the shader.
const COVER: f64 = 2.0;
/// Wider gaps between points are not filled.
const MAX_SPACING_M: f64 = 0.06;

/// More points than this per pixel add nothing.
const POINTS_PER_PIXEL: f64 = 6.0;
const SELECTED: [u8; 3] = [255, 235, 60];

#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// Points kept in graphics memory, 12 bytes each.
    pub loaded_points: u64,
    /// Goes on loading until the memory is used or everything is loaded, so
    /// that any view is complete at once.
    pub load_ahead: bool,

    /// Points drawn when nothing moves.
    pub still_points: u64,
    /// Time the graphics card may take per frame while moving.
    pub moving_ms: f64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            loaded_points: 250_000_000,
            load_ahead: false,
            still_points: 25_000_000,
            moving_ms: 11.0,
        }
    }
}

impl Limits {
    /// Uses this much graphics memory for points.
    pub fn for_memory(bytes: u64) -> Self {
        // The window, textures and gaps between buffers need some as well.
        let loaded_points = (bytes / 100 * 97).saturating_sub(300 << 20) / RECORD_BYTES as u64;
        Self {
            loaded_points,
            load_ahead: true,
            // Large cards are also fast.
            still_points: (loaded_points / 20)
                .clamp(25_000_000, 50_000_000)
                .min(loaded_points / 3),
            ..Self::default()
        }
    }

    /// Above this, points that are not needed are dropped.
    fn most(&self) -> u64 {
        // Space for what can arrive before the next check.
        self.loaded_points - (self.loaded_points / 10).min(8_000_000)
    }

    /// Loading ahead stops here, so that new views need not drop anything.
    fn ahead(&self) -> u64 {
        self.most() - (self.most() / 6).min(self.still_points)
    }
}

/// Everything that decides how the picture looks.
#[derive(Clone, Debug, PartialEq)]
pub struct View {
    pub camera: Camera,
    pub layers: Layers,
    pub style: Style,
    /// In pixels.
    pub size: [u32; 2],
    /// Draws fewer points to stay smooth.
    pub moving: bool,
    pub selected: Option<usize>,
    pub background: [u8; 3],
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Status {
    pub points_drawn: u64,
    pub points_loaded: u64,
    /// More detail for this view is on its way.
    pub loading: bool,
    /// The view is complete, and the rest of the scan is being loaded.
    pub loading_ahead: bool,

    /// The last measured drawing time.
    pub gpu_ms: Option<f64>,
    /// True if this call drew a new picture.
    pub drew: bool,
}

#[derive(Default)]
struct Cell {
    chunks: Vec<Option<wgpu::Buffer>>,
    /// Version of the file that all chunks come from.
    written: Option<SystemTime>,

    /// Estimated from the first chunk.
    surface_m2: f64,

    /// Chunks the current view needs, and when that was last decided.
    wanted: usize,
    used: u64,
}

/// Points to draw from one cell.
#[derive(Clone, Copy, Debug)]
struct Want {
    id: CellId,
    tile: usize,
    points: u64,
    weight: f64,
    /// Nearest distance to the eye, or 1 in a parallel view.
    near: f64,
}

pub struct Engine {
    pub gpu: Gpu,
    limits: Limits,
    scene: Scene,
    bodies: Vec<Body>,
    /// First and last corner of the meshes among them, on the graphics card.
    /// Whether the bodies are the detailed ones.
    detailed: bool,
    mesh_ranges: Vec<Range<u32>>,
    loader: Option<Loader>,
    wake: Arc<dyn Fn() + Send + Sync>,
    cells: HashMap<CellId, Cell>,
    loaded_points: u64,
    /// Cells that could not be read; tried again after a while.
    failed: HashMap<CellId, Instant>,
    moving_points: f64,
    /// Everything there is to load ahead is already queued.
    all_queued: bool,
    last: Option<View>,

    content_changed: bool,
    drawn_at: Option<Instant>,
    drawn_moving: bool,
    round: u64,
    status: Status,
}

impl Engine {
    /// Uploads per call. Bounds how long one frame can stall.
    const UPLOADS: usize = 48;
    /// Wait between refinements of a still picture.
    const REFINE_EVERY: Duration = Duration::from_millis(60);
    /// Uploads per call for later use, while the view moves.
    const UPLOADS_AHEAD: usize = 8;
    /// Jobs to queue at once for loading ahead, and when to queue more.
    const AHEAD: (usize, usize) = (1024, 64);

    const RETRY_AFTER: Duration = Duration::from_secs(1);

    /// `wake` is called from other threads when there is something to draw.
    pub fn new(
        device: wgpu::Device,
        queue: wgpu::Queue,
        limits: Limits,
        wake: Arc<dyn Fn() + Send + Sync>,
    ) -> Self {
        Self {
            gpu: Gpu::new(device, queue),
            limits,
            scene: Scene::default(),
            bodies: Vec::new(),
            detailed: false,
            mesh_ranges: Vec::new(),
            loader: None,
            wake,
            cells: HashMap::new(),
            loaded_points: 0,
            failed: HashMap::new(),
            moving_points: 5e6,
            all_queued: false,
            last: None,

            content_changed: true,
            drawn_at: None,
            drawn_moving: false,
            round: 0,
            status: Status::default(),
        }
    }

    pub fn scene(&self) -> &Scene {
        &self.scene
    }

    /// The fitted elements of the scene, ready for drawing.
    pub fn bodies(&self) -> &[Body] {
        &self.bodies
    }

    pub fn limits(&self) -> &Limits {
        &self.limits
    }

    /// Changes the limits, for example when another program needs memory.
    pub fn set_limits(&mut self, limits: Limits) {
        self.limits = limits;
        self.make_room();
        self.content_changed = true;
    }

    /// Shows a new state of a folder. Points of unchanged tiles are kept.
    pub fn set_scene(&mut self, scene: Scene) {
        if scene.folder != self.scene.folder || self.loader.is_none() {
            self.loader = Some(Loader::new(scene.folder.join("tiles"), self.wake.clone()));
            self.cells.clear();
        }
        let before: HashMap<_, &SceneTile> = self.scene.tiles.iter().map(|t| (t.key, t)).collect();
        let kept: HashMap<_, ()> = scene
            .tiles
            .iter()
            .filter(|t| before.get(&t.key) == Some(t))
            .map(|t| (t.key, ()))
            .collect();
        self.cells.retain(|id, _| kept.contains_key(&id.tile));
        self.loaded_points = self.cells.values().map(points_in).sum();
        self.failed.clear();
        if let Some(loader) = &self.loader {
            loader.request_ahead(Vec::new());
        }
        let same = match (&self.scene.elements, &scene.elements) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (a, b) => a.is_none() && b.is_none(),
        };
        if !same {
            self.scene.elements.clone_from(&scene.elements);
            self.build_bodies();
        }
        self.scene = scene;
        self.last = None;
        self.content_changed = true;
    }

    fn build_bodies(&mut self) {
        let elements = self.scene.elements.as_ref();
        self.bodies = elements.map_or(vec![], |f| bodies(&f.elements, self.detailed));
        self.upload_meshes();
    }

    fn upload_meshes(&mut self) {
        let mut corners: Vec<MeshVertex> = Vec::new();
        self.mesh_ranges.clear();
        for b in &self.bodies {
            let first = corners.len() as u32;
            if let Body::Mesh(m) = b {
                for t in &m.corners {
                    let normal = (t[1] - t[0]).cross(t[2] - t[0]).normalize_or_zero();
                    corners.extend(t.map(|p| [p.x, p.y, p.z, normal.x, normal.y, normal.z]));
                }
            }
            self.mesh_ranges.push(first..corners.len() as u32);
        }
        self.gpu.set_meshes(&corners);
    }

    /// Distance from the target that contains everything.
    pub fn reach(&self, camera: &Camera) -> f64 {
        reach(&self.scene, camera)
    }

    /// Takes in new points and draws if the picture would change. Call again
    /// soon while the result says `loading`.
    pub fn frame(&mut self, view: &View) -> Status {
        self.gpu.poll();
        if let Some(ms) = self.gpu.take_frame_ms() {
            self.status.gpu_ms = Some(ms);
            if self.drawn_moving && self.status.points_drawn as f64 > 0.5 * self.moving_points {
                let change = (self.limits.moving_ms / ms.max(0.1)).clamp(0.6, 1.15);
                let most = self.limits.still_points as f64;
                self.moving_points = (self.moving_points * change).clamp(5e5, most.max(5e5));
            }
        }
        if self.detailed != view.style.detailed {
            self.detailed = view.style.detailed;
            self.build_bodies();
            self.content_changed = true;
        }
        let arrived = self.take_in(view.moving);

        let changed = self.last.as_ref() != Some(view);
        let retry = self
            .failed
            .values()
            .any(|t| t.elapsed() > Self::RETRY_AFTER);
        if changed || arrived || retry || self.content_changed {
            self.failed.retain(|_, t| t.elapsed() <= Self::RETRY_AFTER);
            self.status.loading = self.load_for(view);
        }
        self.load_ahead();
        self.content_changed |= arrived;
        let settled = !self.status.loading
            || view.moving
            || self
                .drawn_at
                .is_none_or(|t| t.elapsed() >= Self::REFINE_EVERY);
        self.status.drew = changed || (self.content_changed && settled);
        if self.status.drew {
            self.draw(view);
            self.content_changed = false;
            self.last = Some(view.clone());
            self.drawn_at = Some(Instant::now());
            self.drawn_moving = view.moving;
        }
        self.status.points_loaded = self.loaded_points;
        // A refinement that was put off still has to be drawn.
        let mut status = self.status;
        status.loading |= self.content_changed;
        status
    }

    /// Uploads what has been read. Returns true if it matters for the view.
    fn take_in(&mut self, moving: bool) -> bool {
        let Some(loader) = &self.loader else {
            return false;
        };
        let mut any = false;
        let mut uploaded = false;
        let mut tiles = HashMap::new();
        let uploads = if moving && !self.status.loading {
            Self::UPLOADS_AHEAD
        } else {
            Self::UPLOADS
        };
        for _ in 0..uploads {
            let Some(l) = loader.collect() else {
                break;
            };

            if tiles.is_empty() {
                tiles = self.scene.tiles.iter().map(|t| (t.key, t)).collect();
            }
            let id = l.job.cell;
            let current = tiles
                .get(&id.tile)
                .is_some_and(|t| (t.items, t.checksum) == (l.job.items, l.job.checksum));
            if !current {
                any = true;
                continue;
            }
            let Some((written, bytes)) = l.points else {
                self.failed.insert(id, Instant::now());
                any = true;
                continue;
            };
            let cell = self.cells.entry(id).or_default();
            // Versions of a tile differ in the order of their points, so
            // chunks of two versions would overlap.
            if cell.written.is_some_and(|w| w > written) {
                any = true;
                continue;
            }
            if cell.written.is_some_and(|w| w < written) {
                self.loaded_points -= points_in(cell);
                cell.chunks.clear();
                any = true;
            }

            cell.written = Some(written);
            if cell.chunks.len() <= l.job.chunk {
                cell.chunks.resize_with(l.job.chunk + 1, || None);
            }
            let slot = &mut cell.chunks[l.job.chunk];
            if slot.is_none() && !bytes.is_empty() {
                if l.job.chunk == 0 {
                    cell.surface_m2 = surface(&bytes);
                }
                self.loaded_points += (bytes.len() / RECORD_BYTES) as u64;

                *slot = Some(self.gpu.point_buffer(&bytes));
                uploaded = true;
                any |= cell.used == self.round && l.job.chunk < cell.wanted;
            }
        }
        if uploaded && !any {
            // Nothing will be drawn that would send the uploads on their way.
            self.gpu.queue.submit([]);
        }
        any
    }

    /// Queues more of the scan once the view has all it needs: everything
    /// coarse first, then all tiles evenly.
    fn load_ahead(&mut self) {
        let Some(loader) = self.loader.as_ref().filter(|_| self.limits.load_ahead) else {
            self.status.loading_ahead = false;
            return;
        };
        let waiting = loader.ahead();
        self.status.loading_ahead = !self.status.loading && !loader.is_idle();
        if self.status.loading || waiting >= Self::AHEAD.1 {
            return;
        }
        let mut room = self.limits.ahead().saturating_sub(self.loaded_points);
        if room < chunk_start(2) || (waiting > 0 && self.all_queued) {
            return;
        }
        let mut jobs = Vec::new();
        for t in &self.scene.tiles {
            for item in ItemType::ALL {
                let count = t.items[item.code()];
                let id = CellId { tile: t.key, item };
                if count == 0 || self.failed.contains_key(&id) {
                    continue;
                }
                let have = self.cells.get(&id).map_or(&[][..], |c| &c.chunks);
                for chunk in 0..chunks_for(count) {
                    if have.get(chunk).is_none_or(Option::is_none) {
                        let order = chunk_start(chunk) as f64 / count as f64;
                        jobs.push((order, job(t, id, chunk)));
                    }
                }
            }
        }
        self.all_queued = jobs.len() <= Self::AHEAD.0;
        jobs.sort_by(|a, b| a.0.total_cmp(&b.0));
        let fits = jobs.into_iter().map(|(_, j)| j).take(Self::AHEAD.0);
        let jobs: Vec<Job> = fits
            .take_while(|j| {
                let fits = j.count <= room;
                room = room.saturating_sub(j.count);
                fits
            })
            .collect();
        if !jobs.is_empty() {
            self.status.loading_ahead = true;
            loader.request_ahead(jobs);
        }
    }

    /// Requests what the still picture needs and makes room for it. Returns
    /// true if anything is missing.
    fn load_for(&mut self, view: &View) -> bool {
        self.round += 1;
        let wants = plan(&self.scene, view, self.limits.still_points);
        let mut jobs = Vec::new();
        for w in &wants {
            let cell = self.cells.entry(w.id).or_default();
            cell.wanted = chunks_for(w.points);
            cell.used = self.round;
            if self.failed.contains_key(&w.id) {
                continue;
            }
            for chunk in 0..cell.wanted {
                if cell.chunks.get(chunk).is_none_or(Option::is_none) {
                    // Coarse everywhere first, then every tile evenly.
                    let order = chunk_start(chunk) as f64 / w.points as f64;
                    let job = job(&self.scene.tiles[w.tile], w.id, chunk);
                    jobs.push((order, -w.weight, job));
                }
            }
        }
        let missing = !jobs.is_empty() || !self.failed.is_empty();
        jobs.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.total_cmp(&b.1)));
        let jobs: Vec<Job> = jobs.into_iter().take(1024).map(|(_, _, j)| j).collect();
        self.make_room();

        if let Some(loader) = &self.loader {
            loader.request(jobs);
        }
        missing
    }

    /// Drops points that are not needed now, longest unused first.
    fn make_room(&mut self) {
        let most = self.limits.most();
        if self.loaded_points <= most {
            return;
        }
        let mut order: Vec<(u64, CellId)> =
            self.cells.iter().map(|(id, c)| (c.used, *id)).collect();
        order.sort_unstable();
        // The coarse version of each cell goes only if that was not enough.
        for keep in [1, 0] {
            for (used, id) in &order {
                let Some(cell) = self.cells.get_mut(id) else {
                    continue;
                };
                let needed = if *used == self.round { cell.wanted } else { 0 };
                while cell.chunks.len() > needed.max(keep) {
                    if let Some(Some(buffer)) = cell.chunks.pop() {
                        self.loaded_points -= buffer.size() / RECORD_BYTES as u64;
                    }
                    if self.loaded_points <= most {
                        return;
                    }
                }
            }
        }
    }

    fn draw(&mut self, view: &View) {
        let reach = self.reach(&view.camera);
        let eye = view.camera.eye(reach);
        let globals = self.globals(view, eye, reach);
        let scans: Vec<ScanUniform> = self
            .scene
            .scans
            .iter()
            .enumerate()
            .map(|(i, s)| {
                let on = view.layers.scans.get(i).copied().unwrap_or(true);
                let [r, g, b] = scan_color(i);
                ScanUniform {
                    flags: u32::from(on)
                        | u32::from(s.has_color) << 1
                        | u32::from(s.has_intensity) << 2,
                    color: u32::from_le_bytes([r, g, b, 255]),
                }
            })
            .collect();
        self.gpu.set_scans(&scans);

        let budget = if view.moving {
            (self.moving_points as u64).min(self.limits.still_points)
        } else {
            self.limits.still_points
        };
        let mut cells = Vec::new();
        // What is solid, and the points and models of ghosts. A ghost must not
        // hide its own points.
        let mut layers = [Layer::default(), Layer::default(), Layer::default()];
        let mut drawn = 0;
        for w in plan(&self.scene, view, budget) {
            let Some(cell) = self.cells.get(&w.id) else {
                continue;
            };
            let draws = &mut layers[usize::from(view.layers.item(w.id.item).ghost)].draws;
            let first = draws.len();
            let mut left = w.points;
            for buffer in cell.chunks.iter().flatten() {
                let points = (buffer.size() / RECORD_BYTES as u64).min(left);
                if points == 0 {
                    break;
                }
                left -= points;
                draws.push(Draw {
                    buffer,
                    points: points as u32,
                    cell: cells.len() as u32,
                    squares: false,
                });
            }
            let points = w.points - left;
            if points == 0 {
                continue;
            }
            drawn += points;
            let visible = points as f64 * view.layers.visible_scan_share(&self.scene).max(0.01);
            let spacing = (cell.surface_m2 / visible).sqrt().min(MAX_SPACING_M);

            let px = spacing * view.camera.focal_px(f64::from(view.size[1])) / w.near;
            for d in &mut draws[first..] {
                d.squares = COVER * px * f64::from(view.style.point_scale) > 1.0;
            }
            let [r, g, b] = w.id.item.color().map(|c| f32::from(c) / 255.0);
            cells.push(CellUniform {
                corner: (DVec3::from_array(w.id.tile.corner()) - eye)
                    .as_vec3()
                    .to_array(),
                spacing: spacing as f32,
                color: [r, g, b, 1.0],
            });
        }

        if let Some(file) = &self.scene.elements {
            for (i, (e, body)) in file.elements.iter().zip(&self.bodies).enumerate() {
                if !is_shown(e, &self.scene, &view.layers) {
                    continue;
                }
                let selected = view.selected == Some(i);
                let ghost = view.layers.item(e.class).ghost && !selected;
                let models = &mut layers[if ghost { 2 } else { 0 }].models;
                let color = if selected { SELECTED } else { e.class.color() };
                let color = [color[0], color[1], color[2], 255];
                let s = match body {
                    Body::Solid(s) => s,
                    Body::Mesh(_) => {
                        let place = MeshInstance {
                            offset: (-eye).as_vec3().to_array(),
                            color,
                        };
                        models.meshes.push((self.mesh_ranges[i].clone(), place));
                        continue;
                    }
                };
                let list = if s.round {
                    &mut models.round
                } else {
                    &mut models.square
                };
                list.push(SolidInstance {
                    start: (s.start - eye).as_vec3().to_array(),
                    run: s.run.as_vec3().to_array(),
                    side: s.side.as_vec3().to_array(),
                    up: s.up.as_vec3().to_array(),
                    color,
                });
            }
        }
        self.status.points_drawn = drawn;
        self.gpu.render(view.size, &globals, &cells, &layers);
    }

    fn globals(&self, view: &View, eye: DVec3, reach: f64) -> Globals {
        // Infinity is not reliable in shaders.
        const FAR: f64 = 1e30;
        let relative = |z: f64| (z - eye.z).clamp(-FAR, FAR) as f32;
        let camera = &view.camera;
        let size = DVec2::new(f64::from(view.size[0]), f64::from(view.size[1]));
        let [lo, hi] = view.layers.slice.unwrap_or([-FAR, FAR]);
        let bounds = self.scene.bounds();
        let (z0, z1) = bounds.map_or((0.0, 1.0), |(l, h)| (l.z.max(lo), h.z.min(hi)));
        let mut hidden = [[0.0; 4]; MAX_HIDDEN_LEVELS];
        let ranges = hidden_ranges(&self.scene, &view.layers);
        for (slot, (lo, hi)) in hidden.iter_mut().zip(&ranges) {
            *slot = [relative(*lo), relative(*hi), 0.0, 0.0];
        }
        let limit = view.layers.limit.unwrap_or(LimitBox {
            center: eye,
            half: DVec3::splat(FAR),
            turn: 0.0,
        });
        let forward = camera.basis().forward.as_vec3();
        let [r, g, b] = view.background.map(|c| f32::from(c) / 255.0);
        Globals {
            view_proj: camera.view_proj(size, reach).to_cols_array_2d(),
            forward: forward.extend(0.0).to_array(),
            viewport: size.as_vec2().to_array(),
            focal_px: camera.focal_px(size.y) as f32,
            parallel: f32::from(u8::from(camera.parallel)),
            parallel_depth: camera.parallel_depth(reach) as f32,
            view_distance: camera.distance as f32,
            near: NEAR_M as f32,
            point_scale: view.style.point_scale,
            slice: [relative(lo), relative(hi)],
            height: [relative(z0), relative(z1)],
            color_mode: view.style.color as u32,
            hidden_count: ranges.len().min(MAX_HIDDEN_LEVELS) as u32,
            shading: u32::from(view.style.shading),
            ghost: (1.0 - view.style.ghost).clamp(0.0, 1.0),
            background: [r, g, b, 1.0],
            limit_center: (limit.center - eye).as_vec3().extend(0.0).to_array(),
            limit_half: limit.half.as_vec3().extend(0.0).to_array(),
            limit_turn: limit.heading().extend(0.0).extend(0.0).as_vec4().to_array(),
            hidden,
        }
    }
}

/// Area of the surfaces that a random sample of a tile lies on, from the
/// number of 12.5 cm cubes it touches.
fn surface(sample: &[u8]) -> f64 {
    const CUBES: usize = 32;
    const CUBE_M: f64 = TILE_SIZE_M / CUBES as f64;
    let units = (TILE_SIZE_M * UNITS_PER_M) as usize / CUBES;
    let mut touched = vec![false; CUBES * CUBES * CUBES];
    for r in sample.as_chunks::<RECORD_BYTES>().0 {
        let [x, y, z] = PointRecord::from_bytes(r)
            .pos
            .map(|v| (usize::from(v) / units).min(CUBES - 1));
        touched[(z * CUBES + y) * CUBES + x] = true;
    }
    touched.iter().filter(|t| **t).count() as f64 * CUBE_M * CUBE_M
}

fn job(tile: &SceneTile, cell: CellId, chunk: usize) -> Job {
    let start = chunk_start(chunk);
    Job {
        cell,
        chunk,
        start,
        count: chunk_start(chunk + 1).min(tile.items[cell.item.code()]) - start,
        items: tile.items,
        checksum: tile.checksum,
    }
}

fn points_in(cell: &Cell) -> u64 {
    let buffers = cell.chunks.iter().flatten();

    buffers.map(|b| b.size() / RECORD_BYTES as u64).sum()
}

fn reach(scene: &Scene, camera: &Camera) -> f64 {
    let far = |t: &SceneTile| {
        let c = (t.lo - camera.target)
            .abs()
            .max((t.hi - camera.target).abs());
        c.length_squared()
    };
    let mut most = scene.tiles.iter().map(far).fold(1.0, f64::max);
    if let (true, Some((lo, hi))) = (scene.tiles.is_empty(), scene.bounds()) {
        let c = (lo - camera.target).abs().max((hi - camera.target).abs());
        most = most.max(c.length_squared());
    }
    // Elements may stick out a little.
    most.sqrt() + 10.0
}

/// Height ranges of hidden levels; neighbors are joined.
fn hidden_ranges(scene: &Scene, layers: &Layers) -> Vec<(f64, f64)> {
    let mut hidden: Vec<(f64, f64)> = scene
        .level_ranges()
        .into_iter()
        .zip(&layers.levels)
        .filter(|(_, on)| !**on)
        .map(|(range, _)| range)
        .collect();
    hidden.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut out: Vec<(f64, f64)> = Vec::new();
    for (lo, hi) in hidden {
        match out.last_mut() {
            Some(last) if lo <= last.1 => last.1 = last.1.max(hi),
            _ => out.push((lo, hi)),
        }
    }
    out
}

/// Splits a point budget over everything visible, by size on screen.
fn plan(scene: &Scene, view: &View, budget: u64) -> Vec<Want> {
    if !view.layers.points {
        return vec![];
    }
    let camera = &view.camera;
    let reach = reach(scene, camera);
    let eye = camera.eye(reach);
    let size = DVec2::new(f64::from(view.size[0]), f64::from(view.size[1]));
    let focal = camera.focal_px(size.y);
    let m = camera.view_proj(size, reach).as_dmat4().transpose();
    let sides: [DVec4; 4] = [
        m.w_axis + m.x_axis,
        m.w_axis - m.x_axis,
        m.w_axis + m.y_axis,
        m.w_axis - m.y_axis,
    ];
    let hidden = hidden_ranges(scene, &view.layers);
    let [low, high] = view
        .layers
        .slice
        .unwrap_or([f64::NEG_INFINITY, f64::INFINITY]);

    let mut tiles = Vec::new();
    let mut candidates = Vec::new();
    for (i, t) in scene.tiles.iter().enumerate() {
        let shown: u64 = (t.items.iter().zip(&view.layers.items))
            .filter(|(_, l)| l.points)
            .map(|(n, _)| n)
            .sum();
        let cut = t.hi.z < low
            || t.lo.z > high
            || view.layers.limit.is_some_and(|b| !b.touches(t.lo, t.hi))
            || hidden.iter().any(|(a, b)| t.lo.z >= *a && t.hi.z < *b);
        if shown == 0 || cut {
            continue;
        }
        let center = (t.lo + t.hi) / 2.0 - eye;
        let half = (t.hi - t.lo) / 2.0;
        let outside = sides
            .iter()
            .any(|p| p.truncate().dot(center) + p.truncate().abs().dot(half) + p.w < 0.0);
        if outside {
            continue;
        }
        let near = if camera.parallel {
            1.0
        } else {
            (center.abs() - half).max(DVec3::ZERO).length().max(0.5)
        };
        let across = (2.0 * half.length()).max(0.1);
        let pixels = (focal * across / near).powi(2).min(size.x * size.y);
        candidates.push(Candidate {
            weight: pixels,
            count: shown.min((pixels * POINTS_PER_PIXEL) as u64 + 100),
        });
        tiles.push((i, shown, near));
    }
    // Points of hidden scans are read and skipped, so allow for them.
    let share = view.layers.visible_scan_share(scene).max(0.25);
    for c in &mut candidates {
        c.count = (c.count as f64 / share) as u64;
    }
    let budget = (budget as f64 / share) as u64;

    let mut out = Vec::new();
    let points = share_out(&candidates, budget);
    for (((i, shown, near), c), n) in tiles.into_iter().zip(&candidates).zip(points) {
        let t = &scene.tiles[i];
        for item in ItemType::ALL {
            let count = t.items[item.code()];
            if count == 0 || !view.layers.item(item).points {
                continue;
            }
            let part = (n as f64 / shown as f64).min(1.0) * count as f64;
            out.push(Want {
                id: CellId { tile: t.key, item },
                tile: i,
                points: (part.ceil() as u64).clamp(1, count),
                weight: c.weight,
                near,
            });
        }
    }
    out
}
