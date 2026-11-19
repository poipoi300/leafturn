//! An offscreen wgpu pass that renders a transformed source level into a
//! viewport-sized BGRA image and reads it back (escape-ladder rung 3).
//!
//! The pass mirrors the CPU reference compositor: every output pixel centre
//! is inverse-mapped into the source, and bilinear taps are premultiplied in
//! linear light (the sRGB source decodes them) before they are interpolated
//! and composited over a premultiplied background. Readbacks go through a
//! ring of mapped buffers so a caller can keep passes in flight.

use std::sync::mpsc;
use std::time::{Duration, Instant};

use lt_raster::compose::{Composition, Filter};
use lt_raster::image::Bgra8Image;
use lt_raster::srgb;

/// The format of sources and targets: BGRA like GPUI sprites, sRGB-encoded.
const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Bgra8UnormSrgb;
/// Readback buffers kept in flight.
const RING: usize = 3;
const WAIT: Duration = Duration::from_secs(30);

/// Why the offscreen pass could not run.
#[derive(Debug)]
pub enum FxError {
    /// No adapter matched the request.
    NoAdapter(String),
    /// The device could not be created.
    Device(wgpu::RequestDeviceError),
    /// The image exceeds the device's texture size limit.
    TooLarge {
        /// Requested width.
        width: u32,
        /// Requested height.
        height: u32,
        /// The device's limit per side.
        limit: u32,
    },
    /// Waiting for the GPU failed.
    Poll(wgpu::PollError),
    /// Mapping the readback buffer failed.
    Map(String),
    /// Every readback slot holds a pass; finish the oldest first.
    RingFull,
    /// The ticket is not the oldest pending pass, or was already finished.
    OutOfOrder,
    /// The output size cannot change while passes are pending.
    TargetBusy,
}

impl std::fmt::Display for FxError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoAdapter(why) => write!(f, "no GPU adapter: {why}"),
            Self::Device(error) => write!(f, "device creation failed: {error}"),
            Self::TooLarge {
                width,
                height,
                limit,
            } => {
                write!(f, "{width}×{height} exceeds the {limit} px texture limit")
            }
            Self::Poll(error) => write!(f, "waiting for the GPU failed: {error}"),
            Self::Map(error) => write!(f, "mapping the readback failed: {error}"),
            Self::RingFull => write!(f, "all {RING} readback slots are pending"),
            Self::OutOfOrder => write!(f, "the ticket is not the oldest pending pass"),
            Self::TargetBusy => write!(f, "the output size cannot change while passes are pending"),
        }
    }
}

impl std::error::Error for FxError {}

/// The adapter a pass runs on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GpuInfo {
    /// Adapter name.
    pub name: String,
    /// Graphics API.
    pub backend: String,
    /// Driver name and version.
    pub driver: String,
    /// Integrated, discrete, virtual or CPU.
    pub device_type: String,
    /// PCI device id.
    pub device_id: u32,
}

/// Where one pass spent its time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PassTiming {
    /// CPU time to write uniforms, encode and submit.
    pub encode: Duration,
    /// GPU execution of the render pass, when timestamps are supported.
    pub gpu: Option<Duration>,
    /// From submission until the pixels sit in the caller's image.
    pub readback: Duration,
}

/// A source level uploaded to the GPU.
#[derive(Debug)]
pub struct Source {
    width: u32,
    height: u32,
    bind_group: wgpu::BindGroup,
}

/// A submitted pass waiting to be read back.
#[derive(Debug, PartialEq, Eq)]
#[must_use = "a submitted pass holds a readback slot until finished"]
pub struct Ticket {
    slot: usize,
    serial: u64,
}

struct Target {
    texture: wgpu::Texture,
    view: wgpu::TextureView,
    width: u32,
    height: u32,
    padded_row: u32,
}

struct Slot {
    pixels: wgpu::Buffer,
    stamps: Option<(wgpu::Buffer, wgpu::Buffer)>,
    pending: Option<Pending>,
}

struct Pending {
    serial: u64,
    submitted: Instant,
    encode: Duration,
    submission: wgpu::SubmissionIndex,
    mapped: mpsc::Receiver<Result<(), wgpu::BufferAsyncError>>,
    stamps_mapped: Option<mpsc::Receiver<Result<(), wgpu::BufferAsyncError>>>,
}

/// An offscreen compositor on one GPU.
pub struct Offscreen {
    device: wgpu::Device,
    queue: wgpu::Queue,
    info: GpuInfo,
    layout: wgpu::BindGroupLayout,
    params: wgpu::Buffer,
    bilinear: wgpu::RenderPipeline,
    nearest: wgpu::RenderPipeline,
    queries: Option<wgpu::QuerySet>,
    target: Option<Target>,
    slots: Vec<Slot>,
    next_serial: u64,
    oldest_serial: u64,
}

impl Offscreen {
    /// Opens a device on the adapter with PCI `device_id`, or on the first
    /// hardware adapter (discrete, then integrated, then any) when `None`.
    ///
    /// # Errors
    ///
    /// Fails when no adapter matches or the device cannot be created.
    pub fn new(device_id: Option<u32>) -> Result<Self, FxError> {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
            backends: wgpu::Backends::all(),
            flags: wgpu::InstanceFlags::default(),
            backend_options: wgpu::BackendOptions::default(),
            memory_budget_thresholds: wgpu::MemoryBudgetThresholds::default(),
            display: None,
        });
        let mut adapters = pollster::block_on(instance.enumerate_adapters(wgpu::Backends::all()));
        adapters.sort_by_key(|adapter| {
            let info = adapter.get_info();
            let kind = match info.device_type {
                wgpu::DeviceType::DiscreteGpu => 0,
                wgpu::DeviceType::IntegratedGpu => 1,
                wgpu::DeviceType::VirtualGpu => 2,
                wgpu::DeviceType::Cpu => 3,
                wgpu::DeviceType::Other => 4,
            };
            // Prefer the native API over GL for the same device; the backend
            // and PCI id break remaining ties so the choice is deterministic.
            (
                kind,
                info.backend == wgpu::Backend::Gl,
                info.backend as u8,
                info.device,
            )
        });
        let adapter = adapters
            .into_iter()
            .find(|adapter| device_id.is_none_or(|id| adapter.get_info().device == id))
            .ok_or_else(|| {
                FxError::NoAdapter(device_id.map_or_else(
                    || "none enumerated".to_owned(),
                    |id| format!("PCI device {id:#06x} not found"),
                ))
            })?;
        let info = adapter.get_info();
        let timestamps = adapter.features().contains(wgpu::Features::TIMESTAMP_QUERY);
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("lt-fx"),
            required_features: if timestamps {
                wgpu::Features::TIMESTAMP_QUERY
            } else {
                wgpu::Features::empty()
            },
            required_limits: wgpu::Limits::downlevel_defaults().using_resolution(adapter.limits()),
            memory_hints: wgpu::MemoryHints::Performance,
            trace: wgpu::Trace::Off,
            experimental_features: wgpu::ExperimentalFeatures::disabled(),
        }))
        .map_err(FxError::Device)?;
        let module = device.create_shader_module(wgpu::include_wgsl!("offscreen.wgsl"));
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("lt-fx source"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: false },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("lt-fx"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let pipeline = |entry: &str| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(entry),
                layout: Some(&pipeline_layout),
                vertex: wgpu::VertexState {
                    module: &module,
                    entry_point: Some("vs_fullscreen"),
                    buffers: &[],
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                },
                fragment: Some(wgpu::FragmentState {
                    module: &module,
                    entry_point: Some(entry),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: FORMAT,
                        blend: None,
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                }),
                primitive: wgpu::PrimitiveState::default(),
                depth_stencil: None,
                multisample: wgpu::MultisampleState::default(),
                multiview_mask: None,
                cache: None,
            })
        };
        let bilinear = pipeline("fs_bilinear");
        let nearest = pipeline("fs_nearest");
        let params = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("lt-fx params"),
            size: 48,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let queries = timestamps.then(|| {
            device.create_query_set(&wgpu::QuerySetDescriptor {
                label: Some("lt-fx pass"),
                ty: wgpu::QueryType::Timestamp,
                count: 2,
            })
        });
        Ok(Self {
            info: GpuInfo {
                name: info.name.clone(),
                backend: format!("{:?}", info.backend),
                driver: format!("{} {}", info.driver, info.driver_info),
                device_type: format!("{:?}", info.device_type),
                device_id: info.device,
            },
            device,
            queue,
            layout,
            params,
            bilinear,
            nearest,
            queries,
            target: None,
            slots: Vec::new(),
            next_serial: 0,
            oldest_serial: 0,
        })
    }

    /// The adapter in use.
    #[must_use]
    pub const fn info(&self) -> &GpuInfo {
        &self.info
    }

    /// Whether passes report GPU execution time.
    #[must_use]
    pub const fn has_timestamps(&self) -> bool {
        self.queries.is_some()
    }

    /// Uploads one source level.
    ///
    /// # Errors
    ///
    /// Fails when the image exceeds the device's texture size.
    pub fn upload(&self, image: &Bgra8Image) -> Result<Source, FxError> {
        let (width, height) = (image.width(), image.height());
        self.check_size(width, height)?;
        let texture = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("lt-fx source"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: FORMAT,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        self.queue.write_texture(
            texture.as_image_copy(),
            image.as_bytes(),
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(width * 4),
                rows_per_image: Some(height),
            },
            texture.size(),
        );
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let bind_group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("lt-fx source"),
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: self.params.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&view),
                },
            ],
        });
        Ok(Source {
            width,
            height,
            bind_group,
        })
    }

    /// Renders and reads back one pass, waiting for it.
    ///
    /// # Errors
    ///
    /// Fails when the output exceeds the texture limit or the GPU fails.
    pub fn render(
        &mut self,
        source: &Source,
        job: &Composition,
        out: &mut Bgra8Image,
    ) -> Result<PassTiming, FxError> {
        let ticket = self.submit(source, job, out.width(), out.height())?;
        self.finish(&ticket, out)
    }

    /// Encodes and submits a pass into the next free readback slot. Up to
    /// three passes may be in flight; finish them in submission order.
    ///
    /// # Errors
    ///
    /// Fails when the output exceeds the texture limit, all slots are
    /// pending, or waiting for the GPU fails.
    pub fn submit(
        &mut self,
        source: &Source,
        job: &Composition,
        width: u32,
        height: u32,
    ) -> Result<Ticket, FxError> {
        let started = Instant::now();
        self.ensure_target(width, height)?;
        let slot = usize::try_from(self.next_serial % RING as u64).expect("ring index fits usize");
        if self.slots.get(slot).is_some_and(|s| s.pending.is_some()) {
            return Err(FxError::RingFull);
        }
        self.queue
            .write_buffer(&self.params, 0, &params_bytes(source, job));
        let target = self.target.as_ref().expect("ensured above");
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("lt-fx"),
            });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("lt-fx pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &target.view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                        store: wgpu::StoreOp::Store,
                    },
                    depth_slice: None,
                })],
                depth_stencil_attachment: None,
                timestamp_writes: self.queries.as_ref().map(|query_set| {
                    wgpu::RenderPassTimestampWrites {
                        query_set,
                        beginning_of_pass_write_index: Some(0),
                        end_of_pass_write_index: Some(1),
                    }
                }),
                ..Default::default()
            });
            pass.set_pipeline(match job.filter {
                Filter::Bilinear => &self.bilinear,
                Filter::Nearest => &self.nearest,
            });
            pass.set_bind_group(0, &source.bind_group, &[]);
            pass.draw(0..3, 0..1);
        }
        let buffer_size = u64::from(target.padded_row) * u64::from(target.height);
        while self.slots.len() <= slot {
            self.slots.push(Slot {
                pixels: self.device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("lt-fx readback"),
                    size: buffer_size,
                    usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                    mapped_at_creation: false,
                }),
                stamps: self.queries.as_ref().map(|_| {
                    let buffer = |usage| {
                        self.device.create_buffer(&wgpu::BufferDescriptor {
                            label: Some("lt-fx timestamps"),
                            size: 16,
                            usage,
                            mapped_at_creation: false,
                        })
                    };
                    (
                        buffer(wgpu::BufferUsages::QUERY_RESOLVE | wgpu::BufferUsages::COPY_SRC),
                        buffer(wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ),
                    )
                }),
                pending: None,
            });
        }
        let entry = &self.slots[slot];
        encoder.copy_texture_to_buffer(
            target.texture.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &entry.pixels,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(target.padded_row),
                    rows_per_image: Some(target.height),
                },
            },
            target.texture.size(),
        );
        if let (Some(query_set), Some((resolve, read))) = (&self.queries, &entry.stamps) {
            encoder.resolve_query_set(query_set, 0..2, resolve, 0);
            encoder.copy_buffer_to_buffer(resolve, 0, read, 0, 16);
        }
        let submission = self.queue.submit([encoder.finish()]);
        let submitted = Instant::now();
        let mapped = map(&entry.pixels);
        let stamps_mapped = entry.stamps.as_ref().map(|(_, read)| map(read));
        let serial = self.next_serial;
        self.next_serial += 1;
        self.slots[slot].pending = Some(Pending {
            serial,
            submitted,
            encode: submitted - started,
            submission,
            mapped,
            stamps_mapped,
        });
        Ok(Ticket { slot, serial })
    }

    /// Waits for a submitted pass and copies its pixels into `out`. A ticket
    /// refused as out of order, or whose GPU poll failed, stays pending and
    /// can be finished again. A mapping failure is final: its callbacks have
    /// already been consumed, so the pass and every later one stay pending.
    ///
    /// # Errors
    ///
    /// Fails for a ticket that is not the oldest pending pass, or when the
    /// GPU or the mapping fails.
    ///
    /// # Panics
    ///
    /// Panics when `out` differs in size from the submitted pass.
    pub fn finish(&mut self, ticket: &Ticket, out: &mut Bgra8Image) -> Result<PassTiming, FxError> {
        if ticket.serial != self.oldest_serial {
            return Err(FxError::OutOfOrder);
        }
        let pending = self.slots[ticket.slot]
            .pending
            .as_ref()
            .filter(|pending| pending.serial == ticket.serial)
            .ok_or(FxError::OutOfOrder)?;
        let target = self.target.as_ref().expect("a pass was submitted");
        assert_eq!(
            (out.width(), out.height()),
            (target.width, target.height),
            "output size changed"
        );
        self.device
            .poll(wgpu::PollType::Wait {
                submission_index: Some(pending.submission.clone()),
                timeout: Some(WAIT),
            })
            .map_err(FxError::Poll)?;
        let received = |receiver: &mpsc::Receiver<Result<(), wgpu::BufferAsyncError>>| {
            receiver
                .recv_timeout(WAIT)
                .map_err(|error| FxError::Map(error.to_string()))?
                .map_err(|error| FxError::Map(error.to_string()))
        };
        received(&pending.mapped)?;
        let slot = &self.slots[ticket.slot];
        {
            let mapped = slot
                .pixels
                .slice(..)
                .get_mapped_range()
                .map_err(|error| FxError::Map(error.to_string()))?;
            let row = usize::try_from(target.width * 4).expect("row fits usize");
            let padded = usize::try_from(target.padded_row).expect("row fits usize");
            for (dst, src) in out
                .as_bytes_mut()
                .chunks_exact_mut(row)
                .zip(mapped.chunks_exact(padded))
            {
                dst.copy_from_slice(&src[..row]);
            }
        }
        slot.pixels.unmap();
        let readback = pending.submitted.elapsed();
        let gpu = match (&pending.stamps_mapped, &slot.stamps) {
            (Some(receiver), Some((_, read))) => {
                received(receiver)?;
                let elapsed = {
                    let bytes = read
                        .slice(..)
                        .get_mapped_range()
                        .map_err(|error| FxError::Map(error.to_string()))?;
                    let stamp = |at: usize| {
                        u64::from_le_bytes(bytes[at..at + 8].try_into().expect("8 bytes"))
                    };
                    stamp(8)
                        .checked_sub(stamp(0))
                        .expect("the pass ends after it begins")
                };
                read.unmap();
                // Nanoseconds per tick is a small positive float.
                #[allow(
                    clippy::cast_precision_loss,
                    clippy::cast_possible_truncation,
                    clippy::cast_sign_loss
                )]
                let nanos = (elapsed as f64 * f64::from(self.queue.get_timestamp_period())) as u64;
                Some(Duration::from_nanos(nanos))
            }
            _ => None,
        };
        let encode = pending.encode;
        self.slots[ticket.slot].pending = None;
        self.oldest_serial += 1;
        Ok(PassTiming {
            encode,
            gpu,
            readback,
        })
    }

    fn check_size(&self, width: u32, height: u32) -> Result<(), FxError> {
        let limit = self.device.limits().max_texture_dimension_2d;
        if width == 0 || height == 0 || width > limit || height > limit {
            return Err(FxError::TooLarge {
                width,
                height,
                limit,
            });
        }
        Ok(())
    }

    fn ensure_target(&mut self, width: u32, height: u32) -> Result<(), FxError> {
        if self
            .target
            .as_ref()
            .is_some_and(|t| (t.width, t.height) == (width, height))
        {
            return Ok(());
        }
        if self.slots.iter().any(|slot| slot.pending.is_some()) {
            return Err(FxError::TargetBusy);
        }
        self.check_size(width, height)?;
        let texture = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("lt-fx target"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        self.target = Some(Target {
            texture,
            view,
            width,
            height,
            padded_row: (width * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT),
        });
        self.slots.clear();
        Ok(())
    }
}

fn map(buffer: &wgpu::Buffer) -> mpsc::Receiver<Result<(), wgpu::BufferAsyncError>> {
    let (sender, receiver) = mpsc::channel();
    buffer
        .slice(..)
        .map_async(wgpu::MapMode::Read, move |result| {
            // The receiver outlives the map unless the pass was abandoned.
            let _ = sender.send(result);
        });
    receiver
}

#[allow(clippy::cast_possible_truncation)] // The shader works in f32.
fn params_bytes(source: &Source, job: &Composition) -> Vec<u8> {
    let m = job.device_to_level;
    // The background is premultiplied linear light, alpha included.
    let alpha = f32::from(job.background[3]) / 255.0;
    let channel = |code: u8| srgb::decode(code) * alpha;
    let values: [f32; 12] = [
        m.a as f32,
        m.b as f32,
        m.c as f32,
        m.d as f32,
        m.e as f32,
        m.f as f32,
        // Texel counts below 2^24 are exact in f32.
        source.width as f32,
        source.height as f32,
        // The target is BGRA, but shader colours are RGBA: swap B and R.
        channel(job.background[2]),
        channel(job.background[1]),
        channel(job.background[0]),
        alpha,
    ];
    values.iter().flat_map(|v| v.to_le_bytes()).collect()
}
