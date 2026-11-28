//! What resvg 0.46 spends to render a tree, over all its bands.
//!
//! resvg renders the whole tree once per band and culls nothing. Every node
//! is visited, every path is transformed and clipped, every stroke is
//! stroked, every pattern tile is rendered and every embedded raster is
//! decoded again in each band that reaches it. Then each pixel costs what
//! its paint, layer, clip, mask and filters cost. Each row of a path costs
//! what its edges cost: tiny-skia's anti-aliasing walks every edge four
//! times a row, a span narrower than a pixel restarts its run search from
//! the row's start, so a row crossed by many such edges costs the square
//! of their number, and edges that cross are moved past one another in
//! the sorted edge list. A pen at most a pixel wide is drawn as a hairline,
//! without edges, and a wider pen's spans are narrower than a pixel only
//! near the corners and tips of its outline.
//!
//! A band of `R` rows fits each layer to a window five bands tall around
//! its parent's origin, and a nested layer's window follows its parent's
//! cut origin. So a row of a node `d` layers deep is drawn by at most `5d`
//! bands, and never by more bands than render the node.
//!
//! The constants are the nanoseconds resvg 0.46 took, built for release,
//! measured as the best of three to five renders at 512, 1,024 and 2,048
//! pixels square while other work ran on the machine, and rounded up by
//! about half again or more. A cost that grows with memory traffic was
//! taken at 2,048 pixels square, where nothing fits in cache.

use resvg::tiny_skia::Point;
use resvg::usvg::{ImageKind, filter};

/// A render set up on a thread of its own: 28,400 for an empty document.
pub(super) const RENDER_NANOS: u64 = 65_536;
/// A pixel of a band allocated, cleared, demultiplied and copied out: 2.5
/// to 4.1.
pub(super) const BAND_PIXEL_NANOS: u64 = 8;
/// A node visited in a band: 396 for a small rectangle inside it, 313 for
/// one outside, 243 for a plain group around one, 67 for a layer outside
/// its window.
pub(super) const NODE_NANOS: u64 = 512;
/// A path segment transformed and clipped in a band: 10.4 for a line and
/// 17.5 for a cubic when the band crosses the path, 1.1 and 3.1 beside it.
pub(super) const SEGMENT_NANOS: u64 = 24;
/// A segment's edges built inside its target: 37 for a line, 97 for a
/// cubic.
pub(super) const PIECE_NANOS: u64 = 128;
/// An outline verb the stroker makes in a band: 51 for lines and curves
/// with any join or cap, 24 for the many short pieces of a dashed path.
pub(super) const STROKE_NANOS: u64 = 64;
/// A dash cut and stroked in a band: 34 for each of the verbs dashing
/// makes, about three a dash, and 24 for each of the six outline verbs a
/// dash then strokes into.
pub(super) const DASH_NANOS: u64 = 256;
/// An edge walked across a row: 45 to 93 with up to 128 edges a row,
/// coverage of the pixels it crosses included.
pub(super) const EDGE_NANOS: u64 = 128;
/// A step of the run search, per edge and edge (or pixel) before it in a
/// row of sub-pixel spans: 0.6 to 1.1, from 2,048 to 8,192 edges a row.
pub(super) const RUN_NANOS: u64 = 2;
/// A pair of edges crossing, one moved back past the other in the sorted
/// edge list: 1.7 to 3.9, from 2,000 to 128,000 edges crossing within 1 to
/// 64 rows.
pub(super) const CROSSING_NANOS: u64 = 8;
/// A pixel step of a hairline, a pen at most a pixel wide drawn without
/// edges: 22 to 32.
pub(super) const HAIRLINE_NANOS: u64 = 64;
/// A pixel of a solid fill: 1.3 translucent, 0.07 opaque.
pub(super) const SOLID_NANOS: u64 = 2;
/// A pixel of a linear or radial gradient: 2.8 to 6.7 with up to 16
/// stops, any spread and focus.
pub(super) const GRADIENT_NANOS: u64 = 12;
/// Stops a gradient pixel searches for each nanosecond: past 16 stops each
/// costs 0.059, so 4,096 stops took 242 a pixel.
pub(super) const STOPS_PER_NANO: u64 = 12;
/// A pixel of a pattern's tile drawn bicubic: 33 rotated, 3.5 unscaled.
pub(super) const PATTERN_NANOS: u64 = 48;
/// A pixel of a tile allocated and cleared in a band, before its content:
/// 1.3 to 2.1 with a translucent rectangle filling it.
pub(super) const TILE_NANOS: u64 = 2;
/// A pixel of an embedded raster drawn: 22 to 24 bicubic, scaled or
/// rotated, 3 to 5.6 unscaled or nearest.
pub(super) const IMAGE_DRAW_NANOS: u64 = 40;
/// Decoding any embedded raster, besides its pixels: a 1 by 1 PNG took
/// 1,946.
pub(super) const IMAGE_NANOS: u64 = 4_096;
/// Bytes a codec builds besides pixels in a nanosecond: image-webp built
/// the prefix codes of lossless streams at 0.25 to 0.28 ns a byte, over 7
/// to 91 MB of them.
pub(super) const BUILT_BYTES_PER_NANO: u64 = 2;
/// A layer set up in a band: 643 beside its content.
pub(super) const LAYER_NANOS: u64 = 2_048;
/// A pixel of a layer allocated, cleared and touched: 0.7 to 1.3.
pub(super) const LAYER_PIXEL_NANOS: u64 = 2;
/// A pixel of a layer composited onto its parent: 3.6 to 3.8 normal or
/// translucent, 6.1 soft light, 6.5 to 7.0 hue, saturation, colour and
/// luminosity.
pub(super) const COMPOSITE_NANOS: u64 = 8;
/// A pixel of a layer a clip path is applied to: 3.5 for each clip, its
/// own clip and each clipped child of it.
pub(super) const CLIP_NANOS: u64 = 8;
/// A pixel of a layer a mask is applied to: 5.9 luminance, 3.9 alpha.
pub(super) const MASK_NANOS: u64 = 16;
/// A pixel of a filter region set up in a band, its source copied and its
/// result applied: 6.4 to 7.3.
pub(super) const FILTER_NANOS: u64 = 16;
/// A pixel of a primitive whose work per pixel is fixed: at most 49
/// (specular lighting), then 33 (component transfer, a 3 by 3
/// convolution).
pub(super) const PRIMITIVE_NANOS: u64 = 64;
/// A pixel of a Gaussian blur resvg runs as a box blur, a deviation of 2
/// or more on either axis: 24 to 74.
pub(super) const BOX_BLUR_NANOS: u64 = 128;
/// A pixel of a Gaussian blur resvg runs as an IIR filter, deviations
/// below 2: 359 to 482, 95 to 108 along one axis only.
pub(super) const IIR_BLUR_NANOS: u64 = 768;
/// A pixel of each `feMergeNode`'s input copied, converted and drawn: 6.7
/// to 7.6, and 21 under heavier load.
pub(super) const MERGE_NANOS: u64 = 32;
/// A pixel of each turbulence octave: 24, and 42 stitched.
pub(super) const OCTAVE_NANOS: u64 = 64;
/// A pixel of each cell of a morphology window: 0.77 to 0.85.
pub(super) const WINDOW_NANOS: u64 = 9;
/// A pixel of each cell of a convolution kernel: 1.6 to 1.8.
pub(super) const KERNEL_NANOS: u64 = 3;
/// A step wrapping a convolution's cell back into the region, an addition
/// and a comparison.
const WRAP_NANOS: u64 = 2;
/// A pixel of a PNG decoded: 4.3 paletted, 8.3 RGBA, 11 at 16 bits and 14
/// interlaced, on noise.
pub(super) const PNG_NANOS: u64 = 32;
/// A pixel of a GIF's first frame decoded: 6.1 to 7.0.
pub(super) const GIF_NANOS: u64 = 16;
/// A pixel of a JPEG decoded, besides its scans: 3 to 18.7 sequential.
pub(super) const JPEG_NANOS: u64 = 32;
/// A pixel of each further JPEG scan: 1.1, from 28 with 10 progressive
/// scans to 119 with 94, on noise at full quality.
pub(super) const SCAN_NANOS: u64 = 2;
/// The most scans zune-jpeg 0.5 decodes; it stops at the next.
const MAX_SCANS: u64 = 101;
/// A pixel of a WebP decoded: 10.5 to 13.5 lossless, 19 to 56 lossy.
pub(super) const WEBP_NANOS: u64 = 96;

/// How a render is cut into bands. Every band, the last too, renders
/// `rows` rows, so each fits its layers to the same window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::svg) struct Bands {
    /// The target's width.
    pub width: u32,
    /// Rows a band renders.
    pub rows: u32,
    /// Bands rendering the target.
    pub count: u32,
}

impl Bands {
    /// Rows all bands render, past the target's bottom in the last one.
    fn height(self) -> i64 {
        i64::from(self.rows) * i64::from(self.count)
    }

    /// Bands whose top lies strictly between `low` and `high`.
    pub(super) fn tops_between(self, low: i64, high: i64) -> u64 {
        let rows = i64::from(self.rows);
        let first = low.div_euclid(rows).saturating_add(1);
        let last = high.saturating_sub(1).div_euclid(rows);
        let first = first.max(0);
        let last = last.min(i64::from(self.count) - 1);
        u64::try_from(last.saturating_sub(first).saturating_add(1)).unwrap_or(0)
    }

    /// `rows` times five, the height of a layer's window.
    fn window(self) -> u64 {
        u64::from(self.rows) * 5
    }
}

/// How a subtree renders: how often, and onto what.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Pass {
    /// Times the subtree renders.
    pub renders: u64,
    /// Layers between a node and its target.
    pub depth: u64,
    /// A pixmap rendered whole each time, a pattern's tile or a filter's
    /// region, as columns and rows; `None` for the bands.
    pub whole: Option<(u64, u64)>,
    /// The widest the target is, for the run search.
    pub cols: u64,
    /// The columns and rows resvg fits a layer within, an `feImage`'s
    /// region; `None` for five bands, in the bands and a pattern's tile.
    pub window: Option<(u64, u64)>,
}

impl Pass {
    /// The bands of `bands`, drawing straight onto them.
    pub(super) fn banded(bands: Bands) -> Self {
        Self {
            renders: u64::from(bands.count),
            depth: 0,
            whole: None,
            cols: u64::from(bands.width),
            window: None,
        }
    }

    /// A pixmap of `cols` by `rows` rendered whole `renders` times.
    pub(super) fn whole(renders: u64, (cols, rows): (u64, u64)) -> Self {
        Self {
            renders,
            depth: 0,
            whole: Some((cols, rows)),
            cols,
            window: None,
        }
    }

    /// An `feImage`'s region of `cols` by `rows` rendered whole `renders`
    /// times, which fits its layers to itself.
    pub(super) fn region(renders: u64, (cols, rows): (u64, u64)) -> Self {
        Self {
            window: Some((cols, rows)),
            ..Self::whole(renders, (cols, rows))
        }
    }

    /// The most rows a layer's window holds.
    pub(super) fn window_rows(self, bands: Bands) -> u64 {
        self.window.map_or(bands.window(), |(_, rows)| rows)
    }

    /// Rows between `top` and `bottom` drawn over every render.
    pub(super) fn rows(self, bands: Bands, top: i64, bottom: i64) -> u64 {
        let rows = span(top, bottom);
        match (self.whole, self.depth) {
            (None, 0) => span(top.max(0), bottom.min(bands.height())),
            (Some((_, height)), 0) => self.renders.saturating_mul(span(
                top.max(0),
                bottom.min(i64::try_from(height).unwrap_or(i64::MAX)),
            )),
            (None, depth) => (depth * 5)
                .saturating_mul(rows)
                .min(self.renders.saturating_mul(rows.min(bands.window()))),
            (Some(_), _) => self
                .renders
                .saturating_mul(rows.min(self.window_rows(bands))),
        }
    }

    /// Columns between `left` and `right` drawn in a render.
    pub(super) fn cols(self, bands: Bands, left: i64, right: i64) -> u64 {
        match (self.whole, self.depth) {
            (None, 0) => span(left.max(0), right.min(i64::from(bands.width))),
            (Some((width, _)), 0) => span(
                left.max(0),
                right.min(i64::try_from(width).unwrap_or(i64::MAX)),
            ),
            _ => span(left, right).min(
                self.window
                    .map_or(u64::from(bands.width) * 5, |(cols, _)| cols),
            ),
        }
    }

    /// The most times a row is drawn over every render.
    pub(super) fn times(self) -> u64 {
        match (self.whole, self.depth) {
            (None, 0) => self.renders.min(1),
            (None, depth) => (depth * 5).min(self.renders),
            (Some(_), _) => self.renders,
        }
    }

    /// Renders that process a layer between `top` and `bottom`: those whose
    /// window, at most `2d` bands above it and `3d` below for a layer `d`
    /// deep, reaches it.
    pub(super) fn layer_renders(self, bands: Bands, top: i64, bottom: i64) -> u64 {
        if self.whole.is_some() {
            return self.renders;
        }
        let reach = i64::try_from(self.depth + 1)
            .unwrap_or(i64::MAX)
            .saturating_mul(i64::from(bands.rows));
        self.renders.min(bands.tops_between(
            top.saturating_sub(reach.saturating_mul(3)),
            bottom.saturating_add(reach.saturating_mul(2)),
        ))
    }

    /// Renders that build a path's edges between `top` and `bottom`.
    pub(super) fn draws(self, bands: Bands, top: i64, bottom: i64) -> u64 {
        match (self.whole, self.depth) {
            (None, 0) => self
                .renders
                .min(bands.tops_between(top.saturating_sub(i64::from(bands.rows)), bottom)),
            _ => self.renders,
        }
    }

    /// The pass inside a layer of `cols` columns processed `renders` times.
    pub(super) fn inside(self, renders: u64, cols: u64) -> Self {
        Self {
            renders,
            depth: self.depth + 1,
            whole: self.whole,
            cols,
            window: self.window,
        }
    }
}

/// Whole pixels from `from` to `to`, none when reversed.
pub(super) fn span(from: i64, to: i64) -> u64 {
    u64::try_from(to.saturating_sub(from)).unwrap_or(0)
}

/// What a pixel of a primitive of `kind` costs over a `width` × `height`
/// region under a transform scaling by `scale`.
pub(super) fn primitive_nanos(
    kind: &filter::Kind,
    (width, height): (u32, u32),
    scale: (f32, f32),
) -> u64 {
    match kind {
        filter::Kind::GaussianBlur(blur) => {
            blur_nanos(blur.std_dev_x().get(), blur.std_dev_y().get(), scale)
        }
        filter::Kind::DropShadow(shadow) => PRIMITIVE_NANOS.saturating_add(blur_nanos(
            shadow.std_dev_x().get(),
            shadow.std_dev_y().get(),
            scale,
        )),
        filter::Kind::Merge(merge) => PRIMITIVE_NANOS
            .saturating_add((merge.inputs().len() as u64).saturating_mul(MERGE_NANOS)),
        filter::Kind::Turbulence(turbulence) => PRIMITIVE_NANOS
            .saturating_add(u64::from(turbulence.num_octaves()).saturating_mul(OCTAVE_NANOS)),
        // resvg's window is twice the device radius, rounded up, at most
        // the region.
        filter::Kind::Morphology(morphology) => {
            let side = |radius: f32, scale: f32, limit: u32| {
                (u64::from(super::saturating_u32((radius * scale).ceil())) * 2)
                    .min(u64::from(limit))
            };
            let columns = side(morphology.radius_x().get(), scale.0, width);
            let rows = side(morphology.radius_y().get(), scale.1, height);
            PRIMITIVE_NANOS.saturating_add((columns * rows).saturating_mul(WINDOW_NANOS))
        }
        filter::Kind::ConvolveMatrix(convolve) => {
            let matrix = convolve.matrix();
            let (columns, rows) = (u64::from(matrix.columns()), u64::from(matrix.rows()));
            PRIMITIVE_NANOS.saturating_add((columns * rows).saturating_mul(KERNEL_NANOS))
        }
        _ => PRIMITIVE_NANOS,
    }
}

/// What a render of a primitive of `kind` spends wrapping cells back into
/// an input of `cols` by `rows`, which may be narrower than the region.
///
/// resvg wraps a cell left of the input a width at a time. Across a row of
/// `w` pixels, a kernel column `d` left of the target takes the sum of
/// `ceil((d - x) / w)` over the row's `x`, which is `d` whatever `w` is.
/// So each row of the input takes, in each kernel row, the sum of every
/// distance up to the target's column, and each column of it, in each
/// kernel column, the sum up to the target's row.
pub(super) fn wrap_nanos(kind: &filter::Kind, (cols, rows): (u64, u64)) -> u64 {
    let filter::Kind::ConvolveMatrix(convolve) = kind else {
        return 0;
    };
    if convolve.edge_mode() != filter::EdgeMode::Wrap {
        return 0;
    }
    let matrix = convolve.matrix();
    let triangle = |target: u32| {
        let target = u64::from(target);
        target * (target + 1) / 2
    };
    rows.saturating_mul(u64::from(matrix.rows()))
        .saturating_mul(triangle(matrix.target_x()))
        .saturating_add(
            cols.saturating_mul(u64::from(matrix.columns()))
                .saturating_mul(triangle(matrix.target_y())),
        )
        .saturating_mul(WRAP_NANOS)
}

/// A Gaussian blur's pixel, as resvg chooses its method: a box blur once
/// either device deviation reaches 2, an IIR filter below, nothing when
/// both are zero.
fn blur_nanos(x: f32, y: f32, (sx, sy): (f32, f32)) -> u64 {
    let (x, y) = (x * sx, y * sy);
    if x >= 2.0 || y >= 2.0 {
        BOX_BLUR_NANOS
    } else if x > 0.0 || y > 0.0 {
        IIR_BLUR_NANOS
    } else {
        0
    }
}

/// What decoding a raster of `pixels` pixels takes, by format, when its
/// codec also builds `built` bytes besides them.
pub(super) fn decode_nanos(kind: &ImageKind, pixels: u64, built: u64) -> u64 {
    let per_pixel = match kind {
        ImageKind::PNG(_) => PNG_NANOS,
        ImageKind::GIF(_) => GIF_NANOS,
        ImageKind::JPEG(data) => JPEG_NANOS.saturating_add(scans(data).saturating_mul(SCAN_NANOS)),
        ImageKind::WEBP(_) => WEBP_NANOS,
        ImageKind::SVG(_) => 0,
    };
    IMAGE_NANOS
        .saturating_add(pixels.saturating_mul(per_pixel))
        .saturating_add(built / BUILT_BYTES_PER_NANO)
}

/// The scans a JPEG decoder may run: every start-of-scan marker in it,
/// those in metadata included, up to the most zune-jpeg decodes.
fn scans(data: &[u8]) -> u64 {
    let markers = data.windows(2).filter(|pair| pair == &[0xff, 0xda]).count() as u64;
    markers.clamp(1, MAX_SCANS)
}

/// What a pixel of `stops` gradient stops costs.
pub(super) fn gradient_nanos(stops: usize) -> u64 {
    GRADIENT_NANOS.saturating_add(stops as u64 / STOPS_PER_NANO)
}

/// Edges of a path drawn in some rows and columns: crossing each row of
/// them `walked` times, with up to `thin` spans narrower than a pixel in
/// each row, `held` of them lying in any cell of the grid over them, and
/// `count` edges in all.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Run {
    /// The first row.
    pub top: i64,
    /// The row past the last.
    pub bottom: i64,
    /// The first column.
    pub left: i64,
    /// The column past the last.
    pub right: i64,
    /// Edges crossing each of the rows.
    pub walked: u64,
    /// Spans narrower than a pixel the edges may make in each row.
    pub thin: u64,
    /// The most edges lying in one cell of the grid.
    pub held: u64,
    /// The edges, each counted once.
    pub count: u64,
    /// The ends of the one straight edge the run is, top first, if it is
    /// one.
    pub line: Option<(Point, Point)>,
}

impl Run {
    /// The straight edge from `start` to `end`, crossing its rows once.
    pub(super) fn line(start: Point, end: Point) -> Self {
        let (top, bottom) = if start.y <= end.y {
            (start, end)
        } else {
            (end, start)
        };
        let row = super::floor(top.y);
        let column = super::floor(top.x.min(bottom.x));
        Self {
            top: row,
            bottom: super::ceil(bottom.y).max(row.saturating_add(1)),
            left: column,
            right: super::ceil(top.x.max(bottom.x)).max(column.saturating_add(1)),
            walked: 1,
            thin: 0,
            held: 1,
            count: 1,
            line: Some((top, bottom)),
        }
    }
}

/// A run kept to count its crossings: its rows, and a line's columns at
/// its top and bottom or a cluster's leftmost and rightmost.
#[derive(Clone, Copy, Debug)]
struct Kept {
    top: f32,
    bottom: f32,
    first: f32,
    last: f32,
    /// Edges it stands for, and the most of them near any point.
    count: u64,
    held: u64,
    /// Whether it is one straight edge.
    line: bool,
}

impl Kept {
    /// A line's column at row `y`, which it reaches.
    fn at(self, y: f32) -> f32 {
        let height = self.bottom - self.top;
        if height <= 0.0 {
            return self.first;
        }
        self.first + (self.last - self.first) * ((y - self.top) / height).clamp(0.0, 1.0)
    }

    /// Edges of a cluster lying between rows `from` and `to`: its share
    /// of them, spread over its rows, and those near one point.
    fn within(self, from: f32, to: f32) -> u64 {
        let height = self.bottom - self.top;
        let share = if height > 0.0 {
            ((to.min(self.bottom) - from.max(self.top)) / height).clamp(0.0, 1.0)
        } else {
            1.0
        };
        #[expect(clippy::cast_precision_loss, reason = "a share of at most 2^47 edges")]
        let spread = (self.count as f32 * share).ceil();
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "a share of the count, saturating"
        )]
        let spread = spread as u64;
        spread.saturating_add(self.held).min(self.count)
    }
}

/// Pairs out of order or tied in `values`, which it sorts, with `scratch`
/// to merge into. Lines tied at a strip's edge may cross there.
fn inversions(values: &mut Vec<f32>, scratch: &mut Vec<f32>) -> u64 {
    let length = values.len();
    scratch.clear();
    scratch.resize(length, 0.0);
    let mut count = 0u64;
    let mut width = 1;
    while width < length {
        let mut start = 0;
        while start < length {
            let middle = (start + width).min(length);
            let end = (start + width * 2).min(length);
            let (mut left, mut right) = (start, middle);
            for slot in &mut scratch[start..end] {
                if right < end && (left == middle || values[right] <= values[left]) {
                    if left < middle {
                        count = count.saturating_add((middle - left) as u64);
                    }
                    *slot = values[right];
                    right += 1;
                } else {
                    *slot = values[left];
                    left += 1;
                }
            }
            start = end;
        }
        std::mem::swap(values, scratch);
        width *= 2;
    }
    count
}

/// A path's edges gathered on a grid over its device box, without a list
/// of them: the edge rows walked, then for each row of cells the edges and
/// sub-pixel spans crossing it, and for each cell the edges that may lie
/// in it, as difference arrays.
///
/// tiny-skia keeps the edges crossing a row sorted by where they cross it,
/// moving an edge back past each edge it has crossed since the last
/// sub-row. A pair of lines crosses once, a pair of the monotone pieces
/// counted for curves about once a piece, and only where both lie, so the
/// pairs sharing a cell bound the moves.
#[derive(Debug, Default)]
pub(super) struct Edges {
    /// The grid's first row and column.
    top: i64,
    left: i64,
    /// Rows and columns of a cell.
    cell_rows: i64,
    cell_cols: i64,
    /// Cells down and across.
    down: usize,
    across: usize,
    /// For each row of cells, the change in edges crossing it.
    crossing: Vec<i64>,
    /// For each row of cells, the change in sub-pixel spans crossing it.
    thin: Vec<i64>,
    /// For each cell, the change in edges lying in it, row after row.
    cells: Vec<i64>,
    /// A row of cells' running sums.
    sums: Vec<i64>,
    /// Edges walked across rows, over every render.
    walked: u64,
    /// Edges, each counted once.
    count: u64,
    pass: Pass,
    bands: Bands,
    /// The path's runs, while few enough to count their crossings.
    kept: Vec<Kept>,
    keeping: bool,
    /// Scratch to count crossings with.
    order: Vec<(f32, f32)>,
    ends: Vec<f32>,
    merged: Vec<f32>,
    lefts: Vec<(f32, u64)>,
    rights: Vec<(f32, u64)>,
    partial_lefts: Vec<(f32, u64)>,
    partial_rights: Vec<(f32, u64)>,
    partial: Vec<(f32, f32, u64)>,
    /// Runs gone over counting crossings, over the walk.
    counted: u64,
}

/// The most edges counted for one segment: both sides of its outline, a
/// join, and the caps of the most dashes tiny-skia makes.
const MAX_PIECES: u64 = 1 << 22;
/// The most rows of cells a path's grid holds.
const MAX_DOWN: u64 = 1 << 10;
/// The most cells across a path's grid holds.
const MAX_ACROSS: u64 = 1 << 8;
/// The most cells a path's grid holds.
const MAX_CELLS: u64 = 1 << 16;
/// Cells a path's grid may hold for each segment, so that clearing it
/// costs no more than tracing the path.
const CELLS_PER_SEGMENT: u64 = 16;
/// The most runs of a path kept to count its crossings.
const MAX_KEPT: usize = 1 << 18;
/// Pairs sharing cells past which crossings are counted, about 16 ms.
const MAX_SHARED: u64 = 1 << 21;
/// The most runs gone over counting one path's crossings.
const MAX_COUNTED: u64 = 1 << 22;
/// The most runs gone over counting crossings in a walk.
const MAX_WALK_COUNTED: u64 = 1 << 25;
/// The most row bands crossings are counted in.
const MAX_STRIPS: u64 = 16;

impl Edges {
    /// Starts a path of `segments` segments whose edges lie within `top`
    /// to `bottom` and `left` to `right`, drawn over `pass`.
    pub(super) fn begin(
        &mut self,
        (top, bottom): (i64, i64),
        (left, right): (i64, i64),
        segments: u64,
        pass: Pass,
        bands: Bands,
    ) {
        let rows = span(top, bottom).max(1);
        let cols = span(left, right).max(1);
        let budget = segments
            .saturating_mul(CELLS_PER_SEGMENT)
            .clamp(1, MAX_CELLS);
        let down = rows.min(MAX_DOWN).min(budget);
        let across = cols.min(MAX_ACROSS).min((budget / down).max(1));
        let (cell_rows, cell_cols) = (rows.div_ceil(down), cols.div_ceil(across));
        self.top = top;
        self.left = left;
        self.cell_rows = i64::try_from(cell_rows).unwrap_or(i64::MAX);
        self.cell_cols = i64::try_from(cell_cols).unwrap_or(i64::MAX);
        self.down = usize::try_from(rows.div_ceil(cell_rows)).unwrap_or(1);
        self.across = usize::try_from(cols.div_ceil(cell_cols)).unwrap_or(1);
        for list in [&mut self.crossing, &mut self.thin] {
            list.clear();
            list.resize(self.down + 1, 0);
        }
        self.cells.clear();
        self.cells.resize((self.down + 1) * (self.across + 1), 0);
        self.sums.clear();
        self.sums.resize(self.across + 1, 0);
        self.walked = 0;
        self.count = 0;
        self.pass = pass;
        self.bands = bands;
        self.kept.clear();
        self.keeping = true;
    }

    /// A cell's rows and columns.
    #[expect(
        clippy::cast_precision_loss,
        reason = "a cell's size is a measure, not an index"
    )]
    pub(super) fn cell(&self) -> (f32, f32) {
        (self.cell_rows as f32, self.cell_cols as f32)
    }

    /// The cell holding `value` along an axis starting at `start`, cells
    /// `size` long and `cells` of them, those beyond kept in the last.
    fn index(value: i64, start: i64, size: i64, cells: usize) -> usize {
        let index = value.saturating_sub(start).div_euclid(size).max(0);
        usize::try_from(index).unwrap_or(usize::MAX).min(cells - 1)
    }

    /// Adds the edges of `run`.
    pub(super) fn push(&mut self, run: Run) {
        if run.bottom <= run.top {
            return;
        }
        self.walked = self.walked.saturating_add(
            run.walked
                .saturating_mul(self.pass.rows(self.bands, run.top, run.bottom)),
        );
        self.count = self.count.saturating_add(run.count);
        let first = Self::index(run.top, self.top, self.cell_rows, self.down);
        let last = Self::index(
            run.bottom.saturating_sub(1),
            self.top,
            self.cell_rows,
            self.down,
        );
        let from = Self::index(run.left, self.left, self.cell_cols, self.across);
        let to = Self::index(
            run.right.max(run.left.saturating_add(1)).saturating_sub(1),
            self.left,
            self.cell_cols,
            self.across,
        );
        // At most 2^25 segments of 2^22 edges each: the sums fit.
        let weight = |value: u64| i64::try_from(value.min(MAX_PIECES)).unwrap_or(0);
        for (list, value) in [(&mut self.crossing, run.walked), (&mut self.thin, run.thin)] {
            list[first] += weight(value);
            list[last + 1] -= weight(value);
        }
        if self.keeping {
            self.keep(run);
        }
        let held = weight(run.held);
        let width = self.across + 1;
        self.cells[first * width + from] += held;
        self.cells[first * width + to + 1] -= held;
        self.cells[(last + 1) * width + from] -= held;
        self.cells[(last + 1) * width + to + 1] += held;
    }

    /// Keeps `run` to count crossings, or stops keeping runs once there
    /// are too many.
    fn keep(&mut self, run: Run) {
        if self.kept.len() >= MAX_KEPT {
            self.keeping = false;
            self.kept.clear();
            return;
        }
        #[expect(clippy::cast_precision_loss, reason = "a cluster's box is a measure")]
        let kept = match run.line {
            Some((top, bottom)) => Kept {
                top: top.y,
                bottom: bottom.y,
                first: top.x,
                last: bottom.x,
                count: 1,
                held: 1,
                line: true,
            },
            None => Kept {
                top: run.top as f32,
                bottom: run.bottom as f32,
                first: run.left as f32,
                last: run.right as f32,
                count: run.count,
                held: run.held,
                line: false,
            },
        };
        self.kept.push(kept);
    }

    /// Pairs of the kept runs' edges that may cross, over every render: in
    /// each of a few row bands, the straight edges spanning it whose order
    /// along its top and bottom differs, and each other edge with every
    /// edge whose columns there overlap its own.
    fn crossings(&mut self) -> u64 {
        let kept = self.kept.len() as u64;
        let strips = (MAX_COUNTED / kept.max(1)).clamp(1, MAX_STRIPS);
        if self.counted.saturating_add(kept.saturating_mul(strips)) > MAX_WALK_COUNTED {
            return u64::MAX;
        }
        self.counted = self.counted.saturating_add(kept.saturating_mul(strips));
        // The strips share the rows the kept runs reach.
        let (top, bottom) = self
            .kept
            .iter()
            .fold((f32::MAX, f32::MIN), |(top, bottom), kept| {
                (top.min(kept.top), bottom.max(kept.bottom))
            });
        let (top, bottom) = (super::floor(top), super::ceil(bottom));
        let rows = span(top, bottom).max(1);
        let strips = strips.min(rows);
        let height = i64::try_from(rows.div_ceil(strips)).unwrap_or(i64::MAX);
        let mut pairs = 0u64;
        for strip in 0..strips {
            let from =
                top.saturating_add(height.saturating_mul(i64::try_from(strip).unwrap_or(i64::MAX)));
            let to = from.saturating_add(height);
            let drawn = self.pass.rows(self.bands, from, to);
            if drawn == 0 {
                continue;
            }
            let times = drawn.div_ceil(span(from, to));
            pairs = pairs.saturating_add(self.strip(from, to).saturating_mul(times));
        }
        pairs
    }

    /// Pairs of the kept runs' edges that may cross between rows `from` and
    /// `to`: straight edges spanning them whose order changes, and each
    /// other edge with those whose columns overlap its own, a pair of
    /// such edges counted once and a cluster's own pairs too.
    #[expect(clippy::cast_precision_loss, reason = "rows are measures here")]
    fn strip(&mut self, from: i64, to: i64) -> u64 {
        let (from, to) = (from as f32, to as f32);
        self.order.clear();
        for list in [
            &mut self.lefts,
            &mut self.rights,
            &mut self.partial_lefts,
            &mut self.partial_rights,
        ] {
            list.clear();
        }
        self.partial.clear();
        for kept in &self.kept {
            if kept.bottom <= from || kept.top >= to {
                continue;
            }
            if kept.line && kept.top <= from && kept.bottom >= to {
                let (start, end) = (kept.at(from), kept.at(to));
                self.order.push((start, end));
                self.lefts.push((start.min(end), 1));
                self.rights.push((start.max(end), 1));
                continue;
            }
            let (left, right, count) = if kept.line {
                let (start, end) = (kept.at(from.max(kept.top)), kept.at(to.min(kept.bottom)));
                (start.min(end), start.max(end), 1)
            } else {
                (kept.first, kept.last, kept.within(from, to))
            };
            self.partial_lefts.push((left, count));
            self.partial_rights.push((right, count));
            self.partial.push((left, right, count));
        }
        // Lines spanning the strip cross once where their order changes.
        self.order
            .sort_unstable_by(|a, b| a.0.total_cmp(&b.0).then(a.1.total_cmp(&b.1)));
        self.ends.clear();
        self.ends.extend(self.order.iter().map(|&(_, end)| end));
        let mut pairs = inversions(&mut self.ends, &mut self.merged);
        for list in [
            &mut self.lefts,
            &mut self.rights,
            &mut self.partial_lefts,
            &mut self.partial_rights,
        ] {
            list.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
            let mut sum = 0u64;
            for entry in list.iter_mut() {
                sum = sum.saturating_add(entry.1);
                entry.1 = sum;
            }
        }
        // Edges whose columns overlap `left` to `right`, within the half
        // pixel tiny-skia rounds an edge's column to: all but those ending
        // left of it and those starting right of it.
        let overlapping = |lefts: &[(f32, u64)], rights: &[(f32, u64)], left: f32, right: f32| {
            let (left, right) = (left - 1.0, right + 1.0);
            let before = |list: &[(f32, u64)], count: usize| {
                count.checked_sub(1).map_or(0, |index| list[index].1)
            };
            let total = lefts.last().map_or(0, |entry| entry.1);
            let ended = before(rights, rights.partition_point(|entry| entry.0 < left));
            let started = total - before(lefts, lefts.partition_point(|entry| entry.0 <= right));
            total.saturating_sub(ended).saturating_sub(started)
        };
        let (mut spanning, mut doubled, mut own) = (0u64, 0u64, 0u64);
        for &(left, right, count) in &self.partial {
            spanning = spanning.saturating_add(count.saturating_mul(overlapping(
                &self.lefts,
                &self.rights,
                left,
                right,
            )));
            doubled = doubled.saturating_add(count.saturating_mul(overlapping(
                &self.partial_lefts,
                &self.partial_rights,
                left,
                right,
            )));
            own = own.saturating_add(count);
        }
        // Each pair of other edges is counted from both sides, and each
        // edge with itself once.
        pairs = pairs
            .saturating_add(spanning)
            .saturating_add(doubled.saturating_sub(own) / 2);
        pairs
    }

    /// What walking the edges costs: every edge row, the run search of rows
    /// crossed by sub-pixel spans, and moving edges past those they cross.
    pub(super) fn nanos(&mut self) -> u64 {
        let (pass, bands) = (self.pass, self.bands);
        let (mut crossing, mut thin) = (0i64, 0i64);
        let (mut searched, mut pairs, mut most) = (0u64, 0u64, 0u64);
        self.sums.fill(0);
        let width = self.across + 1;
        for row in 0..self.down {
            crossing += self.crossing[row];
            thin += self.thin[row];
            let mut held = 0i64;
            let mut shared = 0u64;
            for (column, sum) in self.sums.iter_mut().enumerate().take(self.across) {
                *sum += self.cells[row * width + column];
                held += *sum;
                let held = u64::try_from(held).unwrap_or(0);
                shared = shared.saturating_add(held.saturating_mul(held));
            }
            let from = self.top.saturating_add(
                self.cell_rows
                    .saturating_mul(i64::try_from(row).unwrap_or(i64::MAX)),
            );
            let to = from.saturating_add(self.cell_rows);
            let rows = pass.rows(bands, from, to);
            if rows == 0 {
                continue;
            }
            let times = rows.div_ceil(span(from, to));
            most = most.max(times);
            let crossing = u64::try_from(crossing).unwrap_or(0);
            let thin = u64::try_from(thin).unwrap_or(0);
            searched = searched.saturating_add(
                thin.saturating_mul(crossing.min(pass.cols))
                    .saturating_mul(rows),
            );
            pairs = pairs.saturating_add(shared.saturating_mul(times));
        }
        let mut pairs = pairs.min(self.count.saturating_mul(self.count).saturating_mul(most)) / 2;
        if pairs > MAX_SHARED && self.keeping {
            pairs = pairs.min(self.crossings());
        }
        self.walked
            .saturating_mul(EDGE_NANOS)
            .saturating_add(searched.saturating_mul(RUN_NANOS))
            .saturating_add(pairs.saturating_mul(CROSSING_NANOS))
    }
}

/// Monotone pieces a segment of `points` control points may cross a row
/// with: one for a line, two for a quadratic, three for a cubic.
pub(super) fn pieces(points: usize) -> u64 {
    points.saturating_sub(1).max(1) as u64
}

#[cfg(test)]
mod tests;
