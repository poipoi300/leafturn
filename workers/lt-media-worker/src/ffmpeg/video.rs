//! The video decoder thread: packets in, BGRA pictures in shared-memory
//! slots out.

use ffmpeg_next::codec::decoder;
use ffmpeg_next::{Error as FfError, Rational, codec, frame};
use lt_format_api::ProviderError;
use lt_format_api::stream::FrameMeta;

use super::convert::{Converter, Source};
use super::units::{fit_box, to_us};
use super::{HwPolicy, Item, Shared, Track};
use crate::backend::FpsCap;

/// Everything the thread needs, gathered while binding.
pub(super) struct Config {
    pub decoder: decoder::Video,
    pub time_base: (i32, i32),
    pub start_us: i64,
    pub max_box: (u32, u32),
    pub max_fps: u32,
    pub frame_rate: (i32, i32),
}

/// Opens the decoder for `track`.
///
/// # Errors
///
/// [`ProviderError::Unsupported`] when FFmpeg has no decoder for the codec or
/// cannot open it.
pub(super) fn open(track: &Track, hw: HwPolicy) -> Result<decoder::Video, ProviderError> {
    let unsupported = |_: FfError| ProviderError::Unsupported;
    let mut context =
        codec::Context::from_parameters(track.parameters.clone()).map_err(unsupported)?;
    hw.configure(&mut context);
    let mut decoder = context.decoder();
    decoder.set_packet_time_base(Rational::new(track.time_base.0, track.time_base.1));
    decoder.video().map_err(unsupported)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Flow {
    Continue,
    Stop,
}

/// What the epoch in force asks of the pictures.
struct Epoch {
    serial: u64,
    generation: u32,
    target_us: i64,
    exact: bool,
    /// The first picture of the epoch has not been delivered yet.
    awaiting_first: bool,
}

struct Pipeline {
    decoder: decoder::Video,
    decoded: frame::Video,
    converter: Option<Converter>,
    epoch: Epoch,
    cap: FpsCap,
    time_base: (i32, i32),
    start_us: i64,
    max_box: (u32, u32),
    /// How long a picture lasts when the stream does not say.
    period_us: i64,
    /// Where the next picture should start if it carries no timestamp.
    next_us: i64,
}

pub(super) fn run(shared: &Shared, config: Config) {
    let mut pipeline = Pipeline::new(config);
    while let Some(item) = shared.video.pop() {
        if shared.stopping() {
            return;
        }
        let flow = match item {
            Item::Flush(flush) => {
                pipeline.begin(&flush);
                shared.flushed(flush.serial);
                Flow::Continue
            }
            Item::Packet { serial, packet } => pipeline.packet(shared, serial, &packet),
            Item::Eof { serial } => pipeline.end(shared, serial),
        };
        if flow == Flow::Stop {
            return;
        }
    }
}

impl Pipeline {
    fn new(config: Config) -> Self {
        let period_us = to_us(i64::from(config.frame_rate.1), 1, config.frame_rate.0)
            .filter(|period| *period > 0)
            .unwrap_or(33_333);
        Self {
            decoder: config.decoder,
            decoded: frame::Video::empty(),
            converter: None,
            epoch: Epoch {
                serial: 0,
                generation: 0,
                target_us: 0,
                exact: false,
                awaiting_first: true,
            },
            cap: FpsCap::new(config.max_fps),
            time_base: config.time_base,
            start_us: config.start_us,
            max_box: config.max_box,
            period_us,
            next_us: 0,
        }
    }

    fn begin(&mut self, flush: &super::Flush) {
        self.decoder.flush();
        self.epoch = Epoch {
            serial: flush.serial,
            generation: flush.generation,
            target_us: flush.target_us,
            exact: flush.exact,
            awaiting_first: true,
        };
        self.cap.reset();
        self.next_us = flush.target_us;
    }

    fn packet(&mut self, shared: &Shared, serial: u64, packet: &ffmpeg_next::Packet) -> Flow {
        if serial != self.epoch.serial {
            return Flow::Continue;
        }
        // Every picture the decoder holds was drained after the last packet,
        // so it never answers "try again"; any error here is a damaged packet.
        if self.decoder.send_packet(packet).is_err() {
            shared.output.count(0, 1);
            return Flow::Continue;
        }
        self.drain(shared)
    }

    fn end(&mut self, shared: &Shared, serial: u64) -> Flow {
        if serial != self.epoch.serial {
            return Flow::Continue;
        }
        // The decoder refuses a second end of stream; nothing is lost.
        let _ = self.decoder.send_eof();
        if self.drain(shared) == Flow::Stop {
            return Flow::Stop;
        }
        if let Some(generation) = shared.gate.done(serial) {
            shared.output.ended(generation);
        }
        Flow::Continue
    }

    /// Delivers every picture the decoder has ready.
    fn drain(&mut self, shared: &Shared) -> Flow {
        loop {
            match self.decoder.receive_frame(&mut self.decoded) {
                Ok(()) => {
                    if self.deliver(shared) == Flow::Stop {
                        return Flow::Stop;
                    }
                }
                Err(FfError::Other { errno }) if errno == ffmpeg_next::error::EAGAIN => {
                    return Flow::Continue;
                }
                Err(FfError::Eof) => return Flow::Continue,
                Err(_) => {
                    shared.output.count(0, 1);
                    return Flow::Continue;
                }
            }
        }
    }

    /// Converts the decoded picture into a slot and hands it to the host.
    fn deliver(&mut self, shared: &Shared) -> Flow {
        let output = &shared.output;
        // SAFETY: `raw` is the frame the decoder just filled.
        let raw = unsafe { self.decoded.as_ptr() };
        let (timestamp, duration, source) =
            unsafe { (self.decoded.timestamp(), (*raw).duration, Source::of(raw)) };
        let pts_us = timestamp
            .and_then(|ts| to_us(ts, self.time_base.0, self.time_base.1))
            .map_or(self.next_us, |us| us - self.start_us);
        let duration_us = to_us(duration, self.time_base.0, self.time_base.1)
            .filter(|us| *us > 0)
            .unwrap_or(self.period_us);
        self.next_us = pts_us + duration_us;
        output.count(1, 0);
        if self.epoch.exact
            && self.epoch.awaiting_first
            && pts_us + duration_us <= self.epoch.target_us
        {
            output.count(0, 1);
            return Flow::Continue;
        }
        if !self.cap.admit(pts_us) {
            output.count(0, 1);
            return Flow::Continue;
        }
        let generation = self.epoch.generation;
        let Ok(slot) = output.acquire_slot(generation) else {
            return if shared.stopping() {
                Flow::Stop
            } else {
                Flow::Continue
            };
        };
        let (out_w, out_h) = fit_box(source.width, source.height, self.max_box.0, self.max_box.1);
        let stride = output.layout().row_stride() as usize;
        let converted = self
            .converter_for(source, out_w, out_h)
            .and_then(|converter| {
                output.write_slot(slot, |bytes| {
                    // SAFETY: `raw` is the frame `source` was read from.
                    unsafe { converter.convert(raw, bytes, stride) }
                })
            });
        if let Err(error) = converted {
            output.abandon_slot(slot);
            output.fail(error);
            return Flow::Stop;
        }
        let delivered = output.frame_ready(FrameMeta {
            generation,
            slot,
            pts_us,
            duration_us,
            width: out_w,
            height: out_h,
        });
        if delivered {
            self.epoch.awaiting_first = false;
        }
        Flow::Continue
    }

    /// The converter for these pictures, rebuilt when their shape changes.
    fn converter_for(
        &mut self,
        source: Source,
        out_w: u32,
        out_h: u32,
    ) -> Result<&mut Converter, ProviderError> {
        let current = self
            .converter
            .as_ref()
            .is_some_and(|converter| converter.fits(&source, out_w, out_h));
        if !current {
            self.converter = Some(Converter::new(source, out_w, out_h)?);
        }
        Ok(self
            .converter
            .as_mut()
            .expect("a converter was just made or kept"))
    }
}
