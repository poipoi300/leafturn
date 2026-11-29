//! NeeView's patterned and custom canvases (`BackgroundType.Check`,
//! `CheckDark` and `Custom`), as data a renderer paints.
//!
//! NeeView 46.3 paints its checkerboards from `Styles/CheckBrushes.xaml`: an
//! 8 × 8 tile of the lighter colour with the darker colour in its top-left and
//! bottom-right quarters, stretched to a 16-pixel viewport and scaled back by
//! the display's DPI (`CanvasBackgroundSource.CreateBackgroundFrontBrush`),
//! so every square is 8 device pixels whatever the scale. The custom canvas is
//! `Background.CustomBackground`, a `BrushSource`: a colour, and optionally an
//! image over it (`BrushSource.CreateBackBrush` and `CreateFrontBrush`).

use std::path::PathBuf;

use crate::BackgroundMode;

/// How NeeView's `BrushSource` paints its image over its colour.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum BrushType {
    /// The colour alone.
    #[default]
    SolidColor,
    /// The image at its pixel size, repeated from the top-left corner.
    ImageTile,
    /// The image stretched to the canvas, aspect ignored.
    ImageFill,
    /// The whole image, as large as fits, centred.
    ImageUniform,
    /// The image covering the canvas, centred and cropped.
    ImageUniformToFill,
}

impl BrushType {
    /// Every brush in NeeView's order.
    pub const ALL: [Self; 5] = [
        Self::SolidColor,
        Self::ImageTile,
        Self::ImageFill,
        Self::ImageUniform,
        Self::ImageUniformToFill,
    ];

    /// Whether the brush paints an image over the colour.
    #[must_use]
    pub const fn paints_image(self) -> bool {
        !matches!(self, Self::SolidColor)
    }
}

/// What the Custom canvas paints: NeeView's `Background.CustomBackground`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct CustomBackground {
    /// Whether and how the image covers the colour.
    pub brush: BrushType,
    /// Opaque sRGB under the image, and the whole canvas for `SolidColor`.
    pub color: [u8; 4],
    /// The image the image brushes paint. Without one only the colour shows,
    /// as NeeView's transparent front brush leaves it.
    pub image: Option<PathBuf>,
}

/// `Colors.LightGray`, the colour `BrushSource.Reset` gives the custom canvas.
pub const LIGHT_GRAY: [u8; 4] = [0xD3, 0xD3, 0xD3, 0xFF];

impl Default for CustomBackground {
    /// NeeView's `BrushSource.Reset`: light grey, no image.
    fn default() -> Self {
        Self {
            brush: BrushType::SolidColor,
            color: LIGHT_GRAY,
            image: None,
        }
    }
}

/// A two-colour checkerboard anchored at the canvas's top-left corner.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Checker {
    /// The side of one square in device pixels.
    pub cell: f32,
    /// The squares whose column plus row is even, including the top-left one.
    pub even: [u8; 4],
    /// The other squares.
    pub odd: [u8; 4],
}

/// The side of one checkerboard square in device pixels.
pub const CHECKER_CELL: f32 = 8.0;

impl Checker {
    /// The colour of the square that holds device pixel `(x, y)`.
    #[must_use]
    pub fn at(&self, x: u32, y: u32) -> [u8; 4] {
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "the cell is a small positive whole number of pixels"
        )]
        let cell = (self.cell.max(1.0)) as u32;
        if (x / cell + y / cell).is_multiple_of(2) {
            self.even
        } else {
            self.odd
        }
    }

    /// Both colours, darker first in the light pattern's order.
    #[must_use]
    pub const fn colors(&self) -> [[u8; 4]; 2] {
        [self.even, self.odd]
    }
}

/// The light pattern: `#F0F0F0` quarters on a `#F8F8F8` tile.
pub const CHECK: Checker = Checker {
    cell: CHECKER_CELL,
    even: [0xF0, 0xF0, 0xF0, 0xFF],
    odd: [0xF8, 0xF8, 0xF8, 0xFF],
};

/// The dark pattern: `#181818` quarters on a `#1C1C1C` tile.
pub const CHECK_DARK: Checker = Checker {
    cell: CHECKER_CELL,
    even: [0x18, 0x18, 0x18, 0xFF],
    odd: [0x1C, 0x1C, 0x1C, 0xFF],
};

impl BackgroundMode {
    /// Every canvas, in the order [`Self::next`] steps through them.
    pub const ALL: [Self; 7] = [
        Self::Themed,
        Self::Black,
        Self::White,
        Self::Auto,
        Self::Check,
        Self::CheckDark,
        Self::Custom,
    ];

    /// The checkerboard this canvas paints, if it is one.
    #[must_use]
    pub const fn checker(self) -> Option<Checker> {
        match self {
            Self::Check => Some(CHECK),
            Self::CheckDark => Some(CHECK_DARK),
            _ => None,
        }
    }

    /// The canvas NeeView's `ToggleBackground` selects after this one.
    ///
    /// Upstream steps through `BackgroundType` in declaration order and wraps
    /// (`BackgroundStyleExceptions.GetToggle`). Leafturn's themed canvas
    /// enters that six-canvas cycle at [`Self::Black`].
    #[must_use]
    pub const fn next(self) -> Self {
        match self {
            Self::Themed | Self::Custom => Self::Black,
            Self::Black => Self::White,
            Self::White => Self::Auto,
            Self::Auto => Self::Check,
            Self::Check => Self::CheckDark,
            Self::CheckDark => Self::Custom,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checkerboards_match_neeviews_brushes() {
        // The top-left square is the darker quarter of NeeView's tile.
        assert_eq!(CHECK.at(0, 0), [0xF0, 0xF0, 0xF0, 0xFF]);
        assert_eq!(CHECK.at(8, 0), [0xF8, 0xF8, 0xF8, 0xFF]);
        assert_eq!(CHECK.at(7, 7), CHECK.even);
        assert_eq!(CHECK.at(8, 8), CHECK.even);
        assert_eq!(CHECK.at(0, 15), CHECK.odd);
        assert_eq!(CHECK_DARK.at(16, 0), CHECK_DARK.even);
        assert_eq!(CHECK_DARK.at(16, 9), CHECK_DARK.odd);
        assert_eq!(
            CHECK_DARK.colors(),
            [[0x18; 3], [0x1C; 3]].map(|[r, g, b]| [r, g, b, 255])
        );
        let tiny = Checker { cell: 0.0, ..CHECK };
        assert_eq!(tiny.at(1, 0), CHECK.odd);
    }

    #[test]
    fn toggle_visits_every_canvas_once_and_wraps() {
        let mut seen = Vec::new();
        let mut mode = BackgroundMode::Themed;
        for _ in 0..6 {
            mode = mode.next();
            seen.push(mode);
        }
        assert_eq!(
            seen,
            [
                BackgroundMode::Black,
                BackgroundMode::White,
                BackgroundMode::Auto,
                BackgroundMode::Check,
                BackgroundMode::CheckDark,
                BackgroundMode::Custom,
            ]
        );
        assert_eq!(mode.next(), BackgroundMode::Black);
        for mode in BackgroundMode::ALL {
            assert_eq!(
                mode.checker().is_some(),
                matches!(mode, BackgroundMode::Check | BackgroundMode::CheckDark)
            );
        }
    }

    #[test]
    fn custom_canvas_defaults_to_neeviews_reset() {
        let custom = CustomBackground::default();
        assert_eq!(custom.brush, BrushType::SolidColor);
        assert_eq!(custom.color, LIGHT_GRAY);
        assert!(custom.image.is_none());
        assert!(!BrushType::SolidColor.paints_image());
        assert!(BrushType::ALL[1..].iter().all(|brush| brush.paints_image()));
    }
}
