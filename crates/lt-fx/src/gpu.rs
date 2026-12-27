//! What the offscreen passes share: adapter selection, errors, timings and
//! the ring of mapped buffers a target's pixels are read back through.

use std::sync::mpsc;
use std::time::{Duration, Instant};

use lt_raster::image::Bgra8Image;

/// Readback buffers kept in flight.
pub(crate) const RING: usize = 3;
const WAIT: Duration = Duration::from_secs(30);

/// Why an offscreen pass could not run.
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
    /// The adapter cannot render to a format a pass needs.
    Unsupported(wgpu::TextureFormat),
    /// A pass was submitted before any source was uploaded.
    NoSource,
    /// Waiting for the GPU failed.
    Poll(wgpu::PollError),
    /// Mapping the readback buffer failed.
    Map(String),
    /// Every readback slot holds a pass; finish the oldest first.
    RingFull,
    /// The ticket is not the oldest pending pass, or was already finished.
    OutOfOrder,
    /// Passes are pending, so the output size cannot change and a call
    /// that waits for its own pass cannot run.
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
            Self::Unsupported(format) => write!(f, "the adapter cannot render to {format:?}"),
            Self::NoSource => write!(f, "no source has been uploaded"),
            Self::Poll(error) => write!(f, "waiting for the GPU failed: {error}"),
            Self::Map(error) => write!(f, "mapping the readback failed: {error}"),
            Self::RingFull => write!(f, "all {RING} readback slots are pending"),
            Self::OutOfOrder => write!(f, "the ticket is not the oldest pending pass"),
            Self::TargetBusy => write!(f, "finish the pending passes first"),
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

impl GpuInfo {
    /// Whether the adapter is real graphics hardware rather than a CPU
    /// rasterizer such as lavapipe or a virtual device.
    #[must_use]
    pub fn is_hardware(&self) -> bool {
        matches!(self.device_type.as_str(), "DiscreteGpu" | "IntegratedGpu")
    }
}

/// Where one pass spent its time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PassTiming {
    /// CPU time to write uniforms, encode and submit.
    pub encode: Duration,
    /// GPU execution of the render passes, when timestamps are supported.
    pub gpu: Option<Duration>,
    /// From submission until the pixels sit in the caller's image.
    pub readback: Duration,
}

/// A submitted pass waiting to be read back.
#[derive(Debug, PartialEq, Eq)]
#[must_use = "a submitted pass holds a readback slot until finished"]
pub struct Ticket {
    slot: usize,
    serial: u64,
}

/// An opened device and what the passes need to know about it.
pub(crate) struct Gpu {
    pub(crate) device: wgpu::Device,
    pub(crate) queue: wgpu::Queue,
    pub(crate) info: GpuInfo,
    /// Whether render passes can write timestamps.
    pub(crate) timestamps: bool,
    /// Formats the adapter can render to, of those a pass may ask for.
    renderable: Vec<wgpu::TextureFormat>,
}

impl Gpu {
    /// Opens a device on the adapter with PCI `device_id`, or on the first
    /// hardware adapter (discrete, then integrated, then any) when `None`.
    pub(crate) fn open(device_id: Option<u32>, label: &str) -> Result<Self, FxError> {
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
        let renderable = [
            wgpu::TextureFormat::Bgra8UnormSrgb,
            wgpu::TextureFormat::Bgra8Unorm,
            wgpu::TextureFormat::Rgba32Float,
        ]
        .into_iter()
        .filter(|&format| {
            adapter
                .get_texture_format_features(format)
                .allowed_usages
                .contains(wgpu::TextureUsages::RENDER_ATTACHMENT)
        })
        .collect();
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some(label),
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
        Ok(Self {
            device,
            queue,
            info: GpuInfo {
                name: info.name.clone(),
                backend: format!("{:?}", info.backend),
                driver: format!("{} {}", info.driver, info.driver_info),
                device_type: format!("{:?}", info.device_type),
                device_id: info.device,
            },
            timestamps,
            renderable,
        })
    }

    /// Fails unless the adapter can render to `format`.
    pub(crate) fn require_target(&self, format: wgpu::TextureFormat) -> Result<(), FxError> {
        if self.renderable.contains(&format) {
            Ok(())
        } else {
            Err(FxError::Unsupported(format))
        }
    }

    /// Fails for empty images and images beyond the texture size limit.
    pub(crate) fn check_size(&self, width: u32, height: u32) -> Result<(), FxError> {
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

    /// A query set for the start and end of a submission's passes, when the
    /// device has timestamps.
    pub(crate) fn query_set(&self, label: &str) -> Option<wgpu::QuerySet> {
        self.timestamps.then(|| {
            self.device.create_query_set(&wgpu::QuerySetDescriptor {
                label: Some(label),
                ty: wgpu::QueryType::Timestamp,
                count: 2,
            })
        })
    }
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

/// Mapped buffers that up to [`RING`] passes are read back through, in
/// submission order, with rows padded to the copy alignment.
pub(crate) struct Readback {
    timestamps: bool,
    width: u32,
    height: u32,
    padded_row: u32,
    slots: Vec<Slot>,
    next_serial: u64,
    oldest_serial: u64,
}

impl Readback {
    /// An empty ring, with timestamp buffers when the device has
    /// timestamps; [`Self::resize`] gives it a size.
    pub(crate) const fn new(timestamps: bool) -> Self {
        Self {
            timestamps,
            width: 0,
            height: 0,
            padded_row: 0,
            slots: Vec::new(),
            next_serial: 0,
            oldest_serial: 0,
        }
    }

    /// Whether the ring reads back `width` × `height` images.
    pub(crate) const fn fits(&self, width: u32, height: u32) -> bool {
        self.width == width && self.height == height
    }

    /// Fails while any pass is pending, when the size cannot change.
    pub(crate) fn check_idle(&self) -> Result<(), FxError> {
        if self.slots.iter().any(|slot| slot.pending.is_some()) {
            return Err(FxError::TargetBusy);
        }
        Ok(())
    }

    /// Reads back `width` × `height` images from now on. Serials carry on,
    /// so a ticket from before can never finish a later pass.
    ///
    /// # Panics
    ///
    /// Panics while a pass is pending; [`Self::check_idle`] first.
    pub(crate) fn resize(&mut self, width: u32, height: u32) {
        assert!(self.check_idle().is_ok(), "resized with passes pending");
        self.width = width;
        self.height = height;
        self.padded_row = (width * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
        self.slots.clear();
    }

    /// The slot the next pass reads back through.
    pub(crate) fn next_slot(&self) -> Result<usize, FxError> {
        let slot = usize::try_from(self.next_serial % RING as u64).expect("ring index fits usize");
        if self.slots.get(slot).is_some_and(|s| s.pending.is_some()) {
            return Err(FxError::RingFull);
        }
        Ok(slot)
    }

    /// A slot with new buffers for the current size.
    fn slot(&self, device: &wgpu::Device) -> Slot {
        Slot {
            pixels: device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("lt-fx readback"),
                size: u64::from(self.padded_row) * u64::from(self.height),
                usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                mapped_at_creation: false,
            }),
            stamps: self.timestamps.then(|| {
                let buffer = |usage| {
                    device.create_buffer(&wgpu::BufferDescriptor {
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
        }
    }

    /// Records copying `texture` into `slot`, and resolving the submission's
    /// two timestamps when `stamps` is given.
    pub(crate) fn record(
        &mut self,
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        slot: usize,
        texture: &wgpu::Texture,
        stamps: Option<&wgpu::QuerySet>,
    ) {
        while self.slots.len() <= slot {
            let fresh = self.slot(device);
            self.slots.push(fresh);
        }
        let entry = &self.slots[slot];
        encoder.copy_texture_to_buffer(
            texture.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &entry.pixels,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(self.padded_row),
                    rows_per_image: Some(self.height),
                },
            },
            wgpu::Extent3d {
                width: self.width,
                height: self.height,
                depth_or_array_layers: 1,
            },
        );
        if let (Some(query_set), Some((resolve, read))) = (stamps, &entry.stamps) {
            encoder.resolve_query_set(query_set, 0..2, resolve, 0);
            encoder.copy_buffer_to_buffer(resolve, 0, read, 0, 16);
        }
    }

    /// Starts mapping `slot` after its submission and hands out the ticket
    /// that finishes it. `stamped` says whether timestamps were resolved.
    pub(crate) fn submitted(
        &mut self,
        slot: usize,
        submission: wgpu::SubmissionIndex,
        started: Instant,
        stamped: bool,
    ) -> Ticket {
        let submitted = Instant::now();
        let entry = &self.slots[slot];
        let mapped = map(&entry.pixels);
        let stamps_mapped = entry
            .stamps
            .as_ref()
            .filter(|_| stamped)
            .map(|(_, read)| map(read));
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
        Ticket { slot, serial }
    }

    /// Waits for a submitted pass and copies its pixels into `out`. A ticket
    /// refused as out of order stays pending. Any other failure retires the
    /// pass, so the passes after it still finish: its slot gets new
    /// buffers, since a failed wait or mapping can leave the old ones busy.
    pub(crate) fn finish(
        &mut self,
        device: &wgpu::Device,
        timestamp_period: f32,
        ticket: &Ticket,
        out: &mut Bgra8Image,
    ) -> Result<PassTiming, FxError> {
        if ticket.serial != self.oldest_serial {
            return Err(FxError::OutOfOrder);
        }
        assert_eq!(
            (out.width(), out.height()),
            (self.width, self.height),
            "output size changed"
        );
        let pending = self
            .slots
            .get_mut(ticket.slot)
            .and_then(|slot| {
                slot.pending
                    .take_if(|pending| pending.serial == ticket.serial)
            })
            .ok_or(FxError::OutOfOrder)?;
        self.oldest_serial += 1;
        let read = self.read(device, timestamp_period, ticket.slot, &pending, out);
        if read.is_err() {
            self.slots[ticket.slot] = self.slot(device);
        }
        read
    }

    /// Waits for `pending` and copies its pixels from `slot` into `out`.
    fn read(
        &self,
        device: &wgpu::Device,
        timestamp_period: f32,
        slot: usize,
        pending: &Pending,
        out: &mut Bgra8Image,
    ) -> Result<PassTiming, FxError> {
        device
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
        let slot = &self.slots[slot];
        {
            let mapped = slot
                .pixels
                .slice(..)
                .get_mapped_range()
                .map_err(|error| FxError::Map(error.to_string()))?;
            let row = usize::try_from(self.width * 4).expect("row fits usize");
            let padded = usize::try_from(self.padded_row).expect("row fits usize");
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
                let gpu = {
                    let bytes = read
                        .slice(..)
                        .get_mapped_range()
                        .map_err(|error| FxError::Map(error.to_string()))?;
                    let stamp = |at: usize| {
                        u64::from_le_bytes(bytes[at..at + 8].try_into().expect("8 bytes"))
                    };
                    span(stamp(0), stamp(8), timestamp_period)
                };
                read.unmap();
                gpu
            }
            _ => None,
        };
        Ok(PassTiming {
            encode: pending.encode,
            gpu,
            readback,
        })
    }
}

/// The time from timestamp `start` to `end` at `period` nanoseconds per
/// tick. `None` when `end` comes first: wgpu warns that the counter can wrap
/// and that passes can run out of order, both visible as a negative span.
fn span(start: u64, end: u64, period: f32) -> Option<Duration> {
    let ticks = end.checked_sub(start)?;
    // Nanoseconds per tick is a small positive float.
    #[allow(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss
    )]
    let nanos = (ticks as f64 * f64::from(period)) as u64;
    Some(Duration::from_nanos(nanos))
}

fn map(buffer: &wgpu::Buffer) -> mpsc::Receiver<Result<(), wgpu::BufferAsyncError>> {
    let (sender, receiver) = mpsc::channel();
    buffer
        .slice(..)
        .map_async(wgpu::MapMode::Read, move |result| {
            // The receiver outlives the map unless a failed pass was retired.
            let _ = sender.send(result);
        });
    receiver
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spans_end_after_they_start() {
        assert_eq!(span(5, 9, 2.5), Some(Duration::from_nanos(10)));
        assert_eq!(span(9, 9, 2.5), Some(Duration::ZERO));
        assert_eq!(span(9, 5, 2.5), None, "a wrapped counter has no span");
    }

    /// Hosted macOS and Windows runners have no guaranteed adapter; see
    /// `tests/integration/effect_gpu.rs`.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_failed_readback_retires_its_pass() {
        let device = std::env::var("LT_FX_DEVICE_ID")
            .ok()
            .filter(|id| !id.is_empty())
            .map(|id| u32::from_str_radix(id.trim_start_matches("0x"), 16).expect("hex device id"));
        let gpu = Gpu::open(device, "lt-fx readback test").expect("a GPU adapter");
        let image = Bgra8Image::from_fn(3, 2, |x, y| {
            let value = u8::try_from(x * 40 + y * 90).expect("below 256");
            [value, 255 - value, 7, 255]
        });
        let texture = gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("lt-fx readback test"),
            size: wgpu::Extent3d {
                width: 3,
                height: 2,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Bgra8Unorm,
            usage: wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        gpu.queue.write_texture(
            texture.as_image_copy(),
            image.as_bytes(),
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(12),
                rows_per_image: Some(2),
            },
            texture.size(),
        );
        let mut ring = Readback::new(false);
        ring.resize(3, 2);
        let copy = |ring: &mut Readback| {
            let slot = ring.next_slot().expect("a slot is free");
            let mut encoder = gpu
                .device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
            ring.record(&gpu.device, &mut encoder, slot, &texture, None);
            let submission = gpu.queue.submit([encoder.finish()]);
            ring.submitted(slot, submission, Instant::now(), false)
        };
        let failed = copy(&mut ring);
        let next = copy(&mut ring);
        // Destroying a buffer aborts its pending mapping.
        ring.slots[failed.slot].pixels.destroy();
        let mut out = Bgra8Image::filled(3, 2, [0; 4]);
        assert!(matches!(
            ring.finish(&gpu.device, 1.0, &failed, &mut out),
            Err(FxError::Map(_))
        ));
        assert!(
            matches!(
                ring.finish(&gpu.device, 1.0, &failed, &mut out),
                Err(FxError::OutOfOrder)
            ),
            "the failed pass is retired"
        );
        ring.finish(&gpu.device, 1.0, &next, &mut out)
            .expect("the pass after it finishes");
        assert_eq!(out, image);
        for _ in 0..RING {
            let ticket = copy(&mut ring);
            let mut again = Bgra8Image::filled(3, 2, [0; 4]);
            ring.finish(&gpu.device, 1.0, &ticket, &mut again)
                .expect("every slot reads back again");
            assert_eq!(again, image);
        }
        ring.check_idle().expect("nothing stays pending");
    }
}
