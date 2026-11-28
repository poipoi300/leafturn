//! Linux VA-API hardware decode setup, pixel-format negotiation and download
//! of hardware surfaces to system memory.

use ffmpeg_next::{Codec, Error as FfError, codec, frame};

use crate::backend::HwFallback;

#[cfg(target_os = "linux")]
use std::ffi::CString;
#[cfg(target_os = "linux")]
use std::ptr::{self, NonNull};

#[cfg(target_os = "linux")]
use ffmpeg_next::Dictionary;
#[cfg(target_os = "linux")]
use ffmpeg_next::ffi::{
    AV_CODEC_HW_CONFIG_METHOD_HW_DEVICE_CTX, AV_PIX_FMT_FLAG_HWACCEL, AVBufferRef, AVCodecContext,
    AVHWDeviceType, AVPixelFormat, av_buffer_ref, av_buffer_unref, av_frame_apply_cropping,
    av_frame_copy_props, av_frame_unref, av_hwdevice_ctx_create, av_hwframe_transfer_data,
    avcodec_get_hw_config,
};

#[cfg(target_os = "linux")]
use super::convert::pixel_flags;

/// RAII handle owning a reference to an FFmpeg hardware device context.
#[cfg(target_os = "linux")]
pub(super) struct HwDevice {
    raw: NonNull<AVBufferRef>,
}

#[cfg(not(target_os = "linux"))]
pub(super) struct HwDevice;

#[cfg(target_os = "linux")]
// SAFETY: `AVBufferRef` around `AVHWDeviceContext` uses atomic reference
// counting and is safe to move across threads.
unsafe impl Send for HwDevice {}

#[cfg(target_os = "linux")]
impl Drop for HwDevice {
    fn drop(&mut self) {
        let mut ptr = self.raw.as_ptr();
        // SAFETY: `ptr` is the live `AVBufferRef` owned by `self`.
        unsafe { av_buffer_unref(&raw mut ptr) };
    }
}

#[cfg(target_os = "linux")]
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
            let cloned = av_buffer_ref(self.raw.as_ptr());
            if cloned.is_null() {
                return Err(HwFallback::DecoderOpenFailed {
                    detail: "av_buffer_ref failed for hw_device_ctx".into(),
                });
            }
            let raw = context.as_mut_ptr();
            if !(*raw).hw_device_ctx.is_null() {
                av_buffer_unref(&raw mut (*raw).hw_device_ctx);
            }
            (*raw).hw_device_ctx = cloned;
            (*raw).get_format = Some(vaapi_get_format);
            // A hardware decoder submits work to a single device queue; keeping
            // one codec thread serialises libva surface operations across seeks
            // and keeps extra VA surfaces and thread stacks bounded.
            (*raw).thread_count = 1;
            (*raw).thread_type = ffmpeg_next::ffi::FF_THREAD_SLICE;
        }
        Ok(())
    }
}

#[cfg(not(target_os = "linux"))]
impl HwDevice {
    pub(super) fn open_vaapi(_device: Option<&str>) -> Result<Self, HwFallback> {
        Err(HwFallback::UnsupportedPlatform)
    }

    pub(super) fn attach(&self, _context: &mut codec::Context) -> Result<(), HwFallback> {
        Err(HwFallback::UnsupportedPlatform)
    }
}

/// Whether `codec` advertises VA-API decoding through `hw_device_ctx`.
#[cfg(target_os = "linux")]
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

#[cfg(not(target_os = "linux"))]
pub(super) fn codec_supports_vaapi(_codec: Codec) -> bool {
    false
}

/// Selects `AV_PIX_FMT_VAAPI` when present in `formats`, or the first
/// non-hardware software pixel format otherwise, or `AV_PIX_FMT_NONE` when
/// none is available.
#[cfg(target_os = "linux")]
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
#[cfg(target_os = "linux")]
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

#[cfg(target_os = "linux")]
unsafe extern "C" fn vaapi_get_format(
    _context: *mut AVCodecContext,
    formats: *const AVPixelFormat,
) -> AVPixelFormat {
    // SAFETY: FFmpeg invokes `get_format` with a valid `AV_PIX_FMT_NONE`-
    // terminated list of candidate output pixel formats.
    unsafe { select_from_raw_formats(formats) }
}

/// Whether `frame` holds a VA-API hardware surface.
#[cfg(target_os = "linux")]
pub(super) fn frame_is_vaapi(frame: &frame::Video) -> bool {
    // SAFETY: `frame` wraps an allocated `AVFrame`.
    unsafe { (*frame.as_ptr()).format == AVPixelFormat::AV_PIX_FMT_VAAPI as i32 }
}

#[cfg(not(target_os = "linux"))]
pub(super) fn frame_is_vaapi(_frame: &frame::Video) -> bool {
    false
}

/// Downloads a `AV_PIX_FMT_VAAPI` `src` frame into system-memory `dst`,
/// preserving timestamps, duration, colour properties, side data and metadata.
///
/// Any buffers in `dst` are released first, and released again if any step
/// fails so no buffer or side-data allocation leaks.
#[cfg(target_os = "linux")]
pub(super) fn transfer_vaapi_frame(
    src: &frame::Video,
    dst: &mut frame::Video,
) -> Result<(), HwFallback> {
    // SAFETY: `src` and `dst` are distinct, valid `AVFrame`s owned by their
    // `frame::Video` wrappers. `dst` is unreferenced before transfer so
    // `av_hwframe_transfer_data` allocates fresh system-memory planes, and
    // unreferenced on every error path.
    unsafe {
        let dst_ptr = dst.as_mut_ptr();
        let src_ptr = src.as_ptr();
        av_frame_unref(dst_ptr);

        let transferred = av_hwframe_transfer_data(dst_ptr, src_ptr, 0);
        if transferred < 0 {
            av_frame_unref(dst_ptr);
            return Err(HwFallback::TransferFailed {
                detail: FfError::from(transferred).to_string(),
            });
        }

        let copied = av_frame_copy_props(dst_ptr, src_ptr);
        if copied < 0 {
            av_frame_unref(dst_ptr);
            return Err(HwFallback::TransferFailed {
                detail: FfError::from(copied).to_string(),
            });
        }

        let cropped = av_frame_apply_cropping(dst_ptr, 0);
        if cropped < 0 {
            av_frame_unref(dst_ptr);
            return Err(HwFallback::TransferFailed {
                detail: FfError::from(cropped).to_string(),
            });
        }
    }
    Ok(())
}

#[cfg(not(target_os = "linux"))]
pub(super) fn transfer_vaapi_frame(
    _src: &frame::Video,
    _dst: &mut frame::Video,
) -> Result<(), HwFallback> {
    Err(HwFallback::UnsupportedPlatform)
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use ffmpeg_next::codec::decoder;
    use ffmpeg_next::format::Pixel;

    use super::super::init_library;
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
    fn codec_vaapi_probe_distinguishes_supported_and_software_only_codecs() {
        init_library();
        let rawvideo = decoder::find(codec::Id::RAWVIDEO).expect("rawvideo decoder exists");
        assert!(!codec_supports_vaapi(rawvideo));
        if let Some(ffv1) = decoder::find(codec::Id::FFV1) {
            assert!(!codec_supports_vaapi(ffv1));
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

        // When a default render node is usable on the host, attaching it to a
        // codec context and dropping both leaves no leaked references.
        if let Ok(device) = HwDevice::open_vaapi(None) {
            let mut context = codec::Context::new();
            device.attach(&mut context).expect("attaches hw_device_ctx");
            // Re-attaching unrefs the previous `hw_device_ctx` cleanly.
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
    fn transferring_an_unbacked_vaapi_frame_fails_cleanly_and_clears_destination() {
        init_library();
        let mut fake_hw = frame::Video::empty();
        fake_hw.set_format(Pixel::VAAPI);
        fake_hw.set_width(64);
        fake_hw.set_height(64);
        assert!(frame_is_vaapi(&fake_hw));

        let mut dst = frame::Video::new(Pixel::YUV420P, 32, 32);
        assert!(!frame_is_vaapi(&dst));
        let err = transfer_vaapi_frame(&fake_hw, &mut dst)
            .expect_err("unbacked VA-API frame cannot transfer");
        assert!(matches!(err, HwFallback::TransferFailed { .. }), "{err:?}");
        // SAFETY: `dst` is owned by this test; its prior buffer must have been unreferenced.
        assert!(unsafe { (*dst.as_ptr()).data[0].is_null() });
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
        let dec_id = enc_codec.id();
        let Some(dec_codec) = decoder::find(dec_id) else {
            return;
        };
        if !codec_supports_vaapi(dec_codec) {
            return;
        }

        // Encode a single 128x96 YUV420P keyframe in memory.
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

        // Decode on VA-API and transfer to system memory.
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
        let mut hw_frame = frame::Video::empty();
        if dec.receive_frame(&mut hw_frame).is_err() || !frame_is_vaapi(&hw_frame) {
            return;
        }
        let mut meta = Dictionary::new();
        meta.set("lt-test-key", "vaapi-ok");
        hw_frame.set_metadata(meta);

        let mut sw_frame = frame::Video::empty();
        transfer_vaapi_frame(&hw_frame, &mut sw_frame).expect("VA-API frame transfers cleanly");
        assert!(!frame_is_vaapi(&sw_frame));
        assert_eq!((sw_frame.width(), sw_frame.height()), (128, 96));
        assert_eq!(sw_frame.pts(), Some(42));
        assert_eq!(sw_frame.timestamp(), Some(42));
        assert_eq!(sw_frame.duration(), 3);
        assert_eq!(sw_frame.metadata().get("lt-test-key"), Some("vaapi-ok"));
    }
}
