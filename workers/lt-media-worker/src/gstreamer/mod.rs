//! The GStreamer backend: `appsrc ! decodebin3` into `appsink`s, with the
//! host deciding when to show what they produce.
//!
//! # How it works
//!
//! - **Source.** An `appsrc` serves the [`ByteSource`] so GStreamer never sees
//!   a path: push-based seekable mode for probing (avoiding an upstream
//!   `parsebin` pull-mode error-filter race) and random-access pull mode for
//!   playback.
//! - **Open.** A throwaway pipeline prerolls the container and reports its
//!   track table (a track's id is its position in decodebin3's stream
//!   collection), duration, seekability and picture size.
//! - **Play.** The real pipeline plays only the selected streams.
//!   Pictures are converted and scaled to BGRA inside the bound box by
//!   `videoconvertscale` (after a `videorate` that drops, never repeats,
//!   when the host caps the frame rate), sound to interleaved S16 by
//!   `audioconvert` and `audioresample`, and each `appsink` callback copies
//!   into the host's slots or ring, blocking when they are full: the host's
//!   consumption is the only pacing.
//! - **Start.** `bind` prerolls the pipeline paused, so nothing reaches the
//!   host before the runtime has answered the bind. `play`, a seek or a track
//!   change lets it run, and it stays running: pausing is the host no longer
//!   consuming. After a seek the first sound waits (at most half a second)
//!   for the first picture, so the host's audio-driven clock does not start
//!   before the picture it should show.
//! - **Seek.** One control thread owns the pipeline. A seek closes every
//!   sink's [`gate::Gate`] and sends a flushing seek with a fresh sequence
//!   number; a gate reopens, under the seek's generation, only on the
//!   `FLUSH_STOP` with that number, so buffers that were already past the
//!   demuxer are refused instead of being labelled with the new generation.
//!   Requests coalesce: only the latest seek runs. An exact seek is an
//!   `ACCURATE` seek to the target: the first picture is the one that
//!   covers it. A keyframe seek snaps back to the keyframe before.
//! - **Track change** rebuilds the pipeline at the current position with the
//!   new selection; it costs a preroll.
//! - **Not supported:** [`Backend::set_rate`] (no pitch-corrected audio path
//!   here), selecting audio on a muted stream, and hardware decode, which
//!   is kept out of autoplugging so the worker is the CPU baseline.
//!   Containers need their demuxer installed: ASF and WMV need
//!   gst-plugins-ugly, and a build without it reports the missing plugin by
//!   name.

mod gate;
mod live;
#[cfg(test)]
mod playback;
mod probe;
#[cfg(test)]
mod testkit;
mod text;

use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;

use lt_format_api::ProviderError;
use lt_format_api::stream::{MediaInfo, SeekMode, StreamCaps, TrackInfo, TrackKind};
use lt_source::ByteSource;

use crate::backend::Backend;
use crate::output::Output;
use live::{Config, Live};
use probe::{Probed, Selection};

/// What the control thread is asked to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Request {
    /// Let the prerolled pipeline play.
    Run,
    /// Flush-seek the playing pipeline.
    Seek {
        generation: u32,
        pts_us: i64,
        mode: SeekMode,
    },
    /// Rebuild the pipeline for a new selection at `pts_us`.
    Rebuild {
        generation: u32,
        pts_us: i64,
        selection: Selection,
    },
}

impl Request {
    /// The request that does what `self` (pending) and `later` ask together.
    fn then(self, later: Self) -> Self {
        match (self, later) {
            // Seeks and rebuilds start the pipeline themselves.
            (pending, Self::Run) => pending,
            // A seek after a pending rebuild lands in the rebuilt pipeline.
            (
                Self::Rebuild { selection, .. },
                Self::Seek {
                    generation, pts_us, ..
                },
            ) => Self::Rebuild {
                generation,
                pts_us,
                selection,
            },
            (_, later) => later,
        }
    }
}

#[derive(Default)]
struct MailboxState {
    pending: Option<Request>,
    closed: bool,
}

/// A one-slot mailbox: a new request replaces the pending one, so a seek
/// storm costs one seek.
#[derive(Default)]
struct Mailbox {
    state: Mutex<MailboxState>,
    ready: Condvar,
}

impl Mailbox {
    fn lock(&self) -> MutexGuard<'_, MailboxState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn post(&self, request: Request) {
        let mut state = self.lock();
        state.pending = Some(match state.pending.take() {
            Some(pending) => pending.then(request),
            None => request,
        });
        self.ready.notify_one();
    }

    /// Blocks for the next request; `None` once closed.
    fn next(&self) -> Option<Request> {
        let mut state = self.lock();
        loop {
            if state.closed {
                return None;
            }
            if let Some(request) = state.pending.take() {
                return Some(request);
            }
            state = self
                .ready
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    fn close(&self) {
        self.lock().closed = true;
        self.ready.notify_all();
    }
}

/// What `open` learned.
struct Opened {
    source: Arc<dyn ByteSource>,
    probed: Probed,
}

/// The running stream.
struct Bound {
    mailbox: Arc<Mailbox>,
    thread: Option<JoinHandle<()>>,
    output: Output,
    selection: Selection,
    audio_allowed: bool,
}

/// The GStreamer backend.
#[derive(Default)]
pub struct Gstreamer {
    opened: Option<Opened>,
    bound: Option<Bound>,
}

/// Runs the pipeline: applies requests until the mailbox closes.
fn control(config: Config, live: Live, mailbox: &Mailbox) {
    let mut live = Some(live);
    let mut config = config;
    while let Some(request) = mailbox.next() {
        match request {
            Request::Run => {
                if let Some(live) = &live
                    && let Err(error) = live.run()
                {
                    config.output.fail(error);
                }
            }
            Request::Seek {
                generation,
                pts_us,
                mode,
            } => {
                if let Some(live) = &live
                    && let Err(error) = live
                        .seek(generation, pts_us, mode)
                        .and_then(|()| live.run())
                {
                    config.output.fail(error);
                }
            }
            Request::Rebuild {
                generation,
                pts_us,
                selection,
            } => {
                if let Some(old) = live.take() {
                    old.stop();
                }
                config.selection = selection;
                match Live::start(&config, generation, pts_us)
                    .and_then(|next| next.run().map(|()| next))
                {
                    Ok(next) => live = Some(next),
                    Err(error) => config.output.fail(error),
                }
            }
        }
    }
    if let Some(live) = live {
        live.stop();
    }
}

impl Gstreamer {
    fn bound(&mut self) -> Result<&mut Bound, ProviderError> {
        self.bound.as_mut().ok_or(ProviderError::SessionExpired)
    }
}

impl Drop for Gstreamer {
    fn drop(&mut self) {
        if let Some(bound) = self.bound.take() {
            // Callbacks blocked on a full slot pool or ring must return
            // before the pipeline can stop.
            bound.output.shutdown();
            bound.mailbox.close();
            if let Some(thread) = bound.thread {
                // A control thread that panicked has already ended the stream.
                let _ = thread.join();
            }
        }
    }
}

impl Backend for Gstreamer {
    fn library(&self) -> String {
        match live::init() {
            Ok(()) => gstreamer::version_string().to_string(),
            Err(error) => format!("GStreamer unavailable: {error}"),
        }
    }

    fn open(
        &mut self,
        source: Arc<dyn ByteSource>,
        name_hint: Option<&str>,
    ) -> Result<MediaInfo, ProviderError> {
        live::init()?;
        let probed = probe::probe(Arc::clone(&source), name_hint)?;
        let info = probed.info.clone();
        self.opened = Some(Opened { source, probed });
        Ok(info)
    }

    fn bind(&mut self, caps: &StreamCaps, output: Output) -> Result<(), ProviderError> {
        let opened = self.opened.as_ref().ok_or(ProviderError::SessionExpired)?;
        let probed = &opened.probed;
        let selection = Selection::defaults(&probed.info.tracks, caps.audio.is_some());
        let config = Config {
            source: Arc::clone(&opened.source),
            caps: *caps,
            selection,
            target: text::fit_box(
                probed.picture.0,
                probed.picture.1,
                probed.pixel_aspect,
                caps.max_width,
                caps.max_height,
            ),
            frame_rate_milli: probed.info.frame_rate_milli,
            output: output.clone(),
        };
        let live = Live::start(&config, 0, 0)?;
        let mailbox = Arc::new(Mailbox::default());
        let thread_mailbox = Arc::clone(&mailbox);
        let thread = std::thread::Builder::new()
            .name("lt-gstreamer-control".into())
            .spawn(move || control(config, live, &thread_mailbox))
            .map_err(|error| ProviderError::Corrupt(error.to_string()))?;
        self.bound = Some(Bound {
            mailbox,
            thread: Some(thread),
            output,
            selection,
            audio_allowed: caps.audio.is_some(),
        });
        Ok(())
    }

    fn play(&mut self) {
        if let Some(bound) = &self.bound {
            bound.mailbox.post(Request::Run);
        }
    }

    fn pause(&mut self) {}

    fn seek(&mut self, generation: u32, pts_us: i64, mode: SeekMode) -> Result<(), ProviderError> {
        self.bound()?.mailbox.post(Request::Seek {
            generation,
            pts_us,
            mode,
        });
        Ok(())
    }

    fn set_rate(&mut self, _milli: u32) -> Result<(), ProviderError> {
        Err(ProviderError::Unsupported)
    }

    fn select_track(
        &mut self,
        generation: u32,
        kind: TrackKind,
        id: Option<u32>,
        pts_us: i64,
    ) -> Result<(), ProviderError> {
        let tracks: &[TrackInfo] = &self
            .opened
            .as_ref()
            .ok_or(ProviderError::SessionExpired)?
            .probed
            .info
            .tracks;
        let bound = self.bound.as_mut().ok_or(ProviderError::SessionExpired)?;
        if kind == TrackKind::Audio && id.is_some() && !bound.audio_allowed {
            // The host muted this stream at bind; there is no ring to fill.
            return Err(ProviderError::Unsupported);
        }
        bound.selection = bound.selection.with(tracks, kind, id)?;
        bound.mailbox.post(Request::Rebuild {
            generation,
            pts_us,
            selection: bound.selection,
        });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seek(generation: u32, pts_us: i64) -> Request {
        Request::Seek {
            generation,
            pts_us,
            mode: SeekMode::Exact,
        }
    }

    fn rebuild(generation: u32, pts_us: i64, audio: Option<u32>) -> Request {
        Request::Rebuild {
            generation,
            pts_us,
            selection: Selection {
                video: Some(0),
                audio,
                subtitle: None,
            },
        }
    }

    #[test]
    fn a_later_seek_replaces_an_earlier_one() {
        assert_eq!(seek(1, 10).then(seek(2, 20)), seek(2, 20));
    }

    #[test]
    fn a_seek_after_a_pending_rebuild_keeps_the_new_selection_at_the_new_position() {
        assert_eq!(
            rebuild(1, 10, Some(2)).then(seek(2, 20)),
            rebuild(2, 20, Some(2))
        );
    }

    #[test]
    fn a_rebuild_after_anything_wins() {
        assert_eq!(seek(1, 10).then(rebuild(2, 20, None)), rebuild(2, 20, None));
        assert_eq!(
            rebuild(1, 10, Some(1)).then(rebuild(2, 20, Some(2))),
            rebuild(2, 20, Some(2))
        );
    }

    #[test]
    fn the_mailbox_hands_over_only_the_latest_request_and_closes() {
        let mailbox = Mailbox::default();
        mailbox.post(seek(1, 10));
        mailbox.post(seek(2, 20));
        mailbox.post(seek(3, 30));
        assert_eq!(mailbox.next(), Some(seek(3, 30)));
        mailbox.close();
        mailbox.post(seek(4, 40));
        assert_eq!(mailbox.next(), None);
    }

    #[test]
    fn a_waiting_control_thread_wakes_for_a_request_and_for_the_close() {
        let mailbox = Arc::new(Mailbox::default());
        let waiter = {
            let mailbox = Arc::clone(&mailbox);
            std::thread::spawn(move || (mailbox.next(), mailbox.next()))
        };
        std::thread::sleep(std::time::Duration::from_millis(20));
        mailbox.post(seek(1, 5));
        std::thread::sleep(std::time::Duration::from_millis(20));
        mailbox.close();
        assert_eq!(waiter.join().unwrap(), (Some(seek(1, 5)), None));
    }

    #[test]
    fn commands_before_bind_say_the_session_is_not_there() {
        let mut backend = Gstreamer::default();
        assert_eq!(
            backend.seek(1, 0, SeekMode::Exact),
            Err(ProviderError::SessionExpired)
        );
        assert_eq!(
            backend.select_track(1, TrackKind::Audio, None, 0),
            Err(ProviderError::SessionExpired)
        );
        assert_eq!(backend.set_rate(1500), Err(ProviderError::Unsupported));
        backend.play();
        backend.pause();
        assert!(backend.library().starts_with("GStreamer"));
    }
}
