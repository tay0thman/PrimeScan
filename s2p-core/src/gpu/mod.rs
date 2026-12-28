//! Work on the graphics card. The processor reads the files and says what to
//! do; the card goes through the points.
//!
//! Every search that runs here also exists for the processor. It takes over if
//! there is no suitable card, or if the card gives up on the way.

pub(crate) mod flats;
pub(crate) mod grid;
pub(crate) mod strands;
pub(crate) mod tubes;

use crate::error::{Error, Result};
use crate::ingest::IngestOptions;
use crate::progress::Progress;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

/// Memory that groups of threads share in the largest search.
const SHARED_BYTES: u32 = 30 << 10;
/// Largest piece of memory the searches need.
const LARGEST_BYTES: u64 = 512 << 20;

/// The graphics card.
pub(crate) struct Card {
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    pub name: String,
    checked: bool,
    /// Searches share its memory, so there is one at a time.
    busy: Mutex<()>,
    kernels: Mutex<HashMap<&'static str, Arc<[wgpu::ComputePipeline]>>>,
    /// What went wrong first since the last check.
    failure: Arc<Mutex<Option<String>>>,
}

/// The card to work with, unless it is switched off or there is none. The
/// variable `S2P_GPU=off` switches it off everywhere.
pub(crate) fn card(options: &IngestOptions) -> Option<&'static Card> {
    static CARD: OnceLock<Option<Card>> = OnceLock::new();
    if !options.gpu {
        return None;
    }
    CARD.get_or_init(|| (!setting("off")).then(open).flatten())
        .as_ref()
}

fn setting(value: &str) -> bool {
    std::env::var("S2P_GPU").is_ok_and(|v| v.eq_ignore_ascii_case(value))
}

/// Name of the graphics card that searches would run on.
pub fn name(options: &IngestOptions) -> Option<&'static str> {
    card(options).map(|c| c.name.as_str())
}

/// Says in the log what does the searching.
pub fn note(options: &IngestOptions, progress: &Progress) {
    progress.note(match name(options) {
        Some(card) => format!("Searching on the graphics card: {card}"),
        None if !options.gpu || setting("off") => {
            "Searching on the processor, as the graphics card is switched off".into()
        }
        None => "Searching on the processor, as no graphics card here is suited".into(),
    });
}

fn open() -> Option<Card> {
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
        backends: wgpu::Backends::from_env().unwrap_or(wgpu::Backends::PRIMARY),
        flags: wgpu::InstanceFlags::empty().with_env(),
        backend_options: wgpu::BackendOptions::from_env_or_default(),
        memory_budget_thresholds: wgpu::MemoryBudgetThresholds::default(),
        display: None,
    });
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::HighPerformance,
        ..Default::default()
    }))
    .ok()?;
    let info = adapter.get_info();
    let limits = adapter.limits();
    let suits = info.device_type != wgpu::DeviceType::Cpu
        && limits.max_compute_workgroup_storage_size >= SHARED_BYTES
        && limits.max_storage_buffer_binding_size >= LARGEST_BYTES
        && limits.max_buffer_size >= LARGEST_BYTES
        && limits.max_storage_buffers_per_shader_stage >= 10;
    if !suits {
        return None;
    }
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("PrimeScan"),
        required_features: wgpu::Features::empty(),
        required_limits: limits,
        ..Default::default()
    }))
    .ok()?;
    let failure = Arc::new(Mutex::new(None));
    let first = failure.clone();
    device.on_uncaptured_error(Arc::new(move |e: wgpu::Error| {
        let mut first = first.lock().unwrap_or_else(|e| e.into_inner());
        first.get_or_insert(e.to_string());
    }));
    Some(Card {
        device,
        queue,
        name: info.name,
        checked: setting("check"),
        busy: Mutex::new(()),
        kernels: Mutex::default(),
        failure,
    })
}

impl Card {
    /// Fails if anything went wrong since the last call.
    pub fn check(&self) -> Result<()> {
        let mut failure = self.failure.lock().unwrap_or_else(|e| e.into_inner());
        match failure.take() {
            Some(e) => Err(Error::Input(format!("the graphics card gave up: {e}"))),
            None => Ok(()),
        }
    }

    /// Waits until no other search uses the card.
    pub fn alone(&self) -> MutexGuard<'_, ()> {
        self.busy.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The steps of a shader, ready to run. They are prepared once.
    pub fn steps(
        &self,
        name: &'static str,
        text: &str,
        steps: impl Iterator<Item = &'static str>,
    ) -> Arc<[wgpu::ComputePipeline]> {
        let mut kernels = self.kernels.lock().unwrap_or_else(|e| e.into_inner());
        let new = || {
            let text = format!("{}\n{text}", include_str!("common.wgsl"));
            let module = self.shader(name, &text);
            steps.map(|s| self.kernel(&module, s)).collect()
        };
        kernels.entry(name).or_insert_with(new).clone()
    }

    fn shader(&self, name: &str, text: &str) -> wgpu::ShaderModule {
        let descriptor = wgpu::ShaderModuleDescriptor {
            label: Some(name),
            source: wgpu::ShaderSource::Wgsl(text.into()),
        };
        // Limits on loops and places in memory make the searches many times
        // slower. With `S2P_GPU=check` they are on, to see that they are not
        // needed.
        let on = self.checked;
        let checks = wgpu::ShaderRuntimeChecks {
            force_loop_bounding: on,
            bounds_checks: on,
            ..wgpu::ShaderRuntimeChecks::checked()
        };
        // SAFETY: every loop in the shaders of this program ends, and they
        // compare each place that comes from the data with the size of the
        // memory it is in.
        unsafe { self.device.create_shader_module_trusted(descriptor, checks) }
    }

    fn kernel(&self, module: &wgpu::ShaderModule, entry: &str) -> wgpu::ComputePipeline {
        self.device
            .create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some(entry),
                layout: None,
                module,
                entry_point: Some(entry),
                compilation_options: wgpu::PipelineCompilationOptions {
                    // The shaders count on it.
                    zero_initialize_workgroup_memory: true,
                    ..Default::default()
                },
                cache: None,
            })
    }

    /// Memory on the card that shaders write and read.
    pub fn storage(&self, name: &str, bytes: u64, more: wgpu::BufferUsages) -> wgpu::Buffer {
        self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some(name),
            size: bytes.next_multiple_of(4).max(16),
            usage: wgpu::BufferUsages::STORAGE | more,
            mapped_at_creation: false,
        })
    }

    pub fn uniform(&self, name: &str, bytes: u64) -> wgpu::Buffer {
        self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some(name),
            size: bytes.next_multiple_of(16),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        })
    }

    /// Memory that results are copied to, for the processor to read.
    pub fn results(&self, name: &str, bytes: u64) -> wgpu::Buffer {
        self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some(name),
            size: bytes.next_multiple_of(4).max(16),
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        })
    }

    pub fn bind(
        &self,
        kernel: &wgpu::ComputePipeline,
        group: u32,
        buffers: &[(u32, &wgpu::Buffer)],
    ) -> wgpu::BindGroup {
        let entries: Vec<wgpu::BindGroupEntry> = buffers
            .iter()
            .map(|(binding, buffer)| wgpu::BindGroupEntry {
                binding: *binding,
                resource: buffer.as_entire_binding(),
            })
            .collect();
        self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &kernel.get_bind_group_layout(group),
            entries: &entries,
        })
    }

    /// Waits for the work handed in until now, and reads the first bytes of a
    /// buffer.
    pub fn read(&self, buffer: &wgpu::Buffer, bytes: u64) -> Result<Vec<u8>> {
        let gone = |e: String| Error::Input(format!("the graphics card gave up: {e}"));
        if bytes == 0 {
            return self.check().map(|()| vec![]);
        }
        let slice = buffer.slice(..bytes);
        let (send, receive) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |r| {
            // Nobody listens any more after a failure.
            let _ = send.send(r);
        });
        self.device
            .poll(wgpu::PollType::wait_indefinitely())
            .map_err(|e| gone(e.to_string()))?;
        self.check()?;
        match receive.try_recv() {
            Ok(Ok(())) => {}
            _ => return Err(gone("it did not answer".into())),
        }
        let out = slice
            .get_mapped_range()
            .map_err(|e| gone(e.to_string()))?
            .to_vec();
        buffer.unmap();
        Ok(out)
    }
}

/// Groups to start for `n`, in rows of the largest number that is allowed.
pub(crate) fn rows(n: u32) -> [u32; 2] {
    const MOST: u32 = 65_535;
    [n.min(MOST), n.div_ceil(MOST)]
}
