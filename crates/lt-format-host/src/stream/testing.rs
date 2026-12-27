//! An in-process stand-in for a media worker, for tests of everything that
//! sits on a [`crate::stream::MediaSession`] without starting a codec.
//!
//! It answers the handshake, then delivers the conformance picture frame by
//! frame into the slots the host releases, reports the end once its last
//! frame is out, and restarts at the right frame on a seek, under the seek's
//! generation. It reports square-pixel sRGB video
//! details and agrees to sRGB frames, like a backend without colour
//! management.

use std::os::unix::net::UnixStream;
use std::sync::{Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use lt_format_api::ProviderError;
use lt_format_api::stream::{
    BoundInfo, ColourInfo, ColourOutput, ColourTarget, FrameArena, FrameLayout, FrameMeta,
    MediaDetails, MediaInfo, Orientation, SLOTS, STREAM_PROTOCOL, StreamHost, StreamWorker,
    VideoDetails, pattern,
};
use lt_format_api::transport::Channel;

use crate::stream::HostClock;

/// A manual [`HostClock`] that only moves when a test advances it.
#[derive(Debug, Default)]
pub struct VirtualClock {
    now: Mutex<Duration>,
}

impl VirtualClock {
    /// Starts at zero.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            now: Mutex::new(Duration::ZERO),
        }
    }

    /// Moves the clock forward by `delta` and returns the new reading.
    pub fn advance(&self, delta: Duration) -> Duration {
        let mut now = self.now.lock().unwrap_or_else(PoisonError::into_inner);
        *now = now.saturating_add(delta);
        *now
    }
}

impl HostClock for VirtualClock {
    fn elapsed(&self) -> Duration {
        *self.now.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// What the scripted worker plays.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Script {
    /// Frames in the clip.
    pub frames: u32,
    /// Frames per second.
    pub fps: u32,
    /// Picture width.
    pub width: u32,
    /// Picture height.
    pub height: u32,
    /// Report a corrupt stream instead of delivering this frame.
    pub fail_at: Option<u32>,
    /// How long the worker takes after a seek before its first frame.
    pub seek_delay: Duration,
}

impl Script {
    /// A 640×360 clip at 30 fps.
    #[must_use]
    pub const fn new(frames: u32) -> Self {
        Self {
            frames,
            fps: 30,
            width: 640,
            height: 360,
            fail_at: None,
            seek_delay: Duration::ZERO,
        }
    }

    /// The same clip, failing when it reaches frame `at`.
    #[must_use]
    pub const fn failing_at(mut self, at: u32) -> Self {
        self.fail_at = Some(at);
        self
    }

    /// The same clip, sending each seek's first frame `by` late, as a busy
    /// worker does.
    #[must_use]
    pub const fn slow_to_seek(mut self, by: Duration) -> Self {
        self.seek_delay = by;
        self
    }

    fn pts_us(&self, index: u32) -> i64 {
        i64::from(index) * 1_000_000 / i64::from(self.fps)
    }

    /// The frame that covers `pts_us`: the last one that starts at or before
    /// it, with start times rounded down to the microsecond.
    fn index_at(&self, pts_us: i64) -> u32 {
        let pts_us = pts_us.max(0);
        let mut index = u32::try_from(pts_us * i64::from(self.fps) / 1_000_000).unwrap_or(u32::MAX);
        while self.pts_us(index.saturating_add(1)) <= pts_us && index < u32::MAX {
            index += 1;
        }
        index
    }
}

/// Answers the host's `Describe` with `details` and its `Colour` the way a
/// backend without colour management does: sRGB, and no source colour.
///
/// # Panics
///
/// When the host sends anything else first, or the connection fails.
pub fn answer_preparation(channel: &Channel, details: Result<MediaDetails, ProviderError>) {
    let (describe, _) = channel.recv::<StreamHost>(None).expect("describe arrives");
    assert_eq!(describe, StreamHost::Describe, "describe expected");
    channel
        .send(&StreamWorker::Described(details), &[])
        .expect("details send");
    let (colour, _) = channel.recv::<StreamHost>(None).expect("colour arrives");
    let StreamHost::Colour(target) = colour else {
        panic!("colour expected, got {colour:?}");
    };
    let chosen = match target {
        ColourTarget::Srgb(_) => Ok(ColourOutput {
            colour: ColourInfo::SRGB,
            tone_map: None,
        }),
        ColourTarget::Source => Err(ProviderError::Unsupported),
    };
    channel
        .send(&StreamWorker::ColourSet(chosen), &[])
        .expect("colour sends");
}

/// Serves `script` on `theirs` until the host closes the connection.
pub fn scripted_worker(theirs: UnixStream, script: Script) -> JoinHandle<()> {
    std::thread::spawn(move || {
        let channel = Channel::new(theirs);
        let (hello, _) = channel.recv::<StreamHost>(None).expect("hello arrives");
        let StreamHost::Hello { backend, .. } = hello else {
            panic!("hello expected");
        };
        let ack = StreamWorker::HelloAck {
            protocol: STREAM_PROTOCOL,
            backend,
            library: "scripted".into(),
        };
        channel.send(&ack, &[]).expect("ack sends");
        let _ = channel.recv::<StreamHost>(None).expect("open arrives");
        let info = MediaInfo {
            container: "scripted".into(),
            duration_us: Some(script.pts_us(script.frames)),
            width: script.width,
            height: script.height,
            frame_rate_milli: script.fps * 1000,
            seekable: true,
            tracks: Vec::new(),
        };
        channel
            .send(&StreamWorker::Opened(Ok(info)), &[])
            .expect("info sends");
        answer_preparation(
            &channel,
            Ok(MediaDetails {
                video: Some(VideoDetails {
                    track: 0,
                    coded_width: script.width,
                    coded_height: script.height,
                    sample_aspect: (1, 1),
                    orientation: Orientation::UPRIGHT,
                    display_width: script.width,
                    display_height: script.height,
                    colour: ColourInfo::SRGB,
                    hdr: None,
                }),
                subtitles: Vec::new(),
            }),
        );
        let (bind, mut fds) = channel.recv::<StreamHost>(None).expect("bind arrives");
        let StreamHost::Bind(caps) = bind else {
            panic!("bind expected");
        };
        let layout =
            FrameLayout::new(caps.max_width, caps.max_height, SLOTS).expect("a layout fits");
        let arena = FrameArena::map(&fds.pop().expect("an arena"), layout).expect("it maps");
        let bound = BoundInfo {
            slots: SLOTS,
            row_stride: layout.row_stride(),
        };
        channel
            .send(&StreamWorker::Bound(Ok(bound)), &[])
            .expect("bound sends");
        let stride = layout.row_stride() as usize;
        let (width, height) = (
            script.width.min(caps.max_width),
            script.height.min(caps.max_height),
        );
        let mut free: Vec<u32> = (0..SLOTS).rev().collect();
        let (mut generation, mut next, mut ended) = (0, 0, false);
        // Delivers frames while slots are free; past the last one, reports
        // the generation's end once.
        let deliver = |free: &mut Vec<u32>, generation: u32, next: &mut u32, ended: &mut bool| {
            while *next < script.frames {
                if script.fail_at == Some(*next) {
                    let failure = StreamWorker::Failed(ProviderError::Corrupt("scripted".into()));
                    let _ = channel.send(&failure, &[]);
                    return;
                }
                let Some(slot) = free.pop() else {
                    return;
                };
                let flash = next.is_multiple_of(script.fps);
                // SAFETY: `slot` came off this worker's free list, so the
                // worker owns it until the `FrameReady` below.
                unsafe {
                    arena.with_slot_mut(slot, |bytes| {
                        pattern::draw(bytes, stride, width, height, *next, flash);
                    })
                }
                .expect("the slot exists");
                let meta = FrameMeta {
                    generation,
                    slot,
                    pts_us: script.pts_us(*next),
                    duration_us: script.pts_us(*next + 1) - script.pts_us(*next),
                    width,
                    height,
                };
                if channel.send(&StreamWorker::FrameReady(meta), &[]).is_err() {
                    return;
                }
                *next += 1;
            }
            if !*ended {
                *ended = true;
                let _ = channel.send(&StreamWorker::Ended { generation }, &[]);
            }
        };
        loop {
            match channel.recv::<StreamHost>(None) {
                Ok((StreamHost::Play, _)) => deliver(&mut free, generation, &mut next, &mut ended),
                Ok((StreamHost::Release { slot }, _)) => {
                    free.push(slot);
                    deliver(&mut free, generation, &mut next, &mut ended);
                }
                Ok((
                    StreamHost::Seek {
                        generation: wanted,
                        pts_us,
                        ..
                    },
                    _,
                )) => {
                    generation = wanted;
                    next = script.index_at(pts_us);
                    ended = false;
                    let _ = channel.send(&StreamWorker::Flushed { generation }, &[]);
                    std::thread::sleep(script.seek_delay);
                    deliver(&mut free, generation, &mut next, &mut ended);
                }
                Ok(_) => {}
                Err(_) => return,
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::time::{Duration, Instant};

    use lt_format_api::stream::{BackendKind, ClockMaster, SeekMode, StreamCaps};

    use super::*;
    use crate::stream::{MediaSession, StreamSource, StreamSpec};

    fn start(script: Script) -> (MediaSession, JoinHandle<()>) {
        let (ours, theirs) = UnixStream::pair().unwrap();
        let worker = scripted_worker(theirs, script);
        let caps = StreamCaps {
            max_width: 640,
            max_height: 360,
            max_fps: 0,
            audio: None,
            audio_lead_ms: 0,
            clock: ClockMaster::Host,
        };
        let source =
            StreamSource::from_span(std::fs::File::open("/dev/null").unwrap(), 0, 0, None).unwrap();
        let spec = StreamSpec::new(PathBuf::from("unused"), BackendKind::Synthetic);
        (
            MediaSession::attach(&spec, ours, &source, caps, None).unwrap(),
            worker,
        )
    }

    fn counter(session: &MediaSession) -> u32 {
        let until = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(lease) = session.next_frame() {
                return pattern::frame_index(
                    lease.pixels(),
                    lease.stride(),
                    lease.width(),
                    lease.height(),
                )
                .unwrap();
            }
            assert!(Instant::now() < until, "no frame");
            session.wait_activity(Duration::from_millis(2));
        }
    }

    #[test]
    fn the_script_plays_in_order_and_restarts_at_a_seek() {
        let script = Script::new(300);
        let (session, worker) = start(script);
        assert_eq!(session.info().duration_us, Some(10_000_000));
        let video = session.details().and_then(|details| details.video).unwrap();
        assert_eq!((video.display_width, video.display_height), (640, 360));
        assert_eq!(
            session.colour().map(|colour| colour.colour),
            Some(ColourInfo::SRGB)
        );
        session.play().unwrap();
        let first = counter(&session);
        assert!(first < 3);
        session.seek(5_000_000, SeekMode::Exact).unwrap();
        assert_eq!(counter(&session), 150);
        drop(session);
        worker.join().unwrap();
    }

    #[test]
    fn a_failing_script_reports_a_corrupt_stream() {
        let (session, worker) = start(Script::new(100).failing_at(2));
        session.play().unwrap();
        let until = Instant::now() + Duration::from_secs(5);
        while session.error().is_none() {
            assert!(Instant::now() < until, "the failure never arrived");
            session.wait_activity(Duration::from_millis(2));
        }
        assert_eq!(
            session.error(),
            Some(ProviderError::Corrupt("scripted".into()))
        );
        drop(session);
        worker.join().unwrap();
    }

    #[test]
    fn a_script_ends_after_its_last_frame() {
        let (session, worker) = start(Script::new(3));
        session.play().unwrap();
        let mut last = 0;
        let until = Instant::now() + Duration::from_secs(5);
        while last < 2 {
            assert!(Instant::now() < until);
            last = counter(&session);
        }
        assert_eq!(Script::new(3).index_at(-5), 0);
        // A start time rounded down to the microsecond still selects its frame.
        let script = Script::new(3000);
        assert_eq!(script.index_at(script.pts_us(1289)), 1289);
        assert_eq!(script.index_at(script.pts_us(1289) - 1), 1288);
        drop(session);
        worker.join().unwrap();
    }

    #[test]
    fn virtual_clock_only_moves_when_advanced_and_saturates() {
        let clock = VirtualClock::default();
        assert_eq!(clock.elapsed(), Duration::ZERO);
        assert_eq!(
            clock.advance(Duration::from_millis(12)),
            Duration::from_millis(12)
        );
        assert_eq!(clock.elapsed(), Duration::from_millis(12));
        assert_eq!(clock.advance(Duration::MAX), Duration::MAX);
        assert_eq!(clock.elapsed(), Duration::MAX);
    }
}
