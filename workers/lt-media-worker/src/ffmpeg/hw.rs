//! Linux VA-API hardware decode setup, pixel-format negotiation, surface
//! download to system memory and aligned visible cropping.

use std::ffi::CString;
use std::ptr::{self, NonNull};

use ffmpeg_next::ffi::{
    AV_CODEC_HW_CONFIG_METHOD_HW_DEVICE_CTX, AV_PIX_FMT_FLAG_BITSTREAM, AV_PIX_FMT_FLAG_HWACCEL,
    AV_PIX_FMT_FLAG_PAL, AV_PIX_FMT_FLAG_RGB, AVBufferRef, AVCodecContext, AVCodecID,
    AVHWDeviceType, AVPixelFormat, av_buffer_ref, av_buffer_unref, av_codec_is_decoder,
    av_codec_iterate, av_frame_copy_props, av_frame_get_buffer, av_frame_unref,
    av_hwdevice_ctx_create, av_hwframe_transfer_data, av_pix_fmt_desc_get, avcodec_get_hw_config,
};
use ffmpeg_next::{Codec, Dictionary, Error as FfError, codec, frame};
use lt_format_api::{Limit, ProviderError};

use super::convert::{pixel_flags, pixel_format};
use crate::backend::HwFallback;

/// Failure while preparing or downloading a video frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum TransferError {
    /// Frame or buffer allocation hit the worker's memory limit.
    Memory,
    /// Hardware surface download or crop failed; CPU decode may take over.
    Hardware(HwFallback),
}

/// Checks that `frame` owns a non-null `AVFrame` allocation.
pub(super) fn ensure_frame_allocated(frame: &frame::Video) -> Result<(), ProviderError> {
    // SAFETY: `as_ptr` reads the wrapper's raw pointer without dereferencing it.
    if unsafe { frame.as_ptr() }.is_null() {
        Err(ProviderError::LimitExceeded(Limit::Memory))
    } else {
        Ok(())
    }
}

/// Allocates an empty `frame::Video`, failing with [`Limit::Memory`] when
/// `av_frame_alloc` returns null.
pub(super) fn alloc_video_frame() -> Result<frame::Video, ProviderError> {
    let frame = frame::Video::empty();
    ensure_frame_allocated(&frame)?;
    Ok(frame)
}

/// RAII handle owning a reference to an FFmpeg hardware device context.
pub(super) struct HwDevice {
    raw: NonNull<AVBufferRef>,
}

// SAFETY: `AVBufferRef` around `AVHWDeviceContext` uses atomic reference
// counting and is safe to move across threads.
unsafe impl Send for HwDevice {}

impl Drop for HwDevice {
    fn drop(&mut self) {
        let mut ptr = self.raw.as_ptr();
        // SAFETY: `ptr` is the live `AVBufferRef` owned by `self`.
        unsafe { av_buffer_unref(&raw mut ptr) };
    }
}

impl HwDevice {
    /// Opens a VA-API DRM hardware device context.
    ///
    /// `device` is an optional render-node path such as `"/dev/dri/renderD128"`;
    /// `None` lets FFmpeg probe the default DRM render nodes. `connection_type`
    /// is pinned to `"drm"` so a background worker never connects to an X11 or
    /// Wayland display server.
    pub(super) fn open_vaapi(device: Option<&str>) -> Result<Self, HwFallback> {
        let c_device = match device {
            None => None,
            Some("") => return Err(HwFallback::InvalidDevicePath),
            Some(path) => Some(CString::new(path).map_err(|_| HwFallback::InvalidDevicePath)?),
        };
        let device_ptr = c_device.as_ref().map_or(ptr::null(), |path| path.as_ptr());
        let mut opts = Dictionary::new();
        opts.set("connection_type", "drm");
        let mut raw: *mut AVBufferRef = ptr::null_mut();
        // SAFETY: `raw` receives a newly allocated `AVBufferRef` on `>= 0`;
        // `device_ptr` is null or NUL-terminated for the call; `opts` is read
        // without taking ownership and freed by `Dictionary::drop`.
        let rc = unsafe {
            av_hwdevice_ctx_create(
                &raw mut raw,
                AVHWDeviceType::AV_HWDEVICE_TYPE_VAAPI,
                device_ptr,
                opts.as_mut_ptr(),
                0,
            )
        };
        if rc < 0 {
            if !raw.is_null() {
                // SAFETY: defensive cleanup if FFmpeg left a buffer allocated.
                unsafe { av_buffer_unref(&raw mut raw) };
            }
            return Err(HwFallback::DeviceOpenFailed {
                device: device.map(str::to_owned),
                detail: FfError::from(rc).to_string(),
            });
        }
        NonNull::new(raw)
            .map(|raw| Self { raw })
            .ok_or_else(|| HwFallback::DeviceOpenFailed {
                device: device.map(str::to_owned),
                detail: "av_hwdevice_ctx_create returned null".into(),
            })
    }

    /// Attaches a new reference to this device and the VA-API `get_format`
    /// callback to `context` before `avcodec_open2`.
    pub(super) fn attach(&self, context: &mut codec::Context) -> Result<(), HwFallback> {
        // SAFETY: `self.raw` is a valid `AVBufferRef`; `av_buffer_ref` returns
        // an independent reference that `AVCodecContext` frees in
        // `avcodec_free_context`. `context` has not been opened yet.
        unsafe {
            let raw = context.as_mut_ptr();
            if raw.is_null() {
                return Err(HwFallback::DecoderOpenFailed {
                    detail: "null codec context".into(),
                });
            }
            let cloned = av_buffer_ref(self.raw.as_ptr());
            if cloned.is_null() {
                return Err(HwFallback::DecoderOpenFailed {
                    detail: "av_buffer_ref failed for hw_device_ctx".into(),
                });
            }
            if !(*raw).hw_device_ctx.is_null() {
                av_buffer_unref(&raw mut (*raw).hw_device_ctx);
            }
            (*raw).hw_device_ctx = cloned;
            (*raw).get_format = Some(vaapi_get_format);
            // Leave `crop_*` intact on output `AVFrame`s: libavcodec's default
            // `apply_cropping` ignores top/left crops on hardware surfaces and
            // zeroes `crop_left`/`crop_top` before the caller sees them.
            (*raw).apply_cropping = 0;
            // A hardware decoder submits work to a single device queue; keeping
            // one codec thread serialises libva surface operations across seeks
            // and keeps extra VA surfaces and thread stacks bounded.
            (*raw).thread_count = 1;
            (*raw).thread_type = ffmpeg_next::ffi::FF_THREAD_SLICE;
        }
        Ok(())
    }
}

/// Whether `codec` advertises VA-API decoding through `hw_device_ctx`.
pub(super) fn codec_supports_vaapi(codec: Codec) -> bool {
    let method = AV_CODEC_HW_CONFIG_METHOD_HW_DEVICE_CTX as libc::c_int;
    for index in 0..libc::c_int::MAX {
        // SAFETY: `codec.as_ptr()` points to FFmpeg's static `AVCodec`
        // descriptor; indices past the table return null.
        let cfg = unsafe { avcodec_get_hw_config(codec.as_ptr(), index) };
        if cfg.is_null() {
            return false;
        }
        // SAFETY: `cfg` is non-null and points to a static `AVCodecHWConfig`.
        let supported = unsafe {
            ((*cfg).methods & method) != 0
                && (*cfg).device_type == AVHWDeviceType::AV_HWDEVICE_TYPE_VAAPI
                && (*cfg).pix_fmt == AVPixelFormat::AV_PIX_FMT_VAAPI
        };
        if supported {
            return true;
        }
    }
    false
}

/// Finds the first registered FFmpeg decoder for `id` that advertises VA-API
/// `hw_device_ctx` support.
///
/// Iterates every registered codec via `av_codec_iterate` rather than probing
/// only `avcodec_find_decoder(id)`, because builds with external wrappers such
/// as `libdav1d` rank the software wrapper ahead of FFmpeg's native `av1`
/// decoder that carries VA-API hardware support.
pub(super) fn find_vaapi_decoder(id: codec::Id) -> Option<Codec> {
    let wanted: AVCodecID = id.into();
    let mut state: *mut libc::c_void = ptr::null_mut();
    loop {
        // SAFETY: `state` starts null and is updated only by `av_codec_iterate`;
        // non-null results point to static `AVCodec` descriptors.
        let raw = unsafe { av_codec_iterate(&raw mut state) };
        if raw.is_null() {
            return None;
        }
        // SAFETY: `raw` is non-null and static.
        let matches = unsafe { av_codec_is_decoder(raw) != 0 && (*raw).id == wanted };
        if !matches {
            continue;
        }
        // SAFETY: wraps FFmpeg's static `AVCodec` descriptor.
        let candidate = unsafe { Codec::wrap(raw.cast_mut()) };
        if codec_supports_vaapi(candidate) {
            return Some(candidate);
        }
    }
}

/// Selects `AV_PIX_FMT_VAAPI` when present in `formats`, or the first
/// non-hardware software pixel format otherwise, or `AV_PIX_FMT_NONE` when
/// none is available.
pub(super) fn select_pixel_format(formats: &[AVPixelFormat]) -> AVPixelFormat {
    if formats.contains(&AVPixelFormat::AV_PIX_FMT_VAAPI) {
        return AVPixelFormat::AV_PIX_FMT_VAAPI;
    }
    formats
        .iter()
        .copied()
        .find(|&fmt| {
            fmt != AVPixelFormat::AV_PIX_FMT_NONE
                && (pixel_flags(fmt as i32) & AV_PIX_FMT_FLAG_HWACCEL) == 0
        })
        .unwrap_or(AVPixelFormat::AV_PIX_FMT_NONE)
}

/// Reads an `AV_PIX_FMT_NONE`-terminated format list from FFmpeg and picks
/// `AV_PIX_FMT_VAAPI` or a software pixel format.
///
/// # Safety
///
/// `formats` must be null or point to an `AV_PIX_FMT_NONE`-terminated array of
/// `AVPixelFormat` values.
unsafe fn select_from_raw_formats(formats: *const AVPixelFormat) -> AVPixelFormat {
    const MAX_FORMATS: usize = 128;
    if formats.is_null() {
        return AVPixelFormat::AV_PIX_FMT_NONE;
    }
    let mut len = 0;
    while len < MAX_FORMATS {
        // SAFETY: the caller guarantees an `AV_PIX_FMT_NONE`-terminated list,
        // bounded here by `MAX_FORMATS`.
        let fmt = unsafe { *formats.add(len) };
        if fmt == AVPixelFormat::AV_PIX_FMT_NONE {
            break;
        }
        len += 1;
    }
    // SAFETY: `0..len` was just read before the terminator.
    let offered = unsafe { std::slice::from_raw_parts(formats, len) };
    select_pixel_format(offered)
}

unsafe extern "C" fn vaapi_get_format(
    _context: *mut AVCodecContext,
    formats: *const AVPixelFormat,
) -> AVPixelFormat {
    // SAFETY: FFmpeg invokes `get_format` with a valid `AV_PIX_FMT_NONE`-
    // terminated list of candidate output pixel formats.
    unsafe { select_from_raw_formats(formats) }
}

/// Whether `frame` holds a VA-API hardware surface.
pub(super) fn frame_is_vaapi(frame: &frame::Video) -> bool {
    // SAFETY: checks for null before reading `format`.
    unsafe {
        let raw = frame.as_ptr();
        !raw.is_null() && (*raw).format == AVPixelFormat::AV_PIX_FMT_VAAPI as i32
    }
}

/// Applies any pending `crop_*` rectangle on software `frame` while keeping
/// every plane pointer and stride 32-byte aligned for `libswscale`.
///
/// Right and bottom crops shrink `width` and `height` in place. Left or top
/// crops copy the visible sub-rectangle into a freshly allocated 32-byte-
/// aligned `AVFrame`, avoiding FFmpeg `av_frame_apply_cropping`'s silent
/// alignment truncation on `NV12` and `AVERROR_BUG` rejection on `P010LE`.
pub(super) fn apply_visible_crop(frame: &mut frame::Video) -> Result<(), TransferError> {
    ensure_frame_allocated(frame).map_err(|_| TransferError::Memory)?;
    // SAFETY: `frame` was just checked to be non-null.
    let (crop_top, crop_bottom, crop_left, crop_right, raw_fmt, raw_w, raw_h) = unsafe {
        let raw = frame.as_ptr();
        (
            (*raw).crop_top,
            (*raw).crop_bottom,
            (*raw).crop_left,
            (*raw).crop_right,
            (*raw).format,
            (*raw).width,
            (*raw).height,
        )
    };
    if crop_top == 0 && crop_bottom == 0 && crop_left == 0 && crop_right == 0 {
        return Ok(());
    }
    let bad_crop = |detail: &str| {
        TransferError::Hardware(HwFallback::TransferFailed {
            detail: detail.into(),
        })
    };
    let full_w = usize::try_from(raw_w).map_err(|_| bad_crop("negative frame width"))?;
    let full_h = usize::try_from(raw_h).map_err(|_| bad_crop("negative frame height"))?;
    let pix_fmt = pixel_format(raw_fmt).ok_or_else(|| bad_crop("unknown pixel format"))?;
    // SAFETY: static lookup in libavutil's descriptor table.
    let desc = unsafe { av_pix_fmt_desc_get(pix_fmt) };
    if desc.is_null() {
        return Err(bad_crop("missing pixel format descriptor"));
    }
    // SAFETY: `desc` is non-null and points to a static `AVPixFmtDescriptor`.
    let (flags, nb_components, log2_w, log2_h, comps) = unsafe {
        (
            (*desc).flags,
            usize::from((*desc).nb_components).min(4),
            u32::from((*desc).log2_chroma_w),
            u32::from((*desc).log2_chroma_h),
            (*desc).comp,
        )
    };
    let unsupported_flags = (AV_PIX_FMT_FLAG_HWACCEL as u64) | (AV_PIX_FMT_FLAG_BITSTREAM as u64);
    if (flags & unsupported_flags) != 0 {
        return Err(bad_crop("cannot crop hardware or bitstream format"));
    }

    let left = crop_left & !((1_usize << log2_w) - 1);
    let top = crop_top & !((1_usize << log2_h) - 1);
    let vis_w = full_w
        .checked_sub(left)
        .and_then(|w| w.checked_sub(crop_right))
        .filter(|&w| w > 0)
        .ok_or_else(|| bad_crop("horizontal crop exceeds frame width"))?;
    let vis_h = full_h
        .checked_sub(top)
        .and_then(|h| h.checked_sub(crop_bottom))
        .filter(|&h| h > 0)
        .ok_or_else(|| bad_crop("vertical crop exceeds frame height"))?;
    let vis_w_i32 = i32::try_from(vis_w).map_err(|_| bad_crop("cropped width overflow"))?;
    let vis_h_i32 = i32::try_from(vis_h).map_err(|_| bad_crop("cropped height overflow"))?;

    if left == 0 && top == 0 {
        // SAFETY: `frame` is non-null; shrinking visible bounds at `(0, 0)`
        // leaves all plane pointers and strides untouched and aligned.
        unsafe {
            let raw = frame.as_mut_ptr();
            (*raw).width = vis_w_i32;
            (*raw).height = vis_h_i32;
            (*raw).crop_top = 0;
            (*raw).crop_bottom = 0;
            (*raw).crop_left = 0;
            (*raw).crop_right = 0;
        }
        return Ok(());
    }

    let mut cropped = alloc_video_frame().map_err(|_| TransferError::Memory)?;
    // SAFETY: `cropped` is a newly allocated, non-null `AVFrame`.
    let alloc_rc = unsafe {
        let dst_raw = cropped.as_mut_ptr();
        (*dst_raw).format = raw_fmt;
        (*dst_raw).width = vis_w_i32;
        (*dst_raw).height = vis_h_i32;
        av_frame_get_buffer(dst_raw, 32)
    };
    if alloc_rc < 0 {
        if alloc_rc == ffmpeg_next::ffi::AVERROR(libc::ENOMEM) {
            return Err(TransferError::Memory);
        }
        return Err(TransferError::Hardware(HwFallback::TransferFailed {
            detail: FfError::from(alloc_rc).to_string(),
        }));
    }

    let is_rgb = (flags & (AV_PIX_FMT_FLAG_RGB as u64)) != 0;
    let is_pal = (flags & (AV_PIX_FMT_FLAG_PAL as u64)) != 0;
    for plane in 0..4_usize {
        // SAFETY: both frames are non-null and `plane < 4`.
        let (src_base, dst_base, src_linesize, dst_linesize) = unsafe {
            let src_raw = frame.as_ptr();
            let dst_raw = cropped.as_mut_ptr();
            (
                (*src_raw).data[plane],
                (*dst_raw).data[plane],
                (*src_raw).linesize[plane],
                (*dst_raw).linesize[plane],
            )
        };
        if src_base.is_null() || dst_base.is_null() {
            continue;
        }
        if is_pal && plane == 1 {
            // SAFETY: FFmpeg allocates 256 32-bit palette entries in plane 1.
            unsafe { ptr::copy_nonoverlapping(src_base, dst_base, 256 * 4) };
            continue;
        }
        let plane_i32 = i32::try_from(plane).unwrap_or(-1);
        let mut max_step = 0_usize;
        let mut has_luma = false;
        let mut has_chroma = false;
        for (comp_idx, comp) in comps.iter().enumerate().take(nb_components) {
            if comp.plane == plane_i32 {
                max_step = max_step.max(usize::try_from(comp.step).unwrap_or(0));
                if !is_rgb && nb_components >= 3 && (comp_idx == 1 || comp_idx == 2) {
                    has_chroma = true;
                } else {
                    has_luma = true;
                }
            }
        }
        if max_step == 0 {
            continue;
        }
        let sub_w = if has_chroma { log2_w } else { 0 };
        let sub_h = if has_chroma && !has_luma { log2_h } else { 0 };
        let x_units = left >> sub_w;
        let y_rows = top >> sub_h;
        let w_units = (vis_w + ((1_usize << sub_w) - 1)) >> sub_w;
        let h_rows = (vis_h + ((1_usize << sub_h) - 1)) >> sub_h;
        let x_bytes = x_units.checked_mul(max_step).ok_or(TransferError::Memory)?;
        let row_bytes = w_units.checked_mul(max_step).ok_or(TransferError::Memory)?;

        let src_stride = isize::try_from(src_linesize).unwrap_or(0);
        let dst_stride = isize::try_from(dst_linesize).unwrap_or(0);
        if src_stride.unsigned_abs() < x_bytes.saturating_add(row_bytes)
            || dst_stride.unsigned_abs() < row_bytes
        {
            return Err(bad_crop("plane stride smaller than cropped row"));
        }
        for row in 0..h_rows {
            let src_off = isize::try_from(y_rows + row)
                .ok()
                .and_then(|r| r.checked_mul(src_stride))
                .and_then(|off| off.checked_add(isize::try_from(x_bytes).ok()?))
                .ok_or(TransferError::Memory)?;
            let dst_off = isize::try_from(row)
                .ok()
                .and_then(|r| r.checked_mul(dst_stride))
                .ok_or(TransferError::Memory)?;
            // SAFETY: row offsets and byte widths fit within each plane's
            // allocated linesize and height, and `frame`/`cropped` do not alias.
            unsafe {
                ptr::copy_nonoverlapping(
                    src_base.offset(src_off),
                    dst_base.offset(dst_off),
                    row_bytes,
                );
            }
        }
    }

    // SAFETY: both `AVFrame`s are valid; `av_frame_copy_props` copies metadata,
    // timestamps, colour and side data without touching plane buffers.
    unsafe {
        let dst_raw = cropped.as_mut_ptr();
        let copied = av_frame_copy_props(dst_raw, frame.as_ptr());
        if copied < 0 {
            if copied == ffmpeg_next::ffi::AVERROR(libc::ENOMEM) {
                return Err(TransferError::Memory);
            }
            return Err(TransferError::Hardware(HwFallback::TransferFailed {
                detail: FfError::from(copied).to_string(),
            }));
        }
        (*dst_raw).crop_top = 0;
        (*dst_raw).crop_bottom = 0;
        (*dst_raw).crop_left = 0;
        (*dst_raw).crop_right = 0;
    }
    *frame = cropped;
    Ok(())
}

/// Downloads a `AV_PIX_FMT_VAAPI` `src` frame into system-memory `dst`,
/// preserving timestamps, duration, colour properties, side data, metadata and
/// visible crop geometry.
///
/// Null `AVFrame` pointers fail with [`TransferError::Memory`] before reaching
/// FFmpeg. Any buffers in `dst` are released first, and released again if any
/// step fails so no buffer or side-data allocation leaks.
pub(super) fn transfer_vaapi_frame(
    src: &frame::Video,
    dst: &mut frame::Video,
) -> Result<(), TransferError> {
    ensure_frame_allocated(src).map_err(|_| TransferError::Memory)?;
    ensure_frame_allocated(dst).map_err(|_| TransferError::Memory)?;

    // SAFETY: `src` and `dst` were just checked to be non-null, distinct
    // `AVFrame`s. `dst` is unreferenced before transfer and on every failure.
    unsafe {
        let dst_ptr = dst.as_mut_ptr();
        let src_ptr = src.as_ptr();
        av_frame_unref(dst_ptr);

        let transferred = av_hwframe_transfer_data(dst_ptr, src_ptr, 0);
        if transferred < 0 {
            av_frame_unref(dst_ptr);
            if transferred == ffmpeg_next::ffi::AVERROR(libc::ENOMEM) {
                return Err(TransferError::Memory);
            }
            return Err(TransferError::Hardware(HwFallback::TransferFailed {
                detail: FfError::from(transferred).to_string(),
            }));
        }

        let copied = av_frame_copy_props(dst_ptr, src_ptr);
        if copied < 0 {
            av_frame_unref(dst_ptr);
            if copied == ffmpeg_next::ffi::AVERROR(libc::ENOMEM) {
                return Err(TransferError::Memory);
            }
            return Err(TransferError::Hardware(HwFallback::TransferFailed {
                detail: FfError::from(copied).to_string(),
            }));
        }
    }

    if let Err(err) = apply_visible_crop(dst) {
        // SAFETY: `dst` is non-null.
        unsafe { av_frame_unref(dst.as_mut_ptr()) };
        return Err(err);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use ffmpeg_next::codec::decoder;
    use ffmpeg_next::format::Pixel;
    use lt_format_api::stream::{ColourInfo, ColourTarget, Orientation};

    use super::super::init_library;
    use super::super::picture::{Pictures, Track as PictureTrack};
    use super::*;

    #[test]
    fn get_format_prefers_vaapi_and_otherwise_skips_other_hwaccels_for_software() {
        init_library();
        let with_vaapi = [
            AVPixelFormat::AV_PIX_FMT_CUDA,
            AVPixelFormat::AV_PIX_FMT_VDPAU,
            AVPixelFormat::AV_PIX_FMT_VAAPI,
            AVPixelFormat::AV_PIX_FMT_YUV420P,
            AVPixelFormat::AV_PIX_FMT_NONE,
        ];
        assert_eq!(
            select_pixel_format(&with_vaapi[..4]),
            AVPixelFormat::AV_PIX_FMT_VAAPI
        );
        // SAFETY: `with_vaapi` ends with `AV_PIX_FMT_NONE`.
        assert_eq!(
            unsafe { vaapi_get_format(ptr::null_mut(), with_vaapi.as_ptr()) },
            AVPixelFormat::AV_PIX_FMT_VAAPI
        );

        let without_vaapi = [
            AVPixelFormat::AV_PIX_FMT_CUDA,
            AVPixelFormat::AV_PIX_FMT_VDPAU,
            AVPixelFormat::AV_PIX_FMT_VULKAN,
            AVPixelFormat::AV_PIX_FMT_YUV420P10LE,
            AVPixelFormat::AV_PIX_FMT_YUV420P,
            AVPixelFormat::AV_PIX_FMT_NONE,
        ];
        assert_eq!(
            // SAFETY: `without_vaapi` ends with `AV_PIX_FMT_NONE`.
            unsafe { vaapi_get_format(ptr::null_mut(), without_vaapi.as_ptr()) },
            AVPixelFormat::AV_PIX_FMT_YUV420P10LE
        );

        let hw_only = [
            AVPixelFormat::AV_PIX_FMT_CUDA,
            AVPixelFormat::AV_PIX_FMT_VDPAU,
            AVPixelFormat::AV_PIX_FMT_NONE,
        ];
        assert_eq!(
            // SAFETY: `hw_only` ends with `AV_PIX_FMT_NONE`.
            unsafe { vaapi_get_format(ptr::null_mut(), hw_only.as_ptr()) },
            AVPixelFormat::AV_PIX_FMT_NONE
        );

        let empty = [AVPixelFormat::AV_PIX_FMT_NONE];
        assert_eq!(
            // SAFETY: `empty` ends with `AV_PIX_FMT_NONE`.
            unsafe { vaapi_get_format(ptr::null_mut(), empty.as_ptr()) },
            AVPixelFormat::AV_PIX_FMT_NONE
        );
        assert_eq!(
            // SAFETY: null is explicitly handled.
            unsafe { vaapi_get_format(ptr::null_mut(), ptr::null()) },
            AVPixelFormat::AV_PIX_FMT_NONE
        );
    }

    #[test]
    fn codec_vaapi_iterator_finds_native_av1_past_software_wrappers() {
        init_library();
        let rawvideo = decoder::find(codec::Id::RAWVIDEO).expect("rawvideo decoder exists");
        assert!(!codec_supports_vaapi(rawvideo));
        assert!(find_vaapi_decoder(codec::Id::RAWVIDEO).is_none());
        if let Some(ffv1) = decoder::find(codec::Id::FFV1) {
            assert!(!codec_supports_vaapi(ffv1));
            assert!(find_vaapi_decoder(codec::Id::FFV1).is_none());
        }

        // When FFmpeg builds both `libdav1d` and native `av1`, `decoder::find`
        // returns `libdav1d` (no VA-API), whereas `find_vaapi_decoder` walks
        // `av_codec_iterate` and picks the native `av1` decoder with VA-API.
        if let Some(native_av1) = decoder::find_by_name("av1")
            && codec_supports_vaapi(native_av1)
        {
            let selected = find_vaapi_decoder(codec::Id::AV1)
                .expect("iterator must locate VA-API AV1 decoder");
            assert!(codec_supports_vaapi(selected));
            assert_eq!(selected.id(), codec::Id::AV1);
        }
    }

    #[test]
    fn vaapi_device_open_rejects_bad_paths_and_cleans_up_on_drop() {
        init_library();
        assert_eq!(
            HwDevice::open_vaapi(Some("")).err(),
            Some(HwFallback::InvalidDevicePath)
        );
        assert_eq!(
            HwDevice::open_vaapi(Some("/dev/dri/bad\0node")).err(),
            Some(HwFallback::InvalidDevicePath)
        );
        let missing = HwDevice::open_vaapi(Some("/nonexistent/renderD999"))
            .err()
            .expect("missing render node must fail");
        assert!(
            matches!(
                missing,
                HwFallback::DeviceOpenFailed {
                    device: Some(ref path),
                    ..
                } if path == "/nonexistent/renderD999"
            ),
            "{missing:?}"
        );

        if let Ok(device) = HwDevice::open_vaapi(None) {
            let mut context = codec::Context::new();
            device.attach(&mut context).expect("attaches hw_device_ctx");
            device
                .attach(&mut context)
                .expect("replaces hw_device_ctx without leaking");
            // SAFETY: `context` is owned by this test.
            unsafe {
                assert!(!(*context.as_ptr()).hw_device_ctx.is_null());
                assert!((*context.as_ptr()).get_format.is_some());
                assert_eq!((*context.as_ptr()).thread_count, 1);
            }
        }
    }

    #[test]
    fn null_and_unbacked_frames_are_rejected_without_dereferencing_null() {
        init_library();
        assert!(alloc_video_frame().is_ok());

        // SAFETY: `wrap(null_mut())` simulates `av_frame_alloc` returning NULL;
        // `av_frame_free` on a null pointer is a documented FFmpeg no-op.
        let mut null_dst = unsafe { frame::Video::wrap(ptr::null_mut()) };
        // SAFETY: as above.
        let null_src = unsafe { frame::Video::wrap(ptr::null_mut()) };
        assert_eq!(
            ensure_frame_allocated(&null_src),
            Err(ProviderError::LimitExceeded(Limit::Memory))
        );
        assert!(!frame_is_vaapi(&null_src));

        let mut valid = frame::Video::new(Pixel::YUV420P, 32, 32);
        assert_eq!(
            transfer_vaapi_frame(&null_src, &mut valid),
            Err(TransferError::Memory)
        );
        assert_eq!(
            transfer_vaapi_frame(&valid, &mut null_dst),
            Err(TransferError::Memory)
        );
        assert_eq!(
            apply_visible_crop(&mut null_dst),
            Err(TransferError::Memory)
        );

        let mut fake_hw = frame::Video::empty();
        fake_hw.set_format(Pixel::VAAPI);
        fake_hw.set_width(64);
        fake_hw.set_height(64);
        assert!(frame_is_vaapi(&fake_hw));
        let err = transfer_vaapi_frame(&fake_hw, &mut valid)
            .expect_err("unbacked VA-API frame cannot transfer");
        assert!(
            matches!(
                err,
                TransferError::Hardware(HwFallback::TransferFailed { .. })
            ),
            "{err:?}"
        );
        // SAFETY: `valid` is owned by this test; its prior buffer was unreferenced.
        assert!(unsafe { (*valid.as_ptr()).data[0].is_null() });
    }

    #[test]
    fn two_pixel_left_crop_preserves_width_alignment_and_pixels_on_nv12_and_p010le() {
        init_library();
        let sdr = ColourInfo {
            primaries: 1,
            transfer: 1,
            matrix: 1,
            full_range: false,
        };
        let mut pictures = Pictures::new(
            PictureTrack {
                orientation: Orientation::UPRIGHT,
                sample_aspect: (1, 1),
                colour: sdr,
                hdr: None,
            },
            ColourTarget::default(),
        )
        .single_threaded();

        // 1. 128x96 NV12 with `crop_left = 2`: columns 0..2 black (Y=16),
        // columns 2..128 white (Y=235), neutral UV=128.
        let mut nv12 = frame::Video::new(Pixel::NV12, 128, 96);
        let y_stride = nv12.stride(0);
        for row in 0..96 {
            for col in 0..128 {
                nv12.data_mut(0)[row * y_stride + col] = if col < 2 { 16 } else { 235 };
            }
        }
        nv12.data_mut(1).fill(128);
        nv12.set_pts(Some(77));
        // SAFETY: `nv12` is owned by this test.
        unsafe { (*nv12.as_mut_ptr()).crop_left = 2 };

        apply_visible_crop(&mut nv12).expect("NV12 2-pixel left crop succeeds");
        assert_eq!((nv12.width(), nv12.height()), (126, 96));
        assert_eq!(nv12.pts(), Some(77));
        // SAFETY: `nv12` owns freshly allocated 32-byte-aligned planes.
        unsafe {
            let raw = nv12.as_ptr();
            assert_eq!((*raw).crop_left, 0);
            assert_eq!((*raw).data[0] as usize % 32, 0);
            assert_eq!((*raw).data[1] as usize % 32, 0);
            assert_eq!((*raw).linesize[0] % 32, 0);
            assert_eq!((*raw).linesize[1] % 32, 0);
        }
        let mut nv12_bgra = vec![0_u8; 126 * 96 * 4];
        // SAFETY: `nv12` is a valid 126x96 NV12 frame.
        unsafe {
            assert_eq!(pictures.fitted(nv12.as_ptr(), (1920, 1080)), (126, 96));
            pictures
                .render(nv12.as_ptr(), 126, 96, &mut nv12_bgra, 126 * 4)
                .expect("swscale renders aligned cropped NV12");
        }
        assert!(
            nv12_bgra[1] > 230,
            "cropped NV12 left edge must be white, got {:?}",
            &nv12_bgra[..4]
        );

        // 2. 128x96 P010LE with `crop_left = 2`: columns 0..2 black (64 << 6),
        // columns 2..128 white (940 << 6), neutral UV (512 << 6).
        let mut p010 = frame::Video::new(Pixel::P010LE, 128, 96);
        let p010_y_stride = p010.stride(0);
        for row in 0..96 {
            for col in 0..128 {
                let sample: u16 = if col < 2 { 64 << 6 } else { 940 << 6 };
                let off = row * p010_y_stride + col * 2;
                p010.data_mut(0)[off..off + 2].copy_from_slice(&sample.to_le_bytes());
            }
        }
        let neutral_uv = (512_u16 << 6).to_le_bytes();
        for pair in p010.data_mut(1).as_chunks_mut::<2>().0 {
            *pair = neutral_uv;
        }
        p010.set_pts(Some(99));
        // SAFETY: `p010` is owned by this test.
        unsafe { (*p010.as_mut_ptr()).crop_left = 2 };

        apply_visible_crop(&mut p010)
            .expect("P010LE 2-pixel left crop succeeds without AVERROR_BUG");
        assert_eq!((p010.width(), p010.height()), (126, 96));
        assert_eq!(p010.pts(), Some(99));
        // SAFETY: `p010` owns freshly allocated 32-byte-aligned planes.
        unsafe {
            let raw = p010.as_ptr();
            assert_eq!((*raw).crop_left, 0);
            assert_eq!((*raw).data[0] as usize % 32, 0);
            assert_eq!((*raw).data[1] as usize % 32, 0);
            assert_eq!((*raw).linesize[0] % 32, 0);
            assert_eq!((*raw).linesize[1] % 32, 0);
        }
        let mut p010_bgra = vec![0_u8; 126 * 96 * 4];
        // SAFETY: `p010` is a valid 126x96 P010LE frame.
        unsafe {
            assert_eq!(pictures.fitted(p010.as_ptr(), (1920, 1080)), (126, 96));
            pictures
                .render(p010.as_ptr(), 126, 96, &mut p010_bgra, 126 * 4)
                .expect("swscale renders aligned cropped P010LE");
        }
        assert!(
            p010_bgra[1] > 230,
            "cropped P010LE left edge must be white, got {:?}",
            &p010_bgra[..4]
        );

        // 3. Right/bottom-only crop adjusts dimensions in place, and invalid crops fail.
        let mut rb = frame::Video::new(Pixel::NV12, 128, 96);
        // SAFETY: `rb` is owned by this test.
        unsafe {
            (*rb.as_mut_ptr()).crop_right = 8;
            (*rb.as_mut_ptr()).crop_bottom = 16;
        }
        apply_visible_crop(&mut rb).unwrap();
        assert_eq!((rb.width(), rb.height()), (120, 80));

        // SAFETY: sets an out-of-bounds crop to verify rejection.
        unsafe { (*rb.as_mut_ptr()).crop_left = 200 };
        assert!(matches!(
            apply_visible_crop(&mut rb),
            Err(TransferError::Hardware(HwFallback::TransferFailed { .. }))
        ));
    }

    #[test]
    fn vaapi_decode_and_transfer_preserves_pts_duration_and_metadata_when_available() {
        use ffmpeg_next::{Packet, Rational, encoder};

        init_library();
        let Ok(hw_device) = HwDevice::open_vaapi(None) else {
            return;
        };
        let Some(enc_codec) = encoder::find_by_name("libx264")
            .or_else(|| encoder::find(codec::Id::H264))
            .or_else(|| encoder::find(codec::Id::MPEG2VIDEO))
        else {
            return;
        };
        let Some(dec_codec) = find_vaapi_decoder(enc_codec.id()) else {
            return;
        };

        let mut enc_ctx = codec::Context::new_with_codec(enc_codec)
            .encoder()
            .video()
            .unwrap();
        enc_ctx.set_width(128);
        enc_ctx.set_height(96);
        enc_ctx.set_format(Pixel::YUV420P);
        enc_ctx.set_time_base(Rational::new(1, 30));
        let Ok(mut opened_enc) = enc_ctx.open_as(enc_codec) else {
            return;
        };
        let mut src_pic = frame::Video::new(Pixel::YUV420P, 128, 96);
        src_pic.data_mut(0).fill(180);
        src_pic.data_mut(1).fill(128);
        src_pic.data_mut(2).fill(128);
        src_pic.set_pts(Some(42));
        opened_enc.send_frame(&src_pic).unwrap();
        opened_enc.send_eof().unwrap();
        let mut encoded = Packet::empty();
        if opened_enc.receive_packet(&mut encoded).is_err() {
            return;
        }
        encoded.set_pts(Some(42));
        encoded.set_dts(Some(42));
        encoded.set_duration(3);

        let mut dec_ctx = codec::Context::new_with_codec(dec_codec);
        // SAFETY: context is not yet opened.
        unsafe {
            let raw = dec_ctx.as_mut_ptr();
            (*raw).width = 128;
            (*raw).height = 96;
            (*raw).pkt_timebase = ffmpeg_next::ffi::AVRational { num: 1, den: 30 };
        }
        hw_device.attach(&mut dec_ctx).unwrap();
        let Ok(mut dec) = dec_ctx
            .decoder()
            .open_as(dec_codec)
            .and_then(decoder::Opened::video)
        else {
            return;
        };
        if dec.send_packet(&encoded).is_err() {
            return;
        }
        let _ = dec.send_eof();
        let mut hw_frame = alloc_video_frame().unwrap();
        if dec.receive_frame(&mut hw_frame).is_err() || !frame_is_vaapi(&hw_frame) {
            return;
        }
        let mut meta = Dictionary::new();
        meta.set("lt-test-key", "vaapi-ok");
        hw_frame.set_metadata(meta);

        let mut sw_frame = alloc_video_frame().unwrap();
        transfer_vaapi_frame(&hw_frame, &mut sw_frame).expect("VA-API frame transfers cleanly");
        assert!(!frame_is_vaapi(&sw_frame));
        assert_eq!((sw_frame.width(), sw_frame.height()), (128, 96));
        assert_eq!(sw_frame.pts(), Some(42));
        assert_eq!(sw_frame.timestamp(), Some(42));
        assert_eq!(sw_frame.duration(), 3);
        assert_eq!(sw_frame.metadata().get("lt-test-key"), Some("vaapi-ok"));
    }
}
