//! Data types mirrored from `interface types` in `wit/lt-format@1/format.wit`.
//!
//! Field and case names are the WIT names in snake case; the drift test in
//! `tests/wit_mirror.rs` compares them structurally.

use serde::{Deserialize, Serialize};

/// What a provider presents once opened.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum MediaClass {
    /// A single raster image.
    Still,
    /// Frames advanced by the host clock.
    AnimatedRaster,
    /// A container of members.
    Archive,
    /// Paged content rendered to pixels.
    Document,
    /// Timed video.
    Video,
    /// Timed audio.
    Audio,
    /// A 3D scene.
    Model3d,
}

/// How the scheduler may reach members or pages after open.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum AccessClass {
    /// Any member at similar cost.
    Random,
    /// Members are cheapest in stored order.
    Forward,
    /// Members share a restart group.
    SolidGroup,
}

/// Probe verdict. A score of 0 means "not mine".
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ProbeResult {
    /// Confidence; higher wins during selection.
    pub score: u8,
    /// The media class the source would open as.
    pub media: MediaClass,
    /// Member or page access pattern after open.
    pub access: AccessClass,
}

impl ProbeResult {
    /// The verdict for bytes the provider does not recognise.
    pub const NOT_MINE: Self = Self {
        score: 0,
        media: MediaClass::Still,
        access: AccessClass::Random,
    };
}

/// Static identity reported by `provider.info`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderInfo {
    /// Reverse-DNS provider ID; the final selection tie-break.
    pub id: String,
    /// The provider's own version, independent of the API version.
    pub version: String,
    /// Media classes the provider can open.
    pub media: Vec<MediaClass>,
    /// Lower-case extensions without the dot; hints only.
    pub extensions: Vec<String>,
}

/// Pixel layout of a frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PixelFormat {
    /// 8-bit red, green, blue, alpha.
    Rgba8,
    /// 8-bit blue, green, red, alpha.
    Bgra8,
    /// 8-bit luminance.
    Gray8,
    /// 16-bit little-endian red, green, blue, alpha.
    Rgba16,
}

impl PixelFormat {
    /// Bytes per pixel.
    #[must_use]
    pub const fn bytes_per_pixel(self) -> u32 {
        match self {
            Self::Rgba8 | Self::Bgra8 => 4,
            Self::Gray8 => 1,
            Self::Rgba16 => 8,
        }
    }
}

/// Alpha interpretation of a frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum AlphaMode {
    /// Alpha is absent or always opaque.
    Opaque,
    /// Colour channels are not multiplied by alpha.
    Straight,
    /// Colour channels are multiplied by alpha.
    Premultiplied,
}

/// The output a provider declares before writing any pixel.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct FrameShape {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Pixel layout.
    pub format: PixelFormat,
    /// Alpha interpretation.
    pub alpha: AlphaMode,
}

impl FrameShape {
    /// Bytes in one tightly packed row, or `None` on overflow.
    #[must_use]
    pub fn row_bytes(&self) -> Option<u64> {
        u64::from(self.width).checked_mul(u64::from(self.format.bytes_per_pixel()))
    }

    /// Bytes in the whole tightly packed frame, or `None` on overflow.
    #[must_use]
    pub fn frame_bytes(&self) -> Option<u64> {
        self.row_bytes()?.checked_mul(u64::from(self.height))
    }
}

/// What happens to a frame's rectangle before the next frame draws.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Disposal {
    /// Leave the frame in place.
    None,
    /// Clear the rectangle to transparent black.
    Background,
    /// Restore the rectangle as it was before the frame drew.
    Previous,
}

/// How a frame's pixels combine with the canvas below them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Blend {
    /// Replace the canvas under the frame rectangle, alpha included.
    Source,
    /// Composite over the canvas with the frame's alpha.
    Over,
}

/// One animated-raster frame as the provider composited it.
///
/// `decode` returns the whole canvas after the frame drew, so disposal and
/// blend describe the source and the host never composites. The host clock
/// advances frames.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct FrameTiming {
    /// The delay the container declares, in milliseconds. The host applies
    /// the display norms of RFC 163.
    pub delay_ms: u32,
    /// What happens before the next frame.
    pub disposal: Disposal,
    /// How the frame combined with the canvas.
    pub blend: Blend,
}

/// How many times an animation plays before it rests on its last frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PlayCount {
    /// Repeats until the host stops it.
    Forever,
    /// Plays this many times in total, at least once. A GIF loop count of
    /// n plays n + 1 times; APNG `num_plays` and the WebP loop count are
    /// already totals.
    Times(u32),
}

impl PlayCount {
    /// One play, the value a still reports.
    pub const ONCE: Self = Self::Times(1);
}

/// Decode modes a session supports, mirroring the WIT `flags`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DecodeModes {
    /// Whole frame at native size.
    pub full: bool,
    /// Whole frame reduced so its longest edge fits a target.
    pub scaled: bool,
    /// A rectangle at native scale.
    pub region: bool,
}

impl DecodeModes {
    /// Whether the session accepts `target`.
    #[must_use]
    pub const fn supports(self, target: &DecodeTarget) -> bool {
        match target {
            DecodeTarget::Full => self.full,
            DecodeTarget::Scaled(_) => self.scaled,
            DecodeTarget::Region(_) => self.region,
        }
    }
}

/// What `session.describe` reports.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Description {
    /// Native width in pixels.
    pub width: u32,
    /// Native height in pixels.
    pub height: u32,
    /// The format `decode` writes.
    pub format: PixelFormat,
    /// Alpha interpretation of decoded frames.
    pub alpha: AlphaMode,
    /// Empty for a still; one entry per frame for animated raster.
    pub frames: Vec<FrameTiming>,
    /// [`PlayCount::ONCE`] for a still.
    pub plays: PlayCount,
    /// Zero unless the media class is `document`.
    pub page_count: u32,
    /// EXIF orientation 1..=8, or 0 when absent.
    pub orientation: u8,
    /// Embedded ICC profile bytes.
    pub icc_profile: Option<Vec<u8>>,
    /// Supported decode targets.
    pub modes: DecodeModes,
    /// Resolution-independent: a scaled target renders the whole image with
    /// its longest edge at exactly the requested edge, above the native size
    /// too. The native size is the intrinsic display size.
    pub vector: bool,
    /// Peak bytes the provider needs beyond its output.
    pub peak_working_set: u64,
}

/// The most frames an animated raster may describe.
pub const MAX_FRAMES: usize = 1 << 16;

impl Description {
    /// Checks what an untrusted executor reported.
    ///
    /// # Errors
    ///
    /// [`ProviderError::OutputRejected`] for an orientation outside 0..=8,
    /// more than [`MAX_FRAMES`] frames or a play count of zero.
    pub fn checked(self) -> Result<Self, ProviderError> {
        if self.orientation > 8 {
            return Err(ProviderError::OutputRejected(format!(
                "orientation {} outside 0..=8",
                self.orientation
            )));
        }
        if self.frames.len() > MAX_FRAMES {
            return Err(ProviderError::OutputRejected(format!(
                "{} frames exceed {MAX_FRAMES}",
                self.frames.len()
            )));
        }
        if self.plays == PlayCount::Times(0) {
            return Err(ProviderError::OutputRejected("a play count of zero".into()));
        }
        Ok(self)
    }

    /// Whether the host has more than one frame to advance through.
    #[must_use]
    pub fn is_animated(&self) -> bool {
        self.frames.len() > 1
    }
}

/// A rectangle in native pixel coordinates.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Region {
    /// Left edge.
    pub x: u32,
    /// Top edge.
    pub y: u32,
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
}

/// The output a decode request asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DecodeTarget {
    /// The whole frame at native size.
    Full,
    /// The whole frame with its longest edge at most this many pixels, or
    /// exactly this many for a [`Description::vector`] source.
    Scaled(u32),
    /// A rectangle at native scale.
    Region(Region),
}

/// One decode call's parameters.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DecodeRequest {
    /// Frame index for animated raster, page index for documents.
    pub index: u32,
    /// The requested output.
    pub target: DecodeTarget,
}

/// Kind of a listed member.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum EntryKind {
    /// A member with bytes.
    File,
    /// A directory member.
    Directory,
}

/// One listed member.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    /// Opaque member token, meaningful only to the listing session.
    pub token: u64,
    /// Raw name bytes as stored.
    pub raw_name: Vec<u8>,
    /// Encoding the provider believes the name uses.
    pub encoding_hint: Option<String>,
    /// File or directory.
    pub kind: EntryKind,
    /// Unpacked size when known.
    pub size: Option<u64>,
    /// Stored size when known.
    pub packed_size: Option<u64>,
    /// Access pattern for this member.
    pub access: AccessClass,
}

/// One page of a listing.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListPage {
    /// Members in stored order.
    pub entries: Vec<Entry>,
    /// Cursor for the next page, strictly greater than the cursor passed;
    /// absent at the end.
    pub next: Option<u64>,
}

impl ListPage {
    /// Checks a page an untrusted executor returned for `list(cursor, limit)`.
    ///
    /// # Errors
    ///
    /// [`ProviderError::LimitExceeded`] for more than `limit` entries and
    /// [`ProviderError::OutputRejected`] for a cursor that does not advance.
    pub fn checked(self, cursor: u64, limit: u32) -> Result<Self, ProviderError> {
        if self.entries.len() > limit as usize {
            return Err(ProviderError::LimitExceeded(Limit::Entries));
        }
        if self.next.is_some_and(|next| next <= cursor) {
            return Err(ProviderError::OutputRejected(format!(
                "listing cursor {cursor} did not advance"
            )));
        }
        Ok(self)
    }
}

/// Which budget a call exceeded.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Limit {
    /// The call outlived its deadline.
    Deadline,
    /// The provider exceeded its memory cap.
    Memory,
    /// Output exceeded the reserved budget.
    OutputBytes,
    /// Input reads exceeded the session budget.
    ReadBytes,
    /// A listing exceeded its entry budget.
    Entries,
}

/// Typed provider failures.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, thiserror::Error)]
pub enum ProviderError {
    /// Not this provider's format; selection tries the next candidate.
    #[error("unsupported")]
    Unsupported,
    /// The input ended early.
    #[error("truncated input")]
    Truncated,
    /// The input needs a password.
    #[error("password required")]
    PasswordRequired,
    /// The input is malformed.
    #[error("corrupt input: {0}")]
    Corrupt(String),
    /// A budget was exceeded.
    #[error("limit exceeded: {0:?}")]
    LimitExceeded(Limit),
    /// A required library or plugin is missing.
    #[error("dependency missing: {0}")]
    DependencyMissing(String),
    /// The session no longer exists.
    #[error("session expired")]
    SessionExpired,
    /// The host cancelled the call.
    #[error("cancelled")]
    Cancelled,
    /// The provider's process or instance is gone.
    #[error("worker gone")]
    WorkerGone,
    /// The host rejected output that broke the contract: frame-sink calls,
    /// listing pages or descriptions.
    #[error("output rejected: {0}")]
    OutputRejected(String),
}

/// Failures of `byte-source.read-at`.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, thiserror::Error)]
pub enum ReadError {
    /// The requested length exceeds the 1 MiB per-call bound.
    #[error("read exceeds the per-call bound")]
    TooLarge,
    /// The session's read budget is spent.
    #[error("read budget exhausted")]
    BudgetExhausted,
    /// The host's read failed.
    #[error("io: {0}")]
    Io(String),
    /// The host cancelled the read.
    #[error("cancelled")]
    Cancelled,
}

/// The host reports its own IO failure; to the provider an unreadable input
/// ends early.
impl From<ReadError> for ProviderError {
    fn from(error: ReadError) -> Self {
        match error {
            ReadError::TooLarge | ReadError::BudgetExhausted => {
                Self::LimitExceeded(Limit::ReadBytes)
            }
            ReadError::Io(_) => Self::Truncated,
            ReadError::Cancelled => Self::Cancelled,
        }
    }
}

/// Severity of a provider log line.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Level {
    /// A failure.
    Error,
    /// A recoverable problem.
    Warn,
    /// Progress.
    Info,
    /// Developer detail.
    Debug,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry() -> Entry {
        Entry {
            token: 0,
            raw_name: Vec::new(),
            encoding_hint: None,
            kind: EntryKind::File,
            size: None,
            packed_size: None,
            access: AccessClass::Random,
        }
    }

    #[test]
    fn pages_beyond_their_limit_or_with_a_stuck_cursor_are_refused() {
        let page = |entries, next| ListPage {
            entries: vec![entry(); entries],
            next,
        };
        assert!(page(2, Some(7)).checked(5, 2).is_ok());
        assert!(page(0, None).checked(5, 2).is_ok());
        assert_eq!(
            page(3, None).checked(0, 2),
            Err(ProviderError::LimitExceeded(Limit::Entries))
        );
        assert!(matches!(
            page(1, Some(5)).checked(5, 2),
            Err(ProviderError::OutputRejected(_))
        ));
    }

    #[test]
    fn orientations_outside_exif_are_refused() {
        let description = |orientation| Description {
            width: 1,
            height: 1,
            format: PixelFormat::Rgba8,
            alpha: AlphaMode::Opaque,
            frames: Vec::new(),
            plays: PlayCount::ONCE,
            page_count: 0,
            orientation,
            icc_profile: None,
            modes: DecodeModes::default(),
            vector: false,
            peak_working_set: 0,
        };
        assert!(description(8).checked().is_ok());
        assert!(matches!(
            description(9).checked(),
            Err(ProviderError::OutputRejected(_))
        ));
    }

    #[test]
    fn frame_lists_and_play_counts_outside_the_contract_are_refused() {
        let timing = FrameTiming {
            delay_ms: 40,
            disposal: Disposal::None,
            blend: Blend::Over,
        };
        let description = |frames, plays| Description {
            width: 1,
            height: 1,
            format: PixelFormat::Rgba8,
            alpha: AlphaMode::Straight,
            frames: vec![timing; frames],
            plays,
            page_count: 0,
            orientation: 0,
            icc_profile: None,
            modes: DecodeModes::default(),
            vector: false,
            peak_working_set: 0,
        };
        let animated = description(MAX_FRAMES, PlayCount::Forever).checked();
        assert!(animated.is_ok_and(|description| description.is_animated()));
        assert!(!description(1, PlayCount::ONCE).is_animated());
        assert!(description(2, PlayCount::Times(3)).checked().is_ok());
        for refused in [
            description(MAX_FRAMES + 1, PlayCount::Forever),
            description(2, PlayCount::Times(0)),
        ] {
            assert!(matches!(
                refused.checked(),
                Err(ProviderError::OutputRejected(_))
            ));
        }
    }
}
