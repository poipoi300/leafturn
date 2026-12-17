//! Offscreen wgpu draw of the same triangles the CPU rasterizer shades.
//!
//! The instance is created with `display: None` and the target is a texture.
//! Nothing here opens a window. When no adapter is enumerated the caller uses
//! the CPU rasterizer.

use std::sync::mpsc;
use std::time::Duration;

use lt_format_api::scene::scene_viewport_fits;
use lt_format_api::{Limit, ProviderError};
use wgpu::util::DeviceExt;

use crate::parse::{Scene, Triangle};
use crate::raster::{self, BACKGROUND, Camera};

const WAIT: Duration = Duration::from_secs(5);

/// A device that can draw one scene into an RGBA or BGRA buffer.
pub struct Gpu {
    device: wgpu::Device,
    queue: wgpu::Queue,
    pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
}

impl Gpu {
    /// Opens the first adapter `backends` enumerates.
    ///
    /// `Backends::empty()` is the no-adapter path and returns `None`.
    #[must_use]
    pub fn open_with(backends: wgpu::Backends) -> Option<Self> {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
            backends,
            flags: wgpu::InstanceFlags::default(),
            backend_options: wgpu::BackendOptions::default(),
            memory_budget_thresholds: wgpu::MemoryBudgetThresholds::default(),
            display: None,
        });
        let adapter = pollster::block_on(instance.enumerate_adapters(backends))
            .into_iter()
            .next()?;
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("lt-scene"),
            required_features: wgpu::Features::empty(),
            required_limits: wgpu::Limits::downlevel_defaults(),
            memory_hints: wgpu::MemoryHints::MemoryUsage,
            trace: wgpu::Trace::Off,
            experimental_features: wgpu::ExperimentalFeatures::disabled(),
        }))
        .ok()?;
        let module = device.create_shader_module(wgpu::include_wgsl!("gpu.wgsl"));
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("lt-scene"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("lt-scene"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("lt-scene"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &module,
                entry_point: Some("vs_main"),
                buffers: &[Some(wgpu::VertexBufferLayout {
                    array_stride: 36,
                    step_mode: wgpu::VertexStepMode::Vertex,
                    attributes: &[
                        wgpu::VertexAttribute {
                            format: wgpu::VertexFormat::Float32x3,
                            offset: 0,
                            shader_location: 0,
                        },
                        wgpu::VertexAttribute {
                            format: wgpu::VertexFormat::Float32x3,
                            offset: 12,
                            shader_location: 1,
                        },
                        wgpu::VertexAttribute {
                            format: wgpu::VertexFormat::Float32x3,
                            offset: 24,
                            shader_location: 2,
                        },
                    ],
                })],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            },
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                cull_mode: None,
                ..wgpu::PrimitiveState::default()
            },
            depth_stencil: Some(wgpu::DepthStencilState {
                format: wgpu::TextureFormat::Depth32Float,
                depth_write_enabled: Some(true),
                depth_compare: Some(wgpu::CompareFunction::Less),
                stencil: wgpu::StencilState::default(),
                bias: wgpu::DepthBiasState::default(),
            }),
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: Some("fs_main"),
                targets: &[Some(wgpu::ColorTargetState {
                    format: wgpu::TextureFormat::Rgba8Unorm,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            }),
            multiview_mask: None,
            cache: None,
        });
        Some(Self {
            device,
            queue,
            pipeline,
            layout,
        })
    }

    /// Opens any adapter the process can see.
    #[must_use]
    pub fn open() -> Option<Self> {
        Self::open_with(wgpu::Backends::all())
    }

    /// Draws `scene`. The CPU path is the fallback when this returns an error.
    ///
    /// # Errors
    ///
    /// A viewport outside the scene limit, or GPU submission, polling or readback failures.
    pub fn render(
        &self,
        scene: &Scene,
        camera: &Camera,
        width: u32,
        height: u32,
        bgra: bool,
    ) -> Result<Vec<u8>, String> {
        if !scene_viewport_fits(width, height) {
            return Err("viewport outside scene render bounds".into());
        }
        let framed = raster::frame_camera(scene, camera, width, height);
        let vertices = vertex_bytes(&scene.triangles);
        let vertex = self
            .device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("lt-scene vertices"),
                contents: &vertices,
                usage: wgpu::BufferUsages::VERTEX,
            });
        let mut uniform = [0_u8; 80];
        for (index, value) in framed.mvp.0.iter().enumerate() {
            uniform[index * 4..index * 4 + 4].copy_from_slice(&value.to_le_bytes());
        }
        for (index, value) in framed.light.iter().enumerate() {
            let start = 64 + index * 4;
            uniform[start..start + 4].copy_from_slice(&value.to_le_bytes());
        }
        let uniforms = self
            .device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("lt-scene uniforms"),
                contents: &uniform,
                usage: wgpu::BufferUsages::UNIFORM,
            });
        let bind = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("lt-scene"),
            layout: &self.layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: uniforms.as_entire_binding(),
            }],
        });
        let color = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("lt-scene color"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let depth = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("lt-scene depth"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Depth32Float,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        let padded = (width * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
        let read_bytes = u64::from(padded) * u64::from(height);
        let read = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("lt-scene readback"),
            size: read_bytes,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let view = color.create_view(&wgpu::TextureViewDescriptor::default());
        let depth_view = depth.create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("lt-scene"),
            });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("lt-scene"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: f64::from(BACKGROUND[0]) / 255.0,
                            g: f64::from(BACKGROUND[1]) / 255.0,
                            b: f64::from(BACKGROUND[2]) / 255.0,
                            a: 1.0,
                        }),
                        store: wgpu::StoreOp::Store,
                    },
                    depth_slice: None,
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &depth_view,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(1.0),
                        store: wgpu::StoreOp::Discard,
                    }),
                    stencil_ops: None,
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            let count =
                u32::try_from(scene.triangles.len() * 3).map_err(|error| error.to_string())?;
            if count > 0 {
                pass.set_pipeline(&self.pipeline);
                pass.set_bind_group(0, &bind, &[]);
                pass.set_vertex_buffer(0, vertex.slice(..));
                pass.draw(0..count, 0..1);
            }
        }
        encoder.copy_texture_to_buffer(
            color.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &read,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(padded),
                    rows_per_image: Some(height),
                },
            },
            color.size(),
        );
        let submission = self.queue.submit([encoder.finish()]);
        let (sender, receiver) = mpsc::channel();
        read.slice(..)
            .map_async(wgpu::MapMode::Read, move |result| {
                let _ = sender.send(result);
            });
        self.device
            .poll(wgpu::PollType::Wait {
                submission_index: Some(submission),
                timeout: Some(WAIT),
            })
            .map_err(|error| error.to_string())?;
        receiver
            .recv_timeout(WAIT)
            .map_err(|error| error.to_string())?
            .map_err(|error| error.to_string())?;
        let mapped = read
            .slice(..)
            .get_mapped_range()
            .map_err(|error| error.to_string())?;
        let row = (width * 4) as usize;
        let stride = padded as usize;
        let mut image = vec![0_u8; row * height as usize];
        for y in 0..height as usize {
            let source = &mapped[y * stride..y * stride + row];
            let target = &mut image[y * row..y * row + row];
            if bgra {
                for (dst, src) in target
                    .as_chunks_mut::<4>()
                    .0
                    .iter_mut()
                    .zip(source.as_chunks::<4>().0)
                {
                    *dst = [src[2], src[1], src[0], src[3]];
                }
            } else {
                target.copy_from_slice(source);
            }
        }
        drop(mapped);
        read.unmap();
        Ok(image)
    }
}

fn vertex_bytes(triangles: &[Triangle]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(triangles.len() * 3 * 36);
    for triangle in triangles {
        for position in triangle.position {
            let color = [
                f32::from(triangle.color[0]) / 255.0,
                f32::from(triangle.color[1]) / 255.0,
                f32::from(triangle.color[2]) / 255.0,
            ];
            for value in position.into_iter().chain(color).chain(triangle.normal) {
                bytes.extend(value.to_le_bytes());
            }
        }
    }
    bytes
}

/// CPU rasterizer, replaced by a live device when one opens and `LT_SCENE_CPU`
/// is unset. A failed GPU draw drops the device and stays on the CPU path.
pub struct Renderer {
    gpu: Option<Gpu>,
}

impl Renderer {
    /// Deterministic CPU rasterizer without probing GPU adapters.
    #[must_use]
    pub const fn cpu() -> Self {
        Self { gpu: None }
    }

    /// Opens a device unless `LT_SCENE_CPU` is set.
    #[must_use]
    pub fn open() -> Self {
        let gpu = if std::env::var_os("LT_SCENE_CPU").is_some() {
            None
        } else {
            Gpu::open()
        };
        Self { gpu }
    }

    /// Draws one view. GPU failures fall back to the CPU rasterizer.
    ///
    /// # Errors
    ///
    /// [`ProviderError::LimitExceeded`] with [`Limit::OutputBytes`] when the
    /// viewport is out of bounds, and with [`Limit::Deadline`] when the view
    /// would take more than [`raster::MAX_RASTER_WORK`] pixel tests: such a
    /// view is refused before drawing rather than left to outrun the host's
    /// deadline. Both renderers apply the budget, so a view does not depend on
    /// which one is open.
    pub fn render(
        &mut self,
        scene: &Scene,
        camera: &Camera,
        width: u32,
        height: u32,
        bgra: bool,
    ) -> Result<Vec<u8>, ProviderError> {
        if !scene_viewport_fits(width, height) {
            return Err(ProviderError::LimitExceeded(Limit::OutputBytes));
        }
        if raster::raster_work(scene, camera, width, height) > raster::MAX_RASTER_WORK {
            return Err(ProviderError::LimitExceeded(Limit::Deadline));
        }
        if let Some(gpu) = self.gpu.as_ref() {
            match gpu.render(scene, camera, width, height, bgra) {
                Ok(pixels) => return Ok(pixels),
                Err(_) => self.gpu = None,
            }
        }
        Ok(raster::render(scene, camera, width, height, bgra))
    }
}
