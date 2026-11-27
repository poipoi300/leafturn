//! Stable file keys and dense paint-time indices.

use std::time::Duration;

use crate::{
    canvas::{CHECK, CHECK_DARK, CustomBackground},
    color::{BLACK, WHITE},
};

macro_rules! tokens {
    ($(#[$doc:meta])* $id:ident { $($(#[doc = $help:literal])+ $variant:ident => $key:literal),+ }) => {
        $(#[$doc])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        #[repr(u16)]
        pub enum $id { $($(#[doc = $help])+ $variant),+ }
        impl $id {
            pub(crate) const KEYS: &[&str] = &[$($key),+];
            /// Each token's documentation, which the published schema carries.
            pub(crate) const HELP: &[&str] = &[$(concat!($($help),+)),+];
            /// Every token, in key order.
            pub const ALL: &[Self] = &[$(Self::$variant),+];

            /// The dotted key a theme file sets the token with.
            #[must_use]
            pub const fn key(self) -> &'static str {
                Self::KEYS[self as usize]
            }

            /// The token a dotted key names, if any.
            #[must_use]
            pub fn from_key(key: &str) -> Option<Self> {
                Self::KEYS.iter().position(|&k| k == key).map(|i| Self::ALL[i])
            }
        }
    };
}

tokens! {
    /// An sRGB colour used by the reader.
    ColorToken {
        /// Canvas behind the page.
        ViewerBackground => "viewer.background",
        /// Surface behind status text.
        OsdBackground => "osd.background",
        /// Status text.
        OsdForeground => "osd.foreground",
        /// Fill of the list row for the current page.
        ListCurrentBackground => "list.current.background",
        /// Solid mark beside the current page's row.
        ListCurrentIndicator => "list.current.indicator",
        /// Outline of the list row under the keyboard cursor.
        ListFocusBorder => "list.focus.border",
        /// Fill of a list row under the pointer.
        ListHoverBackground => "list.hover.background",
        /// Fill of a list row while the pointer presses it.
        ListPressedBackground => "list.pressed.background"
    }
}
tokens! {
    /// A distance in logical pixels.
    LengthToken {
        /// Margin on each side of the fitted page.
        ViewerGutter => "viewer.gutter"
    }
}
tokens! {
    /// Reader animation timings.
    DurationToken {
        /// Standard page transition.
        Transition => "motion.transition",
        /// Transition under the OS reduced-motion preference.
        Reduced => "motion.reduced"
    }
}

/// Canvas policy selected by reader settings.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BackgroundMode {
    /// Use the resolved viewer colour.
    #[default]
    Themed,
    /// NeeView BackgroundType.Black, in [`CanvasColors::black`].
    Black,
    /// NeeView BackgroundType.White, in [`CanvasColors::white`].
    White,
    /// NeeView BackgroundType.Auto: a colour taken from the page on screen.
    /// The reader samples and clamps it; with no page the viewer colour shows.
    Auto,
    /// NeeView BackgroundType.Check: a light checkerboard, which shows where
    /// a page is transparent.
    Check,
    /// NeeView BackgroundType.CheckDark: the same checkerboard, dark.
    CheckDark,
    /// NeeView BackgroundType.Custom: [`CanvasColors::custom`], a colour and
    /// optionally an image over it.
    Custom,
}

/// The colours the configurable canvases paint.
#[derive(Clone, Debug, PartialEq)]
pub struct CanvasColors {
    /// What the Black canvas paints. Opaque sRGB.
    pub black: [u8; 4],
    /// What the White canvas paints. Opaque sRGB.
    pub white: [u8; 4],
    /// How far the Auto canvas moves from the viewer colour towards the
    /// page's colour, from 0 to 1, in OKLab.
    pub auto_intensity: f64,
    /// What the Custom canvas paints.
    pub custom: CustomBackground,
}

impl Default for CanvasColors {
    /// Black and white as NeeView paints them, Auto at the full page colour,
    /// and the custom canvas as `BrushSource.Reset` leaves it.
    fn default() -> Self {
        Self {
            black: BLACK,
            white: WHITE,
            auto_intensity: 1.0,
            custom: CustomBackground::default(),
        }
    }
}

/// Complete, validated paint data for one theme variant.
#[derive(Clone, Debug, PartialEq)]
pub struct ReaderTheme {
    pub(crate) colors: [[u8; 4]; ColorToken::KEYS.len()],
    pub(crate) lengths: [f64; LengthToken::KEYS.len()],
    pub(crate) durations: [Duration; DurationToken::KEYS.len()],
}

impl ReaderTheme {
    /// Straight (unpremultiplied) sRGB, in RGBA order.
    pub fn color(&self, token: ColorToken) -> [u8; 4] {
        self.colors[token as usize]
    }

    /// Logical pixels.
    pub fn length(&self, token: LengthToken) -> f64 {
        self.lengths[token as usize]
    }

    /// Duration for the current OS motion preference.
    pub fn transition(&self, reduced_motion: bool) -> Duration {
        let token = if reduced_motion {
            DurationToken::Reduced
        } else {
            DurationToken::Transition
        };
        self.durations[token as usize]
    }

    /// Opaque status surface, including when text overlays a page image.
    pub fn osd_background(&self, mode: BackgroundMode) -> [u8; 4] {
        self.osd_over(self.background(mode))
    }

    /// The opaque status surface over an opaque `canvas`.
    pub fn osd_over(&self, canvas: [u8; 4]) -> [u8; 4] {
        crate::color::over(self.color(ColorToken::OsdBackground), canvas)
    }

    /// Opaque canvas for the selected background policy with the default
    /// [`CanvasColors`]. Auto, before it has a page, paints the viewer colour.
    pub fn background(&self, mode: BackgroundMode) -> [u8; 4] {
        self.canvas(mode, &CanvasColors::default())
    }

    /// The opaque colour under the pages for `mode` with `colors`. Auto,
    /// which follows a page the theme cannot know, paints the viewer colour.
    /// A checkerboard's colour is that of its top-left square, which the
    /// chrome is composited over; the custom canvas's is the one under its
    /// image.
    pub fn canvas(&self, mode: BackgroundMode, colors: &CanvasColors) -> [u8; 4] {
        match mode {
            BackgroundMode::Themed | BackgroundMode::Auto => {
                self.color(ColorToken::ViewerBackground)
            }
            BackgroundMode::Black => colors.black,
            BackgroundMode::White => colors.white,
            BackgroundMode::Check => CHECK.even,
            BackgroundMode::CheckDark => CHECK_DARK.even,
            BackgroundMode::Custom => colors.custom.color,
        }
    }
}

impl Default for ReaderTheme {
    /// Leafturn's built-in reader palette, available before a file is loaded.
    fn default() -> Self {
        let canvas = [0x12, 0x14, 0x17, 255];
        let ink = |alpha| [0xe6, 0xe9, 0xec, alpha];
        Self {
            colors: [
                canvas,
                canvas,
                ink(255),
                ink(31),
                ink(255),
                ink(255),
                ink(20),
                ink(36),
            ],
            lengths: [8.0],
            durations: [Duration::from_millis(120), Duration::ZERO],
        }
    }
}
