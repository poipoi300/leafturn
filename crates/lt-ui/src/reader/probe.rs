//! A measurement driver for the reader itself: scripted view commands on real
//! reader windows, and one JSON record per window per second.
//!
//! The renderer probe (`crate::probe`) draws procedural pages through the
//! page element alone. This driver goes through the reader's own input path,
//! so a book opened from disk, such as the 24k × 16k tiled TIFF, is measured
//! through the decode service, the page model and every window's atlas.
//! Tracing stays off: the driver records only what the page element already
//! measures, so a long run does not grow GPUI's frame-timing buffer.

use std::io::Write;
use std::time::{Duration, Instant};

use gpui_kit::profiler::{FrameEvent, FrameTimingCollector};
use gpui_kit::{App, WindowHandle};
use lt_command::{Argument, CommandId, Invocation};
use lt_core::pan_zoom::Direction;

use super::ReaderView;
use crate::page::{AtlasReport, FrameReport, Milestone, SharedAtlas};
use crate::probe::Summary;

mod sampler;

pub use sampler::{
    Attachment, FrameLog, Input, InputKind, READABLE_EDGE, READY_WITHIN, Sample, Sampler,
};

/// What the driver does to the reader.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ReaderScenario {
    /// Opens the book at its initial fit and leaves it alone.
    Open,
    /// Actual size, then a serpentine pan at a constant speed that keeps
    /// exposing tiles.
    Pan,
    /// The pan, with a zoom out and back in at a fixed cadence, so levels
    /// change as well.
    Churn,
    /// Two-page spreads turned forward at a reading pace, back to the first
    /// page at the end of the book, then a rest with nothing issued.
    Turns,
}

/// Driver parameters.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ReaderProbeConfig {
    /// What to do.
    pub scenario: ReaderScenario,
    /// Wall-clock duration.
    pub seconds: f64,
    /// Pan speed in device pixels per second.
    pub speed: f64,
    /// Also record GPUI's own draw and present timings, which keeps a frame
    /// timing buffer growing: off for long runs.
    pub trace: bool,
}

impl Default for ReaderProbeConfig {
    fn default() -> Self {
        Self {
            scenario: ReaderScenario::Open,
            seconds: 8.0,
            speed: 1500.0,
            trace: false,
        }
    }
}

impl ReaderProbeConfig {
    /// Parses `scenario[:seconds[:trace]]`, such as `pan:600`, `turns:120` or
    /// `churn:60:trace`.
    ///
    /// # Errors
    ///
    /// Returns a message naming the bad scenario or duration.
    pub fn parse(text: &str) -> Result<Self, String> {
        let mut parts = text.split(':');
        let name = parts.next().unwrap_or_default();
        let seconds = parts.next().unwrap_or_default();
        let trace = match parts.next() {
            None => false,
            Some("trace") => true,
            Some(other) => return Err(format!("unknown probe option {other}")),
        };
        let scenario = match name {
            "open" => ReaderScenario::Open,
            "pan" => ReaderScenario::Pan,
            "churn" => ReaderScenario::Churn,
            "turns" => ReaderScenario::Turns,
            other => return Err(format!("unknown reader scenario {other}")),
        };
        let mut config = Self {
            scenario,
            seconds: match scenario {
                ReaderScenario::Open => 8.0,
                ReaderScenario::Turns => 120.0,
                ReaderScenario::Pan | ReaderScenario::Churn => 600.0,
            },
            trace,
            ..Self::default()
        };
        if !seconds.is_empty() {
            config.seconds = seconds
                .parse::<f64>()
                .ok()
                .filter(|seconds| seconds.is_finite() && *seconds > 0.0)
                .ok_or_else(|| format!("{seconds} is not a positive duration"))?;
        }
        Ok(config)
    }

    /// The rest that ends the run, with no command and no record until it
    /// is over, so idle activity can be measured from outside. It is never
    /// longer than the run.
    #[must_use]
    pub fn idle(&self) -> Duration {
        if self.scenario == ReaderScenario::Turns {
            IDLE.min(Duration::from_secs_f64(self.seconds))
        } else {
            Duration::ZERO
        }
    }
}

/// One scripted command and the time it is due, in script time.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Step {
    /// Show the page at actual size from its origin.
    ActualSize,
    /// Fit the page to the window.
    Fit,
    /// A pan by this fraction of the viewport.
    Pan(Direction, f64),
    /// A zoom step.
    Zoom(bool),
    /// Motion ends here: nothing is issued, and the run times the refinement.
    Rest,
    /// Show two pages side by side.
    Spread,
    /// Turn to the next frame, or to the first page from the last.
    Turn,
}

/// Time between pan commands.
const PAN_PERIOD: Duration = Duration::from_millis(100);
/// The reader opens and settles before the script starts.
const SETTLE: Duration = Duration::from_secs(4);
/// A pan leg's length: across a 24k page at the default speed, with margin.
const LEG: Duration = Duration::from_secs(18);
/// How long the view rests after each leg.
const REST: Duration = Duration::from_secs(2);
/// How often the churn scenario zooms out and back.
const ZOOM_CYCLE: Duration = Duration::from_secs(40);
/// Zoom steps out and back in a churn cycle.
const ZOOM_STEPS: u32 = 8;
/// Time between the zoom steps of one churn zoom.
const ZOOM_SPACING: Duration = Duration::from_millis(250);
/// Rows of a serpentine before the page is reset to its origin.
const ROWS: u128 = 10;
/// Time between page turns: a fast reader's pace, which leaves the loader
/// time to prepare the next spread.
const TURN_PERIOD: Duration = Duration::from_secs(1);
/// The spread settles this long after the page mode changes before the
/// first turn.
const TURN_LEAD: Duration = Duration::from_secs(2);
/// The rest at the end of a turns run.
const IDLE: Duration = Duration::from_secs(10);
/// The start of the rest, while the last turn settles, where paints are not
/// counted as paints at rest.
const IDLE_SETTLE: Duration = Duration::from_secs(2);

/// Pan sizes as fractions of the viewport's width and height.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct PanSize {
    pub across: f64,
    pub down: f64,
}

/// The commands due in `(from, until]` of the probe's time, in time order.
pub(crate) fn steps(
    scenario: ReaderScenario,
    from: Duration,
    until: Duration,
    pan: PanSize,
) -> Vec<Step> {
    let mut due: Vec<(u128, Step)> = Vec::new();
    match scenario {
        ReaderScenario::Open => return Vec::new(),
        ReaderScenario::Turns => return turn_steps(from, until),
        ReaderScenario::Pan | ReaderScenario::Churn => {}
    }
    if from < SETTLE && SETTLE <= until {
        due.push((0, Step::ActualSize));
    }
    // Script time, in milliseconds, starts once the reader has settled.
    let (before, t) = (from.saturating_sub(SETTLE), until.saturating_sub(SETTLE));
    let period = PAN_PERIOD.as_millis();
    // The serpentine: a leg of pans, a smooth pan down one viewport, a rest,
    // and a leg back. After the last row the page returns to its origin.
    let across = u128::from(LEG.as_secs()) * 1000 / period;
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // 1..=1000 steps.
    let down = ((1.0 / pan.down.clamp(0.001, 1.0)).ceil() as u128).max(1);
    let rest = REST.as_millis() / period;
    let cycle = across + down + rest;
    for tick in before.as_millis() / period + 1..=t.as_millis() / period {
        let (leg, within) = (tick / cycle, tick % cycle);
        let last_row = leg % (2 * ROWS) == 2 * ROWS - 1;
        let at = tick * period;
        if within < across {
            let direction = if leg % 2 == 0 {
                Direction::Left
            } else {
                Direction::Right
            };
            due.push((at, Step::Pan(direction, pan.across)));
        } else if within < across + down {
            if !last_row {
                due.push((at, Step::Pan(Direction::Down, pan.down)));
            } else if within == across {
                due.push((at, Step::Fit));
                due.push((at, Step::ActualSize));
            }
            // Motion ends with the last step down, and the rest is timed from it.
            // The last row only re-fits the page: no motion ends there, so
            // there is no rest to time and no paint to wait for.
            if within == across + down - 1 && !last_row {
                due.push((at, Step::Rest));
            }
        }
    }
    if scenario == ReaderScenario::Churn {
        // Each cycle zooms out at its start and back in at its middle.
        let cycle = ZOOM_CYCLE.as_millis();
        for index in before.as_millis() / cycle..=t.as_millis() / cycle {
            for (offset, zoom_in) in [(0, false), (cycle / 2, true)] {
                for step in 0..u128::from(ZOOM_STEPS) {
                    let at = index * cycle + offset + (step + 1) * ZOOM_SPACING.as_millis();
                    if before.as_millis() < at && at <= t.as_millis() {
                        due.push((at, Step::Zoom(zoom_in)));
                    }
                }
            }
        }
    }
    due.sort_by_key(|&(at, _)| at);
    due.into_iter().map(|(_, step)| step).collect()
}

/// The turns scenario's commands due in `(from, until]`: the spread once
/// the reader has settled, then a turn every period.
fn turn_steps(from: Duration, until: Duration) -> Vec<Step> {
    let mut due = Vec::new();
    if from < SETTLE && SETTLE <= until {
        due.push(Step::Spread);
    }
    let start = SETTLE + TURN_LEAD;
    let period = TURN_PERIOD.as_millis();
    let tick = |at: Duration| {
        at.checked_sub(start)
            .map(|since| since.as_millis() / period)
    };
    // Turn k is due at start + k periods, from k = 0.
    let first = if from < start {
        0
    } else {
        tick(from).map_or(0, |k| k + 1)
    };
    let last = tick(until);
    if let Some(last) = last {
        due.extend((first..=last).map(|_| Step::Turn));
    }
    due
}

fn invocation(id: CommandId, argument: Option<Argument>) -> Invocation {
    id.spec()
        .invocation(argument)
        .expect("probe commands take the arguments they are given")
}

impl Step {
    fn invocation(self, zoom_fraction: f64) -> Option<Invocation> {
        Some(match self {
            Self::Rest => return None,
            Self::ActualSize => invocation(CommandId::ActualSize, None),
            Self::Fit => invocation(CommandId::FitToWindow, None),
            Self::Spread => invocation(CommandId::SetFacingPages, None),
            Self::Turn => invocation(CommandId::NextPage, None),
            Self::Pan(direction, fraction) => invocation(
                CommandId::PanView,
                Some(Argument::Pan {
                    direction,
                    fraction,
                    allow_cross_scroll: false,
                }),
            ),
            Self::Zoom(zoom_in) => invocation(
                if zoom_in {
                    CommandId::ZoomIn
                } else {
                    CommandId::ZoomOut
                },
                Some(Argument::Zoom {
                    fraction: zoom_fraction,
                    snap_to_default: false,
                }),
            ),
        })
    }
}

fn millis(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1e3
}

fn mib(bytes: u64) -> f64 {
    #[allow(clippy::cast_precision_loss)] // Reporting precision.
    let value = bytes as f64 / f64::from(1u32 << 20);
    value
}

fn mpx(pixels: u64) -> f64 {
    #[allow(clippy::cast_precision_loss)] // Reporting precision.
    let value = pixels as f64 / 1e6;
    value
}

/// Everything one window measured over the run.
#[derive(Default)]
struct Totals {
    exposures: Vec<f64>,
    paints: Vec<f64>,
    input_to_paint: Vec<f64>,
    refine_after_rest: Vec<f64>,
    /// GPUI's draw and present times, recorded only when tracing.
    draws: Vec<f64>,
    presents: Vec<f64>,
    previews: Vec<f64>,
    completes: Vec<f64>,
    frames: usize,
    max_upload: u64,
    /// The most device pixels one paint asked the GPU to rasterise.
    max_raster: u64,
    deferred: u64,
    uncovered: usize,
    peak_atlas: u64,
    /// Commands issued and not yet followed by a paint.
    commands: Vec<Instant>,
    /// Rests begun and not yet refined.
    rests: Vec<Instant>,
    /// What each input made the user wait for.
    sampler: Sampler,
    /// Page paints during the closing rest.
    idle_frames: usize,
}

/// What one second of a window's paints added to the totals.
#[derive(Default)]
struct Latencies {
    input_to_paint: Vec<f64>,
    refine_after_rest: Vec<f64>,
}

impl Totals {
    /// Folds in what the window recorded, matching each issued command and
    /// each rest to the paints that answer them.
    fn add(&mut self, report: &AtlasReport) -> Latencies {
        let mut latencies = Latencies::default();
        for frame in &report.frames {
            self.frames += 1;
            self.paints.push(millis(frame.paint));
            self.max_upload = self.max_upload.max(frame.upload_bytes);
            self.max_raster = self.max_raster.max(frame.raster_pixels);
            self.deferred += u64::from(frame.deferred);
            self.uncovered += usize::from(frame.uncovered_detail > 0);
            self.peak_atlas = self.peak_atlas.max(frame.atlas_bytes);
            let answered = self.commands.partition_point(|&at| at <= frame.at);
            for at in self.commands.drain(..answered) {
                latencies.input_to_paint.push(millis(frame.at - at));
            }
            // A rest is answered by the first paint at or after it that has
            // every visible tile at detail: the last step's own paint counts
            // only if it is already refined.
            let refined = frame.missing_detail == 0;
            let begun = self.rests.partition_point(|&at| at <= frame.at);
            let waiting: Vec<_> = self.rests.drain(..begun).collect();
            for at in waiting {
                if refined {
                    latencies.refine_after_rest.push(millis(frame.at - at));
                } else {
                    self.rests.insert(0, at);
                }
            }
        }
        self.exposures
            .extend(report.latencies.iter().copied().map(millis));
        for milestone in &report.milestones {
            match milestone {
                Milestone::Preview(at) => self.previews.push(millis(*at)),
                Milestone::Complete(at) => self.completes.push(millis(*at)),
            }
        }
        self.input_to_paint
            .extend_from_slice(&latencies.input_to_paint);
        self.refine_after_rest
            .extend_from_slice(&latencies.refine_after_rest);
        latencies
    }

    /// The open's and the turns' samples as summary fields, times from the
    /// input and, for the open, from `launched` as well.
    fn samples_json(&self, launched: Option<Instant>) -> String {
        let samples = &self.sampler.samples;
        let open = samples
            .iter()
            .find(|sample| sample.kind == InputKind::Open)
            .map_or_else(
                || "null".to_owned(),
                |open| {
                    let since = |at: Option<Duration>| {
                        at.zip(launched).map_or_else(
                            || "null".to_owned(),
                            |(at, launched)| format!("{:.3}", millis(open.input + at - launched)),
                        )
                    };
                    format!(
                        concat!(
                            "{{\"pages\":{},\"readable_ms\":{:.3},\"full_ms\":{},",
                            "\"launch_readable_ms\":{},\"launch_full_ms\":{}}}"
                        ),
                        open.pages,
                        millis(open.readable),
                        optional_millis(open.full),
                        since(Some(open.readable)),
                        since(open.full),
                    )
                },
            );
        let turns = |pages: usize| {
            samples
                .iter()
                .filter(move |sample| sample.kind == InputKind::Turn && sample.pages == pages)
        };
        let times = |pages, field: fn(&Sample) -> Option<Duration>| {
            Summary::of(turns(pages).filter_map(field).map(millis).collect()).json()
        };
        let sampler = &self.sampler;
        format!(
            concat!(
                "\"open\":{},\"turn_inputs\":{},\"spread_turns\":{},\"full_spread_turns\":{},",
                "\"ready_spread_turns\":{},",
                "\"spread_turn_readable_ms\":{},\"spread_turn_full_ms\":{},",
                "\"attachments\":{},\"stale_attached\":{},\"superseded_frames\":{},",
                "\"abandoned\":{},\"stale_paints\":{},\"idle_frames\":{}"
            ),
            open,
            self.sampler.turns,
            turns(2).count(),
            turns(2).filter(|sample| sample.full.is_some()).count(),
            turns(2).filter(|sample| sample.ready).count(),
            times(2, |sample| Some(sample.readable)),
            times(2, |sample| sample.full),
            sampler.attachments,
            sampler.stale_attached,
            sampler.superseded,
            sampler.abandoned,
            sampler.stale_paints,
            self.idle_frames,
        )
    }

    fn summary_json(&self, window: usize, launched: Option<Instant>) -> String {
        let trace = if self.draws.is_empty() && self.presents.is_empty() {
            String::new()
        } else {
            format!(
                ",\"draw_ms\":{},\"present_ms\":{}",
                Summary::of(self.draws.clone()).json(),
                Summary::of(self.presents.clone()).json()
            )
        };
        format!(
            concat!(
                "{{\"summary\":true,\"window\":{},\"frames\":{},\"paint_ms\":{},",
                "\"input_to_paint_ms\":{},\"refine_after_rest_ms\":{},\"exposure_ms\":{},",
                "\"first_preview_ms\":{:?},\"first_complete_ms\":{:?},",
                "\"max_upload_mib_per_frame\":{:.3},\"max_raster_mpx\":{:.3},",
                "\"deferred\":{},\"uncovered_frames\":{},\"peak_page_atlas_mib\":{:.3},",
                "{}{}}}"
            ),
            window,
            self.frames,
            Summary::of(self.paints.clone()).json(),
            Summary::of(self.input_to_paint.clone()).json(),
            Summary::of(self.refine_after_rest.clone()).json(),
            Summary::of(self.exposures.clone()).json(),
            self.previews,
            self.completes,
            mib(self.max_upload),
            mpx(self.max_raster),
            self.deferred,
            self.uncovered,
            mib(self.peak_atlas),
            self.samples_json(launched),
            trace,
        )
    }
}

fn optional_millis(duration: Option<Duration>) -> String {
    duration.map_or_else(|| "null".to_owned(), |at| format!("{:.3}", millis(at)))
}

fn sample_json(sample: &Sample) -> String {
    format!(
        concat!(
            "{{\"generation\":{},\"kind\":\"{}\",\"pages\":{},",
            "\"readable_ms\":{:.3},\"full_ms\":{},\"ready\":{}}}"
        ),
        sample.generation,
        sample.kind.name(),
        sample.pages,
        millis(sample.readable),
        optional_millis(sample.full),
        sample.ready,
    )
}

fn second_json(
    second: u64,
    window: usize,
    report: &AtlasReport,
    latencies: &Latencies,
    previous_atlas: u64,
    extra: &[String],
) -> String {
    let frames: &[FrameReport] = &report.frames;
    let exposures: Vec<f64> = report.latencies.iter().copied().map(millis).collect();
    let atlas = frames
        .last()
        .map_or(previous_atlas, |frame| frame.atlas_bytes);
    format!(
        concat!(
            "{{\"t\":{},\"window\":{},\"page_frames\":{},\"paint_ms\":{},",
            "\"input_to_paint_ms\":{},\"refine_after_rest_ms\":{},",
            "\"uploads\":{},\"upload_mib\":{:.3},\"max_upload_mib_per_frame\":{:.3},",
            "\"max_raster_mpx\":{:.3},",
            "\"deferred\":{},\"evicted\":{},\"missing_frames\":{},\"uncovered_frames\":{},",
            "\"level\":{},\"page_atlas_mib\":{:.3},\"exposure_ms\":{},\"exposure_raw_ms\":[{}],",
            "\"milestones\":[{}]{}}}"
        ),
        second,
        window,
        frames.len(),
        Summary::of(frames.iter().map(|f| millis(f.paint)).collect()).json(),
        Summary::of(latencies.input_to_paint.clone()).json(),
        Summary::of(latencies.refine_after_rest.clone()).json(),
        frames.iter().map(|f| u64::from(f.uploads)).sum::<u64>(),
        mib(frames.iter().map(|f| f.upload_bytes).sum()),
        mib(frames.iter().map(|f| f.upload_bytes).max().unwrap_or(0)),
        mpx(frames.iter().map(|f| f.raster_pixels).max().unwrap_or(0)),
        frames.iter().map(|f| u64::from(f.deferred)).sum::<u64>(),
        frames.iter().map(|f| f.evicted).sum::<usize>(),
        frames.iter().filter(|f| f.missing_detail > 0).count(),
        frames.iter().filter(|f| f.uncovered_detail > 0).count(),
        frames.last().map_or(0, |f| f.level),
        mib(atlas),
        Summary::of(exposures.clone()).json(),
        exposures
            .iter()
            .map(|ms| format!("{ms:.3}"))
            .collect::<Vec<_>>()
            .join(","),
        report
            .milestones
            .iter()
            .map(|milestone| match milestone {
                Milestone::Preview(at) => format!("[\"preview\",{:.3}]", millis(*at)),
                Milestone::Complete(at) => format!("[\"complete\",{:.3}]", millis(*at)),
            })
            .collect::<Vec<_>>()
            .join(","),
        extra
            .iter()
            .map(|field| format!(",{field}"))
            .collect::<String>(),
    )
}

/// Drives reader windows through a scenario and records them.
pub struct ReaderProbe {
    windows: Vec<WindowHandle<ReaderView>>,
    config: ReaderProbeConfig,
    sink: Box<dyn Write>,
    totals: Vec<Totals>,
    atlas: Vec<u64>,
    collector: Option<FrameTimingCollector>,
    started: Instant,
    scripted: Duration,
    second: u64,
    /// When the program started, for the launch-to-preview clock.
    launched: Option<Instant>,
    /// The same moment in Unix milliseconds, so a runner can add the time
    /// before the program's own clock started.
    launched_unix_ms: Option<f64>,
    /// Whether the closing rest has begun.
    idle: bool,
    /// The most the shared decode service charged over the run, and its cap.
    charged: (u64, u64),
    /// The most every window's atlas tracked at once, and the cap.
    tracked: (u64, u64),
}

impl ReaderProbe {
    /// Starts recording on the windows' readers.
    pub fn new(
        windows: Vec<WindowHandle<ReaderView>>,
        config: ReaderProbeConfig,
        sink: Box<dyn Write>,
        cx: &mut App,
    ) -> Self {
        let totals = windows
            .iter()
            .map(|window| {
                let open = window.update(cx, |reader, _, _| {
                    reader.record_atlas();
                    Input {
                        generation: reader.intent,
                        at: reader.created(),
                        kind: InputKind::Open,
                    }
                });
                Totals {
                    sampler: open.map(Sampler::starting).unwrap_or_default(),
                    ..Totals::default()
                }
            })
            .collect();
        let count = windows.len();
        let collector = config.trace.then(|| {
            let _ = gpui_kit::profiler::set_trace_enabled(true);
            FrameTimingCollector::new()
        });
        Self {
            windows,
            config,
            sink,
            totals,
            atlas: vec![0; count],
            collector,
            started: Instant::now(),
            scripted: Duration::ZERO,
            second: 0,
            launched: None,
            launched_unix_ms: None,
            idle: false,
            charged: (0, 0),
            tracked: (0, 0),
        }
    }

    /// Also times the open from `launched`, when the program started.
    #[must_use]
    pub fn launched_at(mut self, launched: Instant) -> Self {
        self.launched = Some(launched);
        self.launched_unix_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .ok()
            .map(|now| millis(now) - millis(launched.elapsed()));
        self
    }

    /// Time since the probe started.
    #[must_use]
    pub fn elapsed(&self) -> Duration {
        self.started.elapsed()
    }

    /// Issues the commands that fell due since the last call.
    pub fn drive(&mut self, cx: &mut App) {
        self.drive_until(self.started.elapsed(), cx);
    }

    /// Issues the commands due up to `until`, the time since the probe
    /// started.
    fn drive_until(&mut self, until: Duration, cx: &mut App) {
        let from = std::mem::replace(&mut self.scripted, until);
        let config = self.config;
        for (window, totals) in self.windows.iter().zip(&mut self.totals) {
            let _ = window.update(cx, |reader, window, cx| {
                let scale = f64::from(window.scale_factor());
                let size = window.viewport_size();
                let fraction = |length: gpui_kit::Pixels| {
                    let device = f64::from(f32::from(length)) * scale;
                    (config.speed * PAN_PERIOD.as_secs_f64() / device.max(1.0)).clamp(0.001, 1.0)
                };
                let pan = PanSize {
                    across: fraction(size.width),
                    down: fraction(size.height),
                };
                for step in steps(config.scenario, from, until, pan) {
                    let issued = Instant::now();
                    let Some(command) = step.invocation(0.1) else {
                        totals.rests.push(issued);
                        continue;
                    };
                    totals.commands.push(issued);
                    match step {
                        Step::ActualSize | Step::Fit => {
                            reader.dispatch_stretch(command, cx);
                        }
                        Step::Spread => {
                            reader.dispatch_registered(command, window, cx);
                        }
                        Step::Turn => {
                            // A turn from the last spread moves nowhere, and
                            // queues no input: start the book again.
                            let before = reader.log.inputs.len();
                            reader.dispatch_registered(command, window, cx);
                            if reader.log.inputs.len() == before {
                                let first = invocation(CommandId::FirstPage, None);
                                reader.dispatch_registered(first, window, cx);
                            }
                        }
                        _ => {
                            reader.dispatch_view(command, window, cx);
                        }
                    }
                }
            });
        }
    }

    /// Writes one line per window for the second that just ended.
    ///
    /// # Errors
    ///
    /// Fails when the sink cannot be written.
    pub fn tick(&mut self, cx: &mut App) -> std::io::Result<()> {
        self.second += 1;
        // The decode service is shared: every window's line carries its peak.
        let charged = cx
            .try_global::<super::decode::DecodeService>()
            .map(|service| (service.take_charged_peak(), service.limits.bytes));
        if let Some((peak, cap)) = charged {
            self.charged = (self.charged.0.max(peak), cap);
        }
        // So is the atlas budget: its peak counts every window and page.
        let tracked = cx
            .try_global::<SharedAtlas>()
            .map(|atlas| (atlas.take_tracked_peak(), atlas.limits().tracked_bytes));
        if let Some((peak, cap)) = tracked {
            self.tracked = (self.tracked.0.max(peak), cap);
        }
        let events = self
            .collector
            .as_mut()
            .map(FrameTimingCollector::collect_unseen);
        for (index, window) in self.windows.iter().enumerate() {
            let Ok((report, log, viewport)) = window.update(cx, |reader, window, _| {
                let scale = window.scale_factor();
                let size = window.viewport_size();
                let device = |length: gpui_kit::Pixels| (f32::from(length) * scale).round();
                (
                    reader.take_atlas_report(),
                    reader.take_frame_log(),
                    (device(size.width), device(size.height)),
                )
            }) else {
                continue;
            };
            let totals = &mut self.totals[index];
            let latencies = totals.add(&report);
            let samples = totals.sampler.feed(&log, &report.frames);
            if self.idle {
                totals.idle_frames += report.frames.len();
            }
            let mut extra = vec![
                format!(
                    "\"charged_mib\":{:.3}",
                    mib(charged.map_or(0, |(peak, _)| peak))
                ),
                format!(
                    "\"tracked_mib\":{:.3}",
                    mib(tracked.map_or(0, |(peak, _)| peak))
                ),
                format!("\"viewport\":[{},{}]", viewport.0, viewport.1),
                format!("\"inputs\":{}", log.inputs.len()),
                format!(
                    "\"samples\":[{}]",
                    samples
                        .iter()
                        .map(sample_json)
                        .collect::<Vec<_>>()
                        .join(",")
                ),
            ];
            if let Some(events) = &events {
                let id = window.window_id();
                let (mut draws, mut presents) = (Vec::new(), Vec::new());
                for event in events {
                    match event {
                        FrameEvent::Draw(timing) if timing.window_id == id => {
                            draws.push(millis(timing.draw_end - timing.draw_start));
                        }
                        FrameEvent::Present(timing) if timing.window_id == id => {
                            presents.push(millis(timing.present_end - timing.present_start));
                        }
                        _ => {}
                    }
                }
                self.totals[index].draws.extend_from_slice(&draws);
                self.totals[index].presents.extend_from_slice(&presents);
                extra.push(format!("\"draw_ms\":{}", Summary::of(draws).json()));
                extra.push(format!("\"present_ms\":{}", Summary::of(presents).json()));
            }
            let line = second_json(
                self.second,
                index,
                &report,
                &latencies,
                self.atlas[index],
                &extra,
            );
            if let Some(frame) = report.frames.last() {
                self.atlas[index] = frame.atlas_bytes;
            }
            writeln!(self.sink, "{line}")?;
        }
        self.sink.flush()
    }

    /// Writes the run's summary, one line per window.
    ///
    /// # Errors
    ///
    /// Fails when the sink cannot be written.
    pub fn finish(&mut self) -> std::io::Result<()> {
        // The last generation's wait ends with the run.
        for (index, totals) in self.totals.iter_mut().enumerate() {
            if let Some(sample) = totals.sampler.flush() {
                writeln!(
                    self.sink,
                    "{{\"window\":{index},\"flushed\":true,\"samples\":[{}]}}",
                    sample_json(&sample)
                )?;
            }
        }
        if let Some(unix_ms) = self.launched_unix_ms {
            writeln!(self.sink, "{{\"launch_unix_ms\":{unix_ms:.3}}}")?;
        }
        writeln!(
            self.sink,
            concat!(
                "{{\"process\":true,\"peak_charged_mib\":{:.3},\"charged_cap_mib\":{:.3},",
                "\"peak_tracked_mib\":{:.3},\"tracked_cap_mib\":{:.3}}}"
            ),
            mib(self.charged.0),
            mib(self.charged.1),
            mib(self.tracked.0),
            mib(self.tracked.1)
        )?;
        for (index, totals) in self.totals.iter().enumerate() {
            writeln!(self.sink, "{}", totals.summary_json(index, self.launched))?;
        }
        self.sink.flush()
    }

    /// Writes the records of the second so far and marks the closing rest,
    /// after which nothing is issued until the run ends.
    ///
    /// # Errors
    ///
    /// Fails when the sink cannot be written.
    fn begin_idle(&mut self, cx: &mut App) -> std::io::Result<()> {
        self.tick(cx)?;
        writeln!(
            self.sink,
            "{{\"idle\":true,\"t\":{:.3}}}",
            self.elapsed().as_secs_f64()
        )?;
        self.sink.flush()
    }

    /// Writes what the last commands' pages painted while they settled, and
    /// counts every paint from now on as one at rest.
    ///
    /// # Errors
    ///
    /// Fails when the sink cannot be written.
    fn count_idle(&mut self, cx: &mut App) -> std::io::Result<()> {
        self.tick(cx)?;
        self.idle = true;
        Ok(())
    }

    /// Drives and ticks the probe until its duration passes, then quits the
    /// application.
    pub fn run(mut self, cx: &mut App) -> gpui_kit::Task<std::io::Result<()>> {
        let idle = self.config.idle();
        let seconds = (self.config.seconds - idle.as_secs_f64()).max(0.0);
        cx.spawn(async move |cx| {
            let mut next_tick = Duration::from_secs(1);
            let outcome = loop {
                cx.background_executor().timer(PAN_PERIOD).await;
                let ticked = cx.update(|cx| {
                    self.drive(cx);
                    if self.elapsed() >= next_tick {
                        next_tick += Duration::from_secs(1);
                        return self.tick(cx);
                    }
                    Ok(())
                });
                if ticked.is_err() || self.elapsed().as_secs_f64() >= seconds {
                    break ticked;
                }
            };
            // Two timers for the whole rest, so the probe itself barely wakes:
            // one while the last turn settles, one for the rest that counts.
            let outcome = if outcome.is_ok() && !idle.is_zero() {
                let begun = cx.update(|cx| self.begin_idle(cx));
                cx.background_executor().timer(IDLE_SETTLE.min(idle)).await;
                let counted = cx.update(|cx| self.count_idle(cx));
                cx.background_executor()
                    .timer(idle.saturating_sub(IDLE_SETTLE))
                    .await;
                begun.and(counted)
            } else {
                outcome
            };
            let finished = cx.update(|cx| {
                let _ = self.tick(cx);
                self.finish()
            });
            cx.update(|cx| cx.quit());
            outcome.and(finished)
        })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use gpui_kit::{AppContext as _, HeadlessAppContext, NoopTextSystem, px, size};
    use lt_core::atlas_budget::AtlasLimits;

    use super::super::{ReaderOptions, tests::TiledBook};
    use super::*;

    const fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    const PAN: PanSize = PanSize {
        across: 0.1,
        down: 0.25,
    };

    #[test]
    fn scenarios_parse_with_their_default_and_explicit_durations() {
        let open = ReaderProbeConfig::parse("open").unwrap();
        assert_eq!((open.scenario, open.seconds), (ReaderScenario::Open, 8.0));
        let pan = ReaderProbeConfig::parse("pan:70").unwrap();
        assert_eq!((pan.scenario, pan.seconds), (ReaderScenario::Pan, 70.0));
        let churn = ReaderProbeConfig::parse("churn").unwrap();
        assert_eq!(
            (churn.scenario, churn.seconds),
            (ReaderScenario::Churn, 600.0)
        );
        for bad in ["spin", "pan:0", "pan:soon", "pan:-3", "pan:inf"] {
            assert!(ReaderProbeConfig::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_turns_run_sets_facing_pages_then_turns_each_period_and_rests_at_the_end() {
        let turns = ReaderProbeConfig::parse("turns").unwrap();
        assert_eq!(
            (turns.scenario, turns.seconds),
            (ReaderScenario::Turns, 120.0)
        );
        assert_eq!(turns.idle(), IDLE);
        assert_eq!(
            ReaderProbeConfig::parse("churn").unwrap().idle(),
            Duration::ZERO
        );
        let short = ReaderProbeConfig::parse("turns:4").unwrap();
        assert_eq!(short.idle(), Duration::from_secs(4), "never past the run");
        assert!(turn_steps(ms(0), SETTLE - ms(1)).is_empty());
        assert_eq!(turn_steps(ms(0), SETTLE), [Step::Spread]);
        let start = SETTLE + TURN_LEAD;
        assert!(turn_steps(SETTLE, start - ms(1)).is_empty());
        assert_eq!(turn_steps(SETTLE, start), [Step::Turn]);
        assert!(turn_steps(start, start + ms(999)).is_empty());
        assert_eq!(turn_steps(start, start + ms(1000)), [Step::Turn]);
        // Ten seconds of script hold the spread and eleven turns, however
        // the time is cut.
        let whole = steps(ReaderScenario::Turns, ms(0), start + ms(10_000), PAN);
        assert_eq!(whole.iter().filter(|step| **step == Step::Turn).count(), 11);
        let mut parts = Vec::new();
        for from in (0..16_000).step_by(300) {
            parts.extend(steps(
                ReaderScenario::Turns,
                ms(from),
                ms((from + 300).min(16_000)),
                PAN,
            ));
        }
        assert_eq!(parts, whole);
    }

    #[test]
    fn an_open_run_issues_nothing_and_a_pan_run_waits_for_the_reader_to_settle() {
        assert!(steps(ReaderScenario::Open, ms(0), ms(500_000), PAN).is_empty());
        assert!(steps(ReaderScenario::Pan, ms(0), SETTLE - ms(1), PAN).is_empty());
        assert_eq!(
            steps(ReaderScenario::Pan, ms(0), SETTLE, PAN),
            [Step::ActualSize]
        );
        // Every window of time yields the same commands as one long one.
        let whole = steps(ReaderScenario::Churn, ms(0), ms(120_000), PAN);
        let mut parts = Vec::new();
        for start in (0..120_000).step_by(700) {
            parts.extend(steps(
                ReaderScenario::Churn,
                ms(start),
                ms((start + 700).min(120_000)),
                PAN,
            ));
        }
        assert_eq!(parts, whole);
    }

    #[test]
    fn the_serpentine_pans_across_then_down_then_rests_then_returns() {
        let leg = steps(ReaderScenario::Pan, SETTLE, SETTLE + LEG + ms(8_000), PAN);
        // The window opens after tick 0, so the first leg shows one pan fewer.
        let across = (LEG.as_millis() / PAN_PERIOD.as_millis()) as usize - 1;
        assert!(
            leg[..across]
                .iter()
                .all(|s| *s == Step::Pan(Direction::Left, 0.1))
        );
        // A quarter of the viewport per step: four steps down.
        assert!(
            leg[across..across + 4]
                .iter()
                .all(|s| *s == Step::Pan(Direction::Down, 0.25))
        );
        assert_eq!(leg[across + 4], Step::Rest, "timed from the last step down");
        assert_eq!(
            leg[across + 5],
            Step::Pan(Direction::Right, 0.1),
            "the leg back"
        );
        // After ten rows of two legs the page returns to its origin.
        let cycle = LEG.as_millis() + 4 * PAN_PERIOD.as_millis() + REST.as_millis();
        let end = SETTLE + ms(u64::try_from(cycle * 20).unwrap());
        let all = steps(ReaderScenario::Pan, SETTLE, end, PAN);
        assert!(all.windows(2).any(|w| w == [Step::Fit, Step::ActualSize]));
        let rests = all.iter().filter(|step| **step == Step::Rest).count();
        assert_eq!(
            rests, 19,
            "twenty legs, and the one that re-fits has no rest"
        );
    }

    #[test]
    fn churn_zooms_out_then_back_in_each_cycle() {
        // Eight steps out at the start of a cycle and eight back at its middle,
        // so the view returns to where it began; none falls on time zero.
        let zooms: Vec<_> = steps(ReaderScenario::Churn, SETTLE, SETTLE + ZOOM_CYCLE, PAN)
            .into_iter()
            .filter(|step| matches!(step, Step::Zoom(_)))
            .collect();
        let steps = ZOOM_STEPS as usize;
        assert_eq!(zooms.len(), 2 * steps);
        assert!(zooms[..steps].iter().all(|s| *s == Step::Zoom(false)));
        assert!(zooms[steps..].iter().all(|s| *s == Step::Zoom(true)));
    }

    #[test]
    fn every_scripted_step_but_a_rest_is_a_registered_command() {
        assert!(Step::Rest.invocation(0.1).is_none());
        for step in [
            Step::ActualSize,
            Step::Fit,
            Step::Spread,
            Step::Turn,
            Step::Pan(Direction::Down, 0.5),
            Step::Zoom(true),
            Step::Zoom(false),
        ] {
            assert!(step.invocation(0.1).is_some(), "{step:?}");
        }
    }

    fn frame(at: Instant, missing: usize) -> FrameReport {
        FrameReport {
            at,
            paint: ms(1),
            level: 0,
            draws: 1,
            uploads: 1,
            upload_bytes: 1 << 20,
            deferred: 2,
            allowance: 8 << 20,
            evicted: 0,
            missing_detail: missing,
            uncovered_detail: 0,
            atlas_bytes: 5 << 20,
            raster_pixels: 3_000_000,
            tag: None,
            source_edge: 1024,
            source_per_device: 1.0,
        }
    }

    #[test]
    fn paints_answer_the_commands_and_rests_that_precede_them() {
        let start = Instant::now();
        // A rest begins while detail is missing, and another once refined.
        let mut totals = Totals {
            commands: vec![start + ms(10), start + ms(60)],
            rests: vec![start + ms(20)],
            ..Totals::default()
        };
        let report = AtlasReport {
            frames: vec![
                frame(start + ms(30), 2),
                frame(start + ms(70), 0),
                frame(start + ms(90), 0),
            ],
            latencies: vec![ms(40)],
            milestones: vec![Milestone::Preview(ms(5)), Milestone::Complete(ms(9))],
        };
        let latencies = totals.add(&report);
        assert_eq!(latencies.input_to_paint, [20.0, 10.0]);
        // Not refined at 30 ms; refined by the frame at 70 ms: 50 ms after the rest.
        assert_eq!(latencies.refine_after_rest, [50.0]);
        totals.rests.push(start + ms(95));
        let later = totals.add(&AtlasReport {
            frames: vec![frame(start + ms(100), 0)],
            ..AtlasReport::default()
        });
        assert_eq!(
            later.refine_after_rest,
            [5.0],
            "the first refined paint after the rest answers it"
        );
        assert_eq!(totals.frames, 4);
        assert_eq!(totals.exposures, [40.0]);
        assert_eq!((totals.max_upload, totals.deferred), (1 << 20, 8));
        let line = totals.summary_json(3, None);
        for field in [
            "\"summary\":true",
            "\"window\":3",
            "\"first_preview_ms\":[5.0]",
            "\"refine_after_rest_ms\"",
        ] {
            assert!(line.contains(field), "{field} in {line}");
        }
    }

    #[test]
    fn a_view_refined_before_its_last_step_is_not_refined_at_rest_until_a_paint_says_so() {
        let start = Instant::now();
        let mut totals = Totals::default();
        // Refined at 5 ms; the last step and the rest both come at 10 ms and
        // the paint answering the step at 15 ms is missing three tiles.
        let before = totals.add(&AtlasReport {
            frames: vec![frame(start + ms(5), 0)],
            ..AtlasReport::default()
        });
        assert!(before.refine_after_rest.is_empty());
        totals.commands.push(start + ms(10));
        totals.rests.push(start + ms(10));
        let answered = totals.add(&AtlasReport {
            frames: vec![frame(start + ms(15), 3), frame(start + ms(40), 0)],
            ..AtlasReport::default()
        });
        assert_eq!(answered.input_to_paint, [5.0]);
        assert_eq!(answered.refine_after_rest, [30.0]);
    }

    #[test]
    fn a_rest_with_detail_still_missing_waits_for_a_later_paint() {
        let start = Instant::now();
        let mut totals = Totals {
            rests: vec![start],
            ..Totals::default()
        };
        let first = totals.add(&AtlasReport {
            frames: vec![frame(start + ms(5), 1)],
            ..AtlasReport::default()
        });
        assert!(first.refine_after_rest.is_empty());
        let second = totals.add(&AtlasReport {
            frames: vec![frame(start + ms(40), 0)],
            ..AtlasReport::default()
        });
        assert_eq!(second.refine_after_rest, [40.0]);
    }

    #[derive(Clone, Default)]
    struct Sink(Arc<Mutex<Vec<u8>>>);

    impl Write for Sink {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_probe_drives_a_reader_and_writes_a_record_per_second_and_a_summary() {
        let mut app = HeadlessAppContext::new(Arc::new(NoopTextSystem::new()));
        app.update(|cx| cx.set_reduce_motion(true));
        let window = app
            .open_window(size(px(600.0), px(400.0)), |window, cx| {
                cx.new(|cx| {
                    ReaderView::with_scheduled_loader(
                        "Probe".into(),
                        ReaderOptions {
                            show_loading: false,
                            atlas: AtlasLimits::DEFAULT,
                            ..ReaderOptions::default()
                        },
                        lt_sched::still::Limits::default(),
                        || Ok((2.try_into().unwrap(), TiledBook)),
                        window,
                        cx,
                    )
                })
            })
            .unwrap();
        let sink = Sink::default();
        let mut probe = app.update(|cx| {
            ReaderProbe::new(
                vec![window],
                ReaderProbeConfig {
                    scenario: ReaderScenario::Churn,
                    seconds: 30.0,
                    ..ReaderProbeConfig::default()
                },
                Box::new(sink.clone()),
                cx,
            )
        });
        for second in 1..=12_u64 {
            for tenth in 1..=10 {
                app.run_until_parked();
                app.update(|cx| probe.drive_until(ms(second * 1000 + tenth * 100), cx));
                app.update_window(window.into(), |_, window, cx| window.draw(cx).clear(cx))
                    .unwrap();
            }
            app.update(|cx| probe.tick(cx)).unwrap();
        }
        probe.finish().unwrap();
        let text = String::from_utf8(sink.0.lock().unwrap().clone()).unwrap();
        let lines: Vec<_> = text.lines().collect();
        assert_eq!(
            lines.len(),
            14,
            "twelve seconds, the process line and one summary"
        );
        assert!(lines[..12].iter().all(|line| line.contains("\"window\":0")));
        assert!(lines[0].contains("\"milestones\""));
        assert!(lines[12].starts_with("{\"process\":true"));
        assert!(lines[13].contains("\"summary\":true"));
        assert!(probe.elapsed() < Duration::from_secs(60));
    }

    #[test]
    fn a_turns_probe_samples_the_open_and_each_turn_and_marks_the_rest() {
        let mut app = HeadlessAppContext::new(Arc::new(NoopTextSystem::new()));
        app.update(|cx| cx.set_reduce_motion(true));
        let window = app
            .open_window(size(px(800.0), px(400.0)), |window, cx| {
                cx.new(|cx| {
                    ReaderView::with_scheduled_loader(
                        "Turns".into(),
                        ReaderOptions {
                            show_loading: false,
                            ..ReaderOptions::default()
                        },
                        lt_sched::still::Limits::default(),
                        || Ok((4.try_into().unwrap(), TiledBook)),
                        window,
                        cx,
                    )
                })
            })
            .unwrap();
        let sink = Sink::default();
        let launched = Instant::now();
        let mut probe = app.update(|cx| {
            ReaderProbe::new(
                vec![window],
                ReaderProbeConfig::parse("turns:30").unwrap(),
                Box::new(sink.clone()),
                cx,
            )
            .launched_at(launched)
        });
        let settle = |app: &mut HeadlessAppContext| {
            for _ in 0..20 {
                app.run_until_parked();
                app.update_window(window.into(), |_, window, cx| window.draw(cx).clear(cx))
                    .unwrap();
                std::thread::sleep(ms(2));
            }
        };
        for second in 1..=10_u64 {
            for tenth in 1..=10 {
                app.update(|cx| probe.drive_until(ms(second * 1000 + tenth * 100), cx));
                settle(&mut app);
            }
            app.update(|cx| probe.tick(cx)).unwrap();
        }
        app.update(|cx| probe.begin_idle(cx)).unwrap();
        settle(&mut app);
        app.update(|cx| probe.count_idle(cx)).unwrap();
        // Nothing asks for a frame at rest.
        app.run_until_parked();
        app.update(|cx| probe.tick(cx)).unwrap();
        probe.finish().unwrap();
        let text = String::from_utf8(sink.0.lock().unwrap().clone()).unwrap();
        let lines: Vec<_> = text.lines().collect();
        assert!(lines.iter().any(|line| line.starts_with("{\"idle\":true")));
        assert!(
            lines
                .iter()
                .any(|line| line.starts_with("{\"launch_unix_ms\":"))
        );
        // The decode service charged something, inside its cap.
        let process = lines
            .iter()
            .find(|line| line.starts_with("{\"process\":true"))
            .unwrap();
        assert!(!process.contains("\"peak_charged_mib\":0.000"), "{process}");
        assert!(process.contains("\"charged_cap_mib\":416.000"), "{process}");
        // And the atlas tracked the page, process-wide, inside its own cap.
        assert!(!process.contains("\"peak_tracked_mib\":0.000"), "{process}");
        assert!(process.contains("\"tracked_cap_mib\":256.000"), "{process}");
        let summary = lines.last().unwrap();
        for field in [
            "\"open\":{\"pages\":1,",
            "\"launch_readable_ms\":",
            "\"stale_attached\":0,",
            "\"idle_frames\":0",
        ] {
            assert!(summary.contains(field), "{field} in {summary}");
        }
        // Four pages in facing pages: two spreads, then back to the first.
        assert!(text.contains("\"kind\":\"turn\",\"pages\":2"), "{text}");
        assert!(text.contains("\"kind\":\"jump\""), "back to the first page");
    }
}
