//! The two conversions between a decoder's frames and the host's memory:
//! pictures to BGRA with libswscale, audio to interleaved `s16` with
//! libswresample. Both write straight into caller buffers, so a decoded
//! picture is converted into its shared-memory slot with no further copy.

use std::ptr;

use ffmpeg_next::ffi::{
    AV_PIX_FMT_FLAG_ALPHA, AV_PIX_FMT_FLAG_BAYER, AV_PIX_FMT_FLAG_PAL, AV_PIX_FMT_FLAG_RGB,
    AVChannelLayout, AVFrame, AVPixelFormat, AVSampleFormat, SWS_CS_BT2020, SWS_CS_ITU601,
    SWS_CS_ITU709, SwrContext, SwsContext, av_channel_layout_copy, av_channel_layout_default,
    av_channel_layout_uninit, av_pix_fmt_desc_get, swr_alloc_set_opts2, swr_convert, swr_free,
    swr_get_out_samples, swr_init, sws_alloc_context, sws_free_context, sws_getCoefficients,
    sws_init_context, sws_scale, sws_setColorspaceDetails, sws_test_format,
};
use lt_format_api::ProviderError;
use lt_format_api::stream::ColourInfo;

/// `AVCOL_SPC_*` values that pick a coefficient set.
const SPC_BT709: i32 = 1;
const SPC_BT470BG: i32 = 5;
const SPC_SMPTE170M: i32 = 6;
const SPC_BT2020_NCL: i32 = 9;

/// The `SWS_CS_*` table for a picture's colour space. An unspecified space
/// follows the convention players use: HD pictures are BT.709, SD BT.601.
#[must_use]
pub fn coefficient_set(colour_space: i32, height: u32) -> i32 {
    match colour_space {
        SPC_BT709 => SWS_CS_ITU709,
        SPC_BT470BG | SPC_SMPTE170M => SWS_CS_ITU601,
        SPC_BT2020_NCL => SWS_CS_BT2020,
        _ if height >= 720 => SWS_CS_ITU709,
        _ => SWS_CS_ITU601,
    }
}

/// What the converter needs to know about the pictures it is given.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Source {
    /// `AVPixelFormat` as the decoder reports it.
    pub format: i32,
    /// Picture width in pixels.
    pub width: u32,
    /// Picture height in pixels.
    pub height: u32,
    /// `AVColorSpace`.
    pub colour_space: i32,
    /// Whether the source uses the full 0..=255 range.
    pub full_range: bool,
}

impl Source {
    /// Reads the size and format off a decoded frame, with the matrix and
    /// range of `colour`, the frame's colour as the picture converter
    /// resolved it, so libswscale and the colour map read the same picture.
    ///
    /// # Safety
    ///
    /// `frame` must point to a valid decoded video `AVFrame`.
    #[must_use]
    pub unsafe fn of(frame: *const AVFrame, colour: ColourInfo) -> Self {
        // SAFETY: the caller guarantees the frame is valid.
        unsafe {
            Self {
                format: (*frame).format,
                width: u32::try_from((*frame).width).unwrap_or(0),
                height: u32::try_from((*frame).height).unwrap_or(0),
                colour_space: i32::from(colour.matrix),
                full_range: colour.full_range,
            }
        }
    }
}

/// A C enum field as the 32-bit integer FFmpeg stored, read without ever
/// loading it as the Rust enum. The bindings' colour enums have gaps
/// (reserved H.273 code points), and a hostile stream can put any value in
/// those fields; loading one the enum lacks is undefined behaviour.
///
/// # Safety
///
/// `field` must point to a readable, initialised C enum field.
#[must_use]
pub unsafe fn raw_code<T>(field: *const T) -> i32 {
    const { assert!(size_of::<T>() == size_of::<i32>()) };
    // SAFETY: the caller guarantees the field; a C enum is stored as a
    // 32-bit integer, which the assertion above checks.
    unsafe { field.cast::<i32>().read() }
}

/// `raw` as an `AVPixelFormat`, or `None` for a value the enum does not
/// hold. A decoder or container reports formats as plain integers, and a
/// Rust enum may only ever hold one of its own values.
#[must_use]
pub fn pixel_format(raw: i32) -> Option<AVPixelFormat> {
    (-1..AVPixelFormat::AV_PIX_FMT_NB as i32)
        .contains(&raw)
        // SAFETY: the enum's values run without gaps from NONE (-1) up to
        // NB, so a value in that range is one of them.
        .then(|| unsafe { std::mem::transmute::<i32, AVPixelFormat>(raw) })
}

/// `raw` as an `AVSampleFormat`, or `None` for a value the enum does not
/// hold.
#[must_use]
pub fn sample_format(raw: i32) -> Option<AVSampleFormat> {
    (-1..AVSampleFormat::AV_SAMPLE_FMT_NB as i32)
        .contains(&raw)
        // SAFETY: the enum's values run without gaps from NONE (-1) up to
        // NB, so a value in that range is one of them.
        .then(|| unsafe { std::mem::transmute::<i32, AVSampleFormat>(raw) })
}

/// The `AV_PIX_FMT_FLAG_*` bits of the pixel format `raw`, 0 for an
/// unknown one.
#[must_use]
pub fn pixel_flags(raw: i32) -> i32 {
    let Some(format) = pixel_format(raw) else {
        return 0;
    };
    // SAFETY: the descriptor table is static; null means an unknown format.
    unsafe {
        let descriptor = av_pix_fmt_desc_get(format);
        if descriptor.is_null() {
            0
        } else {
            i32::try_from((*descriptor).flags).unwrap_or(0)
        }
    }
}

/// Whether the pixel format `raw` is an RGB layout, which is always full
/// range.
#[must_use]
pub fn is_rgb(raw: i32) -> bool {
    pixel_flags(raw) & AV_PIX_FMT_FLAG_RGB != 0
}

/// What a converter writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Layout {
    /// 8-bit BGRA with opaque alpha, the host's format.
    Bgra,
    /// 16-bit little-endian non-linear RGB, for colour the worker maps
    /// itself (see `colour.rs`).
    Rgb48,
}

impl Layout {
    /// Bytes per pixel.
    #[must_use]
    pub const fn bytes(self) -> usize {
        match self {
            Self::Bgra => 4,
            Self::Rgb48 => 6,
        }
    }

    const fn format(self) -> AVPixelFormat {
        match self {
            Self::Bgra => AVPixelFormat::AV_PIX_FMT_BGRA,
            Self::Rgb48 => AVPixelFormat::AV_PIX_FMT_RGB48LE,
        }
    }
}

/// How many threads libswscale spreads one picture over.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Threads {
    /// A pool as large as the CPUs the process may run on, kept as long as
    /// the converter: for a stream's pictures.
    Cpus,
    /// The calling thread only: for a single picture, where starting a pool
    /// costs more than it saves.
    One,
}

/// libswscale from a decoded picture to BGRA or RGB48 at a fixed output size.
pub struct Converter {
    context: *mut SwsContext,
    source: Source,
    out_width: u32,
    out_height: u32,
    layout: Layout,
    /// The source has an alpha channel, which the host does not want.
    opaque_pass: bool,
}

// SAFETY: the context is owned by this struct and used by one thread at a
// time (the video thread that made it).
unsafe impl Send for Converter {}

impl Drop for Converter {
    fn drop(&mut self) {
        // SAFETY: the context was allocated by `sws_alloc_context` and is
        // freed exactly once, here.
        unsafe { sws_free_context(&raw mut self.context) };
    }
}

impl Converter {
    /// A converter from `source` pictures to `out_width` by `out_height`
    /// pixels of `layout`, on `threads`.
    ///
    /// # Errors
    ///
    /// [`ProviderError::Unsupported`] for a pixel format libswscale cannot
    /// read.
    pub fn new(
        source: Source,
        out_width: u32,
        out_height: u32,
        layout: Layout,
        threads: Threads,
    ) -> Result<Self, ProviderError> {
        let unsupported = || ProviderError::Unsupported;
        let to_int = |value: u32| i32::try_from(value).map_err(|_| unsupported());
        let format = pixel_format(source.format).ok_or_else(unsupported)?;
        // libswscale asserts on a format it has no descriptor for, which a
        // decoder reports for hardware surfaces; refuse before it can.
        // SAFETY: `sws_test_format` only looks the format up.
        if unsafe { sws_test_format(format, 0) } <= 0 {
            return Err(unsupported());
        }
        // SAFETY: `sws_alloc_context` returns an uninitialised context whose
        // public fields are set before `sws_init_context`, which is the
        // documented way to configure it; every failure frees it.
        unsafe {
            let context = sws_alloc_context();
            if context.is_null() {
                return Err(ProviderError::LimitExceeded(lt_format_api::Limit::Memory));
            }
            (*context).flags = ffmpeg_next::ffi::SwsFlags::SWS_BILINEAR as u32;
            // Zero asks libswscale to pick the thread count from the CPUs
            // the process may run on.
            (*context).threads = match threads {
                Threads::Cpus => 0,
                Threads::One => 1,
            };
            (*context).src_w = to_int(source.width)?;
            (*context).src_h = to_int(source.height)?;
            (*context).dst_w = to_int(out_width)?;
            (*context).dst_h = to_int(out_height)?;
            (*context).src_format = source.format;
            (*context).dst_format = layout.format() as i32;
            (*context).src_range = i32::from(source.full_range);
            (*context).dst_range = 1;
            let mut context = context;
            if sws_init_context(context, ptr::null_mut(), ptr::null_mut()) < 0 {
                sws_free_context(&raw mut context);
                return Err(unsupported());
            }
            let flags = pixel_flags(source.format);
            let is_yuv =
                flags & (AV_PIX_FMT_FLAG_RGB | AV_PIX_FMT_FLAG_PAL | AV_PIX_FMT_FLAG_BAYER) == 0;
            if is_yuv {
                let table =
                    sws_getCoefficients(coefficient_set(source.colour_space, source.height));
                let applied = sws_setColorspaceDetails(
                    context,
                    table,
                    i32::from(source.full_range),
                    sws_getCoefficients(SWS_CS_ITU601),
                    1,
                    0,
                    1 << 16,
                    1 << 16,
                );
                if applied < 0 {
                    sws_free_context(&raw mut context);
                    return Err(unsupported());
                }
            }
            Ok(Self {
                context,
                source,
                out_width,
                out_height,
                layout,
                opaque_pass: layout == Layout::Bgra && flags & AV_PIX_FMT_FLAG_ALPHA != 0,
            })
        }
    }

    /// Whether this converter fits `source`, the output size and layout.
    #[must_use]
    pub fn fits(&self, source: &Source, out_width: u32, out_height: u32, layout: Layout) -> bool {
        self.source == *source
            && self.out_width == out_width
            && self.out_height == out_height
            && self.layout == layout
    }

    /// The threads libswscale converts on, as it reports them once set up.
    #[cfg(test)]
    pub(super) fn threads(&self) -> i32 {
        // SAFETY: the context is initialised and owned by this converter.
        unsafe { (*self.context).threads }
    }

    /// Converts `frame` into `dst` at `stride` bytes per row.
    ///
    /// # Errors
    ///
    /// [`ProviderError::OutputRejected`] when `dst` is too small for the
    /// output size, and [`ProviderError::Corrupt`] when libswscale fails.
    ///
    /// # Safety
    ///
    /// `frame` must be a valid decoded `AVFrame` of the [`Source`] this
    /// converter was made for.
    pub unsafe fn convert(
        &mut self,
        frame: *const AVFrame,
        dst: &mut [u8],
        stride: usize,
    ) -> Result<(), ProviderError> {
        let rows = self.out_height as usize;
        let sizes = (self.out_width as usize)
            .checked_mul(self.layout.bytes())
            .zip(stride.checked_mul(rows));
        let Some((row_bytes, _)) =
            sizes.filter(|&(row_bytes, needed)| stride >= row_bytes && dst.len() >= needed)
        else {
            return Err(ProviderError::OutputRejected(
                "the slot is smaller than the converted picture".into(),
            ));
        };
        let dst_data = [
            dst.as_mut_ptr(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
        ];
        let dst_stride = [
            i32::try_from(stride).map_err(|_| ProviderError::OutputRejected("stride".into()))?,
            0,
            0,
            0,
        ];
        // SAFETY: the caller guarantees `frame`; the destination pointers
        // cover `stride * rows` bytes, checked above; libswscale reads the
        // source planes the frame describes and writes only the BGRA plane.
        let written = unsafe {
            let src_data: [*const u8; 4] = [
                (*frame).data[0],
                (*frame).data[1],
                (*frame).data[2],
                (*frame).data[3],
            ];
            sws_scale(
                self.context,
                src_data.as_ptr(),
                (*frame).linesize.as_ptr(),
                0,
                i32::try_from(self.source.height).unwrap_or(0),
                dst_data.as_ptr(),
                dst_stride.as_ptr(),
            )
        };
        if written != i32::try_from(self.out_height).unwrap_or(-1) {
            return Err(ProviderError::Corrupt(format!(
                "swscale produced {written} rows of {}",
                self.out_height
            )));
        }
        if self.opaque_pass {
            for row in dst.chunks_mut(stride).take(rows) {
                for pixel in row[..row_bytes].as_chunks_mut::<4>().0 {
                    pixel[3] = 255;
                }
            }
        }
        Ok(())
    }
}

/// libswresample from a decoder's audio to interleaved `s16` at the host's
/// rate and channel count.
pub struct Resampler {
    context: *mut SwrContext,
    in_format: i32,
    in_rate: i32,
    in_channels: i32,
    out_channels: usize,
}

// SAFETY: the context is owned by this struct and used by one thread at a
// time (the audio thread that made it).
unsafe impl Send for Resampler {}

impl Drop for Resampler {
    fn drop(&mut self) {
        // SAFETY: the context was allocated by `swr_alloc_set_opts2` and is
        // freed exactly once, here.
        unsafe { swr_free(&raw mut self.context) };
    }
}

impl Resampler {
    /// A resampler for frames shaped like `frame`, producing `out_rate` and
    /// `out_channels` of `s16`.
    ///
    /// # Errors
    ///
    /// [`ProviderError::Unsupported`] for a layout or format libswresample
    /// cannot convert.
    ///
    /// # Safety
    ///
    /// `frame` must point to a valid decoded audio `AVFrame`.
    pub unsafe fn new(
        frame: *const AVFrame,
        out_rate: u32,
        out_channels: u16,
    ) -> Result<Self, ProviderError> {
        let unsupported = || ProviderError::Unsupported;
        // SAFETY: the caller guarantees the frame.
        let sample = sample_format(unsafe { (*frame).format }).ok_or_else(unsupported)?;
        // SAFETY: the caller guarantees the frame. The layouts are
        // initialised by FFmpeg before use and uninitialised after, on every
        // path; the context is freed on failure.
        unsafe {
            let mut out_layout: AVChannelLayout = std::mem::zeroed();
            av_channel_layout_default(&raw mut out_layout, i32::from(out_channels));
            let mut in_layout: AVChannelLayout = std::mem::zeroed();
            let copied = av_channel_layout_copy(&raw mut in_layout, &raw const (*frame).ch_layout);
            if copied < 0 || in_layout.nb_channels <= 0 {
                av_channel_layout_uninit(&raw mut out_layout);
                av_channel_layout_uninit(&raw mut in_layout);
                return Err(unsupported());
            }
            // A decoder that reports a channel count but no layout gets the
            // default layout for that count.
            if in_layout.order == ffmpeg_next::ffi::AVChannelOrder::AV_CHANNEL_ORDER_UNSPEC {
                let channels = in_layout.nb_channels;
                av_channel_layout_uninit(&raw mut in_layout);
                av_channel_layout_default(&raw mut in_layout, channels);
            }
            let in_format = (*frame).format;
            let in_rate = (*frame).sample_rate;
            let mut context: *mut SwrContext = ptr::null_mut();
            let made = swr_alloc_set_opts2(
                &raw mut context,
                &raw const out_layout,
                AVSampleFormat::AV_SAMPLE_FMT_S16,
                i32::try_from(out_rate).map_err(|_| unsupported())?,
                &raw const in_layout,
                sample,
                in_rate,
                0,
                ptr::null_mut(),
            );
            let in_channels = in_layout.nb_channels;
            av_channel_layout_uninit(&raw mut out_layout);
            av_channel_layout_uninit(&raw mut in_layout);
            if made < 0 || context.is_null() {
                return Err(unsupported());
            }
            if swr_init(context) < 0 {
                swr_free(&raw mut context);
                return Err(unsupported());
            }
            Ok(Self {
                context,
                in_format,
                in_rate,
                in_channels,
                out_channels: usize::from(out_channels),
            })
        }
    }

    /// Whether this resampler fits frames shaped like `frame`.
    ///
    /// # Safety
    ///
    /// `frame` must point to a valid decoded audio `AVFrame`.
    #[must_use]
    pub unsafe fn fits(&self, frame: *const AVFrame) -> bool {
        // SAFETY: the caller guarantees the frame.
        unsafe {
            (*frame).format == self.in_format
                && (*frame).sample_rate == self.in_rate
                && (*frame).ch_layout.nb_channels == self.in_channels
        }
    }

    /// Converts `frame` and appends the interleaved `s16le` bytes to `out`.
    /// Returns the sample frames appended.
    ///
    /// # Errors
    ///
    /// [`ProviderError::Corrupt`] when libswresample fails.
    ///
    /// # Safety
    ///
    /// `frame` must be a valid decoded audio `AVFrame` this resampler
    /// [`fits`](Self::fits).
    pub unsafe fn convert(
        &mut self,
        frame: *const AVFrame,
        out: &mut Vec<u8>,
    ) -> Result<usize, ProviderError> {
        // SAFETY: the caller guarantees the frame; the output buffer is
        // sized from `swr_get_out_samples`, an upper bound for the call.
        unsafe {
            let samples = (*frame).nb_samples;
            let capacity = swr_get_out_samples(self.context, samples);
            self.run(
                out,
                capacity,
                (*frame).extended_data.cast::<*const u8>(),
                samples,
            )
        }
    }

    /// Drains what the resampler still holds; call at the end of a stream.
    ///
    /// # Errors
    ///
    /// [`ProviderError::Corrupt`] when libswresample fails.
    pub fn flush(&mut self, out: &mut Vec<u8>) -> Result<usize, ProviderError> {
        // SAFETY: a null input with a zero count is how swr_convert drains.
        unsafe {
            let capacity = swr_get_out_samples(self.context, 0).max(4096);
            self.run(out, capacity, ptr::null(), 0)
        }
    }

    /// # Safety
    ///
    /// `input` must be null with `samples == 0`, or an array of plane
    /// pointers valid for `samples` sample frames.
    unsafe fn run(
        &mut self,
        out: &mut Vec<u8>,
        capacity: i32,
        input: *const *const u8,
        samples: i32,
    ) -> Result<usize, ProviderError> {
        let capacity = usize::try_from(capacity).unwrap_or(0);
        if capacity == 0 {
            return Ok(0);
        }
        let bytes_per_frame = self.out_channels * 2;
        let start = out.len();
        out.resize(start + capacity * bytes_per_frame, 0);
        let plane = out[start..].as_mut_ptr();
        // SAFETY: `plane` has room for `capacity` packed sample frames;
        // `input` is valid per this function's contract.
        let produced = unsafe {
            swr_convert(
                self.context,
                &raw const plane,
                i32::try_from(capacity).unwrap_or(i32::MAX),
                input,
                samples,
            )
        };
        let Ok(produced) = usize::try_from(produced) else {
            out.truncate(start);
            return Err(ProviderError::Corrupt(format!(
                "swresample error {produced}"
            )));
        };
        out.truncate(start + produced * bytes_per_frame);
        Ok(produced)
    }
}

#[cfg(test)]
mod tests {
    use ffmpeg_next::format::sample::Type;
    use ffmpeg_next::format::{Pixel, Sample};
    use ffmpeg_next::{ChannelLayout, frame};

    use super::*;

    #[test]
    fn colour_spaces_pick_their_coefficient_tables() {
        assert_eq!(coefficient_set(SPC_BT709, 480), SWS_CS_ITU709);
        assert_eq!(coefficient_set(SPC_BT470BG, 2160), SWS_CS_ITU601);
        assert_eq!(coefficient_set(SPC_SMPTE170M, 2160), SWS_CS_ITU601);
        assert_eq!(coefficient_set(SPC_BT2020_NCL, 480), SWS_CS_BT2020);
        assert_eq!(coefficient_set(2, 1080), SWS_CS_ITU709);
        assert_eq!(coefficient_set(2, 576), SWS_CS_ITU601);
    }

    fn grey_yuv(width: u32, height: u32) -> frame::Video {
        let mut picture = frame::Video::new(Pixel::YUV420P, width, height);
        for plane in 0..3 {
            picture.data_mut(plane).fill(128);
        }
        picture
    }

    /// # Safety
    ///
    /// `picture` must be a valid video frame.
    unsafe fn source_of(picture: &frame::Video) -> Source {
        // SAFETY: the caller guarantees the frame.
        unsafe { Source::of(picture.as_ptr(), ColourInfo::SRGB) }
    }

    #[test]
    fn formats_outside_their_enums_are_unknown_not_transmuted() {
        let outside = [-2, i32::MIN, i32::MAX];
        for raw in outside
            .into_iter()
            .chain([AVPixelFormat::AV_PIX_FMT_NB as i32])
        {
            assert_eq!(pixel_format(raw), None, "{raw}");
            assert_eq!(pixel_flags(raw), 0, "{raw}");
            assert!(!is_rgb(raw), "{raw}");
            let source = Source {
                format: raw,
                width: 16,
                height: 16,
                colour_space: 1,
                full_range: false,
            };
            assert!(
                matches!(
                    Converter::new(source, 16, 16, Layout::Bgra, Threads::One),
                    Err(ProviderError::Unsupported)
                ),
                "{raw}"
            );
        }
        for raw in outside
            .into_iter()
            .chain([AVSampleFormat::AV_SAMPLE_FMT_NB as i32])
        {
            assert_eq!(sample_format(raw), None, "{raw}");
        }
        assert_eq!(pixel_format(-1), Some(AVPixelFormat::AV_PIX_FMT_NONE));
        assert_eq!(
            pixel_format(AVPixelFormat::AV_PIX_FMT_BGRA as i32),
            Some(AVPixelFormat::AV_PIX_FMT_BGRA)
        );
        assert_eq!(
            sample_format(AVSampleFormat::AV_SAMPLE_FMT_FLTP as i32),
            Some(AVSampleFormat::AV_SAMPLE_FMT_FLTP)
        );
        // NONE is in the enum, but nothing converts from it.
        let none = Source {
            format: -1,
            width: 16,
            height: 16,
            colour_space: 1,
            full_range: false,
        };
        assert!(Converter::new(none, 16, 16, Layout::Bgra, Threads::One).is_err());
    }

    #[test]
    fn a_slot_size_that_overflows_is_refused() {
        let picture = grey_yuv(64, 32);
        // SAFETY: `picture` is a frame this test just made.
        let source = unsafe { source_of(&picture) };
        let mut converter = Converter::new(source, 32, 16, Layout::Bgra, Threads::One).unwrap();
        let mut out = vec![0_u8; 32];
        // SAFETY: `picture` is the frame `converter` was made for.
        let refused = unsafe { converter.convert(picture.as_ptr(), &mut out, usize::MAX / 4) };
        assert!(matches!(refused, Err(ProviderError::OutputRejected(_))));
    }

    #[test]
    fn a_yuv_picture_becomes_opaque_bgra_at_the_requested_size() {
        let picture = grey_yuv(64, 32);
        // SAFETY: `picture` is a frame this test just made.
        let source = unsafe { source_of(&picture) };
        assert_eq!((source.width, source.height), (64, 32));
        let mut converter = Converter::new(source, 32, 16, Layout::Bgra, Threads::One).unwrap();
        assert!(converter.fits(&source, 32, 16, Layout::Bgra));
        assert!(!converter.fits(&source, 64, 32, Layout::Bgra));
        assert!(!converter.fits(&source, 32, 16, Layout::Rgb48));
        let stride = 32 * 4 + 64;
        let mut out = vec![7_u8; stride * 16];
        // SAFETY: `picture` is the frame `converter` was made for.
        unsafe { converter.convert(picture.as_ptr(), &mut out, stride) }.unwrap();
        for row in out.chunks(stride) {
            for pixel in row[..32 * 4].chunks(4) {
                assert_eq!(pixel[3], 255, "alpha");
                // Mid grey: equal channels, neither black nor white.
                assert!(
                    pixel[0].abs_diff(pixel[1]) <= 4 && pixel[1].abs_diff(pixel[2]) <= 4,
                    "{pixel:?}"
                );
                assert!((100..160).contains(&pixel[1]), "{pixel:?}");
            }
            // The padding past the picture is not written.
            assert!(row[32 * 4..].iter().all(|byte| *byte == 7));
        }
    }

    #[test]
    fn a_source_with_alpha_is_forced_opaque() {
        let mut picture = frame::Video::new(Pixel::BGRA, 8, 4);
        for row in 0..4 {
            let stride = picture.stride(0);
            for pixel in picture.data_mut(0)[row * stride..row * stride + 32].chunks_mut(4) {
                pixel.copy_from_slice(&[10, 20, 30, 0]);
            }
        }
        // SAFETY: `picture` is a frame this test just made.
        let source = unsafe { source_of(&picture) };
        let mut converter = Converter::new(source, 8, 4, Layout::Bgra, Threads::One).unwrap();
        let mut out = vec![0_u8; 8 * 4 * 4];
        // SAFETY: `picture` is the frame `converter` was made for.
        unsafe { converter.convert(picture.as_ptr(), &mut out, 32) }.unwrap();
        assert!(out.chunks(4).all(|pixel| pixel[3] == 255));
        assert_eq!(&out[..3], &[10, 20, 30]);
    }

    #[test]
    fn a_slot_too_small_for_the_picture_is_refused_and_unknown_formats_are_unsupported() {
        let picture = grey_yuv(16, 16);
        // SAFETY: `picture` is a frame this test just made.
        let source = unsafe { source_of(&picture) };
        let mut converter = Converter::new(source, 16, 16, Layout::Bgra, Threads::One).unwrap();
        let mut small = vec![0_u8; 100];
        // SAFETY: `picture` is the frame `converter` was made for.
        let refused = unsafe { converter.convert(picture.as_ptr(), &mut small, 64) };
        assert!(matches!(refused, Err(ProviderError::OutputRejected(_))));
        let mut narrow = vec![0_u8; 16 * 16 * 4];
        // SAFETY: as above.
        let refused = unsafe { converter.convert(picture.as_ptr(), &mut narrow, 32) };
        assert!(matches!(refused, Err(ProviderError::OutputRejected(_))));
        let bogus = Source {
            format: -1,
            ..source
        };
        assert!(matches!(
            Converter::new(bogus, 16, 16, Layout::Bgra, Threads::One),
            Err(ProviderError::Unsupported)
        ));
        let huge = Source {
            width: u32::MAX,
            ..source
        };
        assert!(matches!(
            Converter::new(huge, 16, 16, Layout::Bgra, Threads::One),
            Err(ProviderError::Unsupported)
        ));
    }

    #[test]
    fn a_picture_converts_to_sixteen_bit_rgb_without_touching_padding() {
        let picture = grey_yuv(8, 4);
        // SAFETY: `picture` is a frame this test just made.
        let source = unsafe { source_of(&picture) };
        let mut converter = Converter::new(source, 8, 4, Layout::Rgb48, Threads::One).unwrap();
        let stride = 8 * 6 + 4;
        let mut out = vec![9_u8; stride * 4];
        // SAFETY: `picture` is the frame `converter` was made for.
        unsafe { converter.convert(picture.as_ptr(), &mut out, stride) }.unwrap();
        for row in out.chunks(stride) {
            let channels: Vec<u16> = row[..48]
                .chunks(2)
                .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
                .collect();
            assert!(
                channels
                    .iter()
                    .all(|value| (25_000..40_000).contains(value))
            );
            assert_eq!(&row[48..], &[9; 4]);
        }
    }

    fn tone_frame(
        format: Sample,
        layout: ChannelLayout,
        rate: u32,
        samples: usize,
    ) -> frame::Audio {
        let mut audio = frame::Audio::new(format, samples, layout);
        audio.set_rate(rate);
        for plane in 0..audio.planes() {
            audio.plane_mut::<f32>(plane).fill(0.25);
        }
        audio
    }

    #[test]
    fn audio_converts_to_stereo_s16_and_notices_a_change_of_shape() {
        let stereo = tone_frame(
            Sample::F32(Type::Planar),
            ChannelLayout::STEREO,
            48_000,
            960,
        );
        // SAFETY: `stereo` is a frame this test just made.
        let mut resampler = unsafe { Resampler::new(stereo.as_ptr(), 48_000, 2) }.unwrap();
        let mut out = Vec::new();
        // SAFETY: `stereo` is the frame the resampler was made for.
        let frames = unsafe { resampler.convert(stereo.as_ptr(), &mut out) }.unwrap();
        assert_eq!(frames, 960);
        assert_eq!(out.len(), 960 * 4);
        let first = i16::from_le_bytes([out[0], out[1]]);
        assert!((8000..8400).contains(&first), "0.25 of full scale: {first}");
        // SAFETY: as above.
        assert!(unsafe { resampler.fits(stereo.as_ptr()) });
        let mono = tone_frame(Sample::F32(Type::Planar), ChannelLayout::MONO, 44_100, 441);
        // SAFETY: `mono` is a frame this test just made.
        assert!(!unsafe { resampler.fits(mono.as_ptr()) });
        // SAFETY: `mono` is a frame this test just made.
        let mut upmix = unsafe { Resampler::new(mono.as_ptr(), 48_000, 2) }.unwrap();
        let mut out = Vec::new();
        // SAFETY: `mono` is the frame `upmix` was made for.
        let first = unsafe { upmix.convert(mono.as_ptr(), &mut out) }.unwrap();
        let rest = upmix.flush(&mut out).unwrap();
        // 441 samples at 44.1 kHz are 10 ms: 480 frames at 48 kHz, to within
        // the filter's delay.
        assert!((first + rest).abs_diff(480) <= 8, "{first} + {rest}");
        assert_eq!(out.len(), (first + rest) * 4);
    }

    #[test]
    fn a_layout_the_resampler_cannot_make_is_unsupported() {
        let stereo = tone_frame(Sample::F32(Type::Planar), ChannelLayout::STEREO, 48_000, 16);
        // SAFETY: `stereo` is a frame this test just made.
        let refused = unsafe { Resampler::new(stereo.as_ptr(), 0, 2) };
        assert!(matches!(refused, Err(ProviderError::Unsupported)));
    }
}
