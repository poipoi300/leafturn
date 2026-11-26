//! The canvas behind the pages, and NeeView's `BackgroundType.Auto`.
//!
//! NeeView 46.3 takes the Auto colour from the first page of the frame on
//! screen (`MainViewViewModel.SelectedPage`). The colour is the top-left
//! pixel of the first bitmap decoded for that page, made opaque
//! (`PictureInfo.SetPixelInfo`, `BitmapSourceExtension.GetOneColor`), and
//! later decodes of the page never replace it. The canvas follows when the
//! frame's content loads (`CanvasBackgroundSource.ContentChanged`).
//!
//! Leafturn samples the same pixel of the first pixels a page arrives with
//! and keeps it through refinement. The colour reaches the screen once the
//! page has settled: at once on a page with no move, and when a slide or
//! cross-fade ends otherwise, so a move never changes the canvas under it. A
//! later turn during a move replaces the colour still waiting. Where NeeView
//! paints black for a page without pixels, the canvas keeps its colour, and
//! before the first page it is the theme's. The colour is then moved
//! `auto_intensity` of the way from the theme's canvas towards the page's
//! colour, and back towards the theme's canvas as far as the chrome needs to
//! keep its contrast.

use std::cell::Cell;

use lt_core::pyramid::TileKey;
use lt_raster::source::SpriteSource;
use lt_theme::{BackgroundMode, ColorToken, ReaderTheme};

use super::theme::alpha;

/// The opaque colour of a page's top-left pixel, as NeeView's `GetOneColor`
/// reads it from the first bitmap of the page.
pub(super) fn sample(sprites: &dyn SpriteSource) -> [u8; 4] {
    let gutter = sprites.pyramid().grid().gutter();
    let sprite = sprites.sprite(TileKey {
        level: 0,
        col: 0,
        row: 0,
    });
    let [b, g, r, _] = sprite.pixel(gutter, gutter);
    [r, g, b, 255]
}

/// Source-over in gamma sRGB, as the GPU paints these layers.
pub(crate) fn over([r, g, b, a]: [u8; 4], fraction: f32, base: [f32; 3]) -> [f32; 3] {
    let a = f32::from(a) / 255.0 * fraction;
    let source = [r, g, b].map(|c| f32::from(c) / 255.0);
    std::array::from_fn(|i| source[i] * a + base[i] * (1.0 - a))
}

/// The WCAG contrast ratio of two opaque gamma sRGB colours.
pub(crate) fn contrast(a: [f32; 3], b: [f32; 3]) -> f32 {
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

/// One reader's Auto canvas: the page it follows, the colour sampled from
/// that page and the colour on screen.
#[derive(Debug, Default)]
pub(super) struct AutoCanvas {
    /// The first page of the frame, by its place in the book's order.
    page: Option<PageKey>,
    /// The colour sampled from that page, once it has pixels.
    sampled: Option<[u8; 4]>,
    /// The page colour on screen.
    shown: Option<[u8; 4]>,
    /// The last clamped colour and what it was computed from.
    memo: Cell<Option<(Memo, [u8; 4])>>,
    /// How many times a page was sampled.
    #[cfg(test)]
    pub samples: usize,
}

/// Which page the canvas follows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PageKey {
    /// The listing's handle, which a sort does not change.
    Listed(lt_core::page_order::PageHandle),
    /// Without a listing, the index and the order that gave it.
    Ordinal(usize, Option<lt_core::book_setting::PageSortMode>),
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
    /// Follows the first page of a published frame. A different page drops
    /// the colour it sampled and samples the new page; the same page, such
    /// as when its detail arrives, keeps its colour, and samples only if it
    /// had no pixels before. `sample` is `None` while the page has none.
    pub fn follow(&mut self, page: PageKey, sample: impl FnOnce() -> Option<[u8; 4]>) {
        if self.page != Some(page) {
            self.page = Some(page);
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
        if self.sampled.is_none() || self.sampled == self.shown {
            return false;
        }
        self.shown = self.sampled;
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
    /// Points the Auto canvas at the first page of the published frame, and
    /// samples that page if it has pixels the canvas has not seen. Other
    /// canvases sample nothing; choosing Auto samples the page on screen.
    pub(super) fn follow_canvas_page(&mut self, cx: &gpui_kit::App) {
        if self.appearance.background != BackgroundMode::Auto {
            return;
        }
        let Some((frame, _)) = self.frame else {
            return;
        };
        let first = frame.first();
        let page = self
            .visible
            .iter()
            .flatten()
            .find(|page| page.placement.index == first);
        let key = self
            .transforms
            .first_handle()
            .map_or(PageKey::Ordinal(first, self.sort_mode), PageKey::Listed);
        self.appearance.auto.follow(key, || {
            page.map(|page| sample(page.model.read(cx).source().as_ref()))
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
