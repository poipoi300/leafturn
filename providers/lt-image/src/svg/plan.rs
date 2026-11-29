//! What resvg 0.46 allocates and spends to render a tree, bounded before it
//! runs.
//!
//! resvg allocates as it renders. Each isolated group (opacity, clip, mask,
//! filter or blend mode) gets a layer the size of its bounding box with two
//! pixels around it, or of its filter region, fitted to a window five
//! targets wide and tall, and a clip or mask gets a pixmap and a mask of
//! the layer's size. A filter keeps a buffer the size of its region per
//! primitive, and an `feImage` renders its content into another. A pattern
//! fill renders a tile at the pattern's device size, which nothing clips,
//! and an embedded raster is decoded whole, at the size its decoder takes.
//! Nested ones are alive together. Every path is filled and stroked whole,
//! wherever it lies: tiny-skia copies it, builds its edges and strokes its
//! outline at the device's resolution, dash by dash when it is dashed. The
//! plan counts that outline by stroking the path a segment at a time, as
//! `stroke` does.
//!
//! The plan walks the tree twice, following resvg's recursion. The first
//! walk prices the worst moment in two parts, layers and bytes that do not
//! scale with the band, and finds the rows a band needs for resvg's layer
//! windows to hold what they must (`Windows`). The second walk, once the
//! bands are known, prices the time of every band together (`time`).
//!
//! resvg fits a layer to a window five times the target, measured from its
//! parent layer's origin. In a band the target is the band, so a layer
//! taller than its window is cut, and the layers inside a cut one have
//! windows that start where it was cut. A filter reading a cut layer sees
//! less than its region: lighting, displacement and arithmetic compositing
//! assert that the two agree and panic, and blurs, offsets and turbulence
//! draw what a whole render would not. Two cuts in a row leave the third
//! layer's window above the band, which then loses that layer's content.
//! Bands are therefore at least as tall as these layers need.

mod time;

use std::collections::HashMap;
use std::io::Cursor;
use std::sync::Arc;

use lt_format_api::{Limit, ProviderError};
use resvg::tiny_skia::{
    IntRect, NonZeroRect, Path as PathData, PathSegment, Point, Rect, Transform,
};
use resvg::usvg::{
    ClipPath, Fill, Group, Image, ImageKind, LineCap, LineJoin, Mask, Node, Paint, Path, Pattern,
    Stroke, filter,
};

use super::stroke::{self, Pen, Place, RENDER_VERB_BYTES, STROKE_BYTES};
pub(super) use time::Bands;
use time::Pass;

/// Nodes a walk may visit, a bound on the plan's own work.
const MAX_VISITS: u64 = 1 << 22;
/// Segments the plan may stroke to count outlines, a bound on its work.
const MAX_STROKED: u64 = 1 << 22;
/// Segments the second walk may trace for their edges.
const MAX_TRACED: u64 = 1 << 25;
/// tiny-skia's scratch per segment to fill a path: its transformed copy and
/// edges; at most 600 measured, at any scale.
const FILL_BYTES: u64 = 1024;
/// tiny-skia's scratch per dash of a straight path, round caps included;
/// 368 measured.
const DASH_BYTES: u64 = 512;
/// tiny-skia's scratch per outline verb of a dash, with the edges it
/// builds of the outline where it is drawn, for a line and for a curve: of
/// 20,000 dashes drawn, butt ones of six verbs held 506 bytes each, round
/// caps 4 pixels wide (eight quads of twelve verbs) 1,807, and 100 wide
/// (16 of 20) 3,583. 120,000 dashes drawn nowhere held 36 a verb.
const DASH_LINE_BYTES: u64 = 128;
const DASH_CURVE_BYTES: u64 = 256;
/// Outline verbs a dash of a curve takes beyond a straight one: its piece
/// of the curve is offset as curves. 5,696 dashes of a looping cubic took
/// 0.9 more each; a dash along more of a curve takes no more than the
/// curve's own outline, which is counted besides.
const CURVED_DASH_VERBS: u64 = 2;
/// tiny-skia's scratch per dash of a curved path.
const CURVED_DASH_BYTES: u64 = 4 << 10;
/// The most dashes tiny-skia makes of a path; past it, it draws none.
const MAX_DASHES: f32 = 1_000_000.0;
/// How many times its shortest interval a contour may be before adding
/// that interval to a single precision distance along it may leave the
/// distance where it was: the precision's 2^24 steps, halved.
const DASH_STEPS: f32 = (1 << 23) as f32;
/// Outline verbs tiny-skia strokes each dash into, besides its sides: a
/// rectangle's corners, or a curve's offset quads and caps.
const DASH_VERBS: u64 = 16;
/// The farthest from the origin, in device pixels, a filter's region or a
/// filtered layer may lie, and the largest device deviation, radius or
/// offset a primitive may take. resvg rounds them into `i32` pixels after
/// moving them to a layer's origin, which lies within five windows of
/// each layer around, or to an `feImage`'s subregion, and adds them to
/// sizes; past `i32` its rounding or its arithmetic panics.
const MAX_REACH: f32 = (1u32 << 29) as f32;
/// The longest miter in half pens: tiny-skia bevels a turn within 1/4096
/// of reversing, so a miter's half angle is at least 0.65 degrees.
const MITER_RATIO: f32 = 89.0;
/// The budget's unit: the 350 nanoseconds resvg took to fill a small
/// rectangle, the cheapest node measured.
pub(super) const VISIT_NANOS: u64 = 350;
/// Most top-level layers whose rows a plan keeps for windows that must
/// never cut them; past it, the render takes one band.
const MAX_WHOLE: usize = 256;

/// Layer-sized buffers alive together, as wide as their groups up to five
/// targets and as tall up to five bands.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Layers {
    /// Their bytes uncut.
    pub area: u64,
    /// Their bytes a row.
    pub row: u64,
}

impl Layers {
    /// A pixmap of `extent`, as wide as `window` columns at most.
    fn of(extent: Extent, window: u64) -> Self {
        let row = extent.cols().min(window).saturating_mul(4);
        Self {
            area: row.saturating_mul(extent.rows()),
            row,
        }
    }

    /// Bytes they hold in bands of `rows`.
    pub fn bytes(self, rows: u32) -> u64 {
        self.area
            .min(self.row.saturating_mul(u64::from(rows).saturating_mul(5)))
    }

    /// Either of two sets alive one after the other.
    fn or(self, other: Self) -> Self {
        Self {
            area: self.area.max(other.area),
            row: self.row.max(other.row),
        }
    }

    /// Two sets alive at once.
    fn and(self, other: Self) -> Self {
        Self {
            area: self.area.saturating_add(other.area),
            row: self.row.saturating_add(other.row),
        }
    }
}

/// The worst moment of a render.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Peak {
    /// Layer-sized buffers alive together.
    pub layers: Layers,
    /// Bytes alive together that do not scale with the band.
    pub fixed: u64,
}

impl Peak {
    /// A moment holding only `layers`.
    fn layer(layers: Layers) -> Self {
        Self { layers, fixed: 0 }
    }

    /// A moment holding only `fixed` bytes.
    fn bytes(fixed: u64) -> Self {
        Self {
            layers: Layers::default(),
            fixed,
        }
    }

    /// Either of two moments that come one after the other.
    fn or(self, other: Self) -> Self {
        Self {
            layers: self.layers.or(other.layers),
            fixed: self.fixed.max(other.fixed),
        }
    }

    /// Two moments at once.
    fn and(self, other: Self) -> Self {
        Self {
            layers: self.layers.and(other.layers),
            fixed: self.fixed.saturating_add(other.fixed),
        }
    }
}

/// The rows a band needs for resvg's layer windows to hold every layer
/// whose cut would change the image.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Windows {
    /// The fewest rows a band may have.
    pub rows: u64,
    /// Rows of top-level layers no window may cut, even in a band they do
    /// not reach: those holding a lighting, displacement or arithmetic
    /// filter, which panics on a cut layer.
    pub whole: Vec<(i64, i64)>,
    /// More such layers than are kept; only one band whose window cuts
    /// none of their rows together holds them all.
    pub too_many: bool,
    /// The rows every such layer spans together.
    pub hull: Option<(i64, i64)>,
    /// The fewest rows a band may have for the windows of such layers, and
    /// of every layer around them, to hold them whole.
    pub strict: u64,
    /// Whether only a lone band, which resvg draws from the top, may draw
    /// a top-level layer whose region rounds otherwise beneath a band's
    /// move.
    pub lone: bool,
}

impl Windows {
    /// Whether bands of `rows` rows, `count` of them, are tall enough for
    /// the layers that must stay whole and cut none of the layers in
    /// `whole`. A band's window runs from two bands above it to three
    /// below, so it cuts a layer straddling a multiple of `rows` from two
    /// above the first band to three below the last; a lone band's window
    /// too.
    pub fn spares(&self, rows: u32, count: u32) -> bool {
        if u64::from(rows) < self.strict || (self.lone && count > 1) {
            return false;
        }
        let rows = i64::from(rows);
        let count = i64::from(count);
        let cuts = |&(top, bottom): &(i64, i64)| {
            // The multiples of `rows` strictly inside the layer, against a
            // window's top (two above a band) and bottom (three below).
            let first = top.div_euclid(rows) + 1;
            let last = (bottom - 1).div_euclid(rows);
            let meets = |low: i64, high: i64| first.max(low) <= last.min(high);
            meets(-2, count - 3) || meets(3, count + 2)
        };
        if self.too_many {
            return count <= 1 && !self.hull.as_ref().is_some_and(cuts);
        }
        !self.whole.iter().any(cuts)
    }
}

/// A render's peak and band needs, and what it takes to time it.
#[derive(Debug)]
pub(super) struct Plan {
    /// The worst moment.
    pub peak: Peak,
    /// What bands need.
    pub windows: Windows,
    /// Outline verbs counted, kept for the second walk.
    outlines: Outlines,
    /// Rasters read, kept for the second walk.
    rasters: Rasters,
}

/// Outline verbs counted, by path, resolution and pen.
type Outlines = HashMap<(*const PathData, u32, u32, bool), u64>;

/// Rasters read, by the image data every copy of an image shares.
type Rasters = HashMap<*const Vec<u8>, Option<Raster>>;

impl Plan {
    /// Prices the time of rendering `root`'s children under `transform` in
    /// `bands`, refusing it past `budget` nanoseconds.
    ///
    /// # Errors
    ///
    /// [`Limit::Deadline`] once the render would take longer than
    /// `budget`, or the plan would trace more segments than it may.
    pub fn time(
        &mut self,
        root: &Group,
        transform: Transform,
        bands: Bands,
        budget: u64,
    ) -> Result<u64, ProviderError> {
        let mut walk = Walk::new(Some(bands), budget);
        walk.outlines = std::mem::take(&mut self.outlines);
        walk.rasters = std::mem::take(&mut self.rasters);
        let pixels = u64::from(bands.width) * u64::from(bands.rows) * u64::from(bands.count);
        let timed = walk
            .charge(
                time::RENDER_NANOS.saturating_add(pixels.saturating_mul(time::BAND_PIXEL_NANOS)),
            )
            .and_then(|()| {
                walk.nodes(
                    root,
                    Scope::band(transform, Pass::banded(bands), bands.width),
                )
            });
        self.outlines = std::mem::take(&mut walk.outlines);
        self.rasters = std::mem::take(&mut walk.rasters);
        timed.map(|_| walk.nanos)
    }
}

/// Plans rendering `root`'s children under `transform` onto a target
/// `width` pixels wide.
///
/// # Errors
///
/// [`Limit::Deadline`] once a walk would visit more than [`MAX_VISITS`]
/// nodes or stroke more than [`MAX_STROKED`] segments, [`Limit::Memory`]
/// for an outline too large to count or an embedded SVG, which parsing
/// drops.
pub(super) fn plan(root: &Group, transform: Transform, width: u32) -> Result<Plan, ProviderError> {
    let mut walk = Walk::new(None, u64::MAX);
    let peak = walk.nodes(
        root,
        Scope::band(transform, Pass::banded(Bands::default()), width),
    )?;
    Ok(Plan {
        peak,
        windows: walk.windows,
        outlines: walk.outlines,
        rasters: walk.rasters,
    })
}

impl Default for Bands {
    fn default() -> Self {
        Self {
            width: 1,
            rows: 1,
            count: 1,
        }
    }
}

/// A box in device pixels, half-open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Extent {
    left: i64,
    top: i64,
    right: i64,
    bottom: i64,
}

impl Extent {
    /// The pixels resvg gives the layer of a group whose bounding box is
    /// `bbox`: two more each way unless a filter region sets it.
    fn layer(bbox: NonZeroRect, filtered: bool) -> Self {
        let pad = if filtered { 0 } else { 2 };
        let (left, top) = (
            floor(bbox.x()).saturating_sub(pad),
            floor(bbox.y()).saturating_sub(pad),
        );
        let (cols, rows) = (ceil(bbox.width()).max(1), ceil(bbox.height()).max(1));
        Self {
            left,
            top,
            right: left.saturating_add(cols).saturating_add(2 * pad),
            bottom: top.saturating_add(rows).saturating_add(2 * pad),
        }
    }

    /// The pixels `rect` touches.
    fn covering(rect: Rect) -> Self {
        Self {
            left: floor(rect.left()),
            top: floor(rect.top()),
            right: ceil(rect.right()),
            bottom: ceil(rect.bottom()),
        }
    }

    /// Its columns.
    fn cols(self) -> u64 {
        time::span(self.left, self.right)
    }

    /// Its rows.
    fn rows(self) -> u64 {
        time::span(self.top, self.bottom)
    }

    /// Rows a band needs for its window, from two bands above `origin` to
    /// three below, to hold these rows and the row either side, which
    /// rounding a band's shift may add.
    fn contained(self, origin: i64) -> u64 {
        let below = time::span(origin, self.bottom.saturating_add(1)).div_ceil(3);
        let above = time::span(self.top.saturating_sub(1), origin).div_ceil(2);
        below.max(above)
    }
}

/// A float rounded down as `as` saturates it.
#[expect(
    clippy::cast_possible_truncation,
    reason = "mirrors tiny-skia's own saturating cast"
)]
fn floor(value: f32) -> i64 {
    f64::from(value).floor() as i64
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "mirrors tiny-skia's own saturating cast"
)]
fn ceil(value: f32) -> i64 {
    f64::from(value).ceil() as i64
}

/// Whose windows a node's layers follow.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Frame {
    /// The band's: a top-level layer's window moves with the band.
    Band,
    /// A pattern tile's, which starts at the tile wherever the band is.
    Tile,
    /// An `feImage`'s, which is its region in every render alike.
    Region,
}

/// Where a node renders.
#[derive(Clone, Copy, Debug)]
struct Scope {
    transform: Transform,
    frame: Frame,
    /// The top row of the innermost layer around, or the tile's, which the
    /// windows of layers inside start from; `None` straight in the band.
    origin: Option<i64>,
    /// Layers around the node in the band's frame.
    depth: u64,
    /// The rows of the outermost layer around.
    anchor: Option<(i64, i64)>,
    /// The rows a band needs for every layer around to lie in its window.
    chain: u64,
    /// How the second walk counts the node's work.
    pass: Pass,
    /// The left column of the innermost layer around as resvg fits it, or
    /// of the pixmap, which the windows of layers inside start from.
    left: i64,
    /// The columns of resvg's window for a layer, from `left`: five
    /// targets from two to the left, in the band and in a pattern's tile,
    /// and an `feImage`'s region within it.
    span: (i64, i64),
    /// The rows of that window from `origin` where no band moves it: an
    /// `feImage`'s region, and a pattern's tile within one.
    rows: Option<(i64, i64)>,
    /// How far, in device pixels, the origin resvg draws in may lie from
    /// the plan's, beyond the layers' own.
    reach: f32,
}

impl Scope {
    /// Straight in a band `width` wide, under `transform`, drawn over
    /// `pass`.
    fn band(transform: Transform, pass: Pass, width: u32) -> Self {
        Self {
            transform,
            frame: Frame::Band,
            origin: None,
            depth: 0,
            anchor: None,
            chain: 0,
            pass,
            left: 0,
            span: (-2 * i64::from(width), 3 * i64::from(width)),
            rows: None,
            reach: 0.0,
        }
    }

    /// A pixmap rendered whole within `self`, its windows starting at its
    /// own origin, spanning `span` columns and `rows` rows from it, and
    /// its origin `reach` from the plan's.
    fn whole(
        self,
        transform: Transform,
        frame: Frame,
        pass: Pass,
        (span, rows, reach): ((i64, i64), Option<(i64, i64)>, f32),
    ) -> Self {
        Self {
            transform,
            frame,
            origin: Some(0),
            depth: 0,
            anchor: None,
            chain: 0,
            pass,
            left: 0,
            span,
            rows,
            reach,
        }
    }

    /// The most columns resvg gives a layer.
    fn window(self) -> u64 {
        time::span(self.span.0, self.span.1)
    }

    /// `extent` as resvg fits a layer of it to its window: on columns, and
    /// on rows where no band moves the window.
    fn fit(self, extent: Extent) -> Extent {
        let (top, bottom) = match self.rows {
            Some((low, high)) => {
                let origin = self.origin.unwrap_or(0);
                (
                    extent.top.max(origin.saturating_add(low)),
                    extent.bottom.min(origin.saturating_add(high)),
                )
            }
            None => (extent.top, extent.bottom),
        };
        Extent {
            left: extent.left.max(self.left.saturating_add(self.span.0)),
            right: extent.right.min(self.left.saturating_add(self.span.1)),
            top,
            bottom,
        }
    }

    /// Inside a layer of `extent`, processed in `pass`.
    fn inside(self, extent: Extent, pass: Pass) -> Self {
        let link = self.origin.map_or(0, |origin| extent.contained(origin));
        let fitted = self.fit(extent);
        Self {
            origin: Some(fitted.top),
            depth: self.depth + 1,
            anchor: self.anchor.or(Some((extent.top, extent.bottom))),
            chain: self.chain.max(link),
            pass,
            left: fitted.left,
            ..self
        }
    }
}

/// A walk over the tree: the first finds the peak and the windows, the
/// second, given bands, prices their time.
struct Walk {
    /// The bands, in the second walk only.
    bands: Option<Bands>,
    /// Nodes visited.
    visits: u64,
    /// Segments stroked to count outlines.
    stroked: u64,
    /// Segments traced for their edges.
    traced: u64,
    /// Outline verbs counted, by path, resolution and pen.
    outlines: Outlines,
    /// Rasters read, by image data.
    rasters: Rasters,
    /// The time of every band, in the second walk.
    nanos: u64,
    /// The most `nanos` may reach.
    budget: u64,
    /// What bands need, in the first walk.
    windows: Windows,
    /// The edges of the path being priced.
    edges: time::Edges,
    /// Outline verbs of a lone dash, by pen and resolution.
    dash_outlines: HashMap<(u32, bool, u32), (u64, u64)>,
}

impl Walk {
    /// A walk, pricing `bands` within `budget` nanoseconds when given them.
    fn new(bands: Option<Bands>, budget: u64) -> Self {
        Self {
            bands,
            visits: 0,
            stroked: 0,
            traced: 0,
            outlines: HashMap::new(),
            rasters: HashMap::new(),
            nanos: 0,
            budget,
            windows: Windows::default(),
            edges: time::Edges::default(),
            dash_outlines: HashMap::new(),
        }
    }

    /// Counts a node visited in every render of `scope`.
    fn visit(&mut self, scope: Scope) -> Result<(), ProviderError> {
        self.visits += 1;
        if self.visits > MAX_VISITS {
            return Err(ProviderError::LimitExceeded(Limit::Deadline));
        }
        self.charge(scope.pass.renders.saturating_mul(time::NODE_NANOS))
    }

    /// Adds work to the second walk's time.
    fn charge(&mut self, nanos: u64) -> Result<(), ProviderError> {
        if self.bands.is_none() {
            return Ok(());
        }
        self.nanos = self.nanos.saturating_add(nanos);
        if self.nanos > self.budget {
            return Err(ProviderError::LimitExceeded(Limit::Deadline));
        }
        Ok(())
    }

    /// Notes that bands need at least `rows` rows.
    fn need(&mut self, rows: u64) {
        self.windows.rows = self.windows.rows.max(rows);
    }

    /// Outline verbs of `data` stroked under `transform`, counted once per
    /// path and resolution.
    fn outline(
        &mut self,
        data: &PathData,
        stroke: &Stroke,
        transform: Transform,
    ) -> Result<u64, ProviderError> {
        let res_scale = resolution(transform);
        let pen = pen(stroke);
        let key = (
            std::ptr::from_ref(data),
            res_scale.to_bits(),
            pen.width.to_bits(),
            pen.round,
        );
        if let Some(&verbs) = self.outlines.get(&key) {
            return Ok(verbs);
        }
        self.stroked = self.stroked.saturating_add(segments(data));
        if self.stroked > MAX_STROKED {
            return Err(ProviderError::LimitExceeded(Limit::Deadline));
        }
        let verbs = stroke::outline(
            data,
            pen,
            Place::Exact { res_scale },
            super::FIXED_BYTES / RENDER_VERB_BYTES,
        )?;
        self.outlines.insert(key, verbs);
        Ok(verbs)
    }

    /// tiny-skia's scratch to stroke `data` under `transform`: the outline
    /// at the device's resolution and every dash it is cut into.
    fn stroked(
        &mut self,
        data: &PathData,
        stroke: &Stroke,
        transform: Transform,
    ) -> Result<u64, ProviderError> {
        let verbs = self.outline(data, stroke, transform)?;
        let outline = verbs
            .saturating_mul(RENDER_VERB_BYTES)
            .saturating_add(STROKE_BYTES);
        let dashes = dashes(data, stroke)?;
        if dashes == 0 {
            return Ok(outline);
        }
        let base = if curved(data) {
            CURVED_DASH_BYTES
        } else {
            DASH_BYTES
        };
        // Wide round caps split into many quads, wherever the dash lies,
        // and each verb's edges where it is drawn. The outline of the path
        // undashed, counted above, holds what a dash along more of a curve
        // takes.
        let (verbs, curves) = self.dash_verbs(data, stroke, transform);
        let caps = (verbs - curves)
            .saturating_mul(DASH_LINE_BYTES)
            .saturating_add(curves.saturating_mul(DASH_CURVE_BYTES));
        Ok(outline.saturating_add(base.max(caps).saturating_mul(dashes)))
    }

    /// Outline verbs of a lone dash of `stroke` under `transform` along
    /// `data`, its caps included, and how many are curves: a straight
    /// one's, counted once per pen and resolution, and a few more curves
    /// along a curve.
    fn dash_verbs(&mut self, data: &PathData, stroke: &Stroke, transform: Transform) -> (u64, u64) {
        let (pen, res_scale) = (pen(stroke), resolution(transform));
        let (verbs, curves) = *self
            .dash_outlines
            .entry((pen.width.to_bits(), pen.round, res_scale.to_bits()))
            .or_insert_with(|| stroke::dash_verbs(pen, res_scale));
        if curved(data) {
            (verbs + CURVED_DASH_VERBS, curves + CURVED_DASH_VERBS)
        } else {
            (verbs, curves)
        }
    }

    /// `render::render_nodes`.
    fn nodes(&mut self, parent: &Group, scope: Scope) -> Result<Peak, ProviderError> {
        let mut peak = Peak::default();
        for node in parent.children() {
            peak = peak.or(self.node(node, scope)?);
        }
        Ok(peak)
    }

    /// `render::render_node`.
    fn node(&mut self, node: &Node, scope: Scope) -> Result<Peak, ProviderError> {
        self.visit(scope)?;
        match node {
            Node::Group(group) => self.group(group, scope),
            Node::Path(path) => self.path(path, scope),
            Node::Image(image) => self.image(image, scope),
            Node::Text(text) => self.group(text.flattened(), scope),
        }
    }

    /// `render::render_group`: a layer, holding in turn the children, each
    /// filter, the clip path and the mask.
    fn group(&mut self, group: &Group, scope: Scope) -> Result<Peak, ProviderError> {
        let transform = scope.transform.pre_concat(group.transform());
        let scope = Scope { transform, ..scope };
        if !group.should_isolate() {
            return self.nodes(group, scope);
        }
        // resvg skips a group whose box does not transform.
        let Some(bbox) = group.layer_bounding_box().transform(transform) else {
            return Ok(Peak::default());
        };
        let filtered = !group.filters().is_empty();
        // resvg rounds a filtered layer's box, its filter regions joined,
        // with tiny-skia's panicking `to_int_rect`.
        if filtered {
            bounded(bbox, scope.reach)?;
        }
        let extent = Extent::layer(bbox, filtered);
        for filter in group.filters() {
            matched(filter, transform, bbox, scope.fit(extent))?;
        }
        self.settled(group, transform, scope)?;
        self.windows_for(group, extent, scope);
        let layer = Layers::of(extent, scope.window());
        let inside = self.layer(extent, scope)?;
        let inner = scope.inside(extent, inside.pass);
        let mut peak = self.nodes(group, inner)?;
        for filter in group.filters() {
            peak = peak.or(self.filter(filter, inner, &inside, bbox)?);
        }
        if let Some(clip) = group.clip_path() {
            peak = peak.or(self.clip(clip, inner, layer, inside.pixels)?);
        }
        if let Some(mask) = group.mask() {
            peak = peak.or(self.mask(mask, inner, layer, inside.pixels)?);
        }
        Ok(peak.and(Peak::layer(layer)))
    }

    /// Refuses a layer whose filters assert their inputs' size where resvg,
    /// reaching it through moves of whole pixels the plan does not make,
    /// may round its region or the layer into other pixels than the plan
    /// sizes them with: the layers around it, which a band leaves, and the
    /// band, which only a lone band at the top leaves out. Within an
    /// `feImage`'s region or a pattern tile, whose content resvg draws from
    /// its own origin as the plan does, only the layers around count.
    fn settled(
        &mut self,
        group: &Group,
        transform: Transform,
        scope: Scope,
    ) -> Result<(), ProviderError> {
        let asserting = group
            .filters()
            .iter()
            .any(|filter| asserts(filter) && reads_layer(filter));
        if !asserting {
            return Ok(());
        }
        let shifts = match scope.frame {
            Frame::Region | Frame::Tile => scope.depth,
            Frame::Band => scope.depth + 2,
        };
        if shifts == 0
            || !group
                .filters()
                .iter()
                .any(|filter| drifts(filter.rect(), transform, shifts))
        {
            return Ok(());
        }
        if scope.frame == Frame::Band && scope.depth == 0 {
            self.windows.lone = true;
            return Ok(());
        }
        Err(beyond())
    }

    /// Notes the rows bands need for a layer of `extent`: a filtered
    /// layer, or one with two layers around it, must lie whole in its
    /// window wherever a band shows it, and in a pattern's tile every
    /// layer must. A layer holding a lighting, displacement or arithmetic
    /// filter must, and every layer around it, or resvg panics.
    fn windows_for(&mut self, group: &Group, extent: Extent, scope: Scope) {
        let contained = scope.origin.map_or(0, |origin| extent.contained(origin));
        let asserting = group.filters().iter().any(|filter| uncut(filter));
        match scope.frame {
            Frame::Region => {}
            Frame::Tile => {
                self.need(contained);
                if asserting {
                    // Every layer around it in the tile too, from the tile's
                    // own origin.
                    let chain = scope.chain.max(contained);
                    self.windows.strict = self.windows.strict.max(chain);
                }
            }
            Frame::Band => {
                if !group.filters().is_empty() {
                    // Shown by a band, it lies within two bands of it.
                    self.need((extent.rows() + 1).div_ceil(2));
                    self.need(contained);
                }
                if scope.depth >= 2 {
                    self.need(contained);
                }
                if asserting {
                    let chain = scope.chain.max(contained);
                    self.need(chain);
                    self.windows.strict = self.windows.strict.max(chain);
                    let rows = scope.anchor.unwrap_or((extent.top, extent.bottom));
                    self.windows.hull = Some(
                        self.windows
                            .hull
                            .map_or(rows, |(top, bottom)| (top.min(rows.0), bottom.max(rows.1))),
                    );
                    if self.windows.whole.len() < MAX_WHOLE {
                        self.windows.whole.push(rows);
                    } else {
                        self.windows.too_many = true;
                    }
                }
            }
        }
    }

    /// A layer's own time: set up in every render reaching it, its pixels
    /// cleared and composited onto its parent.
    fn layer(&mut self, extent: Extent, scope: Scope) -> Result<Inside, ProviderError> {
        let Some(bands) = self.bands else {
            return Ok(Inside {
                pass: scope.pass,
                pixels: 0,
                size: (0, 0),
            });
        };
        let pass = scope.pass;
        let renders = pass.layer_renders(bands, extent.top, extent.bottom);
        let cols = extent.cols().min(scope.window());
        let inner = pass.inside(renders, cols);
        let pixels = cols.saturating_mul(inner.rows(bands, extent.top, extent.bottom));
        let composited = if pass.depth == 0 && pass.whole.is_none() {
            pass.cols(bands, extent.left, extent.right)
                .saturating_mul(pass.rows(bands, extent.top, extent.bottom))
        } else {
            pixels
        };
        self.charge(
            renders
                .saturating_mul(time::LAYER_NANOS)
                .saturating_add(pixels.saturating_mul(time::LAYER_PIXEL_NANOS))
                .saturating_add(composited.saturating_mul(time::COMPOSITE_NANOS)),
        )?;
        Ok(Inside {
            pass: inner,
            pixels,
            size: (cols, extent.rows().min(pass.window_rows(bands))),
        })
    }

    /// `path::render`: the fill, then the stroke, each with tiny-skia's
    /// scratch and a pattern's tile.
    fn path(&mut self, path: &Path, scope: Scope) -> Result<Peak, ProviderError> {
        if !path.is_visible() {
            return Ok(Peak::default());
        }
        let data = path.data();
        let fill = if path.fill().is_some() {
            segments(data).saturating_mul(FILL_BYTES)
        } else {
            0
        };
        let stroke = match path.stroke() {
            Some(stroke) => self.stroked(data, stroke, scope.transform)?,
            None => 0,
        };
        if let Some(fill) = path.fill() {
            self.fill_time(path, fill, scope)?;
        }
        if let Some(stroke) = path.stroke() {
            self.stroke_time(path, stroke, scope)?;
        }
        let paints = [
            path.fill().map(Fill::paint),
            path.stroke().map(Stroke::paint),
        ];
        let mut tiles = Peak::default();
        for paint in paints.into_iter().flatten() {
            if let Paint::Pattern(pattern) = paint {
                tiles = tiles.or(self.pattern(pattern, scope)?);
            }
        }
        // A pattern's tile is alive while its path is painted.
        Ok(tiles.and(Peak::bytes(fill.max(stroke))))
    }

    /// A fill's time: its segments in every render, its edges and pixels
    /// where it is drawn. Any span of a fill may be narrower than a pixel.
    fn fill_time(&mut self, path: &Path, fill: &Fill, scope: Scope) -> Result<(), ProviderError> {
        let Some(bands) = self.bands else {
            return Ok(());
        };
        let data = path.data();
        let bounds = data.bounds();
        // resvg does not fill a path without area.
        if bounds.width() == 0.0 || bounds.height() == 0.0 {
            return Ok(());
        }
        let Some(device) = bounds.transform(scope.transform) else {
            return Ok(());
        };
        let extent = Extent::covering(device);
        let pass = scope.pass;
        let count = segments(data);
        self.edges.begin(
            (extent.top, extent.bottom),
            (extent.left, extent.right),
            count,
            pass,
            bands,
        );
        // Each contour's closing line is an edge too, given or not.
        let mut built = 0u64;
        self.trace(data, scope.transform, true, |edges, piece| {
            built += 1;
            let pieces = piece.pieces;
            let run = if piece.curved() {
                piece.run(0)
            } else {
                time::Run::line(piece.start, piece.end)
            };
            edges.push(time::Run {
                walked: pieces,
                thin: pieces,
                held: pieces,
                count: pieces,
                ..run
            });
        })?;
        let edges = self.edges.nanos();
        let pixels = pass
            .cols(bands, extent.left, extent.right)
            .saturating_mul(pass.rows(bands, extent.top, extent.bottom));
        self.charge(
            pass.renders
                .saturating_mul(count.saturating_mul(time::SEGMENT_NANOS))
                .saturating_add(
                    pass.draws(bands, extent.top, extent.bottom)
                        .saturating_mul(built.saturating_mul(time::PIECE_NANOS)),
                )
                .saturating_add(edges)
                .saturating_add(pixels.saturating_mul(paint_nanos(fill.paint()))),
        )
    }

    /// A stroke's time: its outline and dashes made in every render, the
    /// edges of each where it is drawn, or the steps of a hairline, and the
    /// pixels.
    fn stroke_time(
        &mut self,
        path: &Path,
        stroke: &Stroke,
        scope: Scope,
    ) -> Result<(), ProviderError> {
        let Some(bands) = self.bands else {
            return Ok(());
        };
        let data = path.data();
        let Some(device) = path.stroke_bounding_box().transform(scope.transform) else {
            return Ok(());
        };
        let extent = Extent::covering(device);
        let verbs = self.outline(data, stroke, scope.transform)?;
        let dashes = dashes(data, stroke)?;
        let pass = scope.pass;
        let draws = pass.draws(bands, extent.top, extent.bottom);
        let edges = if hairline(path, stroke, scope.transform) {
            // tiny-skia steps along each line it flattens a hairline into,
            // a pixel at a time, and each dash is a line of its own.
            let (mut steps, mut lines) = (0u64, dashes);
            self.trace(data, scope.transform, false, |_, piece| {
                steps = steps.saturating_add(whole(piece.device));
                lines = lines.saturating_add(piece.lines());
            })?;
            steps
                .saturating_mul(pass.times())
                .saturating_add(draws.saturating_mul(lines.saturating_mul(3)))
                .saturating_mul(time::HAIRLINE_NANOS)
        } else {
            let nib = Nib::of(stroke, scope.transform);
            let Some(device) = data.bounds().transform(scope.transform) else {
                return Ok(());
            };
            let reach = Extent::covering(device);
            self.edges.begin(
                (
                    reach.top.saturating_sub(nib.tip),
                    reach.bottom.saturating_add(nib.tip),
                ),
                (
                    reach.left.saturating_sub(nib.tip),
                    reach.right.saturating_add(nib.tip),
                ),
                segments(data),
                pass,
                bands,
            );
            self.trace(data, scope.transform, false, |edges, piece| {
                nib.push(edges, piece)
            })?;
            self.edges.nanos()
        };
        let pixels = pass
            .cols(bands, extent.left, extent.right)
            .saturating_mul(pass.rows(bands, extent.top, extent.bottom));
        let dash_verbs = DASH_VERBS.max(self.dash_verbs(data, stroke, scope.transform).0);
        let made = verbs
            .saturating_mul(time::STROKE_NANOS + time::SEGMENT_NANOS)
            .saturating_add(dashes.saturating_mul(
                time::DASH_NANOS.max(dash_verbs.saturating_mul(time::STROKE_NANOS)),
            ));
        let built = verbs.saturating_add(dashes.saturating_mul(dash_verbs));
        self.charge(
            pass.renders
                .saturating_mul(made)
                .saturating_add(draws.saturating_mul(built.saturating_mul(time::PIECE_NANOS)))
                .saturating_add(edges)
                .saturating_add(pixels.saturating_mul(paint_nanos(stroke.paint()))),
        )
    }

    /// Hands each segment of `data` under `transform` to `each`, with the
    /// lines closing each contour when `close`, as filling does.
    fn trace(
        &mut self,
        data: &PathData,
        transform: Transform,
        close: bool,
        mut each: impl FnMut(&mut time::Edges, Piece),
    ) -> Result<(), ProviderError> {
        self.traced = self.traced.saturating_add(segments(data));
        if self.traced > MAX_TRACED {
            return Err(ProviderError::LimitExceeded(Limit::Deadline));
        }
        let edges = &mut self.edges;
        let mut add = |points: &[Point], first: bool| {
            each(edges, Piece::new(points, transform, first));
        };
        let (mut start, mut at, mut first) = (Point::zero(), Point::zero(), true);
        for segment in data.segments() {
            match segment {
                PathSegment::MoveTo(to) => {
                    if close && at != start {
                        add(&[at, start], first);
                    }
                    (start, at, first) = (to, to, true);
                    continue;
                }
                PathSegment::LineTo(to) => {
                    add(&[at, to], first);
                    at = to;
                }
                PathSegment::QuadTo(control, to) => {
                    add(&[at, control, to], first);
                    at = to;
                }
                PathSegment::CubicTo(control, other, to) => {
                    add(&[at, control, other, to], first);
                    at = to;
                }
                PathSegment::Close => {
                    add(&[at, start], first);
                    at = start;
                }
            }
            first = false;
        }
        if close && at != start {
            add(&[at, start], first);
        }
        Ok(())
    }

    /// `image::render`: the raster decoded whole in every render reaching
    /// it, then drawn.
    fn image(&mut self, image: &Image, scope: Scope) -> Result<Peak, ProviderError> {
        let Raster {
            size: (width, height),
            bytes,
            built,
        } = self.raster(image.kind())?;
        if let Some(bands) = self.bands
            && image.is_visible()
        {
            let pass = scope.pass;
            let decode =
                time::decode_nanos(image.kind(), u64::from(width) * u64::from(height), built);
            #[expect(clippy::cast_precision_loss, reason = "rasters stay below 2^24 a side")]
            let rect = Rect::from_xywh(0.0, 0.0, width as f32, height as f32)
                .and_then(|rect| rect.transform(scope.transform));
            let pixels = rect.map_or(0, |rect| {
                let extent = Extent::covering(rect);
                pass.cols(bands, extent.left, extent.right)
                    .saturating_mul(pass.rows(bands, extent.top, extent.bottom))
            });
            self.charge(
                pass.renders
                    .saturating_mul(decode)
                    .saturating_add(pixels.saturating_mul(time::IMAGE_DRAW_NANOS)),
            )?;
        }
        Ok(Peak::bytes(bytes))
    }

    /// `kind` as resvg decodes it, read once for every copy of its data.
    fn raster(&mut self, kind: &ImageKind) -> Result<Raster, ProviderError> {
        let data = match kind {
            // Parsing drops embedded SVG, so this is never reached.
            ImageKind::SVG(_) => return Err(ProviderError::LimitExceeded(Limit::Memory)),
            ImageKind::JPEG(data)
            | ImageKind::PNG(data)
            | ImageKind::GIF(data)
            | ImageKind::WEBP(data) => data,
        };
        let raster = *self
            .rasters
            .entry(Arc::as_ptr(data))
            .or_insert_with(|| raster(kind));
        raster.ok_or_else(|| ProviderError::Corrupt("unreadable embedded image".into()))
    }

    /// `path::render_pattern_pixmap`: a tile at the pattern's device size,
    /// holding its content rendered at that scale, in every render.
    fn pattern(&mut self, pattern: &Pattern, scope: Scope) -> Result<Peak, ProviderError> {
        let (sx, sy) = scope.transform.pre_concat(pattern.transform()).get_scale();
        let rect = pattern.rect();
        let (width, height) = (pixels(rect.width() * sx), pixels(rect.height() * sy));
        if width == 0 || height == 0 {
            return Ok(Peak::default());
        }
        let tile = (u64::from(width), u64::from(height));
        let renders = scope.pass.renders;
        self.charge(renders.saturating_mul((tile.0 * tile.1).saturating_mul(time::TILE_NANOS)))?;
        // The tile fits its layers to the windows around it, from its own
        // origin.
        let frame = if scope.rows.is_some() {
            Frame::Region
        } else {
            Frame::Tile
        };
        let pass = Pass {
            window: scope.pass.window,
            ..Pass::whole(renders, tile)
        };
        let content = scope.whole(
            Transform::from_scale(sx, sy),
            frame,
            pass,
            (scope.span, scope.rows, scope.reach),
        );
        let content = self.nodes(pattern.root(), content)?;
        Ok(content.and(Peak::bytes(rgba(width, height))))
    }

    /// `clip::apply`: a pixmap holding in turn the content and the nested
    /// clip path, then the mask made from it, over the whole layer.
    fn clip(
        &mut self,
        clip: &ClipPath,
        scope: Scope,
        layer: Layers,
        pixels: u64,
    ) -> Result<Peak, ProviderError> {
        self.charge(pixels.saturating_mul(time::CLIP_NANOS))?;
        let inside = Scope {
            transform: scope.transform.pre_concat(clip.transform()),
            ..scope
        };
        let mut peak = self.clip_children(clip.root(), inside, layer, pixels)?;
        if let Some(nested) = clip.clip_path() {
            peak = peak.or(self.clip(nested, scope, layer, pixels)?);
        }
        Ok(peak.or(Peak::layer(layer)).and(Peak::layer(layer)))
    }

    /// `clip::draw_children`: a clipped group draws onto a pixmap of its own.
    fn clip_children(
        &mut self,
        parent: &Group,
        scope: Scope,
        layer: Layers,
        pixels: u64,
    ) -> Result<Peak, ProviderError> {
        let mut peak = Peak::default();
        for node in parent.children() {
            self.visit(scope)?;
            let node = match node {
                Node::Path(path) => self.path(path, scope)?,
                Node::Text(text) => self.clip_children(text.flattened(), scope, layer, pixels)?,
                Node::Group(group) => {
                    let transform = scope.transform.pre_concat(group.transform());
                    let scope = Scope { transform, ..scope };
                    let children = self.clip_children(group, scope, layer, pixels)?;
                    match group.clip_path() {
                        Some(clip) => {
                            self.charge(pixels.saturating_mul(time::CLIP_NANOS))?;
                            children
                                .or(self.clip(clip, scope, layer, pixels)?)
                                .and(Peak::layer(layer))
                        }
                        None => children,
                    }
                }
                Node::Image(_) => Peak::default(),
            };
            peak = peak.or(node);
        }
        Ok(peak)
    }

    /// `mask::apply`: a pixmap holding in turn the content beside an alpha
    /// mask and the nested mask, then the mask made from it. (An empty mask
    /// allocates nothing, but usvg drops what it masks before rendering.)
    fn mask(
        &mut self,
        mask: &Mask,
        scope: Scope,
        layer: Layers,
        pixels: u64,
    ) -> Result<Peak, ProviderError> {
        self.charge(pixels.saturating_mul(time::MASK_NANOS))?;
        let mut peak = self.nodes(mask.root(), scope)?.and(Peak::layer(layer));
        if let Some(nested) = mask.mask() {
            peak = peak.or(self.mask(nested, scope, layer, pixels)?);
        }
        Ok(peak.or(Peak::layer(layer)).and(Peak::layer(layer)))
    }

    /// `filter::apply`: every primitive's result kept to the end, the inputs
    /// and output of the one running, and its scratch, each the size of the
    /// region; an `feImage` renders its content into one more. Each
    /// primitive runs over the whole region in every render reaching it.
    fn filter(
        &mut self,
        filter: &filter::Filter,
        scope: Scope,
        layer: &Inside,
        bbox: NonZeroRect,
    ) -> Result<Peak, ProviderError> {
        let transform = scope.transform;
        let Some(region) = filter.rect().transform(transform) else {
            return Ok(Peak::default());
        };
        let region = bounded(region, scope.reach)?;
        // resvg cuts every primitive's subregion the same way, moves it to
        // the region's origin, and computes each primitive in `i32` and
        // `f32` pixels.
        let mut subregions = Vec::with_capacity(filter.primitives().len());
        for primitive in filter.primitives() {
            let subregion = match primitive.rect().transform(transform) {
                Some(subregion) => Some(bounded(subregion, scope.reach)?),
                None => None,
            };
            computable(primitive.kind(), transform, region)?;
            subregions.push(subregion);
        }
        // Rounding a shifted layer can add a pixel each way.
        let (width, height) = (
            region.width().saturating_add(1),
            region.height().saturating_add(1),
        );
        let pixels = u64::from(width) * u64::from(height);
        let bytes = rgba(width, height);
        let primitives = filter.primitives().len() as u64;
        let mut fixed = bytes.saturating_mul(primitives.saturating_add(6));
        let (sx, sy) = transform.get_scale();
        // The region is the layer, at most, in every render reaching it.
        let processed = layer.pixels.min(scope.pass.renders.saturating_mul(pixels));
        // An input is the layer or the region, whichever a wrapping kernel
        // takes longer over.
        let input = (
            layer.size.0.max(u64::from(width)),
            layer.size.1.max(u64::from(height)),
        );
        let mut per_pixel = time::FILTER_NANOS;
        let mut wrapped = 0u64;
        for (primitive, subregion) in filter.primitives().iter().zip(subregions) {
            per_pixel = per_pixel.saturating_add(time::primitive_nanos(
                primitive.kind(),
                (width, height),
                (sx, sy),
            ));
            wrapped = wrapped.saturating_add(time::wrap_nanos(primitive.kind(), input));
            if let filter::Kind::Image(image) = primitive.kind() {
                // Its layers are fitted to the region, not to the band, and
                // drawn from the subregion's corner within the layer, which
                // resvg rounds after moving the layer to its fitted corner.
                // resvg skips the primitive when either does not transform.
                let moved = moved_to(transform, bbox, (scope.left, scope.origin.unwrap_or(0)));
                let (Some(area), Some(_), Some(subregion)) = (
                    filter.rect().transform(moved),
                    subregion,
                    primitive.rect().transform(moved),
                ) else {
                    continue;
                };
                // A layer within that asserts its inputs' size must find the
                // corner and the region where the plan does, however the
                // moves of the layers around and the band round. `moved`
                // already accounts for this filter's own layer, so only outer
                // layers (and the band itself) can introduce unmodelled drift.
                let shifts = match scope.frame {
                    Frame::Region | Frame::Tile => scope.depth.saturating_sub(1),
                    Frame::Band => scope.depth + 1,
                };
                if shifts > 0
                    && holds_asserting(image.root())
                    && (drifts(filter.rect(), transform, shifts)
                        || drifts(primitive.rect(), transform, shifts))
                {
                    if scope.frame == Frame::Band && scope.depth == 1 {
                        self.windows.lone = true;
                    } else {
                        return Err(beyond());
                    }
                }
                let (area, subregion) = (int_rect(area)?, int_rect(subregion)?);
                #[expect(clippy::cast_precision_loss, reason = "as resvg converts the corner")]
                let (dx, dy) = (subregion.x() as f32, subregion.y() as f32);
                let (cols, rows) = (i64::from(area.width()), i64::from(area.height()));
                let content = scope.whole(
                    Transform::from_row(sx, 0.0, 0.0, sy, dx, dy),
                    Frame::Region,
                    Pass::region(scope.pass.renders, (u64::from(width), u64::from(height))),
                    ((0, cols), Some((0, rows)), scope.reach),
                );
                let content = self.nodes(image.root(), content)?;
                fixed = fixed
                    .saturating_add(
                        content
                            .layers
                            .area
                            .min(content.layers.row.saturating_mul(u64::from(height))),
                    )
                    .saturating_add(content.fixed);
            }
        }
        self.charge(
            processed
                .saturating_mul(per_pixel)
                .saturating_add(scope.pass.renders.saturating_mul(wrapped)),
        )?;
        Ok(Peak::bytes(fixed))
    }
}

/// A layer's work as the second walk counts it.
struct Inside {
    /// How its content renders.
    pass: Pass,
    /// Its pixels over every render.
    pixels: u64,
    /// The most columns and rows it has in a render.
    size: (u64, u64),
}

/// A segment of a path under its device transform.
#[derive(Clone, Copy, Debug)]
struct Piece {
    /// Where it starts and ends in user space.
    from: Point,
    to: Point,
    /// The corners of its control points' device box.
    low: Point,
    high: Point,
    /// Where it starts and ends on the device.
    start: Point,
    end: Point,
    /// Its control polygon's length in user units and device pixels.
    length: f32,
    device: f32,
    /// Monotone pieces it may cross a row with.
    pieces: u64,
    /// Whether it starts a contour.
    first: bool,
}

impl Piece {
    /// The segment through `points`, mapped by `transform`.
    fn new(points: &[Point], transform: Transform, first: bool) -> Self {
        let mut device = [Point::zero(); 4];
        for (slot, point) in device.iter_mut().zip(points) {
            *slot = *point;
            transform.map_point(slot);
        }
        let device = &device[..points.len()];
        let (low, high) = device
            .iter()
            .fold((device[0], device[0]), |(low, high), point| {
                (
                    Point::from_xy(low.x.min(point.x), low.y.min(point.y)),
                    Point::from_xy(high.x.max(point.x), high.y.max(point.y)),
                )
            });
        let polygon = |points: &[Point]| {
            points
                .windows(2)
                .map(|pair| pair[0].distance(pair[1]))
                .sum::<f32>()
        };
        Self {
            from: points[0],
            to: points[points.len() - 1],
            low,
            high,
            start: device[0],
            end: device[device.len() - 1],
            length: polygon(points),
            device: polygon(device),
            pieces: time::pieces(points.len()),
            first,
        }
    }

    /// Whether it is a curve.
    fn curved(self) -> bool {
        self.pieces > 1
    }

    /// The lines tiny-skia flattens it into for a hairline: one for a
    /// line, and for a curve as many as bring it within a pixel, which
    /// grow as the square root of its size, at most 512.
    fn lines(self) -> u64 {
        if !self.curved() {
            return 1;
        }
        whole(self.device.sqrt() * 6.0).saturating_add(2).min(512)
    }

    /// Its rows and columns, widened by `pad`.
    fn run(self, pad: i64) -> time::Run {
        Self::boxed(self.low, self.high, pad)
    }

    /// The rows and columns within `reach` of `point`.
    fn around(point: Point, reach: i64) -> time::Run {
        Self::boxed(point, point, reach)
    }

    /// The rows and columns from `low` to `high`, widened by `pad`.
    fn boxed(low: Point, high: Point, pad: i64) -> time::Run {
        let top = floor(low.y).saturating_sub(pad);
        let left = floor(low.x).saturating_sub(pad);
        time::Run {
            top,
            bottom: ceil(high.y).saturating_add(pad).max(top.saturating_add(1)),
            left,
            right: ceil(high.x).saturating_add(pad).max(left.saturating_add(1)),
            ..time::Run::default()
        }
    }
}

/// A pen wider than a pixel, as tiny-skia outlines a stroke with it on the
/// device. Inside its sides a span is at least the pen wide; only the ends
/// of each side, a curve's top and bottom, and each join, cap and dash end
/// may make spans narrower than a pixel.
#[derive(Clone, Copy, Debug)]
struct Nib {
    /// Rows and columns its sides reach past the path: half the pen and a
    /// pixel.
    pad: i64,
    /// How far a join or cap reaches from its point: a miter's length at
    /// the limit, else the pad.
    tip: i64,
    /// Rows a miter's tip is narrower than a pixel.
    spike: u64,
    /// Edges a join or cap adds: a round one's arcs and the inner join's
    /// two lines, or a few lines.
    join: u64,
    /// Edges each end of a dash adds.
    cap: u64,
    /// The pattern's length, none when undashed.
    dash_period: f32,
    /// Dashes a period of the pattern holds.
    period: u64,
    /// Whether the dash offset starts the pattern partway through a period,
    /// so that a contour may reach into one more.
    shifted: bool,
    /// Half the pen in user units, and how they map to the device.
    half: f32,
    transform: Transform,
}

impl Nib {
    /// `stroke`'s pen under `transform`.
    fn of(stroke: &Stroke, transform: Transform) -> Self {
        let pen = stroke.width().get() * spread(transform);
        let pad = ceil(pen / 2.0).saturating_add(1);
        // tiny-skia draws a round join or cap as conics, each split into
        // quads until within a quarter pixel: a few more as the pen grows.
        let arcs = whole(pen / 8.0).saturating_add(8);
        // A miter at the ratio `limit` has a half angle whose sine is its
        // inverse; its tip is narrower than a pixel for a pixel over twice
        // that angle's tangent, half the root of `limit² - 1`.
        let limit = stroke.miterlimit().get().clamp(1.0, MITER_RATIO);
        let (tip, spike, join) = match stroke.linejoin() {
            LineJoin::Miter | LineJoin::MiterClip => (
                pad.max(ceil(limit * pen / 2.0).saturating_add(1)),
                whole((limit * limit - 1.0).sqrt() / 2.0).saturating_add(2),
                4,
            ),
            LineJoin::Round => (pad, 0, arcs.saturating_add(2)),
            LineJoin::Bevel => (pad, 0, 3),
        };
        let cap = match stroke.linecap() {
            LineCap::Round => arcs,
            LineCap::Square => 3,
            LineCap::Butt => 1,
        };
        Self {
            pad,
            tip,
            spike,
            join: join.max(cap),
            cap,
            dash_period: stroke.dasharray().map_or(0.0, |array| array.iter().sum()),
            period: stroke
                .dasharray()
                .map_or(0, |array| (array.len() / 2) as u64),
            shifted: shifted(
                stroke,
                stroke.dasharray().map_or(0.0, |array| array.iter().sum()),
            ),
            half: stroke.width().get() / 2.0,
            transform,
        }
    }

    /// Adds the outline along `piece`: both sides, twice that for a curve
    /// whose offset may loop; the join or cap at its end, and at its start
    /// when it starts a contour; a curve's top and bottom; and the ends of
    /// its dashes, spread along it as the pattern repeats.
    fn push(self, edges: &mut time::Edges, piece: Piece) {
        let along = piece.run(self.pad);
        let normal = Point::from_xy(piece.from.y - piece.to.y, piece.to.x - piece.from.x);
        let length = normal.length();
        if piece.curved() || !length.is_normal() {
            let sides = piece.pieces.saturating_mul(4);
            edges.push(time::Run {
                walked: sides,
                held: sides,
                count: sides,
                ..along
            });
        } else {
            // tiny-skia offsets a line by half the pen in user space.
            let offset =
                Point::from_xy(normal.x * self.half / length, normal.y * self.half / length);
            for sign in [1.0, -1.0] {
                let mut ends = [
                    Point::from_xy(
                        piece.from.x + offset.x * sign,
                        piece.from.y + offset.y * sign,
                    ),
                    Point::from_xy(piece.to.x + offset.x * sign, piece.to.y + offset.y * sign),
                ];
                self.transform.map_points(&mut ends);
                edges.push(time::Run::line(ends[0], ends[1]));
            }
        }
        // A miter's tip is narrower than a pixel for `spike` rows, and two
        // corners of each side's end for two rows each.
        let box_rows =
            u64::try_from(self.tip.saturating_mul(2).saturating_add(1)).unwrap_or(u64::MAX);
        let join = |point| time::Run {
            walked: self.join,
            thin: (self.spike + 4).div_ceil(box_rows),
            held: self.join,
            count: self.join,
            ..Piece::around(point, self.tip)
        };
        edges.push(join(piece.end));
        if piece.first {
            edges.push(join(piece.start));
        }
        if piece.curved() {
            for y in [piece.low.y, piece.high.y] {
                let row = Piece::around(Point::from_xy(piece.low.x, y), self.pad);
                edges.push(time::Run {
                    thin: 2,
                    left: along.left,
                    right: along.right,
                    ..row
                });
            }
        }
        if self.dash_period <= 0.0 {
            return;
        }
        // Each period, a part of one included, holds all its dashes,
        // however they are spread through it.
        let ends = whole((piece.length / self.dash_period).min(MAX_DASHES))
            .saturating_add(u64::from(self.shifted && piece.first))
            .saturating_mul(self.period)
            .min(whole(MAX_DASHES))
            .saturating_mul(2);
        if ends == 0 {
            return;
        }
        // An end's edges reach `pad` rows each way, and its two corners
        // are narrower than a pixel for two rows each. Ends lie evenly
        // along the segment, so the rows share them evenly.
        let reach = u64::try_from(self.pad.saturating_mul(2).saturating_add(1)).unwrap_or(u64::MAX);
        let rows = time::span(along.top, along.bottom).max(1);
        let walked = ends
            .saturating_mul(self.cap)
            .saturating_mul(reach)
            .div_ceil(rows);
        let thin = ends.saturating_mul(4).div_ceil(rows);
        let (cell_rows, cell_cols) = edges.cell();
        #[expect(clippy::cast_precision_loss, reason = "a pad stays below 2^24")]
        let near = cell_rows.hypot(cell_cols) + reach as f32;
        let share = (near / piece.device.max(1.0)).min(1.0);
        #[expect(
            clippy::cast_precision_loss,
            reason = "a fraction of at most 2^23 ends"
        )]
        let per_cell = whole(ends as f32 * share).saturating_add(self.period.saturating_mul(2));
        // A cell may hold more than its share: the ends of one period.
        edges.push(time::Run {
            walked,
            thin,
            held: per_cell.saturating_mul(self.cap),
            count: ends.saturating_mul(self.cap),
            ..along
        });
    }
}

/// Whether `data` holds a curve.
fn curved(data: &PathData) -> bool {
    data.segments()
        .any(|segment| matches!(segment, PathSegment::QuadTo(..) | PathSegment::CubicTo(..)))
}

/// What of `stroke` sets the size of its outline.
fn pen(stroke: &Stroke) -> Pen {
    Pen {
        width: stroke.width().get(),
        round: stroke.linejoin() == LineJoin::Round || stroke.linecap() == LineCap::Round,
    }
}

/// Whether tiny-skia draws `path`'s `stroke` under `transform` as a
/// hairline: an anti-aliased pen at most about a pixel wide each way.
fn hairline(path: &Path, stroke: &Stroke, transform: Transform) -> bool {
    if !path.rendering_mode().use_shape_antialiasing() {
        return false;
    }
    let width = stroke.width().get();
    // tiny-skia's quick length: the longer side and half the shorter.
    let reach = |x: f32, y: f32| {
        let (x, y) = (x.abs(), y.abs());
        x.max(y) + x.min(y) / 2.0
    };
    reach(transform.sx * width, transform.ky * width) <= 1.0
        && reach(transform.kx * width, transform.sy * width) <= 1.0
}

/// The most a transform stretches any length: at most the root of the sum
/// of its squared scales and skews.
fn spread(transform: Transform) -> f32 {
    let spread = (transform.sx * transform.sx
        + transform.kx * transform.kx
        + transform.ky * transform.ky
        + transform.sy * transform.sy)
        .sqrt();
    if spread.is_finite() && spread > 0.0 {
        spread
    } else {
        1.0
    }
}

/// Whether a filter must run on its layer uncut, and every layer around
/// it: one asserting its inputs' size panics on a cut layer, and an
/// `feImage`, whose content resvg draws from its subregion's corner within
/// the layer and fits to its region, would draw it moved by the cut,
/// where the plan neither priced it nor fitted its layers.
fn uncut(filter: &filter::Filter) -> bool {
    asserts(filter)
        || filter
            .primitives()
            .iter()
            .any(|primitive| matches!(primitive.kind(), filter::Kind::Image(_)))
}

/// Whether a filter holds a primitive that panics on a cut layer: one that
/// requires its inputs and output to be the region's size.
fn asserts(filter: &filter::Filter) -> bool {
    filter
        .primitives()
        .iter()
        .any(|primitive| asserting(primitive.kind()))
}

/// Whether a primitive of `kind` asserts that its inputs are as large as
/// the region its output takes.
fn asserting(kind: &filter::Kind) -> bool {
    match kind {
        filter::Kind::DiffuseLighting(_)
        | filter::Kind::SpecularLighting(_)
        | filter::Kind::DisplacementMap(_) => true,
        filter::Kind::Composite(composite) => matches!(
            composite.operator(),
            filter::CompositeOperator::Arithmetic { .. }
        ),
        _ => false,
    }
}

/// Refuses a filter resvg would run on a layer of another size than its
/// region, `transform` mapping it to the device, when a primitive that
/// asserts its inputs' size reads one as large as the layer: resvg fits a
/// layer of `bbox`, its filters' regions joined, to its window as
/// `fitted`, and the region is the filter's own.
///
/// # Errors
///
/// [`Limit::Memory`] for such a filter, which panics.
fn matched(
    filter: &filter::Filter,
    transform: Transform,
    bbox: NonZeroRect,
    fitted: Extent,
) -> Result<(), ProviderError> {
    // resvg skips a layer its window leaves nothing of.
    if !asserts(filter) || fitted.left >= fitted.right || fitted.top >= fitted.bottom {
        return Ok(());
    }
    let shifted = moved_to(transform, bbox, (fitted.left, fitted.top));
    // A region that does not transform fails the filter before it runs.
    let Some(region) = filter.rect().transform(shifted) else {
        return Ok(());
    };
    let region = int_rect(region)?;
    let sized = (u64::from(region.width()), u64::from(region.height()));
    if sized == (fitted.cols(), fitted.rows()) || !reads_layer(filter) {
        Ok(())
    } else {
        Err(beyond())
    }
}

/// Whether resvg, whose transform reaches `rect` through `shifts` moves of
/// whole pixels made in `f32` that the plan's `transform` does not make,
/// may round it into other whole pixels than the plan: its corner or its
/// size within the error those moves may add of a whole pixel, unless
/// every term mapping it is a multiple of 2^-6 within 2^15, which such
/// moves leave exact.
fn drifts(rect: NonZeroRect, transform: Transform, shifts: u64) -> bool {
    let ts = transform;
    let corners = [
        (rect.left(), rect.top()),
        (rect.right(), rect.top()),
        (rect.left(), rect.bottom()),
        (rect.right(), rect.bottom()),
    ];
    let exact = corners.iter().all(|&(x, y)| {
        let (x, y) = (f64::from(x), f64::from(y));
        [
            x * f64::from(ts.sx),
            y * f64::from(ts.kx),
            f64::from(ts.tx),
            x * f64::from(ts.ky),
            y * f64::from(ts.sy),
            f64::from(ts.ty),
        ]
        .iter()
        .all(|term| (term * 64.0).fract() == 0.0 && term.abs() < 32_768.0)
    });
    let Some(mapped) = rect.transform(ts).filter(|_| !exact) else {
        return false;
    };
    let magnitude = [
        mapped.left(),
        mapped.right(),
        mapped.top(),
        mapped.bottom(),
        ts.tx,
        ts.ty,
    ]
    .iter()
    .fold(1.0f32, |most, value| most.max(value.abs()));
    // Each move rounds by at most a step of the largest value it meets, a
    // few times that of the layer's coordinates.
    #[expect(clippy::cast_precision_loss, reason = "a count of layers")]
    let slack = shifts as f32 * 4.0 * magnitude * f32::EPSILON;
    let near = |value: f32| (value - value.round()).abs() <= slack;
    near(mapped.left()) || near(mapped.top()) || near(mapped.width()) || near(mapped.height())
}

/// Whether `group` holds a layer whose filter asserts its inputs' size,
/// through its groups, text, paints, clip paths, masks and the content of
/// its `feImage` elements.
fn holds_asserting(group: &Group) -> bool {
    group.children().iter().any(|node| match node {
        Node::Group(group) => {
            group.filters().iter().any(|filter| {
                asserts(filter)
                    || filter.primitives().iter().any(|primitive| {
                        matches!(primitive.kind(), filter::Kind::Image(image) if holds_asserting(image.root()))
                    })
            }) || group.clip_path().is_some_and(|clip| holds_asserting(clip.root()))
                || group.mask().is_some_and(|mask| {
                    holds_asserting(mask.root())
                        || mask.mask().is_some_and(|inner| holds_asserting(inner.root()))
                })
                || holds_asserting(group)
        }
        Node::Path(path) => [path.fill().map(|fill| fill.paint()), path.stroke().map(|stroke| stroke.paint())]
            .into_iter()
            .flatten()
            .any(|paint| matches!(paint, Paint::Pattern(pattern) if holds_asserting(pattern.root()))),
        Node::Image(_) => false,
        Node::Text(text) => holds_asserting(text.flattened()),
    })
}

/// `transform` as resvg moves a layer of `bbox` to its fitted `corner`
/// before running its filters, in `f32` as it subtracts.
fn moved_to(transform: Transform, bbox: NonZeroRect, corner: (i64, i64)) -> Transform {
    #[expect(clippy::cast_precision_loss, reason = "as resvg converts the corner")]
    let corner = (corner.0 as f32, corner.1 as f32);
    let shift = (
        bbox.x() - (bbox.x() - corner.0),
        bbox.y() - (bbox.y() - corner.1),
    );
    Transform::from_translate(-shift.0, -shift.1).pre_concat(transform)
}

/// Whether a primitive of `filter` that asserts its inputs' size reads the
/// layer, or a result as large as it: the source, or what a primitive that
/// keeps its input's size made of it. The rest make their result the
/// region's size.
fn reads_layer(filter: &filter::Filter) -> bool {
    let mut layered: Vec<(&str, bool)> = Vec::new();
    for primitive in filter.primitives() {
        // resvg takes an unknown name for the source.
        let of = |input: &filter::Input| match input {
            filter::Input::SourceGraphic | filter::Input::SourceAlpha => true,
            filter::Input::Reference(name) => layered
                .iter()
                .rev()
                .find(|(result, _)| *result == name.as_str())
                .is_none_or(|&(_, layer)| layer),
        };
        let kind = primitive.kind();
        let (reads, keeps) = match kind {
            filter::Kind::Blend(blend) => (of(blend.input1()) || of(blend.input2()), false),
            filter::Kind::Composite(composite) => {
                (of(composite.input1()) || of(composite.input2()), false)
            }
            filter::Kind::DisplacementMap(map) => (of(map.input1()) || of(map.input2()), false),
            filter::Kind::Merge(merge) => (merge.inputs().iter().any(of), false),
            filter::Kind::Tile(tile) => (of(tile.input()), false),
            filter::Kind::DiffuseLighting(lighting) => (of(lighting.input()), false),
            filter::Kind::SpecularLighting(lighting) => (of(lighting.input()), false),
            filter::Kind::DropShadow(shadow) => (of(shadow.input()), true),
            filter::Kind::GaussianBlur(blur) => (of(blur.input()), true),
            filter::Kind::Offset(offset) => (of(offset.input()), true),
            filter::Kind::ComponentTransfer(transfer) => (of(transfer.input()), true),
            filter::Kind::ColorMatrix(matrix) => (of(matrix.input()), true),
            filter::Kind::ConvolveMatrix(convolve) => (of(convolve.input()), true),
            filter::Kind::Morphology(morphology) => (of(morphology.input()), true),
            filter::Kind::Flood(_) | filter::Kind::Image(_) | filter::Kind::Turbulence(_) => {
                (false, false)
            }
        };
        if reads && asserting(kind) {
            return true;
        }
        layered.push((primitive.result(), reads && keeps));
    }
    false
}

/// What a pixel of `paint` costs.
fn paint_nanos(paint: &Paint) -> u64 {
    match paint {
        Paint::Color(_) => time::SOLID_NANOS,
        Paint::LinearGradient(gradient) => time::gradient_nanos(gradient.stops().len()),
        Paint::RadialGradient(gradient) => time::gradient_nanos(gradient.stops().len()),
        Paint::Pattern(_) => time::PATTERN_NANOS,
    }
}

/// Dashes tiny-skia cuts `data` into, none when undashed.
///
/// tiny-skia gives up dashing once the contours' lengths, at the pattern's
/// average density, pass a million dashes. Below that, each contour holds
/// every dash of each period it reaches into, a part of one included,
/// however unevenly the pattern spreads them: a few long gaps after many
/// short dashes make many more than the average.
///
/// # Errors
///
/// [`Limit::Deadline`] for a pattern with an interval too short to move
/// tiny-skia's single precision distance along a contour, which it would
/// walk without end.
fn dashes(data: &PathData, stroke: &Stroke) -> Result<u64, ProviderError> {
    let Some(array) = stroke.dasharray() else {
        return Ok(0);
    };
    let period: f32 = array.iter().sum();
    let pairs = (array.len() / 2) as u64;
    let shortest = array
        .iter()
        .copied()
        .filter(|&interval| interval > 0.0)
        .fold(f32::INFINITY, f32::min);
    // A pattern its offset starts partway through may begin a contour in
    // one period and end it in another.
    let shifted = u64::from(shifted(stroke, period));
    let (mut average, mut count, mut longest) = (0.0f32, 0u64, 0.0f32);
    for contour in contour_lengths(data) {
        #[expect(clippy::cast_precision_loss, reason = "an estimate, as tiny-skia's")]
        let share = contour * pairs as f32 / period;
        average += share;
        if contour > 0.0 {
            let periods = whole(contour / period).saturating_add(shifted);
            count = count.saturating_add(periods.saturating_mul(pairs));
        }
        longest = longest.max(contour);
    }
    if average > MAX_DASHES {
        return Ok(whole(MAX_DASHES));
    }
    if shortest * DASH_STEPS < longest {
        return Err(ProviderError::LimitExceeded(Limit::Deadline));
    }
    Ok(count)
}

/// Whether `stroke`'s dash offset starts its pattern of length `period`
/// partway through a period.
fn shifted(stroke: &Stroke, period: f32) -> bool {
    period > 0.0 && stroke.dashoffset().rem_euclid(period) != 0.0
}

/// A float cast as resvg casts it: saturating, nothing for not a number.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "mirrors resvg's own saturating cast"
)]
fn saturating_u32(value: f32) -> u32 {
    value as u32
}

/// Segments of a path, closes included.
fn segments(data: &PathData) -> u64 {
    data.segments()
        .filter(|segment| !matches!(segment, PathSegment::MoveTo(_)))
        .count() as u64
}

/// tiny-skia's resolution scale for a transform: the longer column.
fn resolution(transform: Transform) -> f32 {
    let x = Point::from_xy(transform.sx, transform.kx).length();
    let y = Point::from_xy(transform.ky, transform.sy).length();
    let scale = x.max(y);
    if x.is_finite() && y.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    }
}

/// At least the length of each contour: chords of lines, control polygons
/// of curves, and each close back to its start.
fn contour_lengths(data: &PathData) -> Vec<f32> {
    let mut lengths = vec![0.0f32];
    let (mut start, mut at) = (Point::zero(), Point::zero());
    for segment in data.segments() {
        let points = match segment {
            PathSegment::MoveTo(to) => {
                (start, at) = (to, to);
                lengths.push(0.0);
                continue;
            }
            PathSegment::LineTo(to) => [to, to, to],
            PathSegment::QuadTo(control, to) => [control, to, to],
            PathSegment::CubicTo(first, second, to) => [first, second, to],
            PathSegment::Close => [start, start, start],
        };
        let length = lengths.last_mut().expect("lengths start with one");
        for to in points {
            *length += at.distance(to);
            at = to;
        }
    }
    lengths
}

/// A count rounded up, nothing when it is not a number.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "`as` saturates, and the counts are bounded before casting"
)]
fn whole(count: f32) -> u64 {
    count.ceil() as u64
}

/// A raster as resvg decodes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Raster {
    /// The size it decodes at.
    pub size: (u32, u32),
    /// What decoding it holds at once.
    pub bytes: u64,
    /// What the codec builds besides pixels, which decoding takes time to
    /// write: a lossless WebP's prefix codes, a lossy one's planes and its
    /// copies of the partitions.
    pub built: u64,
}

/// What png 0.17 holds besides rows and inflated data, measured at 104,010
/// bytes: a read buffer and a chunk buffer of 32 KiB each, and the
/// inflater.
pub(super) const PNG_DECODER_BYTES: u64 = 128 << 10;
/// The most inflated data png 0.17 keeps in each of its two buffers: its
/// output, which doubles to 256 KiB before it is compacted, and the rows
/// waiting to be unfiltered, which take all of one call's output.
pub(super) const PNG_INFLATED_BYTES: u64 = 256 << 10;
/// What zune-jpeg 0.5 holds besides its buffers, measured at 4,626 bytes.
pub(super) const JPEG_DECODER_BYTES: u64 = 16 << 10;
/// What zune-jpeg 0.5 holds a column of whole blocks: each of up to four
/// components keeps a row of blocks of coefficients and the rows it
/// upsamples, about 240 bytes; 342 were measured.
pub(super) const JPEG_COLUMN_BYTES: u64 = 1 << 10;
/// The most rows and columns zune-jpeg pads an image by: a block row or
/// column of the tallest and widest sampling, four blocks.
pub(super) const JPEG_PADDING: u32 = 31;
/// What gif 0.14 holds besides the frame, measured at 37,706 bytes.
pub(super) const GIF_DECODER_BYTES: u64 = 48 << 10;
/// What image-webp holds besides the buffers priced, measured at 561 bytes.
pub(super) const WEBP_DECODER_BYTES: u64 = 4 << 10;

/// The size resvg decodes a raster at, and what decoding it holds: the
/// raster beside the pixmap it becomes and the codec's own buffers.
/// `embedded::png`, `jpeg` and `gif` have cut it to what the codec draws
/// from. png keeps two raw rows, and inflated data in two buffers.
/// zune-jpeg pads the image to whole
/// blocks, keeps a row of blocks a component, and when the scans are
/// progressive or split, every component's coefficients, two bytes a
/// sample. A GIF decodes its first frame at that frame's size, whatever its
/// screen. A WebP holds five times its RGBA: a lossy frame decodes through
/// YUV and an alpha plane decoded as lossless RGBA, and an animation
/// composites onto a canvas of its own. Beside that, the lossless decoder
/// holds its prefix codes, and the lossy one copies of its partitions, both
/// of which a stream can make far larger than its pixels. image-webp sizes
/// a lossy frame from the frame's own header before comparing it with the
/// image's, so the two must agree. `None` for a raster that does not read
/// so.
pub(super) fn raster(kind: &ImageKind) -> Option<Raster> {
    let side = |length: usize| u32::try_from(length).unwrap_or(u32::MAX);
    let (size, bytes) = match kind {
        ImageKind::PNG(data) => {
            // `IHDR`, first and whole.
            let header = data.get(16..29)?;
            let number = |at: usize| {
                u32::from_be_bytes([header[at], header[at + 1], header[at + 2], header[at + 3]])
            };
            let (width, height) = (number(0), number(4));
            let channels: u64 = match header[9] {
                0 | 3 => 1,
                2 => 3,
                4 => 2,
                6 => 4,
                _ => return None,
            };
            // A raw row, its filter byte included, as png sizes it; an
            // interlaced image is sized at twice its rows.
            let row = (u64::from(width) * channels * u64::from(header[8])).div_ceil(8) + 1;
            let inflated = u64::from(height)
                .saturating_mul(row)
                .saturating_mul(if header[12] == 0 { 1 } else { 2 });
            let bytes = rgba(width, height)
                .saturating_mul(3)
                .saturating_add(row.saturating_mul(2))
                .saturating_add(PNG_DECODER_BYTES)
                .saturating_add(inflated.min(PNG_INFLATED_BYTES).saturating_mul(2));
            ((width, height), bytes)
        }
        ImageKind::JPEG(data) => {
            let size = imagesize::blob_size(data).ok()?;
            let (width, height) = (side(size.width), side(size.height));
            let padded = (
                width.saturating_add(JPEG_PADDING),
                height.saturating_add(JPEG_PADDING),
            );
            // The RGBA it decodes to, and four components' coefficients.
            let bytes = rgba(width, height)
                .saturating_add(rgba(padded.0, padded.1).saturating_mul(2))
                .saturating_add(u64::from(padded.0) * JPEG_COLUMN_BYTES)
                .saturating_add(JPEG_DECODER_BYTES);
            ((width, height), bytes)
        }
        ImageKind::GIF(data) => {
            let mut options = gif::DecodeOptions::new();
            options.skip_frame_decoding(true);
            let mut decoder = options.read_info(data.as_slice()).ok()?;
            let frame = decoder.next_frame_info().ok()??;
            let size = (u32::from(frame.width), u32::from(frame.height));
            let bytes = rgba(size.0, size.1)
                .saturating_mul(3)
                .saturating_add(GIF_DECODER_BYTES);
            (size, bytes)
        }
        ImageKind::WEBP(data) => {
            let mut decoder = image_webp::WebPDecoder::new(Cursor::new(data.as_slice())).ok()?;
            let size = decoder.dimensions();
            let lossy = if decoder.is_animated() || decoder.is_lossy() {
                crate::check_webp_frame(Cursor::new(data.as_slice()), size, decoder.is_animated())
                    .ok()?
            } else {
                None
            };
            let codes = crate::vp8l::image_peak(Cursor::new(data.as_slice()), size).ok()?;
            let built = codes.saturating_add(lossy.map_or(0, crate::Keyframe::decoding_bytes));
            return Some(Raster {
                size,
                bytes: rgba(size.0, size.1)
                    .saturating_mul(5)
                    .saturating_add(built)
                    .saturating_add(WEBP_DECODER_BYTES),
                built,
            });
        }
        ImageKind::SVG(_) => return None,
    };
    Some(Raster {
        size,
        bytes,
        built: 0,
    })
}

/// Bytes of a premultiplied RGBA pixmap.
fn rgba(width: u32, height: u32) -> u64 {
    (u64::from(width) * u64::from(height)).saturating_mul(4)
}

/// `rect` in whole pixels as tiny-skia's `to_int_rect` rounds it, which
/// panics, and resvg with it, for a box past the reach of an `i32`, once
/// resvg has moved it as far as `reach` and any layer's origin: within
/// [`MAX_REACH`] of the origin.
///
/// # Errors
///
/// [`Limit::Memory`] for a box farther out, larger than anything drawn.
fn bounded(rect: NonZeroRect, reach: f32) -> Result<IntRect, ProviderError> {
    let within = |low: f32, high: f32| low - reach >= -MAX_REACH && high + reach <= MAX_REACH;
    if !(within(rect.left(), rect.right()) && within(rect.top(), rect.bottom())) {
        return Err(beyond());
    }
    int_rect(rect)
}

/// A value of the render past what resvg can compute: refused as larger
/// than anything drawn.
fn beyond() -> ProviderError {
    ProviderError::LimitExceeded(Limit::Memory)
}

/// Refuses a primitive of `kind`, under `transform` over `region`, whose
/// values resvg 0.46 would compute past `i32` pixels or into a value that
/// is not finite, where its arithmetic, rounding or assertions panic.
///
/// # Errors
///
/// [`Limit::Memory`] for such a primitive.
fn computable(
    kind: &filter::Kind,
    transform: Transform,
    region: IntRect,
) -> Result<(), ProviderError> {
    let (sx, sy) = transform.get_scale();
    // A deviation, radius or offset on the device: a box blur's widths
    // and a morphology window add to it in `i32`, and an offset image is
    // placed with `to_int_rect`.
    let device = |x: f32, y: f32| {
        let (x, y) = ((x * sx).abs(), (y * sy).abs());
        if x <= MAX_REACH && y <= MAX_REACH {
            Ok(())
        } else {
            Err(beyond())
        }
    };
    // Sums of values over colours within 0 and 1 stay finite.
    let finite = |values: &[f32]| {
        let sum: f64 = values.iter().map(|value| f64::from(value.abs())).sum();
        if sum <= f64::from(f32::MAX) / 4.0 {
            Ok(())
        } else {
            Err(beyond())
        }
    };
    match kind {
        filter::Kind::GaussianBlur(blur) => device(blur.std_dev_x().get(), blur.std_dev_y().get()),
        filter::Kind::DropShadow(shadow) => {
            device(shadow.std_dev_x().get(), shadow.std_dev_y().get())?;
            device(shadow.dx(), shadow.dy())
        }
        filter::Kind::Offset(offset) => device(offset.dx(), offset.dy()),
        filter::Kind::Morphology(morphology) => {
            device(morphology.radius_x().get(), morphology.radius_y().get())
        }
        filter::Kind::DisplacementMap(map) => device(map.scale(), map.scale()),
        filter::Kind::Turbulence(turbulence) => turbulent(turbulence, transform, region),
        filter::Kind::ComponentTransfer(transfer) => [
            transfer.func_r(),
            transfer.func_g(),
            transfer.func_b(),
            transfer.func_a(),
        ]
        .into_iter()
        .try_for_each(|function| match function {
            filter::TransferFunction::Identity => Ok(()),
            // A discrete function's output is one of its values.
            filter::TransferFunction::Discrete(values) => {
                if values.iter().all(|value| value.is_finite()) {
                    Ok(())
                } else {
                    Err(beyond())
                }
            }
            filter::TransferFunction::Table(values) => finite(values),
            filter::TransferFunction::Linear { slope, intercept } => finite(&[*slope, *intercept]),
            // Zero to a negative power is infinite.
            filter::TransferFunction::Gamma {
                amplitude,
                exponent,
                offset,
            } => {
                if exponent.is_sign_negative() && *exponent != 0.0 {
                    return Err(beyond());
                }
                finite(&[*amplitude, *offset])
            }
        }),
        filter::Kind::ColorMatrix(matrix) => match matrix.kind() {
            filter::ColorMatrixKind::Matrix(values) => values.chunks(5).try_for_each(&finite),
            filter::ColorMatrixKind::Saturate(value) => finite(&[value.get(), value.get()]),
            // The angle's cosine and sine.
            filter::ColorMatrixKind::HueRotate(angle) => {
                if angle.is_finite() {
                    Ok(())
                } else {
                    Err(beyond())
                }
            }
            filter::ColorMatrixKind::LuminanceToAlpha => Ok(()),
        },
        filter::Kind::Composite(composite) => match composite.operator() {
            filter::CompositeOperator::Arithmetic { k1, k2, k3, k4 } => finite(&[k1, k2, k3, k4]),
            _ => Ok(()),
        },
        // Each output sums the kernel's products in `f32`, then divides
        // the sum by the divisor and adds the bias, the alpha's times the
        // bias again.
        filter::Kind::ConvolveMatrix(convolve) => {
            let matrix = convolve.matrix();
            // usvg multiplies the order's sides in `u32`, which wraps in a
            // release build, and resvg reads every cell of both sides.
            if matrix.data().len() as u64 != u64::from(matrix.columns()) * u64::from(matrix.rows())
            {
                return Err(beyond());
            }
            let kernel: f64 = matrix
                .data()
                .iter()
                .map(|value| f64::from(value.abs()))
                .sum();
            let alpha = kernel / f64::from(convolve.divisor().get().abs())
                + f64::from(convolve.bias().abs());
            let colour = alpha * (1.0 + f64::from(convolve.bias().abs()));
            if kernel.max(colour) <= f64::from(f32::MAX) / 4.0 {
                Ok(())
            } else {
                Err(beyond())
            }
        }
        filter::Kind::DiffuseLighting(lighting) => lit(
            Lighting {
                surface_scale: lighting.surface_scale(),
                constant: lighting.diffuse_constant(),
                exponent: 1.0,
                light: lighting.light_source(),
            },
            transform,
            region,
        ),
        filter::Kind::SpecularLighting(lighting) => lit(
            Lighting {
                surface_scale: lighting.surface_scale(),
                constant: lighting.specular_constant(),
                exponent: lighting.specular_exponent(),
                light: lighting.light_source(),
            },
            transform,
            region,
        ),
        _ => Ok(()),
    }
}

/// The largest surface scale whose normals resvg squares within `f32`:
/// each normal is at most twice the scale on an axis.
const MAX_SURFACE_SCALE: f32 = 1e15;
/// The farthest from a region's corner, on any axis, a light may lie for
/// resvg's vector from it to each pixel to square within `f32`, the
/// region's size and the surface's height added: `f32::MAX.sqrt() / 8`.
const MAX_LIGHT_REACH: f64 = 2.3e18;
/// The largest spot light exponent resvg raises a cosine to: a cosine
/// rounds to at most 1 + 2^-21, which this exponent keeps within 1.04.
const MAX_SPOT_EXPONENT: f32 = 65_536.0;

/// What of a lighting primitive resvg computes with.
struct Lighting {
    surface_scale: f32,
    constant: f32,
    /// The specular exponent, 1 for diffuse lighting.
    exponent: f32,
    light: filter::LightSource,
}

/// Refuses lighting whose values resvg would compute into a value that is
/// not finite, under `transform` over `region`: a surface scale it squares
/// unscaled, a constant it multiplies every channel by, a cosine raised to
/// a fraction, which is not a number for the negative cosines steep edges
/// make, or a light so far that its distance squared is not finite.
fn lit(lighting: Lighting, transform: Transform, region: IntRect) -> Result<(), ProviderError> {
    let exponent = lighting.exponent;
    let whole = exponent.fract() == 0.0 || exponent.to_bits().abs_diff(1f32.to_bits()) <= 4;
    if !(lighting.surface_scale.abs() <= MAX_SURFACE_SCALE
        && lighting.constant.abs() <= f32::MAX / 512.0
        && whole)
    {
        return Err(beyond());
    }
    // resvg maps a light's point, takes the region's corner from it (the
    // left edge from both coordinates of a spot light) and scales its
    // height by the transform's mean diagonal.
    let ts = transform;
    let (left, top) = (f64::from(region.x()), f64::from(region.y()));
    // In `f32`, as resvg computes it: its squares may pass any `f32`.
    let height = (ts.sx * ts.sx + ts.sy * ts.sy).sqrt() / std::f32::consts::SQRT_2;
    let near = |x: f32, y: f32, z: f32, from_y: f64| {
        let finite = (x * ts.sx + y * ts.kx + ts.tx).is_finite()
            && (x * ts.ky + y * ts.sy + ts.ty).is_finite()
            && (z * height).is_finite();
        let mapped_x =
            f64::from(x) * f64::from(ts.sx) + f64::from(y) * f64::from(ts.kx) + f64::from(ts.tx);
        let mapped_y =
            f64::from(x) * f64::from(ts.ky) + f64::from(y) * f64::from(ts.sy) + f64::from(ts.ty);
        finite
            && (mapped_x - left).abs() <= MAX_LIGHT_REACH
            && (mapped_y - from_y).abs() <= MAX_LIGHT_REACH
            && (f64::from(z) * f64::from(height)).abs() <= MAX_LIGHT_REACH
    };
    let reachable = match lighting.light {
        filter::LightSource::DistantLight(light) => {
            light.azimuth.is_finite() && light.elevation.is_finite()
        }
        filter::LightSource::PointLight(light) => near(light.x, light.y, light.z, top),
        filter::LightSource::SpotLight(light) => {
            near(light.x, light.y, light.z, left)
                && near(
                    light.points_at_x,
                    light.points_at_y,
                    light.points_at_z,
                    left,
                )
                && light.specular_exponent.get() <= MAX_SPOT_EXPONENT
                && light.limiting_cone_angle.is_none_or(f32::is_finite)
        }
    };
    if reachable { Ok(()) } else { Err(beyond()) }
}

/// Refuses turbulence whose integer lattice resvg would push past `i32`:
/// a seed it negates, a noise coordinate past the lattice's range at the
/// last octave, or a stitching tile that doubles past it.
fn turbulent(
    turbulence: &filter::Turbulence,
    transform: Transform,
    region: IntRect,
) -> Result<(), ProviderError> {
    if turbulence.seed() == i32::MIN {
        return Err(beyond());
    }
    let octaves = turbulence.num_octaves();
    if octaves == 0 {
        return Ok(());
    }
    let (sx, sy) = transform.get_scale();
    let limit = f64::from(i32::MAX) - 4096.0 - 2.0;
    let doubled = 2f64.powi(i32::try_from(octaves - 1).unwrap_or(i32::MAX));
    let axis = |start: i32, size: u32, offset: f32, scale: f32, frequency: f32| {
        let size = f64::from(size);
        // One pixel more each way, for how the layer's shift rounds.
        let from = f64::from(start) - f64::from(offset) - 1.0;
        let farthest = from.abs().max((from + size + 2.0).abs()) / f64::from(scale.abs());
        let mut frequency = f64::from(frequency);
        if turbulence.stitch_tiles() && frequency != 0.0 {
            // Stitching rounds the frequency to whole tiles, up at most.
            frequency += 1.0 / size;
            let width = size * frequency + 0.5;
            let wrap = size * frequency + 4096.0 + width;
            if width * doubled * 2.0 > f64::from(i32::MAX)
                || 2.0 * (4096.0 + (wrap - 4096.0) * doubled) > f64::from(i32::MAX)
            {
                return false;
            }
        }
        let reach = farthest * frequency * doubled;
        reach.is_finite() && reach <= limit
    };
    // resvg draws nothing when either scale is within four steps of
    // zero.
    if approx_zero(sx) || approx_zero(sy) {
        return Ok(());
    }
    // A gradient of no length normalizes into values that are not numbers.
    if flat_gradient(turbulence.seed()) {
        return Err(beyond());
    }
    if axis(
        region.x(),
        region.width(),
        transform.tx,
        sx,
        turbulence.base_frequency_x().get(),
    ) && axis(
        region.y(),
        region.height(),
        transform.ty,
        sy,
        turbulence.base_frequency_y().get(),
    ) {
        Ok(())
    } else {
        Err(beyond())
    }
}
/// Whether `value` is zero as float-cmp's `approx_zero_ulps(4)` finds it:
/// zero, or positive and within four steps of it.
fn approx_zero(value: f32) -> bool {
    value == 0.0 || (value.is_sign_positive() && value.to_bits() <= 4)
}

/// Whether resvg's turbulence lattice for `seed` holds a gradient of no
/// length: its random sequence, from the seed as resvg starts it, gives
/// each of 256 gradients of each of four channels two coordinates.
fn flat_gradient(seed: i32) -> bool {
    const MODULUS: i32 = 2_147_483_647;
    // Park and Miller's sequence, by Schrage's method, as resvg runs it.
    let random = |seed: i32| {
        let next = 16_807 * (seed % 127_773) - 2_836 * (seed / 127_773);
        if next <= 0 { next + MODULUS } else { next }
    };
    let mut seed = seed;
    if seed <= 0 {
        seed = -seed % (MODULUS - 1) + 1;
    }
    seed = seed.min(MODULUS - 1);
    for _ in 0..4 * 256 {
        seed = random(seed);
        let x = seed % 512 - 256;
        seed = random(seed);
        let y = seed % 512 - 256;
        if x == 0 && y == 0 {
            return true;
        }
    }
    false
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "mirrors tiny-skia's own saturating cast"
)]
fn int_rect(rect: NonZeroRect) -> Result<IntRect, ProviderError> {
    IntRect::from_xywh(
        rect.x().floor() as i32,
        rect.y().floor() as i32,
        (rect.width().ceil() as u32).max(1),
        (rect.height().ceil() as u32).max(1),
    )
    .ok_or(ProviderError::LimitExceeded(Limit::Memory))
}

/// Whole pixels as resvg rounds a device length; `as` saturates as there.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "mirrors resvg's own saturating cast"
)]
fn pixels(length: f32) -> u32 {
    length.round() as u32
}

#[cfg(test)]
mod tests;
