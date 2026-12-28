//! Graphics card side of the viewer: pipelines, targets and one frame.

use bytemuck::{Pod, Zeroable};
use eframe::{egui_wgpu, wgpu};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::Arc;
use wgpu::util::DeviceExt;

pub const MAX_HIDDEN_LEVELS: usize = 32;
const COLOR: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;
const DEPTH: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;
const RANGE: wgpu::TextureFormat = wgpu::TextureFormat::R32Float;
const ROUND_SIDES: usize = 24;

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub struct Globals {
    pub view_proj: [[f32; 4]; 4],
    pub forward: [f32; 4],
    pub viewport: [f32; 2],
    pub focal_px: f32,
    pub parallel: f32,
    pub parallel_depth: f32,
    pub view_distance: f32,
    pub near: f32,
    pub point_scale: f32,
    pub slice: [f32; 2],
    pub height: [f32; 2],
    pub color_mode: u32,
    pub hidden_count: u32,
    pub shading: u32,
    /// How solid ghosts are; 0 if there are none.
    pub ghost: f32,
    pub background: [f32; 4],
    /// Center relative to the eye.
    pub limit_center: [f32; 4],
    pub limit_half: [f32; 4],
    /// Cosine and sine of its turn.
    pub limit_turn: [f32; 4],
    pub hidden: [[f32; 4]; MAX_HIDDEN_LEVELS],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub struct CellUniform {
    pub corner: [f32; 3],
    pub spacing: f32,
    pub color: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Pod, Zeroable)]
pub struct ScanUniform {
    /// 1 visible, 2 has color, 4 has intensity.
    pub flags: u32,
    pub color: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub struct SolidInstance {
    pub start: [f32; 3],
    pub run: [f32; 3],
    pub side: [f32; 3],
    pub up: [f32; 3],
    pub color: [u8; 4],
}

/// Color and place of a mesh.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub struct MeshInstance {
    pub offset: [f32; 3],
    pub color: [u8; 4],
}

/// Position and normal of a corner.
pub type MeshVertex = [f32; 6];

/// Fitted elements to draw.
#[derive(Default)]
pub struct Models {
    pub round: Vec<SolidInstance>,
    pub square: Vec<SolidInstance>,
    /// Corners in the buffer of `set_meshes`, and how to draw them.
    pub meshes: Vec<(std::ops::Range<u32>, MeshInstance)>,
}

/// Part of a chunk to draw.
pub struct Draw<'a> {
    pub buffer: &'a wgpu::Buffer,
    pub points: u32,
    /// Index into the cell uniforms.
    pub cell: u32,
    /// Squares instead of single pixels.
    pub squares: bool,
}

/// What is drawn together: all solid things, the points of ghosts, or their
/// models.
#[derive(Default)]
pub struct Layer<'a> {
    pub draws: Vec<Draw<'a>>,
    pub models: Models,
}

impl Layer<'_> {
    pub fn is_empty(&self) -> bool {
        let m = &self.models;
        self.draws.is_empty() && m.round.is_empty() && m.square.is_empty() && m.meshes.is_empty()
    }
}

struct Targets {
    size: [u32; 2],
    /// Whether there is space for ghosts.
    ghosts: bool,
    /// Color and depth of solid things, and of the points and models of ghosts.
    layers: [[wgpu::TextureView; 2]; 3],
    finished: wgpu::Texture,
    finished_view: wgpu::TextureView,
    range: wgpu::Texture,
    range_view: wgpu::TextureView,
    inputs: wgpu::BindGroup,
}

pub struct Gpu {
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    dots: wgpu::RenderPipeline,
    squares: wgpu::RenderPipeline,
    solids: wgpu::RenderPipeline,
    meshes: wgpu::RenderPipeline,
    mesh_corners: Option<wgpu::Buffer>,
    finish: wgpu::RenderPipeline,
    globals_layout: wgpu::BindGroupLayout,
    cell_layout: wgpu::BindGroupLayout,
    inputs_layout: wgpu::BindGroupLayout,
    globals: wgpu::Buffer,
    globals_group: wgpu::BindGroup,
    cells: wgpu::Buffer,
    cells_group: wgpu::BindGroup,
    cell_stride: u64,
    round: (wgpu::Buffer, u32),
    square: (wgpu::Buffer, u32),
    targets: Option<Targets>,
    timer: Option<Timer>,
}

/// Device settings the viewer needs.
fn device_descriptor(adapter: &wgpu::Adapter) -> wgpu::DeviceDescriptor<'static> {
    wgpu::DeviceDescriptor {
        label: Some("s2p-view"),
        required_features: adapter.features() & wgpu::Features::TIMESTAMP_QUERY,
        required_limits: adapter.limits(),
        ..Default::default()
    }
}

/// How the window gets its graphics card.
pub fn window_setup() -> egui_wgpu::WgpuSetup {
    let mut setup = egui_wgpu::WgpuSetupCreateNew::without_display_handle();
    // OpenGL lacks what the viewer needs.
    setup.instance_descriptor.backends =
        wgpu::Backends::from_env().unwrap_or(wgpu::Backends::PRIMARY);
    setup.power_preference = wgpu::PowerPreference::HighPerformance;
    setup.device_descriptor = Arc::new(device_descriptor);
    egui_wgpu::WgpuSetup::CreateNew(setup)
}

/// A device without a window, for tests.
pub fn headless() -> Result<(wgpu::Device, wgpu::Queue, wgpu::AdapterInfo), String> {
    pollster::block_on(async {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
            backends: wgpu::Backends::from_env().unwrap_or(wgpu::Backends::PRIMARY),
            flags: wgpu::InstanceFlags::from_build_config().with_env(),
            backend_options: wgpu::BackendOptions::from_env_or_default(),
            memory_budget_thresholds: wgpu::MemoryBudgetThresholds::default(),
            display: None,
        });
        let adapter = instance
            .request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::HighPerformance,
                ..Default::default()
            })
            .await
            .map_err(|e| format!("no usable graphics card: {e}"))?;
        let (device, queue) = adapter
            .request_device(&device_descriptor(&adapter))
            .await
            .map_err(|e| format!("the graphics card refused: {e}"))?;
        Ok((device, queue, adapter.get_info()))
    })
}

fn uniform_entry(binding: u32, dynamic: bool, size: usize) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
        ty: wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Uniform,
            has_dynamic_offset: dynamic,
            min_binding_size: wgpu::BufferSize::new(size as u64),
        },
        count: None,
    }
}

impl Gpu {
    pub fn new(device: wgpu::Device, queue: wgpu::Queue) -> Self {
        let shader = device.create_shader_module(wgpu::include_wgsl!("shader.wgsl"));
        let layout = |label, entries: &[wgpu::BindGroupLayoutEntry]| {
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some(label),
                entries,
            })
        };
        let globals_layout = layout(
            "globals",
            &[
                uniform_entry(0, false, size_of::<Globals>()),
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::VERTEX,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: true },
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
            ],
        );
        let cell_layout = layout("cell", &[uniform_entry(0, true, size_of::<CellUniform>())]);
        let texture_entry = |binding, sample_type| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type,
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        };
        let inputs_layout = layout(
            "inputs",
            &[
                texture_entry(0, wgpu::TextureSampleType::Float { filterable: false }),
                texture_entry(1, wgpu::TextureSampleType::Depth),
                texture_entry(2, wgpu::TextureSampleType::Float { filterable: false }),
                texture_entry(3, wgpu::TextureSampleType::Depth),
                texture_entry(4, wgpu::TextureSampleType::Float { filterable: false }),
                texture_entry(5, wgpu::TextureSampleType::Depth),
            ],
        );

        let point_attributes = wgpu::vertex_attr_array![0 => Uint16x4, 1 => Unorm8x4];
        let point_layout = |step_mode| wgpu::VertexBufferLayout {
            array_stride: 12,
            step_mode,
            attributes: &point_attributes,
        };
        let pipeline = |label,
                        groups: &[Option<&wgpu::BindGroupLayout>],
                        (vertex, fragment): (&str, &str),
                        buffers: &[Option<wgpu::VertexBufferLayout<'_>>],
                        topology,
                        targets: &[Option<wgpu::ColorTargetState>],
                        depth: bool| {
            let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some(label),
                bind_group_layouts: groups,
                ..Default::default()
            });
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(label),
                layout: Some(&layout),
                vertex: wgpu::VertexState {
                    module: &shader,
                    entry_point: Some(vertex),
                    compilation_options: Default::default(),
                    buffers,
                },
                primitive: wgpu::PrimitiveState {
                    topology,
                    ..Default::default()
                },
                depth_stencil: depth.then(|| wgpu::DepthStencilState {
                    format: DEPTH,
                    depth_write_enabled: Some(true),
                    // Reversed: nearer is greater.
                    depth_compare: Some(wgpu::CompareFunction::Greater),
                    stencil: Default::default(),
                    bias: Default::default(),
                }),
                multisample: Default::default(),
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: Some(fragment),
                    compilation_options: Default::default(),
                    targets,
                }),
                multiview_mask: None,
                cache: None,
            })
        };
        let point_groups = [Some(&globals_layout), Some(&cell_layout)];
        let color = [Some(COLOR.into())];
        let dots = pipeline(
            "dots",
            &point_groups,
            ("dot_vertex", "flat_color"),
            &[Some(point_layout(wgpu::VertexStepMode::Vertex))],
            wgpu::PrimitiveTopology::PointList,
            &color,
            true,
        );
        let squares = pipeline(
            "squares",
            &point_groups,
            ("square_vertex", "flat_color"),
            &[Some(point_layout(wgpu::VertexStepMode::Instance))],
            wgpu::PrimitiveTopology::TriangleStrip,
            &color,
            true,
        );
        let mesh_attributes = wgpu::vertex_attr_array![0 => Float32x3, 1 => Float32x3];
        let solid_attributes = wgpu::vertex_attr_array![
            2 => Float32x3, 3 => Float32x3, 4 => Float32x3, 5 => Float32x3, 6 => Unorm8x4
        ];
        let solids = pipeline(
            "solids",
            &[Some(&globals_layout)],
            ("solid_vertex", "solid_color"),
            &[
                Some(wgpu::VertexBufferLayout {
                    array_stride: 24,
                    step_mode: wgpu::VertexStepMode::Vertex,
                    attributes: &mesh_attributes,
                }),
                Some(wgpu::VertexBufferLayout {
                    array_stride: size_of::<SolidInstance>() as u64,
                    step_mode: wgpu::VertexStepMode::Instance,
                    attributes: &solid_attributes,
                }),
            ],
            wgpu::PrimitiveTopology::TriangleList,
            &color,
            true,
        );
        let instance_attributes = wgpu::vertex_attr_array![2 => Float32x3, 3 => Unorm8x4];
        let meshes = pipeline(
            "meshes",
            &[Some(&globals_layout)],
            ("mesh_vertex", "solid_color"),
            &[
                Some(wgpu::VertexBufferLayout {
                    array_stride: size_of::<MeshVertex>() as u64,
                    step_mode: wgpu::VertexStepMode::Vertex,
                    attributes: &mesh_attributes,
                }),
                Some(wgpu::VertexBufferLayout {
                    array_stride: size_of::<MeshInstance>() as u64,
                    step_mode: wgpu::VertexStepMode::Instance,
                    attributes: &instance_attributes,
                }),
            ],
            wgpu::PrimitiveTopology::TriangleList,
            &color,
            true,
        );
        let finish = pipeline(
            "finish",
            &[Some(&globals_layout), Some(&inputs_layout)],
            ("screen_vertex", "finish"),
            &[],
            wgpu::PrimitiveTopology::TriangleList,
            &[Some(COLOR.into()), Some(RANGE.into())],
            false,
        );

        let globals = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("globals"),
            size: size_of::<Globals>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let globals_group = Self::globals_group(
            &device,
            &globals_layout,
            &globals,
            &[ScanUniform { flags: 1, color: 0 }],
        );
        let alignment = u64::from(device.limits().min_uniform_buffer_offset_alignment);
        let cell_stride = (size_of::<CellUniform>() as u64).next_multiple_of(alignment.max(1));
        let (cells, cells_group) = Self::cell_buffer(&device, &cell_layout, cell_stride * 1024);
        let mesh = |label, vertices: Vec<[f32; 6]>| {
            let buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some(label),
                contents: bytemuck::cast_slice(&vertices),
                usage: wgpu::BufferUsages::VERTEX,
            });
            (buffer, vertices.len() as u32)
        };
        Self {
            round: mesh("cylinder", round_mesh()),
            square: mesh("box", square_mesh()),
            timer: Timer::new(&device, &queue),
            dots,
            squares,
            solids,
            meshes,
            mesh_corners: None,
            finish,
            globals_layout,
            cell_layout,
            inputs_layout,
            globals,
            globals_group,
            cells,
            cells_group,
            cell_stride,
            targets: None,
            device,
            queue,
        }
    }

    fn globals_group(
        device: &wgpu::Device,
        layout: &wgpu::BindGroupLayout,
        globals: &wgpu::Buffer,
        scans: &[ScanUniform],
    ) -> wgpu::BindGroup {
        let scans = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("scans"),
            contents: bytemuck::cast_slice(scans),
            usage: wgpu::BufferUsages::STORAGE,
        });
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("globals"),
            layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: globals.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: scans.as_entire_binding(),
                },
            ],
        })
    }

    fn cell_buffer(
        device: &wgpu::Device,
        layout: &wgpu::BindGroupLayout,
        size: u64,
    ) -> (wgpu::Buffer, wgpu::BindGroup) {
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("cells"),
            size,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("cells"),
            layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                    buffer: &buffer,
                    offset: 0,
                    size: wgpu::BufferSize::new(size_of::<CellUniform>() as u64),
                }),
            }],
        });
        (buffer, group)
    }

    pub fn set_scans(&mut self, scans: &[ScanUniform]) {
        let none = [ScanUniform { flags: 1, color: 0 }];
        let scans = if scans.is_empty() { &none } else { scans };
        self.globals_group =
            Self::globals_group(&self.device, &self.globals_layout, &self.globals, scans);
    }

    pub fn point_buffer(&self, bytes: &[u8]) -> wgpu::Buffer {
        self.device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("points"),
                contents: bytes,
                usage: wgpu::BufferUsages::VERTEX,
            })
    }

    /// Triangles that `Models::meshes` refers to.
    pub fn set_meshes(&mut self, corners: &[MeshVertex]) {
        self.mesh_corners = self.vertices("mesh corners", corners);
    }

    /// `None` if there are none, because buffers can not be empty.
    fn vertices<T: Pod>(&self, label: &str, list: &[T]) -> Option<wgpu::Buffer> {
        (!list.is_empty()).then(|| {
            self.device
                .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some(label),
                    contents: bytemuck::cast_slice(list),
                    usage: wgpu::BufferUsages::VERTEX,
                })
        })
    }

    fn set_size(&mut self, size: [u32; 2], ghosts: bool) {
        let same = |t: &Targets| t.size == size && t.ghosts == ghosts;
        if self.targets.as_ref().is_some_and(same) {
            return;
        }
        let sized = |label, size: [u32; 2], format, usage| {
            self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d {
                    width: size[0],
                    height: size[1],
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage: usage | wgpu::TextureUsages::RENDER_ATTACHMENT,
                view_formats: &[],
            })
        };
        let bound = wgpu::TextureUsages::TEXTURE_BINDING;
        let copied = wgpu::TextureUsages::COPY_SRC;
        let view = |t: &wgpu::Texture| t.create_view(&Default::default());
        let texture = |label, format, usage| sized(label, size, format, usage);
        let layer = |size| {
            [("layer color", COLOR), ("layer depth", DEPTH)]
                .map(|(label, format)| view(&sized(label, size, format, bound)))
        };
        // Without ghosts, there has to be something to bind all the same.
        let more = if ghosts { size } else { [1, 1] };
        let layers = [layer(size), layer(more), layer(more)];
        // The window holds on to the finished picture until its size changes.
        let before = self.targets.as_ref().filter(|t| t.size == size);
        let (finished, range) = match before {
            Some(t) => (t.finished.clone(), t.range.clone()),
            None => (
                texture("finished", COLOR, bound | copied),
                texture("range", RANGE, copied),
            ),
        };
        let inputs = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("inputs"),
            layout: &self.inputs_layout,
            entries: &[0, 1, 2, 3, 4, 5].map(|i| wgpu::BindGroupEntry {
                binding: i as u32,
                resource: wgpu::BindingResource::TextureView(&layers[i / 2][i % 2]),
            }),
        });
        self.targets = Some(Targets {
            size,
            ghosts,
            layers,
            finished_view: view(&finished),
            finished,
            range_view: view(&range),
            range,
            inputs,
        });
    }

    /// The finished picture, once a frame has been drawn.
    pub fn picture(&self) -> Option<&wgpu::TextureView> {
        self.targets.as_ref().map(|t| &t.finished_view)
    }

    /// Draws one frame into the finished picture: solid things, then ghosts.
    pub fn render(
        &mut self,
        size: [u32; 2],
        globals: &Globals,
        cells: &[CellUniform],
        layers: &[Layer<'_>; 3],
    ) {
        let ghosts = layers[1..].iter().any(|l| !l.is_empty());
        self.set_size(size, ghosts);
        self.queue
            .write_buffer(&self.globals, 0, bytemuck::bytes_of(globals));
        let needed = self.cell_stride * cells.len() as u64;
        if needed > self.cells.size() {
            (self.cells, self.cells_group) =
                Self::cell_buffer(&self.device, &self.cell_layout, needed.next_power_of_two());
        }
        let mut bytes = vec![0; needed as usize];
        for (slot, cell) in bytes.chunks_mut(self.cell_stride as usize).zip(cells) {
            slot[..size_of::<CellUniform>()].copy_from_slice(bytemuck::bytes_of(cell));
        }
        if !bytes.is_empty() {
            self.queue.write_buffer(&self.cells, 0, &bytes);
        }
        let Some(targets) = &self.targets else {
            return;
        };

        let mut encoder = self.device.create_command_encoder(&Default::default());
        let timer = self.timer.as_ref().filter(|t| t.is_free());
        for (k, layer) in layers.iter().enumerate().take(if ghosts { 3 } else { 1 }) {
            let (draws, models) = (&layer.draws, &layer.models);
            let solids = [(&self.round, &models.round), (&self.square, &models.square)]
                .map(|(mesh, list)| (mesh, self.vertices("solids", list), list.len() as u32));
            let places: Vec<MeshInstance> = models.meshes.iter().map(|m| m.1).collect();
            let places = self.vertices("mesh places", &places);
            let [color, depth] = &targets.layers[k];
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("layer"),
                color_attachments: &[Some(attachment(color))],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: depth,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(0.0),
                        store: wgpu::StoreOp::Store,
                    }),
                    stencil_ops: None,
                }),
                timestamp_writes: timer.filter(|_| k == 0).map(|t| t.writes(Some(0), None)),
                ..Default::default()
            });
            pass.set_bind_group(0, &self.globals_group, &[]);
            pass.set_pipeline(&self.solids);
            for ((mesh, vertices), instances, count) in &solids {
                if let Some(instances) = instances {
                    pass.set_vertex_buffer(0, mesh.slice(..));
                    pass.set_vertex_buffer(1, instances.slice(..));
                    pass.draw(0..*vertices, 0..*count);
                }
            }
            if let (Some(corners), Some(places)) = (&self.mesh_corners, &places) {
                pass.set_pipeline(&self.meshes);
                pass.set_vertex_buffer(0, corners.slice(..));
                pass.set_vertex_buffer(1, places.slice(..));
                for (i, (corners, _)) in (0..).zip(&models.meshes) {
                    pass.draw(corners.clone(), i..i + 1);
                }
            }
            for squares in [true, false] {
                pass.set_pipeline(if squares { &self.squares } else { &self.dots });
                let mut cell = u32::MAX;
                for d in draws.iter().filter(|d| d.squares == squares) {
                    if d.cell != cell {
                        cell = d.cell;
                        let offset = self.cell_stride as u32 * cell;
                        pass.set_bind_group(1, &self.cells_group, &[offset]);
                    }
                    pass.set_vertex_buffer(0, d.buffer.slice(..));
                    if squares {
                        pass.draw(0..4, 0..d.points);
                    } else {
                        pass.draw(0..d.points, 0..1);
                    }
                }
            }
        }
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("finish"),
                color_attachments: &[
                    Some(attachment(&targets.finished_view)),
                    Some(attachment(&targets.range_view)),
                ],
                timestamp_writes: timer.map(|t| t.writes(None, Some(1))),
                ..Default::default()
            });
            pass.set_pipeline(&self.finish);
            pass.set_bind_group(0, &self.globals_group, &[]);
            pass.set_bind_group(1, &targets.inputs, &[]);
            pass.draw(0..3, 0..1);
        }
        if let Some(t) = timer {
            t.resolve(&mut encoder);
        }
        self.queue.submit([encoder.finish()]);
        if let Some(t) = timer {
            t.start_reading();
        }
    }

    /// Lets finished work report back without waiting.
    pub fn poll(&self) {
        // Fails only if the device is lost, which the next submit reports.
        let _ = self.device.poll(wgpu::PollType::Poll);
    }

    /// Milliseconds the card spent on a recent frame, once per frame measured.
    pub fn take_frame_ms(&self) -> Option<f64> {
        self.timer.as_ref()?.take()
    }

    /// Waits until everything submitted has been drawn.
    pub fn wait(&self) {
        let _ = self.device.poll(wgpu::PollType::wait_indefinitely());
    }

    /// Reads back a block of a texture with 4 bytes per pixel.
    fn read_block(&self, texture: &wgpu::Texture, at: [u32; 2], size: [u32; 2]) -> Option<Vec<u8>> {
        let row = size[0] * 4;
        let padded = row.next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
        let buffer = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("read back"),
            size: u64::from(padded) * u64::from(size[1]),
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mut encoder = self.device.create_command_encoder(&Default::default());
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture,
                mip_level: 0,
                origin: wgpu::Origin3d {
                    x: at[0],
                    y: at[1],
                    z: 0,
                },
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(padded),
                    rows_per_image: None,
                },
            },
            wgpu::Extent3d {
                width: size[0],
                height: size[1],
                depth_or_array_layers: 1,
            },
        );
        self.queue.submit([encoder.finish()]);
        buffer.map_async(wgpu::MapMode::Read, .., |_| ());
        self.wait();
        let mapped = buffer.get_mapped_range(..).ok()?;
        let rows = mapped.chunks(padded as usize);
        Some(rows.flat_map(|r| &r[..row as usize]).copied().collect())
    }

    /// Size and RGBA pixels of the finished picture.
    pub fn read_picture(&self) -> Option<([u32; 2], Vec<u8>)> {
        let t = self.targets.as_ref()?;
        Some((t.size, self.read_block(&t.finished, [0, 0], t.size)?))
    }

    /// Distances along the view direction in a square of `2 * reach + 1`
    /// pixels around a pixel. Nothing there is infinity.
    pub fn read_ranges(&self, px: [u32; 2], reach: u32) -> Vec<f32> {
        let Some(t) = &self.targets else {
            return Vec::new();
        };
        if px[0] >= t.size[0] || px[1] >= t.size[1] {
            return Vec::new();
        }
        let at = px.map(|v| v.saturating_sub(reach));
        let size = [0, 1].map(|i| (px[i] + reach + 1).min(t.size[i]) - at[i]);
        let bytes = self.read_block(&t.range, at, size).unwrap_or_default();
        let ranges = bytes.as_chunks().0.iter().map(|b| f32::from_le_bytes(*b));
        ranges
            .map(|r| if r > 0.0 { r } else { f32::INFINITY })
            .collect()
    }
}

fn attachment(view: &wgpu::TextureView) -> wgpu::RenderPassColorAttachment<'_> {
    wgpu::RenderPassColorAttachment {
        view,
        depth_slice: None,
        resolve_target: None,
        ops: wgpu::Operations {
            load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
            store: wgpu::StoreOp::Store,
        },
    }
}

/// Unit cylinder: cross-section on the unit circle, length from 0 to 1.
fn round_mesh() -> Vec<[f32; 6]> {
    let at = |i: usize| (i as f32 / ROUND_SIDES as f32 * std::f32::consts::TAU).sin_cos();
    let mut out = Vec::new();
    for i in 0..ROUND_SIDES {
        let ((s0, c0), (s1, c1)) = (at(i), at(i + 1));
        let side = |s: f32, c: f32, z: f32| [c, s, z, c, s, 0.0];
        let (a, b) = (side(s0, c0, 0.0), side(s1, c1, 0.0));
        let (d, e) = (side(s0, c0, 1.0), side(s1, c1, 1.0));
        out.extend([a, b, d, d, b, e]);
        for (z, n) in [(0.0, -1.0), (1.0, 1.0)] {
            out.extend([
                [0.0, 0.0, z, 0.0, 0.0, n],
                [c0, s0, z, 0.0, 0.0, n],
                [c1, s1, z, 0.0, 0.0, n],
            ]);
        }
    }
    out
}

/// Box with a cross-section from -1 to 1 and a length from 0 to 1.
fn square_mesh() -> Vec<[f32; 6]> {
    let mut out = Vec::new();
    for axis in 0..3 {
        for sign in [-1.0f32, 1.0] {
            let corner = |u: f32, v: f32| {
                let mut p = [0.0f32; 3];
                p[axis] = sign;
                p[(axis + 1) % 3] = u;
                p[(axis + 2) % 3] = v;
                let mut n = [0.0f32; 3];
                n[axis] = sign;
                [p[0], p[1], (p[2] + 1.0) / 2.0, n[0], n[1], n[2]]
            };
            let (a, b) = (corner(-1.0, -1.0), corner(1.0, -1.0));
            let (c, d) = (corner(-1.0, 1.0), corner(1.0, 1.0));
            out.extend([a, b, c, c, b, d]);
        }
    }
    out
}

/// Measures how long the card works on a frame.
struct Timer {
    queries: wgpu::QuerySet,
    resolved: wgpu::Buffer,
    readable: wgpu::Buffer,
    /// 0 free, 1 being read, 2 ready.
    state: Arc<AtomicU8>,
    ns_per_tick: f64,
}

impl Timer {
    fn new(device: &wgpu::Device, queue: &wgpu::Queue) -> Option<Self> {
        if !device.features().contains(wgpu::Features::TIMESTAMP_QUERY) {
            return None;
        }
        let buffer = |label, usage| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size: 16,
                usage,
                mapped_at_creation: false,
            })
        };
        let copy = (wgpu::BufferUsages::COPY_SRC, wgpu::BufferUsages::COPY_DST);
        Some(Self {
            queries: device.create_query_set(&wgpu::QuerySetDescriptor {
                label: Some("frame time"),
                ty: wgpu::QueryType::Timestamp,
                count: 2,
            }),
            resolved: buffer("ticks", wgpu::BufferUsages::QUERY_RESOLVE | copy.0),
            readable: buffer("readable ticks", wgpu::BufferUsages::MAP_READ | copy.1),
            state: Arc::default(),
            ns_per_tick: f64::from(queue.get_timestamp_period()),
        })
    }

    fn is_free(&self) -> bool {
        self.state.load(Ordering::Acquire) == 0
    }

    fn writes(&self, begin: Option<u32>, end: Option<u32>) -> wgpu::RenderPassTimestampWrites<'_> {
        wgpu::RenderPassTimestampWrites {
            query_set: &self.queries,
            beginning_of_pass_write_index: begin,
            end_of_pass_write_index: end,
        }
    }

    fn resolve(&self, encoder: &mut wgpu::CommandEncoder) {
        encoder.resolve_query_set(&self.queries, 0..2, &self.resolved, 0);
        encoder.copy_buffer_to_buffer(&self.resolved, 0, &self.readable, 0, 16);
    }

    fn start_reading(&self) {
        self.state.store(1, Ordering::Release);
        let state = self.state.clone();
        self.readable
            .map_async(wgpu::MapMode::Read, .., move |done| {
                state.store(if done.is_ok() { 2 } else { 0 }, Ordering::Release);
            });
    }

    fn take(&self) -> Option<f64> {
        if self.state.load(Ordering::Acquire) != 2 {
            return None;
        }
        let ticks = {
            let mapped = self.readable.get_mapped_range(..).ok()?;
            let (begin, end) = mapped.split_at(8);
            let read = |b: &[u8]| Some(u64::from_le_bytes(b.try_into().ok()?));
            read(end)?.checked_sub(read(begin)?)
        };
        self.readable.unmap();
        self.state.store(0, Ordering::Release);
        Some(ticks? as f64 * self.ns_per_tick / 1e6)
    }
}
