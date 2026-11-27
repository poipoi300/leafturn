//! What a track says about itself beyond its codec: the display matrix, the
//! sample aspect ratio, the colour description and static HDR metadata of a
//! video track, and whether a subtitle track carries text or pictures.

use ffmpeg_next::codec;
use ffmpeg_next::ffi::{
    AV_CODEC_PROP_BITMAP_SUB, AVCodecParameters, AVColorRange, AVPacketSideDataType, AVRational,
    av_packet_side_data_get, avcodec_descriptor_get,
};
use lt_format_api::stream::{
    ColourInfo, HdrMetadata, Orientation, SubtitleForm, UNSPECIFIED, VideoDetails,
};

use super::convert::{is_rgb, raw_code};
use super::orient::{from_display_matrix, reduced_aspect, square_size};

/// `AVMasteringDisplayMetadata` from `libavutil/mastering_display_metadata.h`,
/// which the bindings leave out.
#[repr(C)]
#[derive(Clone, Copy)]
struct MasteringDisplay {
    display_primaries: [[AVRational; 2]; 3],
    white_point: [AVRational; 2],
    min_luminance: AVRational,
    max_luminance: AVRational,
    has_primaries: i32,
    has_luminance: i32,
}

/// `AVContentLightMetadata` from the same header.
#[repr(C)]
#[derive(Clone, Copy)]
struct ContentLight {
    max_cll: u32,
    max_fall: u32,
}

/// A code point as H.273 numbers it; values past the table are unknown.
fn code_point(value: i32) -> u8 {
    u8::try_from(value).unwrap_or(UNSPECIFIED)
}

/// `value` in `scale` units, rounded, when it is a usable ratio.
fn rational_in(value: AVRational, scale: i64) -> Option<u32> {
    if value.den <= 0 || value.num < 0 {
        return None;
    }
    let scaled = (i64::from(value.num) * scale + i64::from(value.den) / 2) / i64::from(value.den);
    u32::try_from(scaled).ok()
}

/// The side data of `kind` on `parameters`, read as a `T` when it is large
/// enough.
///
/// # Safety
///
/// `parameters` must be valid, and side data of `kind` must hold a `T`.
unsafe fn side_data<T: Copy>(
    parameters: *const AVCodecParameters,
    kind: AVPacketSideDataType,
) -> Option<T> {
    // SAFETY: the caller guarantees the parameters; FFmpeg returns null or
    // an entry of their array, whose `size` bytes at `data` are readable.
    unsafe {
        let entry = av_packet_side_data_get(
            (*parameters).coded_side_data,
            (*parameters).nb_coded_side_data,
            kind,
        );
        if entry.is_null() || (*entry).data.is_null() || (*entry).size < size_of::<T>() {
            return None;
        }
        Some(std::ptr::read_unaligned((*entry).data.cast::<T>()))
    }
}

/// The orientation the display matrix of `parameters` asks for.
///
/// # Safety
///
/// `parameters` must be valid.
#[must_use]
pub unsafe fn orientation(parameters: *const AVCodecParameters) -> Orientation {
    // SAFETY: a display matrix side data entry is nine 32-bit integers.
    unsafe { side_data::<[i32; 9]>(parameters, AVPacketSideDataType::AV_PKT_DATA_DISPLAYMATRIX) }
        .map_or(Orientation::UPRIGHT, |matrix| from_display_matrix(&matrix))
}

/// Static HDR metadata on `parameters`, if any.
///
/// # Safety
///
/// `parameters` must be valid.
#[must_use]
pub unsafe fn hdr(parameters: *const AVCodecParameters) -> Option<HdrMetadata> {
    // SAFETY: these side data types hold the structs mirrored above.
    let (mastering, light) = unsafe {
        (
            side_data::<MasteringDisplay>(
                parameters,
                AVPacketSideDataType::AV_PKT_DATA_MASTERING_DISPLAY_METADATA,
            ),
            side_data::<ContentLight>(
                parameters,
                AVPacketSideDataType::AV_PKT_DATA_CONTENT_LIGHT_LEVEL,
            ),
        )
    };
    let luminance = mastering.filter(|display| display.has_luminance != 0);
    let metadata = HdrMetadata {
        mastering_max_nits: luminance.and_then(|display| rational_in(display.max_luminance, 1)),
        mastering_min: luminance.and_then(|display| rational_in(display.min_luminance, 10_000)),
        max_cll: light.map(|light| light.max_cll).filter(|nits| *nits > 0),
        max_fall: light.map(|light| light.max_fall).filter(|nits| *nits > 0),
    };
    (metadata != HdrMetadata::default()).then_some(metadata)
}

/// The colour description of `parameters`.
///
/// # Safety
///
/// `parameters` must be valid.
#[must_use]
pub unsafe fn colour(parameters: *const AVCodecParameters) -> ColourInfo {
    // SAFETY: the caller guarantees the parameters.
    unsafe {
        let range = raw_code(&raw const (*parameters).color_range);
        let full_range = if range == AVColorRange::AVCOL_RANGE_JPEG as i32 {
            true
        } else if range == AVColorRange::AVCOL_RANGE_MPEG as i32 {
            false
        } else {
            is_rgb((*parameters).format)
        };
        ColourInfo {
            primaries: code_point(raw_code(&raw const (*parameters).color_primaries)),
            transfer: code_point(raw_code(&raw const (*parameters).color_trc)),
            matrix: code_point(raw_code(&raw const (*parameters).color_space)),
            full_range,
        }
    }
}

/// Everything [`VideoDetails`] holds about the video track `track`.
///
/// # Safety
///
/// `parameters` must be valid video codec parameters.
#[must_use]
pub unsafe fn video_details(parameters: *const AVCodecParameters, track: u32) -> VideoDetails {
    // SAFETY: the caller guarantees the parameters.
    unsafe {
        let coded = (
            u32::try_from((*parameters).width).unwrap_or(0),
            u32::try_from((*parameters).height).unwrap_or(0),
        );
        let aspect = (
            (*parameters).sample_aspect_ratio.num,
            (*parameters).sample_aspect_ratio.den,
        );
        let orientation = orientation(parameters);
        let (square_w, square_h) = square_size(coded.0, coded.1, aspect);
        let (display_width, display_height) = orientation.display_size(square_w, square_h);
        VideoDetails {
            track,
            coded_width: coded.0,
            coded_height: coded.1,
            sample_aspect: reduced_aspect(aspect),
            orientation,
            display_width,
            display_height,
            colour: colour(parameters),
            hdr: hdr(parameters),
        }
    }
}

/// Whether a subtitle codec decodes to pictures or to text.
#[must_use]
pub fn subtitle_form(id: codec::Id) -> SubtitleForm {
    // SAFETY: the descriptor table is static; null means an unknown codec.
    let bitmap = unsafe {
        let descriptor = avcodec_descriptor_get(id.into());
        !descriptor.is_null() && (*descriptor).props & AV_CODEC_PROP_BITMAP_SUB != 0
    };
    if bitmap {
        SubtitleForm::Bitmap
    } else {
        SubtitleForm::Text
    }
}

#[cfg(test)]
mod tests {
    use ffmpeg_next::ffi::{
        AVColorPrimaries, AVColorSpace, AVColorTransferCharacteristic, AVPixelFormat,
        av_packet_side_data_new, avcodec_parameters_alloc, avcodec_parameters_free,
    };

    use super::*;

    #[test]
    fn a_pixel_format_outside_the_enum_is_read_as_unknown() {
        let parameters = Parameters::new(64, 32);
        for raw in [-2, i32::MIN, i32::MAX, AVPixelFormat::AV_PIX_FMT_NB as i32] {
            // SAFETY: the parameters are this test's own.
            let colour = unsafe {
                (*parameters.0).format = raw;
                colour(parameters.0)
            };
            assert!(!colour.full_range, "{raw}");
        }
        // SAFETY: as above.
        let rgb = unsafe {
            (*parameters.0).format = AVPixelFormat::AV_PIX_FMT_RGB24 as i32;
            colour(parameters.0)
        };
        assert!(rgb.full_range);
    }

    /// Codec parameters this test owns, freed on drop.
    struct Parameters(*mut AVCodecParameters);

    impl Drop for Parameters {
        fn drop(&mut self) {
            // SAFETY: allocated by `avcodec_parameters_alloc`, freed once.
            unsafe { avcodec_parameters_free(&raw mut self.0) };
        }
    }

    impl Parameters {
        fn new(width: i32, height: i32) -> Self {
            // SAFETY: a fresh allocation, filled before use.
            unsafe {
                let parameters = avcodec_parameters_alloc();
                (*parameters).width = width;
                (*parameters).height = height;
                (*parameters).format = AVPixelFormat::AV_PIX_FMT_YUV420P10LE as i32;
                Self(parameters)
            }
        }

        fn attach<T: Copy>(&mut self, kind: AVPacketSideDataType, value: T) {
            // SAFETY: the new entry owns `size_of::<T>()` writable bytes.
            unsafe {
                let entry = av_packet_side_data_new(
                    &raw mut (*self.0).coded_side_data,
                    &raw mut (*self.0).nb_coded_side_data,
                    kind,
                    size_of::<T>(),
                    0,
                );
                assert!(!entry.is_null());
                std::ptr::write_unaligned((*entry).data.cast::<T>(), value);
            }
        }
    }

    const ONE: i32 = 1 << 16;

    #[test]
    fn a_turned_anamorphic_hdr_track_reports_its_display_size_and_light() {
        let mut parameters = Parameters::new(720, 480);
        // SAFETY: fields of parameters this test owns.
        unsafe {
            (*parameters.0).sample_aspect_ratio = AVRational { num: 64, den: 54 };
            (*parameters.0).color_primaries = AVColorPrimaries::AVCOL_PRI_BT2020;
            (*parameters.0).color_trc = AVColorTransferCharacteristic::AVCOL_TRC_SMPTE2084;
            (*parameters.0).color_space = AVColorSpace::AVCOL_SPC_BT2020_NCL;
            (*parameters.0).color_range = AVColorRange::AVCOL_RANGE_MPEG;
        }
        parameters.attach(
            AVPacketSideDataType::AV_PKT_DATA_DISPLAYMATRIX,
            [0, ONE, 0, -ONE, 0, 0, 0, 0, 1 << 30],
        );
        let half = AVRational { num: 1, den: 2 };
        parameters.attach(
            AVPacketSideDataType::AV_PKT_DATA_MASTERING_DISPLAY_METADATA,
            MasteringDisplay {
                display_primaries: [[half; 2]; 3],
                white_point: [half; 2],
                min_luminance: AVRational { num: 1, den: 200 },
                max_luminance: AVRational { num: 4000, den: 1 },
                has_primaries: 1,
                has_luminance: 1,
            },
        );
        parameters.attach(
            AVPacketSideDataType::AV_PKT_DATA_CONTENT_LIGHT_LEVEL,
            ContentLight {
                max_cll: 1000,
                max_fall: 400,
            },
        );
        // SAFETY: valid parameters.
        let details = unsafe { video_details(parameters.0, 4) };
        assert_eq!(details.track, 4);
        assert_eq!((details.coded_width, details.coded_height), (720, 480));
        assert_eq!(details.sample_aspect, (32, 27));
        assert_eq!(details.orientation.quarter_turns, 1);
        assert_eq!((details.display_width, details.display_height), (480, 853));
        assert_eq!(
            details.colour,
            ColourInfo {
                primaries: 9,
                transfer: 16,
                matrix: 9,
                full_range: false,
            }
        );
        assert_eq!(
            details.hdr,
            Some(HdrMetadata {
                mastering_max_nits: Some(4000),
                mastering_min: Some(50),
                max_cll: Some(1000),
                max_fall: Some(400),
            })
        );
    }

    #[test]
    fn a_plain_track_is_upright_sdr_with_no_metadata() {
        let parameters = Parameters::new(640, 360);
        // SAFETY: valid parameters.
        let details = unsafe { video_details(parameters.0, 0) };
        assert_eq!(details.orientation, Orientation::UPRIGHT);
        assert_eq!(details.sample_aspect, (1, 1));
        assert_eq!((details.display_width, details.display_height), (640, 360));
        assert_eq!(details.hdr, None);
        assert!(
            !details.colour.full_range,
            "unspecified YUV is narrow range"
        );
        assert_eq!(details.colour.transfer, UNSPECIFIED);
        let mut rgb = Parameters::new(16, 16);
        // SAFETY: fields of parameters this test owns.
        unsafe { (*rgb.0).format = AVPixelFormat::AV_PIX_FMT_RGB24 as i32 };
        // SAFETY: valid parameters.
        assert!(unsafe { colour(rgb.0) }.full_range);
        // SAFETY: as above.
        unsafe { (*rgb.0).color_range = AVColorRange::AVCOL_RANGE_JPEG };
        // SAFETY: valid parameters.
        assert!(unsafe { colour(rgb.0) }.full_range);
        // A truncated entry is ignored rather than over-read.
        rgb.attach(AVPacketSideDataType::AV_PKT_DATA_DISPLAYMATRIX, [ONE; 2]);
        // SAFETY: valid parameters.
        assert_eq!(unsafe { orientation(rgb.0) }, Orientation::UPRIGHT);
        // Content light without numbers is no metadata at all.
        rgb.attach(
            AVPacketSideDataType::AV_PKT_DATA_CONTENT_LIGHT_LEVEL,
            ContentLight {
                max_cll: 0,
                max_fall: 0,
            },
        );
        // SAFETY: valid parameters.
        assert_eq!(unsafe { hdr(rgb.0) }, None);
    }

    #[test]
    fn reserved_and_out_of_range_colour_codes_are_read_without_the_enums() {
        let parameters = Parameters::new(64, 32);
        // SAFETY: the parameters are this test's own; each field is a
        // 32-bit C enum, written as the integer a hostile stream could set.
        let read = |primaries: i32, transfer: i32, matrix: i32, range: i32| unsafe {
            (&raw mut (*parameters.0).color_primaries)
                .cast::<i32>()
                .write(primaries);
            (&raw mut (*parameters.0).color_trc)
                .cast::<i32>()
                .write(transfer);
            (&raw mut (*parameters.0).color_space)
                .cast::<i32>()
                .write(matrix);
            (&raw mut (*parameters.0).color_range)
                .cast::<i32>()
                .write(range);
            colour(parameters.0)
        };
        // Reserved code points inside the table's range pass through as
        // code points; ones past it are unspecified, and an unknown range
        // falls back to what the pixel format implies.
        let reserved = read(15, 21, 15, 3);
        assert_eq!(
            (reserved.primaries, reserved.transfer, reserved.matrix),
            (15, 21, 15)
        );
        assert!(!reserved.full_range);
        let outside = read(999, 999, -7, 999);
        assert_eq!(
            (outside.primaries, outside.transfer, outside.matrix),
            (UNSPECIFIED, UNSPECIFIED, UNSPECIFIED)
        );
        assert!(!outside.full_range);
        assert!(read(1, 1, 1, AVColorRange::AVCOL_RANGE_JPEG as i32).full_range);
    }

    #[test]
    fn code_points_and_ratios_outside_their_tables_are_unknown() {
        assert_eq!(code_point(256), UNSPECIFIED);
        assert_eq!(code_point(-1), UNSPECIFIED);
        assert_eq!(code_point(16), 16);
        assert_eq!(rational_in(AVRational { num: 1, den: 0 }, 1), None);
        assert_eq!(rational_in(AVRational { num: -1, den: 1 }, 1), None);
        assert_eq!(rational_in(AVRational { num: 3, den: 2 }, 1), Some(2));
    }

    #[test]
    fn subtitle_codecs_are_text_or_pictures() {
        assert_eq!(
            subtitle_form(codec::Id::HDMV_PGS_SUBTITLE),
            SubtitleForm::Bitmap
        );
        assert_eq!(subtitle_form(codec::Id::DVD_SUBTITLE), SubtitleForm::Bitmap);
        assert_eq!(subtitle_form(codec::Id::DVB_SUBTITLE), SubtitleForm::Bitmap);
        assert_eq!(subtitle_form(codec::Id::SUBRIP), SubtitleForm::Text);
        assert_eq!(subtitle_form(codec::Id::ASS), SubtitleForm::Text);
        assert_eq!(subtitle_form(codec::Id::WEBVTT), SubtitleForm::Text);
        assert_eq!(subtitle_form(codec::Id::MOV_TEXT), SubtitleForm::Text);
    }
}
