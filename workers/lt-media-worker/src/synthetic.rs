//! A backend with no media library: it draws the conformance picture and
//! plays a tone, as fast as the host's slots and ring allow.
//!
//! The "file" it opens is a line of `key=value` words (`size=1920x1080
//! fps=30 duration=10 audio=48000x2`). It exists to test the protocol, the
//! host's clock and scheduler, and the cost of the shared-memory path itself
//! without a codec.
//!
//! A playback rate is honoured the cheap way: the tone is resampled rather
//! than time-stretched, but every chunk is labelled with the media time it
//! covers, which is what the host's clock follows.

use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;

use lt_format_api::ProviderError;
use lt_format_api::stream::{
    ColourInfo, FrameMeta, MediaDetails, MediaInfo, Orientation, SeekMode, StreamCaps, TrackInfo,
    TrackKind, VideoDetails, pattern,
};
use lt_source::ByteSource;

use crate::backend::Backend;
use crate::output::{Cancelled, Output};

/// What the synthetic "file" asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Spec {
    /// Picture width.
    pub width: u32,
    /// Picture height.
    pub height: u32,
    /// Frames per second.
    pub fps: u32,
    /// Seconds of media.
    pub duration_s: u32,
    /// Sample rate and channels of the tone, if any.
    pub audio: Option<(u32, u16)>,
}

impl Spec {
    /// Parses `size=WxH fps=N duration=S audio=RATExCH` words; `audio` is
    /// optional and the others are required.
    ///
    /// # Errors
    ///
    /// [`ProviderError::Corrupt`] naming the bad or missing key.
    pub fn parse(text: &str) -> Result<Self, ProviderError> {
        let bad = |what: &str| ProviderError::Corrupt(format!("synthetic spec: {what}"));
        let pair = |value: &str| -> Option<(u32, u32)> {
            let (a, b) = value.split_once('x')?;
            Some((a.parse().ok()?, b.parse().ok()?))
        };
        let (mut size, mut fps, mut duration, mut audio) = (None, None, None, None);
        for word in text.split_whitespace() {
            let (key, value) = word.split_once('=').ok_or_else(|| bad(word))?;
            match key {
                "size" => size = Some(pair(value).ok_or_else(|| bad(word))?),
                "fps" => fps = Some(value.parse::<u32>().map_err(|_| bad(word))?),
                "duration" => duration = Some(value.parse::<u32>().map_err(|_| bad(word))?),
                "audio" => {
                    let (rate, channels) = pair(value).ok_or_else(|| bad(word))?;
                    audio = Some((rate, u16::try_from(channels).map_err(|_| bad(word))?));
                }
                _ => return Err(bad(word)),
            }
        }
        let ((width, height), fps, duration_s) = (
            size.ok_or_else(|| bad("size missing"))?,
            fps.filter(|fps| *fps > 0)
                .ok_or_else(|| bad("fps missing"))?,
            duration
                .filter(|seconds| *seconds > 0)
                .ok_or_else(|| bad("duration missing"))?,
        );
        if width == 0 || height == 0 {
            return Err(bad("empty size"));
        }
        if audio.is_some_and(|(rate, channels)| rate == 0 || channels == 0) {
            return Err(bad("empty audio"));
        }
        Ok(Self {
            width,
            height,
            fps,
            duration_s,
            audio,
        })
    }

    fn frames(&self) -> u64 {
        u64::from(self.fps) * u64::from(self.duration_s)
    }

    /// Media time of frame `index`.
    #[must_use]
    pub fn pts_us(&self, index: u64) -> i64 {
        i64::try_from(index * 1_000_000 / u64::from(self.fps)).unwrap_or(i64::MAX)
    }

    /// The frame that covers `pts_us`.
    #[must_use]
    pub fn frame_at(&self, pts_us: i64) -> u64 {
        u64::try_from(pts_us.max(0)).unwrap_or(0) * u64::from(self.fps) / 1_000_000
    }
}

/// What the decoding threads should be doing now.
#[derive(Clone, Copy, Debug)]
struct Control {
    generation: u32,
    start_us: i64,
    stop: bool,
    /// Playback rate times 1000 for this generation.
    milli: u32,
}

#[derive(Debug)]
struct Shared {
    control: Mutex<Control>,
    changed: Condvar,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Control> {
        self.control.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Blocks until the control differs from `seen`, then returns it.
    fn next(&self, seen: u32) -> Option<Control> {
        let mut control = self.lock();
        while control.generation == seen && !control.stop {
            control = self
                .changed
                .wait(control)
                .unwrap_or_else(PoisonError::into_inner);
        }
        (!control.stop).then_some(*control)
    }
}

/// The synthetic backend.
pub struct Synthetic {
    spec: Option<Spec>,
    shared: Option<Arc<Shared>>,
    threads: Vec<JoinHandle<()>>,
    /// Playback rate times 1000, applied from the next restart.
    rate: u32,
}

impl Default for Synthetic {
    fn default() -> Self {
        Self {
            spec: None,
            shared: None,
            threads: Vec::new(),
            rate: 1000,
        }
    }
}

impl Drop for Synthetic {
    fn drop(&mut self) {
        if let Some(shared) = &self.shared {
            shared.lock().stop = true;
            shared.changed.notify_all();
        }
        for thread in self.threads.drain(..) {
            // A decoder thread that panicked already reported through the
            // closed connection; there is nothing left to do with it.
            let _ = thread.join();
        }
    }
}

fn video(spec: Spec, output: &Output, shared: &Shared, box_w: u32, box_h: u32) {
    let stride = output.layout().row_stride() as usize;
    let mut seen = u32::MAX;
    while let Some(control) = shared.next(seen) {
        seen = control.generation;
        let mut index = spec.frame_at(control.start_us);
        while index < spec.frames() {
            let Ok(slot) = output.acquire_slot(control.generation) else {
                break;
            };
            let flash = index.is_multiple_of(u64::from(spec.fps));
            let counter = u32::try_from(index).unwrap_or(u32::MAX);
            output.write_slot(slot, |bytes| {
                pattern::draw(bytes, stride, box_w, box_h, counter, flash);
            });
            output.count(1, 0);
            let delivered = output.frame_ready(FrameMeta {
                generation: control.generation,
                slot,
                pts_us: spec.pts_us(index),
                duration_us: spec.pts_us(index + 1) - spec.pts_us(index),
                width: box_w,
                height: box_h,
            });
            if !delivered {
                break;
            }
            index += 1;
        }
        if index >= spec.frames() {
            output.ended(control.generation);
        }
    }
}

/// A sample in `-1.0..=1.0` as 16-bit PCM.
// The value is clamped into range first, so the cast cannot truncate.
#[allow(clippy::cast_possible_truncation)]
fn sample_from(value: f64) -> i16 {
    (value.clamp(-1.0, 1.0) * f64::from(i16::MAX)).round() as i16
}

/// Ten milliseconds of a 440 Hz tone with a 5 ms 2 kHz click at the start of
/// every second, which the A/V measurements look for.
fn tone(rate: u32, channels: u16, start_frame: u64, frames: usize) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(frames * usize::from(channels) * 2);
    let click_frames = u64::from(rate) / 200;
    for n in 0..frames as u64 {
        let at = start_frame + n;
        let phase = (at % u64::from(rate)) as f64 / f64::from(rate);
        let click = at % u64::from(rate) < click_frames;
        let value = if click {
            (phase * 2000.0 * std::f64::consts::TAU).sin() * 0.9
        } else {
            (phase * 440.0 * std::f64::consts::TAU).sin() * 0.2
        };
        let sample = sample_from(value).to_le_bytes();
        for _ in 0..channels {
            bytes.extend_from_slice(&sample);
        }
    }
    bytes
}

fn audio(spec: Spec, rate: u32, channels: u16, output: &Output, shared: &Shared) {
    let chunk = (rate / 100) as usize;
    let mut seen = u32::MAX;
    while let Some(control) = shared.next(seen) {
        seen = control.generation;
        let mut frame =
            u64::try_from(control.start_us.max(0)).unwrap_or(0) * u64::from(rate) / 1_000_000;
        let total = u64::from(spec.duration_s) * u64::from(rate);
        // Media sample frames one chunk of output covers at this rate.
        let step = (chunk as u64 * u64::from(control.milli) / 1000).max(1);
        while frame + step <= total {
            let pts = i64::try_from(frame * 1_000_000 / u64::from(rate)).unwrap_or(i64::MAX);
            let pcm = tone(rate, channels, frame, chunk);
            if let Err(Cancelled) = output.write_audio(control.generation, pts, &pcm) {
                break;
            }
            frame += step;
        }
    }
}

impl Backend for Synthetic {
    fn library(&self) -> String {
        "synthetic".into()
    }

    fn open(
        &mut self,
        source: Arc<dyn ByteSource>,
        _name_hint: Option<&str>,
    ) -> Result<MediaInfo, ProviderError> {
        let mut text = vec![0; 1024];
        let read = source
            .read_at(0, &mut text)
            .map_err(|error| ProviderError::Corrupt(error.to_string()))?;
        text.truncate(read);
        let text = std::str::from_utf8(&text)
            .map_err(|_| ProviderError::Unsupported)?
            .trim();
        let spec = Spec::parse(text)?;
        let mut tracks = vec![TrackInfo {
            kind: TrackKind::Video,
            id: 0,
            codec: "synthetic-bgra".into(),
            language: None,
            title: None,
            default: true,
        }];
        if spec.audio.is_some() {
            tracks.push(TrackInfo {
                kind: TrackKind::Audio,
                id: 1,
                codec: "synthetic-s16".into(),
                language: Some("und".into()),
                title: None,
                default: true,
            });
        }
        self.spec = Some(spec);
        Ok(MediaInfo {
            container: "synthetic".into(),
            duration_us: Some(i64::from(spec.duration_s) * 1_000_000),
            width: spec.width,
            height: spec.height,
            frame_rate_milli: spec.fps * 1000,
            seekable: true,
            tracks,
        })
    }

    fn bind(&mut self, caps: &StreamCaps, output: Output) -> Result<(), ProviderError> {
        let spec = self.spec.ok_or(ProviderError::SessionExpired)?;
        let layout = *output.layout();
        let box_w = spec.width.min(layout.max_width());
        let box_h = spec.height.min(layout.max_height());
        let shared = Arc::new(Shared {
            control: Mutex::new(Control {
                generation: 0,
                start_us: 0,
                stop: false,
                milli: self.rate,
            }),
            changed: Condvar::new(),
        });
        let video_output = output.clone();
        let video_shared = Arc::clone(&shared);
        self.threads.push(std::thread::spawn(move || {
            video(spec, &video_output, &video_shared, box_w, box_h);
        }));
        if let (Some((rate, channels)), Some(_)) = (spec.audio, caps.audio) {
            let audio_shared = Arc::clone(&shared);
            self.threads.push(std::thread::spawn(move || {
                audio(spec, rate, channels, &output, &audio_shared);
            }));
        }
        self.shared = Some(shared);
        Ok(())
    }

    fn play(&mut self) {}

    fn pause(&mut self) {}

    fn seek(&mut self, generation: u32, pts_us: i64, _mode: SeekMode) -> Result<(), ProviderError> {
        let shared = self.shared.as_ref().ok_or(ProviderError::SessionExpired)?;
        let mut control = shared.lock();
        control.generation = generation;
        control.start_us = pts_us;
        control.milli = self.rate;
        shared.changed.notify_all();
        Ok(())
    }

    fn set_rate(&mut self, milli: u32) -> Result<(), ProviderError> {
        self.rate = milli;
        Ok(())
    }

    fn confinable(&self) -> bool {
        true
    }

    fn details(&self) -> Result<MediaDetails, ProviderError> {
        let spec = self.spec.ok_or(ProviderError::SessionExpired)?;
        Ok(MediaDetails {
            video: Some(VideoDetails {
                track: 0,
                coded_width: spec.width,
                coded_height: spec.height,
                sample_aspect: (1, 1),
                orientation: Orientation::UPRIGHT,
                display_width: spec.width,
                display_height: spec.height,
                colour: ColourInfo::SRGB,
                hdr: None,
            }),
            subtitles: Vec::new(),
        })
    }

    fn select_track(
        &mut self,
        generation: u32,
        _kind: TrackKind,
        _id: Option<u32>,
        pts_us: i64,
    ) -> Result<(), ProviderError> {
        self.seek(generation, pts_us, SeekMode::Exact)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn specs_parse_and_name_what_is_wrong() {
        let spec = Spec::parse("size=1920x1080 fps=30 duration=10 audio=48000x2").unwrap();
        assert_eq!((spec.width, spec.height, spec.fps), (1920, 1080, 30));
        assert_eq!(spec.audio, Some((48_000, 2)));
        assert_eq!(spec.pts_us(30), 1_000_000);
        assert_eq!(spec.frame_at(1_033_333), 30);
        assert_eq!(spec.frame_at(-5), 0);
        assert!(
            Spec::parse("size=2x2 fps=1 duration=1")
                .unwrap()
                .audio
                .is_none()
        );
        for bad in [
            "size=2x2 fps=30",
            "fps=30 duration=1",
            "size=0x2 fps=30 duration=1",
            "size=2x2 fps=0 duration=1",
            "size=2x2 fps=30 duration=1 audio=0x2",
            "size=2x2 fps=30 duration=1 audio=48000x70000",
            "size=2x2 fps=30 duration=1 colour=red",
            "size=axb fps=30 duration=1",
            "nonsense",
        ] {
            assert!(
                matches!(Spec::parse(bad), Err(ProviderError::Corrupt(_))),
                "{bad}"
            );
        }
    }

    #[test]
    fn the_tone_has_a_click_at_every_second_boundary() {
        let rate = 48_000_u32;
        let loud = |start: u64| -> i16 {
            let bytes = tone(rate, 2, start, 100);
            bytes
                .as_chunks::<4>()
                .0
                .iter()
                .map(|f| i16::from_le_bytes([f[0], f[1]]).abs())
                .max()
                .unwrap()
        };
        assert!(loud(0) > 20_000);
        assert!(loud(u64::from(rate)) > 20_000);
        assert!(loud(u64::from(rate) / 2) < 8_000);
        assert_eq!(tone(rate, 2, 0, 480).len(), 480 * 4);
    }
}
