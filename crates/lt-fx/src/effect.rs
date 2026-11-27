//! The 14 NeeView effects on an offscreen wgpu device (escape-ladder rung
//! 3), held to `lt_raster::effect` within RFC 0178's tolerance.
//!
//! A chain runs as one submission: the source is uploaded once, each effect
//! renders into one of two BGRA8 targets in turn (Blur through an `f32`
//! target between its row and column passes), and the last target is
//! copied into the readback ring. Every pass rounds to BGRA8 like the CPU
//! reference does, and reads the constants `lt_raster::effect::prepare`
//! computed, so both paths start from the same numbers.

use std::time::Instant;

use lt_core::effect::{EffectChain, EffectType};
use lt_raster::effect::{PreparedPass, RenderScale, prepare};
use lt_raster::image::Bgra8Image;

use crate::gpu::{FxError, Gpu, GpuInfo, PassTiming, Readback, Ticket};

/// Effect sources and targets: BGRA like GPUI sprites, values as stored,
/// since effects work on sRGB-encoded values.
const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Bgra8Unorm;
/// Blur's row-pass sums: premultiplied, unrounded and possibly negative.
const SUMS: wgpu::TextureFormat = wgpu::TextureFormat::Rgba32Float;
/// Bytes of one stage's uniforms: `Stage` in `effect.wgsl`. A multiple of
/// 256, so stages pack at the largest dynamic-offset alignment.
const STAGE_LEN: usize = 4608;
const STAGE_BYTES: u64 = STAGE_LEN as u64;
/// Stages a chain of the most layers needs: two per Blur.
const STAGES: u64 = 2 * lt_core::effect::MAX_LAYERS as u64;

/// What one stage draws.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Effect(EffectType),
    BlurAcross,
    BlurDown,
}

impl Kind {
    const fn entry(self) -> &'static str {
        match self {
            Self::Effect(EffectType::Level) => "fs_level",
            Self::Effect(EffectType::Hsv) => "fs_hsv",
            Self::Effect(EffectType::ColorSelect) => "fs_color_select",
            Self::Effect(EffectType::Colorize) => "fs_colorize",
            Self::Effect(EffectType::Bloom) => "fs_bloom",
            Self::Effect(EffectType::Monochrome) => "fs_monochrome",
            Self::Effect(EffectType::ColorTone) => "fs_color_tone",
            Self::Effect(EffectType::Sharpen) => "fs_sharpen",
            Self::Effect(EffectType::Embossed) => "fs_embossed",
            Self::Effect(EffectType::Pixelate) => "fs_pixelate",
            Self::Effect(EffectType::Magnify) => "fs_magnify",
            Self::Effect(EffectType::Ripple) => "fs_ripple",
            Self::Effect(EffectType::Swirl) => "fs_swirl",
            Self::BlurAcross | Self::Effect(EffectType::Blur) => "fs_blur_across",
            Self::BlurDown => "fs_blur_down",
        }
    }

    /// Every stage kind, each with its own pipeline.
    fn all() -> impl Iterator<Item = Self> {
        EffectType::ALL
            .into_iter()
            .filter(|&kind| kind != EffectType::Blur)
            .map(Self::Effect)
            .chain([Self::BlurAcross, Self::BlurDown])
    }
}

/// The textures of one image size.
struct Textures {
    width: u32,
    height: u32,
    source: wgpu::Texture,
    /// Two targets the passes alternate between.
    targets: [wgpu::Texture; 2],
    views: Views,
    groups: Groups,
}

struct Views {
    source: wgpu::TextureView,
    targets: [wgpu::TextureView; 2],
    sums: wgpu::TextureView,
}

/// Bind groups reading each surface, with the stage uniforms.
struct Groups {
    source: wgpu::BindGroup,
    targets: [wgpu::BindGroup; 2],
    sums: wgpu::BindGroup,
}

/// Where a stage reads from and writes to.
#[derive(Clone, Copy)]
enum Surface {
    Source,
    Target(usize),
    Sums,
}

/// Effects on one GPU.
pub struct EffectRenderer {
    gpu: Gpu,
    layout: wgpu::BindGroupLayout,
    pipelines: Vec<(Kind, wgpu::RenderPipeline)>,
    uniforms: wgpu::Buffer,
    /// Stages the uniform buffer holds.
    capacity: u64,
    queries: Option<wgpu::QuerySet>,
    textures: Option<Textures>,
    readback: Readback,
}

impl EffectRenderer {
    /// Opens a device on the adapter with PCI `device_id`, or on the first
    /// hardware adapter (discrete, then integrated, then any) when `None`.
    ///
    /// # Errors
    ///
    /// Fails when no adapter matches, the device cannot be created, or it
    /// cannot render to the formats the passes need.
    pub fn new(device_id: Option<u32>) -> Result<Self, FxError> {
        let gpu = Gpu::open(device_id, "lt-fx effects")?;
        gpu.require_target(FORMAT)?;
        gpu.require_target(SUMS)?;
        let device = &gpu.device;
        let module = device.create_shader_module(wgpu::include_wgsl!("effect.wgsl"));
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("lt-fx effect"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: true,
                        min_binding_size: wgpu::BufferSize::new(STAGE_BYTES),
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
            label: Some("lt-fx effect"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let pipelines = Kind::all()
            .map(|kind| {
                let format = if kind == Kind::BlurAcross {
                    SUMS
                } else {
                    FORMAT
                };
                let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                    label: Some(kind.entry()),
                    layout: Some(&pipeline_layout),
                    vertex: wgpu::VertexState {
                        module: &module,
                        entry_point: Some("vs_fullscreen"),
                        buffers: &[],
                        compilation_options: wgpu::PipelineCompilationOptions::default(),
                    },
                    fragment: Some(wgpu::FragmentState {
                        module: &module,
                        entry_point: Some(kind.entry()),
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
                (kind, pipeline)
            })
            .collect();
        let uniforms = uniform_buffer(device, STAGES);
        let queries = gpu.query_set("lt-fx effects");
        let readback = Readback::new(gpu.timestamps);
        Ok(Self {
            gpu,
            layout,
            pipelines,
            uniforms,
            capacity: STAGES,
            queries,
            textures: None,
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

    /// Runs `chain` on `image` at `scale` and waits for the result.
    ///
    /// # Errors
    ///
    /// Fails when the image is empty or beyond the texture limit, chains
    /// from [`Self::submit`] are pending, or the GPU fails.
    pub fn apply_chain(
        &mut self,
        chain: &EffectChain,
        image: &Bgra8Image,
        scale: RenderScale,
    ) -> Result<(Bgra8Image, PassTiming), FxError> {
        self.readback.check_idle()?;
        self.upload(image)?;
        let ticket = self.submit(chain, scale)?;
        let mut out = Bgra8Image::filled(image.width(), image.height(), [0; 4]);
        let timing = self.finish(&ticket, &mut out)?;
        Ok((out, timing))
    }

    /// Makes `image` the source later passes read. Passes already submitted
    /// keep the source they were submitted with.
    ///
    /// # Errors
    ///
    /// Fails when the image is empty or beyond the texture limit, or when
    /// its size differs from pending passes'.
    pub fn upload(&mut self, image: &Bgra8Image) -> Result<(), FxError> {
        let (width, height) = (image.width(), image.height());
        if self
            .textures
            .as_ref()
            .is_none_or(|t| (t.width, t.height) != (width, height))
        {
            self.readback.check_idle()?;
            self.gpu.check_size(width, height)?;
            self.readback.resize(width, height);
            self.textures = Some(self.create_textures(width, height));
        }
        let textures = self.textures.as_ref().expect("created above");
        self.gpu.queue.write_texture(
            textures.source.as_image_copy(),
            image.as_bytes(),
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(width * 4),
                rows_per_image: Some(height),
            },
            textures.source.size(),
        );
        Ok(())
    }

    /// Encodes and submits `chain` over the uploaded source into the next
    /// free readback slot. Up to three chains may be in flight; finish them
    /// in submission order.
    ///
    /// # Errors
    ///
    /// Fails when nothing was uploaded, or all slots are pending.
    ///
    /// # Panics
    ///
    /// Panics when a chain needs more stages than a `u64` can count.
    pub fn submit(&mut self, chain: &EffectChain, scale: RenderScale) -> Result<Ticket, FxError> {
        let started = Instant::now();
        let (width, height) = self
            .textures
            .as_ref()
            .map(|t| (t.width, t.height))
            .ok_or(FxError::NoSource)?;
        let slot = self.readback.next_slot()?;
        let stages = plan(chain, width, height, scale);
        let needed = u64::try_from(stages.len()).expect("stage count fits u64");
        if needed > self.capacity {
            self.capacity = needed;
            self.uniforms = uniform_buffer(&self.gpu.device, needed);
            let textures = self.textures.as_mut().expect("checked above");
            textures.groups = bind(
                &self.gpu.device,
                &self.layout,
                &self.uniforms,
                &textures.views,
            );
        }
        let mut bytes = Vec::with_capacity(stages.len() * STAGE_LEN);
        for (kind, pass) in &stages {
            bytes.extend_from_slice(&stage_bytes(*kind, pass));
        }
        if !bytes.is_empty() {
            self.gpu.queue.write_buffer(&self.uniforms, 0, &bytes);
        }
        let mut encoder = self
            .gpu
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("lt-fx effects"),
            });
        let textures = self.textures.as_ref().expect("checked above");
        let mut input = Surface::Source;
        let mut next_target = 0;
        let last = stages.len().checked_sub(1);
        for (index, (kind, _)) in stages.iter().enumerate() {
            let output = if *kind == Kind::BlurAcross {
                Surface::Sums
            } else {
                let target = Surface::Target(next_target);
                next_target = 1 - next_target;
                target
            };
            let view = match output {
                Surface::Sums => &textures.views.sums,
                Surface::Target(i) => &textures.views.targets[i],
                Surface::Source => unreachable!("passes never write the source"),
            };
            let group = match input {
                Surface::Source => &textures.groups.source,
                Surface::Target(i) => &textures.groups.targets[i],
                Surface::Sums => &textures.groups.sums,
            };
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some(kind.entry()),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view,
                    resolve_target: None,
                    // The full-screen triangle writes every pixel, so
                    // nothing needs clearing first.
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Load,
                        store: wgpu::StoreOp::Store,
                    },
                    depth_slice: None,
                })],
                depth_stencil_attachment: None,
                // The first pass stamps the start, the last one the end;
                // passes between them stamp nothing.
                timestamp_writes: self
                    .queries
                    .as_ref()
                    .filter(|_| index == 0 || Some(index) == last)
                    .map(|query_set| wgpu::RenderPassTimestampWrites {
                        query_set,
                        beginning_of_pass_write_index: (index == 0).then_some(0),
                        end_of_pass_write_index: (Some(index) == last).then_some(1),
                    }),
                ..Default::default()
            });
            let pipeline = &self
                .pipelines
                .iter()
                .find(|(k, _)| k == kind)
                .expect("every kind has a pipeline")
                .1;
            pass.set_pipeline(pipeline);
            let offset = u32::try_from(index * STAGE_LEN).expect("offsets fit u32");
            pass.set_bind_group(0, group, &[offset]);
            pass.draw(0..3, 0..1);
            drop(pass);
            input = output;
        }
        let result = match input {
            Surface::Source => &textures.source,
            Surface::Target(i) => &textures.targets[i],
            Surface::Sums => unreachable!("the column pass always follows the row pass"),
        };
        let stamped = last.is_some() && self.queries.is_some();
        self.readback.record(
            &self.gpu.device,
            &mut encoder,
            slot,
            result,
            self.queries.as_ref().filter(|_| stamped),
        );
        let submission = self.gpu.queue.submit([encoder.finish()]);
        Ok(self.readback.submitted(slot, submission, started, stamped))
    }

    /// Waits for a submitted chain and copies its pixels into `out`. A
    /// ticket refused as out of order stays pending; any other failure
    /// retires the chain, and the chains after it still finish.
    ///
    /// # Errors
    ///
    /// Fails for a ticket that is not the oldest pending chain, or when the
    /// GPU or the mapping fails.
    ///
    /// # Panics
    ///
    /// Panics when `out` differs in size from the submitted chain.
    pub fn finish(&mut self, ticket: &Ticket, out: &mut Bgra8Image) -> Result<PassTiming, FxError> {
        let period = self.gpu.queue.get_timestamp_period();
        self.readback.finish(&self.gpu.device, period, ticket, out)
    }

    fn create_textures(&self, width: u32, height: u32) -> Textures {
        let texture = |label, format, usage| {
            self.gpu.device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d {
                    width,
                    height,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage,
                view_formats: &[],
            })
        };
        let readable = wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_SRC;
        let source = texture(
            "lt-fx effect source",
            FORMAT,
            readable | wgpu::TextureUsages::COPY_DST,
        );
        let targets = [0, 1].map(|_| {
            texture(
                "lt-fx effect target",
                FORMAT,
                readable | wgpu::TextureUsages::RENDER_ATTACHMENT,
            )
        });
        let sums = texture(
            "lt-fx blur sums",
            SUMS,
            wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::RENDER_ATTACHMENT,
        );
        let view =
            |texture: &wgpu::Texture| texture.create_view(&wgpu::TextureViewDescriptor::default());
        let views = Views {
            source: view(&source),
            targets: [view(&targets[0]), view(&targets[1])],
            sums: view(&sums),
        };
        Textures {
            width,
            height,
            groups: bind(&self.gpu.device, &self.layout, &self.uniforms, &views),
            source,
            targets,
            views,
        }
    }
}

fn bind(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    uniforms: &wgpu::Buffer,
    views: &Views,
) -> Groups {
    let group = |view: &wgpu::TextureView| {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("lt-fx effect"),
            layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                        buffer: uniforms,
                        offset: 0,
                        size: wgpu::BufferSize::new(STAGE_BYTES),
                    }),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(view),
                },
            ],
        })
    };
    Groups {
        source: group(&views.source),
        targets: [group(&views.targets[0]), group(&views.targets[1])],
        sums: group(&views.sums),
    }
}

fn uniform_buffer(device: &wgpu::Device, stages: u64) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("lt-fx effect stages"),
        size: stages.max(1) * STAGE_BYTES,
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    })
}

/// The stages `chain` draws on a `width` × `height` image: one per effect,
/// two per Blur, none for a Blur of radius 0, which changes nothing.
fn plan(
    chain: &EffectChain,
    width: u32,
    height: u32,
    scale: RenderScale,
) -> Vec<(Kind, PreparedPass)> {
    let mut stages = Vec::new();
    for effect in chain.passes() {
        let pass = prepare(effect, width, height, scale);
        if pass.kind == EffectType::Blur {
            if pass.weights.len() > 1 {
                stages.push((Kind::BlurAcross, pass.clone()));
                stages.push((Kind::BlurDown, pass));
            }
        } else {
            stages.push((Kind::Effect(pass.kind), pass));
        }
    }
    stages
}

/// One stage's uniforms, laid out as `Stage` in `effect.wgsl`: size,
/// constants, Blur's radius, its weights and Colorize's gradient.
fn stage_bytes(kind: Kind, pass: &PreparedPass) -> Vec<u8> {
    let radius = match kind {
        Kind::BlurAcross | Kind::BlurDown => {
            u32::try_from(pass.weights.len() - 1).expect("radii stop at 100")
        }
        Kind::Effect(_) => 0,
    };
    let mut weights = [0.0f32; 104];
    let count = pass.weights.len().min(weights.len());
    weights[..count].copy_from_slice(&pass.weights[..count]);
    let lut = pass.lut.as_deref().map_or([0.0; 1024], |lut| {
        let mut flat = [0.0f32; 1024];
        for (out, entry) in flat.as_chunks_mut::<4>().0.iter_mut().zip(lut) {
            *out = *entry;
        }
        flat
    });
    let mut bytes = Vec::with_capacity(STAGE_LEN);
    let floats = pass.size.iter().chain(&pass.constants);
    bytes.extend(floats.flat_map(|value| value.to_le_bytes()));
    bytes.extend(
        [radius, 0, 0, 0]
            .iter()
            .flat_map(|value| value.to_le_bytes()),
    );
    bytes.extend(
        weights
            .iter()
            .chain(&lut)
            .flat_map(|value| value.to_le_bytes()),
    );
    debug_assert_eq!(bytes.len(), STAGE_LEN);
    bytes
}

#[cfg(test)]
mod tests {
    use lt_core::effect::{Blur, Effect, Level};

    use super::*;

    #[test]
    fn stage_uniforms_fill_the_shader_layout() {
        for kind in EffectType::ALL {
            let pass = prepare(&kind.default_effect(), 7, 5, RenderScale::UNIT);
            let stage = if kind == EffectType::Blur {
                Kind::BlurAcross
            } else {
                Kind::Effect(kind)
            };
            let bytes = stage_bytes(stage, &pass);
            assert_eq!(bytes.len(), STAGE_LEN, "{kind:?}");
        }
        let blur = prepare(&Effect::Blur(Blur { radius: 3.0 }), 7, 5, RenderScale::UNIT);
        let bytes = stage_bytes(Kind::BlurDown, &blur);
        assert_eq!(
            bytes[80..84],
            3u32.to_le_bytes(),
            "the radius sits in taps.x"
        );
        assert_eq!(bytes[96..100], blur.weights[0].to_le_bytes());
    }

    #[test]
    fn plans_skip_still_blurs_and_split_the_others() {
        let chain = EffectChain::new([
            Effect::Blur(Blur { radius: 0.0 }),
            Effect::Level(Level::default()),
            Effect::Blur(Blur { radius: 2.0 }),
        ]);
        let kinds: Vec<Kind> = plan(&chain, 9, 9, RenderScale::UNIT)
            .into_iter()
            .map(|(kind, _)| kind)
            .collect();
        assert_eq!(
            kinds,
            [
                Kind::Effect(EffectType::Level),
                Kind::BlurAcross,
                Kind::BlurDown
            ]
        );
        assert!(Kind::all().all(|kind| kind.entry().starts_with("fs_")));
        assert_eq!(Kind::all().count(), 15);
    }
}
