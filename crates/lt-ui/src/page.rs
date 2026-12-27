//! The page element: paints a frame plan of gutter sprites through GPUI's
//! sprite atlas.
//!
//! GPUI uploads a whole `RenderImage` the first time a window paints its id,
//! so the element keeps one immutable sprite per tile, admits new uploads
//! under a per-frame byte cap, tracks what each window's atlas holds and
//! drops evicted sprites itself. Detail tiles' paint bounds only ever exclude
//! a sprite's gutter, which GPUI's rounded sub-rectangle maps to whole texels;
//! viewport and image clipping use content masks. A fallback's bounds are cut
//! to the gap it fills by [`lt_core::frame::TileDraw::raster_bounds`], on texel boundaries, so
//! the GPU does not shade a whole stand-in sprite for each missing tile.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use gpui_kit::{
    App, AppContext as _, Bounds, ContentMask, Context, Corners, Element, ElementId, Entity,
    Global, GlobalElementId, InspectorElementId, IntoElement, LayoutId, ParentElement as _, Pixels,
    Position, Render, RenderImage, Rgba, Style, Styled as _, Window, div, point, px, relative,
};
use lt_core::atlas_budget::{AtlasBudget, AtlasLimits};
use lt_core::frame::{FramePlan, Layer, PlanOptions, View, plan_frame};
use lt_core::geom::{Affine, Point, Rect};
use lt_core::pyramid::TileKey;
use lt_core::residency::{Residency, UploadMeter};
use lt_raster::source::SpriteSource;

use crate::reader::decode::{TileClient, TilePixels};

/// Where the page sits in a viewport.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Camera {
    /// The source point shown at the viewport centre, in level-0 pixels.
    pub center: Point,
    /// Device pixels per level-0 pixel.
    pub device_per_source: f64,
}

impl Camera {
    /// The view for a device-pixel viewport.
    #[must_use]
    pub fn view(&self, viewport: Rect) -> View {
        self.view_with_aspect(viewport, 1.0)
    }

    fn view_with_aspect(&self, viewport: Rect, pixel_aspect: f64) -> View {
        let middle = viewport.center();
        View {
            source_to_device: Affine::translate(-self.center.x, -self.center.y)
                .then(Affine::scale(
                    self.device_per_source * pixel_aspect,
                    self.device_per_source,
                ))
                .then(Affine::translate(middle.x, middle.y)),
            viewport,
        }
    }
}

/// Budgets and presentation knobs for one page.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PageSettings {
    /// Physical pixel width divided by height in the oriented source.
    pub pixel_aspect: f64,
    /// Decoded sprites kept on the CPU, in bytes.
    pub cpu_bytes: u64,
    /// Sprites kept in each window's atlas, in bytes.
    pub atlas_bytes: u64,
    /// New atlas uploads per window per frame, in bytes.
    pub upload_bytes_per_frame: u64,
    /// Sprite jobs running at once.
    pub max_in_flight: usize,
    /// Level-selection hysteresis.
    pub hysteresis: f64,
    /// Frame planning knobs.
    pub plan: PlanOptions,
    /// Quantise zoom and pan so tile edges land on device pixels; see
    /// [`View::snapped_to_tiles`].
    pub snap_to_tiles: bool,
}

impl Default for PageSettings {
    fn default() -> Self {
        Self {
            pixel_aspect: 1.0,
            cpu_bytes: 224 << 20,
            atlas_bytes: 256 << 20,
            upload_bytes_per_frame: 8 << 20,
            max_in_flight: 4,
            hysteresis: 0.15,
            plan: PlanOptions::default(),
            snap_to_tiles: true,
        }
    }
}

/// A finished sprite job.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SpriteTiming {
    /// The tile produced.
    pub key: TileKey,
    /// Time from the job's start to the sprite being cached.
    pub total: Duration,
    /// Time spent producing the sprite on the worker.
    pub produce: Duration,
}

/// A sprite as the model and the window atlases hold it. GPUI keeps an
/// image's CPU bytes for as long as anything holds it, including after the
/// upload (#156), so a sprite counts towards [`PageModel::retained_bytes`]
/// until its last holder lets go.
#[derive(Clone)]
struct RenderSprite {
    image: Arc<RenderImage>,
    _lease: Option<Arc<TilePixels>>,
    _retained: Arc<Retained>,
}

impl RenderSprite {
    fn new(
        image: Arc<RenderImage>,
        lease: Option<Arc<TilePixels>>,
        gauge: &Arc<AtomicU64>,
    ) -> Self {
        let bytes = image_bytes(&image);
        gauge.fetch_add(bytes, Ordering::Relaxed);
        Self {
            image,
            _lease: lease,
            _retained: Arc::new(Retained {
                bytes,
                gauge: gauge.clone(),
            }),
        }
    }
}

/// One sprite's bytes in its page's gauge, removed when the last clone goes.
struct Retained {
    bytes: u64,
    gauge: Arc<AtomicU64>,
}

impl Drop for Retained {
    fn drop(&mut self) {
        self.gauge.fetch_sub(self.bytes, Ordering::Relaxed);
    }
}

impl std::ops::Deref for RenderSprite {
    type Target = RenderImage;

    fn deref(&self) -> &RenderImage {
        &self.image
    }
}

struct ScheduledTiles {
    client: TileClient,
    top: TileKey,
    revision: u64,
    paused: bool,
    /// Paused with its decoded sprites kept, for a frame still on screen.
    held: bool,
}

/// The decoded sprites of one page, shared by every window showing it.
pub struct PageModel {
    source: Arc<dyn SpriteSource>,
    settings: PageSettings,
    sprites: HashMap<TileKey, RenderSprite>,
    cache: Residency<TileKey>,
    /// Bytes of every live sprite handle this model made, wherever it is held.
    retained: Arc<AtomicU64>,
    in_flight: HashSet<TileKey>,
    cancelled: HashSet<TileKey>,
    failed: HashSet<TileKey>,
    demand: HashMap<u64, Vec<TileKey>>,
    /// Finished sprite jobs, kept only while a caller records them.
    timings: Option<Vec<SpriteTiming>>,
    scheduled: Option<ScheduledTiles>,
    /// Each window's composite of this page, while the CPU compositor
    /// draws it there.
    composite: HashMap<u64, Composite>,
}

/// What the CPU compositor asked a document page for in one window, and the
/// snapshot of those tiles it samples.
#[derive(Default)]
struct Composite {
    /// The tiles of the last view at rest, most central first.
    wanted: Vec<TileKey>,
    /// The level the budget last held the view at, coarser than it asked.
    held: Option<u8>,
    /// The rendered wanted tiles the snapshot holds, and the snapshot.
    snapshot: Option<(Vec<TileKey>, Arc<dyn SpriteSource>)>,
}

impl PageModel {
    /// Creates a model with nothing decoded.
    #[must_use]
    pub fn new(source: Arc<dyn SpriteSource>, settings: PageSettings) -> Self {
        Self {
            source,
            settings,
            sprites: HashMap::new(),
            cache: Residency::new(settings.cpu_bytes),
            retained: Arc::new(AtomicU64::new(0)),
            in_flight: HashSet::new(),
            cancelled: HashSet::new(),
            failed: HashSet::new(),
            demand: HashMap::new(),
            timings: None,
            scheduled: None,
            composite: HashMap::new(),
        }
    }

    /// Starts with a worker-prepared coarse tile and sends further tile
    /// work through the shared coordinator.
    pub(crate) fn install_tiles(
        &mut self,
        top: TileKey,
        image: Arc<RenderImage>,
        client: TileClient,
    ) {
        self.scheduled = Some(ScheduledTiles {
            client,
            top,
            revision: 0,
            paused: false,
            held: false,
        });
        self.seed_sprite(top, image);
    }

    /// Starts painting with a sprite already prepared by the raster worker.
    pub(crate) fn seed_sprite(&mut self, key: TileKey, image: Arc<RenderImage>) {
        let sprite = RenderSprite::new(image, None, &self.retained);
        self.keep(key, sprite);
    }

    /// Stops tile work and keeps the sprites decoded so far, for a frame that
    /// is leaving the screen but can still be drawn from them.
    pub(crate) fn hold_tiles(&mut self) {
        self.stop_tiles(true);
    }

    pub(crate) fn pause_tiles(&mut self) {
        self.stop_tiles(false);
    }

    fn stop_tiles(&mut self, keep_sprites: bool) {
        let Some(scheduled) = &mut self.scheduled else {
            return;
        };
        if scheduled.paused && (keep_sprites || !scheduled.held) {
            return;
        }
        scheduled.paused = true;
        scheduled.held = keep_sprites;
        scheduled.revision += 1;
        scheduled.client.cancel();
        self.composite.clear();
        self.demand.clear();
        self.in_flight.clear();
        self.cancelled.clear();
        if keep_sprites {
            return;
        }
        self.sprites.retain(|key, _| *key == scheduled.top);
        self.cache = Residency::new(self.settings.cpu_bytes);
        if let Some(top) = self.sprites.get(&scheduled.top) {
            self.cache.insert(scheduled.top, image_bytes(top));
        }
    }

    pub(crate) fn resume_tiles(&mut self) {
        if let Some(scheduled) = &mut self.scheduled {
            scheduled.paused = false;
            scheduled.held = false;
        }
    }

    /// Starts keeping a timing for every finished sprite job, for probes and
    /// tests; drain them with [`Self::take_timings`].
    pub fn record_timings(&mut self) {
        self.timings.get_or_insert_with(Vec::new);
    }

    /// The sprite source.
    #[must_use]
    pub fn source(&self) -> &Arc<dyn SpriteSource> {
        &self.source
    }

    /// The page's settings.
    #[must_use]
    pub const fn settings(&self) -> PageSettings {
        self.settings
    }

    /// The cached sprite of a tile.
    #[must_use]
    pub fn sprite(&self, key: TileKey) -> Option<&Arc<RenderImage>> {
        self.sprites.get(&key).map(|sprite| &sprite.image)
    }

    /// Bytes of decoded sprites held by the cache.
    #[must_use]
    pub const fn cached_bytes(&self) -> u64 {
        self.cache.used_bytes()
    }

    /// Bytes of the sprites this model handed out that are still alive: those
    /// the cache holds and those any window's atlas still holds after the
    /// cache let them go. GPUI 0.3.12 cannot free an image's CPU bytes after
    /// the upload (#156), so the second part duplicates atlas texels in RAM.
    /// Scheduled tiles share lt-sched's image, so two models of one page
    /// count it twice, and a tile only lt-sched still caches counts nowhere.
    #[must_use]
    pub fn retained_bytes(&self) -> u64 {
        self.retained.load(Ordering::Relaxed)
    }

    /// Sprite jobs currently running.
    #[must_use]
    pub fn in_flight(&self) -> usize {
        self.in_flight.len()
    }

    /// Takes the timings of jobs finished since the last call.
    pub fn take_timings(&mut self) -> Vec<SpriteTiming> {
        std::mem::take(self.timings.as_mut().expect("record_timings was called"))
    }

    /// Replaces one window's wanted tiles, most urgent first, and starts jobs.
    /// The page is drawn from its own sprites again, so the compositor's
    /// snapshot goes.
    pub fn set_demand(&mut self, window: u64, wanted: Vec<TileKey>, cx: &mut Context<Self>) {
        self.composite.remove(&window);
        self.demand(window, wanted, cx);
    }

    fn demand(&mut self, window: u64, wanted: Vec<TileKey>, cx: &mut Context<Self>) {
        self.demand.insert(window, wanted);
        self.cancel_unwanted();
        self.schedule(cx);
    }

    /// Forgets a window's demand.
    pub fn release_window(&mut self, window: u64) {
        self.composite.remove(&window);
        self.demand.remove(&window);
        self.cancel_unwanted();
    }

    /// The source the CPU compositor samples `layer` of this page from in
    /// `extent`. A document page's finer tiles come from its worker: once
    /// the view is `at_rest`, the tiles it shows at the displayed resolution
    /// become this window's demand, through the same scheduler, deadlines
    /// and byte credits as the tiles the atlas draws. The source returned
    /// holds those already rendered, so the composite sharpens as they
    /// arrive. A bitmap page is returned as it is.
    pub(crate) fn composite_source(
        &mut self,
        window: u64,
        layer: &lt_raster::viewport::Layer,
        extent: Rect,
        filter: lt_raster::compose::Filter,
        at_rest: bool,
        cx: &mut Context<Self>,
    ) -> Arc<dyn SpriteSource> {
        if !lt_raster::viewport::renders_at_any_size(self.source.as_ref()) {
            return self.source.clone();
        }
        let mut composite = self.composite.remove(&window).unwrap_or_default();
        // The page's own source says which tiles need the worker, whether
        // they are rendered yet or not.
        let layer = lt_raster::viewport::Layer {
            source: self.source.clone(),
            ..layer.clone()
        };
        if at_rest
            && let Some(tiles) = lt_raster::viewport::document_tiles(
                &layer,
                extent,
                filter,
                self.composite_budget(),
                composite.held,
            )
        {
            composite.held = tiles.held;
            composite.wanted = tiles.tiles;
        }
        // Until the view rests, the window asks for no more than its last
        // view at rest did: the atlas's tiles for the page before it turned,
        // or a moving view's, would not be shown.
        self.touch(composite.wanted.iter().copied());
        self.demand(window, composite.wanted.clone(), cx);
        let rendered: Vec<_> = composite
            .wanted
            .iter()
            .copied()
            .filter(|key| self.sprites.contains_key(key))
            .collect();
        let source = if rendered.is_empty() {
            composite.snapshot = None;
            self.source.clone()
        } else if let Some((keys, snapshot)) = &composite.snapshot
            && *keys == rendered
        {
            snapshot.clone()
        } else {
            let snapshot: Arc<dyn SpriteSource> = Arc::new(CompositeSprites {
                source: self.source.clone(),
                tiles: rendered
                    .iter()
                    .map(|key| (*key, self.sprites[key].clone()))
                    .collect(),
            });
            composite.snapshot = Some((rendered, snapshot.clone()));
            snapshot
        };
        self.composite.insert(window, composite);
        source
    }

    /// The bytes one view's composite tiles may take. Half the page's cache,
    /// so tiles arriving one by one evict older ones rather than each other,
    /// and half the decode pool the tiles' leases and the pages share.
    fn composite_budget(&self) -> u64 {
        let pool = self
            .scheduled
            .as_ref()
            .map_or(u64::MAX, |tiles| tiles.client.decoded_bytes());
        self.settings.cpu_bytes.min(pool) / 2
    }

    fn cancel_unwanted(&mut self) {
        if let Some(tiles) = &self.scheduled {
            for &key in &self.in_flight {
                if !self.demand.values().any(|wanted| wanted.contains(&key))
                    && self.cancelled.insert(key)
                {
                    tiles.client.cancel_tile(key);
                }
            }
        }
    }

    fn schedule(&mut self, cx: &mut Context<Self>) {
        if self.scheduled.as_ref().is_some_and(|tiles| tiles.paused) {
            return;
        }
        // Interleave the windows' lists by rank so one window cannot starve
        // another; each key runs once whoever wants it.
        let mut windows: Vec<_> = self.demand.keys().copied().collect();
        windows.sort_unstable();
        let longest = self.demand.values().map(Vec::len).max().unwrap_or(0);
        let mut queued = HashSet::new();
        for rank in 0..longest {
            for window in &windows {
                if self.in_flight.len() >= self.settings.max_in_flight {
                    return;
                }
                let Some(&key) = self.demand[window].get(rank) else {
                    continue;
                };
                if self.sprites.contains_key(&key)
                    || self.in_flight.contains(&key)
                    || self.failed.contains(&key)
                    || !queued.insert(key)
                {
                    continue;
                }
                self.start(key, cx);
            }
        }
    }

    fn start(&mut self, key: TileKey, cx: &mut Context<Self>) {
        let started = Instant::now();
        // The scheduled worker owns its source until it finishes. The reply
        // task needs no source and can outlive a page turn.
        let gauge = self.retained.clone();
        let job = match &self.scheduled {
            Some(tiles) => Ok((
                tiles.revision,
                tiles.client.request(self.source.clone(), key),
            )),
            None => Err(self.source.clone()),
        };
        cx.spawn(async move |this, cx| {
            let (revision, result) = match job {
                Ok((revision, pending)) => {
                    let result = pending.recv().await.ok().map(|lease| {
                        let image = lease.image().clone();
                        let sprite = RenderSprite::new(image, Some(Arc::new(lease)), &gauge);
                        (sprite, started.elapsed())
                    });
                    (Some(revision), result)
                }
                Err(source) => {
                    let result = cx
                        .background_spawn(async move {
                            let begun = Instant::now();
                            let image = Arc::new(render_image(source.sprite(key)));
                            (RenderSprite::new(image, None, &gauge), begun.elapsed())
                        })
                        .await;
                    (None, Some(result))
                }
            };
            this.update(cx, |model, cx| {
                if revision != model.scheduled.as_ref().map(|tiles| tiles.revision) {
                    return;
                }
                model.in_flight.remove(&key);
                let cancelled = model.cancelled.remove(&key);
                let wanted = model.demand.values().any(|wanted| wanted.contains(&key));
                if let Some((sprite, produce)) = result {
                    if revision.is_some() && !wanted {
                        model.schedule(cx);
                        return;
                    }
                    model.keep(key, sprite);
                    if let Some(timings) = &mut model.timings {
                        timings.push(SpriteTiming {
                            key,
                            total: started.elapsed(),
                            produce,
                        });
                    }
                    model.schedule(cx);
                    cx.notify();
                } else {
                    if !cancelled && wanted {
                        model.failed.insert(key);
                    }
                    model.schedule(cx);
                }
            })
            .ok();
        })
        .detach();
        self.in_flight.insert(key);
    }

    fn keep(&mut self, key: TileKey, sprite: RenderSprite) {
        self.cache.begin_frame();
        self.cache.insert(key, image_bytes(&sprite));
        self.sprites.insert(key, sprite);
        for evicted in self.cache.reclaim() {
            self.sprites.remove(&evicted);
        }
    }

    fn retain_view(&mut self, keep: &HashSet<TileKey>) {
        self.sprites.retain(|key, _| {
            if keep.contains(key) {
                true
            } else {
                self.cache.remove(key);
                false
            }
        });
    }

    /// Marks tiles as used so the cache keeps them, together with the
    /// top-level tile.
    pub fn touch(&mut self, keys: impl IntoIterator<Item = TileKey>) {
        self.cache.begin_frame();
        let pyramid = self.source.pyramid();
        // The top level is one tile that can stand in anywhere; keeping it
        // means a gap never shows the background once the page has loaded.
        let top = pyramid.tiles_covering(pyramid.top_level(), &pyramid.bounds());
        for key in keys.into_iter().chain(top.iter()) {
            self.cache.touch(&key);
        }
    }
}

/// Builds the coarsest sprite, covering the whole page until its detail arrives.
pub(crate) fn render_top_sprite(source: &dyn SpriteSource) -> (TileKey, Arc<RenderImage>) {
    let key = TileKey {
        level: source.pyramid().top_level(),
        col: 0,
        row: 0,
    };
    (key, Arc::new(render_image(source.sprite(key))))
}

/// Wraps BGRA sprite bytes as a GPUI image without copying them.
#[must_use]
pub fn render_image(sprite: lt_raster::image::Bgra8Image) -> RenderImage {
    let (width, height) = (sprite.width(), sprite.height());
    let buffer = image::RgbaImage::from_raw(width, height, sprite.into_raw())
        .expect("sprite bytes match its size");
    RenderImage::new([image::Frame::new(buffer)])
}

fn image_bytes(image: &RenderImage) -> u64 {
    image.as_bytes(0).expect("sprites have one frame").len() as u64
}

/// A document page as the CPU compositor samples it: the worker-rendered
/// tiles the page held when the snapshot was taken, and the page's own
/// source for everything else. It holds those sprites, and their leases,
/// until the compositor lets the scene go. Tiles are only read here; jobs
/// go to the page's own source.
struct CompositeSprites {
    source: Arc<dyn SpriteSource>,
    tiles: HashMap<TileKey, RenderSprite>,
}

impl SpriteSource for CompositeSprites {
    fn pyramid(&self) -> &lt_core::pyramid::Pyramid {
        self.source.pyramid()
    }

    fn layout_size(&self) -> Option<(u32, u32)> {
        self.source.layout_size()
    }

    fn sprite(&self, key: TileKey) -> lt_raster::image::Bgra8Image {
        self.tiles.get(&key).map_or_else(
            || self.source.sprite(key),
            |sprite| {
                let edge = self.pyramid().grid().sprite_edge();
                let bytes = sprite.image.as_bytes(0).expect("sprites have one frame");
                lt_raster::image::Bgra8Image::from_raw(edge, edge, bytes.to_vec())
            },
        )
    }

    fn uses_bitmap_preview(&self) -> bool {
        self.source.uses_bitmap_preview()
    }

    fn tile_read(&self, key: TileKey) -> Option<lt_raster::source::TileRead> {
        if self.tiles.contains_key(&key) {
            None
        } else {
            self.source.tile_read(key)
        }
    }
}

/// The process's atlas budget, shared by every window and page: the tracked
/// sprite cap and the upload pacing of [`AtlasBudget`], in a GPUI global.
#[derive(Clone)]
pub struct SharedAtlas {
    budget: Rc<RefCell<AtlasBudget>>,
    start: Instant,
    holders: Rc<Cell<u64>>,
    /// The most bytes every window's atlas tracked at once since a probe
    /// last took it.
    tracked_peak: Rc<Cell<u64>>,
}

impl Global for SharedAtlas {}

impl SharedAtlas {
    /// The process's budget. The first caller's limits are kept, as with the
    /// decode service.
    pub fn shared(cx: &mut App, limits: AtlasLimits) -> Self {
        if let Some(shared) = cx.try_global::<Self>() {
            return shared.clone();
        }
        let shared = Self {
            budget: Rc::new(RefCell::new(AtlasBudget::new(limits))),
            start: Instant::now(),
            holders: Rc::new(Cell::new(1)),
            tracked_peak: Rc::new(Cell::new(0)),
        };
        cx.set_global(shared.clone());
        shared
    }

    /// Bytes every window's atlas reports holding for any page.
    #[must_use]
    pub fn tracked_bytes(&self) -> u64 {
        self.budget.borrow().tracked_bytes()
    }

    /// The most bytes every window's atlas tracked at once since the last
    /// call, counting what they track now.
    pub fn take_tracked_peak(&self) -> u64 {
        let now = self.tracked_bytes();
        self.tracked_peak.replace(now).max(now)
    }

    /// The limits in force.
    #[must_use]
    pub fn limits(&self) -> AtlasLimits {
        self.budget.borrow().limits()
    }

    /// The upload credit in bytes, negative while uploads are ahead of it.
    #[must_use]
    pub fn credit_bytes(&self) -> i128 {
        self.budget.borrow().credit_bytes()
    }

    fn enrol(&self, window: u64) -> Membership {
        let holder = self.holders.get();
        self.holders.set(holder + 1);
        self.budget.borrow_mut().enrol(holder, window);
        Membership {
            shared: self.clone(),
            holder,
        }
    }
}

/// One atlas state's place in the shared budget, left on drop.
struct Membership {
    shared: SharedAtlas,
    holder: u64,
}

impl Drop for Membership {
    fn drop(&mut self) {
        self.shared.budget.borrow_mut().leave(self.holder);
    }
}

/// What one window's atlas holds for one page, and its per-frame counters.
pub struct AtlasState {
    window: u64,
    membership: Option<Membership>,
    images: HashMap<TileKey, RenderSprite>,
    residency: Residency<TileKey>,
    meter: UploadMeter,
    level: Option<u8>,
    /// The level a share forced this state down to, while it stays down.
    clamped: Option<u8>,
    opened: Instant,
    first_preview: Option<Duration>,
    first_complete: Option<Duration>,
    /// Which reader frame and page this state paints, for probes.
    tag: Option<PageTag>,
    /// Per-frame measurements, kept only while a caller records them.
    recording: Option<Recording>,
    /// An animation's frames, drawn over the page in place of its sprites.
    frames: FrameLayer,
}

/// An animation's frames in one window: the frame to show, the frame the
/// last paint drew, and every frame uploaded to the window's atlas.
#[derive(Default)]
struct FrameLayer {
    offered: Option<Arc<RenderImage>>,
    drawn: Option<Arc<RenderImage>>,
    drawn_evicted: bool,
    uploaded: HashMap<gpui_kit::ImageId, Arc<RenderImage>>,
    bytes: u64,
    lease: Option<Arc<crate::reader::decode::MotionLease>>,
}

impl FrameLayer {
    /// The frame to draw now: the one offered once it is in the atlas or the
    /// meter admits its upload, and until then the one drawn before. The
    /// second value is the bytes uploaded.
    fn choose(
        &mut self,
        meter: &mut UploadMeter,
        window: &mut Window,
    ) -> (Option<Arc<RenderImage>>, u64) {
        let mut uploaded = 0;
        if let Some(offered) = &self.offered {
            if let std::collections::hash_map::Entry::Vacant(slot) = self.uploaded.entry(offered.id)
            {
                let bytes = image_bytes(offered);
                if meter.admit(bytes) {
                    slot.insert(Arc::clone(offered));
                    self.bytes += bytes;
                    uploaded = bytes;
                }
            }
            if self.uploaded.contains_key(&offered.id)
                && self
                    .drawn
                    .as_ref()
                    .is_none_or(|drawn| drawn.id != offered.id)
            {
                let previous = self.drawn.replace(Arc::clone(offered));
                if std::mem::take(&mut self.drawn_evicted)
                    && let Some(previous) = previous
                {
                    self.drop_upload(previous.id, window);
                }
            }
        }
        (self.drawn.clone(), uploaded)
    }

    /// Drops a released image, keeping the one on screen until its
    /// replacement draws. That image stays charged to the atlas.
    fn forget(&mut self, image: &RenderImage, window: &mut Window) {
        if self
            .offered
            .as_ref()
            .is_some_and(|offered| offered.id == image.id)
        {
            self.offered = None;
        }
        if self
            .drawn
            .as_ref()
            .is_some_and(|drawn| drawn.id == image.id)
        {
            self.drawn_evicted = true;
        } else {
            self.drop_upload(image.id, window);
        }
    }

    fn drop_upload(&mut self, id: gpui_kit::ImageId, window: &mut Window) {
        if let Some(uploaded) = self.uploaded.remove(&id) {
            self.bytes -= image_bytes(&uploaded);
            window
                .drop_image(uploaded)
                .expect("dropping an atlas image cannot fail");
        }
    }

    /// Drops every uploaded frame and shows none.
    fn clear(&mut self, window: &mut Window) {
        for (_, image) in self.uploaded.drain() {
            window
                .drop_image(image)
                .expect("dropping an atlas image cannot fail");
        }
        *self = Self::default();
    }
}

/// Which reader frame a page's paints belong to, so a probe can tell the
/// frame on screen from one a later command replaced.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PageTag {
    /// The navigation intent the frame answers.
    pub generation: u64,
    /// The page's place in its frame: 0, or 1 for a spread's second page.
    pub slot: usize,
    /// The long edge of the page's native pixels, which a preview may be
    /// smaller than.
    pub native_edge: u32,
}

/// What a recording window keeps until it is drained.
#[derive(Default)]
struct Recording {
    frames: Vec<FrameReport>,
    latencies: Vec<Duration>,
    exposed: HashMap<TileKey, Instant>,
    milestones: Vec<Milestone>,
}

/// A first-time event of one page in one window, with its time since the page
/// was opened.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Milestone {
    /// Every visible tile had detail or a fallback drawn.
    Preview(Duration),
    /// Every visible tile had its detail drawn.
    Complete(Duration),
}

/// What one recording window gathered since it was last drained.
#[derive(Debug, Default, PartialEq)]
pub struct AtlasReport {
    /// One report per paint.
    pub frames: Vec<FrameReport>,
    /// Exposure-to-detail latencies.
    pub latencies: Vec<Duration>,
    /// First-time events.
    pub milestones: Vec<Milestone>,
}

impl AtlasReport {
    /// Appends everything `other` gathered.
    pub fn merge(&mut self, other: Self) {
        self.frames.extend(other.frames);
        self.latencies.extend(other.latencies);
        self.milestones.extend(other.milestones);
    }
}

impl AtlasState {
    /// Creates the state of one window; `window` keys its demand in the model.
    #[must_use]
    pub fn new(window: u64, settings: PageSettings) -> Self {
        Self {
            window,
            membership: None,
            images: HashMap::new(),
            residency: Residency::new(settings.atlas_bytes),
            meter: UploadMeter::new(settings.upload_bytes_per_frame),
            level: None,
            clamped: None,
            opened: Instant::now(),
            first_preview: None,
            first_complete: None,
            tag: None,
            recording: None,
            frames: FrameLayer::default(),
        }
    }

    /// Shows `image`, an animation frame, over the page from the next paint
    /// that may upload it. Until then the frame drawn before stays.
    pub(crate) fn offer_frame(
        &mut self,
        image: Arc<RenderImage>,
        lease: Option<Arc<crate::reader::decode::MotionLease>>,
    ) {
        self.frames.offered = Some(image);
        self.frames.lease = lease;
    }

    /// Retains only the last drawn frame to paint during the page turn.
    /// Its bytes stay in the shared atlas budget after the decoder lease goes.
    pub(crate) fn freeze_frame(&mut self, window: &mut Window) {
        let before = self.frames.bytes;
        let drawn = self.frames.drawn.as_ref().map(|image| image.id);
        self.frames.uploaded.retain(|&id, image| {
            if Some(id) == drawn {
                return true;
            }
            window
                .drop_image(Arc::clone(image))
                .expect("dropping an atlas image cannot fail");
            false
        });
        self.frames.offered = None;
        self.frames.drawn_evicted = false;
        self.frames.bytes = self.frames.drawn.as_deref().map_or(0, image_bytes);
        self.frames.lease = None;
        self.report_frame_removal(before);
    }

    /// Carries the frozen frame and its atlas charge from detail to preview.
    /// Both atlases refer to the same window's uploaded images.
    pub(crate) fn transfer_frozen_frame(&mut self, next: &mut Self) {
        if self.frames.lease.is_none() && self.frames.drawn.is_some() {
            next.frames = std::mem::take(&mut self.frames);
            self.report_atlas_bytes();
            next.report_atlas_bytes();
        }
    }

    /// Drops animation frames a player let go of from the window's atlas.
    pub(crate) fn forget_frames<'a>(
        &mut self,
        images: impl IntoIterator<Item = &'a Arc<RenderImage>>,
        window: &mut Window,
    ) {
        let before = self.frames.bytes;
        for image in images {
            self.frames.forget(image, window);
        }
        self.report_frame_removal(before);
    }

    /// Stops drawing animation frames and drops them from the window's
    /// atlas: the page shows its sprites again.
    pub(crate) fn clear_frames(&mut self, window: &mut Window) {
        let before = self.frames.bytes;
        self.frames.clear(window);
        self.report_frame_removal(before);
    }

    fn report_frame_removal(&self, before: u64) {
        // A frame can only have been uploaded while the holder was enrolled.
        if self.frames.bytes < before {
            self.report_atlas_bytes();
        }
    }

    fn report_atlas_bytes(&self) {
        if let Some(membership) = &self.membership {
            membership
                .shared
                .budget
                .borrow_mut()
                .report(membership.holder, self.atlas_bytes());
        }
    }

    /// Animation frames this state holds in its window's atlas.
    #[cfg(test)]
    pub(crate) fn resident_frames(&self) -> usize {
        self.frames.uploaded.len()
    }

    /// The animation frame the last paint drew, if any.
    pub(crate) fn drawn_frame(&self) -> Option<&Arc<RenderImage>> {
        self.frames.drawn.as_ref()
    }

    /// Takes this state's cap and upload allowance from the shared budget,
    /// so that every window's pages together stay inside it.
    #[must_use]
    pub fn budgeted(mut self, shared: &SharedAtlas) -> Self {
        self.enrol(shared);
        self
    }

    fn enrol(&mut self, shared: &SharedAtlas) {
        self.membership = Some(shared.enrol(self.window));
    }

    /// Starts keeping a report per frame and the exposure latency of every
    /// detail tile, for probes and tests; drain them with
    /// [`Self::take_frames`] and [`Self::take_latencies`].
    pub fn record(&mut self) {
        self.recording.get_or_insert_with(Recording::default);
    }

    /// Marks the frame and page this state paints from now on.
    pub fn tag(&mut self, tag: PageTag) {
        self.tag = Some(tag);
    }

    /// Drops every sprite this state put in the window's atlas, as when the
    /// page closes.
    pub fn release(&mut self, window: &mut Window) {
        self.frames.clear(window);
        for (key, image) in self.images.drain() {
            self.residency.remove(&key);
            window
                .drop_image(image.image.clone())
                .expect("dropping an atlas image cannot fail");
        }
        // A released page holds nothing and takes no part of the cap until it
        // paints again.
        if let Some(membership) = &self.membership {
            membership
                .shared
                .budget
                .borrow_mut()
                .leave(membership.holder);
        }
    }

    /// How many sprites this state holds in its window's atlas.
    #[cfg(test)]
    pub(crate) fn resident_images(&self) -> usize {
        self.images.len()
    }

    /// Counts the open clock from `opened`, such as when its reader started.
    #[must_use]
    pub const fn opened_at(mut self, opened: Instant) -> Self {
        self.opened = opened;
        self
    }

    /// Restarts the open clock, as when a new page is shown.
    pub fn reopen(&mut self) {
        self.opened = Instant::now();
        self.first_preview = None;
        self.first_complete = None;
        if let Some(recording) = &mut self.recording {
            recording.exposed.clear();
        }
    }

    /// Time from open to the first frame with every visible tile covered by
    /// detail or a fallback.
    #[must_use]
    pub const fn first_preview(&self) -> Option<Duration> {
        self.first_preview
    }

    /// Time from open to the first frame with all visible detail drawn.
    #[must_use]
    pub const fn first_complete(&self) -> Option<Duration> {
        self.first_complete
    }

    /// The bytes the shared budget currently lets this state keep, if it
    /// draws from one.
    #[must_use]
    pub fn share_bytes(&self) -> Option<u64> {
        self.membership
            .as_ref()
            .map(|membership| membership.shared.budget.borrow().share(membership.holder))
    }

    /// Whether this window's atlas holds the sprite of `key`.
    #[must_use]
    pub fn holds(&self, key: TileKey) -> bool {
        self.images.contains_key(&key)
    }

    /// Bytes this window's atlas holds for the page: its sprites and any
    /// animation frames.
    #[must_use]
    pub const fn atlas_bytes(&self) -> u64 {
        self.residency.used_bytes() + self.frames.bytes
    }

    /// Takes everything recorded since the last call; an atlas that is not
    /// recording reports nothing.
    pub fn take_report(&mut self) -> AtlasReport {
        self.recording
            .as_mut()
            .map(|recording| AtlasReport {
                frames: std::mem::take(&mut recording.frames),
                latencies: std::mem::take(&mut recording.latencies),
                milestones: std::mem::take(&mut recording.milestones),
            })
            .unwrap_or_default()
    }

    /// Takes the frame reports gathered since the last call.
    pub fn take_frames(&mut self) -> Vec<FrameReport> {
        std::mem::take(&mut self.recording.as_mut().expect("record was called").frames)
    }

    /// Takes the exposure-to-detail latencies gathered since the last call.
    pub fn take_latencies(&mut self) -> Vec<Duration> {
        std::mem::take(
            &mut self
                .recording
                .as_mut()
                .expect("record was called")
                .latencies,
        )
    }
}

/// What one paint of the page did.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FrameReport {
    /// When the paint started.
    pub at: Instant,
    /// CPU time spent planning and painting the page.
    pub paint: Duration,
    /// Selected detail level.
    pub level: u8,
    /// Sprites painted.
    pub draws: usize,
    /// New atlas uploads.
    pub uploads: u32,
    /// Bytes of new atlas uploads.
    pub upload_bytes: u64,
    /// Uploads refused by the per-frame cap.
    pub deferred: u32,
    /// Bytes of new uploads this paint was allowed to start.
    pub allowance: u64,
    /// Sprites dropped from the atlas.
    pub evicted: usize,
    /// Visible detail tiles not drawn at the selected level.
    pub missing_detail: usize,
    /// Visible detail tiles with nothing drawn at all.
    pub uncovered_detail: usize,
    /// Atlas bytes after the frame.
    pub atlas_bytes: u64,
    /// Device pixels the frame's sprite draws ask the GPU to rasterise. GPUI
    /// clips in the fragment shader, so this, not the visible area, is what
    /// a slow GPU pays for.
    pub raster_pixels: u64,
    /// The frame and page the paint belongs to, if the reader tagged it.
    pub tag: Option<PageTag>,
    /// The long edge of the coarsest pyramid level the paint drew from, or
    /// 0 when it drew nothing.
    pub source_edge: u32,
    /// That level's pixels per device pixel: below 1, they are magnified.
    pub source_per_device: f64,
}

/// Paints one page through a window's atlas.
pub struct PageElement {
    model: Entity<PageModel>,
    atlas: Rc<RefCell<AtlasState>>,
    projection: Projection,
    /// Draws only what the model already holds, asking for no more tiles.
    retired: bool,
}

enum Projection {
    Camera(Camera),
    Positioned { view: View, pixel_exact: bool },
}

impl PageElement {
    /// Creates the element for one frame.
    #[must_use]
    pub const fn new(
        model: Entity<PageModel>,
        atlas: Rc<RefCell<AtlasState>>,
        camera: Camera,
    ) -> Self {
        Self {
            model,
            atlas,
            projection: Projection::Camera(camera),
            retired: false,
        }
    }

    pub(crate) const fn positioned(
        model: Entity<PageModel>,
        atlas: Rc<RefCell<AtlasState>>,
        view: View,
        pixel_exact: bool,
    ) -> Self {
        Self {
            model,
            atlas,
            projection: Projection::Positioned { view, pixel_exact },
            retired: false,
        }
    }

    /// Draws a page that is leaving the screen: from the sprites its model
    /// holds, without asking for tiles it never drew.
    #[must_use]
    pub(crate) const fn retired(mut self) -> Self {
        self.retired = true;
        self
    }
}

impl IntoElement for PageElement {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for PageElement {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut style = Style::default();
        if matches!(self.projection, Projection::Positioned { .. }) {
            style.position = Position::Absolute;
        }
        style.size.width = relative(1.).into();
        style.size.height = relative(1.).into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        _window: &mut Window,
        _cx: &mut App,
    ) -> Self::PrepaintState {
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        _prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let started = Instant::now();
        let retired = self.retired;
        let scale = f64::from(window.scale_factor());
        let mut atlas = self.atlas.borrow_mut();
        let state = &mut *atlas;
        let model = self.model.read(cx);
        let settings = model.settings();
        let (view, pixel_exact) = match self.projection {
            Projection::Camera(camera) => (
                camera.view_with_aspect(device_rect(bounds, scale), settings.pixel_aspect),
                false,
            ),
            Projection::Positioned { view, pixel_exact } => (view, pixel_exact),
        };
        let viewport = view.viewport;
        let pyramid = model.source().pyramid().clone();
        // Enrolling is idempotent: a page that was released while another view
        // covered it takes its place in the budget again when it paints.
        let allowance = state.membership.as_ref().map(|membership| {
            let shared = &membership.shared;
            let mut budget = shared.budget.borrow_mut();
            budget.enrol(membership.holder, state.window);
            let allowance = budget.begin_upload(membership.holder, shared.start.elapsed());
            state
                .residency
                .set_budget_bytes(budget.share(membership.holder));
            (allowance, budget.share(membership.holder))
        });
        let selected = if pixel_exact {
            // These level-0 rasters already match the device grid. Hysteresis
            // must not keep a coarser level after switching out of fit.
            0
        } else {
            pyramid.select_level(view.source_per_device(), state.level, settings.hysteresis)
        };
        // Under a shared cap, a frame never draws more tiles than its share
        // holds: eviction cannot touch what the frame uses. A page at its
        // native size has one level to draw and is not clamped; its tiles
        // still count against the share, and eviction takes the rest.
        let level = match allowance {
            Some((_, share)) if !pixel_exact => {
                let visible = view.visible_source(&pyramid.bounds());
                lt_core::atlas_budget::level_within_share(
                    &pyramid,
                    &visible,
                    selected,
                    share,
                    state.clamped,
                )
            }
            _ => selected,
        };
        state.clamped = (level > selected).then_some(level);
        // Quality hysteresis follows the level the view asks for, not the one
        // a share allows.
        state.level = Some(selected);
        let view = if settings.snap_to_tiles && !pixel_exact {
            view.snapped_to_tiles(&pyramid, level)
                .expect("the page view never rotates")
        } else {
            view
        };
        if let Some((allowance, _)) = allowance {
            state.meter.set_limit_bytes(allowance);
        }
        state.residency.begin_frame();
        state.meter.begin_frame();
        let mut uploads = 0;
        let mut upload_bytes = 0;

        // An animation frame, once in the atlas, is the page: it is drawn in
        // place of the sprites, which stay for when the animation stops.
        if let (Some(frame), uploaded) = state.frames.choose(&mut state.meter, window) {
            let page = view.source_to_device.map_rect_bounds(&pyramid.bounds());
            let mask = ContentMask {
                bounds: mask_bounds(viewport, scale),
            };
            window.with_content_mask(Some(mask), |window| {
                window
                    .paint_image(
                        logical_bounds(page, scale),
                        logical_bounds(page, scale),
                        Corners::default(),
                        frame,
                        0,
                        false,
                    )
                    .expect("frame 0 of an animation frame exists");
            });
            let shown = page.intersect(&viewport);
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            // A visible area, far below 2^64.
            let raster_pixels = (shown.width() * shown.height()).round() as u64;
            let report = FrameReport {
                at: started,
                paint: started.elapsed(),
                level: 0,
                draws: 1,
                uploads: u32::from(uploaded > 0),
                upload_bytes: uploaded,
                deferred: state.meter.deferred(),
                allowance: state.meter.limit_bytes(),
                evicted: 0,
                missing_detail: 0,
                uncovered_detail: 0,
                atlas_bytes: state.atlas_bytes(),
                raster_pixels,
                tag: state.tag,
                source_edge: pyramid.width().max(pyramid.height()),
                source_per_device: view.source_per_device(),
            };
            if let Some(recording) = &mut state.recording {
                recording.frames.push(report);
            }
            if let Some(membership) = &state.membership {
                let mut budget = membership.shared.budget.borrow_mut();
                budget.report(membership.holder, state.atlas_bytes());
                budget.spent_upload(uploaded);
                let peak = &membership.shared.tracked_peak;
                peak.set(peak.get().max(budget.tracked_bytes()));
            }
            let window_id = state.window;
            let needs_frame = state.meter.deferred() > 0;
            drop(atlas);
            // The animation's frames come from its own session; the page asks
            // for no tiles while they show.
            if !retired {
                self.model
                    .update(cx, |model, cx| model.set_demand(window_id, Vec::new(), cx));
            }
            if needs_frame {
                window.request_animation_frame();
            }
            return;
        }

        // The top level is one tile that can stand in for any gap, so keep
        // it in this window's atlas even while nothing draws it: painting
        // under an empty content mask uploads a sprite and draws nothing
        // (gpui-pre 0.3.12 `paint_image`, then `Scene::insert_primitive`).
        let top = pyramid
            .tiles_covering(pyramid.top_level(), &pyramid.bounds())
            .iter()
            .next()
            .expect("the top level is one tile");
        if state.images.contains_key(&top) {
            state.residency.touch(&top);
        } else if let Some(image) = model.sprites.get(&top) {
            let bytes = image_bytes(image);
            if state.meter.admit(bytes) {
                let empty = ContentMask {
                    bounds: Bounds::default(),
                };
                let somewhere = logical_bounds(Rect::from_size(1.0, 1.0), scale);
                window.with_content_mask(Some(empty), |window| {
                    window
                        .paint_image(
                            somewhere,
                            somewhere,
                            Corners::default(),
                            image.image.clone(),
                            0,
                            false,
                        )
                        .expect("frame 0 of a sprite exists");
                });
                state.residency.insert(top, bytes);
                state.images.insert(top, image.clone());
                uploads += 1;
                upload_bytes += bytes;
            }
        }

        // Pass 1 assumes every cached sprite is drawable, to rank uploads.
        let cached = |key: TileKey| state.images.contains_key(&key) || model.sprite(key).is_some();
        let optimistic = plan_frame(&pyramid, &view, level, settings.plan, cached)
            .expect("the page camera never rotates");
        let mut admitted = HashMap::new();
        for group in upload_groups(&optimistic, viewport) {
            // A fallback range draws only when all of it is drawable, so it is
            // admitted whole or not at all.
            let fresh: Vec<_> = group
                .into_iter()
                .filter(|key| !state.images.contains_key(key) && !admitted.contains_key(key))
                .collect::<std::collections::BTreeSet<_>>()
                .into_iter()
                .map(|key| {
                    (
                        key,
                        model
                            .sprites
                            .get(&key)
                            .expect("pass 1 drew only cached sprites")
                            .clone(),
                    )
                })
                .collect();
            if fresh.is_empty() {
                continue;
            }
            if state
                .meter
                .admit(fresh.iter().map(|(_, image)| image_bytes(image)).sum())
            {
                admitted.extend(fresh);
            }
        }

        // Pass 2 plans with what is in the atlas or admitted this frame.
        let drawable =
            |key: TileKey| state.images.contains_key(&key) || admitted.contains_key(&key);
        let plan = plan_frame(&pyramid, &view, level, settings.plan, drawable)
            .expect("the page camera never rotates");
        let mut used = Vec::with_capacity(plan.draws.len());
        let mut raster_pixels = 0.0_f64;
        let sprite_edge = pyramid.grid().sprite_edge();
        for draw in &plan.draws {
            let image = if let Some(image) = state.images.get(&draw.key) {
                state.residency.touch(&draw.key);
                image.clone()
            } else {
                let image = admitted
                    .remove(&draw.key)
                    .expect("pass 2 drew only drawable sprites");
                let bytes = image_bytes(&image);
                state.residency.insert(draw.key, bytes);
                state.images.insert(draw.key, image.clone());
                uploads += 1;
                upload_bytes += bytes;
                image
            };
            used.push(draw.key);
            let mask = ContentMask {
                bounds: mask_bounds(draw.clip.intersect(&viewport), scale),
            };
            // A stand-in rasterises only the part of its sprite the mask lets
            // through; see `TileDraw::raster_bounds`.
            let painted = match draw.layer {
                Layer::Fallback { .. } => draw.raster_bounds(sprite_edge).unwrap_or(draw.interior),
                Layer::Detail => draw.interior,
            };
            raster_pixels += painted.width() * painted.height();
            window.with_content_mask(Some(mask), |window| {
                window
                    .paint_image(
                        logical_bounds(painted, scale),
                        logical_bounds(draw.sprite, scale),
                        Corners::default(),
                        image.image,
                        0,
                        false,
                    )
                    .expect("frame 0 of a sprite exists");
            });
        }
        let mut evicted = 0;
        for key in state.residency.reclaim() {
            let image = state
                .images
                .remove(&key)
                .expect("residency mirrors the image map");
            window
                .drop_image(image.image.clone())
                .expect("dropping an atlas image cannot fail");
            evicted += 1;
        }
        let mut wanted = plan.wanted.clone();
        if model.scheduled.is_some() {
            let visible = view.visible_source(&pyramid.bounds());
            wanted.retain(|&key| {
                key == top || !pyramid.tile_source_rect(key).intersect(&visible).is_empty()
            });
        }
        let keep = model.scheduled.as_ref().map(|_| {
            let keep: HashSet<_> = used.iter().chain(&wanted).copied().chain([top]).collect();
            state.images.retain(|key, image| {
                if keep.contains(key) {
                    true
                } else {
                    state.residency.remove(key);
                    window
                        .drop_image(image.image.clone())
                        .expect("dropping an atlas image cannot fail");
                    evicted += 1;
                    false
                }
            });
            keep
        });
        let now = Instant::now();
        if let Some(recording) = &mut state.recording {
            track_exposure(recording, &plan, now);
        }
        if state.first_preview.is_none() && plan.uncovered_detail == 0 {
            let since = now - state.opened;
            state.first_preview = Some(since);
            if let Some(recording) = &mut state.recording {
                recording.milestones.push(Milestone::Preview(since));
            }
        }
        if state.first_complete.is_none() && plan.is_complete() {
            let since = now - state.opened;
            state.first_complete = Some(since);
            if let Some(recording) = &mut state.recording {
                recording.milestones.push(Milestone::Complete(since));
            }
        }
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        // A sum of non-negative areas, far below 2^64.
        let raster_pixels = raster_pixels.round() as u64;
        // A frame is only as sharp as its coarsest draw: a stand-in from a
        // seed tile is not the preview, nor a clamped level the detail.
        let (source_edge, source_per_device) = plan
            .draws
            .iter()
            .map(|draw| draw.key.level)
            .max()
            .map_or((0, 0.0), |level| {
                let size = pyramid.level(level);
                (
                    size.width.max(size.height),
                    view.source_per_device() / pyramid.level_scale(level),
                )
            });
        let report = FrameReport {
            at: started,
            paint: started.elapsed(),
            level,
            draws: plan.draws.len(),
            uploads,
            upload_bytes,
            deferred: state.meter.deferred(),
            allowance: state.meter.limit_bytes(),
            evicted,
            missing_detail: plan.missing.len(),
            uncovered_detail: plan.uncovered_detail,
            atlas_bytes: state.atlas_bytes(),
            raster_pixels,
            tag: state.tag,
            source_edge,
            source_per_device,
        };
        if let Some(recording) = &mut state.recording {
            recording.frames.push(report);
        }
        let window_id = state.window;
        let needs_frame = state.meter.deferred() > 0;
        if let Some(membership) = &state.membership {
            let mut budget = membership.shared.budget.borrow_mut();
            budget.report(membership.holder, state.atlas_bytes());
            budget.spent_upload(upload_bytes);
            let peak = &membership.shared.tracked_peak;
            peak.set(peak.get().max(budget.tracked_bytes()));
        }
        drop(atlas);
        self.model.update(cx, |model, cx| {
            if let Some(keep) = keep {
                model.retain_view(&keep);
            }
            model.touch(used);
            if !retired {
                model.set_demand(window_id, wanted, cx);
            }
        });
        if needs_frame {
            window.request_animation_frame();
        }
    }
}

/// Upload groups in priority order: each gap's fallback range first (cheap
/// coverage, admitted as a unit), then single detail tiles from the viewport
/// centre out.
fn upload_groups(plan: &FramePlan, viewport: Rect) -> Vec<Vec<TileKey>> {
    let centre = viewport.center();
    let mut fallbacks: Vec<(TileKey, Vec<TileKey>)> = Vec::new();
    for draw in &plan.draws {
        if let Layer::Fallback { stands_in_for } = draw.layer {
            match fallbacks.last_mut() {
                Some((gap, range)) if *gap == stands_in_for => range.push(draw.key),
                _ => fallbacks.push((stands_in_for, vec![draw.key])),
            }
        }
    }
    let mut detail: Vec<_> = plan
        .draws
        .iter()
        .filter(|d| d.layer == Layer::Detail)
        .collect();
    detail.sort_by(|a, b| {
        let da =
            (a.interior.center().x - centre.x).powi(2) + (a.interior.center().y - centre.y).powi(2);
        let db =
            (b.interior.center().x - centre.x).powi(2) + (b.interior.center().y - centre.y).powi(2);
        da.total_cmp(&db).then(a.key.cmp(&b.key))
    });
    fallbacks
        .into_iter()
        .map(|(_, range)| range)
        .chain(detail.into_iter().map(|d| vec![d.key]))
        .collect()
}

fn track_exposure(recording: &mut Recording, plan: &FramePlan, now: Instant) {
    let drawn: HashSet<TileKey> = plan
        .draws
        .iter()
        .filter(|d| d.layer == Layer::Detail)
        .map(|d| d.key)
        .collect();
    for key in &drawn {
        if let Some(since) = recording.exposed.remove(key) {
            recording.latencies.push(now - since);
        }
    }
    let missing: HashSet<TileKey> = plan.missing.iter().copied().collect();
    // A tile that left the viewport before arriving is no longer exposed.
    recording.exposed.retain(|key, _| missing.contains(key));
    for key in missing {
        recording.exposed.entry(key).or_insert(now);
    }
}

fn device_rect(bounds: Bounds<Pixels>, scale: f64) -> Rect {
    let to_device = |v: Pixels| f64::from(f32::from(v)) * scale;
    Rect::new(
        to_device(bounds.origin.x),
        to_device(bounds.origin.y),
        to_device(bounds.origin.x + bounds.size.width),
        to_device(bounds.origin.y + bounds.size.height),
    )
    .round_edges()
}

#[allow(clippy::cast_possible_truncation)] // GPUI positions are f32 logical pixels.
pub(crate) fn logical_bounds(rect: Rect, scale: f64) -> Bounds<Pixels> {
    let to_logical = |v: f64| px((v / scale) as f32);
    Bounds::from_corners(
        point(to_logical(rect.min.x), to_logical(rect.min.y)),
        point(to_logical(rect.max.x), to_logical(rect.max.y)),
    )
}

/// GPUI floors and ceils `logical * scale` in f32 for content masks
/// (`gpui-pre` 0.3.12 `cover_bounds`), so a device edge converted to logical
/// pixels can land a hair past the integer and grow the mask by a pixel.
/// Pulling each edge in by a fraction of a pixel, far above f32 error and far
/// below a pixel, makes the mask round back to exactly `rect`.
const MASK_INSET: f64 = 1.0 / 64.0;

/// Logical bounds of a device-pixel mask that GPUI rounds back to exactly
/// `rect`.
pub(crate) fn mask_bounds(rect: Rect, scale: f64) -> Bounds<Pixels> {
    logical_bounds(rect.inflate(-MASK_INSET), scale)
}

/// A window's view of one page over a solid background.
pub struct PageView {
    model: Entity<PageModel>,
    atlas: Rc<RefCell<AtlasState>>,
    camera: Camera,
    background: Rgba,
}

impl PageView {
    /// Creates a view that repaints whenever the model gains sprites.
    pub fn new(
        model: Entity<PageModel>,
        window: u64,
        camera: Camera,
        background: Rgba,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.observe(&model, |_, _, cx| cx.notify()).detach();
        let settings = model.read(cx).settings();
        Self {
            model,
            atlas: Rc::new(RefCell::new(AtlasState::new(window, settings))),
            camera,
            background,
        }
    }

    /// Draws this view's page under the process's shared atlas budget.
    #[must_use]
    pub fn budgeted(self, shared: &SharedAtlas) -> Self {
        self.atlas.borrow_mut().enrol(shared);
        self
    }

    /// The window's atlas state, for reading its reports.
    #[must_use]
    pub fn atlas(&self) -> Rc<RefCell<AtlasState>> {
        self.atlas.clone()
    }

    /// The current camera.
    #[must_use]
    pub const fn camera(&self) -> Camera {
        self.camera
    }

    /// Moves the camera; the caller notifies the view.
    pub fn set_camera(&mut self, camera: Camera) {
        self.camera = camera;
    }
}

impl Render for PageView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .bg(self.background)
            .child(PageElement::new(
                self.model.clone(),
                self.atlas.clone(),
                self.camera,
            ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn physical_pixel_width_scales_the_page_about_its_centre() {
        let viewport = Rect::from_size(64.0, 32.0);
        let camera = Camera {
            center: Point::new(8.0, 4.0),
            device_per_source: 2.0,
        };
        let image = Rect::from_size(16.0, 8.0);
        let view = camera.view_with_aspect(viewport, 2.0);
        assert_eq!(
            view.source_to_device.map_rect_bounds(&image),
            Rect::new(0.0, 8.0, 64.0, 24.0)
        );
    }

    /// GPUI's `cover_bounds` arithmetic: floor the near edge and ceil the far
    /// edge of `logical * scale`, in f32.
    fn covered(bounds: Bounds<Pixels>, scale: f32) -> (f32, f32, f32, f32) {
        (
            (f32::from(bounds.left()) * scale).floor(),
            (f32::from(bounds.top()) * scale).floor(),
            (f32::from(bounds.right()) * scale).ceil(),
            (f32::from(bounds.bottom()) * scale).ceil(),
        )
    }

    #[test]
    fn masks_round_back_to_their_device_rectangle_at_fractional_scales() {
        for scale in [1.1f32, 1.25, 1.5, 1.75, 2.0, 2.25] {
            for edge in (0..3840u16).step_by(7) {
                let (lo, hi) = (f64::from(edge), f64::from(edge) + 211.0);
                let device = Rect::new(lo, lo, hi, hi);
                let bounds = mask_bounds(device, f64::from(scale));
                let (lo, hi) = (f32::from(edge), f32::from(edge) + 211.0);
                assert_eq!(
                    covered(bounds, scale),
                    (lo, lo, hi, hi),
                    "scale {scale}, edge {edge}"
                );
            }
        }
    }

    #[test]
    fn fallback_ranges_upload_as_groups_before_centre_out_detail() {
        use lt_core::frame::TileDraw;
        let key = |level, col, row| TileKey { level, col, row };
        let at = |x: f64| Rect::new(x, 0.0, x + 10.0, 10.0);
        let fallback = |k, gap, x| TileDraw {
            key: k,
            layer: Layer::Fallback { stands_in_for: gap },
            interior: at(x),
            sprite: at(x),
            clip: at(x),
        };
        let detail = |k, x| TileDraw {
            key: k,
            layer: Layer::Detail,
            interior: at(x),
            sprite: at(x),
            clip: at(x),
        };
        let plan = FramePlan {
            draws: vec![
                fallback(key(0, 0, 0), key(1, 0, 0), 0.0),
                fallback(key(0, 1, 0), key(1, 0, 0), 0.0),
                fallback(key(2, 0, 0), key(1, 1, 0), 10.0),
                detail(key(1, 5, 0), 90.0),
                detail(key(1, 2, 0), 40.0),
            ],
            ..FramePlan::default()
        };
        let groups = upload_groups(&plan, Rect::new(0.0, 0.0, 100.0, 10.0));
        assert_eq!(
            groups,
            [
                vec![key(0, 0, 0), key(0, 1, 0)],
                vec![key(2, 0, 0)],
                vec![key(1, 2, 0)],
                vec![key(1, 5, 0)],
            ]
        );
    }

    #[test]
    fn unadjusted_masks_leak_a_pixel_at_some_scales() {
        let leaks = (0..3840u16)
            .filter(|&edge| {
                let (lo, hi) = (f64::from(edge), f64::from(edge) + 211.0);
                let (_, _, right, _) =
                    covered(logical_bounds(Rect::new(lo, lo, hi, hi), 1.75), 1.75);
                right > f32::from(edge) + 211.0
            })
            .count();
        assert!(
            leaks > 0,
            "GPUI's rounding no longer leaks; MASK_INSET may be unnecessary"
        );
    }
}

#[cfg(test)]
mod scheduled_tests {
    use super::AtlasReport;
    use super::*;
    use crate::reader::{DecodeKey, Quality, decode::DecodeService};
    use gpui_kit::{HeadlessAppContext, NoopTextSystem, size};
    use lt_core::atlas_budget::AtlasLimits;
    use lt_core::{
        locator::{FileStamp, RootLocator},
        pyramid::{Pyramid, TileGrid},
    };
    use lt_raster::source::{Pattern, TestCard};
    use lt_sched::still::Limits;

    #[test]
    fn a_failed_tile_does_not_stall_later_visible_tiles() {
        use lt_raster::image::Bgra8Image;
        use std::sync::atomic::AtomicBool;

        struct Source(Pyramid);
        impl SpriteSource for Source {
            fn pyramid(&self) -> &Pyramid {
                &self.0
            }

            fn sprite(&self, _: TileKey) -> Bgra8Image {
                Bgra8Image::filled(512, 512, [0, 0, 0, 255])
            }

            fn decode_sprite(
                &self,
                key: TileKey,
                _: &Arc<AtomicBool>,
            ) -> Result<Bgra8Image, String> {
                if key.col == 0 {
                    Err("source failure".into())
                } else {
                    Ok(self.sprite(key))
                }
            }
        }
        let fail = TileKey {
            level: 0,
            col: 0,
            row: 0,
        };
        let good = TileKey { col: 1, ..fail };
        let mut cx = HeadlessAppContext::new(Arc::new(NoopTextSystem::new()));
        let model = cx.update(|cx| {
            let service = DecodeService::shared(cx, Limits::default());
            let client = service.tiles(DecodeKey {
                source: RootLocator {
                    path: "virtual tiles".into(),
                    stamp: FileStamp {
                        id: None,
                        size: 0,
                        links: None,
                        modified: None,
                        changed: None,
                    },
                },
                member: None,
                provider: "test@1".into(),
                name: "failed tile".into(),
                quality: Quality::Detail,
            });
            cx.new(|cx| {
                let source = Arc::new(Source(Pyramid::new(1020, 510, TileGrid::DEFAULT)));
                let top = TileKey {
                    level: source.pyramid().top_level(),
                    ..fail
                };
                let image = Arc::new(render_image(source.sprite(top)));
                let mut model = PageModel::new(
                    source,
                    PageSettings {
                        max_in_flight: 1,
                        ..PageSettings::default()
                    },
                );
                model.install_tiles(top, image, client);
                model.set_demand(0, vec![fail, good], cx);
                model
            })
        });
        cx.run_until_parked();
        let result = cx.update(|cx| {
            let model = model.read(cx);
            (
                model.failed.contains(&fail),
                model.sprite(good).is_some(),
                model.in_flight(),
            )
        });
        assert_eq!(result, (true, true, 0));
    }

    #[test]
    fn changing_the_viewport_releases_offscreen_shared_tile_pins() {
        let mut cx = HeadlessAppContext::new(Arc::new(NoopTextSystem::new()));
        let limits = Limits {
            decoded: 32 << 20,
            prefetch: 0,
            ..Limits::default()
        };
        let pyramid = Pyramid::new(24_000, 16_000, TileGrid::DEFAULT);
        let top = TileKey {
            level: pyramid.top_level(),
            col: 0,
            row: 0,
        };
        let source = Arc::new(TestCard::new(pyramid, Pattern::Scene, Duration::ZERO));
        let initial = Camera {
            center: Point::new(1000.0, 1000.0),
            device_per_source: 1.0,
        };
        let window = cx
            .open_window(size(px(300.0), px(300.0)), |_, cx| {
                let tile_service = DecodeService::shared(cx, limits);
                let client = tile_service.tiles(DecodeKey {
                    source: RootLocator {
                        path: "virtual tiles".into(),
                        stamp: FileStamp {
                            id: None,
                            size: 0,
                            links: None,
                            modified: None,
                            changed: None,
                        },
                    },
                    member: None,
                    provider: "test@1".into(),
                    name: "tile test".into(),
                    quality: Quality::Detail,
                });
                let model = cx.new(|_| {
                    let seed = Arc::new(render_image(source.sprite(top)));
                    let mut model = PageModel::new(source, PageSettings::default());
                    model.install_tiles(top, seed, client);
                    model
                });
                cx.new(|cx| PageView::new(model, 0, initial, gpui_kit::black().into(), cx))
            })
            .unwrap();
        window
            .read_with(&cx, |view, _| view.atlas().borrow_mut().record())
            .unwrap();
        // The first paint has only the seed: it reports the seed's level, not
        // level 0, so no probe takes a stand-in for the page.
        cx.update_window(window.into(), |_, window, cx| window.draw(cx).clear(cx))
            .unwrap();
        let seeded = window
            .read_with(&cx, |view, _| {
                view.atlas().borrow_mut().take_frames().pop().unwrap()
            })
            .unwrap();
        let level = pyramid_top(24_000, 16_000);
        assert!(seeded.missing_detail > 0);
        assert_eq!(seeded.source_edge, level.width.max(level.height));
        assert!(seeded.source_per_device < 0.1, "{seeded:?}");

        for index in 0..40 {
            let centre = Point::new(
                1000.0 + f64::from(index % 20) * 1000.0,
                1000.0 + f64::from(index / 20) * 1000.0,
            );
            window
                .update(&mut cx, |view, _, cx| {
                    view.set_camera(Camera {
                        center: centre,
                        device_per_source: 1.0,
                    });
                    cx.notify();
                })
                .unwrap();
            for _ in 0..4 {
                cx.update_window(window.into(), |_, window, cx| window.draw(cx).clear(cx))
                    .unwrap();
                cx.run_until_parked();
            }
            let report = window
                .read_with(&cx, |view, _| {
                    view.atlas().borrow_mut().take_frames().pop().unwrap()
                })
                .unwrap();
            assert_eq!(
                report.missing_detail, 0,
                "view failed to refine after move {index}"
            );
            assert!((report.source_per_device - 1.0).abs() < 1e-6, "{report:?}");
            assert!(report.atlas_bytes < 32 << 20);
        }
    }

    fn pyramid_top(width: u32, height: u32) -> lt_core::pyramid::Level {
        let pyramid = Pyramid::new(width, height, TileGrid::DEFAULT);
        pyramid.level(pyramid.top_level())
    }

    /// One budgeted page in one headless window; `draw` runs the frames.
    struct Budgeted {
        cx: HeadlessAppContext,
        window: gpui_kit::WindowHandle<PageView>,
        shared: SharedAtlas,
        top: TileKey,
    }

    impl Budgeted {
        fn new(limits: AtlasLimits, page: u32, camera: Camera) -> Self {
            Self::sized(limits, page, camera, 300.0)
        }

        fn sized(limits: AtlasLimits, page: u32, camera: Camera, edge: f32) -> Self {
            Self::with_settings(limits, PageSettings::default(), page, camera, edge)
        }

        fn with_settings(
            limits: AtlasLimits,
            settings: PageSettings,
            page: u32,
            camera: Camera,
            edge: f32,
        ) -> Self {
            let mut cx = HeadlessAppContext::new(Arc::new(NoopTextSystem::new()));
            let pyramid = Pyramid::new(page, page, TileGrid::DEFAULT);
            let top = TileKey {
                level: pyramid.top_level(),
                col: 0,
                row: 0,
            };
            let source = Arc::new(TestCard::new(pyramid, Pattern::Scene, Duration::ZERO));
            let shared = cx.update(|cx| SharedAtlas::shared(cx, limits));
            let window = cx
                .open_window(size(px(edge), px(edge)), |_, cx| {
                    let model = cx.new(|_| PageModel::new(source, settings));
                    let shared = shared.clone();
                    cx.new(|cx| {
                        PageView::new(model, 0, camera, gpui_kit::black().into(), cx)
                            .budgeted(&shared)
                    })
                })
                .unwrap();
            window
                .read_with(&cx, |view, _| view.atlas().borrow_mut().record())
                .unwrap();
            Self {
                cx,
                window,
                shared,
                top,
            }
        }

        fn draw(&mut self, frames: usize) {
            for _ in 0..frames {
                self.cx.run_until_parked();
                self.cx
                    .update_window(self.window.into(), |_, window, cx| {
                        window.draw(cx).clear(cx)
                    })
                    .unwrap();
            }
        }

        fn look(&mut self, camera: Camera) {
            self.window
                .update(&mut self.cx, |view, _, cx| {
                    view.set_camera(camera);
                    cx.notify();
                })
                .unwrap();
        }

        fn report(&mut self) -> AtlasReport {
            self.window
                .read_with(&self.cx, |view, _| view.atlas().borrow_mut().take_report())
                .unwrap()
        }

        /// The model's cached and retained sprite bytes.
        fn model_bytes(&self) -> (u64, u64) {
            self.window
                .read_with(&self.cx, |view, cx| {
                    let model = view.model.read(cx);
                    (model.cached_bytes(), model.retained_bytes())
                })
                .unwrap()
        }

        fn holds_top(&self) -> bool {
            self.window
                .read_with(&self.cx, |view, _| view.atlas().borrow().holds(self.top))
                .unwrap()
        }
    }

    fn camera_at(x: f64, y: f64) -> Camera {
        Camera {
            center: Point::new(x, y),
            device_per_source: 1.0,
        }
    }

    #[test]
    fn the_shared_budget_paces_uploads_holds_its_cap_and_empties_on_release() {
        let limits = AtlasLimits {
            tracked_bytes: 8 << 20,
            upload_bytes_per_frame: 2 << 20,
        };
        let mut page = Budgeted::new(limits, 2040, camera_at(1020.0, 1020.0));
        page.draw(40);
        let report = page.report();
        assert!(
            report
                .frames
                .iter()
                .all(|frame| frame.allowance >= limits.upload_bytes_per_frame),
            "a lone page always gets at least one frame's allowance"
        );
        assert!(
            report
                .frames
                .iter()
                .all(|frame| frame.allowance <= 4 * limits.upload_bytes_per_frame
                    && frame.upload_bytes <= frame.allowance.max(TileGrid::DEFAULT.sprite_bytes())),
            "no paint uploads past its allowance, which never passes the four-frame ceiling"
        );
        assert!(report.frames.iter().any(|frame| frame.uploads > 0));
        assert_eq!(report.frames.last().unwrap().missing_detail, 0);
        assert!(page.holds_top(), "the top tile is pinned");
        assert!(page.shared.tracked_bytes() <= limits.tracked_bytes);
        let Budgeted {
            mut cx,
            window,
            shared,
            ..
        } = page;
        window
            .update(&mut cx, |view, window, _| {
                view.atlas().borrow_mut().release(window)
            })
            .unwrap();
        assert_eq!(shared.tracked_bytes(), 0, "a released page holds nothing");
        // It takes its place again when it paints.
        cx.update_window(window.into(), |_, window, cx| window.draw(cx).clear(cx))
            .unwrap();
        assert!(shared.tracked_bytes() > 0);
    }

    #[test]
    fn atlas_sprites_keep_their_cpu_bytes_after_the_cache_lets_them_go() {
        // GPUI 0.3.12 frees an image's CPU bytes only with its last `Arc`
        // (#156), so what a window's atlas holds stays in RAM after the CPU
        // cache, here two sprites, has let it go.
        let limits = AtlasLimits {
            tracked_bytes: 64 << 20,
            upload_bytes_per_frame: 32 << 20,
        };
        let settings = PageSettings {
            cpu_bytes: 2 * TileGrid::DEFAULT.sprite_bytes(),
            ..PageSettings::default()
        };
        let mut page =
            Budgeted::with_settings(limits, settings, 2040, camera_at(400.0, 400.0), 300.0);
        page.draw(20);
        page.look(camera_at(1640.0, 1640.0));
        page.draw(20);
        assert_eq!(page.report().frames.last().unwrap().missing_detail, 0);
        let (cached, retained) = page.model_bytes();
        let atlas = page.shared.tracked_bytes();
        assert!(
            atlas > cached,
            "the atlas holds sprites the cache let go: {atlas} > {cached}"
        );
        assert!(
            retained >= atlas && retained > cached,
            "each of them keeps its bytes: {retained} ≥ {atlas}"
        );
        assert!(retained <= cached + atlas, "nothing else holds sprites");
        let Budgeted { mut cx, window, .. } = page;
        let (cached, retained) = window
            .update(&mut cx, |view, window, cx| {
                view.atlas().borrow_mut().release(window);
                let model = view.model.read(cx);
                (model.cached_bytes(), model.retained_bytes())
            })
            .unwrap();
        assert_eq!(retained, cached, "dropping the atlas images frees them");
    }

    #[test]
    fn a_share_smaller_than_the_view_draws_a_coarser_level_and_never_loses_the_top_tile() {
        // A 4 MiB share holds 3.2 detail tiles; a 600 px view at 100% needs
        // four at level 0 and four at level 1, so only the single top tile fits.
        let limits = AtlasLimits {
            tracked_bytes: 4 << 20,
            upload_bytes_per_frame: 32 << 20,
        };
        let mut page = Budgeted::new(limits, 2040, camera_at(1020.0, 1020.0));
        page.draw(20);
        let report = page.report();
        let last = report.frames.last().unwrap();
        assert_eq!(last.level, 2, "the top level is the one level that fits");
        assert!(last.atlas_bytes <= limits.tracked_bytes);
        assert_eq!(last.missing_detail, 0);

        // A 6 MiB share lets four tiles of one level draw, and a long pan
        // over a larger page must evict from the residency budget, not grow.
        let limits = AtlasLimits {
            tracked_bytes: 6 << 20,
            upload_bytes_per_frame: 32 << 20,
        };
        let mut page = Budgeted::new(limits, 6120, camera_at(1000.0, 1000.0));
        for step in 0..30 {
            page.look(camera_at(
                1000.0 + f64::from(step) * 150.0,
                1000.0 + f64::from(step) * 120.0,
            ));
            page.draw(4);
            assert!(page.holds_top(), "step {step}");
            assert!(
                page.shared.tracked_bytes()
                    <= limits.tracked_bytes + TileGrid::DEFAULT.sprite_bytes()
            );
        }
        let report = page.report();
        assert!(report.frames.iter().any(|frame| frame.evicted > 0));
        assert!(
            report.frames.iter().any(|frame| frame.level >= 1),
            "some views need more than four level-0 tiles and drop a level"
        );
        // Once the first frame is covered, the pinned top tile covers every
        // later gap, however far the view jumps.
        let covered = report
            .frames
            .iter()
            .position(|frame| frame.uncovered_detail == 0)
            .expect("the page is covered at some point");
        assert!(
            report.frames[covered..]
                .iter()
                .all(|frame| frame.uncovered_detail == 0)
        );
    }

    #[test]
    fn a_level_given_up_stays_given_up_until_the_finer_one_fits_with_margin() {
        // A 6 MiB share holds 4.8 tiles. A 600 px view at 100% covers 6 level-0
        // tiles around x = 800 and 4 around x = 510: four fit the first rule
        // but not the 3.6 a holder needs to return to a level it gave up.
        let limits = AtlasLimits {
            tracked_bytes: 6 << 20,
            upload_bytes_per_frame: 32 << 20,
        };
        let mut page = Budgeted::new(limits, 6120, camera_at(510.0, 510.0));
        page.draw(12);
        let level = |page: &mut Budgeted| page.report().frames.last().unwrap().level;
        assert_eq!(
            level(&mut page),
            0,
            "four tiles fit before anything is given up"
        );
        page.look(camera_at(800.0, 510.0));
        page.draw(12);
        assert_eq!(level(&mut page), 1, "six tiles do not");
        page.look(camera_at(510.0, 510.0));
        page.draw(12);
        assert_eq!(level(&mut page), 1, "four tiles are not enough to return");
    }

    #[test]
    fn a_paint_charges_what_it_uploads_against_the_shared_credit() {
        // The credit ceiling is 256 KiB, and the first sprite a paint uploads
        // is 1 MiB however small the allowance, so the credit must go into debt
        // and the next paints must get the floor.
        let limits = AtlasLimits {
            tracked_bytes: 64 << 20,
            upload_bytes_per_frame: 64 << 10,
        };
        let mut page = Budgeted::new(limits, 2040, camera_at(1020.0, 1020.0));
        loop {
            page.draw(1);
            if page.report().frames.iter().any(|frame| frame.uploads > 0) {
                break;
            }
        }
        assert!(
            page.shared.credit_bytes() < 0,
            "uploads are charged to the credit"
        );
        page.draw(1);
        let next = page.report();
        assert_eq!(next.frames[0].allowance, limits.upload_bytes_per_frame);
    }

    #[test]
    fn a_cold_view_waiting_on_uploads_rasterises_about_its_own_area() {
        // At most one sprite a frame reaches the atlas, so most of the 8 × 8
        // detail tiles stay missing for a while, each stood in for by the
        // resident top tile: a 24k page scaled to 3600 px behind a 1000 px
        // window.
        let limits = AtlasLimits {
            tracked_bytes: 256 << 20,
            upload_bytes_per_frame: 1 << 20,
        };
        let camera = Camera {
            center: Point::new(12_000.0, 12_000.0),
            device_per_source: 0.15,
        };
        let mut page = Budgeted::sized(limits, 24_000, camera, 1000.0);
        let scale = page
            .window
            .update(&mut page.cx, |_, window, _| {
                f64::from(window.scale_factor())
            })
            .unwrap();
        let viewport = (1000.0 * scale).powi(2);
        let mut reports = AtlasReport::default();
        // One sprite a frame uploads in about 70 frames; allow for more.
        for _ in 0..30 {
            page.draw(10);
            let missing = page.report();
            let done = missing.frames.last().is_some_and(|f| f.missing_detail == 0);
            reports.merge(missing);
            if done {
                break;
            }
        }
        let report = reports;
        let waiting: Vec<_> = report
            .frames
            .iter()
            .filter(|frame| frame.missing_detail > 0 && frame.uncovered_detail == 0)
            .collect();
        assert!(
            waiting.len() >= 8,
            "{} frames drew stand-ins",
            waiting.len()
        );
        let widest = report.frames.iter().map(|f| f.raster_pixels).max().unwrap();
        // Whole stand-ins would rasterise one 13 megapixel top tile per gap,
        // sixty-four times the window.
        assert!(
            (widest as f64) < 2.0 * viewport,
            "a frame rasterised {widest} px for a {viewport} px window"
        );
        assert_eq!(report.frames.last().unwrap().missing_detail, 0);
    }
}
