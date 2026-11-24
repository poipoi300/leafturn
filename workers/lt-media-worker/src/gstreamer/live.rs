//! The playing pipeline: `appsrc ! decodebin3`, with one branch per selected
//! stream that ends in an `appsink` whose callbacks fill the host's slots.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;
use gstreamer_audio as gst_audio;
use gstreamer_video as gst_video;
use gstreamer_video::prelude::*;
use lt_format_api::ProviderError;
use lt_format_api::stream::{FrameMeta, SeekMode, StreamCaps};
use lt_source::ByteSource;

use super::gate::{Gate, Gates};
use super::probe::{
    Selection, error_of, missing_plugin, naming_the_plugin, select_streams, source_element,
};
use super::text::{chunks, strip_markup};
use crate::output::Output;

/// How long a pipeline may take to preroll.
const PREROLL_TIMEOUT: Duration = Duration::from_secs(30);

/// Sample frames per record in the PCM ring: 20 ms at 48 kHz.
const AUDIO_CHUNK_FRAMES: usize = 960;

/// How long a cue with no duration stays up.
const DEFAULT_CUE_US: i64 = 2_000_000;

/// What a pipeline is built from; stays the same across seeks and is
/// replaced only by a track change.
#[derive(Clone)]
pub struct Config {
    /// The bytes.
    pub source: Arc<dyn ByteSource>,
    /// What the host asked for at bind.
    pub caps: StreamCaps,
    /// Which tracks play.
    pub selection: Selection,
    /// The picture's size after fitting the bound box.
    pub target: (u32, u32),
    /// The source's nominal frame rate times 1000, for seek alignment and
    /// the frame-rate cap.
    pub frame_rate_milli: u32,
    /// Where decoded pictures, sound and cues go.
    pub output: Output,
}

/// Decoders that run on a GPU or fixed-function block are taken out of
/// autoplugging, so the worker is the CPU path the plan calls the baseline.
fn prepare_registry() -> Result<(), ProviderError> {
    static READY: std::sync::OnceLock<Result<(), String>> = std::sync::OnceLock::new();
    READY
        .get_or_init(|| {
            gst::init().map_err(|error| error.to_string())?;
            let decoders = gst::ElementFactory::factories_with_type(
                gst::ElementFactoryType::DECODER,
                gst::Rank::NONE,
            );
            for factory in decoders {
                let hardware = factory
                    .plugin_name()
                    .is_some_and(|plugin| super::text::is_hardware_plugin(plugin.as_str()));
                if hardware {
                    factory.set_rank(gst::Rank::NONE);
                }
            }
            Ok(())
        })
        .clone()
        .map_err(|error| ProviderError::DependencyMissing(format!("GStreamer: {error}")))
}

/// Initialises GStreamer once, with hardware decoders out of autoplugging.
///
/// # Errors
///
/// [`ProviderError::DependencyMissing`] when GStreamer does not start.
pub fn init() -> Result<(), ProviderError> {
    prepare_registry()
}

/// Stream time of a buffer's timestamp, in microseconds.
fn stream_time_us(sample: &gst::Sample, pts: Option<gst::ClockTime>) -> Option<i64> {
    let pts = pts?;
    let time = sample
        .segment()
        .and_then(|segment| segment.downcast_ref::<gst::ClockTime>())
        .and_then(|segment| segment.to_stream_time(pts))
        .unwrap_or(pts);
    i64::try_from(time.useconds()).ok()
}

/// Counts the sinks that reached the end, per generation.
struct EndTracker {
    expected: usize,
    state: Mutex<(u32, usize)>,
}

impl EndTracker {
    /// A sink reached the end of `generation`; true when the last one did.
    fn arrive(&self, generation: u32) -> bool {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.0 != generation {
            *state = (generation, 0);
        }
        state.1 += 1;
        state.1 == self.expected
    }
}

/// Holds the first sound of a generation until its first picture is out.
///
/// Sound normally arrives sooner than the first picture after a seek. The
/// host starts its clock when sound reaches the speakers, so a picture that
/// follows by a few frame times would already be late and be dropped for a
/// newer one; waiting here keeps the picture at the seek position.
struct Prime {
    shown: Mutex<Option<u32>>,
    changed: Condvar,
}

/// The longest sound waits for a picture that does not come.
const PRIME_TIMEOUT: Duration = Duration::from_millis(500);

impl Prime {
    fn picture_delivered(&self, generation: u32) {
        let mut shown = self.shown.lock().unwrap_or_else(PoisonError::into_inner);
        if *shown != Some(generation) {
            *shown = Some(generation);
            self.changed.notify_all();
        }
    }

    /// Waits until a picture of `generation` was delivered, the generation
    /// moved on or the stream is closing, for at most [`PRIME_TIMEOUT`].
    fn wait(&self, generation: u32, output: &Output) {
        let deadline = Instant::now() + PRIME_TIMEOUT;
        let mut shown = self.shown.lock().unwrap_or_else(PoisonError::into_inner);
        while *shown != Some(generation)
            && output.generation() == generation
            && !output.is_shutdown()
        {
            let Some(left) = deadline.checked_duration_since(Instant::now()) else {
                return;
            };
            shown = self
                .changed
                .wait_timeout(shown, left.min(Duration::from_millis(20)))
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }
}

/// What every branch shares.
struct Context {
    output: Output,
    caps: StreamCaps,
    target: (u32, u32),
    frame_rate_milli: u32,
    gates: Gates,
    generation: u32,
    ends: Arc<EndTracker>,
    /// Present when the stream has both pictures and sound.
    prime: Option<Arc<Prime>>,
    /// Branches linked so far.
    branches: AtomicUsize,
    pipeline: gst::glib::WeakRef<gst::Pipeline>,
}

/// Copies a BGRA picture into a slot and hands it to the host.
fn deliver_video(
    output: &Output,
    generation: u32,
    sample: &gst::Sample,
) -> Result<gst::FlowSuccess, gst::FlowError> {
    let caps = sample.caps().ok_or(gst::FlowError::NotNegotiated)?;
    let info = gst_video::VideoInfo::from_caps(caps).map_err(|_| gst::FlowError::NotNegotiated)?;
    let buffer = sample.buffer().ok_or(gst::FlowError::Error)?;
    let frame = gst_video::VideoFrameRef::from_buffer_ref_readable(buffer, &info)
        .map_err(|_| gst::FlowError::Error)?;
    let (width, height) = (info.width(), info.height());
    let layout = *output.layout();
    if width > layout.max_width() || height > layout.max_height() {
        output.fail(ProviderError::OutputRejected(format!(
            "decoded {width}x{height} exceeds the bound box"
        )));
        return Err(gst::FlowError::Error);
    }
    let plane = frame.plane_data(0).map_err(|_| gst::FlowError::Error)?;
    let src_stride = usize::try_from(frame.plane_stride()[0]).map_err(|_| gst::FlowError::Error)?;
    let dst_stride = layout.row_stride() as usize;
    let row = width as usize * 4;
    let rows = height as usize;
    if rows == 0 || src_stride < row || plane.len() < src_stride * (rows - 1) + row {
        return Err(gst::FlowError::Error);
    }
    let slot = output
        .acquire_slot(generation)
        .map_err(|_| gst::FlowError::Flushing)?;
    output.write_slot(slot, |dst| {
        if src_stride == dst_stride {
            dst[..row + src_stride * (rows - 1)]
                .copy_from_slice(&plane[..row + src_stride * (rows - 1)]);
        } else {
            for y in 0..rows {
                dst[y * dst_stride..y * dst_stride + row]
                    .copy_from_slice(&plane[y * src_stride..y * src_stride + row]);
            }
        }
    });
    output.count(1, 0);
    let pts_us = stream_time_us(sample, buffer.pts()).unwrap_or(0);
    let duration_us = buffer
        .duration()
        .and_then(|duration| i64::try_from(duration.useconds()).ok())
        .unwrap_or(0);
    let delivered = output.frame_ready(FrameMeta {
        generation,
        slot,
        pts_us,
        duration_us,
        width,
        height,
    });
    if delivered {
        Ok(gst::FlowSuccess::Ok)
    } else {
        Err(gst::FlowError::Flushing)
    }
}

/// Writes decoded sound to the ring in short records.
fn deliver_audio(
    output: &Output,
    generation: u32,
    sample: &gst::Sample,
    next_us: &Mutex<Option<i64>>,
) -> Result<gst::FlowSuccess, gst::FlowError> {
    let caps = sample.caps().ok_or(gst::FlowError::NotNegotiated)?;
    let info = gst_audio::AudioInfo::from_caps(caps).map_err(|_| gst::FlowError::NotNegotiated)?;
    let buffer = sample.buffer().ok_or(gst::FlowError::Error)?;
    let map = buffer.map_readable().map_err(|_| gst::FlowError::Error)?;
    let per_frame = info.bpf() as usize;
    let rate = i64::from(info.rate());
    let frames = map.len() / per_frame.max(1);
    let mut next = next_us.lock().unwrap_or_else(PoisonError::into_inner);
    let base = stream_time_us(sample, buffer.pts()).or(*next).unwrap_or(0);
    for (first, count) in chunks(frames, AUDIO_CHUNK_FRAMES) {
        let pts = base + i64::try_from(first).unwrap_or(0) * 1_000_000 / rate;
        let bytes = &map[first * per_frame..(first + count) * per_frame];
        output
            .write_audio(generation, pts, bytes)
            .map_err(|_| gst::FlowError::Flushing)?;
    }
    *next = Some(base + i64::try_from(frames).unwrap_or(0) * 1_000_000 / rate);
    Ok(gst::FlowSuccess::Ok)
}

/// Sends a cue to the host as plain text.
fn deliver_text(
    output: &Output,
    generation: u32,
    sample: &gst::Sample,
) -> Result<gst::FlowSuccess, gst::FlowError> {
    let buffer = sample.buffer().ok_or(gst::FlowError::Error)?;
    let map = buffer.map_readable().map_err(|_| gst::FlowError::Error)?;
    let text = strip_markup(&String::from_utf8_lossy(&map));
    if text.is_empty() {
        return Ok(gst::FlowSuccess::Ok);
    }
    let start = stream_time_us(sample, buffer.pts()).unwrap_or(0);
    let length = buffer
        .duration()
        .and_then(|duration| i64::try_from(duration.useconds()).ok())
        .unwrap_or(DEFAULT_CUE_US);
    output.subtitle(generation, start, start + length, text);
    Ok(gst::FlowSuccess::Ok)
}

/// What a branch does with each sample it admits.
#[derive(Clone, Copy)]
enum Role {
    Video,
    Audio,
    Text,
}

/// Builds an `appsink` of `role` with its gate and callbacks.
fn appsink_for(role: Role, caps: &gst::Caps, context: &Context) -> (gst_app::AppSink, Arc<Gate>) {
    let gate = Gate::open(context.generation);
    context.gates.add(&gate);
    let next_us = Arc::new(Mutex::new(None));
    let sample_gate = Arc::clone(&gate);
    let eos_gate = Arc::clone(&gate);
    let output = context.output.clone();
    let end_output = context.output.clone();
    let ends = Arc::clone(&context.ends);
    let prime = context.prime.clone();
    let callbacks = gst_app::AppSinkCallbacks::builder()
        .new_sample(move |sink| {
            // Always pull, so a refused sample cannot sit in the queue.
            let sample = sink.pull_sample().map_err(|_| gst::FlowError::Flushing)?;
            let Some(generation) = sample_gate.admit() else {
                output.count(0, 1);
                return Ok(gst::FlowSuccess::Ok);
            };
            match role {
                Role::Video => {
                    let delivered = deliver_video(&output, generation, &sample);
                    if let Some(prime) = &prime {
                        prime.picture_delivered(generation);
                    }
                    delivered
                }
                Role::Audio => {
                    if let Some(prime) = &prime {
                        prime.wait(generation, &output);
                    }
                    deliver_audio(&output, generation, &sample, &next_us)
                }
                Role::Text => deliver_text(&output, generation, &sample),
            }
        })
        .eos(move |_| {
            if let Some(generation) = eos_gate.admit() {
                // The host must not wait for PCM that cannot come, as after a
                // seek past the end of the audio.
                if matches!(role, Role::Audio) {
                    end_output.audio_ended(generation);
                }
                if ends.arrive(generation) {
                    end_output.ended(generation);
                }
            }
        })
        .build();
    let sink = gst_app::AppSink::builder()
        .caps(caps)
        .sync(false)
        .max_buffers(2)
        .callbacks(callbacks)
        .build();
    if matches!(role, Role::Text) {
        // Subtitles are sparse; they must not hold up the first picture.
        sink.set_property("async", false);
    }
    if let Some(pad) = sink.static_pad("sink") {
        watch_flushes(&pad, &gate);
    }
    (sink, gate)
}

/// Opens `gate` when the `FLUSH_STOP` of the seek it awaits reaches `pad`.
///
/// Flush events carry their own probe type; a probe on downstream events
/// alone never sees them.
pub fn watch_flushes(pad: &gst::Pad, gate: &Arc<Gate>) {
    let gate = Arc::clone(gate);
    pad.add_probe(
        gst::PadProbeType::EVENT_DOWNSTREAM | gst::PadProbeType::EVENT_FLUSH,
        move |_, info| {
            if let Some(gst::PadProbeData::Event(event)) = &info.data
                && event.type_() == gst::EventType::FlushStop
            {
                gate.on_flush_stop(event.seqnum());
            }
            gst::PadProbeReturn::Ok
        },
    );
}

fn make(factory: &str) -> Result<gst::Element, ProviderError> {
    gst::ElementFactory::make(factory)
        .build()
        .map_err(|_| ProviderError::DependencyMissing(factory.to_owned()))
}

/// Chooses the elements and the sink for a decoded pad's media type.
fn branch_for(
    media: &str,
    context: &Context,
) -> Result<Option<(Vec<gst::Element>, gst_app::AppSink)>, ProviderError> {
    let mut elements = Vec::new();
    let sink = match media {
        "video/x-raw" => {
            let rate_cap = context.caps.max_fps;
            if rate_cap > 0 && context.frame_rate_milli > rate_cap * 1000 {
                // Dropping before conversion saves the work of a picture the
                // host would not show.
                let rate = make("videorate")?;
                rate.set_property("drop-only", true);
                rate.set_property("max-rate", i32::try_from(rate_cap).unwrap_or(i32::MAX));
                elements.push(rate);
            }
            let convert = make("videoconvertscale")?;
            convert.set_property("n-threads", 0_u32);
            elements.push(convert);
            let caps = gst::Caps::builder("video/x-raw")
                .field("format", "BGRA")
                .field("width", i32::try_from(context.target.0).unwrap_or(i32::MAX))
                .field(
                    "height",
                    i32::try_from(context.target.1).unwrap_or(i32::MAX),
                )
                .field("pixel-aspect-ratio", gst::Fraction::new(1, 1))
                .build();
            appsink_for(Role::Video, &caps, context).0
        }
        "audio/x-raw" => {
            let Some(format) = context.caps.audio else {
                return Ok(None);
            };
            elements.push(make("audioconvert")?);
            elements.push(make("audioresample")?);
            let caps = gst::Caps::builder("audio/x-raw")
                .field("format", "S16LE")
                .field("layout", "interleaved")
                .field(
                    "rate",
                    i32::try_from(format.sample_rate).unwrap_or(i32::MAX),
                )
                .field("channels", i32::from(format.channels))
                .build();
            appsink_for(Role::Audio, &caps, context).0
        }
        "text/x-raw" => {
            appsink_for(
                Role::Text,
                &gst::Caps::builder("text/x-raw").build(),
                context,
            )
            .0
        }
        _ => return Ok(None),
    };
    elements.push(sink.clone().upcast());
    Ok(Some((elements, sink)))
}

/// Links a decoded pad of the decodebin to a new branch.
fn attach(pad: &gst::Pad, context: &Context) -> Result<(), ProviderError> {
    let Some(pipeline) = context.pipeline.upgrade() else {
        return Ok(());
    };
    let caps = pad.current_caps().unwrap_or_else(|| pad.query_caps(None));
    let Some(media) = caps.structure(0).map(|s| s.name().to_string()) else {
        return Ok(());
    };
    let Some((elements, _)) = branch_for(&media, context)? else {
        return Ok(());
    };
    let refs: Vec<&gst::Element> = elements.iter().collect();
    pipeline
        .add_many(refs.clone())
        .map_err(|error| ProviderError::Corrupt(error.to_string()))?;
    gst::Element::link_many(refs.clone())
        .map_err(|error| ProviderError::Corrupt(error.to_string()))?;
    for element in refs.iter().rev() {
        element
            .sync_state_with_parent()
            .map_err(|error| ProviderError::Corrupt(error.to_string()))?;
    }
    let first = elements[0]
        .static_pad("sink")
        .ok_or_else(|| ProviderError::Corrupt("branch without a sink pad".into()))?;
    pad.link(&first)
        .map_err(|error| ProviderError::Corrupt(format!("linking a decoded stream: {error:?}")))?;
    context.branches.fetch_add(1, Ordering::AcqRel);
    Ok(())
}

/// Waits for the pipeline's pending state change to finish.
fn wait_async_done(bus: &gst::Bus, ready: &dyn Fn() -> bool) -> Result<(), ProviderError> {
    let mut missing = None;
    let deadline = Instant::now() + PREROLL_TIMEOUT;
    loop {
        let Some(left) = deadline.checked_duration_since(Instant::now()) else {
            return Err(ProviderError::Corrupt(
                "the pipeline never prerolled".into(),
            ));
        };
        let wait = gst::ClockTime::from_nseconds(
            u64::try_from(left.min(Duration::from_millis(100)).as_nanos()).unwrap_or(u64::MAX),
        );
        let Some(message) = bus.timed_pop_filtered(
            wait,
            &[
                gst::MessageType::Error,
                gst::MessageType::Element,
                gst::MessageType::AsyncDone,
                gst::MessageType::Eos,
            ],
        ) else {
            continue;
        };
        match message.view() {
            gst::MessageView::Error(error) => {
                return Err(naming_the_plugin(
                    error_of(&error.error()),
                    missing.as_deref(),
                ));
            }
            gst::MessageView::Element(element) => {
                missing = missing.or_else(|| element.structure().and_then(missing_plugin));
            }
            // Pads can arrive after a first preroll; every selected stream
            // must have a sink before the pipeline counts as ready.
            gst::MessageView::AsyncDone(_) if ready() => return Ok(()),
            gst::MessageView::Eos(_) => return Err(ProviderError::Truncated),
            _ => {}
        }
    }
}

/// One built and playing pipeline.
pub struct Live {
    pipeline: gst::Pipeline,
    gates: Gates,
    stop: Arc<AtomicBool>,
    bus: Option<JoinHandle<()>>,
}

impl Live {
    /// Builds the pipeline for `config`, positions it at `start_us` for
    /// `generation` and starts it playing.
    ///
    /// # Errors
    ///
    /// The typed error of whatever stops the pipeline from prerolling.
    pub fn start(config: &Config, generation: u32, start_us: i64) -> Result<Self, ProviderError> {
        init()?;
        let pipeline = gst::Pipeline::new();
        let decodebin = make("decodebin3")?;
        let appsrc = source_element(
            Arc::clone(&config.source),
            gst_app::AppStreamType::RandomAccess,
        )?;
        pipeline
            .add_many([appsrc.upcast_ref(), &decodebin])
            .map_err(|error| ProviderError::Corrupt(error.to_string()))?;
        appsrc
            .link(&decodebin)
            .map_err(|error| ProviderError::Corrupt(error.to_string()))?;
        let selection = config.selection;
        select_streams(&decodebin, move |id| selection.includes(id));
        let gates = Gates::default();
        let context = Arc::new(Context {
            output: config.output.clone(),
            caps: config.caps,
            target: config.target,
            frame_rate_milli: config.frame_rate_milli,
            gates: gates.clone(),
            generation,
            ends: Arc::new(EndTracker {
                expected: selection.count(),
                state: Mutex::new((generation, 0)),
            }),
            prime: (selection.video.is_some() && selection.audio.is_some()).then(|| {
                Arc::new(Prime {
                    shown: Mutex::new(None),
                    changed: Condvar::new(),
                })
            }),
            branches: AtomicUsize::new(0),
            pipeline: pipeline.downgrade(),
        });
        let failures = Arc::new(Mutex::new(None::<ProviderError>));
        let attach_context = Arc::clone(&context);
        let attach_failures = Arc::clone(&failures);
        decodebin.connect_pad_added(move |_, pad| {
            if let Err(error) = attach(pad, &attach_context) {
                attach_failures
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .get_or_insert(error);
            }
        });
        let bus = pipeline.bus().expect("a pipeline has a bus");
        pipeline
            .set_state(gst::State::Paused)
            .map_err(|_| ProviderError::Unsupported)?;
        let linked = Arc::clone(&context);
        let wanted = selection.count();
        let ready = move || linked.branches.load(Ordering::Acquire) >= wanted;
        let prerolled = wait_async_done(&bus, &ready);
        if let Some(error) = failures
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
        {
            // The pipeline is not usable; stopping an already failing one
            // cannot make that worse.
            let _ = pipeline.set_state(gst::State::Null);
            return Err(error);
        }
        if let Err(error) = prerolled {
            let _ = pipeline.set_state(gst::State::Null);
            return Err(error);
        }
        let mut live = Self {
            pipeline,
            gates,
            stop: Arc::new(AtomicBool::new(false)),
            bus: None,
        };
        if start_us > 0 {
            // Completions of the first preroll must not stand in for the seek's.
            while bus.pop_filtered(&[gst::MessageType::AsyncDone]).is_some() {}
            live.seek(generation, start_us, SeekMode::Exact)?;
            wait_async_done(&bus, &ready)?;
        }
        live.bus = Some(watch(&bus, &live.stop, config.output.clone()));
        Ok(live)
    }

    /// Lets the pipeline play: decoding runs ahead as far as the host's
    /// slots and ring allow. The pipeline prerolls without delivering
    /// anything until this is called, so nothing reaches the host before the
    /// stream is bound and asked to play.
    ///
    /// # Errors
    ///
    /// [`ProviderError::Unsupported`] when the pipeline refuses to play.
    pub fn run(&self) -> Result<(), ProviderError> {
        self.pipeline
            .set_state(gst::State::Playing)
            .map(drop)
            .map_err(|_| ProviderError::Unsupported)
    }

    /// Flush-seeks the playing pipeline to `pts_us` and labels what follows
    /// with `generation`. The gates close first, so nothing in flight is
    /// mislabelled.
    ///
    /// # Errors
    ///
    /// [`ProviderError::Unsupported`] when the pipeline refuses the seek.
    pub fn seek(&self, generation: u32, pts_us: i64, mode: SeekMode) -> Result<(), ProviderError> {
        let seqnum = gst::Seqnum::next();
        self.gates.issue(generation, seqnum);
        let flags = gst::SeekFlags::FLUSH
            | match mode {
                SeekMode::Exact => gst::SeekFlags::ACCURATE,
                SeekMode::Keyframe => gst::SeekFlags::KEY_UNIT | gst::SeekFlags::SNAP_BEFORE,
            };
        let event = gst::event::Seek::builder(
            1.0,
            flags,
            gst::SeekType::Set,
            gst::ClockTime::from_useconds(u64::try_from(pts_us).unwrap_or(0)),
            gst::SeekType::None,
            gst::ClockTime::NONE,
        )
        .seqnum(seqnum)
        .build();
        if self.pipeline.send_event(event) {
            Ok(())
        } else {
            Err(ProviderError::Unsupported)
        }
    }

    /// Stops the pipeline and its bus watcher.
    pub fn stop(self) {
        drop(self);
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        // Stopping a pipeline that has already failed may report an error;
        // there is nothing further to tear down either way.
        let _ = self.pipeline.set_state(gst::State::Null);
        if let Some(bus) = self.bus.take() {
            // A watcher that panicked has nothing left to report.
            let _ = bus.join();
        }
    }
}

/// Reports the first pipeline error to the host.
fn watch(bus: &gst::Bus, stop: &Arc<AtomicBool>, output: Output) -> JoinHandle<()> {
    let bus = bus.clone();
    let stop = Arc::clone(stop);
    std::thread::spawn(move || {
        while !stop.load(Ordering::Acquire) {
            let Some(message) = bus.timed_pop_filtered(
                gst::ClockTime::from_mseconds(50),
                &[gst::MessageType::Error],
            ) else {
                continue;
            };
            if let gst::MessageView::Error(error) = message.view() {
                if !stop.load(Ordering::Acquire) {
                    output.fail(error_of(&error.error()));
                }
                return;
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use lt_format_api::stream::ClockMaster;

    use super::super::testkit::{AUDIO, Harness};
    use super::*;

    fn context(harness: &Harness, generation: u32) -> Context {
        Context {
            output: harness.output.clone(),
            caps: StreamCaps {
                max_width: 640,
                max_height: 360,
                max_fps: 0,
                audio: Some(AUDIO),
                audio_lead_ms: 400,
                clock: ClockMaster::Host,
            },
            target: (640, 360),
            frame_rate_milli: 30_000,
            gates: Gates::default(),
            generation,
            ends: Arc::new(EndTracker {
                expected: 1,
                state: Mutex::new((generation, 0)),
            }),
            prime: None,
            branches: AtomicUsize::new(0),
            pipeline: gst::Pipeline::new().downgrade(),
        }
    }

    /// A pad this thread feeds by hand into `sink`.
    fn feeder(sink: &gst_app::AppSink) -> gst::Pad {
        let src = gst::Pad::builder(gst::PadDirection::Src).build();
        src.link(&sink.static_pad("sink").unwrap()).unwrap();
        src.set_active(true).unwrap();
        assert!(src.push_event(gst::event::StreamStart::new("test")));
        let caps = gst::Caps::builder("text/x-raw")
            .field("format", "utf8")
            .build();
        assert!(src.push_event(gst::event::Caps::new(&caps)));
        src.push_event(segment(gst::Seqnum::next()));
        src
    }

    fn segment(seqnum: gst::Seqnum) -> gst::Event {
        let segment = gst::FormattedSegment::<gst::ClockTime>::new();
        gst::event::Segment::builder(&segment)
            .seqnum(seqnum)
            .build()
    }

    fn cue(text: &str, second: u64) -> gst::Buffer {
        let mut buffer = gst::Buffer::from_slice(text.as_bytes().to_vec());
        let buffer_ref = buffer.get_mut().unwrap();
        buffer_ref.set_pts(gst::ClockTime::from_seconds(second));
        buffer_ref.set_duration(gst::ClockTime::from_mseconds(500));
        buffer
    }

    /// Lets the stand-in host's reader see what was sent.
    fn settle() {
        std::thread::sleep(Duration::from_millis(80));
    }

    fn cues(harness: &Harness) -> Vec<(u32, String)> {
        harness
            .seen
            .lock()
            .unwrap()
            .cues
            .iter()
            .map(|(generation, _, text)| (*generation, text.clone()))
            .collect()
    }

    /// The defence against stale buffers, through the real `appsink` callbacks
    /// and pad probes: a buffer that is in flight when the seek is issued
    /// arrives before its flush, and must not be delivered under the new
    /// generation although the host already counts it as current.
    #[test]
    fn a_buffer_in_flight_when_a_seek_is_issued_is_refused_and_the_flush_reopens_the_sink() {
        gst::init().unwrap();
        let harness = Harness::new(640, 360, false);
        let context = context(&harness, 0);
        let caps = gst::Caps::builder("text/x-raw").build();
        let (sink, _gate) = appsink_for(Role::Text, &caps, &context);
        sink.set_state(gst::State::Playing).unwrap();
        let src = feeder(&sink);

        assert_eq!(src.push(cue("old", 1)), Ok(gst::FlowSuccess::Ok));
        harness.wait_for("the first cue", |seen| seen.cues.len() == 1);
        assert_eq!(cues(&harness), vec![(0, "old".to_owned())]);

        // The seek: the runtime makes the generation current, then the
        // backend closes the gates and sends the event.
        let seek = gst::Seqnum::next();
        harness.output.begin_generation(1);
        context.gates.issue(1, seek);
        // Decoded before the seek, delivered after it: the trap.
        assert_eq!(src.push(cue("in flight", 2)), Ok(gst::FlowSuccess::Ok));
        settle();
        assert_eq!(cues(&harness).len(), 1, "an old buffer was delivered");
        assert_eq!(harness.output.stats().skipped, 1);

        // Another seek's flush, still on its way through the pipeline,
        // changes nothing.
        let other = gst::Seqnum::next();
        assert!(src.push_event(gst::event::FlushStart::builder().seqnum(other).build()));
        assert!(src.push_event(gst::event::FlushStop::builder(true).seqnum(other).build()));
        src.push_event(segment(other));
        assert_eq!(src.push(cue("still old", 3)), Ok(gst::FlowSuccess::Ok));
        settle();
        assert_eq!(cues(&harness).len(), 1);

        // The awaited flush reopens the sink for the new generation.
        assert!(src.push_event(gst::event::FlushStart::builder().seqnum(seek).build()));
        assert!(src.push_event(gst::event::FlushStop::builder(true).seqnum(seek).build()));
        src.push_event(segment(seek));
        assert_eq!(src.push(cue("new", 10)), Ok(gst::FlowSuccess::Ok));
        harness.wait_for("the new cue", |seen| seen.cues.len() == 2);
        assert_eq!(
            cues(&harness),
            vec![(0, "old".to_owned()), (1, "new".to_owned())]
        );
        assert_eq!(harness.output.stats().skipped, 2);
        sink.set_state(gst::State::Null).unwrap();
    }

    /// The end of a stream counts for the generation it arrives in, and only
    /// once every sink has reached it.
    #[test]
    fn the_end_is_reported_when_the_last_sink_reaches_it() {
        gst::init().unwrap();
        let harness = Harness::new(640, 360, false);
        let mut context = context(&harness, 0);
        context.ends = Arc::new(EndTracker {
            expected: 2,
            state: Mutex::new((0, 0)),
        });
        let caps = gst::Caps::builder("text/x-raw").build();
        let (first, _) = appsink_for(Role::Text, &caps, &context);
        let (second, _) = appsink_for(Role::Text, &caps, &context);
        for sink in [&first, &second] {
            sink.set_state(gst::State::Playing).unwrap();
        }
        let (a, b) = (feeder(&first), feeder(&second));
        assert!(a.push_event(gst::event::Eos::new()));
        std::thread::sleep(Duration::from_millis(100));
        assert!(harness.seen.lock().unwrap().ended.is_empty());
        assert!(b.push_event(gst::event::Eos::new()));
        harness.wait_for("the end", |seen| seen.ended == vec![0]);
        for sink in [&first, &second] {
            sink.set_state(gst::State::Null).unwrap();
        }
    }

    /// An end that arrives between a seek and its flush belongs to the old
    /// position and is not reported.
    #[test]
    fn an_end_that_arrives_while_a_seek_is_in_flight_is_not_reported() {
        gst::init().unwrap();
        let harness = Harness::new(640, 360, false);
        let context = context(&harness, 0);
        let caps = gst::Caps::builder("text/x-raw").build();
        let (sink, _) = appsink_for(Role::Text, &caps, &context);
        sink.set_state(gst::State::Playing).unwrap();
        let src = feeder(&sink);
        harness.output.begin_generation(1);
        context.gates.issue(1, gst::Seqnum::next());
        assert!(src.push_event(gst::event::Eos::new()));
        std::thread::sleep(Duration::from_millis(100));
        assert!(harness.seen.lock().unwrap().ended.is_empty());
        sink.set_state(gst::State::Null).unwrap();
    }

    #[test]
    fn the_end_tracker_counts_per_generation() {
        let ends = EndTracker {
            expected: 2,
            state: Mutex::new((0, 0)),
        };
        assert!(!ends.arrive(0));
        assert!(ends.arrive(0));
        // A new generation starts counting again.
        assert!(!ends.arrive(1));
        assert!(!ends.arrive(2));
        assert!(ends.arrive(2));
    }

    #[test]
    fn a_picture_is_held_back_the_sound_until_it_is_delivered_or_the_wait_runs_out() {
        gst::init().unwrap();
        let harness = Harness::new(640, 360, false);
        let prime = Arc::new(Prime {
            shown: Mutex::new(None),
            changed: Condvar::new(),
        });
        let waiter = {
            let (prime, output) = (Arc::clone(&prime), harness.output.clone());
            std::thread::spawn(move || {
                let began = Instant::now();
                prime.wait(0, &output);
                began.elapsed()
            })
        };
        std::thread::sleep(Duration::from_millis(100));
        prime.picture_delivered(0);
        assert!(waiter.join().unwrap() < Duration::from_millis(400));
        // Already delivered: no wait at all.
        let began = Instant::now();
        prime.wait(0, &harness.output);
        assert!(began.elapsed() < Duration::from_millis(50));
        // A generation change releases the sound at once.
        let output = harness.output.clone();
        let waiter = {
            let prime = Arc::clone(&prime);
            let output = output.clone();
            std::thread::spawn(move || {
                let began = Instant::now();
                prime.wait(5, &output);
                began.elapsed()
            })
        };
        std::thread::sleep(Duration::from_millis(60));
        output.begin_generation(6);
        assert!(waiter.join().unwrap() < Duration::from_millis(400));
        // A picture that never comes costs the timeout, not the stream.
        output.begin_generation(7);
        let began = Instant::now();
        prime.wait(7, &output);
        assert!(began.elapsed() >= PRIME_TIMEOUT - Duration::from_millis(50));
    }
}
