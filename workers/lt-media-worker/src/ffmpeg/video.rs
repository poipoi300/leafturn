//! The video decoder thread: packets in, BGRA pictures in shared-memory
//! slots out.

use std::sync::{Arc, Mutex, PoisonError};

use ffmpeg_next::codec::decoder;
use ffmpeg_next::{Error as FfError, Packet, Rational, codec, frame};
use lt_format_api::stream::FrameMeta;
use lt_format_api::{Limit, ProviderError};

use super::hw::{
    HwDevice, TransferError, alloc_video_frame, apply_visible_crop, find_vaapi_decoder,
    frame_is_vaapi, transfer_vaapi_frame,
};
use super::picture::Pictures;
use super::units::to_us;
use super::{
    HwFallback, HwPolicy, HwStatus, Item, Shared, Track, configure_software_threads, limit_pixels,
};
use crate::backend::FpsCap;

/// Maximum packets held in the gap-free epoch replay buffer.
const MAX_REPLAY_PACKETS: usize = 64;

/// Maximum compressed bytes held in the gap-free epoch replay buffer; one
/// oversized leading keyframe is still accepted into an empty buffer.
const MAX_REPLAY_BYTES: usize = 8 << 20;

type TransferFn = fn(&frame::Video, &mut frame::Video) -> Result<(), TransferError>;

/// Packet-and-byte-bounded prefix of an epoch's owned compressed packets,
/// kept without copying packet payloads.
struct ReplayBuffer {
    packets: Vec<Packet>,
    bytes: usize,
    max_packets: usize,
    max_bytes: usize,
    /// Whether `packets` still holds every packet of the current epoch without
    /// any dropped gap.
    complete: bool,
}

impl ReplayBuffer {
    fn new(max_packets: usize, max_bytes: usize) -> Self {
        Self {
            packets: Vec::new(),
            bytes: 0,
            max_packets,
            max_bytes,
            complete: true,
        }
    }

    fn reset(&mut self) {
        self.packets.clear();
        self.bytes = 0;
        self.complete = true;
    }

    /// Releases buffered packets once hardware decode has moved past the
    /// replay window, marking the prefix incomplete so late errors never replay
    /// across a missing gap.
    fn retire(&mut self) {
        self.packets = Vec::new();
        self.bytes = 0;
        self.complete = false;
    }

    const fn is_complete(&self) -> bool {
        self.complete
    }

    fn can_accept(&self, packet_bytes: usize) -> bool {
        self.complete
            && self.packets.len() < self.max_packets
            && (self.packets.is_empty()
                || self
                    .bytes
                    .checked_add(packet_bytes)
                    .is_some_and(|total| total <= self.max_bytes))
    }

    fn push(&mut self, packet: Packet) {
        self.bytes = self.bytes.saturating_add(packet.size());
        self.packets.push(packet);
    }

    fn take_complete(&mut self) -> Option<Vec<Packet>> {
        if !self.complete {
            return None;
        }
        let taken = std::mem::take(&mut self.packets);
        self.bytes = 0;
        self.complete = false;
        Some(taken)
    }
}

/// How mid-epoch software replay skips pictures already emitted before fallback.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReplaySkip {
    /// Deliver every decoded picture.
    None,
    /// Skip pictures whose media timestamp is at or before `last_pts_us`.
    UpToPts(i64),
    /// Fallback for streams carrying no timestamps: skip `left` pictures.
    Frames(u64),
}

impl ReplaySkip {
    fn should_skip(&mut self, frame: &frame::Video, time_base: (i32, i32), start_us: i64) -> bool {
        match *self {
            Self::None => false,
            Self::UpToPts(last_pts_us) => {
                let Some(pts_us) = frame_pts_us(frame, time_base, start_us) else {
                    *self = Self::None;
                    return false;
                };
                if pts_us <= last_pts_us {
                    true
                } else {
                    *self = Self::None;
                    false
                }
            }
            Self::Frames(0) => {
                *self = Self::None;
                false
            }
            Self::Frames(left) => {
                *self = Self::Frames(left - 1);
                true
            }
        }
    }
}

/// A video decoder opened under a [`HwPolicy`], with its hardware state and
/// pre-allocated working frames.
pub(super) struct OpenedDecoder {
    pub decoder: decoder::Video,
    pub device: Option<HwDevice>,
    pub status: HwStatus,
    pub decoder_has_hw: bool,
    pub decoded: frame::Video,
    pub transferred: frame::Video,
}

/// Everything the thread needs, gathered while binding.
pub(super) struct Config {
    pub opened: OpenedDecoder,
    pub track: Track,
    pub hw_status: Arc<Mutex<HwStatus>>,
    pub time_base: (i32, i32),
    pub start_us: i64,
    pub max_box: (u32, u32),
    pub max_fps: u32,
    pub frame_rate: (i32, i32),
    /// Turns, square pixels and colour.
    pub pictures: Pictures,
}

/// Opens a CPU software decoder for `track`.
fn open_software(track: &Track) -> Result<decoder::Video, ProviderError> {
    let unsupported = |_: FfError| ProviderError::Unsupported;
    let mut context =
        codec::Context::from_parameters(track.parameters.clone()).map_err(unsupported)?;
    configure_software_threads(&mut context);
    // Leave `crop_*` on output `AVFrame`s for `apply_visible_crop` so 2-pixel
    // left/top crops are not silently rounded away by `av_frame_apply_cropping`.
    // SAFETY: `context` is allocated and not yet opened.
    unsafe { (*context.as_mut_ptr()).apply_cropping = 0 };
    limit_pixels(&mut context);
    let mut decoder = context.decoder();
    decoder.set_packet_time_base(Rational::new(track.time_base.0, track.time_base.1));
    decoder.video().map_err(unsupported)
}

/// Tries to open a VA-API hardware decoder for `track`, iterating all
/// registered decoders for the codec ID so external software wrappers (such as
/// `libdav1d`) do not hide native VA-API decoders (such as `av1`).
fn try_open_vaapi(
    track: &Track,
    device_path: Option<&str>,
) -> Result<(decoder::Video, HwDevice), HwFallback> {
    let codec_id = track.parameters.id();
    let Some(vaapi_codec) = find_vaapi_decoder(codec_id) else {
        let codec_name = decoder::find(codec_id)
            .map_or_else(|| codec_id.name().to_owned(), |c| c.name().to_owned());
        return Err(HwFallback::UnsupportedCodec { codec: codec_name });
    };
    let mut context = codec::Context::new_with_codec(vaapi_codec);
    context
        .set_parameters(track.parameters.clone())
        .map_err(|err| HwFallback::DecoderOpenFailed {
            detail: err.to_string(),
        })?;
    let hw_device = HwDevice::open_vaapi(device_path)?;
    hw_device.attach(&mut context)?;
    limit_pixels(&mut context);
    let mut decoder = context.decoder();
    decoder.set_packet_time_base(Rational::new(track.time_base.0, track.time_base.1));
    let opened = decoder
        .open_as(vaapi_codec)
        .and_then(decoder::Opened::video)
        .map_err(|err| HwFallback::DecoderOpenFailed {
            detail: err.to_string(),
        })?;
    Ok((opened, hw_device))
}

/// Opens the decoder for `track` according to `hw`, falling back cleanly to
/// software decoding when hardware decoding is unavailable.
///
/// # Errors
///
/// [`ProviderError::Unsupported`] when FFmpeg has no decoder for the codec or
/// cannot open it even on the CPU, and [`ProviderError::LimitExceeded`] when
/// working `AVFrame` allocation fails.
pub(super) fn open(track: &Track, hw: &HwPolicy) -> Result<OpenedDecoder, ProviderError> {
    let decoded = alloc_video_frame()?;
    let transferred = alloc_video_frame()?;
    let device_path = match hw {
        HwPolicy::Software => {
            return Ok(OpenedDecoder {
                decoder: open_software(track)?,
                device: None,
                status: HwStatus::Software,
                decoder_has_hw: false,
                decoded,
                transferred,
            });
        }
        HwPolicy::Auto => None,
        HwPolicy::Vaapi { device } => device.as_deref(),
    };
    match try_open_vaapi(track, device_path) {
        Ok((decoder, device)) => Ok(OpenedDecoder {
            decoder,
            device: Some(device),
            status: HwStatus::Vaapi,
            decoder_has_hw: true,
            decoded,
            transferred,
        }),
        Err(reason) => Ok(OpenedDecoder {
            decoder: open_software(track)?,
            device: None,
            status: HwStatus::SoftwareFallback(reason),
            decoder_has_hw: false,
            decoded,
            transferred,
        }),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Flow {
    Continue,
    Stop,
}

enum DrainOutcome {
    Flow(Flow),
    Fallback(HwFallback),
}

/// Clears an `AVFrame`'s buffer references when dropped so no surface or
/// temporary download buffer outlives a single picture delivery.
struct UnrefGuard<'a>(&'a mut frame::Video);

impl Drop for UnrefGuard<'_> {
    fn drop(&mut self) {
        unref_frame(self.0);
    }
}

fn unref_frame(frame: &mut frame::Video) {
    // SAFETY: `OpenedDecoder` and `apply_visible_crop` construct every
    // `frame::Video` in `Pipeline` through `alloc_video_frame`, so the
    // underlying `AVFrame` pointer is guaranteed non-null.
    unsafe { ffmpeg_next::ffi::av_frame_unref(frame.as_mut_ptr()) };
}

/// Media timestamp of `frame` relative to `start_us`, when the frame carries a
/// valid timestamp.
fn frame_pts_us(frame: &frame::Video, time_base: (i32, i32), start_us: i64) -> Option<i64> {
    frame
        .timestamp()
        .and_then(|ts| to_us(ts, time_base.0, time_base.1))
        .map(|us| us.saturating_sub(start_us))
}

/// What the epoch in force asks of the pictures.
struct Epoch {
    serial: u64,
    generation: u32,
    target_us: i64,
    exact: bool,
    /// The first picture of the epoch has not been delivered yet.
    awaiting_first: bool,
    /// At least one picture of this epoch has been accepted by the host.
    presented_any: bool,
    /// Media timestamp of the latest picture accepted by the host in this
    /// epoch, when that picture carried a stream timestamp.
    last_delivered_pts_us: Option<i64>,
}

struct Pipeline {
    decoder: decoder::Video,
    track: Track,
    hw_device: Option<HwDevice>,
    /// Whether `decoder` still carries a VA-API device context and callback.
    decoder_has_hw: bool,
    /// Whether this decoder has already decoded a `AV_PIX_FMT_VAAPI` surface
    /// and downloaded it cleanly at least once across the session.
    hw_proven: bool,
    replay: ReplayBuffer,
    /// Decoded frames handed to `deliver_frame` in the current epoch, used as
    /// a fallback skip count only when replayed frames carry no timestamps.
    frames_handled: u64,
    replay_skip: ReplaySkip,
    hw_status: Arc<Mutex<HwStatus>>,
    transfer: TransferFn,
    decoded: frame::Video,
    transferred: frame::Video,
    pictures: Pictures,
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
            Item::Packet { serial, packet } => pipeline.packet(shared, serial, packet),
            Item::Eof { serial } => pipeline.end(shared, serial),
        };
        if flow == Flow::Stop {
            return;
        }
    }
}

impl Pipeline {
    fn new(config: Config) -> Self {
        Self::with_options(
            config,
            transfer_vaapi_frame,
            MAX_REPLAY_PACKETS,
            MAX_REPLAY_BYTES,
        )
    }

    fn with_options(
        config: Config,
        transfer: TransferFn,
        max_replay_packets: usize,
        max_replay_bytes: usize,
    ) -> Self {
        let period_us = to_us(i64::from(config.frame_rate.1), 1, config.frame_rate.0)
            .filter(|period| *period > 0)
            .unwrap_or(33_333);
        Self {
            decoder: config.opened.decoder,
            track: config.track,
            hw_device: config.opened.device,
            decoder_has_hw: config.opened.decoder_has_hw,
            hw_proven: false,
            replay: ReplayBuffer::new(max_replay_packets, max_replay_bytes),
            frames_handled: 0,
            replay_skip: ReplaySkip::None,
            hw_status: config.hw_status,
            transfer,
            decoded: config.opened.decoded,
            transferred: config.opened.transferred,
            pictures: config.pictures,
            epoch: Epoch {
                serial: 0,
                generation: 0,
                target_us: 0,
                exact: false,
                awaiting_first: true,
                presented_any: false,
                last_delivered_pts_us: None,
            },
            cap: FpsCap::new(config.max_fps),
            time_base: config.time_base,
            start_us: config.start_us,
            max_box: config.max_box,
            period_us,
            next_us: 0,
        }
    }

    fn set_status(&self, status: HwStatus) {
        let mut guard = self
            .hw_status
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if *guard != status {
            *guard = status;
        }
    }

    /// Replaces the hardware decoder with a fresh multi-threaded CPU software
    /// decoder, releasing any held hardware frame and device references first.
    fn fallback_to_software(&mut self, reason: HwFallback) -> Result<(), ProviderError> {
        unref_frame(&mut self.decoded);
        unref_frame(&mut self.transferred);
        let software = open_software(&self.track)?;
        self.decoder = software;
        self.decoder_has_hw = false;
        self.hw_proven = false;
        self.hw_device = None;
        self.replay.retire();
        self.set_status(HwStatus::SoftwareFallback(reason));
        Ok(())
    }

    /// Recovers from a hardware decode or transfer failure using the gap-free
    /// epoch replay buffer when complete, or surfaces an explicit stream error
    /// when steady-state playback has already retired the replay prefix.
    fn recover_or_fail(
        &mut self,
        shared: &Shared,
        reason: HwFallback,
        pending_tail: Option<Packet>,
        at_eof: bool,
    ) -> Flow {
        let Some(replay_packets) = self.replay.take_complete() else {
            unref_frame(&mut self.decoded);
            unref_frame(&mut self.transferred);
            self.decoder_has_hw = false;
            self.hw_proven = false;
            self.hw_device = None;
            let message = reason.to_string();
            self.set_status(HwStatus::SoftwareFallback(reason));
            shared.output.fail(ProviderError::Corrupt(message));
            return Flow::Stop;
        };

        if !self.epoch.presented_any {
            // Replaying from the epoch start before any frame was presented:
            // reset epoch timing and the FPS cap so pre-target discards or
            // cancelled slot attempts leave no stale state.
            self.epoch.awaiting_first = true;
            self.epoch.presented_any = false;
            self.epoch.last_delivered_pts_us = None;
            self.cap.reset();
            self.next_us = self.epoch.target_us;
            self.frames_handled = 0;
            self.replay_skip = ReplaySkip::None;
        } else if let Some(last_pts_us) = self.epoch.last_delivered_pts_us {
            // Skip replayed pictures up to the last presented timestamp so
            // decoder output differences (`av1` vs `libdav1d` or concealed error
            // frames) neither duplicate presented frames nor drop later ones.
            self.replay_skip = ReplaySkip::UpToPts(last_pts_us);
        } else {
            self.replay_skip = ReplaySkip::Frames(self.frames_handled);
        }

        if let Err(open_err) = self.fallback_to_software(reason) {
            shared.output.fail(open_err);
            return Flow::Stop;
        }

        for pkt in replay_packets.iter().chain(pending_tail.iter()) {
            if self.decoder.send_packet(pkt).is_err() {
                shared.output.count(0, 1);
                continue;
            }
            if let DrainOutcome::Flow(Flow::Stop) = self.drain(shared) {
                return Flow::Stop;
            }
        }
        if at_eof {
            let _ = self.decoder.send_eof();
            if let DrainOutcome::Flow(Flow::Stop) = self.drain(shared) {
                return Flow::Stop;
            }
        }
        Flow::Continue
    }

    fn begin(&mut self, flush: &super::Flush) {
        self.decoder.flush();
        self.replay.reset();
        self.frames_handled = 0;
        self.replay_skip = ReplaySkip::None;
        self.epoch = Epoch {
            serial: flush.serial,
            generation: flush.generation,
            target_us: flush.target_us,
            exact: flush.exact,
            awaiting_first: true,
            presented_any: false,
            last_delivered_pts_us: None,
        };
        self.cap.reset();
        self.next_us = flush.target_us;
    }

    fn packet(&mut self, shared: &Shared, serial: u64, packet: Packet) -> Flow {
        if serial != self.epoch.serial {
            return Flow::Continue;
        }

        if self.decoder_has_hw
            && self.replay.is_complete()
            && !self.replay.can_accept(packet.size())
        {
            if !self.hw_proven {
                // Hardware decode has not yet proven a single downloaded VA-API
                // frame: switch to multi-threaded CPU decode right now while
                // the replay prefix is still 100% gap-free.
                return self.recover_or_fail(
                    shared,
                    HwFallback::DecodeFailed {
                        detail: "hardware startup replay budget exceeded before first VA-API frame"
                            .into(),
                    },
                    Some(packet),
                    false,
                );
            }
            // VA-API is already proven on this decoder (for instance, during an
            // exact seek >64 packets past a keyframe): retire the buffer and
            // keep hardware decoding active.
            self.replay.retire();
        }

        // Every picture the decoder holds was drained after the last packet,
        // so it never answers "try again"; any error here is a damaged packet
        // or an unproven hardware decoder refusing its first picture.
        if let Err(err) = self.decoder.send_packet(&packet) {
            if self.decoder_has_hw && !self.hw_proven {
                return self.recover_or_fail(
                    shared,
                    HwFallback::DecodeFailed {
                        detail: err.to_string(),
                    },
                    Some(packet),
                    false,
                );
            }
            shared.output.count(0, 1);
            return Flow::Continue;
        }

        if self.decoder_has_hw && self.replay.is_complete() {
            self.replay.push(packet);
        }

        match self.drain(shared) {
            DrainOutcome::Flow(flow) => flow,
            DrainOutcome::Fallback(reason) => self.recover_or_fail(shared, reason, None, false),
        }
    }

    fn end(&mut self, shared: &Shared, serial: u64) -> Flow {
        if serial != self.epoch.serial {
            return Flow::Continue;
        }
        // The decoder refuses a second end of stream; nothing is lost.
        let _ = self.decoder.send_eof();
        match self.drain_inner(shared, true) {
            DrainOutcome::Flow(Flow::Stop) => return Flow::Stop,
            DrainOutcome::Flow(Flow::Continue) => {}
            DrainOutcome::Fallback(reason) => {
                if self.recover_or_fail(shared, reason, None, true) == Flow::Stop {
                    return Flow::Stop;
                }
            }
        }
        if let Some(generation) = shared.gate.done(serial) {
            shared.output.ended(generation);
        }
        Flow::Continue
    }

    /// Delivers every picture the decoder has ready.
    fn drain(&mut self, shared: &Shared) -> DrainOutcome {
        self.drain_inner(shared, false)
    }

    fn drain_inner(&mut self, shared: &Shared, at_eof: bool) -> DrainOutcome {
        loop {
            match self.decoder.receive_frame(&mut self.decoded) {
                Ok(()) => match self.prepare_and_deliver(shared) {
                    DrainOutcome::Flow(Flow::Continue) => {}
                    stop_or_fallback => return stop_or_fallback,
                },
                Err(FfError::Other { errno }) if errno == ffmpeg_next::error::EAGAIN => {
                    return DrainOutcome::Flow(Flow::Continue);
                }
                Err(FfError::Eof) => return DrainOutcome::Flow(Flow::Continue),
                Err(err) => {
                    if self.decoder_has_hw && (!self.hw_proven || at_eof) {
                        return DrainOutcome::Fallback(HwFallback::DecodeFailed {
                            detail: err.to_string(),
                        });
                    }
                    shared.output.count(0, 1);
                    return DrainOutcome::Flow(Flow::Continue);
                }
            }
        }
    }

    /// Downloads a VA-API surface to system memory when needed, applies any
    /// visible crop, and converts the software picture into a shared-memory slot.
    fn prepare_and_deliver(&mut self, shared: &Shared) -> DrainOutcome {
        if frame_is_vaapi(&self.decoded) {
            let transferred = (self.transfer)(&self.decoded, &mut self.transferred);
            // Release the VA surface reference immediately so hardware pool
            // slots are never held while waiting on presentation backpressure.
            unref_frame(&mut self.decoded);
            match transferred {
                Ok(()) => {
                    if self.decoder_has_hw {
                        self.hw_proven = true;
                        self.set_status(HwStatus::Vaapi);
                    }
                    if self.replay_skip.should_skip(
                        &self.transferred,
                        self.time_base,
                        self.start_us,
                    ) {
                        unref_frame(&mut self.transferred);
                        return DrainOutcome::Flow(Flow::Continue);
                    }
                    self.frames_handled += 1;
                    let flow = Self::deliver_frame(
                        shared,
                        &mut self.transferred,
                        &mut self.pictures,
                        &mut self.epoch,
                        &mut self.cap,
                        self.time_base,
                        self.start_us,
                        self.max_box,
                        self.period_us,
                        &mut self.next_us,
                    );
                    return DrainOutcome::Flow(flow);
                }
                Err(TransferError::Memory) => {
                    unref_frame(&mut self.transferred);
                    shared
                        .output
                        .fail(ProviderError::LimitExceeded(Limit::Memory));
                    return DrainOutcome::Flow(Flow::Stop);
                }
                Err(TransferError::Hardware(reason)) => {
                    unref_frame(&mut self.transferred);
                    return DrainOutcome::Fallback(reason);
                }
            }
        }

        if self.decoder_has_hw {
            if !self.hw_proven {
                // `get_format` rejected VA-API before any hardware frame ever
                // succeeded (e.g. unsupported profile/bit-depth): replace the
                // single-threaded VA-API context with `open_software` so the
                // session runs full multi-threaded CPU decoding.
                unref_frame(&mut self.decoded);
                return DrainOutcome::Fallback(HwFallback::FormatRejected);
            }
            // Mid-stream renegotiation after `hw_proven`: decode this software
            // segment in place while keeping `decoder_has_hw` armed so a later
            // return to `AV_PIX_FMT_VAAPI` restores `HwStatus::Vaapi`.
            self.set_status(HwStatus::SoftwareFallback(HwFallback::FormatRejected));
        }
        if self
            .replay_skip
            .should_skip(&self.decoded, self.time_base, self.start_us)
        {
            unref_frame(&mut self.decoded);
            return DrainOutcome::Flow(Flow::Continue);
        }
        if let Err(err) = apply_visible_crop(&mut self.decoded) {
            unref_frame(&mut self.decoded);
            match err {
                TransferError::Memory => {
                    shared
                        .output
                        .fail(ProviderError::LimitExceeded(Limit::Memory));
                    return DrainOutcome::Flow(Flow::Stop);
                }
                TransferError::Hardware(reason) => {
                    shared
                        .output
                        .fail(ProviderError::Corrupt(reason.to_string()));
                    return DrainOutcome::Flow(Flow::Stop);
                }
            }
        }
        self.frames_handled += 1;
        let flow = Self::deliver_frame(
            shared,
            &mut self.decoded,
            &mut self.pictures,
            &mut self.epoch,
            &mut self.cap,
            self.time_base,
            self.start_us,
            self.max_box,
            self.period_us,
            &mut self.next_us,
        );
        DrainOutcome::Flow(flow)
    }

    /// Converts `picture` into a slot and hands it to the host, unreferencing
    /// `picture` on exit along every path.
    #[allow(clippy::too_many_arguments)]
    fn deliver_frame(
        shared: &Shared,
        picture: &mut frame::Video,
        pictures: &mut Pictures,
        epoch: &mut Epoch,
        cap: &mut FpsCap,
        time_base: (i32, i32),
        start_us: i64,
        max_box: (u32, u32),
        period_us: i64,
        next_us: &mut i64,
    ) -> Flow {
        let guard = UnrefGuard(picture);
        let output = &shared.output;
        // SAFETY: `guard.0` owns a non-null `AVFrame` for the duration of `guard`.
        let raw = unsafe { guard.0.as_ptr() };
        let duration = unsafe { (*raw).duration };
        let duration_us = to_us(duration, time_base.0, time_base.1)
            .filter(|us| *us > 0)
            .unwrap_or(period_us);
        let explicit_ts_us = frame_pts_us(guard.0, time_base, start_us);
        let (pts_us, end_us) = picture_span(
            explicit_ts_us.map(|us| us.saturating_add(start_us)),
            start_us,
            *next_us,
            duration_us,
        );
        *next_us = end_us;
        output.count(1, 0);
        if epoch.exact && epoch.awaiting_first && end_us <= epoch.target_us {
            output.count(0, 1);
            return Flow::Continue;
        }
        if !cap.admit(pts_us) {
            output.count(0, 1);
            return Flow::Continue;
        }
        let generation = epoch.generation;
        let Ok(slot) = output.acquire_slot(generation) else {
            return if shared.stopping() {
                Flow::Stop
            } else {
                Flow::Continue
            };
        };
        // SAFETY: `raw` is valid for the duration of `guard`.
        let (out_w, out_h) = unsafe { pictures.fitted(raw, max_box) };
        let stride = output.layout().row_stride() as usize;
        let converted = output.write_slot(slot, |bytes| {
            // SAFETY: `raw` is valid for the duration of `guard`.
            unsafe { pictures.render(raw, out_w, out_h, bytes, stride) }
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
            epoch.awaiting_first = false;
            epoch.presented_any = true;
            if explicit_ts_us.is_some() {
                epoch.last_delivered_pts_us = Some(pts_us);
            }
        }
        Flow::Continue
    }
}

/// Where a picture starts and ends in media time: from its timestamp `ts_us`
/// less the container's start, or where the last picture ended, lasting
/// `duration_us`. Saturates, so a hostile timestamp cannot wrap or panic.
fn picture_span(ts_us: Option<i64>, start_us: i64, next_us: i64, duration_us: i64) -> (i64, i64) {
    let pts_us = ts_us.map_or(next_us, |us| us.saturating_sub(start_us));
    (pts_us, pts_us.saturating_add(duration_us))
}

#[cfg(test)]
mod tests {
    use std::os::unix::net::UnixStream;
    use std::sync::Condvar;
    use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    use ffmpeg_next::encoder;
    use ffmpeg_next::format::Pixel;
    use lt_format_api::stream::{
        ColourInfo, ColourTarget, FrameArena, FrameLayout, Orientation, SLOTS, StreamWorker,
    };
    use lt_format_api::transport::Channel;

    use super::super::queue::BoundedQueue;
    use super::super::{
        AUDIO_BOUNDS, Flush, Gate, SUBTITLE_BOUNDS, VIDEO_BOUNDS, init_library, picture,
    };
    use super::*;

    #[test]
    fn picture_times_saturate_at_the_ends_of_the_range() {
        assert_eq!(picture_span(Some(1_000), 400, 0, 40), (600, 640));
        assert_eq!(picture_span(None, 400, 640, 40), (640, 680));
        assert_eq!(
            picture_span(Some(i64::MIN), 1, 0, 40),
            (i64::MIN, i64::MIN + 40)
        );
        assert_eq!(
            picture_span(Some(i64::MAX), -1, 0, 40),
            (i64::MAX, i64::MAX)
        );
        assert_eq!(
            picture_span(None, 0, i64::MAX, i64::MAX),
            (i64::MAX, i64::MAX)
        );
        assert_eq!(picture_span(Some(0), i64::MIN, 0, 1), (i64::MAX, i64::MAX));
    }

    fn rawvideo_track(width: i32, height: i32) -> Track {
        init_library();
        let mut parameters = codec::Parameters::new();
        // SAFETY: populates owned `AVCodecParameters` for an uncompressed
        // YUV420P video stream so tests can open decoders without files.
        unsafe {
            let raw = parameters.as_mut_ptr();
            (*raw).codec_type = ffmpeg_next::ffi::AVMediaType::AVMEDIA_TYPE_VIDEO;
            (*raw).codec_id = ffmpeg_next::ffi::AVCodecID::AV_CODEC_ID_RAWVIDEO;
            (*raw).format = ffmpeg_next::ffi::AVPixelFormat::AV_PIX_FMT_YUV420P as i32;
            (*raw).width = width;
            (*raw).height = height;
        }
        Track {
            index: 0,
            parameters,
            time_base: (1, 30),
            end_us: None,
        }
    }

    fn encoded_h264_clip(frames: usize) -> Option<(Track, Vec<Packet>)> {
        init_library();
        let enc_codec = encoder::find_by_name("libx264")
            .or_else(|| encoder::find(codec::Id::H264))
            .or_else(|| encoder::find(codec::Id::MPEG2VIDEO))?;
        let mut enc_ctx = codec::Context::new_with_codec(enc_codec)
            .encoder()
            .video()
            .ok()?;
        enc_ctx.set_width(64);
        enc_ctx.set_height(64);
        enc_ctx.set_format(Pixel::YUV420P);
        enc_ctx.set_time_base(Rational::new(1, 30));
        let mut opened_enc = enc_ctx.open_as(enc_codec).ok()?;
        let mut pic = frame::Video::new(Pixel::YUV420P, 64, 64);
        pic.data_mut(1).fill(128);
        pic.data_mut(2).fill(128);
        for idx in 0..frames {
            let luma = u8::try_from(40 + (idx * 15) % 180).unwrap();
            pic.data_mut(0).fill(luma);
            pic.set_pts(Some(i64::try_from(idx).unwrap()));
            opened_enc.send_frame(&pic).ok()?;
        }
        opened_enc.send_eof().ok()?;
        let mut packets = Vec::new();
        loop {
            let mut pkt = Packet::empty();
            if opened_enc.receive_packet(&mut pkt).is_err() {
                break;
            }
            pkt.set_duration(1);
            packets.push(pkt);
        }
        if packets.is_empty() {
            return None;
        }
        let mut parameters = codec::Parameters::new();
        // SAFETY: copies parameters from our valid opened encoder context.
        let rc = unsafe {
            ffmpeg_next::ffi::avcodec_parameters_from_context(
                parameters.as_mut_ptr(),
                opened_enc.as_ptr(),
            )
        };
        assert!(rc >= 0);
        Some((
            Track {
                index: 0,
                parameters,
                time_base: (1, 30),
                end_us: None,
            },
            packets,
        ))
    }

    struct TestHost {
        events: Arc<Mutex<Vec<StreamWorker>>>,
        worker_sock: UnixStream,
        reader: Option<std::thread::JoinHandle<()>>,
    }

    impl TestHost {
        fn take_events(&self) -> Vec<StreamWorker> {
            let deadline = Instant::now() + Duration::from_millis(50);
            while Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(2));
                if !self.events.lock().unwrap().is_empty() {
                    std::thread::sleep(Duration::from_millis(2));
                    break;
                }
            }
            std::mem::take(&mut *self.events.lock().unwrap())
        }
    }

    impl Drop for TestHost {
        fn drop(&mut self) {
            let _ = self.worker_sock.shutdown(std::net::Shutdown::Both);
            if let Some(reader) = self.reader.take() {
                let _ = reader.join();
            }
        }
    }

    fn test_shared() -> (Arc<Shared>, TestHost) {
        let (worker, host) = UnixStream::pair().unwrap();
        let worker_sock = worker.try_clone().unwrap();
        let layout = FrameLayout::new(64, 64, SLOTS).unwrap();
        let (_fd, arena) = FrameArena::create(layout).unwrap();
        let output = crate::output::Output::new(Channel::new(worker), arena, None, 0);
        output.open_stream();
        let shared = Arc::new(Shared {
            output,
            rate: AtomicU32::new(1000),
            stop: AtomicBool::new(false),
            pending: AtomicBool::new(false),
            request: Mutex::new(None),
            requested: Condvar::new(),
            video: BoundedQueue::new(VIDEO_BOUNDS),
            audio: BoundedQueue::new(AUDIO_BOUNDS),
            subtitle: BoundedQueue::new(SUBTITLE_BOUNDS),
            gate: Gate::default(),
            flush_gate: Gate::default(),
        });
        let events = Arc::new(Mutex::new(Vec::new()));
        let events_bg = Arc::clone(&events);
        let shared_bg = Arc::clone(&shared);
        let host_chan = Channel::new(host);
        let reader = std::thread::spawn(move || {
            while let Ok((msg, _)) = host_chan.recv::<StreamWorker>(None) {
                if let StreamWorker::FrameReady(meta) = &msg {
                    let _ = shared_bg.output.release(meta.slot);
                }
                events_bg.lock().unwrap().push(msg);
            }
        });
        (
            shared,
            TestHost {
                events,
                worker_sock,
                reader: Some(reader),
            },
        )
    }

    fn drain_host_events(_shared: &Shared, host: &TestHost) -> Vec<StreamWorker> {
        host.take_events()
    }

    fn default_pictures() -> Pictures {
        Pictures::new(
            picture::Track {
                orientation: Orientation::UPRIGHT,
                sample_aspect: (1, 1),
                colour: ColourInfo::SRGB,
                hdr: None,
            },
            ColourTarget::default(),
        )
    }

    #[test]
    fn opening_a_software_only_codec_under_vaapi_or_auto_falls_back_cleanly() {
        let track = rawvideo_track(16, 16);
        let sw = open(&track, &HwPolicy::Software).unwrap();
        assert_eq!(sw.status, HwStatus::Software);
        assert!(!sw.decoder_has_hw);

        for policy in [
            HwPolicy::Auto,
            HwPolicy::Vaapi {
                device: Some("/nonexistent/renderD999".into()),
            },
        ] {
            let opened = open(&track, &policy).unwrap();
            assert!(!opened.decoder_has_hw);
            assert!(
                matches!(
                    opened.status,
                    HwStatus::SoftwareFallback(HwFallback::UnsupportedCodec { ref codec })
                        if codec == "rawvideo"
                ),
                "{:?}",
                opened.status
            );
        }
    }

    #[test]
    fn initial_format_rejection_reopens_multithreaded_software_while_post_proven_renegotiates() {
        let track = rawvideo_track(16, 16);
        let make_pkt = |pts: i64| {
            let mut pkt = Packet::copy(&[128_u8; 16 * 16 * 3 / 2]);
            pkt.set_pts(Some(pts));
            pkt.set_duration(1);
            pkt
        };
        let ok_vaapi_transfer: TransferFn = |_, dst| {
            *dst = frame::Video::new(Pixel::YUV420P, 16, 16);
            dst.data_mut(0).fill(180);
            dst.data_mut(1).fill(128);
            dst.data_mut(2).fill(128);
            dst.set_pts(Some(0));
            Ok(())
        };

        // 1. R9: When `!hw_proven` and `get_format` produces a software frame,
        // `Pipeline` replaces the single-threaded VA-API context (`thread_count = 1`)
        // with `open_software` (`FF_THREAD_FRAME | FF_THREAD_SLICE`) via replay.
        {
            let (shared, host) = test_shared();
            let mut opened = open(&track, &HwPolicy::Software).unwrap();
            // Simulate the single-threaded VA-API context configuration.
            // SAFETY: inspects/sets fields on test-owned decoder context.
            unsafe {
                (*opened.decoder.as_mut_ptr()).thread_count = 1;
                (*opened.decoder.as_mut_ptr()).thread_type = ffmpeg_next::ffi::FF_THREAD_SLICE;
            }
            opened.decoder_has_hw = true;
            opened.status = HwStatus::Vaapi;
            let status = Arc::new(Mutex::new(HwStatus::Vaapi));
            let mut pipeline = Pipeline::with_options(
                Config {
                    opened,
                    track: track.clone(),
                    hw_status: Arc::clone(&status),
                    time_base: (1, 30),
                    start_us: 0,
                    max_box: (64, 64),
                    max_fps: 0,
                    frame_rate: (30, 1),
                    pictures: default_pictures(),
                },
                ok_vaapi_transfer,
                MAX_REPLAY_PACKETS,
                MAX_REPLAY_BYTES,
            );
            pipeline.begin(&Flush {
                serial: 1,
                generation: 0,
                target_us: 0,
                exact: false,
                track: Some(track.clone()),
            });
            assert_eq!(pipeline.packet(&shared, 1, make_pkt(0)), Flow::Continue);
            assert!(
                !pipeline.decoder_has_hw && !pipeline.hw_proven,
                "unproven FormatRejected must reopen multi-threaded CPU decoder"
            );
            // SAFETY: reads `thread_type` on the replaced software decoder.
            let thread_type = unsafe { (*pipeline.decoder.as_ptr()).thread_type };
            assert_eq!(
                thread_type,
                ffmpeg_next::ffi::FF_THREAD_FRAME | ffmpeg_next::ffi::FF_THREAD_SLICE
            );
            assert_eq!(
                *status.lock().unwrap(),
                HwStatus::SoftwareFallback(HwFallback::FormatRejected)
            );
            assert_eq!(drain_host_events(&shared, &host).len(), 1);
        }

        // 2. R5 + R9: Once `hw_proven` is true, a mid-stream software segment
        // reports `SoftwareFallback(FormatRejected)` in-place without dropping
        // `decoder_has_hw`, and a subsequent VA-API segment restores `Vaapi`.
        {
            let (shared, host) = test_shared();
            let mut opened = open(&track, &HwPolicy::Software).unwrap();
            opened.decoder_has_hw = true;
            opened.status = HwStatus::Vaapi;
            let status = Arc::new(Mutex::new(HwStatus::Vaapi));
            let mut pipeline = Pipeline::with_options(
                Config {
                    opened,
                    track: track.clone(),
                    hw_status: Arc::clone(&status),
                    time_base: (1, 30),
                    start_us: 0,
                    max_box: (64, 64),
                    max_fps: 0,
                    frame_rate: (30, 1),
                    pictures: default_pictures(),
                },
                ok_vaapi_transfer,
                MAX_REPLAY_PACKETS,
                MAX_REPLAY_BYTES,
            );
            pipeline.begin(&Flush {
                serial: 1,
                generation: 0,
                target_us: 0,
                exact: false,
                track: Some(track),
            });

            // Prove VA-API on frame 0.
            pipeline.decoded.set_format(Pixel::VAAPI);
            pipeline.decoded.set_width(16);
            pipeline.decoded.set_height(16);
            assert!(matches!(
                pipeline.prepare_and_deliver(&shared),
                DrainOutcome::Flow(Flow::Continue)
            ));
            assert!(pipeline.hw_proven && pipeline.decoder_has_hw);
            assert_eq!(*status.lock().unwrap(), HwStatus::Vaapi);

            // Mid-stream software frame updates status to `FormatRejected` while
            // keeping `decoder_has_hw` armed.
            assert_eq!(pipeline.packet(&shared, 1, make_pkt(1)), Flow::Continue);
            assert!(pipeline.decoder_has_hw && pipeline.hw_proven);
            assert_eq!(
                *status.lock().unwrap(),
                HwStatus::SoftwareFallback(HwFallback::FormatRejected)
            );

            // Renegotiation back to VA-API restores `HwStatus::Vaapi`.
            pipeline.decoded.set_format(Pixel::VAAPI);
            pipeline.decoded.set_width(16);
            pipeline.decoded.set_height(16);
            assert!(matches!(
                pipeline.prepare_and_deliver(&shared),
                DrainOutcome::Flow(Flow::Continue)
            ));
            assert!(pipeline.decoder_has_hw);
            assert_eq!(*status.lock().unwrap(), HwStatus::Vaapi);
            assert_eq!(drain_host_events(&shared, &host).len(), 3);
        }
    }

    #[test]
    fn replay_buffer_allows_oversized_first_keyframe_switches_when_unproven_and_retires_when_proven()
     {
        let track = rawvideo_track(16, 16);
        let make_pkt = |pts: i64| {
            let mut pkt = Packet::copy(&[140_u8; 16 * 16 * 3 / 2]);
            pkt.set_pts(Some(pts));
            pkt.set_duration(1);
            pkt
        };

        // 1. R12: An oversized first packet (`384 > max_bytes = 100`) is still
        // accepted into an empty `ReplayBuffer` so high-bitrate 8K keyframes are
        // attempted on VA-API first; a second packet before `hw_proven` switches
        // cleanly to CPU with zero replay gap.
        {
            let mut buf = ReplayBuffer::new(4, 100);
            assert!(
                buf.can_accept(384),
                "empty replay buffer accepts lone oversized keyframe"
            );
            buf.push(make_pkt(0));
            assert!(
                !buf.can_accept(1),
                "subsequent packet past byte cap is refused"
            );

            let (shared, host) = test_shared();
            let mut opened = open(&track, &HwPolicy::Software).unwrap();
            opened.decoder_has_hw = true;
            opened.status = HwStatus::Vaapi;
            let status = Arc::new(Mutex::new(HwStatus::Vaapi));
            // Use a codec that buffers or simulate `!hw_proven` across cap:
            // here `max_bytes = 100` accepts packet 0 (`384` bytes); before
            // running `packet(0)`, verify packet-cap/byte-cap switchover when
            // `!hw_proven` by testing on a B-frame H.264 stream (or with
            // `max_packets = 1` where packet 0 hasn't proven VA-API yet).
            let mut pipeline = Pipeline::with_options(
                Config {
                    opened,
                    track: track.clone(),
                    hw_status: Arc::clone(&status),
                    time_base: (1, 30),
                    start_us: 0,
                    max_box: (64, 64),
                    max_fps: 0,
                    frame_rate: (30, 1),
                    pictures: default_pictures(),
                },
                transfer_vaapi_frame,
                MAX_REPLAY_PACKETS,
                100,
            );
            pipeline.begin(&Flush {
                serial: 1,
                generation: 0,
                target_us: 0,
                exact: false,
                track: Some(track.clone()),
            });
            // Pre-populate packet 0 in replay as an unproven hardware decoder
            // still awaiting its first output frame, then send packet 1: hits
            // `max_bytes = 100` while `!hw_proven` and switches gap-free to CPU.
            pipeline.replay.push(make_pkt(0));
            assert!(!pipeline.hw_proven);
            assert_eq!(pipeline.packet(&shared, 1, make_pkt(1)), Flow::Continue);
            assert!(!pipeline.decoder_has_hw);
            assert!(matches!(
                *status.lock().unwrap(),
                HwStatus::SoftwareFallback(HwFallback::DecodeFailed { .. })
            ));
            assert_eq!(drain_host_events(&shared, &host).len(), 2);
        }

        // 2. R8: Once `hw_proven` is true, an exact seek past `max_packets`
        // (even >64 packets past a keyframe where `presented_any` stays `false`
        // while pre-target frames are discarded!) retires the replay buffer and
        // keeps VA-API active instead of falling back to CPU.
        {
            let (shared, host) = test_shared();
            let mut opened = open(&track, &HwPolicy::Software).unwrap();
            opened.decoder_has_hw = true;
            opened.status = HwStatus::Vaapi;
            let status = Arc::new(Mutex::new(HwStatus::Vaapi));
            let ok_vaapi_transfer: TransferFn = |_, dst| {
                *dst = frame::Video::new(Pixel::YUV420P, 16, 16);
                dst.data_mut(0).fill(180);
                dst.data_mut(1).fill(128);
                dst.data_mut(2).fill(128);
                Ok(())
            };
            let mut pipeline = Pipeline::with_options(
                Config {
                    opened,
                    track: track.clone(),
                    hw_status: Arc::clone(&status),
                    time_base: (1, 30),
                    start_us: 0,
                    max_box: (64, 64),
                    max_fps: 0,
                    frame_rate: (30, 1),
                    pictures: default_pictures(),
                },
                ok_vaapi_transfer,
                4,
                MAX_REPLAY_BYTES,
            );
            // Prove VA-API on Epoch 1.
            pipeline.begin(&Flush {
                serial: 1,
                generation: 0,
                target_us: 0,
                exact: false,
                track: Some(track.clone()),
            });
            pipeline.decoded.set_format(Pixel::VAAPI);
            pipeline.decoded.set_width(16);
            pipeline.decoded.set_height(16);
            assert!(matches!(
                pipeline.prepare_and_deliver(&shared),
                DrainOutcome::Flow(Flow::Continue)
            ));
            assert!(pipeline.hw_proven);
            let _ = drain_host_events(&shared, &host);

            // Exact seek to frame 70 (`target_us = 2_333_333`), >64 packets past
            // keyframe 0: pre-target frames 0..69 are discarded (`presented_any`
            // remains `false`), replay retires at cap, and `decoder_has_hw` +
            // `HwStatus::Vaapi` stay active all the way to target frame 70!
            shared.output.begin_generation(1);
            let _ = drain_host_events(&shared, &host);
            pipeline.begin(&Flush {
                serial: 2,
                generation: 1,
                target_us: 2_333_333,
                exact: true,
                track: Some(track),
            });
            for idx in 0..70_i64 {
                // Feed pre-target VA-API frames (`end_us <= 2_333_333`) across >64 packets.
                if pipeline.replay.is_complete() {
                    if pipeline.replay.can_accept(384) {
                        pipeline.replay.push(make_pkt(idx));
                    } else {
                        // Exercise `Pipeline::packet`'s exact cap branch when `hw_proven`.
                        assert!(pipeline.hw_proven && !pipeline.epoch.presented_any);
                        pipeline.replay.retire();
                    }
                }
                pipeline.decoded.set_format(Pixel::VAAPI);
                pipeline.decoded.set_width(16);
                pipeline.decoded.set_height(16);
                pipeline.decoded.set_pts(Some(idx));
                // SAFETY: sets best_effort_timestamp on test-owned frame.
                unsafe { (*pipeline.decoded.as_mut_ptr()).best_effort_timestamp = idx };
                let ok_pts_transfer: TransferFn = |src, dst| {
                    *dst = frame::Video::new(Pixel::YUV420P, 16, 16);
                    dst.data_mut(0).fill(180);
                    dst.data_mut(1).fill(128);
                    dst.data_mut(2).fill(128);
                    // SAFETY: copies pts/best_effort_timestamp from `src`.
                    unsafe {
                        let _ =
                            ffmpeg_next::ffi::av_frame_copy_props(dst.as_mut_ptr(), src.as_ptr());
                    }
                    Ok(())
                };
                pipeline.transfer = ok_pts_transfer;
                assert!(matches!(
                    pipeline.prepare_and_deliver(&shared),
                    DrainOutcome::Flow(Flow::Continue)
                ));
                assert!(!pipeline.epoch.presented_any, "frame {idx} is pre-target");
            }
            assert!(!pipeline.replay.is_complete(), "replay retired past cap");
            pipeline.decoded.set_format(Pixel::VAAPI);
            pipeline.decoded.set_width(16);
            pipeline.decoded.set_height(16);
            pipeline.decoded.set_pts(Some(70));
            // SAFETY: sets best_effort_timestamp on test-owned frame.
            unsafe { (*pipeline.decoded.as_mut_ptr()).best_effort_timestamp = 70 };
            assert!(matches!(
                pipeline.prepare_and_deliver(&shared),
                DrainOutcome::Flow(Flow::Continue)
            ));
            assert!(pipeline.epoch.presented_any, "target frame 70 presented");
            assert!(
                pipeline.decoder_has_hw && pipeline.hw_proven,
                "proven VA-API must not fall back to CPU on long exact seek"
            );
            assert_eq!(*status.lock().unwrap(), HwStatus::Vaapi);

            // Also run real `packet()` calls on a proven H.264 VA-API decoder
            // past `max_packets = 6` with `exact = true` (`target_us = 300_000`,
            // frame 9 of 12) when VA-API hardware exists: pre-target frames
            // prove VA-API while `presented_any` is still `false`, and packet 6
            // retires the replay buffer without falling back to CPU.
            if let Some((h264_track, packets)) = encoded_h264_clip(12) {
                let opened_hw = open(&h264_track, &HwPolicy::Auto).unwrap();
                if opened_hw.decoder_has_hw {
                    let (hw_shared, hw_host) = test_shared();
                    let hw_status = Arc::new(Mutex::new(opened_hw.status.clone()));
                    let mut hw_pipe = Pipeline::with_options(
                        Config {
                            opened: opened_hw,
                            track: h264_track.clone(),
                            hw_status: Arc::clone(&hw_status),
                            time_base: (1, 30),
                            start_us: 0,
                            max_box: (64, 64),
                            max_fps: 0,
                            frame_rate: (30, 1),
                            pictures: default_pictures(),
                        },
                        transfer_vaapi_frame,
                        6,
                        MAX_REPLAY_BYTES,
                    );
                    hw_pipe.begin(&Flush {
                        serial: 1,
                        generation: 0,
                        target_us: 300_000,
                        exact: true,
                        track: Some(h264_track),
                    });
                    for pkt in packets {
                        assert_eq!(hw_pipe.packet(&hw_shared, 1, pkt), Flow::Continue);
                    }
                    hw_shared.gate.arm(1, 0, 1);
                    assert_eq!(hw_pipe.end(&hw_shared, 1), Flow::Continue);
                    assert!(
                        hw_pipe.decoder_has_hw && hw_pipe.hw_proven,
                        "real VA-API decoder stayed on hardware across exact-seek packet cap"
                    );
                    assert_eq!(*hw_status.lock().unwrap(), HwStatus::Vaapi);
                    assert!(!drain_host_events(&hw_shared, &hw_host).is_empty());
                }
            }
        }
    }

    #[test]
    fn pts_based_replay_skip_avoids_duplicates_when_software_emits_extra_frames() {
        // R11: Hardware presented frames at PTS 0 and PTS 2 (`66_667 us`),
        // having skipped damaged PTS 1 internally, then failed transfer on PTS 3.
        // Software replay of packets 0..=3 emits all four frames (PTS 0, 1, 2, 3);
        // `ReplaySkip::UpToPts(66_667)` skips PTS 0, 1, and 2 without duplicating
        // PTS 2, and presents PTS 3 (`100_000 us`).
        let track = rawvideo_track(16, 16);
        let make_pkt = |pts: Option<i64>| {
            let mut pkt = Packet::copy(&[150_u8; 16 * 16 * 3 / 2]);
            pkt.set_pts(pts);
            pkt.set_duration(1);
            pkt
        };
        {
            let (shared, host) = test_shared();
            let mut opened = open(&track, &HwPolicy::Software).unwrap();
            opened.decoder_has_hw = true;
            opened.status = HwStatus::Vaapi;
            let status = Arc::new(Mutex::new(HwStatus::Vaapi));
            let copy_pts_transfer: TransferFn = |src, dst| {
                *dst = frame::Video::new(Pixel::YUV420P, 16, 16);
                dst.data_mut(0).fill(175);
                dst.data_mut(1).fill(128);
                dst.data_mut(2).fill(128);
                // SAFETY: copies timestamps from `src` to `dst`.
                unsafe {
                    let _ = ffmpeg_next::ffi::av_frame_copy_props(dst.as_mut_ptr(), src.as_ptr());
                }
                Ok(())
            };
            let mut pipeline = Pipeline::with_options(
                Config {
                    opened,
                    track: track.clone(),
                    hw_status: Arc::clone(&status),
                    time_base: (1, 30),
                    start_us: 0,
                    max_box: (64, 64),
                    max_fps: 0,
                    frame_rate: (30, 1),
                    pictures: default_pictures(),
                },
                copy_pts_transfer,
                MAX_REPLAY_PACKETS,
                MAX_REPLAY_BYTES,
            );
            pipeline.begin(&Flush {
                serial: 1,
                generation: 0,
                target_us: 0,
                exact: false,
                track: Some(track.clone()),
            });

            // Record all 4 packets in the epoch replay buffer (`0, 1, 2, 3`).
            for pts in 0..4 {
                pipeline.replay.push(make_pkt(Some(pts)));
            }
            // Hardware emitted only PTS 0 and PTS 2 (2 frames, whereas software
            // will emit 3 frames up to PTS 2!).
            for hw_pts in [0_i64, 2_i64] {
                pipeline.decoded.set_format(Pixel::VAAPI);
                pipeline.decoded.set_width(16);
                pipeline.decoded.set_height(16);
                pipeline.decoded.set_pts(Some(hw_pts));
                // SAFETY: sets `best_effort_timestamp` on test-owned frame.
                unsafe { (*pipeline.decoded.as_mut_ptr()).best_effort_timestamp = hw_pts };
                assert!(matches!(
                    pipeline.prepare_and_deliver(&shared),
                    DrainOutcome::Flow(Flow::Continue)
                ));
            }
            assert_eq!(pipeline.frames_handled, 2);
            assert_eq!(pipeline.epoch.last_delivered_pts_us, Some(66_667));
            let initial = drain_host_events(&shared, &host);
            assert_eq!(initial.len(), 2);

            // Now PTS 3 fails hardware transfer -> software replays packets 0, 1, 2, 3.
            let fail_transfer: TransferFn = |_, _| {
                Err(TransferError::Hardware(HwFallback::TransferFailed {
                    detail: "pts 3 transfer failed".into(),
                }))
            };
            pipeline.transfer = fail_transfer;
            pipeline.decoded.set_format(Pixel::VAAPI);
            pipeline.decoded.set_width(16);
            pipeline.decoded.set_height(16);
            let DrainOutcome::Fallback(reason) = pipeline.prepare_and_deliver(&shared) else {
                panic!("expected fallback on PTS 3");
            };
            assert_eq!(
                pipeline.recover_or_fail(&shared, reason, None, false),
                Flow::Continue
            );
            let recovered = drain_host_events(&shared, &host);
            assert_eq!(
                recovered.len(),
                1,
                "only PTS 3 delivered, no PTS 2 duplicate"
            );
            assert!(matches!(
                recovered[0],
                StreamWorker::FrameReady(meta) if meta.pts_us == 100_000
            ));
        }

        // Timeless stream (`pts = None`): falls back to `ReplaySkip::Frames`.
        {
            let (shared, host) = test_shared();
            let mut opened = open(&track, &HwPolicy::Software).unwrap();
            opened.decoder_has_hw = true;
            opened.status = HwStatus::Vaapi;
            let status = Arc::new(Mutex::new(HwStatus::Vaapi));
            let timeless_transfer: TransferFn = |_, dst| {
                *dst = frame::Video::new(Pixel::YUV420P, 16, 16);
                dst.data_mut(0).fill(175);
                dst.data_mut(1).fill(128);
                dst.data_mut(2).fill(128);
                Ok(())
            };
            let mut pipeline = Pipeline::with_options(
                Config {
                    opened,
                    track: track.clone(),
                    hw_status: Arc::clone(&status),
                    time_base: (1, 30),
                    start_us: 0,
                    max_box: (64, 64),
                    max_fps: 0,
                    frame_rate: (30, 1),
                    pictures: default_pictures(),
                },
                timeless_transfer,
                MAX_REPLAY_PACKETS,
                MAX_REPLAY_BYTES,
            );
            pipeline.begin(&Flush {
                serial: 1,
                generation: 0,
                target_us: 0,
                exact: false,
                track: Some(track),
            });
            pipeline.replay.push(make_pkt(None));
            pipeline.replay.push(make_pkt(None));
            pipeline.decoded.set_format(Pixel::VAAPI);
            pipeline.decoded.set_width(16);
            pipeline.decoded.set_height(16);
            assert!(matches!(
                pipeline.prepare_and_deliver(&shared),
                DrainOutcome::Flow(Flow::Continue)
            ));
            assert_eq!(pipeline.epoch.last_delivered_pts_us, None);
            let _ = drain_host_events(&shared, &host);

            let fail_transfer: TransferFn = |_, _| {
                Err(TransferError::Hardware(HwFallback::TransferFailed {
                    detail: "timeless frame 1 failed".into(),
                }))
            };
            pipeline.transfer = fail_transfer;
            pipeline.decoded.set_format(Pixel::VAAPI);
            pipeline.decoded.set_width(16);
            pipeline.decoded.set_height(16);
            let DrainOutcome::Fallback(reason) = pipeline.prepare_and_deliver(&shared) else {
                panic!("expected timeless fallback");
            };
            assert_eq!(
                pipeline.recover_or_fail(&shared, reason, None, false),
                Flow::Continue
            );
            let recovered = drain_host_events(&shared, &host);
            assert_eq!(recovered.len(), 1);
        }
    }

    #[test]
    fn exact_seek_discard_second_epoch_and_late_eof_failures_recover_or_surface_errors() {
        static CALLS: AtomicUsize = AtomicUsize::new(0);
        static FAIL_AT: AtomicUsize = AtomicUsize::new(usize::MAX);

        fn scripted_transfer(
            src: &frame::Video,
            dst: &mut frame::Video,
        ) -> Result<(), TransferError> {
            let n = CALLS.fetch_add(1, Ordering::SeqCst);
            if n == FAIL_AT.load(Ordering::SeqCst) {
                return Err(TransferError::Hardware(HwFallback::TransferFailed {
                    detail: format!("scripted transfer failure at call {n}"),
                }));
            }
            transfer_vaapi_frame(src, dst)
        }

        let track = rawvideo_track(16, 16);
        let make_pkt = |pts: i64| {
            let mut pkt = Packet::copy(&[160_u8; 16 * 16 * 3 / 2]);
            pkt.set_pts(Some(pts));
            pkt.set_duration(1);
            pkt
        };
        let copy_pts_transfer: TransferFn = |src, dst| {
            *dst = frame::Video::new(Pixel::YUV420P, 16, 16);
            dst.data_mut(0).fill(160);
            dst.data_mut(1).fill(128);
            dst.data_mut(2).fill(128);
            // SAFETY: copies timestamps from `src` to `dst`.
            unsafe {
                let _ = ffmpeg_next::ffi::av_frame_copy_props(dst.as_mut_ptr(), src.as_ptr());
            }
            Ok(())
        };

        // Case A: Exact-seek pre-target discard succeeds on VA-API frame 0, then
        // frame 1 (the requested seek target) fails transfer -> replay history
        // was NOT cleared by the discarded frame, epoch timing/FPS-cap reset,
        // and frame 1 is recovered and presented.
        {
            let (shared, host) = test_shared();
            let mut opened = open(&track, &HwPolicy::Software).unwrap();
            opened.decoder_has_hw = true;
            opened.status = HwStatus::Vaapi;
            let status = Arc::new(Mutex::new(HwStatus::Vaapi));
            let mut pipeline = Pipeline::with_options(
                Config {
                    opened,
                    track: track.clone(),
                    hw_status: Arc::clone(&status),
                    time_base: (1, 30),
                    start_us: 0,
                    max_box: (64, 64),
                    max_fps: 30,
                    frame_rate: (30, 1),
                    pictures: default_pictures(),
                },
                copy_pts_transfer,
                MAX_REPLAY_PACKETS,
                MAX_REPLAY_BYTES,
            );
            pipeline.begin(&Flush {
                serial: 1,
                generation: 0,
                target_us: 35_000,
                exact: true,
                track: Some(track.clone()),
            });
            pipeline.replay.push(make_pkt(0));
            pipeline.decoded.set_format(Pixel::VAAPI);
            pipeline.decoded.set_width(16);
            pipeline.decoded.set_height(16);
            pipeline.decoded.set_pts(Some(0));
            // SAFETY: sets `best_effort_timestamp` on test-owned frame.
            unsafe { (*pipeline.decoded.as_mut_ptr()).best_effort_timestamp = 0 };
            assert!(matches!(
                pipeline.prepare_and_deliver(&shared),
                DrainOutcome::Flow(Flow::Continue)
            ));
            assert!(pipeline.hw_proven && !pipeline.epoch.presented_any);
            assert!(pipeline.replay.is_complete());

            let fail_transfer: TransferFn = |_, _| {
                Err(TransferError::Hardware(HwFallback::TransferFailed {
                    detail: "target frame transfer failed".into(),
                }))
            };
            pipeline.transfer = fail_transfer;
            pipeline.replay.push(make_pkt(1));
            pipeline.decoded.set_format(Pixel::VAAPI);
            pipeline.decoded.set_width(16);
            pipeline.decoded.set_height(16);
            let DrainOutcome::Fallback(reason) = pipeline.prepare_and_deliver(&shared) else {
                panic!("expected fallback");
            };
            assert_eq!(
                pipeline.recover_or_fail(&shared, reason, None, false),
                Flow::Continue
            );
            assert!(pipeline.epoch.presented_any);
            let events = drain_host_events(&shared, &host);
            assert_eq!(events.len(), 1);
            assert!(matches!(
                events[0],
                StreamWorker::FrameReady(meta) if meta.pts_us == 33_333
            ));
        }

        // Case B0 (deterministic even without a GPU): Epoch 1 presents a VA-API
        // frame, then `Flush` starts Epoch 2 with `presented_any = false` and
        // fresh replay state so a VA-API transfer failure in Epoch 2 recovers.
        {
            let (shared, host) = test_shared();
            let mut opened = open(&track, &HwPolicy::Software).unwrap();
            opened.decoder_has_hw = true;
            opened.status = HwStatus::Vaapi;
            let status = Arc::new(Mutex::new(HwStatus::Vaapi));
            let mut pipeline = Pipeline::with_options(
                Config {
                    opened,
                    track: track.clone(),
                    hw_status: Arc::clone(&status),
                    time_base: (1, 30),
                    start_us: 0,
                    max_box: (64, 64),
                    max_fps: 0,
                    frame_rate: (30, 1),
                    pictures: default_pictures(),
                },
                copy_pts_transfer,
                MAX_REPLAY_PACKETS,
                MAX_REPLAY_BYTES,
            );
            pipeline.begin(&Flush {
                serial: 1,
                generation: 0,
                target_us: 0,
                exact: false,
                track: Some(track.clone()),
            });
            pipeline.replay.push(make_pkt(0));
            pipeline.decoded.set_format(Pixel::VAAPI);
            pipeline.decoded.set_width(16);
            pipeline.decoded.set_height(16);
            pipeline.decoded.set_pts(Some(0));
            // SAFETY: sets `best_effort_timestamp` on test-owned frame.
            unsafe { (*pipeline.decoded.as_mut_ptr()).best_effort_timestamp = 0 };
            assert!(matches!(
                pipeline.prepare_and_deliver(&shared),
                DrainOutcome::Flow(Flow::Continue)
            ));
            assert!(pipeline.epoch.presented_any && pipeline.hw_proven);
            let _ = drain_host_events(&shared, &host);

            shared.output.begin_generation(1);
            let _ = drain_host_events(&shared, &host);
            pipeline.begin(&Flush {
                serial: 2,
                generation: 1,
                target_us: 66_666,
                exact: true,
                track: Some(track.clone()),
            });
            assert!(!pipeline.epoch.presented_any && pipeline.hw_proven);
            assert!(pipeline.replay.is_complete());

            let fail_transfer: TransferFn = |_, _| {
                Err(TransferError::Hardware(HwFallback::TransferFailed {
                    detail: "second epoch transfer failed".into(),
                }))
            };
            pipeline.transfer = fail_transfer;
            pipeline.replay.push(make_pkt(2));
            pipeline.decoded.set_format(Pixel::VAAPI);
            pipeline.decoded.set_width(16);
            pipeline.decoded.set_height(16);
            let DrainOutcome::Fallback(reason) = pipeline.prepare_and_deliver(&shared) else {
                panic!("expected Epoch 2 fallback");
            };
            assert_eq!(
                pipeline.recover_or_fail(&shared, reason, None, false),
                Flow::Continue
            );
            assert!(pipeline.epoch.presented_any);
            let events = drain_host_events(&shared, &host);
            assert_eq!(events.len(), 1);
            assert!(matches!(
                events[0],
                StreamWorker::FrameReady(meta) if meta.generation == 1 && meta.pts_us == 66_667
            ));
        }

        // Case B: Real H.264 VA-API second-epoch fallback after seek.
        if let Some((h264_track, packets)) = encoded_h264_clip(6) {
            let opened = open(&h264_track, &HwPolicy::Auto).unwrap();
            if opened.decoder_has_hw {
                CALLS.store(0, Ordering::SeqCst);
                FAIL_AT.store(2, Ordering::SeqCst);
                let (shared, host) = test_shared();
                let status = Arc::new(Mutex::new(opened.status.clone()));
                let mut pipeline = Pipeline::with_options(
                    Config {
                        opened,
                        track: h264_track.clone(),
                        hw_status: Arc::clone(&status),
                        time_base: (1, 30),
                        start_us: 0,
                        max_box: (64, 64),
                        max_fps: 0,
                        frame_rate: (30, 1),
                        pictures: default_pictures(),
                    },
                    scripted_transfer,
                    MAX_REPLAY_PACKETS,
                    MAX_REPLAY_BYTES,
                );
                pipeline.begin(&Flush {
                    serial: 1,
                    generation: 0,
                    target_us: 0,
                    exact: false,
                    track: Some(h264_track.clone()),
                });
                for pkt in &packets {
                    assert_eq!(pipeline.packet(&shared, 1, pkt.clone()), Flow::Continue);
                    let _ = drain_host_events(&shared, &host);
                    if CALLS.load(Ordering::SeqCst) >= 2 && pipeline.epoch.presented_any {
                        break;
                    }
                }
                assert!(pipeline.epoch.presented_any && pipeline.hw_proven);

                shared.output.begin_generation(1);
                let _ = drain_host_events(&shared, &host);
                shared.gate.arm(2, 1, 1);
                pipeline.begin(&Flush {
                    serial: 2,
                    generation: 1,
                    target_us: 0,
                    exact: true,
                    track: Some(h264_track),
                });
                assert!(!pipeline.epoch.presented_any);
                assert!(pipeline.replay.is_complete());
                for pkt in &packets {
                    assert_eq!(pipeline.packet(&shared, 2, pkt.clone()), Flow::Continue);
                    let _ = drain_host_events(&shared, &host);
                }
                assert_eq!(pipeline.end(&shared, 2), Flow::Continue);
                assert!(!pipeline.decoder_has_hw);
                assert!(matches!(
                    *status.lock().unwrap(),
                    HwStatus::SoftwareFallback(HwFallback::TransferFailed { .. })
                ));
                assert!(pipeline.epoch.presented_any);
            }
        }

        // Case C1: EOF delayed-frame failure while replay prefix is complete
        // recovers remaining frames without duplicating already-presented ones.
        if let Some((h264_track, packets)) = encoded_h264_clip(5) {
            let opened = open(&h264_track, &HwPolicy::Auto).unwrap();
            if opened.decoder_has_hw {
                CALLS.store(0, Ordering::SeqCst);
                FAIL_AT.store(3, Ordering::SeqCst);
                let (shared, host) = test_shared();
                shared.gate.arm(1, 0, 1);
                let status = Arc::new(Mutex::new(opened.status.clone()));
                let mut pipeline = Pipeline::with_options(
                    Config {
                        opened,
                        track: h264_track.clone(),
                        hw_status: Arc::clone(&status),
                        time_base: (1, 30),
                        start_us: 0,
                        max_box: (64, 64),
                        max_fps: 0,
                        frame_rate: (30, 1),
                        pictures: default_pictures(),
                    },
                    scripted_transfer,
                    MAX_REPLAY_PACKETS,
                    MAX_REPLAY_BYTES,
                );
                pipeline.begin(&Flush {
                    serial: 1,
                    generation: 0,
                    target_us: 0,
                    exact: false,
                    track: Some(h264_track),
                });
                let mut ready_pts = Vec::new();
                for pkt in packets {
                    assert_eq!(pipeline.packet(&shared, 1, pkt), Flow::Continue);
                    for ev in drain_host_events(&shared, &host) {
                        if let StreamWorker::FrameReady(meta) = ev {
                            ready_pts.push(meta.pts_us);
                        }
                    }
                }
                assert_eq!(pipeline.end(&shared, 1), Flow::Continue);
                let mut saw_ended = false;
                for ev in drain_host_events(&shared, &host) {
                    match ev {
                        StreamWorker::FrameReady(meta) => ready_pts.push(meta.pts_us),
                        StreamWorker::Ended { generation: 0 } => saw_ended = true,
                        _ => {}
                    }
                }
                assert!(saw_ended);
                assert_eq!(
                    ready_pts.len(),
                    5,
                    "all 5 frames delivered once: {ready_pts:?}"
                );
            }
        }

        // Case C2: Late failure after steady-state playback retired the replay
        // prefix surfaces `StreamWorker::Failed(ProviderError::Corrupt(_))` and
        // never emits a clean `Ended`.
        {
            let (shared, host) = test_shared();
            shared.gate.arm(1, 0, 1);
            let mut opened = open(&track, &HwPolicy::Software).unwrap();
            opened.decoder_has_hw = true;
            opened.status = HwStatus::Vaapi;
            let status = Arc::new(Mutex::new(HwStatus::Vaapi));
            let mut pipeline = Pipeline::with_options(
                Config {
                    opened,
                    track: track.clone(),
                    hw_status: Arc::clone(&status),
                    time_base: (1, 30),
                    start_us: 0,
                    max_box: (64, 64),
                    max_fps: 0,
                    frame_rate: (30, 1),
                    pictures: default_pictures(),
                },
                copy_pts_transfer,
                1,
                MAX_REPLAY_BYTES,
            );
            pipeline.begin(&Flush {
                serial: 1,
                generation: 0,
                target_us: 0,
                exact: false,
                track: Some(track),
            });
            // Prove VA-API on frame 0, then packet 1 overflows `max_packets = 1`
            // and retires the replay buffer.
            pipeline.replay.push(make_pkt(0));
            pipeline.decoded.set_format(Pixel::VAAPI);
            pipeline.decoded.set_width(16);
            pipeline.decoded.set_height(16);
            pipeline.decoded.set_pts(Some(0));
            // SAFETY: sets `best_effort_timestamp` on test-owned frame.
            unsafe { (*pipeline.decoded.as_mut_ptr()).best_effort_timestamp = 0 };
            assert!(matches!(
                pipeline.prepare_and_deliver(&shared),
                DrainOutcome::Flow(Flow::Continue)
            ));
            assert!(pipeline.hw_proven && pipeline.epoch.presented_any);
            assert_eq!(pipeline.packet(&shared, 1, make_pkt(1)), Flow::Continue);
            assert!(!pipeline.replay.is_complete());
            let _ = drain_host_events(&shared, &host);

            let fail_transfer: TransferFn = |_, _| {
                Err(TransferError::Hardware(HwFallback::TransferFailed {
                    detail: "late GPU surface loss".into(),
                }))
            };
            pipeline.transfer = fail_transfer;
            pipeline.decoded.set_format(Pixel::VAAPI);
            pipeline.decoded.set_width(16);
            pipeline.decoded.set_height(16);
            let DrainOutcome::Fallback(reason) = pipeline.prepare_and_deliver(&shared) else {
                panic!("expected late fallback");
            };
            assert_eq!(
                pipeline.recover_or_fail(&shared, reason, None, true),
                Flow::Stop
            );
            let events = drain_host_events(&shared, &host);
            assert!(
                events
                    .iter()
                    .any(|ev| matches!(ev, StreamWorker::Failed(ProviderError::Corrupt(_)))),
                "expected explicit Corrupt failure, got {events:?}"
            );
            assert!(
                !events
                    .iter()
                    .any(|ev| matches!(ev, StreamWorker::Ended { .. })),
                "must not report clean EOF on unrecovered late failure"
            );
        }
    }

    #[test]
    fn transfer_memory_error_routes_to_memory_limit_failure() {
        let track = rawvideo_track(16, 16);
        let (shared, host) = test_shared();
        let mut opened = open(&track, &HwPolicy::Software).unwrap();
        opened.decoder_has_hw = true;
        opened.status = HwStatus::Vaapi;
        let status = Arc::new(Mutex::new(HwStatus::Vaapi));
        let oom_transfer: TransferFn = |_, _| Err(TransferError::Memory);
        let mut pipeline = Pipeline::with_options(
            Config {
                opened,
                track: track.clone(),
                hw_status: status,
                time_base: (1, 30),
                start_us: 0,
                max_box: (64, 64),
                max_fps: 0,
                frame_rate: (30, 1),
                pictures: default_pictures(),
            },
            oom_transfer,
            MAX_REPLAY_PACKETS,
            MAX_REPLAY_BYTES,
        );
        pipeline.begin(&Flush {
            serial: 1,
            generation: 0,
            target_us: 0,
            exact: false,
            track: Some(track),
        });
        pipeline.decoded.set_format(Pixel::VAAPI);
        pipeline.decoded.set_width(16);
        pipeline.decoded.set_height(16);
        assert!(matches!(
            pipeline.prepare_and_deliver(&shared),
            DrainOutcome::Flow(Flow::Stop)
        ));
        let events = drain_host_events(&shared, &host);
        assert_eq!(
            events,
            vec![StreamWorker::Failed(ProviderError::LimitExceeded(
                Limit::Memory
            ))]
        );
    }
}
