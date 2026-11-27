//! What revision 4 of `lt:stream@1` adds for video pages: how a decoded video
//! track looks (orientation, square-pixel size, colour, HDR), how host and
//! worker agree on the colour of the BGRA pixels, playback rates, and bitmap
//! subtitle cues.
//!
//! Colour is described with ITU-T H.273 code points, which are also the
//! numbers FFmpeg, Matroska and ISO BMFF use, so a worker copies them from
//! the container without translation.

use serde::{Deserialize, Serialize};

/// The slowest playback rate, times 1000.
pub const MIN_RATE_MILLI: u32 = 250;

/// The fastest playback rate, times 1000.
pub const MAX_RATE_MILLI: u32 = 4000;

/// H.273 colour primaries of ITU-R BT.709 and sRGB.
pub const PRIMARIES_BT709: u8 = 1;

/// H.273 colour primaries of ITU-R BT.2020 and BT.2100.
pub const PRIMARIES_BT2020: u8 = 9;

/// H.273 code point for "unspecified", in every table.
pub const UNSPECIFIED: u8 = 2;

/// H.273 transfer characteristic of IEC 61966-2-1 (sRGB).
pub const TRANSFER_SRGB: u8 = 13;

/// H.273 transfer characteristic of SMPTE ST 2084, the PQ curve of HDR10.
pub const TRANSFER_PQ: u8 = 16;

/// H.273 transfer characteristic of ARIB STD-B67, hybrid log-gamma.
pub const TRANSFER_HLG: u8 = 18;

/// H.273 matrix coefficients of an RGB (identity) picture.
pub const MATRIX_IDENTITY: u8 = 0;

/// The most pixel bytes one bitmap cue may carry, so its message stays well
/// under the wire's payload limit. A worker scales larger cues down.
pub const MAX_BITMAP_CUE_BYTES: usize = 3 << 20;

/// The turn and mirror a container's display matrix asks for, normalised to
/// quarter turns.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Orientation {
    /// Clockwise quarter turns, 0..=3, applied after the mirror.
    pub quarter_turns: u8,
    /// The coded picture is mirrored left to right first.
    pub mirrored: bool,
}

impl Orientation {
    /// No turn and no mirror.
    pub const UPRIGHT: Self = Self {
        quarter_turns: 0,
        mirrored: false,
    };

    /// Whether the turn swaps width and height.
    #[must_use]
    pub const fn transposes(self) -> bool {
        self.quarter_turns % 2 == 1
    }

    /// The size a `width` by `height` picture shows at.
    #[must_use]
    pub const fn display_size(self, width: u32, height: u32) -> (u32, u32) {
        if self.transposes() {
            (height, width)
        } else {
            (width, height)
        }
    }
}

/// How bright a track's signal can get.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DynamicRange {
    /// Standard dynamic range.
    Sdr,
    /// HDR with the PQ curve (HDR10 and its relatives).
    Pq,
    /// HDR with hybrid log-gamma.
    Hlg,
}

/// The colour of a picture in H.273 code points.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ColourInfo {
    /// Colour primaries.
    pub primaries: u8,
    /// Transfer characteristics.
    pub transfer: u8,
    /// Matrix coefficients between RGB and the coded components.
    pub matrix: u8,
    /// Components use the full code range rather than the narrow one.
    pub full_range: bool,
}

impl ColourInfo {
    /// 8-bit sRGB pixels, the default output of a worker.
    pub const SRGB: Self = Self {
        primaries: PRIMARIES_BT709,
        transfer: TRANSFER_SRGB,
        matrix: MATRIX_IDENTITY,
        full_range: true,
    };

    /// Which dynamic range the transfer characteristics imply.
    #[must_use]
    pub const fn dynamic_range(self) -> DynamicRange {
        match self.transfer {
            TRANSFER_PQ => DynamicRange::Pq,
            TRANSFER_HLG => DynamicRange::Hlg,
            _ => DynamicRange::Sdr,
        }
    }
}

/// Static HDR metadata: the SMPTE ST 2086 mastering display and the
/// CTA-861.3 content light levels, each when the container gives it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct HdrMetadata {
    /// Peak luminance of the mastering display in cd/m².
    pub mastering_max_nits: Option<u32>,
    /// Black level of the mastering display in 0.0001 cd/m².
    pub mastering_min: Option<u32>,
    /// Maximum content light level in cd/m².
    pub max_cll: Option<u32>,
    /// Maximum frame-average light level in cd/m².
    pub max_fall: Option<u32>,
}

/// The video track a stream decodes, as the worker shows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct VideoDetails {
    /// The track's id in [`super::MediaInfo::tracks`].
    pub track: u32,
    /// Coded picture width.
    pub coded_width: u32,
    /// Coded picture height.
    pub coded_height: u32,
    /// Sample aspect ratio, width over height; `(1, 1)` for square pixels.
    pub sample_aspect: (u32, u32),
    /// The display matrix, normalised.
    pub orientation: Orientation,
    /// Width after square pixels and the orientation: how frames arrive.
    pub display_width: u32,
    /// Height after square pixels and the orientation.
    pub display_height: u32,
    /// The coded colour.
    pub colour: ColourInfo,
    /// Static HDR metadata, when the container carries any.
    pub hdr: Option<HdrMetadata>,
}

/// How a subtitle track's cues arrive.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SubtitleForm {
    /// Text cues (SubRip, ASS, WebVTT, timed text) as
    /// [`super::StreamWorker::Subtitle`].
    Text,
    /// Pictures (PGS, DVD, DVB) as [`super::StreamWorker::BitmapSubtitle`].
    Bitmap,
}

/// One subtitle track.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SubtitleDetails {
    /// The track's id in [`super::MediaInfo::tracks`].
    pub track: u32,
    /// How its cues arrive.
    pub form: SubtitleForm,
}

/// What `Describe` reports beyond [`super::MediaInfo`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MediaDetails {
    /// The video track frames come from, if any.
    pub video: Option<VideoDetails>,
    /// Every subtitle track, in container order.
    pub subtitles: Vec<SubtitleDetails>,
}

/// How HDR brightness is brought into SDR.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ToneMap {
    /// The ITU-R BT.2390 EETF: highlights roll off above a knee, darker
    /// content is untouched.
    #[default]
    Bt2390,
    /// John Hable's filmic curve, which also lifts contrast in mid-tones.
    Hable,
    /// Clips at SDR white. Cheapest, and loses every highlight.
    Clip,
}

/// What the host wants the BGRA pixels to mean.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ColourTarget {
    /// 8-bit sRGB. SDR pictures convert with their own matrix and range;
    /// HDR pictures are tone-mapped with the curve and gamut-mapped to BT.709.
    Srgb(ToneMap),
    /// The source's primaries and transfer with only the matrix undone, for a
    /// host that manages colour itself.
    Source,
}

impl Default for ColourTarget {
    fn default() -> Self {
        Self::Srgb(ToneMap::default())
    }
}

/// The worker's answer to `Colour`: what the pixels will be.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ColourOutput {
    /// The colour the BGRA bytes are encoded in.
    pub colour: ColourInfo,
    /// The curve applied to bring HDR into SDR, if any.
    pub tone_map: Option<ToneMap>,
}

/// One picture of a bitmap cue, in straight-alpha BGRA.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BitmapRect {
    /// Left edge on the cue's canvas.
    pub x: u32,
    /// Top edge on the cue's canvas.
    pub y: u32,
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// `width * height` pixels, four bytes each, tightly packed.
    pub bgra: Vec<u8>,
}

/// A bitmap subtitle event. It replaces every earlier bitmap cue; one with
/// no rectangles clears the screen.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BitmapCue {
    /// The generation that produced it.
    pub generation: u32,
    /// First media time shown.
    pub start_us: i64,
    /// Media time it disappears, `i64::MAX` until the next cue replaces it.
    pub end_us: i64,
    /// Width of the canvas the rectangles are placed on; the host stretches
    /// it over the displayed picture.
    pub canvas_width: u32,
    /// Height of that canvas.
    pub canvas_height: u32,
    /// The pictures, back to front.
    pub rects: Vec<BitmapRect>,
}

impl BitmapCue {
    /// Pixel bytes the cue carries.
    #[must_use]
    pub fn bytes(&self) -> usize {
        self.rects.iter().map(|rect| rect.bgra.len()).sum()
    }

    /// Checks what an untrusted worker sent: every rectangle lies on the
    /// canvas with exactly its pixels, the canvas is not empty, the cue does
    /// not end before it starts, and it fits [`MAX_BITMAP_CUE_BYTES`].
    ///
    /// # Errors
    ///
    /// What is wrong, for the host's diagnostics.
    pub fn check(&self) -> Result<(), &'static str> {
        if self.canvas_width == 0 || self.canvas_height == 0 {
            return Err("a bitmap cue has an empty canvas");
        }
        if self.end_us < self.start_us {
            return Err("a bitmap cue ends before it starts");
        }
        if self.bytes() > MAX_BITMAP_CUE_BYTES {
            return Err("a bitmap cue carries more pixels than the limit");
        }
        for rect in &self.rects {
            let inside = rect
                .x
                .checked_add(rect.width)
                .is_some_and(|right| right <= self.canvas_width)
                && rect
                    .y
                    .checked_add(rect.height)
                    .is_some_and(|bottom| bottom <= self.canvas_height);
            if !inside {
                return Err("a bitmap rectangle lies outside its canvas");
            }
            let expected = u64::from(rect.width) * u64::from(rect.height) * 4;
            if rect.bgra.len() as u64 != expected {
                return Err("a bitmap rectangle's pixels do not match its size");
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quarter_turns_swap_the_displayed_size_and_half_turns_do_not() {
        let turned = |quarter_turns, mirrored| Orientation {
            quarter_turns,
            mirrored,
        };
        assert_eq!(Orientation::UPRIGHT.display_size(1920, 1080), (1920, 1080));
        assert_eq!(turned(1, false).display_size(1920, 1080), (1080, 1920));
        assert_eq!(turned(2, true).display_size(1920, 1080), (1920, 1080));
        assert_eq!(turned(3, true).display_size(640, 360), (360, 640));
        assert!(!Orientation::default().transposes());
    }

    #[test]
    fn transfer_characteristics_name_the_dynamic_range() {
        let with = |transfer| ColourInfo {
            transfer,
            ..ColourInfo::SRGB
        };
        assert_eq!(with(TRANSFER_PQ).dynamic_range(), DynamicRange::Pq);
        assert_eq!(with(TRANSFER_HLG).dynamic_range(), DynamicRange::Hlg);
        assert_eq!(with(1).dynamic_range(), DynamicRange::Sdr);
        assert_eq!(ColourInfo::SRGB.dynamic_range(), DynamicRange::Sdr);
        assert_eq!(ColourTarget::default(), ColourTarget::Srgb(ToneMap::Bt2390));
    }

    fn cue(rects: Vec<BitmapRect>) -> BitmapCue {
        BitmapCue {
            generation: 1,
            start_us: 0,
            end_us: i64::MAX,
            canvas_width: 100,
            canvas_height: 50,
            rects,
        }
    }

    fn rect(x: u32, y: u32, width: u32, height: u32) -> BitmapRect {
        BitmapRect {
            x,
            y,
            width,
            height,
            bgra: vec![0; (width * height * 4) as usize],
        }
    }

    #[test]
    fn bitmap_cues_must_stay_on_their_canvas_with_exact_pixels() {
        assert_eq!(cue(vec![rect(90, 40, 10, 10)]).check(), Ok(()));
        assert_eq!(cue(Vec::new()).check(), Ok(()), "an empty cue clears");
        assert!(cue(vec![rect(91, 0, 10, 1)]).check().is_err());
        assert!(cue(vec![rect(0, 41, 1, 10)]).check().is_err());
        assert!(cue(vec![rect(u32::MAX, 0, 2, 1)]).check().is_err());
        let mut short = rect(0, 0, 4, 4);
        short.bgra.pop();
        assert!(cue(vec![short]).check().is_err());
        let mut empty = cue(Vec::new());
        empty.canvas_height = 0;
        assert!(empty.check().is_err());
        let mut backwards = cue(Vec::new());
        backwards.end_us = -1;
        assert!(backwards.check().is_err());
        let mut huge = cue(vec![rect(0, 0, 1, 1)]);
        huge.canvas_width = 4096;
        huge.canvas_height = 4096;
        huge.rects = vec![rect(0, 0, 1024, 1024)];
        assert_eq!(huge.bytes(), 4 << 20);
        assert!(huge.check().is_err());
    }
}
