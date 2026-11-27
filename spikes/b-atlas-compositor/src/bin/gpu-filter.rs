//! `gpu-filter [PCI_DEVICE_ID]`: draws each filtering fixture through a real
//! GPU's linear sampler from a `Bgra8Unorm` texture into a `Bgra8Unorm`
//! target (GPUI's stock atlas) and from a `Bgra8UnormSrgb` texture into a
//! `Bgra8UnormSrgb` target (an sRGB atlas), and prints one JSON line per case
//! with the error against the exact reference and the largest difference from
//! the CPU model in `filtering`. No window or display is used.

use lt_raster::image::Bgra8Image;
use serde_json::json;
use spike_b_atlas_compositor::filtering::{Fixture, Method, Page, error};

struct Gpu {
    device: wgpu::Device,
    queue: wgpu::Queue,
    module: wgpu::ShaderModule,
    sampler: wgpu::Sampler,
    name: String,
}

impl Gpu {
    fn new(device_id: Option<u32>) -> Self {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
            backends: wgpu::Backends::VULKAN,
            flags: wgpu::InstanceFlags::default(),
            backend_options: wgpu::BackendOptions::default(),
            memory_budget_thresholds: wgpu::MemoryBudgetThresholds::default(),
            display: None,
        });
        let adapter = pollster::block_on(instance.enumerate_adapters(wgpu::Backends::VULKAN))
            .into_iter()
            .find(|adapter| {
                let info = adapter.get_info();
                info.device_type != wgpu::DeviceType::Cpu
                    && device_id.is_none_or(|id| info.device == id)
            })
            .expect("a matching hardware adapter");
        let info = adapter.get_info();
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("gpu-filter"),
            required_features: wgpu::Features::empty(),
            required_limits: wgpu::Limits::downlevel_defaults().using_resolution(adapter.limits()),
            memory_hints: wgpu::MemoryHints::Performance,
            trace: wgpu::Trace::Off,
            experimental_features: wgpu::ExperimentalFeatures::disabled(),
        }))
        .expect("device");
        let module = device.create_shader_module(wgpu::include_wgsl!("gpu-filter.wgsl"));
        // GPUI's atlas sampler: linear both ways, one mip level.
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("atlas_sampler"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..wgpu::SamplerDescriptor::default()
        });
        Self {
            device,
            queue,
            module,
            sampler,
            name: format!("{} ({:#06x}, {})", info.name, info.device, info.driver_info),
        }
    }

    /// `level` drawn at `scale` output pixels per texel into `size`.
    fn draw(
        &self,
        level: &Bgra8Image,
        scale: f64,
        size: (u32, u32),
        format: wgpu::TextureFormat,
    ) -> Bgra8Image {
        let extent = |width, height| wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        };
        let texture = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("atlas"),
            size: extent(level.width(), level.height()),
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        self.queue.write_texture(
            texture.as_image_copy(),
            level.as_bytes(),
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(level.width() * 4),
                rows_per_image: None,
            },
            extent(level.width(), level.height()),
        );
        let target = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("target"),
            size: extent(size.0, size.1),
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        #[allow(clippy::cast_possible_truncation)] // Texture coordinates are f32 on the GPU.
        let params = [
            (1.0 / (scale * f64::from(level.width()))) as f32,
            (1.0 / (scale * f64::from(level.height()))) as f32,
            0.0,
            0.0,
        ];
        let uniform = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("params"),
            size: 16,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let bytes: Vec<u8> = params.iter().flat_map(|v| v.to_le_bytes()).collect();
        self.queue.write_buffer(&uniform, 0, &bytes);
        let pipeline = self
            .device
            .create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("sample"),
                layout: None,
                vertex: wgpu::VertexState {
                    module: &self.module,
                    entry_point: Some("vs_fullscreen"),
                    buffers: &[],
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                },
                fragment: Some(wgpu::FragmentState {
                    module: &self.module,
                    entry_point: Some("fs_sample"),
                    targets: &[Some(wgpu::ColorTargetState {
                        format,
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
            });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let bind = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("sample"),
            layout: &pipeline.get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&self.sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: uniform.as_entire_binding(),
                },
            ],
        });
        let padded = (size.0 * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
        let readback = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("readback"),
            size: u64::from(padded) * u64::from(size.1),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        {
            let target_view = target.create_view(&wgpu::TextureViewDescriptor::default());
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("sample"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &target_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(&pipeline);
            pass.set_bind_group(0, &bind, &[]);
            pass.draw(0..3, 0..1);
        }
        encoder.copy_texture_to_buffer(
            target.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &readback,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(padded),
                    rows_per_image: None,
                },
            },
            extent(size.0, size.1),
        );
        self.queue.submit([encoder.finish()]);
        let (sender, receiver) = std::sync::mpsc::channel();
        readback
            .slice(..)
            .map_async(wgpu::MapMode::Read, move |result| {
                sender.send(result).expect("receiver waits")
            });
        self.device
            .poll(wgpu::PollType::wait_indefinitely())
            .expect("the GPU finishes");
        receiver.recv().expect("mapped").expect("map succeeds");
        let mapped = readback.slice(..).get_mapped_range().expect("mapped range");
        let row = (size.0 * 4) as usize;
        let pixels = mapped
            .chunks_exact(padded as usize)
            .flat_map(|line| line[..row].iter().copied())
            .collect();
        Bgra8Image::from_raw(size.0, size.1, pixels)
    }
}

fn main() {
    let device_id = std::env::args()
        .nth(1)
        .map(|id| u32::from_str_radix(id.trim_start_matches("0x"), 16).expect("hex PCI id"));
    let gpu = Gpu::new(device_id);
    for fixture in Fixture::ALL {
        let page = Page::new(fixture.image(1024, 1024));
        for zoom in [1.25, 1.5, 0.75, 0.4] {
            let reference = page.reference(zoom);
            let (level, scale) = page.atlas_input(zoom);
            for (method, format) in [
                (Method::AtlasGamma, wgpu::TextureFormat::Bgra8Unorm),
                (Method::AtlasLinear, wgpu::TextureFormat::Bgra8UnormSrgb),
            ] {
                let drawn = gpu.draw(level, scale, page.size(zoom), format);
                let found = error(&drawn, &reference);
                let model = error(&drawn, &page.draw(method, zoom));
                println!(
                    "{}",
                    json!({
                        "gpu": gpu.name, "fixture": fixture.name(), "zoom": zoom,
                        "method": method.name(), "format": format!("{format:?}"),
                        "rmse": found.rmse, "rmse_linear": found.rmse_linear, "max": found.max,
                        "energy_percent": found.energy_percent,
                        "model_max": model.max, "model_rmse": model.rmse,
                    })
                );
            }
        }
    }
}
