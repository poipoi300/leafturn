use std::sync::Arc;

use lt_format_api::ProviderError;
use lt_format_api::stream::{BackendKind, MediaInfo, SeekMode, StreamCaps, TrackKind};
use lt_source::ByteSource;

use crate::output::Output;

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

    /// Changes speed; `milli` is in `500..=2000`.
    ///
    /// # Errors
    ///
    /// [`ProviderError::Unsupported`] when the backend cannot change speed.
    fn set_rate(&mut self, milli: u32) -> Result<(), ProviderError>;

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

/// Builds the backend for `kind`.
///
/// # Errors
///
/// [`ProviderError::DependencyMissing`] when this build lacks the backend.
pub fn backend_for(kind: BackendKind) -> Result<Box<dyn Backend>, ProviderError> {
    match kind {
        BackendKind::Synthetic => Ok(Box::new(crate::synthetic::Synthetic::default())),
        #[cfg(feature = "ffmpeg")]
        BackendKind::Ffmpeg => Ok(Box::new(crate::ffmpeg::Ffmpeg::default())),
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
            .is_some_and(|last| pts_us >= last && pts_us - last < self.min_gap_us)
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
    fn missing_backends_are_named() {
        assert!(backend_for(BackendKind::Synthetic).is_ok());
        #[cfg(not(feature = "mpv"))]
        {
            let missing = backend_for(BackendKind::Mpv).err().unwrap();
            assert!(
                matches!(missing, ProviderError::DependencyMissing(text) if text.contains("Mpv"))
            );
        }
    }
}
