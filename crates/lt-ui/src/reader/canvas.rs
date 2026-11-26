//! The canvas behind the pages, and NeeView's `BackgroundType.Auto`.
//!
//! NeeView 46.3 takes the Auto colour from the first page of the frame on
//! screen (`MainViewViewModel.SelectedPage`). The colour is the top-left
//! pixel of the first bitmap decoded for that page, made opaque
//! (`PictureInfo.SetPixelInfo`, `BitmapSourceExtension.GetOneColor`), and
//! later decodes of the page never replace it. The canvas follows when the
//! frame's content loads (`CanvasBackgroundSource.ContentChanged`).
//!
//! One corner pixel is fragile on real scans: JPEG noise, a dark scanner
//! edge, a page marker or artwork in that corner decides the canvas. Leafturn
//! reads a band just inside the outer edge of the frame instead: all four
//! sides of a single page, and of a facing pair only the sides away from the
//! spine, so the gutter never counts. The outermost rings are skipped where
//! the page is large enough, so a thin scanner or crop edge never decides the
//! colour, and the colour is the median of the densest cluster of the
//! band's colours, each pixel weighed by its opacity. The band comes from the
//! pyramid's coarsest level, one sprite of the first pixels the page arrives
//! with, so sampling decodes nothing.
//!
//! The colour is sampled once per frame and kept through refinement. It
//! reaches the screen once the page has settled: at once on a page with no
//! move, and when a slide or cross-fade ends otherwise, so a move never
//! changes the canvas under it. A later turn during a move replaces the
//! colour still waiting. Where NeeView paints black for a page without
//! pixels, the canvas keeps its colour, and before the first page, or for a
//! page whose border is transparent, it is the theme's. The colour is then
//! moved `auto_intensity` of the way from the theme's canvas towards the
//! page's colour, and back towards the theme's canvas as far as the chrome
//! needs to keep its contrast.

use std::cell::Cell;

use lt_core::{
    geom::{Rect, ceil_clamped, floor_clamped},
    page_order::PageHandle,
    pyramid::TileKey,
    spread::{PagePlacement, PagePortion},
};
use lt_raster::{image::Bgra8Image, source::SpriteSource};
use lt_theme::{BackgroundMode, ColorToken, ReaderTheme};

use super::theme::alpha;

/// One page of the frame, as the Auto canvas samples it.
pub(super) struct Shown<'a> {
    /// The page's pixels.
    pub sprites: &'a dyn SpriteSource,
    /// The part of the page on screen, in level-0 pixels of `sprites`.
    pub crop: Rect,
    /// Whether the left edge of the crop is an outer edge of the frame.
    pub left: bool,
    /// Whether the right edge of the crop is an outer edge of the frame.
    pub right: bool,
}

impl<'a> Shown<'a> {
    /// The pages of a frame, given left to right as the screen shows them,
    /// with their outer edges marked. A gap stands for a page that failed and
    /// still takes its place beside the other. The edge against the facing
    /// page and the cut of a divided page are inner edges.
    pub fn frame(
        pages: impl IntoIterator<Item = Option<(&'a dyn SpriteSource, Rect, PagePortion)>>,
    ) -> Vec<Self> {
        let pages: Vec<_> = pages.into_iter().collect();
        let last = pages.len().saturating_sub(1);
        pages
            .into_iter()
            .enumerate()
            .filter_map(|(slot, page)| {
                let (sprites, crop, portion) = page?;
                Some(Self {
                    sprites,
                    crop,
                    left: slot == 0 && portion != PagePortion::Right,
                    right: slot == last && portion != PagePortion::Left,
                })
            })
            .collect()
    }
}

/// The opaque colour of a frame's outer border, or `None` when every pixel
/// of that border is transparent.
///
/// Each page gives the pixels of a band of rings inside its crop on the
/// pyramid's coarsest level, which one sprite holds, and its inner edge
/// gives none. Each pixel weighs by its alpha. When any pixel is at least
/// half opaque, fainter ones count for nothing.
///
/// The colours fall into a histogram of 16 levels per channel. The peak is
/// the occupied bin whose 3×3×3 neighbourhood weighs most, the first in bin
/// order on a tie. The colour is the weighted median of each channel over
/// the pixels in that neighbourhood, so a few pixels between two colours
/// never blend them.
pub(super) fn sample(pages: &[Shown]) -> Option<[u8; 4]> {
    let mut pixels = Vec::new();
    for page in pages {
        Band::new(page).visit(|[b, g, r, a]| pixels.push(([r, g, b], u64::from(a))));
    }
    let floor = if pixels.iter().any(|&(_, a)| a >= OPAQUE) {
        OPAQUE
    } else {
        1
    };
    pixels.retain(|&(_, a)| a >= floor);
    let mut histogram = Histogram::default();
    for &(rgb, weight) in &pixels {
        histogram.add(rgb, weight);
    }
    let peak = histogram.peak()?;
    let mut channels = [[0_u64; 256]; 3];
    let mut total = 0;
    for &(rgb, weight) in pixels.iter().filter(|(rgb, _)| near(peak, *rgb)) {
        for (counts, c) in channels.iter_mut().zip(rgb) {
            counts[usize::from(c)] += weight;
        }
        total += weight;
    }
    let [r, g, b] = channels.map(|counts| {
        let mut below = 0;
        let median = counts
            .iter()
            .position(|&count| {
                below += count;
                2 * below >= total
            })
            .expect("the peak's own pixels weigh something");
        u8::try_from(median).expect("a channel value is a byte")
    });
    Some([r, g, b, 255])
}

/// The alpha from which a pixel counts as opaque.
const OPAQUE: u64 = 128;

/// Rings of the outermost sprite pixels of one page that the sample reads.
struct Band {
    sprite: Bgra8Image,
    gutter: u32,
    /// The crop on the coarsest level, as `[x0, y0, x1, y1)`.
    bounds: [u32; 4],
    left: bool,
    right: bool,
}

impl Band {
    fn new(page: &Shown) -> Self {
        let pyramid = page.sprites.pyramid();
        let level = pyramid.top_level();
        let size = pyramid.level(level);
        let scale = pyramid.level_scale(level);
        let edge = |min: f64, max: f64, extent: u32| {
            let start = floor_clamped(min / scale, extent - 1);
            (start, ceil_clamped(max / scale, extent).max(start + 1))
        };
        let (x0, x1) = edge(page.crop.min.x, page.crop.max.x, size.width);
        let (y0, y1) = edge(page.crop.min.y, page.crop.max.y, size.height);
        Self {
            sprite: page.sprites.sprite(TileKey {
                level,
                col: 0,
                row: 0,
            }),
            gutter: pyramid.grid().gutter(),
            bounds: [x0, y0, x1, y1],
            left: page.left,
            right: page.right,
        }
    }

    /// The rings the band reads, by depth from the crop's edge. Pages of
    /// nine or more pixels skip two rings, small ones one, and the smallest
    /// none, so a dark scanner edge a ring or two thick never decides the
    /// colour. Up to eight rings follow, one per sixteen pixels.
    fn depths(&self) -> std::ops::Range<u32> {
        let [x0, y0, x1, y1] = self.bounds;
        let short = (x1 - x0).min(y1 - y0);
        let inset = ((short - 1) / 4).min(2);
        inset..inset + (short / 16).clamp(1, 8)
    }

    /// Calls `pixel` with each BGRA pixel of the band once.
    fn visit(&self, mut pixel: impl FnMut([u8; 4])) {
        let [x0, y0, x1, y1] = self.bounds;
        let mut at = |x: u32, y: u32| pixel(self.sprite.pixel(x + self.gutter, y + self.gutter));
        for depth in self.depths() {
            // An inner edge gives no column, and the rows run up to it.
            let left = x0 + if self.left { depth } else { 0 };
            let right = x1 - 1 - if self.right { depth } else { 0 };
            let (top, bottom) = (y0 + depth, y1 - 1 - depth);
            for y in [top, bottom]
                .into_iter()
                .take(1 + usize::from(bottom != top))
            {
                (left..=right).for_each(|x| at(x, y));
            }
            for y in top + 1..bottom {
                if self.left {
                    at(left, y);
                }
                if self.right && !(self.left && right == left) {
                    at(right, y);
                }
            }
        }
    }
}

/// Bits each channel keeps in the histogram.
const BIN_SHIFT: u32 = 4;
/// Bins along each channel.
const BIN_SIDE: usize = 256 >> BIN_SHIFT;

/// The bin of a colour, by channel.
fn bin(rgb: [u8; 3]) -> [usize; 3] {
    rgb.map(|c| usize::from(c >> BIN_SHIFT))
}

/// Whether `rgb` falls within one bin of `centre` on every channel.
fn near(centre: [usize; 3], rgb: [u8; 3]) -> bool {
    centre
        .iter()
        .zip(bin(rgb))
        .all(|(&c, b)| c.abs_diff(b) <= 1)
}

/// Weights of RGB colours binned in a fixed grid, so every pass runs in bin
/// order.
struct Histogram(Vec<u64>);

impl Default for Histogram {
    fn default() -> Self {
        Self(vec![0; BIN_SIDE.pow(3)])
    }
}

impl Histogram {
    fn index([r, g, b]: [usize; 3]) -> usize {
        (r * BIN_SIDE + g) * BIN_SIDE + b
    }

    fn add(&mut self, rgb: [u8; 3], weight: u64) {
        self.0[Self::index(bin(rgb))] += weight;
    }

    /// The total weight of the bins within one step of `centre` on every
    /// channel.
    fn neighbourhood(&self, centre: [usize; 3]) -> u64 {
        let span = |c: usize| c.saturating_sub(1)..=(c + 1).min(BIN_SIDE - 1);
        let [r, g, b] = centre;
        span(r)
            .flat_map(|r| span(g).flat_map(move |g| span(b).map(move |b| [r, g, b])))
            .map(|bin| self.0[Self::index(bin)])
            .sum()
    }

    /// The occupied bin whose neighbourhood weighs most, the first in bin
    /// order on a tie, or `None` when every bin is empty.
    fn peak(&self) -> Option<[usize; 3]> {
        let mut peak: Option<(u64, [usize; 3])> = None;
        for (index, &weight) in self.0.iter().enumerate() {
            if weight == 0 {
                continue;
            }
            let centre = [
                index / BIN_SIDE / BIN_SIDE,
                index / BIN_SIDE % BIN_SIDE,
                index % BIN_SIDE,
            ];
            let around = self.neighbourhood(centre);
            if peak.is_none_or(|(best, _)| around > best) {
                peak = Some((around, centre));
            }
        }
        peak.map(|(_, centre)| centre)
    }
}

/// Source-over in gamma sRGB, as the GPU paints these layers.
pub(super) fn over([r, g, b, a]: [u8; 4], fraction: f32, base: [f32; 3]) -> [f32; 3] {
    let a = f32::from(a) / 255.0 * fraction;
    let source = [r, g, b].map(|c| f32::from(c) / 255.0);
    std::array::from_fn(|i| source[i] * a + base[i] * (1.0 - a))
}

/// The WCAG contrast ratio of two opaque gamma sRGB colours.
pub(super) fn contrast(a: [f32; 3], b: [f32; 3]) -> f32 {
    let luminance = |rgb: [f32; 3]| {
        let [r, g, b] = rgb.map(|c| {
            if c <= 0.040_45 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        });
        0.2126 * r + 0.7152 * g + 0.0722 * b
    };
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

/// The first chrome pair that misses its WCAG minimum over `canvas`, as
/// `(what, ratio, minimum)`, or `None` when all of them read.
///
/// These are the pairs the toolbar and page list contrast tests hold, on the
/// status surface laid over this canvas, plus the ink drawn on the canvas
/// itself: the small loading icon (WCAG 1.4.11, 3:1).
pub(super) fn chrome_failure(
    theme: &ReaderTheme,
    canvas: [u8; 4],
) -> Option<(&'static str, f32, f32)> {
    let ink = theme.color(ColorToken::OsdForeground);
    let check = |what, color, fraction, base, minimum| {
        let ratio = contrast(over(color, fraction, base), base);
        (ratio < minimum).then_some((what, ratio, minimum))
    };
    let bare = over(canvas, 1.0, [0.0; 3]);
    if let Some(failure) = check("ink on the canvas", ink, 1.0, bare, 3.0) {
        return Some(failure);
    }
    let surface = over(theme.osd_over(canvas), 1.0, [0.0; 3]);
    let fill = |token| over(theme.color(token), 1.0, surface);
    // The toolbar's text and indicators, on the surface and the open
    // button's fill.
    for base in [surface, over(ink, alpha::SELECTED_FILL, surface)] {
        for (what, fraction, minimum) in [
            ("text", 1.0, 4.5),
            ("muted text", alpha::MUTED_TEXT, 4.5),
            ("focus ring", 1.0, 3.0),
            ("hover border", alpha::HOVER_BORDER, 3.0),
        ] {
            if let Some(failure) = check(what, ink, fraction, base, minimum) {
                return Some(failure);
            }
        }
    }
    // The page list's marks and text, on every fill a row can have.
    for base in [
        surface,
        fill(ColorToken::ListCurrentBackground),
        fill(ColorToken::ListHoverBackground),
        fill(ColorToken::ListPressedBackground),
    ] {
        for (what, color, fraction, minimum) in [
            (
                "list focus",
                theme.color(ColorToken::ListFocusBorder),
                1.0,
                3.0,
            ),
            (
                "list indicator",
                theme.color(ColorToken::ListCurrentIndicator),
                1.0,
                3.0,
            ),
            ("list text", ink, 1.0, 4.5),
            ("page numbers", ink, alpha::MUTED_TEXT, 4.5),
        ] {
            if let Some(failure) = check(what, color, fraction, base, minimum) {
                return Some(failure);
            }
        }
    }
    None
}

fn reads(theme: &ReaderTheme, canvas: [u8; 4]) -> bool {
    chrome_failure(theme, canvas).is_none()
}

/// The Auto canvas for a page colour: `intensity` of the way from the theme's
/// canvas to `page` in OKLab, then back along the same line, to the furthest
/// colour whose chrome still reads. A theme whose own canvas does not read
/// keeps it. Without a page it is the theme's canvas.
pub(super) fn auto_color(theme: &ReaderTheme, page: Option<[u8; 4]>, intensity: f64) -> [u8; 4] {
    let base = theme.background(BackgroundMode::Themed);
    let Some(page) = page else {
        return base;
    };
    let wanted = lt_theme::mix(base, page, intensity);
    if reads(theme, wanted) {
        return wanted;
    }
    if !reads(theme, base) {
        return base;
    }
    // `low` always reads and `high` never does. Sixteen halvings put them
    // closer than one byte step apart.
    let (mut low, mut high) = (0.0, intensity.clamp(0.0, 1.0));
    for _ in 0..16 {
        let middle = (low + high) / 2.0;
        if reads(theme, lt_theme::mix(base, page, middle)) {
            low = middle;
        } else {
            high = middle;
        }
    }
    lt_theme::mix(base, page, low)
}

/// One reader's Auto canvas: the frame it follows, the colour sampled from
/// that frame and the colour on screen.
#[derive(Debug, Default)]
pub(super) struct AutoCanvas {
    /// The pages of the frame on screen.
    frame: Option<FrameKey>,
    /// The colour sampled from that frame, once it has pixels: `None` inside
    /// for a frame whose border is transparent, which shows the theme's
    /// canvas.
    sampled: Option<Option<[u8; 4]>>,
    /// The page colour on screen.
    shown: Option<[u8; 4]>,
    /// The last clamped colour and what it was computed from.
    memo: Cell<Option<(Memo, [u8; 4])>>,
    /// How many times a page was sampled.
    #[cfg(test)]
    pub samples: usize,
}

/// A page the canvas follows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PageKey {
    /// The listing's handle, which a sort does not change.
    Listed(PageHandle),
    /// Without a listing, the index and the order that gave it.
    Ordinal(usize, Option<lt_core::book_setting::PageSortMode>),
}

/// The frame the canvas follows: its pages left to right, each with the
/// part of it shown and whether it has pixels. A frame holds one page or a
/// facing pair. A page that failed and loads later makes another frame, so
/// the colour then takes in the whole spread.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct FrameKey([Option<(PageKey, PagePortion, bool)>; 2]);

impl FrameKey {
    /// The key of a frame's placements, left to right, with the listing's
    /// handle for each page that has one, and whether each has pixels.
    pub fn new(
        pages: &[(PagePlacement, Option<PageHandle>)],
        loaded: impl IntoIterator<Item = bool>,
        sort: Option<lt_core::book_setting::PageSortMode>,
    ) -> Self {
        let mut key = Self::default();
        for (slot, ((placement, handle), loaded)) in key.0.iter_mut().zip(pages.iter().zip(loaded))
        {
            let page = handle.map_or(PageKey::Ordinal(placement.index, sort), PageKey::Listed);
            *slot = Some((page, placement.portion, loaded));
        }
        key
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Memo {
    page: [u8; 4],
    intensity: u64,
    canvas: [u8; 4],
    osd: [u8; 4],
    ink: [u8; 4],
    list: [[u8; 4]; 5],
}

impl AutoCanvas {
    /// Follows a published frame. A different frame drops the colour it
    /// sampled and samples the new one; the same frame, such as when its
    /// detail arrives, keeps its colour, and samples only if it had no pixels
    /// before. `sample` is `None` while the frame has none.
    pub fn follow(&mut self, frame: FrameKey, sample: impl FnOnce() -> Option<Option<[u8; 4]>>) {
        if self.frame != Some(frame) {
            self.frame = Some(frame);
            self.sampled = None;
        }
        if self.sampled.is_none() {
            self.sampled = sample();
            #[cfg(test)]
            {
                self.samples += 1;
            }
        }
    }

    /// Shows the sampled colour, for a page that has settled. Returns whether
    /// the colour on screen changed.
    pub fn settle(&mut self) -> bool {
        let Some(sampled) = self.sampled else {
            return false;
        };
        if sampled == self.shown {
            return false;
        }
        self.shown = sampled;
        true
    }

    /// The page colour on screen, before intensity and the contrast clamp.
    #[cfg(test)]
    pub fn shown(&self) -> Option<[u8; 4]> {
        self.shown
    }

    /// The colour to paint under `theme` at `intensity`.
    pub fn paint(&self, theme: &ReaderTheme, intensity: f64) -> [u8; 4] {
        let Some(page) = self.shown else {
            return theme.background(BackgroundMode::Themed);
        };
        let memo = Memo {
            page,
            intensity: intensity.to_bits(),
            canvas: theme.color(ColorToken::ViewerBackground),
            osd: theme.color(ColorToken::OsdBackground),
            ink: theme.color(ColorToken::OsdForeground),
            list: [
                ColorToken::ListCurrentBackground,
                ColorToken::ListCurrentIndicator,
                ColorToken::ListFocusBorder,
                ColorToken::ListHoverBackground,
                ColorToken::ListPressedBackground,
            ]
            .map(|token| theme.color(token)),
        };
        if let Some((key, color)) = self.memo.get()
            && key == memo
        {
            return color;
        }
        let color = auto_color(theme, Some(page), intensity);
        self.memo.set(Some((memo, color)));
        color
    }
}

impl super::ReaderView {
    /// Points the Auto canvas at the published frame, and samples its outer
    /// border if it has pixels the canvas has not seen. Other canvases sample
    /// nothing; choosing Auto samples the frame on screen.
    pub(super) fn follow_canvas_page(&mut self, cx: &gpui_kit::App) {
        if self.appearance.background != BackgroundMode::Auto || self.frame.is_none() {
            return;
        }
        let key = FrameKey::new(
            self.transforms.frame_pages(),
            self.visible.iter().map(Option::is_some),
            self.sort_mode,
        );
        let (visible, frames) = (&self.visible, self.frames);
        self.appearance.auto.follow(key, || {
            let pages = Shown::frame(visible.iter().map(|page| {
                page.as_ref().map(|page| {
                    let sprites = page.model.read(cx).source().as_ref();
                    let crop = page.geometry(frames, false, cx).source;
                    (sprites, crop, page.placement.portion)
                })
            }));
            (!pages.is_empty()).then(|| sample(&pages))
        });
    }

    /// Whether a page move is still sliding or cross-fading the frame in.
    pub(super) fn page_moving(&self) -> bool {
        let now = self.transforms.now();
        self.outgoing
            .as_ref()
            .is_some_and(|outgoing| outgoing.is_active(now))
            || self.fade_opacity().is_some()
            || self.transforms.slide.is_active(now)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use lt_core::pyramid::{Pyramid, TileGrid};
    use lt_raster::source::LevelSprites;

    use super::*;
    use crate::reader::theme::{Choice, chrome_contrast::theme};

    const PAPER: [u8; 4] = [0xF3, 0xEB, 0xDB, 255];
    const INK: [u8; 4] = [0x10, 0x10, 0x10, 255];
    const GREY: [u8; 4] = [0x80, 0x80, 0x80, 255];
    const RED: [u8; 4] = [0xD0, 0x30, 0x30, 255];
    const BLUE: [u8; 4] = [0x20, 0x30, 0xC0, 255];
    const GREEN: [u8; 4] = [0x30, 0xB0, 0x40, 255];

    /// A page of `width × height` straight RGBA pixels.
    fn page(width: u32, height: u32, rgba: impl Fn(u32, u32) -> [u8; 4]) -> LevelSprites {
        gridded(width, height, TileGrid::DEFAULT, rgba)
    }

    fn gridded(
        width: u32,
        height: u32,
        grid: TileGrid,
        rgba: impl Fn(u32, u32) -> [u8; 4],
    ) -> LevelSprites {
        let image = Bgra8Image::from_fn(width, height, |x, y| {
            let [r, g, b, a] = rgba(x, y);
            [b, g, r, a]
        });
        LevelSprites::new(image, Pyramid::new(width, height, grid))
    }

    fn whole(sprites: &dyn SpriteSource) -> Shown<'_> {
        let pyramid = sprites.pyramid();
        Shown {
            sprites,
            crop: Rect::from_size(f64::from(pyramid.width()), f64::from(pyramid.height())),
            left: true,
            right: true,
        }
    }

    fn sample_page(sprites: &dyn SpriteSource) -> Option<[u8; 4]> {
        sample(&[whole(sprites)])
    }

    /// Whether `(x, y)` lies within `depth` pixels of the edge of a
    /// `width × height` page.
    fn near_edge(x: u32, y: u32, width: u32, height: u32, depth: u32) -> bool {
        x < depth || y < depth || x + depth >= width || y + depth >= height
    }

    fn close(color: [u8; 4], expected: [u8; 4], within: u8) -> bool {
        color
            .iter()
            .zip(expected)
            .all(|(&c, e)| c.abs_diff(e) <= within)
    }

    #[test]
    fn a_noisy_margin_wins_over_odd_corners() {
        // JPEG-like noise of up to ±3 on the paper margin, ink blocks in all
        // four corners, and a magenta page marker at (0, 0).
        let noisy = page(40, 56, |x, y| {
            if (x, y) == (0, 0) {
                return [0xFF, 0x00, 0xFF, 255];
            }
            if !(6..34).contains(&x) && !(6..50).contains(&y) {
                return INK;
            }
            if !near_edge(x, y, 40, 56, 8) {
                return GREY;
            }
            let noise = i16::try_from((x * 31 + y * 17) % 7).unwrap() - 3;
            PAPER.map(|c| u8::try_from(i16::from(c) + noise).unwrap_or(c))
        });
        let color = sample_page(&noisy).unwrap();
        assert!(close(color, PAPER, 2), "{color:?}");
        assert_eq!(color[3], 255);
        assert_eq!(
            sample_page(&noisy),
            Some(color),
            "the same pixels, the same colour"
        );
        // A clean margin gives its exact colour.
        let clean = page(40, 56, |x, y| {
            if near_edge(x, y, 40, 56, 8) {
                PAPER
            } else {
                GREY
            }
        });
        assert_eq!(sample_page(&clean), Some(PAPER));
    }

    #[test]
    fn a_thin_scanner_edge_never_decides_the_colour() {
        for (width, height) in [(40, 56), (12, 10), (6, 6)] {
            for thickness in [1, 2] {
                // Pages under nine pixels skip one ring only.
                if width.min(height) < 9 && thickness == 2 {
                    continue;
                }
                let scanned = page(width, height, |x, y| {
                    if near_edge(x, y, width, height, thickness) {
                        INK
                    } else {
                        PAPER
                    }
                });
                assert_eq!(
                    sample_page(&scanned),
                    Some(PAPER),
                    "{width}×{height}, {thickness} px edge"
                );
            }
        }
        // On a large page the band comes from the coarsest level, where the
        // edge is blended into its outermost ring.
        let large = page(2000, 1500, |x, y| {
            if near_edge(x, y, 2000, 1500, 2) {
                INK
            } else {
                PAPER
            }
        });
        assert_eq!(large.pyramid().top_level(), 2);
        assert_eq!(sample_page(&large), Some(PAPER));
    }

    #[test]
    fn illustrated_and_graded_borders_give_their_densest_colour() {
        let (width, height) = (64, 80);
        let rainbow = |x: u32| {
            let t = u8::try_from(x * 255 / (width - 1)).unwrap();
            [t, 255 - t, t / 2 + 64, 255]
        };
        // Artwork bleeds over the top edge, a faint vignette shades the
        // sides, and the bottom is plain paper.
        let vignette = |y: u32| {
            let shade = u8::try_from(y * 6 / (height - 1)).unwrap();
            [0xF0 + shade, 0xE8 + shade, 0xD8 + shade, 255]
        };
        let illustrated = |flip_x: bool, flip_y: bool| {
            page(width, height, move |x, y| {
                let x = if flip_x { width - 1 - x } else { x };
                let y = if flip_y { height - 1 - y } else { y };
                if y < 8 {
                    rainbow(x)
                } else if y >= height - 8 {
                    PAPER
                } else if x < 8 || x >= width - 8 {
                    vignette(y)
                } else {
                    GREY
                }
            })
        };
        let color = sample_page(&illustrated(false, false)).unwrap();
        for (channel, (c, low)) in color.iter().zip([0xF0, 0xE8, 0xD8]).enumerate() {
            assert!(
                (low..=low + 6).contains(c),
                "channel {channel} of {color:?}"
            );
        }
        // The colour depends on the pixels, not on the order they are read.
        for (flip_x, flip_y) in [(true, false), (false, true), (true, true)] {
            assert_eq!(
                sample_page(&illustrated(flip_x, flip_y)),
                Some(color),
                "{flip_x} {flip_y}"
            );
        }
        // A smooth diagonal gradient has no flat colour: its pick is still
        // a colour of the border, the same when a half turn reorders it.
        let gradient = |flip: bool| {
            page(width, height, move |x, y| {
                let (x, y) = if flip {
                    (width - 1 - x, height - 1 - y)
                } else {
                    (x, y)
                };
                let t = u8::try_from((x + y) * 255 / (width + height - 2)).unwrap();
                [t, t, 255 - t, 255]
            })
        };
        let picked = sample_page(&gradient(false)).unwrap();
        assert_eq!(picked[0], picked[1]);
        assert!(picked[2].abs_diff(255 - picked[0]) <= 1, "{picked:?}");
        assert_eq!(sample_page(&gradient(true)), Some(picked));
    }

    #[test]
    fn transparent_border_pixels_count_for_nothing() {
        let (width, height) = (40, 56);
        // The left half of the border is transparent red, the right opaque
        // blue.
        let half = page(width, height, |x, y| {
            match (near_edge(x, y, width, height, 8), x < 20) {
                (false, _) => GREY,
                (true, true) => [0xD0, 0x30, 0x30, 0],
                (true, false) => BLUE,
            }
        });
        assert_eq!(sample_page(&half), Some(BLUE));
        // On a wide page, mostly transparent rows lose to opaque columns
        // that have fewer pixels, even where their alpha would outweigh
        // them.
        let faint = |rows: u8, columns: u8| {
            page(80, 40, move |x, y| {
                if !(8..32).contains(&y) {
                    [0x30, 0xB0, 0x40, rows]
                } else if !(8..72).contains(&x) {
                    [0xD0, 0x30, 0x30, columns]
                } else {
                    GREY
                }
            })
        };
        assert_eq!(sample_page(&faint(120, 255)), Some(RED));
        // Without an opaque pixel, every pixel weighs by its alpha.
        assert_eq!(sample_page(&faint(100, 40)), Some(GREEN));
        assert_eq!(sample_page(&faint(20, 100)), Some(RED));
        // A wholly transparent border has no colour.
        let clear = page(width, height, |x, y| {
            if near_edge(x, y, width, height, 8) {
                [0xFF, 0xFF, 0xFF, 0]
            } else {
                PAPER
            }
        });
        assert_eq!(sample_page(&clear), None);
        assert_eq!(sample(&[]), None);
    }

    #[test]
    fn pixels_between_two_colours_never_blend_them() {
        // Three colours a bin apart: the middle one, 2% of the border,
        // joins the other two into one neighbourhood. The colour is still
        // the majority's, not a blend of the three.
        for (major, minor, bridge) in [
            ([0x18; 3], [0x38; 3], [0x28; 3]),
            ([0xF3, 0xEB, 0xDB], [0xD0, 0xC8, 0xB8], [0xE0, 0xD8, 0xC8]),
        ] {
            let mixed = page(40, 56, |x, y| {
                let [r, g, b] = match (x + y * 40) % 50 {
                    0 => bridge,
                    1..=19 => minor,
                    _ => major,
                };
                [r, g, b, 255]
            });
            assert_eq!(
                sample_page(&mixed),
                Some([major[0], major[1], major[2], 255])
            );
        }
    }

    #[test]
    fn tiny_pages_use_every_border_pixel() {
        let one = page(1, 1, |_, _| RED);
        assert_eq!(sample_page(&one), Some(RED));
        // The minority sits at (0, 0), so the majority of the border wins.
        let two = page(2, 2, |x, y| if (x, y) == (0, 0) { BLUE } else { RED });
        assert_eq!(sample_page(&two), Some(RED));
        let row = page(3, 1, |x, _| if x == 0 { BLUE } else { RED });
        assert_eq!(sample_page(&row), Some(RED));
        let column = page(1, 3, |_, y| if y == 0 { BLUE } else { RED });
        assert_eq!(sample_page(&column), Some(RED));
        // Four pixels have no ring to spare: the outer one decides.
        let four = page(
            4,
            4,
            |x, y| if near_edge(x, y, 4, 4, 1) { RED } else { BLUE },
        );
        assert_eq!(sample_page(&four), Some(RED));
    }

    /// The band, as how often it reads each pixel: each pixel encodes its
    /// own coordinates. Small sprites keep the sweep below fast.
    fn band(width: u32, height: u32, left: bool, right: bool) -> BTreeMap<(u32, u32), usize> {
        let grid = if width.max(height) <= 64 {
            TileGrid::new(64, 1)
        } else {
            TileGrid::DEFAULT
        };
        let coordinates = gridded(width, height, grid, |x, y| {
            [u8::try_from(x).unwrap(), u8::try_from(y).unwrap(), 0, 255]
        });
        let mut seen = BTreeMap::new();
        Band::new(&Shown {
            left,
            right,
            ..whole(&coordinates)
        })
        .visit(|[_, g, r, _]| *seen.entry((u32::from(r), u32::from(g))).or_default() += 1);
        seen
    }

    #[test]
    fn the_band_reads_each_ring_pixel_once_and_skips_inner_edges() {
        for width in 1..=40 {
            for height in 1..=40 {
                let short = width.min(height);
                let inset = ((short - 1) / 4).min(2);
                let depths = inset..inset + (short / 16).clamp(1, 8);
                for (left, right) in [(true, true), (true, false), (false, true)] {
                    let seen = band(width, height, left, right);
                    let case = format!("{width}×{height}, left {left}, right {right}");
                    assert!(seen.values().all(|&n| n == 1), "{case}: read twice");
                    let expected: Vec<_> = (0..height)
                        .flat_map(|y| (0..width).map(move |x| (x, y)))
                        .filter(|&(x, y)| {
                            depths.clone().any(|d| {
                                let low = if left { d } else { 0 };
                                let high = width - 1 - if right { d } else { 0 };
                                let (top, bottom) = (d, height - 1 - d);
                                let row = (y == top || y == bottom) && (low..=high).contains(&x);
                                let column = (left && x == low || right && x == high)
                                    && (top..=bottom).contains(&y);
                                row || column
                            })
                        })
                        .collect();
                    let read: Vec<_> = {
                        let mut read: Vec<_> = seen.keys().copied().collect();
                        read.sort_by_key(|&(x, y)| (y, x));
                        read
                    };
                    assert_eq!(read, expected, "{case}");
                    // An inner edge's own column is never read outside the
                    // band's rows, unless the page is too narrow to keep it
                    // apart from the outer column.
                    let inner = (!left).then_some(0).or((!right).then_some(width - 1));
                    if let Some(inner) = inner.filter(|_| width > depths.end) {
                        let rows = depths
                            .clone()
                            .flat_map(|d| [d, height - 1 - d])
                            .collect::<Vec<_>>();
                        assert!(
                            read.iter().all(|&(x, y)| x != inner || rows.contains(&y)),
                            "{case}"
                        );
                    }
                }
            }
        }
        // Rings of a large page stop at eight.
        assert_eq!(band(255, 200, true, true).len(), {
            (2..10)
                .map(|d: u32| 2 * (255 - 2 * d) + 2 * (200 - 2 * d - 2))
                .sum::<u32>() as usize
        });
    }

    #[test]
    fn a_frame_marks_the_edges_away_from_the_spine_and_the_cut() {
        let sprites = page(4, 4, |_, _| PAPER);
        let entry = |portion| {
            Some((
                &sprites as &dyn SpriteSource,
                Rect::from_size(4.0, 4.0),
                portion,
            ))
        };
        let edges = |pages: Vec<Option<(&dyn SpriteSource, Rect, PagePortion)>>| {
            Shown::frame(pages)
                .iter()
                .map(|page| (page.left, page.right))
                .collect::<Vec<_>>()
        };
        assert_eq!(edges(vec![entry(PagePortion::Whole)]), [(true, true)]);
        assert_eq!(
            edges(vec![entry(PagePortion::Whole), entry(PagePortion::Whole)]),
            [(true, false), (false, true)]
        );
        // A divided page's cut is an inner edge.
        assert_eq!(edges(vec![entry(PagePortion::Left)]), [(true, false)]);
        assert_eq!(edges(vec![entry(PagePortion::Right)]), [(false, true)]);
        // A failed page keeps its place beside the other.
        assert_eq!(
            edges(vec![None, entry(PagePortion::Whole)]),
            [(false, true)]
        );
        assert_eq!(
            edges(vec![entry(PagePortion::Whole), None]),
            [(true, false)]
        );
        assert!(edges(vec![None]).is_empty());
    }

    /// A tall page whose left and right margins are `left` and `right` and
    /// whose top and bottom margins are `rows`.
    fn margins(left: [u8; 4], right: [u8; 4], rows: [u8; 4]) -> LevelSprites {
        page(24, 120, move |x, y| {
            if !(6..114).contains(&y) {
                rows
            } else if x < 6 {
                left
            } else if x >= 18 {
                right
            } else {
                GREY
            }
        })
    }

    #[test]
    fn a_spread_samples_its_outer_perimeter_only() {
        // Each page's columns outweigh its rows, so whichever columns the
        // band reads decide the colour. The inner columns are blue: read with
        // the outer red ones, they would tie, and with the blue rows win.
        let first = margins(RED, BLUE, BLUE);
        let second = margins(BLUE, RED, BLUE);
        let spread = |pages: [&LevelSprites; 2]| {
            sample(&Shown::frame(pages.map(|page| {
                Some((
                    page as &dyn SpriteSource,
                    Rect::from_size(24.0, 120.0),
                    PagePortion::Whole,
                ))
            })))
        };
        assert_eq!(spread([&first, &second]), Some(RED));
        // Alone, every side counts.
        assert_eq!(sample_page(&first), Some(BLUE));
        // Side by side the other way, the blue columns face out.
        let rows_red = [margins(RED, BLUE, RED), margins(BLUE, RED, RED)];
        assert_eq!(spread([&rows_red[1], &rows_red[0]]), Some(BLUE));
    }

    #[test]
    fn a_divided_half_reads_its_own_crop() {
        // A wide page split down the middle: each half's outer margin is
        // its own colour, and the middle around the cut is green.
        let wide = page(120, 100, |x, y| {
            if !(8..92).contains(&y) {
                if (30..90).contains(&x) { GREEN } else { PAPER }
            } else if x < 8 {
                RED
            } else if x >= 112 {
                BLUE
            } else if (52..68).contains(&x) {
                GREEN
            } else {
                GREY
            }
        });
        let half = |crop, portion| {
            sample(&Shown::frame([Some((
                &wide as &dyn SpriteSource,
                crop,
                portion,
            ))]))
        };
        assert_eq!(
            half(Rect::new(0.0, 0.0, 60.0, 100.0), PagePortion::Left),
            Some(RED)
        );
        assert_eq!(
            half(Rect::new(60.0, 0.0, 120.0, 100.0), PagePortion::Right),
            Some(BLUE)
        );
        // The same crop read on all four sides takes the cut's green.
        let all_sides = Shown {
            crop: Rect::new(0.0, 0.0, 60.0, 100.0),
            ..whole(&wide)
        };
        assert_eq!(sample(&[all_sides]), Some(GREEN));
    }

    #[test]
    fn the_canvas_keeps_a_frame_colour_until_another_frame() {
        let key = |index| {
            FrameKey::new(
                &[(
                    PagePlacement {
                        index,
                        portion: PagePortion::Whole,
                    },
                    None,
                )],
                [true],
                None,
            )
        };
        let mut auto = AutoCanvas::default();
        // No pixels yet: nothing shows, and the next publish samples again.
        auto.follow(key(0), || None);
        assert!(!auto.settle());
        auto.follow(key(0), || Some(Some(PAPER)));
        assert!(auto.settle());
        assert_eq!(auto.shown(), Some(PAPER));
        // Refinement of the same frame is never sampled.
        auto.follow(key(0), || unreachable!("the frame was sampled"));
        assert!(!auto.settle());
        assert_eq!(auto.samples, 2);
        // A transparent page shows the theme's canvas.
        auto.follow(key(1), || Some(None));
        assert!(auto.settle());
        assert_eq!(auto.shown(), None);
        let dark = theme(Choice::Dark);
        assert_eq!(
            auto.paint(&dark, 1.0),
            dark.background(BackgroundMode::Themed)
        );
        assert!(!auto.settle());
    }

    #[test]
    fn a_frame_key_follows_pages_left_to_right() {
        let placement = |index| PagePlacement {
            index,
            portion: PagePortion::Whole,
        };
        let pair = |first, second, loaded: [bool; 2]| {
            FrameKey::new(
                &[(placement(first), None), (placement(second), None)],
                loaded,
                None,
            )
        };
        let ltr = pair(0, 1, [true; 2]);
        assert_ne!(ltr, pair(1, 0, [true; 2]));
        assert_eq!(ltr, pair(0, 1, [true; 2]));
        // A page that loads after failing makes another frame, which is
        // sampled again.
        assert_ne!(ltr, pair(0, 1, [false, true]));
        let half = FrameKey::new(
            &[(
                PagePlacement {
                    index: 0,
                    portion: PagePortion::Left,
                },
                None,
            )],
            [true],
            None,
        );
        assert_ne!(half, FrameKey::new(&[(placement(0), None)], [true], None));
    }
}
