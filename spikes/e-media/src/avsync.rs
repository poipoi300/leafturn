//! Audio/video sync measured at the boundaries the host can observe.
//!
//! The clips carry a white flash every `fps` frames and a loud 2 kHz click at
//! every second boundary. The probe logs when each flash frame was handed to
//! the compositor; this module records the sink's monitor source, finds when
//! each click was heard, and compares the two on `CLOCK_MONOTONIC`. The
//! offset is picture minus sound: positive means the picture came later. It
//! excludes the display's own latency (a frame or two after the hand-over),
//! which this setup cannot see.

use std::io::{self, Write};
use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::json;

use crate::stats::Summary;

/// Finds click onsets in interleaved stereo `s16` audio.
#[derive(Clone, Debug)]
pub struct ClickDetector {
    rate: u32,
    threshold: i16,
    /// Frames left before another onset may be reported.
    cooldown: u64,
}

impl ClickDetector {
    /// Quiet between clicks: a click's burst lasts 5 ms, so onsets closer
    /// than this are one click.
    const REFRACTORY_S: f64 = 0.3;

    /// A detector for `rate` frames per second that fires above `threshold`
    /// (the tone is at a fifth of full scale, the click at 0.9).
    #[must_use]
    pub const fn new(rate: u32, threshold: i16) -> Self {
        Self {
            rate,
            threshold,
            cooldown: 0,
        }
    }

    /// Feeds one chunk whose last frame was captured at `end_ns`, and returns
    /// the capture time of each onset in it.
    pub fn feed(&mut self, pcm: &[u8], end_ns: u64) -> Vec<u64> {
        let frames = pcm.len() / 4;
        let mut onsets = Vec::new();
        for (index, frame) in pcm.as_chunks::<4>().0.iter().enumerate() {
            if self.cooldown > 0 {
                self.cooldown -= 1;
                continue;
            }
            let left = i16::from_le_bytes([frame[0], frame[1]]);
            if left.unsigned_abs() > self.threshold.unsigned_abs() {
                let behind = (frames - 1 - index) as u64 * 1_000_000_000 / u64::from(self.rate);
                onsets.push(end_ns.saturating_sub(behind));
                // The cast is of a small positive product.
                #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                {
                    self.cooldown = (f64::from(self.rate) * Self::REFRACTORY_S) as u64;
                }
            }
        }
        onsets
    }
}

/// A flash matched with the click of its second.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pair {
    /// When the flash frame was handed to the compositor.
    pub flash_ns: u64,
    /// When its click was heard.
    pub click_ns: u64,
    /// Picture minus sound, in milliseconds.
    pub offset_ms: f64,
}

/// Matches each flash with the nearest click within `window_ns`; the second
/// value counts flashes with no click that near.
#[must_use]
pub fn match_flashes(flash_ns: &[u64], click_ns: &[u64], window_ns: u64) -> (Vec<Pair>, usize) {
    let mut pairs = Vec::new();
    let mut unmatched = 0;
    for &flash in flash_ns {
        let nearest = click_ns
            .iter()
            .copied()
            .min_by_key(|click| click.abs_diff(flash))
            .filter(|click| click.abs_diff(flash) <= window_ns);
        match nearest {
            Some(click) => pairs.push(Pair {
                flash_ns: flash,
                click_ns: click,
                offset_ms: (flash as f64 - click as f64) / 1e6,
            }),
            None => unmatched += 1,
        }
    }
    (pairs, unmatched)
}

/// The sync gate's numbers: how many flashes matched and the spread of |offset|.
#[must_use]
pub fn summarize(pairs: &[Pair], unmatched: usize) -> serde_json::Value {
    let absolute: Vec<f64> = pairs.iter().map(|pair| pair.offset_ms.abs()).collect();
    let signed: Vec<f64> = pairs.iter().map(|pair| pair.offset_ms).collect();
    json!({
        "matched": pairs.len(),
        "unmatched": unmatched,
        "abs_offset_ms": Summary::of(absolute).json(),
        "offset_ms": Summary::of(signed).json(),
    })
}

/// Where audio is captured from.
pub trait Capture {
    /// Fills `buf` with interleaved stereo `s16le`, blocking until it is full.
    ///
    /// # Errors
    ///
    /// The device failed.
    fn read(&mut self, buf: &mut [u8]) -> io::Result<()>;

    /// How long ago the last sample read was captured.
    ///
    /// # Errors
    ///
    /// The device failed.
    fn latency_ns(&mut self) -> io::Result<u64>;
}

/// Records click onsets from `capture` until `stop` is set, writing one JSON
/// line per onset and flushing every two seconds of audio; returns how many
/// were found. `now_ns` is `CLOCK_MONOTONIC`.
///
/// # Errors
///
/// Failures of the capture or the writer.
pub fn record_clicks(
    capture: &mut dyn Capture,
    rate: u32,
    mut now_ns: impl FnMut() -> u64,
    out: &mut dyn Write,
    stop: &AtomicBool,
) -> io::Result<u64> {
    let mut detector = ClickDetector::new(rate, 16_000);
    let mut buf = vec![0_u8; (rate / 100) as usize * 4];
    let (mut found, mut since_flush) = (0, 0_u32);
    while !stop.load(Ordering::Acquire) {
        capture.read(&mut buf)?;
        let end = now_ns().saturating_sub(capture.latency_ns()?);
        for onset in detector.feed(&buf, end) {
            writeln!(out, "{}", json!({"click_ns": onset}))?;
            found += 1;
        }
        since_flush += 1;
        if since_flush >= 200 {
            since_flush = 0;
            out.flush()?;
        }
    }
    out.flush()?;
    Ok(found)
}

/// The monitor source of a PulseAudio sink.
pub mod pulse {
    use std::io;

    use libpulse_binding::def::BufferAttr;
    use libpulse_binding::sample::{Format, Spec};
    use libpulse_binding::stream::Direction;
    use libpulse_simple_binding::Simple;

    use super::Capture;

    /// A record stream on one named source.
    pub struct PulseCapture(Simple);

    impl PulseCapture {
        /// Opens `source` (for a null sink `agent-test`, `agent-test.monitor`)
        /// as 48 kHz stereo with a 10 ms fragment.
        ///
        /// # Errors
        ///
        /// The server's error.
        pub fn open(source: &str) -> io::Result<Self> {
            Self::open_on(None, source)
        }

        /// Opens `source` against `server` (or the default server when `None`)
        /// as 48 kHz stereo with a 10 ms fragment.
        ///
        /// # Errors
        ///
        /// `InvalidInput` when `source` or `server` is empty, and the server's
        /// error otherwise.
        pub fn open_on(server: Option<&str>, source: &str) -> io::Result<Self> {
            if source.is_empty() || server == Some("") {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "capture needs a named source and non-empty server",
                ));
            }
            let spec = Spec {
                format: Format::S16le,
                channels: 2,
                rate: 48_000,
            };
            let attr = BufferAttr {
                maxlength: u32::MAX,
                tlength: u32::MAX,
                prebuf: u32::MAX,
                minreq: u32::MAX,
                fragsize: 48_000 / 100 * 4,
            };
            Simple::new(
                server,
                "leafturn avsync",
                Direction::Record,
                Some(source),
                "monitor",
                &spec,
                None,
                Some(&attr),
            )
            .map(Self)
            .map_err(|error| io::Error::other(format!("{error}")))
        }
    }

    impl Capture for PulseCapture {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<()> {
            self.0
                .read(buf)
                .map_err(|error| io::Error::other(format!("{error}")))
        }

        fn latency_ns(&mut self) -> io::Result<u64> {
            let latency = self
                .0
                .get_latency()
                .map_err(|error| io::Error::other(format!("{error}")))?;
            Ok(latency.0 * 1000)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: u32 = 48_000;

    fn quiet(frames: usize) -> Vec<u8> {
        vec![0; frames * 4]
    }

    fn with_click_at(frames: usize, at: usize) -> Vec<u8> {
        let mut pcm = quiet(frames);
        for frame in at..(at + 240).min(frames) {
            pcm[frame * 4..frame * 4 + 2].copy_from_slice(&29_000_i16.to_le_bytes());
        }
        pcm
    }

    #[test]
    fn a_click_is_timed_from_the_end_of_its_chunk_and_found_once() {
        let mut detector = ClickDetector::new(RATE, 16_000);
        // 480 frames (10 ms) ending at t = 1 s, with the click 100 frames in.
        let onsets = detector.feed(&with_click_at(480, 100), 1_000_000_000);
        let expected = 1_000_000_000 - (479 - 100) * 1_000_000_000 / u64::from(RATE);
        assert_eq!(onsets, vec![expected]);
        // The rest of the burst, in the next chunk, is the same click.
        assert!(
            detector
                .feed(&with_click_at(480, 0), 1_010_000_000)
                .is_empty()
        );
        assert!(detector.feed(&quiet(480), 1_020_000_000).is_empty());
    }

    #[test]
    fn a_second_click_after_the_quiet_period_is_found_again() {
        let mut detector = ClickDetector::new(RATE, 16_000);
        assert_eq!(detector.feed(&with_click_at(480, 0), 10_000_000).len(), 1);
        for step in 0..99 {
            assert!(
                detector
                    .feed(&quiet(480), 20_000_000 + step * 10_000_000)
                    .is_empty()
            );
        }
        assert_eq!(
            detector.feed(&with_click_at(480, 0), 1_010_000_000).len(),
            1
        );
    }

    #[test]
    fn flashes_match_the_nearest_click_and_far_ones_are_counted() {
        let flashes = [1_000_000_000, 2_050_000_000, 3_000_000_000, 9_000_000_000];
        let clicks = [1_020_000_000, 2_000_000_000, 3_000_000_000];
        let (pairs, unmatched) = match_flashes(&flashes, &clicks, 400_000_000);
        assert_eq!(unmatched, 1);
        assert_eq!(pairs.len(), 3);
        assert!((pairs[0].offset_ms - -20.0).abs() < 1e-6);
        assert!((pairs[1].offset_ms - 50.0).abs() < 1e-6);
        assert_eq!(pairs[2].offset_ms, 0.0);
        let summary = summarize(&pairs, unmatched);
        assert_eq!(summary["matched"], 3);
        assert_eq!(summary["unmatched"], 1);
        assert_eq!(summary["abs_offset_ms"]["max"], 50.0);
        assert_eq!(summary["offset_ms"]["p50"], 0.0);
    }

    struct Scripted {
        chunks: Vec<Vec<u8>>,
        index: usize,
        stop: std::sync::Arc<AtomicBool>,
    }

    impl Capture for Scripted {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<()> {
            buf.copy_from_slice(&self.chunks[self.index]);
            self.index += 1;
            if self.index == self.chunks.len() {
                self.stop.store(true, Ordering::Release);
            }
            Ok(())
        }

        fn latency_ns(&mut self) -> io::Result<u64> {
            Ok(5_000_000)
        }
    }

    #[test]
    fn recording_writes_each_onset_with_the_capture_latency_removed() {
        let stop = std::sync::Arc::new(AtomicBool::new(false));
        let mut chunks = vec![quiet(480); 3];
        chunks.push(with_click_at(480, 0));
        chunks.extend(vec![quiet(480); 2]);
        let mut capture = Scripted {
            chunks,
            index: 0,
            stop: stop.clone(),
        };
        let mut clock = 0_u64;
        let mut out = Vec::new();
        let found = record_clicks(
            &mut capture,
            RATE,
            || {
                clock += 10_000_000;
                clock
            },
            &mut out,
            &stop,
        )
        .unwrap();
        assert_eq!(found, 1);
        let line: serde_json::Value = serde_json::from_slice(&out).unwrap();
        // Chunk 4 was read at t = 40 ms; the click's first sample is 479
        // frames before the chunk's end, less 5 ms of capture latency.
        let want = 40_000_000 - 5_000_000 - 479 * 1_000_000_000 / u64::from(RATE);
        assert_eq!(line["click_ns"], want);
    }

    #[test]
    fn capture_needs_a_named_source() {
        let error = pulse::PulseCapture::open("").err().unwrap();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        let empty_server = pulse::PulseCapture::open_on(Some(""), "agent-test.monitor")
            .err()
            .unwrap();
        assert_eq!(empty_server.kind(), io::ErrorKind::InvalidInput);
    }
}
