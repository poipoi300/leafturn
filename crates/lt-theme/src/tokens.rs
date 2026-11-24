//! Stable file keys and dense paint-time indices.

use std::time::Duration;

use crate::color::{BLACK, WHITE};

macro_rules! tokens {
    ($(#[$doc:meta])* $id:ident { $($(#[$help:meta])* $variant:ident => $key:literal),+ }) => {
        $(#[$doc])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        #[repr(u16)]
        pub enum $id { $($(#[$help])* $variant),+ }
        impl $id {
            pub(crate) const KEYS: &[&str] = &[$($key),+];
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
    /// NeeView BackgroundType.Black.
    Black,
    /// NeeView BackgroundType.White.
    White,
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
        crate::color::over(self.color(ColorToken::OsdBackground), self.background(mode))
    }

    /// Opaque canvas for the selected background policy.
    pub fn background(&self, mode: BackgroundMode) -> [u8; 4] {
        match mode {
            BackgroundMode::Themed => self.color(ColorToken::ViewerBackground),
            BackgroundMode::Black => BLACK,
            BackgroundMode::White => WHITE,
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
