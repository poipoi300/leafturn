//! An offscreen wgpu pass that renders a transformed source level into a
//! viewport-sized BGRA image and reads it back (escape-ladder rung 3).
//!
//! The pass mirrors the CPU reference compositor: every output pixel centre
//! is inverse-mapped into the source, and bilinear taps are premultiplied in
//! linear light (the sRGB source decodes them) before they are interpolated
//! and composited over a premultiplied background. Readbacks go through a
//! ring of mapped buffers so a caller can keep passes in flight.

use std::time::Instant;

use lt_raster::compose::{Composition, Filter};
use lt_raster::image::Bgra8Image;
use lt_raster::srgb;

pub use crate::gpu::{FxError, GpuInfo, PassTiming, Ticket};
use crate::gpu::{Gpu, Readback};

/// The format of sources and targets: BGRA like GPUI sprites, sRGB-encoded.
const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Bgra8UnormSrgb;

/// A source level uploaded to the GPU.
#[derive(Debug)]
pub struct Source {
    width: u32,
    height: u32,
    bind_group: wgpu::BindGroup,
}

struct Target {
    texture: wgpu::Texture,
    view: wgpu::TextureView,
}

/// An offscreen compositor on one GPU.
pub struct Offscreen {
    gpu: Gpu,
    layout: wgpu::BindGroupLayout,
    params: wgpu::Buffer,
    bilinear: wgpu::RenderPipeline,
    nearest: wgpu::RenderPipeline,
    queries: Option<wgpu::QuerySet>,
    target: Option<Target>,
    readback: Readback,
}

impl Offscreen {
    /// Opens a device on the adapter with PCI `device_id`, or on the first
    /// hardware adapter (discrete, then integrated, then any) when `None`.
    ///
    /// # Errors
    ///
    /// Fails when no adapter matches or the device cannot be created.
    pub fn new(device_id: Option<u32>) -> Result<Self, FxError> {
        let gpu = Gpu::open(device_id, "lt-fx")?;
        let device = &gpu.device;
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
        let queries = gpu.query_set("lt-fx pass");
        let readback = Readback::new(gpu.timestamps);
        Ok(Self {
            gpu,
            layout,
            params,
            bilinear,
            nearest,
            queries,
            target: None,
            readback,
        })
    }

    /// The adapter in use.
    #[must_use]
    pub const fn info(&self) -> &GpuInfo {
        &self.gpu.info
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
        self.gpu.check_size(width, height)?;
        let texture = self.gpu.device.create_texture(&wgpu::TextureDescriptor {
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
        self.gpu.queue.write_texture(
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
        let bind_group = self
            .gpu
            .device
            .create_bind_group(&wgpu::BindGroupDescriptor {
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
    /// Fails when the output exceeds the texture limit, passes from
    /// [`Self::submit`] are pending, or the GPU fails.
    pub fn render(
        &mut self,
        source: &Source,
        job: &Composition,
        out: &mut Bgra8Image,
    ) -> Result<PassTiming, FxError> {
        self.readback.check_idle()?;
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
        let slot = self.readback.next_slot()?;
        self.gpu
            .queue
            .write_buffer(&self.params, 0, &params_bytes(source, job));
        let target = self.target.as_ref().expect("ensured above");
        let mut encoder = self
            .gpu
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
        self.readback.record(
            &self.gpu.device,
            &mut encoder,
            slot,
            &target.texture,
            self.queries.as_ref(),
        );
        let submission = self.gpu.queue.submit([encoder.finish()]);
        Ok(self
            .readback
            .submitted(slot, submission, started, self.queries.is_some()))
    }

    /// Waits for a submitted pass and copies its pixels into `out`. A ticket
    /// refused as out of order stays pending; any other failure retires the
    /// pass, and the passes after it still finish.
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
        let period = self.gpu.queue.get_timestamp_period();
        self.readback.finish(&self.gpu.device, period, ticket, out)
    }

    fn ensure_target(&mut self, width: u32, height: u32) -> Result<(), FxError> {
        if self.target.is_some() && self.readback.fits(width, height) {
            return Ok(());
        }
        self.readback.check_idle()?;
        self.gpu.check_size(width, height)?;
        self.readback.resize(width, height);
        let texture = self.gpu.device.create_texture(&wgpu::TextureDescriptor {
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
        self.target = Some(Target { texture, view });
        Ok(())
    }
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
