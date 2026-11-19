//! Carrying out seeks one at a time, and knowing which frames are new.
//!
//! mpv's events are not tagged with the request that caused them, so seeks
//! are sent serially: the next one waits for the `PLAYBACK_RESTART` of the
//! last. A frame belongs to a seek's generation from the moment mpv announces
//! the seek started (`SEEK`), because mpv resets its video queue before it
//! announces. Until then, and from the moment a newer request is made, frames
//! are stale and must not be sent.

use lt_format_api::stream::SeekMode;

/// Frames checked for a replay after a start, a seek or a resume.
const WATCHED: u8 = 3;

/// A seek or track change waiting for its turn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Request {
    /// The generation its output carries.
    pub generation: u32,
    /// Target media time.
    pub pts_us: i64,
    /// How the first frame is chosen.
    pub mode: SeekMode,
}

/// The state of the seek in progress and of the frames after it.
#[derive(Debug, Default)]
pub struct Seeks {
    /// The newest request not yet sent to mpv.
    desired: Option<Request>,
    /// The seek mpv is executing, and whether mpv announced that it started.
    in_flight: Option<(Request, bool)>,
    /// The generation whose frames and positions may be sent.
    accepted: Option<u32>,
    /// The next frame is the first of its generation: it is shown at once
    /// instead of waiting for its display time, and an exact seek labels it
    /// with the target.
    first_frame: Option<Option<i64>>,
    /// The label of the last frame sent, which labels never go back past.
    last_label: Option<i64>,
    /// mpv reached the end of the file in the accepted generation.
    eof: bool,
    /// The generation `Ended` was already sent for.
    ended: Option<u32>,
    /// The signature of the last frame sent, while replays are being watched
    /// for.
    last_signature: Option<u64>,
    /// How many more frames are checked against the one before for a replay.
    watching: u8,
}

impl Seeks {
    /// The state of a stream that has not been seeked: generation 0 is
    /// accepted and its first frame, which mpv has ready while paused at the
    /// start, is labelled 0.
    #[must_use]
    pub fn starting() -> Self {
        Self {
            accepted: Some(0),
            first_frame: Some(Some(0)),
            watching: WATCHED,
            ..Self::default()
        }
    }

    /// Records a request, replacing any that is still waiting, and stops
    /// accepting output until it is carried out.
    pub fn request(&mut self, request: Request) {
        self.desired = Some(request);
        self.accepted = None;
        self.first_frame = None;
        self.eof = false;
    }

    /// The request to send to mpv now, if one is waiting and none is in
    /// flight.
    pub fn next_to_send(&mut self) -> Option<Request> {
        if self.in_flight.is_some() {
            return None;
        }
        let request = self.desired.take()?;
        self.in_flight = Some((request, false));
        Some(request)
    }

    /// mpv announced that the seek in flight started: its frames are new.
    pub fn on_seek_started(&mut self) {
        if let Some((request, started)) = &mut self.in_flight
            && !*started
        {
            *started = true;
            let request = *request;
            self.accepted = Some(request.generation);
            self.first_frame = Some((request.mode == SeekMode::Exact).then_some(request.pts_us));
            self.last_label = None;
            self.eof = false;
            self.last_signature = None;
            self.watch_for_replays();
        }
    }

    /// mpv finished the seek in flight. A seek it never announced, such as
    /// one it merged with the playback it was already doing, is accepted now.
    pub fn on_restart(&mut self) {
        if let Some((request, started)) = self.in_flight.take()
            && !started
        {
            self.accepted = Some(request.generation);
            self.first_frame = Some(None);
            self.last_label = None;
            self.last_signature = None;
            self.watch_for_replays();
        }
    }

    /// Whether output of `generation` may be sent.
    #[must_use]
    pub fn accepts(&self, generation: u32) -> bool {
        self.accepted == Some(generation)
    }

    /// Takes the first-frame marker: `Some(label)` for the first frame of a
    /// generation, where the label is the exact seek's target.
    pub fn take_first_frame(&mut self) -> Option<Option<i64>> {
        self.first_frame.take()
    }

    /// The label for a frame: where mpv displays it (`shown_at`, or the
    /// target of the first frame of an exact seek), never earlier than the
    /// frame before.
    pub fn label(&mut self, first: Option<Option<i64>>, position: Option<i64>) -> i64 {
        let shown_at = match first {
            Some(Some(target)) => target,
            _ => position.unwrap_or(0),
        };
        let label = self
            .last_label
            .map_or(shown_at, |last| shown_at.max(last + 1));
        self.last_label = Some(label);
        label
    }

    /// Starts checking the next few frames for a replay of the one before,
    /// as playback resumes.
    pub const fn watch_for_replays(&mut self) {
        self.watching = WATCHED;
    }

    /// Whether the next frame needs a signature for [`Self::is_replay`].
    #[must_use]
    pub const fn needs_signature(&self) -> bool {
        self.watching > 0
    }

    /// Whether the frame with `signature` is mpv showing the previous frame
    /// again, as it does when playback resumes. libmpv announces it like a new
    /// frame, and sending it would show one picture twice. Only the first
    /// frames after a start, seek or resume are checked, so a still scene is
    /// not thinned out in steady playback.
    pub fn is_replay(&mut self, signature: u64) -> bool {
        self.watching = self.watching.saturating_sub(1);
        let replay = self.last_signature == Some(signature);
        self.last_signature = Some(signature);
        replay
    }

    /// mpv reached the end of the file.
    pub const fn on_end_of_file(&mut self) {
        self.eof = true;
    }

    /// Whether to report the end of `generation` now, once.
    pub fn should_end(&mut self, generation: u32) -> bool {
        let due = self.eof && self.accepts(generation) && self.ended != Some(generation);
        if due {
            self.ended = Some(generation);
        }
        due
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(generation: u32, pts_us: i64, mode: SeekMode) -> Request {
        Request {
            generation,
            pts_us,
            mode,
        }
    }

    #[test]
    fn a_stream_that_was_never_seeked_accepts_generation_zero() {
        let mut seeks = Seeks::starting();
        assert!(seeks.accepts(0));
        assert!(!seeks.accepts(1));
        assert_eq!(seeks.take_first_frame(), Some(Some(0)));
        assert_eq!(seeks.take_first_frame(), None);
    }

    #[test]
    fn frames_are_new_only_once_mpv_announces_the_seek() {
        let mut seeks = Seeks::starting();
        seeks.request(request(1, 10_000_000, SeekMode::Exact));
        // The request alone stops output: pictures from before it are stale.
        assert!(!seeks.accepts(0));
        assert!(!seeks.accepts(1));
        assert_eq!(
            seeks.next_to_send(),
            Some(request(1, 10_000_000, SeekMode::Exact))
        );
        // Sent but not started: mpv may still be showing the old position.
        assert!(!seeks.accepts(1));
        seeks.on_seek_started();
        assert!(seeks.accepts(1));
        assert_eq!(seeks.take_first_frame(), Some(Some(10_000_000)));
        seeks.on_restart();
        assert!(seeks.accepts(1));
        assert_eq!(seeks.take_first_frame(), None);
    }

    #[test]
    fn a_newer_request_waits_for_the_one_in_flight_and_replaces_older_waiting_ones() {
        let mut seeks = Seeks::starting();
        seeks.request(request(1, 1_000_000, SeekMode::Exact));
        seeks.next_to_send().unwrap();
        seeks.on_seek_started();
        seeks.request(request(2, 2_000_000, SeekMode::Exact));
        seeks.request(request(3, 3_000_000, SeekMode::Keyframe));
        // The frames the first seek is still producing are stale to host
        // generation 3, and nothing is sent until mpv finishes the first.
        assert!(!seeks.accepts(1));
        assert!(!seeks.accepts(3));
        assert_eq!(seeks.next_to_send(), None);
        seeks.on_restart();
        assert_eq!(
            seeks.next_to_send(),
            Some(request(3, 3_000_000, SeekMode::Keyframe))
        );
        seeks.on_seek_started();
        assert!(seeks.accepts(3));
        // Generation 2 was never sent and never accepted.
        assert!(!seeks.accepts(2));
        // A keyframe seek has no target to label its first frame with.
        assert_eq!(seeks.take_first_frame(), Some(None));
    }

    #[test]
    fn a_seek_mpv_never_announced_is_accepted_when_it_restarts() {
        let mut seeks = Seeks::starting();
        seeks.request(request(1, 5_000_000, SeekMode::Exact));
        seeks.next_to_send().unwrap();
        seeks.on_restart();
        assert!(seeks.accepts(1));
        assert_eq!(seeks.take_first_frame(), Some(None));
        // Events with nothing in flight change nothing.
        seeks.on_seek_started();
        seeks.on_restart();
        assert!(seeks.accepts(1));
    }

    #[test]
    fn labels_follow_the_display_time_and_never_go_backwards() {
        let mut seeks = Seeks::starting();
        assert_eq!(seeks.label(Some(Some(0)), Some(67_000)), 0);
        assert_eq!(seeks.label(None, Some(100_000)), 100_000);
        assert_eq!(seeks.label(None, Some(100_000)), 100_001);
        assert_eq!(seeks.label(None, Some(50_000)), 100_002);
        assert_eq!(seeks.label(None, None), 100_003);
        seeks.request(request(1, 7_000_000, SeekMode::Exact));
        seeks.next_to_send().unwrap();
        seeks.on_seek_started();
        let first = seeks.take_first_frame();
        assert_eq!(seeks.label(first, Some(7_067_000)), 7_000_000);
    }

    #[test]
    fn a_picture_shown_again_in_the_first_frames_is_a_replay() {
        let mut seeks = Seeks::starting();
        // The paused first frame, then mpv announcing it again on resume.
        assert!(seeks.needs_signature());
        assert!(!seeks.is_replay(7));
        assert!(seeks.is_replay(7));
        assert!(!seeks.is_replay(8));
        // Three frames have been checked: steady playback hashes nothing.
        assert!(!seeks.needs_signature());
        // A resume starts watching again and remembers the picture on show.
        seeks.watch_for_replays();
        assert!(seeks.needs_signature());
        assert!(seeks.is_replay(8));
        // A seek forgets it: the same picture after a seek is a new frame.
        seeks.watch_for_replays();
        seeks.request(request(1, 0, SeekMode::Exact));
        seeks.next_to_send().unwrap();
        seeks.on_seek_started();
        assert!(seeks.needs_signature());
        assert!(!seeks.is_replay(8));
    }

    #[test]
    fn the_end_is_reported_once_per_generation_and_only_when_accepted() {
        let mut seeks = Seeks::starting();
        assert!(!seeks.should_end(0));
        seeks.on_end_of_file();
        assert!(!seeks.should_end(1));
        assert!(seeks.should_end(0));
        assert!(!seeks.should_end(0));
        seeks.request(request(1, 0, SeekMode::Exact));
        // A new request clears the end of file.
        seeks.next_to_send().unwrap();
        seeks.on_seek_started();
        assert!(!seeks.should_end(1));
        seeks.on_end_of_file();
        assert!(seeks.should_end(1));
    }
}
