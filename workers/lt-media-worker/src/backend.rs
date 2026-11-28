use std::fmt;
use std::sync::Arc;

use lt_format_api::ProviderError;
use lt_format_api::stream::{
    BackendKind, ColourInfo, ColourOutput, ColourTarget, MediaDetails, MediaInfo, SeekMode,
    StreamCaps, TrackKind,
};
use lt_source::ByteSource;

use crate::output::Output;

/// How video decoding may use hardware acceleration.
///
/// [`HwPolicy::Software`] is the default so existing callers and confined
/// workers behave deterministically without probing GPU device nodes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum HwPolicy {
    /// Decode on the CPU.
    #[default]
    Software,
    /// Prefer platform hardware decoding (VA-API on Linux), falling back to
    /// CPU software decoding when unavailable or unsupported.
    Auto,
    /// Decode through VA-API, optionally opening a specific DRM render node
    /// such as `"/dev/dri/renderD128"`, and fall back to CPU software decoding
    /// when unavailable or unsupported.
    Vaapi {
        /// Optional DRM render-node path passed to `av_hwdevice_ctx_create`.
        device: Option<String>,
    },
}

/// Why a hardware [`HwPolicy`] fell back to CPU software decoding.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HwFallback {
    /// Hardware video decoding is not implemented on this target OS.
    UnsupportedPlatform,
    /// The stream's codec has no VA-API hardware decoder configuration.
    UnsupportedCodec {
        /// Codec short name reported by FFmpeg.
        codec: String,
    },
    /// The configured device path is empty or contains an interior NUL byte.
    InvalidDevicePath,
    /// Opening the VA-API hardware device context failed.
    DeviceOpenFailed {
        /// Configured render-node path, if one was given.
        device: Option<String>,
        /// Error detail reported by FFmpeg.
        detail: String,
    },
    /// Opening the decoder with a hardware device context failed.
    DecoderOpenFailed {
        /// Error detail reported by FFmpeg.
        detail: String,
    },
    /// Decoder format negotiation did not select `AV_PIX_FMT_VAAPI`.
    FormatRejected,
    /// Hardware decoding failed before producing a picture.
    DecodeFailed {
        /// Error detail reported by FFmpeg.
        detail: String,
    },
    /// Downloading a `AV_PIX_FMT_VAAPI` surface to system memory failed.
    TransferFailed {
        /// Error detail reported by FFmpeg.
        detail: String,
    },
}

impl fmt::Display for HwFallback {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedPlatform => f.write_str("hardware decode unsupported on this OS"),
            Self::UnsupportedCodec { codec } => {
                write!(f, "codec {codec} has no VA-API hardware decoder")
            }
            Self::InvalidDevicePath => f.write_str("invalid VA-API device path"),
            Self::DeviceOpenFailed {
                device: Some(device),
                detail,
            } => write!(f, "VA-API device {device} unavailable: {detail}"),
            Self::DeviceOpenFailed {
                device: None,
                detail,
            } => write!(f, "default VA-API device unavailable: {detail}"),
            Self::DecoderOpenFailed { detail } => {
                write!(f, "VA-API decoder open failed: {detail}")
            }
            Self::FormatRejected => f.write_str("decoder did not negotiate AV_PIX_FMT_VAAPI"),
            Self::DecodeFailed { detail } => write!(f, "VA-API decode failed: {detail}"),
            Self::TransferFailed { detail } => {
                write!(f, "VA-API frame transfer failed: {detail}")
            }
        }
    }
}

impl std::error::Error for HwFallback {}

/// Active video decode path reported by a backend session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HwStatus {
    /// CPU software decoding was requested by [`HwPolicy::Software`].
    Software,
    /// VA-API hardware decoding with system-memory frame download is active.
    Vaapi,
    /// A hardware policy fell back to CPU software decoding.
    SoftwareFallback(HwFallback),
}

impl HwStatus {
    /// Whether frames are being decoded on VA-API hardware.
    #[must_use]
    pub const fn is_hardware(&self) -> bool {
        matches!(self, Self::Vaapi)
    }

    /// The fallback reason when hardware decoding fell back to software.
    #[must_use]
    pub const fn fallback(&self) -> Option<&HwFallback> {
        match self {
            Self::SoftwareFallback(reason) => Some(reason),
            Self::Software | Self::Vaapi => None,
        }
    }
}

/// A media library behind the stream protocol.
///
/// The runtime calls these from its one protocol thread and never blocks on
/// them for long: [`Backend::seek`] and [`Backend::select_track`] record the
/// request and return, and decoding threads the backend owns restart under
/// the new generation. Everything a backend produces goes through [`Output`],
/// which drops what a newer generation made stale.
pub trait Backend: Send {
    /// The library's own version string, reported at hello.
    fn library(&self) -> String;

    /// Opens the container and describes it.
    ///
    /// # Errors
    ///
    /// [`ProviderError::Unsupported`] for a container the library cannot
    /// read, [`ProviderError::Corrupt`] or [`ProviderError::Truncated`] for a
    /// damaged one.
    fn open(
        &mut self,
        source: Arc<dyn ByteSource>,
        name_hint: Option<&str>,
    ) -> Result<MediaInfo, ProviderError>;

    /// Starts decoding into `output` within the bound frame box. Decoding
    /// runs ahead only as far as `output` has free slots and ring space.
    ///
    /// # Errors
    ///
    /// Whatever stops the pipeline from starting.
    fn bind(&mut self, caps: &StreamCaps, output: Output) -> Result<(), ProviderError>;

    /// Playback is wanted. Backends that run their own clock start it here;
    /// the others ignore it, because the host's consumption already paces
    /// them.
    fn play(&mut self);

    /// Playback is paused; see [`Backend::play`].
    fn pause(&mut self);

    /// Restarts at `pts_us`; the output's generation is already `generation`.
    ///
    /// # Errors
    ///
    /// [`ProviderError::Unsupported`] when the source cannot seek.
    fn seek(&mut self, generation: u32, pts_us: i64, mode: SeekMode) -> Result<(), ProviderError>;

    /// Changes speed; `milli` is within
    /// [`MIN_RATE_MILLI`](lt_format_api::stream::MIN_RATE_MILLI)`..=`[`MAX_RATE_MILLI`](lt_format_api::stream::MAX_RATE_MILLI).
    /// Audio decoded after the next restart plays at the new rate.
    ///
    /// # Errors
    ///
    /// [`ProviderError::Unsupported`] when the backend cannot change speed.
    fn set_rate(&mut self, milli: u32) -> Result<(), ProviderError>;

    /// Whether the backend still works once the process is confined: it
    /// reads only descriptors it is given and loads nothing from disk after
    /// the hello. Backends with plugin registries cannot promise that.
    fn confinable(&self) -> bool {
        false
    }

    /// What `Describe` reports about the open media.
    ///
    /// # Errors
    ///
    /// [`ProviderError::Unsupported`] when the backend cannot say.
    fn details(&self) -> Result<MediaDetails, ProviderError> {
        Err(ProviderError::Unsupported)
    }

    /// Chooses what the pixels mean, before `bind`.
    ///
    /// # Errors
    ///
    /// [`ProviderError::Unsupported`] for a target the backend cannot
    /// produce; without colour management of its own a backend makes sRGB.
    fn set_colour(&mut self, target: ColourTarget) -> Result<ColourOutput, ProviderError> {
        match target {
            ColourTarget::Srgb(_) => Ok(ColourOutput {
                colour: ColourInfo::SRGB,
                tone_map: None,
            }),
            ColourTarget::Source => Err(ProviderError::Unsupported),
        }
    }

    /// Selects a track, or `None` to turn a kind off, then restarts at
    /// `pts_us` like a seek.
    ///
    /// # Errors
    ///
    /// [`ProviderError::Unsupported`] for a track the container lacks.
    fn select_track(
        &mut self,
        generation: u32,
        kind: TrackKind,
        id: Option<u32>,
        pts_us: i64,
    ) -> Result<(), ProviderError>;
}

/// Builds the backend for `kind` with the default [`HwPolicy::Software`].
///
/// # Errors
///
/// [`ProviderError::DependencyMissing`] when this build lacks the backend.
pub fn backend_for(kind: BackendKind) -> Result<Box<dyn Backend>, ProviderError> {
    backend_for_hw(kind, HwPolicy::default())
}

/// Builds the backend for `kind` configured with `hw`.
///
/// Backends without a `HwPolicy` seam ignore `hw`.
///
/// # Errors
///
/// [`ProviderError::DependencyMissing`] when this build lacks the backend.
pub fn backend_for_hw(kind: BackendKind, hw: HwPolicy) -> Result<Box<dyn Backend>, ProviderError> {
    #[cfg(not(feature = "ffmpeg"))]
    let _ = &hw;
    match kind {
        BackendKind::Synthetic => Ok(Box::new(crate::synthetic::Synthetic::default())),
        #[cfg(feature = "ffmpeg")]
        BackendKind::Ffmpeg => Ok(Box::new(crate::ffmpeg::Ffmpeg::new(hw))),
        #[cfg(feature = "gstreamer")]
        BackendKind::Gstreamer => Ok(Box::new(crate::gstreamer::Gstreamer::default())),
        #[cfg(feature = "mpv")]
        BackendKind::Mpv => Ok(Box::new(crate::mpv::Mpv::default())),
        #[allow(unreachable_patterns)]
        other => Err(ProviderError::DependencyMissing(format!(
            "this worker was built without the {other:?} backend"
        ))),
    }
}

/// Keeps at most `max_fps` frames per second out of a faster source, so a
/// backend can skip conversion work for frames the host would drop.
#[derive(Clone, Copy, Debug)]
pub struct FpsCap {
    min_gap_us: i64,
    last_us: Option<i64>,
}

impl FpsCap {
    /// A cap at `max_fps`; 0 admits every frame.
    #[must_use]
    pub fn new(max_fps: u32) -> Self {
        Self {
            min_gap_us: if max_fps == 0 {
                0
            } else {
                // Slack of 5% so 60 fps content under a 60 fps cap is not
                // thinned by timestamp rounding.
                950_000 / i64::from(max_fps)
            },
            last_us: None,
        }
    }

    /// Forget the last admitted frame, after a seek.
    pub const fn reset(&mut self) {
        self.last_us = None;
    }

    /// Whether the frame at `pts_us` is kept.
    pub fn admit(&mut self, pts_us: i64) -> bool {
        if self
            .last_us
            .is_some_and(|last| pts_us >= last && pts_us.saturating_sub(last) < self.min_gap_us)
        {
            return false;
        }
        self.last_us = Some(pts_us);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_cap_admits_timestamps_far_apart_without_overflowing() {
        for (first, second) in [(-10, i64::MAX), (i64::MIN, i64::MAX)] {
            let mut cap = FpsCap::new(30);
            assert!(cap.admit(first));
            assert!(cap.admit(second), "{first} then {second}");
            // A frame just after the far one is still held back.
            assert!(!cap.admit(i64::MAX), "{second} again");
        }
    }

    #[test]
    fn a_60_fps_source_under_a_30_fps_cap_keeps_every_other_frame() {
        let mut cap = FpsCap::new(30);
        let kept: Vec<i64> = (0..8)
            .map(|n| n * 16_667)
            .filter(|pts| cap.admit(*pts))
            .collect();
        assert_eq!(kept, vec![0, 33_334, 66_668, 100_002]);
    }

    #[test]
    fn a_source_at_the_cap_is_not_thinned_and_zero_means_no_cap() {
        let mut cap = FpsCap::new(30);
        assert!((0..30).map(|n| n * 33_333).all(|pts| cap.admit(pts)));
        let mut none = FpsCap::new(0);
        assert!((0..30).all(|n| none.admit(n)));
    }

    #[test]
    fn a_seek_resets_the_cap_and_time_going_backwards_is_admitted() {
        let mut cap = FpsCap::new(10);
        assert!(cap.admit(1_000_000));
        assert!(!cap.admit(1_010_000));
        assert!(cap.admit(500_000));
        cap.reset();
        assert!(cap.admit(500_001));
    }

    #[test]
    fn a_backend_without_colour_management_makes_srgb_and_reports_no_details() {
        let mut backend: Box<dyn Backend> = Box::new(Plain);
        assert!(backend.library().is_empty());
        assert!(backend.open(Arc::new(Vec::new()), None).is_err());
        backend.play();
        backend.pause();
        assert!(backend.seek(1, 0, SeekMode::Exact).is_err());
        assert!(backend.set_rate(1000).is_err());
        assert!(backend.select_track(2, TrackKind::Audio, None, 0).is_err());
        assert!(!backend.confinable());
        assert_eq!(backend.details(), Err(ProviderError::Unsupported));
        assert_eq!(
            backend.set_colour(ColourTarget::default()),
            Ok(ColourOutput {
                colour: ColourInfo::SRGB,
                tone_map: None,
            })
        );
        assert_eq!(
            backend.set_colour(ColourTarget::Source),
            Err(ProviderError::Unsupported)
        );
    }

    /// A backend that keeps every default.
    struct Plain;

    impl Backend for Plain {
        fn library(&self) -> String {
            String::new()
        }

        fn open(
            &mut self,
            _source: Arc<dyn ByteSource>,
            _name_hint: Option<&str>,
        ) -> Result<MediaInfo, ProviderError> {
            Err(ProviderError::Unsupported)
        }

        fn bind(&mut self, _caps: &StreamCaps, _output: Output) -> Result<(), ProviderError> {
            Err(ProviderError::Unsupported)
        }

        fn play(&mut self) {}

        fn pause(&mut self) {}

        fn seek(&mut self, _: u32, _: i64, _: SeekMode) -> Result<(), ProviderError> {
            Err(ProviderError::Unsupported)
        }

        fn set_rate(&mut self, _milli: u32) -> Result<(), ProviderError> {
            Err(ProviderError::Unsupported)
        }

        fn select_track(
            &mut self,
            _: u32,
            _: TrackKind,
            _: Option<u32>,
            _: i64,
        ) -> Result<(), ProviderError> {
            Err(ProviderError::Unsupported)
        }
    }

    #[test]
    fn missing_backends_are_named() {
        assert!(backend_for(BackendKind::Synthetic).is_ok());
        assert!(backend_for_hw(BackendKind::Synthetic, HwPolicy::Auto).is_ok());
        #[cfg(not(feature = "mpv"))]
        {
            let missing = backend_for(BackendKind::Mpv).err().unwrap();
            assert!(
                matches!(missing, ProviderError::DependencyMissing(text) if text.contains("Mpv"))
            );
        }
    }

    #[test]
    fn hardware_status_and_fallback_reasons_describe_themselves() {
        assert_eq!(HwPolicy::default(), HwPolicy::Software);
        assert!(!HwStatus::Software.is_hardware());
        assert_eq!(HwStatus::Software.fallback(), None);
        assert!(HwStatus::Vaapi.is_hardware());
        assert_eq!(HwStatus::Vaapi.fallback(), None);

        let reasons = [
            HwFallback::UnsupportedPlatform,
            HwFallback::UnsupportedCodec {
                codec: "ffv1".into(),
            },
            HwFallback::InvalidDevicePath,
            HwFallback::DeviceOpenFailed {
                device: Some("/dev/dri/renderD999".into()),
                detail: "no such file".into(),
            },
            HwFallback::DeviceOpenFailed {
                device: None,
                detail: "permission denied".into(),
            },
            HwFallback::DecoderOpenFailed {
                detail: "invalid".into(),
            },
            HwFallback::FormatRejected,
            HwFallback::DecodeFailed {
                detail: "bad slice".into(),
            },
            HwFallback::TransferFailed {
                detail: "io error".into(),
            },
        ];
        for reason in reasons {
            let text = reason.to_string();
            assert!(!text.is_empty());
            let status = HwStatus::SoftwareFallback(reason.clone());
            assert!(!status.is_hardware());
            assert_eq!(status.fallback(), Some(&reason));
        }
    }
}
