//! The video decoder thread: packets in, BGRA pictures in shared-memory
//! slots out.

use std::sync::{Arc, Mutex, PoisonError};

use ffmpeg_next::codec::decoder;
use ffmpeg_next::{Error as FfError, Packet, Rational, codec, frame};
use lt_format_api::ProviderError;
use lt_format_api::stream::FrameMeta;

use super::hw::{HwDevice, codec_supports_vaapi, frame_is_vaapi, transfer_vaapi_frame};
use super::picture::Pictures;
use super::units::to_us;
use super::{
    HwFallback, HwPolicy, HwStatus, Item, Shared, Track, configure_software_threads, limit_pixels,
};
use crate::backend::FpsCap;

/// Maximum initial packets retained before hardware decode delivers its first
/// downloaded frame, covering H.264/HEVC B-frame reorder depth so a first-frame
/// transfer failure can replay from the leading keyframe on the CPU.
const MAX_STARTUP_PACKETS: usize = 32;

type TransferFn = fn(&frame::Video, &mut frame::Video) -> Result<(), HwFallback>;

/// A video decoder opened under a [`HwPolicy`], with its hardware state.
pub(super) struct OpenedDecoder {
    pub decoder: decoder::Video,
    pub device: Option<HwDevice>,
    pub status: HwStatus,
    pub hw_enabled: bool,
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
    limit_pixels(&mut context);
    let mut decoder = context.decoder();
    decoder.set_packet_time_base(Rational::new(track.time_base.0, track.time_base.1));
    decoder.video().map_err(unsupported)
}

/// Tries to open a VA-API hardware decoder for `track`, returning the
/// fallback reason whenever the codec, device or decoder refuses.
fn try_open_vaapi(
    track: &Track,
    device_path: Option<&str>,
) -> Result<(decoder::Video, HwDevice), HwFallback> {
    let mut context = codec::Context::from_parameters(track.parameters.clone()).map_err(|err| {
        HwFallback::DecoderOpenFailed {
            detail: err.to_string(),
        }
    })?;
    let codec = context
        .codec()
        .or_else(|| decoder::find(context.id()))
        .ok_or_else(|| HwFallback::UnsupportedCodec {
            codec: context.id().name().to_owned(),
        })?;
    if !codec_supports_vaapi(codec) {
        return Err(HwFallback::UnsupportedCodec {
            codec: codec.name().to_owned(),
        });
    }
    let hw_device = HwDevice::open_vaapi(device_path)?;
    hw_device.attach(&mut context)?;
    limit_pixels(&mut context);
    let mut decoder = context.decoder();
    decoder.set_packet_time_base(Rational::new(track.time_base.0, track.time_base.1));
    let opened = decoder
        .open_as(codec)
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
/// cannot open it even on the CPU.
pub(super) fn open(track: &Track, hw: &HwPolicy) -> Result<OpenedDecoder, ProviderError> {
    let device_path = match hw {
        HwPolicy::Software => {
            return Ok(OpenedDecoder {
                decoder: open_software(track)?,
                device: None,
                status: HwStatus::Software,
                hw_enabled: false,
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
            hw_enabled: true,
        }),
        Err(reason) => Ok(OpenedDecoder {
            decoder: open_software(track)?,
            device: None,
            status: HwStatus::SoftwareFallback(reason),
            hw_enabled: false,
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
        // SAFETY: `self.0` owns an allocated `AVFrame`.
        unsafe { ffmpeg_next::ffi::av_frame_unref(self.0.as_mut_ptr()) };
    }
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
    track: Track,
    hw_device: Option<HwDevice>,
    hw_enabled: bool,
    hw_delivered_any: bool,
    startup_packets: Vec<Packet>,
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
        Self::with_transfer(config, transfer_vaapi_frame)
    }

    fn with_transfer(config: Config, transfer: TransferFn) -> Self {
        let period_us = to_us(i64::from(config.frame_rate.1), 1, config.frame_rate.0)
            .filter(|period| *period > 0)
            .unwrap_or(33_333);
        Self {
            decoder: config.opened.decoder,
            track: config.track,
            hw_device: config.opened.device,
            hw_enabled: config.opened.hw_enabled,
            hw_delivered_any: false,
            startup_packets: Vec::new(),
            hw_status: config.hw_status,
            transfer,
            decoded: frame::Video::empty(),
            transferred: frame::Video::empty(),
            pictures: config.pictures,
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

    fn record_fallback(&mut self, reason: HwFallback) {
        self.hw_enabled = false;
        self.hw_device = None;
        self.startup_packets = Vec::new();
        *self
            .hw_status
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = HwStatus::SoftwareFallback(reason);
    }

    /// Replaces the hardware decoder with a fresh CPU software decoder,
    /// releasing any held hardware frame and device references first.
    fn fallback_to_software(&mut self, reason: HwFallback) -> Result<(), ProviderError> {
        // SAFETY: both frames are owned by `self`.
        unsafe {
            ffmpeg_next::ffi::av_frame_unref(self.decoded.as_mut_ptr());
            ffmpeg_next::ffi::av_frame_unref(self.transferred.as_mut_ptr());
        }
        let software = open_software(&self.track)?;
        self.decoder = software;
        self.record_fallback(reason);
        Ok(())
    }

    /// Switches to a CPU software decoder and replays buffered startup packets
    /// (plus `extra_packet` when not already buffered) so a first-frame
    /// hardware or transfer error loses no frames even across B-frame reorder.
    fn recover_in_software(
        &mut self,
        shared: &Shared,
        reason: HwFallback,
        replay: Vec<Packet>,
        extra_packet: Option<&Packet>,
    ) -> Flow {
        if let Err(open_err) = self.fallback_to_software(reason) {
            shared.output.fail(open_err);
            return Flow::Stop;
        }
        for pkt in &replay {
            if self.decoder.send_packet(pkt).is_err() {
                shared.output.count(0, 1);
                continue;
            }
            if let DrainOutcome::Flow(Flow::Stop) = self.drain(shared) {
                return Flow::Stop;
            }
        }
        if let Some(pkt) = extra_packet {
            if self.decoder.send_packet(pkt).is_err() {
                shared.output.count(0, 1);
                return Flow::Continue;
            }
            if let DrainOutcome::Flow(Flow::Stop) = self.drain(shared) {
                return Flow::Stop;
            }
        }
        Flow::Continue
    }

    fn begin(&mut self, flush: &super::Flush) {
        self.decoder.flush();
        self.startup_packets.clear();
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

    fn packet(&mut self, shared: &Shared, serial: u64, packet: &Packet) -> Flow {
        if serial != self.epoch.serial {
            return Flow::Continue;
        }
        let buffered_current = if self.hw_enabled
            && !self.hw_delivered_any
            && self.startup_packets.len() < MAX_STARTUP_PACKETS
        {
            self.startup_packets.push(packet.clone());
            true
        } else {
            false
        };
        // Every picture the decoder holds was drained after the last packet,
        // so it never answers "try again"; any error here is a damaged packet
        // or a hardware decoder refusing its first picture.
        if let Err(err) = self.decoder.send_packet(packet) {
            if self.hw_enabled && !self.hw_delivered_any {
                let replay = std::mem::take(&mut self.startup_packets);
                let extra = (!buffered_current).then_some(packet);
                return self.recover_in_software(
                    shared,
                    HwFallback::DecodeFailed {
                        detail: err.to_string(),
                    },
                    replay,
                    extra,
                );
            }
            shared.output.count(0, 1);
            return Flow::Continue;
        }
        match self.drain(shared) {
            DrainOutcome::Flow(flow) => flow,
            DrainOutcome::Fallback(reason) => {
                let replay = std::mem::take(&mut self.startup_packets);
                let extra = (!buffered_current).then_some(packet);
                self.recover_in_software(shared, reason, replay, extra)
            }
        }
    }

    fn end(&mut self, shared: &Shared, serial: u64) -> Flow {
        if serial != self.epoch.serial {
            return Flow::Continue;
        }
        // The decoder refuses a second end of stream; nothing is lost.
        let _ = self.decoder.send_eof();
        match self.drain(shared) {
            DrainOutcome::Flow(Flow::Stop) => return Flow::Stop,
            DrainOutcome::Flow(Flow::Continue) => {}
            DrainOutcome::Fallback(reason) => {
                let replay = std::mem::take(&mut self.startup_packets);
                let had_replay = !replay.is_empty();
                if self.recover_in_software(shared, reason, replay, None) == Flow::Stop {
                    return Flow::Stop;
                }
                if had_replay {
                    let _ = self.decoder.send_eof();
                    if let DrainOutcome::Flow(Flow::Stop) = self.drain(shared) {
                        return Flow::Stop;
                    }
                } else {
                    shared.output.count(0, 1);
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
                    if self.hw_enabled && !self.hw_delivered_any {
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

    /// Downloads a VA-API surface to system memory when needed, then converts
    /// the resulting software picture into a shared-memory slot.
    fn prepare_and_deliver(&mut self, shared: &Shared) -> DrainOutcome {
        if frame_is_vaapi(&self.decoded) {
            let transferred = (self.transfer)(&self.decoded, &mut self.transferred);
            // Release the VA surface reference immediately so hardware pool
            // slots are never held while waiting on presentation backpressure.
            // SAFETY: `self.decoded` owns its `AVFrame`.
            unsafe { ffmpeg_next::ffi::av_frame_unref(self.decoded.as_mut_ptr()) };
            if let Err(reason) = transferred {
                return DrainOutcome::Fallback(reason);
            }
            if !self.hw_delivered_any {
                self.hw_delivered_any = true;
                self.startup_packets = Vec::new();
            }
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

        if self.hw_enabled {
            // `get_format` fell back to a software pixel format in place.
            self.record_fallback(HwFallback::FormatRejected);
        }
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
        // SAFETY: `raw` is the decoded or downloaded software frame.
        let raw = unsafe { guard.0.as_ptr() };
        let (timestamp, duration) = unsafe { (guard.0.timestamp(), (*raw).duration) };
        let duration_us = to_us(duration, time_base.0, time_base.1)
            .filter(|us| *us > 0)
            .unwrap_or(period_us);
        let (pts_us, end_us) = picture_span(
            timestamp.and_then(|ts| to_us(ts, time_base.0, time_base.1)),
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
    use std::sync::atomic::{AtomicBool, AtomicU32};

    use lt_format_api::stream::{
        ColourInfo, ColourTarget, FrameArena, FrameLayout, Orientation, SLOTS,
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
        // SAFETY: populates owned `AVCodecParameters` for an uncompressed 16x16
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

    fn test_shared() -> (Shared, UnixStream) {
        let (worker, host) = UnixStream::pair().unwrap();
        let layout = FrameLayout::new(64, 64, SLOTS).unwrap();
        let (_fd, arena) = FrameArena::create(layout).unwrap();
        let output = crate::output::Output::new(Channel::new(worker), arena, None, 0);
        output.open_stream();
        let shared = Shared {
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
        };
        (shared, host)
    }

    #[test]
    fn opening_a_software_only_codec_under_vaapi_or_auto_falls_back_cleanly() {
        let track = rawvideo_track(16, 16);
        let sw = open(&track, &HwPolicy::Software).unwrap();
        assert_eq!(sw.status, HwStatus::Software);
        assert!(!sw.hw_enabled);

        for policy in [
            HwPolicy::Auto,
            HwPolicy::Vaapi {
                device: Some("/nonexistent/renderD999".into()),
            },
        ] {
            let opened = open(&track, &policy).unwrap();
            assert!(!opened.hw_enabled);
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
    fn pipeline_recovers_into_software_when_hardware_transfer_or_format_falls_back() {
        let track = rawvideo_track(16, 16);
        let (shared, _host) = test_shared();
        let mut opened = open(&track, &HwPolicy::Software).unwrap();
        opened.hw_enabled = true;
        opened.status = HwStatus::Vaapi;
        let status = Arc::new(Mutex::new(HwStatus::Vaapi));
        let config = Config {
            opened,
            track: track.clone(),
            hw_status: Arc::clone(&status),
            time_base: (1, 30),
            start_us: 0,
            max_box: (64, 64),
            max_fps: 0,
            frame_rate: (30, 1),
            pictures: Pictures::new(
                picture::Track {
                    orientation: Orientation::UPRIGHT,
                    sample_aspect: (1, 1),
                    colour: ColourInfo::SRGB,
                    hdr: None,
                },
                ColourTarget::default(),
            ),
        };
        let failing_transfer: TransferFn = |_, _| {
            Err(HwFallback::TransferFailed {
                detail: "simulated transfer error".into(),
            })
        };
        let mut pipeline = Pipeline::with_transfer(config, failing_transfer);
        pipeline.begin(&Flush {
            serial: 1,
            generation: 0,
            target_us: 0,
            exact: false,
            track: Some(track),
        });

        let mut raw_packet = Packet::copy(&[128_u8; 16 * 16 * 3 / 2]);
        raw_packet.set_pts(Some(0));
        raw_packet.set_duration(1);

        // 1. Simulate a VA-API surface failing `av_hwframe_transfer_data`, with
        // a buffered startup packet replayed through the replacement CPU decoder.
        pipeline
            .decoded
            .set_format(ffmpeg_next::format::Pixel::VAAPI);
        pipeline.decoded.set_width(16);
        pipeline.decoded.set_height(16);
        let outcome = pipeline.prepare_and_deliver(&shared);
        let DrainOutcome::Fallback(reason) = outcome else {
            panic!("expected transfer failure fallback");
        };
        assert_eq!(
            pipeline.recover_in_software(&shared, reason, vec![raw_packet.clone()], None),
            Flow::Continue
        );
        assert!(!pipeline.hw_enabled);
        assert!(matches!(
            *status.lock().unwrap(),
            HwStatus::SoftwareFallback(HwFallback::TransferFailed { .. })
        ));
        assert_eq!(shared.output.stats().delivered, 1);

        // 2. Re-arm `hw_enabled` and feed a software-decoded packet directly so
        // `get_format` software-frame fallback (`FormatRejected`) runs end to end.
        pipeline.hw_enabled = true;
        *status.lock().unwrap() = HwStatus::Vaapi;
        raw_packet.set_pts(Some(1));
        assert_eq!(pipeline.packet(&shared, 1, &raw_packet), Flow::Continue);
        assert!(!pipeline.hw_enabled);
        assert_eq!(
            *status.lock().unwrap(),
            HwStatus::SoftwareFallback(HwFallback::FormatRejected)
        );
        assert_eq!(shared.output.stats().delivered, 2);
    }

    #[test]
    fn pipeline_replays_real_vaapi_packets_in_software_when_transfer_fails() {
        use ffmpeg_next::encoder;
        use ffmpeg_next::format::Pixel;

        init_library();
        let Some(enc_codec) = encoder::find_by_name("libx264")
            .or_else(|| encoder::find(codec::Id::H264))
            .or_else(|| encoder::find(codec::Id::MPEG2VIDEO))
        else {
            return;
        };
        let mut enc_ctx = codec::Context::new_with_codec(enc_codec)
            .encoder()
            .video()
            .unwrap();
        enc_ctx.set_width(64);
        enc_ctx.set_height(64);
        enc_ctx.set_format(Pixel::YUV420P);
        enc_ctx.set_time_base(Rational::new(1, 30));
        let Ok(mut opened_enc) = enc_ctx.open_as(enc_codec) else {
            return;
        };
        let mut pic = frame::Video::new(Pixel::YUV420P, 64, 64);
        pic.data_mut(0).fill(200);
        pic.data_mut(1).fill(128);
        pic.data_mut(2).fill(128);
        for pts in 0..2 {
            pic.set_pts(Some(pts));
            opened_enc.send_frame(&pic).unwrap();
        }
        opened_enc.send_eof().unwrap();
        let mut packets = Vec::new();
        loop {
            let mut pkt = Packet::empty();
            if opened_enc.receive_packet(&mut pkt).is_err() {
                break;
            }
            packets.push(pkt);
        }
        if packets.is_empty() {
            return;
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
        let track = Track {
            index: 0,
            parameters,
            time_base: (1, 30),
            end_us: None,
        };
        let opened = open(&track, &HwPolicy::Auto).unwrap();
        let was_vaapi = opened.hw_enabled;
        let status = Arc::new(Mutex::new(opened.status.clone()));
        let (shared, _host) = test_shared();
        shared.gate.arm(1, 0, 1);
        let failing_transfer: TransferFn = |_, _| {
            Err(HwFallback::TransferFailed {
                detail: "injected transfer error".into(),
            })
        };
        let mut pipeline = Pipeline::with_transfer(
            Config {
                opened,
                track: track.clone(),
                hw_status: Arc::clone(&status),
                time_base: (1, 30),
                start_us: 0,
                max_box: (64, 64),
                max_fps: 0,
                frame_rate: (30, 1),
                pictures: Pictures::new(
                    picture::Track {
                        orientation: Orientation::UPRIGHT,
                        sample_aspect: (1, 1),
                        colour: ColourInfo::SRGB,
                        hdr: None,
                    },
                    ColourTarget::default(),
                ),
            },
            failing_transfer,
        );
        pipeline.begin(&Flush {
            serial: 1,
            generation: 0,
            target_us: 0,
            exact: false,
            track: Some(track),
        });
        for pkt in &packets {
            assert_eq!(pipeline.packet(&shared, 1, pkt), Flow::Continue);
        }
        assert_eq!(pipeline.end(&shared, 1), Flow::Continue);
        assert_eq!(shared.output.stats().delivered, 2);
        if was_vaapi {
            assert!(matches!(
                *status.lock().unwrap(),
                HwStatus::SoftwareFallback(HwFallback::TransferFailed { .. })
                    | HwStatus::SoftwareFallback(HwFallback::FormatRejected)
            ));
        }
    }
}
