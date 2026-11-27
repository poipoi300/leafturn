//! The audio decoder thread: packets in, interleaved `s16` chunks of at most
//! 20 ms in the host's PCM ring out.
//!
//! At a playback rate other than 1× the resampled PCM goes through a
//! pitch-preserving time stretch ([`Tempo`]) after exact-seek trimming, and
//! each chunk is labelled with the media time it starts at: a chunk of `n`
//! frames then covers `n * rate / sample_rate` seconds of media. The rate
//! changes only at a restart, so every chunk of a generation shares it.

use ffmpeg_next::codec::decoder;
use ffmpeg_next::{Error as FfError, Rational, codec, frame};
use lt_format_api::ProviderError;
use lt_format_api::stream::AudioFormat;

use super::convert::Resampler;
use super::tempo::Tempo;
use super::units::{chunk_frames, frame_time_us, frames_before, to_us};
use super::{Flush, Item, Shared, Track};

/// A gap this large between a frame's timestamp and where the previous
/// output ended starts a new run, so a discontinuity in the file does not
/// leave the timestamps drifting.
const DISCONTINUITY_US: i64 = 100_000;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Flow {
    Continue,
    Stop,
}

struct Epoch {
    serial: u64,
    generation: u32,
    target_us: i64,
    /// Output before the target is still being discarded.
    trimming: bool,
}

/// A run of output samples whose first sample is at `start_us`.
struct Run {
    start_us: i64,
    produced: u64,
}

struct Opened {
    index: usize,
    decoder: decoder::Audio,
    time_base: (i32, i32),
}

/// The time stretch in force and where its output starts in media time.
struct Stretch {
    tempo: Tempo,
    /// Rate times 1000.
    milli: u32,
    /// Media time of the first sample pushed, once one was.
    origin_us: Option<i64>,
    /// Stretched sample frames written since the origin.
    emitted: u64,
}

struct Pipeline {
    format: AudioFormat,
    start_us: i64,
    track: Option<Opened>,
    resampler: Option<Resampler>,
    decoded: frame::Audio,
    epoch: Epoch,
    run: Option<Run>,
    pcm: Vec<u8>,
    /// Rate times 1000 for this epoch.
    milli: u32,
    stretch: Option<Stretch>,
    stretched: Vec<u8>,
}

pub(super) fn run(shared: &Shared, format: AudioFormat, start_us: i64) {
    let mut pipeline = Pipeline {
        format,
        start_us,
        track: None,
        resampler: None,
        decoded: frame::Audio::empty(),
        epoch: Epoch {
            serial: 0,
            generation: 0,
            target_us: 0,
            trimming: false,
        },
        run: None,
        pcm: Vec::new(),
        milli: 1000,
        stretch: None,
        stretched: Vec::new(),
    };
    while let Some(item) = shared.audio.pop() {
        if shared.stopping() {
            return;
        }
        let flow = match item {
            Item::Flush(flush) => pipeline.begin(shared, &flush),
            Item::Packet { serial, packet } => pipeline.packet(shared, serial, &packet),
            Item::Eof { serial } => pipeline.end(shared, serial),
        };
        if flow == Flow::Stop {
            return;
        }
    }
}

fn open(track: &Track) -> Result<Opened, ProviderError> {
    let unsupported = |_: FfError| ProviderError::Unsupported;
    let context = codec::Context::from_parameters(track.parameters.clone()).map_err(unsupported)?;
    let mut decoder = context.decoder();
    decoder.set_packet_time_base(Rational::new(track.time_base.0, track.time_base.1));
    Ok(Opened {
        index: track.index,
        decoder: decoder.audio().map_err(unsupported)?,
        time_base: track.time_base,
    })
}

impl Pipeline {
    fn begin(&mut self, shared: &Shared, flush: &Flush) -> Flow {
        self.epoch = Epoch {
            serial: flush.serial,
            generation: flush.generation,
            target_us: flush.target_us,
            trimming: flush.exact,
        };
        self.run = None;
        // The resampler's tail belongs to the old position.
        self.resampler = None;
        self.milli = shared.rate_milli();
        if let Err(error) = self.restretch() {
            shared.output.fail(error);
            return Flow::Stop;
        }
        match &flush.track {
            None => self.track = None,
            Some(track) => match &mut self.track {
                Some(open_track) if open_track.index == track.index => {
                    open_track.decoder.flush();
                }
                _ => match open(track) {
                    Ok(opened) => self.track = Some(opened),
                    Err(error) => {
                        shared.output.fail(error);
                        return Flow::Stop;
                    }
                },
            },
        }
        shared.flushed(flush.serial);
        Flow::Continue
    }

    fn packet(&mut self, shared: &Shared, serial: u64, packet: &ffmpeg_next::Packet) -> Flow {
        let Some(track) = &mut self.track else {
            return Flow::Continue;
        };
        if serial != self.epoch.serial {
            return Flow::Continue;
        }
        // Every frame the decoder holds was drained after the last packet,
        // so it never answers "try again"; any error here is a damaged packet.
        if track.decoder.send_packet(packet).is_err() {
            shared.output.count(0, 1);
            return Flow::Continue;
        }
        self.drain(shared)
    }

    fn end(&mut self, shared: &Shared, serial: u64) -> Flow {
        if serial != self.epoch.serial {
            return Flow::Continue;
        }
        if let Some(track) = &mut self.track {
            // The decoder refuses a second end of stream; nothing is lost.
            let _ = track.decoder.send_eof();
            if self.drain(shared) == Flow::Stop {
                return Flow::Stop;
            }
            if let Some(resampler) = &mut self.resampler {
                self.pcm.clear();
                if let Err(error) = resampler.flush(&mut self.pcm) {
                    shared.output.fail(error);
                    return Flow::Stop;
                }
                if self.emit(shared) == Flow::Stop {
                    return Flow::Stop;
                }
            }
            if self.finish_stretch(shared) == Flow::Stop {
                return Flow::Stop;
            }
        }
        // Everything this generation holds has been written; the host must
        // not wait for PCM that cannot come, as after a seek past the end.
        shared.output.audio_ended(self.epoch.generation);
        if let Some(generation) = shared.gate.done(serial) {
            shared.output.ended(generation);
        }
        Flow::Continue
    }

    fn drain(&mut self, shared: &Shared) -> Flow {
        loop {
            let Some(track) = &mut self.track else {
                return Flow::Continue;
            };
            match track.decoder.receive_frame(&mut self.decoded) {
                Ok(()) => {
                    if self.convert(shared) == Flow::Stop {
                        return Flow::Stop;
                    }
                }
                Err(FfError::Other { errno }) if errno == ffmpeg_next::error::EAGAIN => {
                    return Flow::Continue;
                }
                Err(FfError::Eof) => return Flow::Continue,
                Err(_) => {
                    shared.output.count(0, 1);
                    return Flow::Continue;
                }
            }
        }
    }

    /// Resamples the decoded frame and writes it out.
    fn convert(&mut self, shared: &Shared) -> Flow {
        // SAFETY: only taken as a pointer here; every use below is unsafe.
        let raw = unsafe { self.decoded.as_ptr() };
        let Some(track) = &self.track else {
            return Flow::Continue;
        };
        shared.output.count(1, 0);
        let pts_us = self
            .decoded
            .timestamp()
            .and_then(|ts| to_us(ts, track.time_base.0, track.time_base.1))
            .map(|us| us.saturating_sub(self.start_us));
        let rate = self.format.sample_rate;
        // Where the previous output ended, or the frame's own time at the
        // start of a run.
        let expected = self
            .run
            .as_ref()
            .map(|run| frame_time_us(run.start_us, run.produced, rate));
        if !continues(pts_us, expected) {
            self.run = Some(Run {
                start_us: pts_us.unwrap_or(self.epoch.target_us),
                produced: 0,
            });
            // A stretch carries samples of the old run in its window.
            if let Err(error) = self.restretch() {
                shared.output.fail(error);
                return Flow::Stop;
            }
        }
        // SAFETY: `raw` is the frame the decoder just filled, and an
        // existing resampler is only reused for frames it fits.
        let resampled = unsafe {
            if !self.resampler.as_ref().is_some_and(|r| r.fits(raw)) {
                match Resampler::new(raw, rate, self.format.channels) {
                    Ok(resampler) => self.resampler = Some(resampler),
                    Err(error) => {
                        shared.output.fail(error);
                        return Flow::Stop;
                    }
                }
            }
            self.pcm.clear();
            self.resampler
                .as_mut()
                .expect("a resampler was just made or kept")
                .convert(raw, &mut self.pcm)
        };
        if let Err(error) = resampled {
            shared.output.fail(error);
            return Flow::Stop;
        }
        self.emit(shared)
    }

    /// Builds the time stretch for the epoch's rate, dropping any old one.
    fn restretch(&mut self) -> Result<(), ProviderError> {
        self.stretch =
            Tempo::new(self.format.sample_rate, self.format.channels, self.milli)?.map(|tempo| {
                Stretch {
                    tempo,
                    milli: self.milli,
                    origin_us: None,
                    emitted: 0,
                }
            });
        Ok(())
    }

    /// Writes `self.pcm` to the ring in chunks, after dropping what falls
    /// before the target of an exact seek, through the time stretch when the
    /// rate is not 1×.
    fn emit(&mut self, shared: &Shared) -> Flow {
        let Some(run) = &mut self.run else {
            return Flow::Continue;
        };
        let rate = self.format.sample_rate;
        let per_frame = usize::from(self.format.channels) * 2;
        let total = self.pcm.len() / per_frame;
        let mut offset = 0;
        if self.epoch.trimming {
            let at = frame_time_us(run.start_us, run.produced, rate);
            let skip = usize::try_from(frames_before(self.epoch.target_us, at, rate))
                .unwrap_or(usize::MAX)
                .min(total);
            offset = skip;
            if skip < total {
                self.epoch.trimming = false;
            }
        }
        let first_us = frame_time_us(
            run.start_us,
            run.produced.saturating_add(offset as u64),
            rate,
        );
        run.produced = run.produced.saturating_add(total as u64);
        if offset >= total {
            return Flow::Continue;
        }
        let pcm = std::mem::take(&mut self.pcm);
        let kept = &pcm[offset * per_frame..total * per_frame];
        let flow = match &mut self.stretch {
            None => self.write(shared, kept, first_us, 1000),
            Some(stretch) => {
                let origin = *stretch.origin_us.get_or_insert(first_us);
                let mut stretched = std::mem::take(&mut self.stretched);
                stretched.clear();
                let pushed = stretch.tempo.push(kept, &mut stretched);
                let flow = match pushed {
                    Ok(()) => self.write_stretched(shared, &stretched, origin),
                    Err(error) => {
                        shared.output.fail(error);
                        Flow::Stop
                    }
                };
                self.stretched = stretched;
                flow
            }
        };
        self.pcm = pcm;
        flow
    }

    /// Ends the stretch at the end of the stream and writes its tail.
    fn finish_stretch(&mut self, shared: &Shared) -> Flow {
        let Some(stretch) = &mut self.stretch else {
            return Flow::Continue;
        };
        let Some(origin) = stretch.origin_us else {
            return Flow::Continue;
        };
        let mut stretched = std::mem::take(&mut self.stretched);
        stretched.clear();
        let flow = match stretch.tempo.finish(&mut stretched) {
            Ok(()) => self.write_stretched(shared, &stretched, origin),
            Err(error) => {
                shared.output.fail(error);
                Flow::Stop
            }
        };
        self.stretched = stretched;
        flow
    }

    /// Writes stretched PCM that continues the stretch's output.
    fn write_stretched(&mut self, shared: &Shared, pcm: &[u8], origin_us: i64) -> Flow {
        let Some(stretch) = &self.stretch else {
            return Flow::Continue;
        };
        let milli = stretch.milli;
        let start_us = origin_us.saturating_add(media_span_us(
            stretch.emitted,
            self.format.sample_rate,
            milli,
        ));
        let frames = (pcm.len() / (usize::from(self.format.channels) * 2)) as u64;
        let flow = self.write(shared, pcm, start_us, milli);
        if let Some(stretch) = &mut self.stretch {
            stretch.emitted += frames;
        }
        flow
    }

    /// Writes `pcm` to the ring in chunks of at most 20 ms; the first sample
    /// plays media time `start_us`, and each sample frame covers
    /// `milli / 1000` of a sample period of media.
    fn write(&self, shared: &Shared, pcm: &[u8], start_us: i64, milli: u32) -> Flow {
        let rate = self.format.sample_rate;
        let per_frame = usize::from(self.format.channels) * 2;
        let total = pcm.len() / per_frame;
        let generation = self.epoch.generation;
        let chunk = chunk_frames(rate);
        let mut offset = 0;
        while offset < total {
            let frames = chunk.min(total - offset);
            let pts_us = start_us.saturating_add(media_span_us(offset as u64, rate, milli));
            let bytes = &pcm[offset * per_frame..(offset + frames) * per_frame];
            if shared
                .output
                .write_audio(generation, pts_us, bytes)
                .is_err()
            {
                return if shared.stopping() {
                    Flow::Stop
                } else {
                    Flow::Continue
                };
            }
            offset += frames;
        }
        Flow::Continue
    }
}

/// Media time covered by `frames` sample frames at `rate` Hz played at
/// `milli` thousandths of normal speed.
fn media_span_us(frames: u64, rate: u32, milli: u32) -> i64 {
    let span =
        u128::from(frames) * 1_000_000 * u128::from(milli) / (u128::from(rate.max(1)) * 1000);
    i64::try_from(span).unwrap_or(i64::MAX)
}

/// Whether a frame at `pts_us` carries on the run that should be at
/// `expected_us`: within [`DISCONTINUITY_US`] of it, or without a time of
/// its own. Never overflows, whatever the timestamps.
fn continues(pts_us: Option<i64>, expected_us: Option<i64>) -> bool {
    match (pts_us, expected_us) {
        (Some(pts), Some(expected)) => pts.abs_diff(expected) <= DISCONTINUITY_US.unsigned_abs(),
        (None, Some(_)) => true,
        (_, None) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runs_continue_within_the_gap_and_never_overflow() {
        assert!(continues(
            Some(1_000_000),
            Some(1_000_000 + DISCONTINUITY_US)
        ));
        assert!(!continues(
            Some(1_000_000),
            Some(1_000_001 + DISCONTINUITY_US)
        ));
        assert!(continues(None, Some(5)));
        assert!(!continues(Some(5), None) && !continues(None, None));
        assert!(!continues(Some(i64::MIN), Some(i64::MAX)));
        assert!(!continues(Some(i64::MAX), Some(i64::MIN)));
        assert!(continues(Some(i64::MAX), Some(i64::MAX)));
        assert!(continues(Some(i64::MIN), Some(i64::MIN + DISCONTINUITY_US)));
    }

    #[test]
    fn stretched_frames_cover_media_in_proportion_to_the_rate() {
        assert_eq!(media_span_us(48_000, 48_000, 1000), 1_000_000);
        assert_eq!(media_span_us(48_000, 48_000, 2000), 2_000_000);
        assert_eq!(media_span_us(960, 48_000, 250), 5_000);
        assert_eq!(media_span_us(0, 48_000, 4000), 0);
        assert_eq!(media_span_us(1, 0, 1000), 1_000_000);
        assert_eq!(media_span_us(u64::MAX, 1, 4000), i64::MAX);
    }
}
