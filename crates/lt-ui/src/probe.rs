//! The renderer probe: drives pages along scripted camera paths in real
//! windows and streams one JSON object per window per second.
//!
//! Phase 0 spike B measured GPUI's atlas with it (PLAN §13); rerun it on
//! every Kit upgrade. Scenarios cover sustained two-window tile churn, cold
//! opens of a huge page and of 16 MP pages, a constant-speed pan that keeps
//! exposing tiles, and drag-rotation through the CPU compositor (rung 2).

use std::cell::RefCell;
use std::collections::HashMap;
use std::io::Write;
use std::num::NonZeroUsize;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::profiler::{FrameEvent, FrameTimingCollector};
use gpui_kit::{
    App, AppContext, Bounds, ContentMask, Context, Corners, Entity, IntoElement,
    ParentElement as _, Render, RenderImage, Rgba, Styled as _, TitlebarOptions, Window,
    WindowBounds, WindowHandle, WindowOptions, canvas, div, point, px, size,
};
use lt_core::frame::View;
use lt_core::geom::{Affine, Point, Rect};
use lt_core::pyramid::{Pyramid, TileGrid, TileKey};
use lt_raster::compose::{Composition, Filter, SpriteLevel, compose};
use lt_raster::image::Bgra8Image;
use lt_raster::source::{Pattern, SpriteSource, TestCard};

use crate::pacing::{WindowRole, inactive_frame_interval};
use crate::page::{
    AtlasState, Camera, FrameReport, PageElement, PageModel, PageSettings, logical_bounds,
    mask_bounds, render_image,
};

const BACKGROUND: Rgba = Rgba {
    r: 0.12,
    g: 0.12,
    b: 0.13,
    a: 1.0,
};
/// The seams scenario's background: no checkerboard blend comes near it, so
/// any capture pixel of this colour inside the page is a crack.
pub const SEAM_BACKGROUND: Rgba = Rgba {
    r: 1.0,
    g: 0.0,
    b: 1.0,
    a: 1.0,
};

/// What the probe exercises.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Scenario {
    /// Continuous zoom and pan over a 24k × 16k page in every window.
    Churn,
    /// Repeated cold opens of a 24k × 16k page at fit-to-window.
    OpenHuge,
    /// Repeated cold opens of 16 MP pages at fit-to-window, one page per turn.
    OpenPages,
    /// A constant-speed pan at 100% that keeps exposing tiles.
    Pan,
    /// Drag-rotation composited on the CPU at a reduced preview scale,
    /// refined at full resolution when the drag rests.
    Rotate {
        /// Preview resolution as a fraction of the viewport.
        preview: f64,
    },
    /// The live seam check: window 0 tiles a checkerboard page (see
    /// [`ProbeConfig::seam_pattern`]), window 1 draws the same level texels as
    /// one unsplit image with the same snapped view and clip, for comparing
    /// captures at a real output scale.
    Seams {
        /// Device pixels per page pixel.
        zoom: f64,
    },
}

/// Probe parameters.
#[derive(Clone, Debug, PartialEq)]
pub struct ProbeConfig {
    /// What to run.
    pub scenario: Scenario,
    /// Wall-clock duration.
    pub seconds: f64,
    /// Windows to open.
    pub windows: usize,
    /// Logical window size.
    pub window_size: (f32, f32),
    /// CPU time each sprite costs, standing in for a measured decode.
    pub sprite_work: Duration,
    /// Page budgets and presentation knobs.
    pub settings: PageSettings,
    /// Compositor threads for the rotate scenario.
    pub compose_threads: NonZeroUsize,
    /// What the seams scenario draws. The 1 px checkerboard is flat at level
    /// 1, so level-1 seams need the 2 px one.
    pub seam_pattern: Pattern,
}

impl Default for ProbeConfig {
    fn default() -> Self {
        Self {
            scenario: Scenario::Churn,
            seconds: 600.0,
            windows: 2,
            window_size: (2560.0, 1440.0),
            sprite_work: Duration::ZERO,
            settings: PageSettings::default(),
            compose_threads: NonZeroUsize::new(4).expect("non-zero"),
            seam_pattern: Pattern::Checker1px,
        }
    }
}

impl ProbeConfig {
    /// Parses `--key value` arguments over the defaults.
    ///
    /// # Errors
    ///
    /// Returns a message naming the first unknown flag or bad value.
    pub fn parse(args: impl IntoIterator<Item = String>) -> Result<Self, String> {
        let mut config = Self::default();
        let mut pattern_given = false;
        let mut args = args.into_iter();
        while let Some(flag) = args.next() {
            if flag == "--no-snap" {
                config.settings.snap_to_tiles = false;
                continue;
            }
            let value = args.next().ok_or_else(|| format!("{flag} needs a value"))?;
            let number = |value: &str| {
                value
                    .parse::<f64>()
                    .map_err(|_| format!("{flag}: {value} is not a number"))
            };
            let mib = |value: &str| -> Result<u64, String> {
                value
                    .parse::<u64>()
                    .map(|v| v << 20)
                    .map_err(|_| format!("{flag}: {value} is not a whole number"))
            };
            match flag.as_str() {
                "--scenario" => {
                    config.scenario = match value.as_str() {
                        "churn" => Scenario::Churn,
                        "open-huge" => Scenario::OpenHuge,
                        "open-pages" => Scenario::OpenPages,
                        "pan" => Scenario::Pan,
                        "rotate" => Scenario::Rotate { preview: 0.5 },
                        "seams" => Scenario::Seams { zoom: 1.37 },
                        other => return Err(format!("unknown scenario {other}")),
                    }
                }
                "--preview" => match &mut config.scenario {
                    Scenario::Rotate { preview } => *preview = number(&value)?,
                    _ => return Err("--preview applies to --scenario rotate".into()),
                },
                "--zoom" => match &mut config.scenario {
                    Scenario::Seams { zoom } => *zoom = number(&value)?,
                    _ => return Err("--zoom applies to --scenario seams".into()),
                },
                "--seconds" => config.seconds = number(&value)?,
                "--windows" => {
                    config.windows = value
                        .parse()
                        .map_err(|_| format!("{flag}: {value} is not a count"))?;
                }
                "--width" => config.window_size.0 = narrow(number(&value)?),
                "--height" => config.window_size.1 = narrow(number(&value)?),
                "--sprite-work-us" => {
                    config.sprite_work = Duration::from_secs_f64(number(&value)? / 1e6)
                }
                "--upload-mib" => config.settings.upload_bytes_per_frame = mib(&value)?,
                "--atlas-mib" => config.settings.atlas_bytes = mib(&value)?,
                "--cache-mib" => config.settings.cpu_bytes = mib(&value)?,
                "--pattern" => {
                    pattern_given = true;
                    config.seam_pattern = match value.as_str() {
                        "checker1px" => Pattern::Checker1px,
                        "checker2px" => Pattern::Checker2px,
                        other => return Err(format!("unknown seam pattern {other}")),
                    }
                }
                "--threads" => {
                    config.compose_threads = value
                        .parse()
                        .map_err(|_| format!("{flag}: {value} is not a positive count"))?;
                }
                other => return Err(format!("unknown flag {other}")),
            }
        }
        if config.windows == 0 || config.seconds <= 0.0 {
            return Err("need at least one window and a positive duration".into());
        }
        let seams = matches!(config.scenario, Scenario::Seams { .. });
        if seams && config.windows != 2 {
            return Err("the seams scenario compares exactly two windows".into());
        }
        if !seams && pattern_given {
            return Err("--pattern applies to --scenario seams".into());
        }
        Ok(config)
    }
}

#[allow(clippy::cast_possible_truncation)] // Window sizes are small logical lengths.
fn narrow(value: f64) -> f32 {
    value as f32
}

/// Nearest-rank percentiles of a sample, reported in its own unit.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Summary {
    /// Sample count.
    pub count: usize,
    /// Median.
    pub p50: f64,
    /// 95th percentile.
    pub p95: f64,
    /// 99th percentile.
    pub p99: f64,
    /// Largest value.
    pub max: f64,
}

impl Summary {
    /// Summarises a sample; an empty sample reports zeros.
    #[must_use]
    pub fn of(mut values: Vec<f64>) -> Self {
        if values.is_empty() {
            return Self::default();
        }
        values.sort_by(f64::total_cmp);
        let rank = |p: f64| {
            #[allow(
                clippy::cast_precision_loss,
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss
            )]
            let index = ((p * values.len() as f64).ceil() as usize).clamp(1, values.len()) - 1;
            values[index]
        };
        Self {
            count: values.len(),
            p50: rank(0.50),
            p95: rank(0.95),
            p99: rank(0.99),
            max: *values.last().expect("non-empty"),
        }
    }

    pub(crate) fn json(&self) -> String {
        format!(
            "{{\"n\":{},\"p50\":{:.3},\"p95\":{:.3},\"p99\":{:.3},\"max\":{:.3}}}",
            self.count, self.p50, self.p95, self.p99, self.max
        )
    }
}

fn millis(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1e3
}

/// The 24k × 16k page of the huge-page scenarios.
#[must_use]
pub fn huge_page() -> Pyramid {
    Pyramid::new(24_000, 16_000, TileGrid::DEFAULT)
}

/// A 16 MP page (4896 × 3264, a common 3:2 camera size).
#[must_use]
pub fn sixteen_mp_page() -> Pyramid {
    Pyramid::new(4896, 3264, TileGrid::DEFAULT)
}

/// The camera that fits a whole page into a device viewport.
#[must_use]
pub fn fit(pyramid: &Pyramid, viewport: Rect) -> Camera {
    let scale = (viewport.width() / f64::from(pyramid.width()))
        .min(viewport.height() / f64::from(pyramid.height()));
    Camera {
        center: pyramid.bounds().center(),
        device_per_source: scale,
    }
}

/// The churn path at `t` seconds for window `index`: zoom sweeps
/// log-uniformly between fit and 150% while the centre traces a Lissajous
/// figure, so new tiles are exposed every frame at every level.
#[must_use]
pub fn churn_camera(pyramid: &Pyramid, viewport: Rect, t: f64, index: usize) -> Camera {
    use std::f64::consts::TAU;
    let phase = f64::from(u32::try_from(index).expect("window index fits u32")) * 1.7;
    let low = fit(pyramid, viewport).device_per_source.ln();
    let high = 1.5f64.ln();
    let sweep = 0.5 - 0.5 * (TAU * t / 23.0 + phase).cos();
    let (w, h) = (f64::from(pyramid.width()), f64::from(pyramid.height()));
    Camera {
        center: Point::new(
            w * (0.5 + 0.45 * (TAU * t / 37.0 + phase).sin()),
            h * (0.5 + 0.45 * (TAU * t / 29.0 + 2.0 * phase).sin()),
        ),
        device_per_source: (low + (high - low) * sweep).exp(),
    }
}

/// The pan path at `t` seconds: 100% zoom at `speed` device pixels per
/// second along a serpentine that sweeps every row of the page, one viewport
/// high, so a lap exposes far more tiles than an atlas holds. At the bottom
/// it jumps back to the top row.
#[must_use]
pub fn pan_camera(pyramid: &Pyramid, viewport: Rect, t: f64, speed: f64) -> Camera {
    let (w, h) = (f64::from(pyramid.width()), f64::from(pyramid.height()));
    let (half_w, half_h) = (viewport.width() / 2.0, viewport.height() / 2.0);
    let across = (w - viewport.width()).max(0.0);
    let down = viewport.height();
    let rows = ((h - viewport.height()).max(0.0) / down).floor() + 1.0;
    let travelled = t * speed;
    let leg = across + down;
    let row = (travelled / leg).floor().rem_euclid(rows);
    let along = travelled.rem_euclid(leg);
    let forwards = row.rem_euclid(2.0) == 0.0;
    let (x, y) = if along < across {
        (if forwards { along } else { across - along }, row * down)
    } else {
        (
            if forwards { across } else { 0.0 },
            row * down + (along - across).min(down),
        )
    };
    Camera {
        center: Point::new(half_w + x, (half_h + y).min(h - half_h)),
        device_per_source: 1.0,
    }
}

/// The rotate path at `t` seconds: a 4 s drag at 90°/s, then a 1 s rest.
#[must_use]
pub fn drag_angle(t: f64) -> (f64, bool) {
    let cycle = t.rem_euclid(5.0);
    let turns = (t / 5.0).floor();
    let dragging = cycle < 4.0;
    let degrees = 360.0 * turns + 90.0 * cycle.min(4.0);
    (degrees.to_radians(), dragging)
}

/// The seams scenario's page: a 1 px checkerboard that is not a whole
/// number of tiles, so partial tiles and their overhang are on screen.
#[must_use]
pub fn seam_page() -> Pyramid {
    let interior = TileGrid::DEFAULT.interior();
    Pyramid::new(interior * 4 + 223, interior * 3 + 97, TileGrid::DEFAULT)
}

/// The seams scenario's camera: centred off the pixel grid.
#[must_use]
pub fn seam_camera(zoom: f64) -> Camera {
    let page = seam_page();
    Camera {
        center: Point::new(
            f64::from(page.width()) / 2.0 + 0.3,
            f64::from(page.height()) / 2.0 + 0.7,
        ),
        device_per_source: zoom,
    }
}

/// What both seams windows draw: the snapped view, its level, the device
/// clip of the page and the device rectangle of the padded reference image.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SeamScene {
    /// The snapped source-to-device view.
    pub view: View,
    /// The level drawn.
    pub level: u8,
    /// The page's device clip within the viewport.
    pub clip: Rect,
    /// Where the padded reference image goes.
    pub dest: Rect,
    /// What the page shows.
    pub pattern: Pattern,
}

impl SeamScene {
    fn json(&self) -> String {
        let m = self.view.source_to_device;
        let page = seam_page();
        let dims = page.level(self.level);
        format!(
            "{{\"a\":{},\"d\":{},\"e\":{},\"f\":{},\"level\":{},\"pattern\":\"{}\",\"span\":{},\"cols\":{},\"rows\":{},\"clip\":[{},{},{},{}]}}",
            m.a,
            m.d,
            m.e,
            m.f,
            self.level,
            pattern_name(self.pattern),
            f64::from(page.grid().interior()) * page.level_scale(self.level),
            dims.cols,
            dims.rows,
            self.clip.min.x,
            self.clip.min.y,
            self.clip.max.x,
            self.clip.max.y
        )
    }
}

fn pattern_name(pattern: Pattern) -> &'static str {
    match pattern {
        Pattern::Checker1px => "checker1px",
        Pattern::Checker2px => "checker2px",
        Pattern::Columns1px => "columns1px",
        Pattern::Scene => "scene",
    }
}

/// The seam scene for a device viewport, chosen the way the page element
/// chooses its first frame.
#[must_use]
pub fn seam_scene(viewport: Rect, zoom: f64, hysteresis: f64, pattern: Pattern) -> SeamScene {
    let page = seam_page();
    let unsnapped = seam_camera(zoom).view(viewport);
    let level = page.select_level(unsnapped.source_per_device(), None, hysteresis);
    let view = unsnapped
        .snapped_to_tiles(&page, level)
        .expect("the seam camera never rotates");
    let dims = page.level(level);
    let span = f64::from(page.grid().interior()) * page.level_scale(level);
    let padded = Rect::from_size(f64::from(dims.cols) * span, f64::from(dims.rows) * span);
    SeamScene {
        view,
        level,
        clip: view
            .source_to_device
            .map_rect_bounds(&page.bounds())
            .round_edges()
            .intersect(&viewport),
        dest: view.source_to_device.map_rect_bounds(&padded),
        pattern,
    }
}

/// The seam page's `level` texels of `pattern` padded to whole tiles by
/// repeating the level edge, exactly as the sprites hold them.
#[must_use]
pub fn seam_reference(level: u8, pattern: Pattern) -> Bgra8Image {
    let page = seam_page();
    let card = TestCard::new(page.clone(), pattern, Duration::ZERO);
    let dims = page.level(level);
    let interior = page.grid().interior();
    Bgra8Image::from_fn(dims.cols * interior, dims.rows * interior, |x, y| {
        let (sx, sy) = card.source_pixel(level, x.min(dims.width - 1), y.min(dims.height - 1));
        pattern.sample(sx, sy, page.width(), page.height())
    })
}

struct PageState {
    model: Entity<PageModel>,
    atlas: Rc<RefCell<AtlasState>>,
    opened: usize,
    complete_frames: usize,
}

struct RotateState {
    source: Arc<RotateSource>,
    shown: Option<Arc<RenderImage>>,
    retired: Vec<Arc<RenderImage>>,
    pending: bool,
    requested: Option<(f64, bool, Instant)>,
    rest_since: Option<Instant>,
}

/// One pyramid level held whole as sprites, for the CPU compositor.
struct RotateSource {
    pyramid: Pyramid,
    level: u8,
    sprites: HashMap<TileKey, Bgra8Image>,
}

/// One probe window. Churn and pan windows share one page model, so one
/// sprite job serves every window and one CPU cache budget covers them; the
/// first window's record carries that model's sprite timings.
pub struct ProbeView {
    index: usize,
    scenario: Scenario,
    started: Instant,
    shared: Option<Entity<PageModel>>,
    page: Option<PageState>,
    /// The unsplit image the second seams window draws.
    reference: Option<Arc<RenderImage>>,
    rotate: Option<RotateState>,
    camera: Camera,
    log: Rc<RefCell<WindowLog>>,
    config: ProbeConfig,
}

/// What one window measured since the recorder last drained it.
#[derive(Debug, Default)]
pub struct WindowLog {
    frames: Vec<FrameReport>,
    latencies: Vec<Duration>,
    opens: Vec<(Duration, Duration)>,
    compose: Vec<Duration>,
    refine: Vec<Duration>,
    upload_paint: Vec<Duration>,
    /// The seam scene this window drew, as JSON.
    scene: Option<String>,
}

impl ProbeView {
    fn new(
        index: usize,
        config: &ProbeConfig,
        viewport: Rect,
        log: Rc<RefCell<WindowLog>>,
        shared: Option<Entity<PageModel>>,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut view = Self {
            index,
            scenario: config.scenario,
            started: Instant::now(),
            shared,
            page: None,
            reference: None,
            rotate: None,
            camera: fit(&huge_page(), viewport),
            log,
            config: config.clone(),
        };
        match config.scenario {
            Scenario::Rotate { preview } => {
                view.rotate = Some(view.rotate_state(viewport, preview))
            }
            _ => view.open_page(cx),
        }
        view
    }

    fn pyramid(&self) -> Pyramid {
        match self.scenario {
            Scenario::OpenPages => sixteen_mp_page(),
            Scenario::Seams { .. } => seam_page(),
            _ => huge_page(),
        }
    }

    fn pattern(&self) -> Pattern {
        match self.scenario {
            Scenario::Seams { .. } => self.config.seam_pattern,
            _ => Pattern::Scene,
        }
    }

    fn open_page(&mut self, cx: &mut Context<Self>) {
        let opened = self.page.as_ref().map_or(0, |p| p.opened + 1);
        let settings = self.config.settings;
        let model = self.shared.clone().unwrap_or_else(|| {
            let source = TestCard::new(self.pyramid(), self.pattern(), self.config.sprite_work);
            recording_model(Arc::new(source), settings, cx)
        });
        cx.observe(&model, |_, _, cx| cx.notify()).detach();
        let mut atlas = AtlasState::new(self.window_key(), settings);
        atlas.record();
        self.page = Some(PageState {
            model,
            atlas: Rc::new(RefCell::new(atlas)),
            opened,
            complete_frames: 0,
        });
    }

    fn window_key(&self) -> u64 {
        u64::try_from(self.index).expect("window index fits u64")
    }

    fn rotate_state(&self, viewport: Rect, preview: f64) -> RotateState {
        let pyramid = huge_page();
        let camera = fit(&pyramid, viewport);
        let level = pyramid.select_level(1.0 / (camera.device_per_source * preview), None, 0.0);
        let card = TestCard::new(pyramid.clone(), Pattern::Scene, Duration::ZERO);
        let dims = pyramid.level(level);
        let sprites = (0..dims.rows)
            .flat_map(|row| (0..dims.cols).map(move |col| TileKey { level, col, row }))
            .map(|key| (key, card.sprite(key)))
            .collect();
        RotateState {
            source: Arc::new(RotateSource {
                pyramid,
                level,
                sprites,
            }),
            shown: None,
            retired: Vec::new(),
            pending: false,
            requested: None,
            rest_since: None,
        }
    }

    fn step_page(&mut self, viewport: Rect, window: &mut Window, cx: &mut Context<Self>) {
        let t = self.started.elapsed().as_secs_f64();
        let pyramid = self.pyramid();
        self.camera = match self.scenario {
            Scenario::Churn => churn_camera(&pyramid, viewport, t, self.index),
            Scenario::Pan => pan_camera(&pyramid, viewport, t, 1500.0),
            Scenario::Seams { zoom } => seam_camera(zoom),
            _ => fit(&pyramid, viewport),
        };
        let key = self.window_key();
        let Some(page) = &mut self.page else {
            return;
        };
        let (preview, complete) = {
            let atlas = page.atlas.borrow();
            (atlas.first_preview(), atlas.first_complete())
        };
        if !matches!(self.scenario, Scenario::OpenHuge | Scenario::OpenPages) {
            return;
        }
        let (Some(preview), Some(complete)) = (preview, complete) else {
            return;
        };
        page.complete_frames += 1;
        // Hold a complete page for a few frames, then close it and open a cold one.
        if page.complete_frames < 10 {
            return;
        }
        self.log.borrow_mut().opens.push((preview, complete));
        let atlas = page.atlas.clone();
        atlas.borrow_mut().release(window);
        page.model.update(cx, |model, _| model.release_window(key));
        self.open_page(cx);
    }

    fn step_rotate(&mut self, viewport: Rect, cx: &mut Context<Self>) {
        let t = self.started.elapsed().as_secs_f64();
        let (angle, dragging) = drag_angle(t);
        let threads = self.config.compose_threads;
        let Scenario::Rotate { preview } = self.scenario else {
            return;
        };
        let Some(state) = &mut self.rotate else {
            return;
        };
        if dragging {
            state.rest_since = None;
        } else if state.rest_since.is_none() {
            state.rest_since = Some(Instant::now());
        }
        let scale = if dragging { preview } else { 1.0 };
        let wanted = (angle, dragging);
        if state.pending || state.requested.is_some_and(|(a, d, _)| (a, d) == wanted) {
            return;
        }
        state.pending = true;
        let requested = Instant::now();
        state.requested = Some((angle, dragging, requested));
        let source = state.source.clone();
        let rest_since = state.rest_since;
        let camera = fit(&source.pyramid, viewport);
        cx.spawn(async move |this, cx| {
            let image = cx
                .background_spawn(async move {
                    rotated_frame(&source, camera, viewport, angle, scale, threads)
                })
                .await;
            let composed = requested.elapsed();
            this.update(cx, |view, cx| {
                let mut log = view.log.borrow_mut();
                log.compose.push(composed);
                if let Some(rest) = rest_since.filter(|_| !dragging) {
                    log.refine.push(rest.elapsed());
                }
                drop(log);
                if let Some(state) = &mut view.rotate {
                    state.pending = false;
                    // The old frame leaves the atlas on the next render, which owns the window.
                    state
                        .retired
                        .extend(state.shown.replace(Arc::new(render_image(image))));
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Moves this window's page reports into its log.
    fn drain(&self) {
        if let Some(page) = &self.page {
            let mut atlas = page.atlas.borrow_mut();
            let mut log = self.log.borrow_mut();
            log.frames.extend(atlas.take_frames());
            log.latencies.extend(atlas.take_latencies());
        }
    }
}

/// A page model that keeps its sprite timings for the recorder.
fn recording_model(
    source: Arc<dyn SpriteSource>,
    settings: PageSettings,
    cx: &mut impl AppContext,
) -> Entity<PageModel> {
    cx.new(|_| {
        let mut model = PageModel::new(source, settings);
        model.record_timings();
        model
    })
}

/// Composites one rotate frame at `scale` of the viewport resolution.
fn rotated_frame(
    source: &RotateSource,
    camera: Camera,
    viewport: Rect,
    angle: f64,
    scale: f64,
    threads: NonZeroUsize,
) -> Bgra8Image {
    let width = lt_core::geom::ceil_clamped(viewport.width() * scale, u32::MAX);
    let height = lt_core::geom::ceil_clamped(viewport.height() * scale, u32::MAX);
    let level_scale = source.pyramid.level_scale(source.level);
    // Output pixels → viewport device pixels → source → level texels.
    let centre = viewport.center();
    let device_to_level = Affine::scale(1.0 / scale, 1.0 / scale)
        .then(Affine::translate(-centre.x, -centre.y))
        .then(Affine::rotate(-angle))
        .then(Affine::scale(
            1.0 / camera.device_per_source,
            1.0 / camera.device_per_source,
        ))
        .then(Affine::translate(camera.center.x, camera.center.y))
        .then(Affine::scale(1.0 / level_scale, 1.0 / level_scale));
    let level = SpriteLevel::new(&source.pyramid, source.level, |key| {
        source.sprites.get(&key)
    });
    let mut out = Bgra8Image::filled(width, height, [0; 4]);
    let job = Composition {
        device_to_level,
        filter: Filter::Bilinear,
        background: [33, 31, 31, 255],
    };
    compose(&mut out, &level, &job, threads);
    out
}

impl Render for ProbeView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let scale = f64::from(window.scale_factor());
        let bounds = window.viewport_size();
        let viewport = Rect::from_size(
            f64::from(f32::from(bounds.width)) * scale,
            f64::from(f32::from(bounds.height)) * scale,
        )
        .round_edges();
        window.request_animation_frame();
        if let Some(state) = &mut self.rotate {
            for image in state.retired.drain(..) {
                window
                    .drop_image(image)
                    .expect("dropping an atlas image cannot fail");
            }
            self.step_rotate(viewport, cx);
            let shown = self.rotate.as_ref().and_then(|r| r.shown.clone());
            let log = self.log.clone();
            return div().size_full().bg(BACKGROUND).child(
                canvas(
                    |_, _, _| (),
                    move |bounds, (), window, _| {
                        let Some(image) = shown else {
                            return;
                        };
                        let started = Instant::now();
                        window
                            .paint_image(bounds, bounds, Corners::default(), image, 0, false)
                            .expect("frame 0 exists");
                        log.borrow_mut().upload_paint.push(started.elapsed());
                    },
                )
                .size_full(),
            );
        }
        if let Scenario::Seams { zoom } = self.scenario {
            let scene = seam_scene(
                viewport,
                zoom,
                self.config.settings.hysteresis,
                self.config.seam_pattern,
            );
            self.log.borrow_mut().scene = Some(scene.json());
            if self.index == 1 {
                let image = self
                    .reference
                    .get_or_insert_with(|| {
                        Arc::new(render_image(seam_reference(scene.level, scene.pattern)))
                    })
                    .clone();
                return div().size_full().bg(SEAM_BACKGROUND).child(
                    canvas(
                        |_, _, _| (),
                        move |_, (), window, _| {
                            let scale = f64::from(window.scale_factor());
                            let mask = ContentMask {
                                bounds: mask_bounds(scene.clip, scale),
                            };
                            window.with_content_mask(Some(mask), |window| {
                                let dest = logical_bounds(scene.dest, scale);
                                window
                                    .paint_image(dest, dest, Corners::default(), image, 0, false)
                                    .expect("frame 0 exists");
                            });
                        },
                    )
                    .size_full(),
                );
            }
        }
        self.step_page(viewport, window, cx);
        let page = self.page.as_ref().expect("page scenarios hold a page");
        let background = if matches!(self.scenario, Scenario::Seams { .. }) {
            SEAM_BACKGROUND
        } else {
            BACKGROUND
        };
        div().size_full().bg(background).child(PageElement::new(
            page.model.clone(),
            page.atlas.clone(),
            self.camera,
        ))
    }
}

/// A running probe: its windows and the per-second recorder.
pub struct Probe {
    windows: Vec<(WindowHandle<ProbeView>, Rc<RefCell<WindowLog>>)>,
    collector: FrameTimingCollector,
    last_present: HashMap<gpui_kit::WindowId, Instant>,
    sink: Box<dyn Write>,
    started: Instant,
    second: u64,
}

impl Probe {
    /// Opens the probe's windows and returns the recorder. The caller ticks
    /// it once per second with [`Probe::tick`].
    ///
    /// # Errors
    ///
    /// Fails when a window cannot be opened.
    pub fn open(
        config: &ProbeConfig,
        sink: Box<dyn Write>,
        cx: &mut App,
    ) -> gpui_kit::Result<Self> {
        let _ = gpui_kit::profiler::set_trace_enabled(true);
        let (width, height) = config.window_size;
        let shared = matches!(config.scenario, Scenario::Churn | Scenario::Pan).then(|| {
            let source = TestCard::new(huge_page(), Pattern::Scene, config.sprite_work);
            recording_model(Arc::new(source), config.settings, cx)
        });
        let mut windows = Vec::new();
        for index in 0..config.windows {
            let log = Rc::new(RefCell::new(WindowLog::default()));
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                    point(px(0.0), px(0.0)),
                    size(px(width), px(height)),
                ))),
                titlebar: Some(TitlebarOptions {
                    title: Some(format!("lt-probe-{index}").into()),
                    ..TitlebarOptions::default()
                }),
                // Both windows animate at the display rate: the worst case for the atlas.
                inactive_frame_interval: inactive_frame_interval(WindowRole::Probe),
                ..WindowOptions::default()
            };
            let view_log = log.clone();
            let config = config.clone();
            let shared = shared.clone();
            let handle = crate::window::open(options, cx, move |window, cx| {
                let scale = f64::from(window.scale_factor());
                let viewport = Rect::from_size(f64::from(width) * scale, f64::from(height) * scale);
                cx.new(|cx| ProbeView::new(index, &config, viewport, view_log, shared, cx))
            })?;
            windows.push((handle, log));
        }
        Ok(Self {
            windows,
            collector: FrameTimingCollector::new(),
            last_present: HashMap::new(),
            sink,
            started: Instant::now(),
            second: 0,
        })
    }

    /// Opens the probe and ticks it every second until `config.seconds`
    /// have passed, then quits the application. A write failure ends the
    /// run early and is returned by the task.
    ///
    /// # Errors
    ///
    /// Fails when a window cannot be opened.
    pub fn run(
        config: &ProbeConfig,
        sink: Box<dyn Write>,
        cx: &mut App,
    ) -> gpui_kit::Result<gpui_kit::Task<std::io::Result<()>>> {
        let mut probe = Self::open(config, sink, cx)?;
        let seconds = config.seconds;
        Ok(cx.spawn(async move |cx| {
            let outcome = loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let ticked = cx.update(|cx| probe.tick(cx));
                if ticked.is_err() || probe.elapsed().as_secs_f64() >= seconds {
                    break ticked;
                }
            };
            cx.update(|cx| cx.quit());
            outcome
        }))
    }

    /// The probe's windows.
    #[must_use]
    pub fn windows(&self) -> Vec<gpui_kit::AnyWindowHandle> {
        self.windows
            .iter()
            .map(|(handle, _)| (*handle).into())
            .collect()
    }

    /// Seconds since the probe opened.
    #[must_use]
    pub fn elapsed(&self) -> Duration {
        self.started.elapsed()
    }

    /// Writes one line per window for the second that just ended.
    ///
    /// # Errors
    ///
    /// Fails when the sink cannot be written.
    pub fn tick(&mut self, cx: &mut App) -> std::io::Result<()> {
        self.second += 1;
        let events = self.collector.collect_unseen();
        for (index, (handle, log)) in self.windows.iter().enumerate() {
            let window_id = handle.window_id();
            let Ok(page) = handle.update(cx, |view, _, _| {
                view.drain();
                view.page
                    .as_ref()
                    .map(|p| (p.model.clone(), p.atlas.clone()))
            }) else {
                continue;
            };
            let (cached, retained, in_flight, produce) =
                page.as_ref().map_or((0, 0, 0, Vec::new()), |(model, _)| {
                    model.update(cx, |m, _| {
                        let produce = m.take_timings().iter().map(|t| millis(t.produce)).collect();
                        (m.cached_bytes(), m.retained_bytes(), m.in_flight(), produce)
                    })
                });
            let atlas_bytes = page
                .as_ref()
                .map_or(0, |(_, atlas)| atlas.borrow().atlas_bytes());
            let mut draws = Vec::new();
            let mut presents = Vec::new();
            let mut intervals = Vec::new();
            let mut refresh = None;
            for event in &events {
                match event {
                    FrameEvent::Draw(timing) if timing.window_id == window_id => {
                        draws.push(millis(timing.draw_end - timing.draw_start));
                        refresh = timing.refresh_interval.or(refresh);
                    }
                    FrameEvent::Present(timing) if timing.window_id == window_id => {
                        presents.push(millis(timing.present_end - timing.present_start));
                        // GPUI reports animation intervals only for the active
                        // window, so measure present-to-present directly.
                        if let Some(previous) =
                            self.last_present.insert(window_id, timing.present_end)
                        {
                            intervals.push(millis(timing.present_end - previous));
                        }
                    }
                    _ => {}
                }
            }
            let period = refresh.map_or(1000.0 / 60.0, millis);
            let late = intervals.iter().filter(|&&ms| ms > 2.0 * period).count();
            let mut log = log.borrow_mut();
            let frames = std::mem::take(&mut log.frames);
            // Exposure to the paint that drew the detail; presentation adds
            // at most one refresh period.
            let exposures: Vec<f64> = log.latencies.drain(..).map(millis).collect();
            let line = format!(
                concat!(
                    "{{\"t\":{},\"window\":{},\"page_frames\":{},\"paint_ms\":{},\"draw_ms\":{},\"present_ms\":{},",
                    "\"interval_ms\":{},\"refresh_ms\":{:.3},\"late_intervals\":{},\"uploads\":{},\"upload_mib\":{:.3},",
                    "\"max_upload_mib_per_frame\":{:.3},\"deferred\":{},\"evicted\":{},\"draws\":{},\"missing_frames\":{},",
                    "\"uncovered_frames\":{},\"level\":{},\"atlas_mib\":{:.3},\"cache_mib\":{:.3},\"retained_mib\":{:.3},\"in_flight\":{},",
                    "\"exposure_ms\":{},\"exposure_raw_ms\":[{}],\"sprite_ms\":{},\"opens\":[{}],\"compose_ms\":{},\"refine_ms\":{},\"upload_paint_ms\":{},\"seam_scene\":{}}}"
                ),
                self.second,
                index,
                frames.len(),
                Summary::of(frames.iter().map(|f| millis(f.paint)).collect()).json(),
                Summary::of(draws).json(),
                Summary::of(presents).json(),
                Summary::of(intervals).json(),
                period,
                late,
                frames.iter().map(|f| u64::from(f.uploads)).sum::<u64>(),
                mib(frames.iter().map(|f| f.upload_bytes).sum()),
                mib(frames.iter().map(|f| f.upload_bytes).max().unwrap_or(0)),
                frames.iter().map(|f| u64::from(f.deferred)).sum::<u64>(),
                frames.iter().map(|f| f.evicted).sum::<usize>(),
                Summary::of(frames.iter().map(|f| count(f.draws)).collect()).json(),
                frames.iter().filter(|f| f.missing_detail > 0).count(),
                frames.iter().filter(|f| f.uncovered_detail > 0).count(),
                frames.last().map_or(0, |f| f.level),
                mib(atlas_bytes),
                mib(cached),
                mib(retained),
                in_flight,
                Summary::of(exposures.clone()).json(),
                exposures
                    .iter()
                    .map(|ms| format!("{ms:.3}"))
                    .collect::<Vec<_>>()
                    .join(","),
                Summary::of(produce).json(),
                log.opens
                    .drain(..)
                    .map(|(preview, complete)| format!(
                        "[{:.3},{:.3}]",
                        millis(preview),
                        millis(complete)
                    ))
                    .collect::<Vec<_>>()
                    .join(","),
                Summary::of(log.compose.drain(..).map(millis).collect()).json(),
                Summary::of(log.refine.drain(..).map(millis).collect()).json(),
                Summary::of(log.upload_paint.drain(..).map(millis).collect()).json(),
                log.scene.as_deref().unwrap_or("null"),
            );
            writeln!(self.sink, "{line}")?;
        }
        self.sink.flush()
    }
}

fn mib(bytes: u64) -> f64 {
    #[allow(clippy::cast_precision_loss)] // Reporting precision.
    let value = bytes as f64 / f64::from(1u32 << 20);
    value
}

fn count(value: usize) -> f64 {
    #[allow(clippy::cast_precision_loss)] // Draw counts are small.
    let value = value as f64;
    value
}
