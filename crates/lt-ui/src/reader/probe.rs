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

use gpui_kit::{App, WindowHandle};
use lt_command::{Argument, CommandId, Invocation};
use lt_core::pan_zoom::Direction;

use super::ReaderView;
use crate::page::{AtlasReport, FrameReport, Milestone};
use crate::probe::Summary;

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
}

impl Default for ReaderProbeConfig {
    fn default() -> Self {
        Self {
            scenario: ReaderScenario::Open,
            seconds: 8.0,
            speed: 1500.0,
        }
    }
}

impl ReaderProbeConfig {
    /// Parses `scenario[:seconds]`, such as `pan:600`.
    ///
    /// # Errors
    ///
    /// Returns a message naming the bad scenario or duration.
    pub fn parse(text: &str) -> Result<Self, String> {
        let (name, seconds) = text.split_once(':').unwrap_or((text, ""));
        let scenario = match name {
            "open" => ReaderScenario::Open,
            "pan" => ReaderScenario::Pan,
            "churn" => ReaderScenario::Churn,
            other => return Err(format!("unknown reader scenario {other}")),
        };
        let mut config = Self {
            scenario,
            seconds: if scenario == ReaderScenario::Open {
                8.0
            } else {
                600.0
            },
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

/// Pan sizes as fractions of the viewport's width and height.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct PanSize {
    pub across: f64,
    pub down: f64,
}

/// The commands due in `(from, until]` of the probe's time, in order.
pub(crate) fn steps(
    scenario: ReaderScenario,
    from: Duration,
    until: Duration,
    pan: PanSize,
) -> Vec<Step> {
    let mut due = Vec::new();
    if scenario == ReaderScenario::Open {
        return due;
    }
    if from < SETTLE && SETTLE <= until {
        due.push(Step::ActualSize);
    }
    // Script time starts once the reader has settled.
    let (before, t) = (from.saturating_sub(SETTLE), until.saturating_sub(SETTLE));
    // The serpentine: a leg of pans, a smooth pan down one viewport, a rest,
    // and a leg back. After the last row the page returns to its origin.
    let pans = |t: Duration| t.as_millis() / PAN_PERIOD.as_millis();
    let across = u128::from(LEG.as_secs()) * 1000 / PAN_PERIOD.as_millis();
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // 1..=1000 steps.
    let down = ((1.0 / pan.down.clamp(0.001, 1.0)).ceil() as u128).max(1);
    let rest = REST.as_millis() / PAN_PERIOD.as_millis();
    let cycle = across + down + rest;
    for tick in pans(before) + 1..=pans(t) {
        let (leg, within) = (tick / cycle, tick % cycle);
        let last_row = leg % (2 * ROWS) == 2 * ROWS - 1;
        if within < across {
            let direction = if leg % 2 == 0 {
                Direction::Left
            } else {
                Direction::Right
            };
            due.push(Step::Pan(direction, pan.across));
        } else if within < across + down {
            if last_row {
                if within == across {
                    due.push(Step::Fit);
                    due.push(Step::ActualSize);
                }
            } else {
                due.push(Step::Pan(Direction::Down, pan.down));
            }
        } else if within == across + down {
            due.push(Step::Rest);
        }
    }
    if scenario == ReaderScenario::Churn {
        // Each cycle zooms out at its start and back in at its middle.
        let cycle = ZOOM_CYCLE.as_millis();
        for index in before.as_millis() / cycle..=t.as_millis() / cycle {
            for (offset, zoom_in) in [(0, false), (cycle / 2, true)] {
                for step in 0..u128::from(ZOOM_STEPS) {
                    let at = index * cycle + offset + step * ZOOM_SPACING.as_millis();
                    if before.as_millis() < at && at <= t.as_millis() {
                        due.push(Step::Zoom(zoom_in));
                    }
                }
            }
        }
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

/// Everything one window measured over the run.
#[derive(Default)]
struct Totals {
    exposures: Vec<f64>,
    paints: Vec<f64>,
    input_to_paint: Vec<f64>,
    refine_after_rest: Vec<f64>,
    previews: Vec<f64>,
    completes: Vec<f64>,
    frames: usize,
    max_upload: u64,
    deferred: u64,
    uncovered: usize,
    peak_atlas: u64,
    /// Commands issued and not yet followed by a paint.
    commands: Vec<Instant>,
    /// Rests begun and not yet refined.
    rests: Vec<Instant>,
    /// Whether the last paint had every visible tile at detail.
    refined: bool,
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
            self.deferred += u64::from(frame.deferred);
            self.uncovered += usize::from(frame.uncovered_detail > 0);
            self.peak_atlas = self.peak_atlas.max(frame.atlas_bytes);
            let answered = self.commands.partition_point(|&at| at <= frame.at);
            for at in self.commands.drain(..answered) {
                latencies.input_to_paint.push(millis(frame.at - at));
            }
            let refined = frame.missing_detail == 0;
            let begun = self.rests.partition_point(|&at| at <= frame.at);
            let waiting: Vec<_> = self.rests.drain(..begun).collect();
            for at in waiting {
                // A view already refined when it rests waited for nothing.
                if self.refined {
                    latencies.refine_after_rest.push(0.0);
                } else if refined {
                    latencies.refine_after_rest.push(millis(frame.at - at));
                } else {
                    self.rests.insert(0, at);
                }
            }
            self.refined = refined;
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

    fn summary_json(&self, window: usize) -> String {
        format!(
            concat!(
                "{{\"summary\":true,\"window\":{},\"frames\":{},\"paint_ms\":{},",
                "\"input_to_paint_ms\":{},\"refine_after_rest_ms\":{},\"exposure_ms\":{},",
                "\"first_preview_ms\":{:?},\"first_complete_ms\":{:?},",
                "\"max_upload_mib_per_frame\":{:.3},\"deferred\":{},\"uncovered_frames\":{},",
                "\"peak_atlas_mib\":{:.3}}}"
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
            self.deferred,
            self.uncovered,
            mib(self.peak_atlas),
        )
    }
}

fn second_json(
    second: u64,
    window: usize,
    report: &AtlasReport,
    latencies: &Latencies,
    previous_atlas: u64,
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
            "\"deferred\":{},\"evicted\":{},\"missing_frames\":{},\"uncovered_frames\":{},",
            "\"level\":{},\"atlas_mib\":{:.3},\"exposure_ms\":{},\"exposure_raw_ms\":[{}],",
            "\"milestones\":[{}]}}"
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
    )
}

/// Drives reader windows through a scenario and records them.
pub struct ReaderProbe {
    windows: Vec<WindowHandle<ReaderView>>,
    config: ReaderProbeConfig,
    sink: Box<dyn Write>,
    totals: Vec<Totals>,
    atlas: Vec<u64>,
    started: Instant,
    scripted: Duration,
    second: u64,
}

impl ReaderProbe {
    /// Starts recording on the windows' readers.
    pub fn new(
        windows: Vec<WindowHandle<ReaderView>>,
        config: ReaderProbeConfig,
        sink: Box<dyn Write>,
        cx: &mut App,
    ) -> Self {
        for window in &windows {
            let _ = window.update(cx, |reader, _, _| reader.record_atlas());
        }
        let count = windows.len();
        Self {
            windows,
            config,
            sink,
            totals: (0..count).map(|_| Totals::default()).collect(),
            atlas: vec![0; count],
            started: Instant::now(),
            scripted: Duration::ZERO,
            second: 0,
        }
    }

    /// Time since the probe started.
    #[must_use]
    pub fn elapsed(&self) -> Duration {
        self.started.elapsed()
    }

    /// Issues the commands that fell due since the last call.
    pub fn drive(&mut self, cx: &mut App) {
        let now = self.started.elapsed();
        let (from, until) = (self.scripted, now);
        self.scripted = now;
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
        for (index, window) in self.windows.iter().enumerate() {
            let Ok(report) = window.update(cx, |reader, _, _| reader.take_atlas_report()) else {
                continue;
            };
            let latencies = self.totals[index].add(&report);
            let line = second_json(self.second, index, &report, &latencies, self.atlas[index]);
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
        for (index, totals) in self.totals.iter().enumerate() {
            writeln!(self.sink, "{}", totals.summary_json(index))?;
        }
        self.sink.flush()
    }

    /// Drives and ticks the probe until its duration passes, then quits the
    /// application.
    pub fn run(mut self, cx: &mut App) -> gpui_kit::Task<std::io::Result<()>> {
        let seconds = self.config.seconds;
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
            let finished = cx.update(|cx| {
                let _ = self.tick(cx);
                self.finish()
            });
            cx.update(|cx| cx.quit());
            outcome.and(finished)
        })
    }
}
