//! A video as an `lt:format` page: probing, opening, describing and the
//! poster the page shows until playback starts.
//!
//! Nothing here starts a clock, a decoder thread or audio. Playback is a
//! separate `lt:stream@1` session the host starts when the reader asks for
//! it. The poster arrives upright, with square pixels and in sRGB, so the
//! description reports no orientation and the displayed size.

use std::sync::Arc;

use ffmpeg_next::frame;
use lt_format_api::stream::{MediaDetails, VideoDetails};
use lt_format_api::{
    AlphaMode, ByteSource, DecodeModes, DecodeRequest, DecodeTarget, Description, FormatProvider,
    FrameShape, FrameSink, MediaClass, PixelFormat, ProbeResult, ProviderError, ProviderInfo,
    Session,
};

use super::colour::ColourMap;
use super::convert::pixel_format;
use super::units::fit_box;
use super::{Opened, open_container, picture, poster};
use crate::source::FormatSource;

/// The provider's ID.
pub const PROVIDER_ID: &str = "org.leafturn.media.ffmpeg";

/// This backend's decoder revision. Kept thumbnails and cached decodes are
/// keyed by the version it reports, so bump the `+rN` in any change that can
/// alter the poster frames returned for the same video, including moving
/// the FFmpeg bindings' pin. The FFmpeg libraries name themselves in that
/// version, so a new FFmpeg (`packaging/ffmpeg` or the system's) needs no
/// bump.
pub const VERSION: &str = concat!(env!("CARGO_PKG_VERSION"), "+r1");

/// The version reported at hello: [`VERSION`] and the release of each FFmpeg
/// library that makes a poster, which is linked at run time.
fn version() -> String {
    let libraries = [
        ("libavformat", ffmpeg_next::format::version()),
        ("libavcodec", ffmpeg_next::codec::version()),
        ("libswscale", ffmpeg_next::software::scaling::version()),
        ("libavutil", ffmpeg_next::util::version()),
    ]
    .map(|(library, packed)| release(library, packed));
    format!("{VERSION} ({})", libraries.join(", "))
}

/// `library` at the release FFmpeg packs as `major << 16 | minor << 8 | micro`.
fn release(library: &str, packed: u32) -> String {
    format!(
        "{library} {}.{}.{}",
        packed >> 16,
        (packed >> 8) & 0xff,
        packed & 0xff
    )
}

/// The extensions of the containers the backend opens.
const EXTENSIONS: &[&str] = &[
    "mp4", "m4v", "mov", "mkv", "webm", "avi", "wmv", "asf", "flv", "ts", "m2ts", "mts", "mpg",
    "mpeg", "ogv", "3gp",
];

/// Decoded frames a poster decode holds at once: the picture, the decoder's
/// own working frame and the reference a keyframe may keep.
const DECODER_FRAMES: u64 = 3;

/// Demuxer, IO buffer and codec state besides frames.
const STATE_BYTES: u64 = 16 << 20;

/// Bytes a decoded picture of the track takes, from its pixel format.
fn frame_bytes(video: &VideoDetails, format: i32) -> u64 {
    let (width, height) = (video.coded_width, video.coded_height);
    let pixels = u64::from(width) * u64::from(height);
    let width = i32::try_from(width).unwrap_or(i32::MAX);
    let height = i32::try_from(height).unwrap_or(i32::MAX);
    let bytes = pixel_format(format).map_or(-1, |format| {
        // SAFETY: the function only computes; it returns a negative error
        // for a format or size it cannot hold.
        unsafe { ffmpeg_next::ffi::av_image_get_buffer_size(format, width, height, 1) }
    });
    // An unknown format counts as 10-bit 4:2:0, three bytes a pixel.
    u64::try_from(bytes).unwrap_or_else(|_| pixels.saturating_mul(3))
}

/// Peak bytes a poster decode needs besides its output: decoder frames at
/// the coded size, and at the displayed size the packed RGBA it hands
/// over, the 16-bit intermediate when the colour is mapped and the scratch
/// a turned picture is converted into before it turns. Saturates, so a
/// hostile size reads as too large rather than wrapping to a small one.
fn working_set(video: &VideoDetails, format: i32) -> u64 {
    let shown = u64::from(video.display_width) * u64::from(video.display_height);
    let mapped =
        ColourMap::for_srgb(video.colour, video.hdr.as_ref(), Default::default()).is_some();
    let turned = video.orientation.quarter_turns != 0 || video.orientation.mirrored;
    let per_pixel = 4 + if mapped { 6 } else { 0 } + if turned { 4 } else { 0 };
    frame_bytes(video, format)
        .saturating_mul(DECODER_FRAMES)
        .saturating_add(shown.saturating_mul(per_pixel))
        .saturating_add(STATE_BYTES)
}

/// The `lt:format` provider for video containers.
#[derive(Debug)]
pub struct VideoProvider {
    info: ProviderInfo,
}

impl Default for VideoProvider {
    fn default() -> Self {
        Self {
            info: ProviderInfo {
                id: PROVIDER_ID.into(),
                version: version(),
                media: vec![MediaClass::Video],
                extensions: EXTENSIONS.iter().map(|&ext| ext.into()).collect(),
            },
        }
    }
}

impl FormatProvider for VideoProvider {
    fn info(&self) -> &ProviderInfo {
        &self.info
    }

    fn probe(
        &mut self,
        head: &[u8],
        name_hint: Option<&str>,
    ) -> Result<ProbeResult, ProviderError> {
        Ok(crate::sniff::probe(head, name_hint))
    }

    /// Containers are read in place through positional reads; a video is
    /// never staged in memory.
    fn supports_large_source(&self, _head: &[u8]) -> bool {
        true
    }

    fn open(&mut self, source: Box<dyn ByteSource>) -> Result<Box<dyn Session>, ProviderError> {
        let source: Arc<dyn lt_source::ByteSource> = Arc::new(FormatSource::new(source));
        let container = open_container(Arc::clone(&source), None)?;
        let MediaDetails {
            video: Some(video), ..
        } = container.details
        else {
            // Audio alone is not a page.
            return Err(ProviderError::Unsupported);
        };
        if video.display_width == 0 || video.display_height == 0 {
            return Err(ProviderError::Corrupt(
                "the video has no picture size".into(),
            ));
        }
        let stream = container
            .opened
            .video
            .as_ref()
            .expect("video details come from the video stream");
        // SAFETY: the parameters belong to the opened container.
        let format = unsafe { (*stream.track.parameters.as_ptr()).format };
        Ok(Box::new(VideoPage {
            source,
            poster_us: poster::poster_time(container.info.duration_us),
            video,
            pictures: stream.pictures,
            format,
            opened: Some(container.opened),
            poster: None,
        }))
    }
}

/// An open video page.
struct VideoPage {
    source: Arc<dyn lt_source::ByteSource>,
    poster_us: i64,
    video: VideoDetails,
    /// Turn, square pixels and colour of the video's pictures.
    pictures: picture::Track,
    /// The decoder's pixel format, for the memory estimate.
    format: i32,
    /// The container as opened, until the first poster decode reads it.
    opened: Option<Opened>,
    /// The decoded poster, kept for the next size the host asks for.
    poster: Option<frame::Video>,
}

impl VideoPage {
    /// The decoded poster, decoding it on first use. A later decode after a
    /// failure opens the container again.
    fn poster(&mut self) -> Result<&frame::Video, ProviderError> {
        if self.poster.is_none() {
            let mut opened = match self.opened.take() {
                Some(opened) => opened,
                None => open_container(Arc::clone(&self.source), None)?.opened,
            };
            self.poster = Some(poster::decode(&mut opened, self.poster_us)?);
        }
        Ok(self.poster.as_ref().expect("the poster was just decoded"))
    }
}

impl Session for VideoPage {
    fn describe(&mut self) -> Result<Description, ProviderError> {
        Ok(Description {
            width: self.video.display_width,
            height: self.video.display_height,
            format: PixelFormat::Rgba8,
            alpha: AlphaMode::Opaque,
            frames: Vec::new(),
            plays: lt_format_api::PlayCount::ONCE,
            page_count: 0,
            orientation: 0,
            icc_profile: None,
            color: lt_format_api::ColorInfo::default(),
            modes: DecodeModes {
                full: true,
                scaled: true,
                region: false,
            },
            vector: false,
            peak_working_set: working_set(&self.video, self.format),
        })
    }

    fn decode(
        &mut self,
        request: &DecodeRequest,
        sink: &mut dyn FrameSink,
    ) -> Result<(), ProviderError> {
        if request.index != 0 {
            return Err(ProviderError::OutputRejected(format!(
                "index {} of a video page, which has one picture",
                request.index
            )));
        }
        let (shown_w, shown_h) = (self.video.display_width, self.video.display_height);
        let (width, height) = match request.target {
            DecodeTarget::Full => (shown_w, shown_h),
            DecodeTarget::Scaled(edge) => fit_box(shown_w, shown_h, edge, edge),
            DecodeTarget::Region(_) => return Err(ProviderError::Unsupported),
        };
        let pictures = self.pictures;
        let pixels = poster::rgba(pictures, self.poster()?, width, height)?;
        sink.reserve(FrameShape {
            width,
            height,
            format: PixelFormat::Rgba8,
            alpha: AlphaMode::Opaque,
        })?;
        sink.write_rows(0, &pixels)?;
        sink.commit()
    }
}

#[cfg(test)]
mod tests {
    use lt_format_api::stream::{
        ColourInfo, HdrMetadata, Orientation, PRIMARIES_BT2020, TRANSFER_PQ,
    };

    use super::*;

    fn details(colour: ColourInfo, orientation: Orientation) -> VideoDetails {
        VideoDetails {
            track: 0,
            coded_width: 1920,
            coded_height: 1080,
            sample_aspect: (1, 1),
            orientation,
            display_width: 1920,
            display_height: 1080,
            colour,
            hdr: None::<HdrMetadata>,
        }
    }

    #[test]
    fn the_working_set_counts_decoder_frames_and_only_the_scratch_needed() {
        let yuv420p = ffmpeg_next::ffi::AVPixelFormat::AV_PIX_FMT_YUV420P as i32;
        let plain = working_set(&details(ColourInfo::SRGB, Orientation::UPRIGHT), yuv420p);
        let pixels = 1920 * 1080;
        assert_eq!(
            plain,
            pixels * 3 / 2 * DECODER_FRAMES + pixels * 4 + STATE_BYTES
        );
        let turned = Orientation {
            quarter_turns: 1,
            mirrored: false,
        };
        let turned_set = working_set(&details(ColourInfo::SRGB, turned), yuv420p);
        assert_eq!(turned_set - plain, pixels * 4);
        let hdr = ColourInfo {
            primaries: PRIMARIES_BT2020,
            transfer: TRANSFER_PQ,
            matrix: 9,
            full_range: false,
        };
        let mapped = working_set(&details(hdr, Orientation::UPRIGHT), yuv420p);
        assert_eq!(mapped - plain, pixels * 6);
        // An unknown format counts three bytes a pixel.
        let unknown = working_set(&details(ColourInfo::SRGB, Orientation::UPRIGHT), -1);
        assert_eq!(unknown - plain, pixels * 3 / 2 * DECODER_FRAMES);
        for raw in [
            -2,
            i32::MAX,
            ffmpeg_next::ffi::AVPixelFormat::AV_PIX_FMT_NB as i32,
        ] {
            let outside = working_set(&details(ColourInfo::SRGB, Orientation::UPRIGHT), raw);
            assert_eq!(outside, unknown, "{raw}");
        }
    }

    #[test]
    fn a_hostile_size_saturates_instead_of_wrapping() {
        let mut huge = details(ColourInfo::SRGB, Orientation::UPRIGHT);
        huge.coded_width = u32::MAX;
        huge.coded_height = u32::MAX;
        huge.display_width = u32::MAX;
        huge.display_height = u32::MAX;
        let yuv420p = ffmpeg_next::ffi::AVPixelFormat::AV_PIX_FMT_YUV420P as i32;
        assert_eq!(working_set(&huge, yuv420p), u64::MAX);
        assert_eq!(working_set(&huge, -1), u64::MAX);
        huge.coded_width = 2_000_000_000;
        huge.coded_height = 2_000_000_000;
        assert_eq!(working_set(&huge, yuv420p), u64::MAX);
    }

    #[test]
    fn the_provider_names_itself_and_probes_without_io() {
        let mut provider = VideoProvider::default();
        assert_eq!(provider.info().id, PROVIDER_ID);
        // Another FFmpeg makes other posters, so it is another version.
        let version = &provider.info().version;
        assert!(version.starts_with(VERSION), "{version}");
        for library in ["libavformat ", "libavcodec ", "libswscale ", "libavutil "] {
            assert!(
                version.contains(library),
                "{library}is missing from {version}"
            );
        }
        assert_eq!(
            release("libavcodec", (61 << 16) | (13 << 8) | 100),
            "libavcodec 61.13.100"
        );
        assert!(
            version.contains(&release("libavcodec", ffmpeg_next::codec::version())),
            "{version}"
        );
        assert_eq!(provider.info().media, [MediaClass::Video]);
        assert!(provider.info().extensions.iter().any(|ext| ext == "webm"));
        assert!(provider.supports_large_source(&[]));
        let mut head = b"\0\0\0\x18ftypisom".to_vec();
        head.resize(32, 0);
        assert_eq!(
            provider.probe(&head, None).unwrap().media,
            MediaClass::Video
        );
        assert_eq!(provider.probe(b"GIF89a", None).unwrap().score, 0);
    }
}
