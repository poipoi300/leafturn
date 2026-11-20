//! The audio decoder thread: packets in, interleaved `s16` chunks of at most
//! 20 ms in the host's PCM ring out.

use ffmpeg_next::codec::decoder;
use ffmpeg_next::{Error as FfError, Rational, codec, frame};
use lt_format_api::ProviderError;
use lt_format_api::stream::AudioFormat;

use super::convert::Resampler;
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

struct Pipeline {
    format: AudioFormat,
    start_us: i64,
    track: Option<Opened>,
    resampler: Option<Resampler>,
    decoded: frame::Audio,
    epoch: Epoch,
    run: Option<Run>,
    pcm: Vec<u8>,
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
            .map(|us| us - self.start_us);
        let rate = self.format.sample_rate;
        // Where the previous output ended, or the frame's own time at the
        // start of a run.
        let expected = self
            .run
            .as_ref()
            .map(|run| frame_time_us(run.start_us, run.produced, rate));
        let continues = match (pts_us, expected) {
            (Some(pts), Some(expected)) => (pts - expected).abs() <= DISCONTINUITY_US,
            (None, Some(_)) => true,
            (_, None) => false,
        };
        if !continues {
            self.run = Some(Run {
                start_us: pts_us.unwrap_or(self.epoch.target_us),
                produced: 0,
            });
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

    /// Writes `self.pcm` to the ring in chunks, after dropping what falls
    /// before the target of an exact seek.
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
        let generation = self.epoch.generation;
        let chunk = chunk_frames(rate);
        let mut at_end = Flow::Continue;
        while offset < total {
            let frames = chunk.min(total - offset);
            let pts_us = frame_time_us(run.start_us, run.produced + offset as u64, rate);
            let bytes = &self.pcm[offset * per_frame..(offset + frames) * per_frame];
            if shared
                .output
                .write_audio(generation, pts_us, bytes)
                .is_err()
            {
                if shared.stopping() {
                    at_end = Flow::Stop;
                }
                break;
            }
            offset += frames;
        }
        run.produced += total as u64;
        at_end
    }
}
