//! The media probe: plays a stream in a real window, with the UI doing what
//! it does while a reader plays video, and writes one JSON object per second.
//!
//! Spike E measured the CPU BGRA path with it (PLAN §12, §13). The UI load is
//! a long list scrolling at a steady speed and a settings panel that opens
//! and closes on a timer, so the video shares the foreground thread with
//! text layout and the panel's repaints, as the gate requires.

use std::cell::RefCell;
use std::io::Write;
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::profiler::{FrameEvent, FrameTimingCollector};
use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, Bounds, Context, Entity, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, ScrollStrategy, Styled as _, TitlebarOptions,
    UniformListScrollHandle, Window, WindowBounds, WindowHandle, WindowOptions, div, point, px,
    rgb, size, uniform_list,
};
use std::path::PathBuf;

use lt_format_api::stream::{AudioFormat, BackendKind, ClockMaster, StreamCaps};
use lt_format_host::stream::{
    HostClock, MediaSession, PcmSink, StreamError, StreamSource, StreamSpec, parse_cpu_list,
};
use serde_json::json;

use crate::video::{Shown, VideoLog, VideoView, missing_between};

/// What the UI does around the video.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct UiLoad {
    /// Rows in the list.
    pub rows: usize,
    /// Rows scrolled per second.
    pub rows_per_second: f64,
    /// Time between the settings panel opening.
    pub panel_every: Duration,
    /// Time it stays open.
    pub panel_open_for: Duration,
}

impl Default for UiLoad {
    fn default() -> Self {
        Self {
            rows: 20_000,
            rows_per_second: 40.0,
            panel_every: Duration::from_secs(8),
            panel_open_for: Duration::from_secs(4),
        }
    }
}

impl UiLoad {
    /// The row at the top of the list `elapsed` into the run.
    #[must_use]
    pub fn top_row(&self, elapsed: Duration) -> usize {
        if self.rows == 0 {
            return 0;
        }
        // The cast is of a non-negative value far below usize::MAX.
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let row = (elapsed.as_secs_f64() * self.rows_per_second) as usize;
        row % self.rows
    }

    /// Whether the settings panel is open `elapsed` into the run: it opens
    /// at the end of each period of `panel_every`, for `panel_open_for`.
    #[must_use]
    pub fn panel_open(&self, elapsed: Duration) -> bool {
        let period = self.panel_every.as_secs_f64();
        if period <= 0.0 {
            return false;
        }
        let into = elapsed.as_secs_f64() % period;
        into >= period - self.panel_open_for.as_secs_f64().min(period)
    }
}

/// The window around the video.
struct Shell {
    video: Entity<VideoView<Arc<MediaSession>>>,
    load: Option<UiLoad>,
    clock: Arc<dyn HostClock>,
    origin: Duration,
    scroll: UniformListScrollHandle,
    panel_opens: Rc<RefCell<u64>>,
    panel_was_open: bool,
}

const SETTINGS: [&str; 12] = [
    "Page order",
    "Reading direction",
    "Spread layout",
    "Stretch mode",
    "Resampling",
    "Cache size",
    "Preload pages",
    "Thumbnail size",
    "Slideshow interval",
    "Mouse gestures",
    "Theme",
    "Language",
];

impl Render for Shell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        window.request_animation_frame();
        let mut root = div()
            .size_full()
            .flex()
            .flex_row()
            .bg(rgb(0x1e_1e_22))
            .child(div().flex_1().h_full().child(self.video.clone()));
        let Some(load) = self.load else {
            return root;
        };
        let elapsed = self.clock.elapsed().saturating_sub(self.origin);
        self.scroll
            .scroll_to_item(load.top_row(elapsed), ScrollStrategy::Top);
        let rows = load.rows;
        let list = uniform_list(
            "page-list",
            rows,
            cx.processor(move |_this, range: Range<usize>, _window, _cx| {
                range
                    .map(|row| {
                        div()
                            .h(px(28.0))
                            .px_3()
                            .flex()
                            .items_center()
                            .text_color(rgb(0xd0_d0_d8))
                            .child(format!(
                                "{row:05}  page-{row:05}.jpg    {:.1} MB",
                                1.0 + (row % 17) as f64 / 10.0
                            ))
                    })
                    .collect::<Vec<_>>()
            }),
        )
        .track_scroll(&self.scroll)
        .h_full();
        root = root.child(div().w(px(420.0)).h_full().child(list));
        let open = load.panel_open(elapsed);
        if open && !self.panel_was_open {
            *self.panel_opens.borrow_mut() += 1;
        }
        self.panel_was_open = open;
        if open {
            let mut panel = div()
                .id("settings")
                .absolute()
                .top(px(40.0))
                .right(px(460.0))
                .w(px(360.0))
                .p_3()
                .gap_2()
                .flex()
                .flex_col()
                .bg(rgb(0x2b_2b_31))
                .text_color(rgb(0xee_ee_f2))
                .child("Settings");
            for (index, label) in SETTINGS.iter().enumerate() {
                panel = panel.child(
                    div()
                        .flex()
                        .justify_between()
                        .child(*label)
                        .child(format!("option {}", index % 4)),
                );
            }
            root = root.child(panel);
        }
        root
    }
}

/// Milliseconds of a duration.
fn millis(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1000.0
}

/// Count, median, 95th percentile and maximum of a sample.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Summary {
    /// Samples.
    pub n: usize,
    /// Median.
    pub p50: f64,
    /// 95th percentile, nearest rank.
    pub p95: f64,
    /// Largest.
    pub max: f64,
}

impl Summary {
    /// Summarises `values`; an empty sample is all zeros.
    #[must_use]
    pub fn of(mut values: Vec<f64>) -> Self {
        values.sort_by(f64::total_cmp);
        let at = |q: f64| -> f64 {
            // The rank is a small non-negative index.
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let rank = (q * values.len() as f64).ceil() as usize;
            values[rank.clamp(1, values.len()) - 1]
        };
        if values.is_empty() {
            return Self {
                n: 0,
                p50: 0.0,
                p95: 0.0,
                max: 0.0,
            };
        }
        Self {
            n: values.len(),
            p50: at(0.5),
            p95: at(0.95),
            max: values[values.len() - 1],
        }
    }

    fn json(self) -> serde_json::Value {
        json!({"n": self.n, "p50": self.p50, "p95": self.p95, "max": self.max})
    }
}

/// Everything one second's record is made of.
#[derive(Debug)]
pub struct SecondInputs<'a> {
    /// Seconds since the probe opened.
    pub second: u64,
    /// Pictures shown in the second.
    pub shown: &'a [Shown],
    /// Frames the view rendered.
    pub renders: u64,
    /// GPUI's `draw` times, in milliseconds.
    pub draws: Vec<f64>,
    /// GPUI's `present` times, in milliseconds.
    pub presents: Vec<f64>,
    /// Present-to-present intervals, in milliseconds.
    pub intervals: Vec<f64>,
    /// The display's refresh period, in milliseconds.
    pub refresh_ms: f64,
    /// The session's cumulative counters.
    pub session: SessionCounters,
    /// Times the settings panel has opened.
    pub panel_opens: u64,
}

/// One second of what the probe saw, as a JSON object.
#[must_use]
pub fn second_record(inputs: SecondInputs<'_>) -> serde_json::Value {
    let SecondInputs {
        second,
        shown,
        renders,
        draws,
        presents,
        intervals,
        refresh_ms,
        session,
        panel_opens,
    } = inputs;
    let lateness: Vec<f64> = shown
        .iter()
        .map(|picture| (picture.clock_us - picture.pts_us) as f64 / 1000.0)
        .collect();
    let late_intervals = intervals
        .iter()
        .filter(|&&ms| ms > 2.0 * refresh_ms)
        .count();
    let flashes: Vec<serde_json::Value> = shown
        .iter()
        .filter(|picture| picture.flash)
        .map(|picture| json!([picture.counter, picture.painted_ns]))
        .collect();
    json!({
        "t": second,
        "shown": shown.len(),
        "renders": renders,
        "missing": missing_between(shown),
        "copy_ms": Summary::of(shown.iter().map(|s| millis(s.copy)).collect()).json(),
        "paint_ms": Summary::of(shown.iter().map(|s| millis(s.paint)).collect()).json(),
        "lateness_ms": Summary::of(lateness.clone()).json(),
        "lateness_raw_ms": lateness,
        "copied_mib": shown.iter().map(|s| s.bytes).sum::<u64>() as f64 / 1_048_576.0,
        "draw_ms": Summary::of(draws).json(),
        "present_ms": Summary::of(presents).json(),
        "interval_ms": Summary::of(intervals).json(),
        "refresh_ms": refresh_ms,
        "late_intervals": late_intervals,
        "presented": session.presented,
        "late_dropped": session.late_dropped,
        "stale_dropped": session.stale_dropped,
        "frames_received": session.frames_received,
        "audio_chunks": session.audio_chunks,
        "clock_us": session.clock_us,
        "panel_opens": panel_opens,
        "flashes": flashes,
        "counters": [shown.first().and_then(|s| s.counter), shown.last().and_then(|s| s.counter)],
    })
}

/// Cumulative counters read from the session each second.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SessionCounters {
    /// Frames shown since the start.
    pub presented: u64,
    /// Due frames dropped.
    pub late_dropped: u64,
    /// Frames dropped as stale.
    pub stale_dropped: u64,
    /// Frames the host received.
    pub frames_received: u64,
    /// PCM records written to the sink.
    pub audio_chunks: u64,
    /// The media clock now.
    pub clock_us: i64,
}

impl SessionCounters {
    /// Reads the counters of `session`.
    #[must_use]
    pub fn of(session: &MediaSession) -> Self {
        let (scheduler, host) = session.stats();
        Self {
            presented: scheduler.presented,
            late_dropped: scheduler.late_dropped,
            stale_dropped: scheduler.stale_dropped,
            frames_received: host.frames_received,
            audio_chunks: host.audio_chunks,
            clock_us: session.clock_us(),
        }
    }
}

/// The audio format every probe plays.
pub const AUDIO: AudioFormat = AudioFormat {
    sample_rate: 48_000,
    channels: 2,
};

/// What the command line asks of a probe run.
#[derive(Clone, Debug, PartialEq)]
pub struct Args {
    /// Where the per-second records go.
    pub out: PathBuf,
    /// The media worker executable.
    pub worker: PathBuf,
    /// The library the worker drives.
    pub backend: BackendKind,
    /// The clip to play.
    pub clip: PathBuf,
    /// The frame box the worker fits pictures into.
    pub frame_box: (u32, u32),
    /// The window size in logical pixels.
    pub window: (f32, f32),
    /// Seconds to record.
    pub seconds: f64,
    /// The audio sink to play to; none plays silently.
    pub sink: Option<String>,
    /// Scroll a list and open a settings panel while playing.
    pub ui_load: bool,
    /// CPUs the worker may use; empty means all.
    pub cpus: Vec<usize>,
    /// Who keeps time.
    pub clock: ClockMaster,
    /// Frames per second the host shows at most; 0 means no cap.
    pub max_fps: u32,
}

impl Args {
    /// The usage line.
    pub const USAGE: &'static str = "usage: lt-media-probe OUT.jsonl --worker PATH --backend ffmpeg|gstreamer|mpv|synthetic --clip PATH \
    [--box WxH] [--window WxH] [--seconds N] [--sink NAME] [--ui-load] [--cpus 0,1,2] [--clock host|worker] [--max-fps N]";

    /// Parses the command line (without the program name).
    ///
    /// # Errors
    ///
    /// A message naming the first bad or missing argument.
    pub fn parse(args: impl IntoIterator<Item = String>) -> Result<Self, String> {
        let mut args = args.into_iter();
        let out = args.next().ok_or("missing OUT.jsonl")?;
        let mut parsed = Self {
            out: out.into(),
            worker: PathBuf::new(),
            backend: BackendKind::Synthetic,
            clip: PathBuf::new(),
            frame_box: (1920, 1080),
            window: (1280.0, 720.0),
            seconds: 60.0,
            sink: None,
            ui_load: false,
            cpus: Vec::new(),
            clock: ClockMaster::Host,
            max_fps: 0,
        };
        let (mut worker, mut clip, mut backend) = (false, false, false);
        while let Some(flag) = args.next() {
            let mut value = || args.next().ok_or(format!("{flag} needs a value"));
            match flag.as_str() {
                "--worker" => {
                    parsed.worker = value()?.into();
                    worker = true;
                }
                "--clip" => {
                    parsed.clip = value()?.into();
                    clip = true;
                }
                "--backend" => {
                    parsed.backend = match value()?.as_str() {
                        "ffmpeg" => BackendKind::Ffmpeg,
                        "gstreamer" => BackendKind::Gstreamer,
                        "mpv" => BackendKind::Mpv,
                        "synthetic" => BackendKind::Synthetic,
                        other => return Err(format!("unknown backend {other}")),
                    };
                    backend = true;
                }
                "--box" => parsed.frame_box = size_pair(&value()?)?,
                "--window" => {
                    let (w, h) = size_pair(&value()?)?;
                    parsed.window = (
                        f32::from(u16::try_from(w).map_err(|_| "window too wide")?),
                        f32::from(u16::try_from(h).map_err(|_| "window too tall")?),
                    );
                }
                "--seconds" => {
                    parsed.seconds = value()?.parse().map_err(|_| "--seconds takes a number")?;
                }
                "--sink" => parsed.sink = Some(value()?),
                "--ui-load" => parsed.ui_load = true,
                "--cpus" => parsed.cpus = parse_cpu_list(&value()?)?,
                "--clock" => {
                    parsed.clock = match value()?.as_str() {
                        "host" => ClockMaster::Host,
                        "worker" => ClockMaster::Worker,
                        other => return Err(format!("unknown clock {other}")),
                    };
                }
                "--max-fps" => {
                    parsed.max_fps = value()?.parse().map_err(|_| "--max-fps takes a number")?;
                }
                other => return Err(format!("unknown argument {other}")),
            }
        }
        for (given, name) in [
            (worker, "--worker"),
            (backend, "--backend"),
            (clip, "--clip"),
        ] {
            if !given {
                return Err(format!("{name} is required"));
            }
        }
        Ok(parsed)
    }

    /// Starts the stream these arguments describe, playing to `sink` when
    /// the arguments name an audio sink and the caller opened one.
    ///
    /// # Errors
    ///
    /// The failure to open the clip or start the worker.
    pub fn start(&self, sink: Option<Box<dyn PcmSink>>) -> Result<MediaSession, StreamError> {
        let mut spec = StreamSpec::new(self.worker.clone(), self.backend);
        spec.cpus.clone_from(&self.cpus);
        let source = StreamSource::from_path(&self.clip)?;
        let audio = sink.is_some() && self.clock == ClockMaster::Host;
        let caps = StreamCaps {
            max_width: self.frame_box.0,
            max_height: self.frame_box.1,
            max_fps: self.max_fps,
            audio: audio.then_some(AUDIO),
            audio_lead_ms: 400,
            clock: self.clock,
        };
        MediaSession::start(&spec, &source, caps, sink)
    }

    /// The probe configuration these arguments ask for.
    #[must_use]
    pub fn config(&self) -> ProbeConfig {
        ProbeConfig {
            window: self.window,
            seconds: self.seconds,
            ui_load: self.ui_load.then(UiLoad::default),
        }
    }
}

fn size_pair(text: &str) -> Result<(u32, u32), String> {
    let (w, h) = text.split_once('x').ok_or(format!("{text} is not WxH"))?;
    let parse = |part: &str| {
        part.parse::<u32>()
            .map_err(|_| format!("{text} is not WxH"))
    };
    Ok((parse(w)?, parse(h)?))
}

/// How to run the probe.
#[derive(Clone, Debug)]
pub struct ProbeConfig {
    /// Window size in logical pixels.
    pub window: (f32, f32),
    /// Seconds to record before quitting.
    pub seconds: f64,
    /// The UI load around the video, or none.
    pub ui_load: Option<UiLoad>,
}

/// A running probe.
pub struct MediaProbe {
    handle: WindowHandle<Shell>,
    video_log: Rc<RefCell<VideoLog>>,
    session: Arc<MediaSession>,
    collector: FrameTimingCollector,
    panel_opens: Rc<RefCell<u64>>,
    sink: Box<dyn Write>,
    clock: Arc<dyn HostClock>,
    origin: Duration,
    second: u64,
    last_present: Option<Instant>,
}

impl MediaProbe {
    /// Opens the window, pacing UI load and elapsed time with `session`'s clock.
    ///
    /// # Errors
    ///
    /// When the window cannot be opened.
    pub fn open(
        config: &ProbeConfig,
        session: Arc<MediaSession>,
        sink: Box<dyn Write>,
        cx: &mut App,
    ) -> gpui_kit::Result<Self> {
        let clock = session.clock();
        Self::open_with_clock(config, session, sink, clock, cx)
    }

    /// Opens the window using `clock` for UI load pacing and elapsed time.
    ///
    /// # Errors
    ///
    /// When the window cannot be opened.
    pub fn open_with_clock(
        config: &ProbeConfig,
        session: Arc<MediaSession>,
        sink: Box<dyn Write>,
        clock: Arc<dyn HostClock>,
        cx: &mut App,
    ) -> gpui_kit::Result<Self> {
        let _ = gpui_kit::profiler::set_trace_enabled(true);
        let video_log = Rc::new(RefCell::new(VideoLog::default()));
        let panel_opens = Rc::new(RefCell::new(0));
        let origin = clock.elapsed();
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                point(px(0.0), px(0.0)),
                size(px(config.window.0), px(config.window.1)),
            ))),
            titlebar: Some(TitlebarOptions {
                title: Some("lt-probe-0".into()),
                ..TitlebarOptions::default()
            }),
            // The worst case for the atlas: a window that animates at the
            // display rate even when it is not focused.
            inactive_frame_interval: crate::pacing::inactive_frame_interval(
                crate::pacing::WindowRole::Probe,
            ),
            ..WindowOptions::default()
        };
        let load = config.ui_load;
        let feed = Arc::clone(&session);
        let log = Rc::clone(&video_log);
        let opens = Rc::clone(&panel_opens);
        let shell_clock = Arc::clone(&clock);
        let handle = crate::window::open(options, cx, move |_, cx| {
            let video = cx.new(|_| VideoView::new(feed, log));
            cx.new(|_| Shell {
                video,
                load,
                clock: shell_clock,
                origin,
                scroll: UniformListScrollHandle::new(),
                panel_opens: opens,
                panel_was_open: false,
            })
        })?;
        Ok(Self {
            handle,
            video_log,
            session,
            collector: FrameTimingCollector::new(),
            panel_opens,
            sink,
            clock,
            origin,
            second: 0,
            last_present: None,
        })
    }

    /// Time elapsed since this probe opened according to its clock.
    #[must_use]
    pub fn elapsed(&self) -> Duration {
        self.clock.elapsed().saturating_sub(self.origin)
    }

    /// Opens the probe and records every second until `config.seconds` have
    /// passed, then quits. A write failure ends the run and is returned.
    ///
    /// # Errors
    ///
    /// When the window cannot be opened.
    pub fn run(
        config: &ProbeConfig,
        session: Arc<MediaSession>,
        sink: Box<dyn Write>,
        cx: &mut App,
    ) -> gpui_kit::Result<gpui_kit::Task<std::io::Result<()>>> {
        let mut probe = Self::open(config, session, sink, cx)?;
        let seconds = config.seconds;
        Ok(cx.spawn(async move |cx| {
            let outcome = loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let ticked = probe.tick();
                if ticked.is_err() || probe.elapsed().as_secs_f64() >= seconds {
                    break ticked;
                }
            };
            cx.update(|cx| cx.quit());
            outcome
        }))
    }

    /// The probe's window.
    #[must_use]
    pub fn window(&self) -> AnyWindowHandle {
        self.handle.into()
    }

    /// Writes the record for the second that just ended.
    ///
    /// # Errors
    ///
    /// When the sink cannot be written.
    pub fn tick(&mut self) -> std::io::Result<()> {
        self.second += 1;
        let (shown, renders) = {
            let mut log = self.video_log.borrow_mut();
            (
                std::mem::take(&mut log.shown),
                std::mem::take(&mut log.renders),
            )
        };
        let window_id = self.handle.window_id();
        let (mut draws, mut presents, mut intervals) = (Vec::new(), Vec::new(), Vec::new());
        let mut refresh = None;
        for event in self.collector.collect_unseen() {
            match event {
                FrameEvent::Draw(timing) if timing.window_id == window_id => {
                    draws.push(millis(timing.draw_end - timing.draw_start));
                    refresh = timing.refresh_interval.or(refresh);
                }
                FrameEvent::Present(timing) if timing.window_id == window_id => {
                    presents.push(millis(timing.present_end - timing.present_start));
                    if let Some(previous) = self.last_present.replace(timing.present_end) {
                        intervals.push(millis(timing.present_end - previous));
                    }
                }
                _ => {}
            }
        }
        let record = second_record(SecondInputs {
            second: self.second,
            shown: &shown,
            renders,
            draws,
            presents,
            intervals,
            refresh_ms: refresh.map_or(1000.0 / 60.0, millis),
            session: SessionCounters::of(&self.session),
            panel_opens: *self.panel_opens.borrow(),
        });
        writeln!(self.sink, "{record}")?;
        self.sink.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(text: &str) -> Vec<String> {
        text.split_whitespace().map(str::to_owned).collect()
    }

    #[test]
    fn arguments_parse_and_name_what_is_missing_or_wrong() {
        let args = Args::parse(words(
            "out.jsonl --worker w --backend mpv --clip c.mkv --box 3840x2160 --window 1920x1080 \
             --seconds 30 --sink agent-test --ui-load --cpus 0-1,16 --clock worker --max-fps 30",
        ))
        .unwrap();
        assert_eq!(args.backend, BackendKind::Mpv);
        assert_eq!(args.frame_box, (3840, 2160));
        assert_eq!(args.window, (1920.0, 1080.0));
        assert_eq!(args.cpus, vec![0, 1, 16]);
        assert_eq!(args.clock, ClockMaster::Worker);
        assert_eq!(
            (args.sink.as_deref(), args.ui_load, args.max_fps),
            (Some("agent-test"), true, 30)
        );
        assert!(args.config().ui_load.is_some());
        for (bad, why) in [
            ("", "missing OUT"),
            ("o --worker w --clip c", "--backend is required"),
            (
                "o --worker w --backend nope --clip c",
                "unknown backend nope",
            ),
            ("o --backend mpv --clip c", "--worker is required"),
            ("o --worker w --backend mpv", "--clip is required"),
            ("o --worker w --backend mpv --clip c --box 12", "not WxH"),
            ("o --worker w --backend mpv --clip c --box axb", "not WxH"),
            (
                "o --worker w --backend mpv --clip c --seconds x",
                "takes a number",
            ),
            (
                "o --worker w --backend mpv --clip c --cpus 1,x",
                "bad cpu x",
            ),
            (
                "o --worker w --backend mpv --clip c --clock sun",
                "unknown clock sun",
            ),
            (
                "o --worker w --backend mpv --clip c --max-fps",
                "needs a value",
            ),
            (
                "o --worker w --backend mpv --clip c --window 99999x1",
                "too wide",
            ),
            (
                "o --worker w --backend mpv --clip c --frobnicate",
                "unknown argument",
            ),
        ] {
            let error = Args::parse(words(bad)).unwrap_err();
            assert!(error.contains(why), "{bad:?}: {error}");
        }
        assert!(Args::USAGE.starts_with("usage: lt-media-probe"));
    }

    #[test]
    fn the_list_scrolls_at_a_steady_rate_and_wraps() {
        let load = UiLoad {
            rows: 100,
            rows_per_second: 40.0,
            ..UiLoad::default()
        };
        assert_eq!(load.top_row(Duration::ZERO), 0);
        assert_eq!(load.top_row(Duration::from_millis(500)), 20);
        assert_eq!(load.top_row(Duration::from_millis(3000)), 20);
        let empty = UiLoad {
            rows: 0,
            ..UiLoad::default()
        };
        assert_eq!(empty.top_row(Duration::from_secs(5)), 0);
    }

    #[test]
    fn the_settings_panel_opens_at_the_end_of_each_period() {
        let load = UiLoad {
            panel_every: Duration::from_secs(8),
            panel_open_for: Duration::from_secs(3),
            ..UiLoad::default()
        };
        assert!(!load.panel_open(Duration::from_secs(1)));
        assert!(!load.panel_open(Duration::from_millis(4_900)));
        assert!(load.panel_open(Duration::from_millis(5_100)));
        assert!(load.panel_open(Duration::from_millis(7_900)));
        assert!(!load.panel_open(Duration::from_millis(8_100)));
        assert!(load.panel_open(Duration::from_millis(13_500)));
        let never = UiLoad {
            panel_every: Duration::ZERO,
            ..UiLoad::default()
        };
        assert!(!never.panel_open(Duration::from_secs(9)));
    }

    #[test]
    fn summaries_use_nearest_rank_percentiles() {
        let values: Vec<f64> = (1..=100).map(f64::from).collect();
        let summary = Summary::of(values);
        assert_eq!(
            (summary.n, summary.p50, summary.p95, summary.max),
            (100, 50.0, 95.0, 100.0)
        );
        let one = Summary::of(vec![7.0]);
        assert_eq!((one.p50, one.p95, one.max), (7.0, 7.0, 7.0));
        assert_eq!(Summary::of(Vec::new()).n, 0);
    }

    fn shown(counter: u32, flash: bool, painted_ns: u64) -> Shown {
        Shown {
            decided_ns: painted_ns,
            painted_ns,
            pts_us: i64::from(counter) * 33_333,
            clock_us: i64::from(counter) * 33_333 + 4_000,
            generation: 0,
            counter: Some(counter),
            flash,
            copy: Duration::from_millis(2),
            paint: Duration::from_micros(300),
            bytes: 8_294_400,
        }
    }

    #[test]
    fn a_second_record_carries_gaps_lateness_flashes_and_counters() {
        let pictures = [
            shown(30, true, 111),
            shown(31, false, 222),
            shown(33, false, 333),
        ];
        let counters = SessionCounters {
            presented: 90,
            late_dropped: 1,
            ..SessionCounters::default()
        };
        let record = second_record(SecondInputs {
            second: 7,
            shown: &pictures,
            renders: 60,
            draws: vec![0.2, 0.4],
            presents: vec![1.0],
            intervals: vec![16.7, 16.7, 40.0],
            refresh_ms: 16.7,
            session: counters,
            panel_opens: 2,
        });
        assert_eq!(record["t"], 7);
        assert_eq!(record["shown"], 3);
        assert_eq!(record["missing"], 1);
        assert_eq!(record["late_intervals"], 1);
        assert_eq!(record["flashes"], json!([[30, 111]]));
        assert_eq!(record["counters"], json!([30, 33]));
        assert_eq!(record["late_dropped"], 1);
        assert_eq!(record["panel_opens"], 2);
        assert!((record["lateness_ms"]["p50"].as_f64().unwrap() - 4.0).abs() < 0.01);
        assert!((record["copied_mib"].as_f64().unwrap() - 23.73).abs() < 0.05);
    }
}
