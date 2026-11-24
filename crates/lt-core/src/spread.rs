//! Reading frames over one immutable page order.
//!
//! Follows NeeView 46.3's PageFrameFactory, PageRange, PagePart and
//! PageFrameBox navigation at commit 686a433. A frame is built from the
//! approached edge, since a solo page can change pairing when turning back.

use std::num::NonZeroUsize;

use crate::{
    book_setting::{BookSetting, PageMode, ReadOrder},
    geom::Rect,
    reading::Turn,
};

/// Distance requested by a next or previous command.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TurnUnit {
    /// Turn past all the content in the current frame.
    #[default]
    Frame,
    /// In facing mode, shift the approached edge by one page.
    /// Single-page mode still advances by frame, including divided halves.
    Page,
}

/// Book-wide frame settings, separate from the per-book [BookSetting].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FrameConfig {
    /// A page is wide when its width strictly exceeds its height times this ratio.
    pub wide_ratio: f64,
    /// Fraction of the width shown from each outer edge in divide mode.
    /// NeeView clamps this setting to the range 0.1 through 1.0.
    pub divide_rate: f64,
}

impl Default for FrameConfig {
    fn default() -> Self {
        Self {
            wide_ratio: 1.0,
            divide_rate: 0.5,
        }
    }
}

/// The approached page and half, with the direction used to build its frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameAnchor {
    index: usize,
    second_half: bool,
    turn: Turn,
}

impl FrameAnchor {
    /// Approaches a page from the beginning of the order.
    #[must_use]
    pub const fn at(index: usize) -> Self {
        Self::from_edge(index, Turn::Next)
    }

    /// Approaches a page in the given direction. A divided page is entered
    /// through its first half when advancing and its second when going back.
    #[must_use]
    pub const fn from_edge(index: usize, turn: Turn) -> Self {
        Self {
            index,
            second_half: matches!(turn, Turn::Previous),
            turn,
        }
    }

    /// The page ordinal in the book order.
    #[must_use]
    pub const fn index(self) -> usize {
        self.index
    }

    /// Moves the anchor to the same occurrence's ordinal in a new order.
    #[must_use]
    pub const fn with_index(self, index: usize) -> Self {
        Self { index, ..self }
    }

    /// Returns to a remembered page, on the physical `half` that was showing
    /// when the book closed. The half applies only where the page divides, and
    /// its reading-order position follows the direction the book opens in now.
    #[must_use]
    pub const fn resume(index: usize, half: Option<Half>, order: ReadOrder) -> Self {
        let rtl = matches!(order, ReadOrder::RightToLeft);
        Self {
            index,
            second_half: match half {
                Some(Half::Left) => rtl,
                Some(Half::Right) => !rtl,
                None => false,
            },
            turn: Turn::Next,
        }
    }
}

/// A physical side of a divided page.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Half {
    /// The left side.
    Left,
    /// The right side.
    Right,
}

/// Portion of the oriented source shown by a placement.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PagePortion {
    /// The entire page.
    Whole,
    /// The physical left side.
    Left,
    /// The physical right side.
    Right,
}

impl PagePortion {
    /// The side of a divided page, or `None` for a whole page.
    #[must_use]
    pub const fn half(self) -> Option<Half> {
        match self {
            Self::Whole => None,
            Self::Left => Some(Half::Left),
            Self::Right => Some(Half::Right),
        }
    }

    /// Source rectangle in level-0 pixels, after image orientation.
    #[must_use]
    pub fn source_rect(self, width: u32, height: u32, config: FrameConfig) -> Rect {
        let width = f64::from(width);
        let height = f64::from(height);
        let part = width * config.divide_rate.clamp(0.1, 1.0);
        match self {
            Self::Whole => Rect::from_size(width, height),
            Self::Left => Rect::from_size(part, height),
            Self::Right => Rect::new(width - part, 0.0, width, height),
        }
    }
}

/// A page occurrence and the portion shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PagePlacement {
    /// The page ordinal in the book order.
    pub index: usize,
    /// The source portion to display.
    pub portion: PagePortion,
}

/// A frame's content in normalized book order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Content {
    Whole(usize),
    Half { index: usize, second: bool },
    Pair { first: usize, last: usize },
}

/// One snapshot of a single or facing frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PageFrame(Content);

impl PageFrame {
    /// Builds a frame at an anchor using oriented dimensions. Unknown dimensions
    /// produce a provisional solo page wherever they affect pairing or division.
    /// Resolve again at the same anchor as dimensions arrive.
    #[must_use]
    pub fn resolve(
        anchor: FrameAnchor,
        count: NonZeroUsize,
        book: &BookSetting,
        config: FrameConfig,
        mut dimensions: impl FnMut(usize) -> Option<(u32, u32)>,
    ) -> Option<Self> {
        Self::resolve_display(anchor, count, book, config, |index| {
            dimensions(index).map(|(w, h)| (f64::from(w), f64::from(h)))
        })
    }

    /// Resolves a frame using oriented display sizes, including non-square pixels.
    #[must_use]
    pub fn resolve_display(
        anchor: FrameAnchor,
        count: NonZeroUsize,
        book: &BookSetting,
        config: FrameConfig,
        mut dimensions: impl FnMut(usize) -> Option<(f64, f64)>,
    ) -> Option<Self> {
        let index = anchor.index;
        if index >= count.get() {
            return None;
        }
        let mut wide =
            |index| dimensions(index).map(|(width, height)| width > height * config.wide_ratio);
        let solo = Some(Self(Content::Whole(index)));
        if book.page_mode == PageMode::SinglePage {
            return if book.divide_page && wide(index) == Some(true) {
                Some(Self(Content::Half {
                    index,
                    second: anchor.second_half,
                }))
            } else {
                solo
            };
        }
        let Some(neighbor) = adjacent(index, anchor.turn, count) else {
            return solo;
        };
        let last = count.get() - 1;
        if (book.single_first_page && index.min(neighbor) == 0)
            || (book.single_last_page && index.max(neighbor) == last)
            || (book.wide_page && (wide(index) != Some(false) || wide(neighbor) != Some(false)))
        {
            return solo;
        }
        Some(Self(Content::Pair {
            first: index.min(neighbor),
            last: index.max(neighbor),
        }))
    }

    /// The first ordinal in the frame, independent of visual order.
    #[must_use]
    pub const fn first(self) -> usize {
        match self.0 {
            Content::Whole(index) | Content::Half { index, .. } => index,
            Content::Pair { first, .. } => first,
        }
    }

    /// The last ordinal in the frame, independent of visual order.
    #[must_use]
    pub const fn last(self) -> usize {
        match self.0 {
            Content::Whole(index) | Content::Half { index, .. } => index,
            Content::Pair { last, .. } => last,
        }
    }

    /// The page and physical half to remember for this frame. A facing pair
    /// is remembered by its lowest ordinal, as NeeView remembers its first
    /// page, and shows no half.
    #[must_use]
    pub fn remembered(self, order: ReadOrder) -> (usize, Option<Half>) {
        let half = self
            .placements(order)
            .next()
            .and_then(|placement| placement.portion.half());
        (self.first(), half)
    }

    /// The anchor after a change of page mode or divide setting.
    #[must_use]
    pub const fn restart(self) -> FrameAnchor {
        FrameAnchor::at(self.first())
    }

    /// Placements in physical left-to-right order.
    pub fn placements(self, order: ReadOrder) -> impl Iterator<Item = PagePlacement> {
        let whole = |index| PagePlacement {
            index,
            portion: PagePortion::Whole,
        };
        let rtl = order == ReadOrder::RightToLeft;
        let (left, right) = match self.0 {
            Content::Whole(index) => (whole(index), None),
            Content::Half { index, second } => {
                let portion = if second == rtl {
                    PagePortion::Left
                } else {
                    PagePortion::Right
                };
                (PagePlacement { index, portion }, None)
            }
            Content::Pair { first, last } if rtl => (whole(last), Some(whole(first))),
            Content::Pair { first, last } => (whole(first), Some(whole(last))),
        };
        [Some(left), right].into_iter().flatten()
    }

    /// The anchor for the requested step, or None at the end in that direction.
    #[must_use]
    pub fn step(self, turn: Turn, unit: TurnUnit, count: NonZeroUsize) -> Option<FrameAnchor> {
        if let Content::Half { index, second } = self.0
            && second == (turn == Turn::Previous)
        {
            return Some(FrameAnchor {
                index,
                second_half: !second,
                turn,
            });
        }
        let edge = match (turn, unit) {
            (Turn::Next, TurnUnit::Page) | (Turn::Previous, TurnUnit::Frame) => self.first(),
            (Turn::Previous, TurnUnit::Page) | (Turn::Next, TurnUnit::Frame) => self.last(),
        };
        adjacent(edge, turn, count).map(|index| FrameAnchor::from_edge(index, turn))
    }
}

fn adjacent(index: usize, turn: Turn, count: NonZeroUsize) -> Option<usize> {
    match turn {
        Turn::Previous => index.checked_sub(1),
        Turn::Next => index.checked_add(1).filter(|&index| index < count.get()),
    }
}

pub use crate::stretch::FittedPage;

/// Fits a single image or a left-to-right pair into the viewport. Inputs
/// must have positive extents. Uses NeeView's default Uniform frame stretch,
/// UniformHeight spread stretch, centered alignment and -1 DIP content space.
#[must_use]
pub fn fit_frame(
    left: Rect,
    right: Option<Rect>,
    viewport: Rect,
) -> (FittedPage, Option<FittedPage>) {
    crate::stretch::StretchPolicy::default()
        .measure(left, right, viewport, 0.0, 1.0)
        .expect("the viewport has positive extents")
        .place(1.0, 1.0)
}
