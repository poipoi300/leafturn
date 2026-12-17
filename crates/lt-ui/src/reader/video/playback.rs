//! A video page playing on the reader's canvas (Linux).
//!
//! The viewer presses play on the page's transport bar. The reader charges
//! the stream's shared memory to the decode service like an animation, then
//! starts the page's stream worker off the UI thread and hands the bound
//! session to the page's [`VideoPage`]. While a stream exists a frame loop
//! copies each due picture off the UI thread and offers it to the page's
//! atlas, which draws it over the poster as it draws an animation's frames.
//!
//! Stopping a session joins its threads and reaps its worker, so no session
//! is ever stopped on the UI thread: each lives in a [`Player`] whose drop
//! interrupts the worker and stops it on a thread of its own. Leaving the
//! page, a page move, a rotated or filtered view, the strip, a failure or
//! closing the window all end in that drop, and the poster shows again.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::time::Duration;

use gpui_kit::{
    Bounds, ClickEvent, Context, CursorStyle, FocusHandle, Hsla, InteractiveElement as _,
    IntoElement, KeyDownEvent, Keystroke, MouseButton, MouseDownEvent, ParentElement as _, Pixels,
    RenderImage, Role, StatefulInteractiveElement as _, Styled as _, Task, Toggled, Window, canvas,
    div, px, relative,
};
use lt_format_api::stream::{
    AudioFormat, ClockMaster, FrameLayout, SLOTS, SeekMode, StreamCaps, TrackKind,
};
use lt_format_host::stream::{MediaSession, StreamCancel};
use lt_sched::still::{Bytes, Device, Work};

use super::{PageVideo, Phase, Stream, Streams, Ticks, VideoPage, bind};
use crate::reader::ReaderView;
use crate::reader::animation::MotionPixels;
use crate::reader::decode::{DecodeFailure, DecodeService, MotionLease, MotionWork};
use crate::reader::theme::alpha;

/// Longest edge of the pictures a page's stream delivers. Larger videos are
/// scaled down by the worker; the atlas stretches pictures over the page.
pub(in crate::reader) const MAX_EDGE: u32 = 2048;

/// What the player asks of the audio output.
const AUDIO: AudioFormat = AudioFormat {
    sample_rate: 48_000,
    channels: 2,
};

/// How far ahead of the clock the worker may write audio.
const AUDIO_LEAD_MS: u32 = 400;

/// Bounds of the wait between two looks at a playing stream.
const SOONEST: Duration = Duration::from_millis(2);
const LATEST: Duration = Duration::from_millis(33);

/// How often a paused stream is looked at until a seek's picture shows.
const SETTLE: Duration = Duration::from_millis(50);
/// How far an arrow key moves the focused seek bar.
const SEEK_STEP_US: i64 = 5_000_000;

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

/// A bound session, stopped on a thread of its own when the last holder
/// drops it.
pub(in crate::reader) struct Player {
    session: Option<MediaSession>,
    cancel: Arc<StreamCancel>,
    /// The seek generation whose first picture has not been shown, or 0.
    awaited: AtomicU32,
    duration_us: Option<i64>,
    lease: Option<Arc<MotionLease>>,
    finished: Option<async_channel::Sender<()>>,
}

impl Player {
    fn session(&self) -> &MediaSession {
        self.session
            .as_ref()
            .expect("a player holds its session until dropped")
    }

    /// The picture due now, copied out of the worker's slot, which goes
    /// back to the worker before this returns.
    fn next_picture(&self) -> Option<Arc<RenderImage>> {
        let lease = self.session().next_frame()?;
        let image = Arc::new(crate::video::render_image(&lease));
        let generation = lease.generation();
        drop(lease);
        let awaited = self.awaited.load(Ordering::Acquire);
        if awaited != 0 && generation >= awaited {
            let _ = self
                .awaited
                .compare_exchange(awaited, 0, Ordering::AcqRel, Ordering::Acquire);
        }
        Some(image)
    }

    /// Whether a seek's picture is still to come: none comes once the
    /// stream ended or failed after the seek.
    fn settling(&self) -> bool {
        let session = self.session();
        self.awaited.load(Ordering::Acquire) != 0 && !session.ended() && session.error().is_none()
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.cancel.cancel();
        let session = self.session.take();
        let lease = self.lease.take();
        let finished = self.finished.take();
        // Stopping joins the session's threads and reaps its worker. Should
        // no thread start, the closure is dropped here and stops it inline.
        let _ = std::thread::Builder::new()
            .name("lt-video-stop".into())
            .spawn(move || {
                drop(session);
                // The charge outlives the memory it stands for, and
                // navigation waits for both.
                drop(lease);
                drop(finished);
            });
    }
}

fn message(error: impl std::fmt::Display) -> String {
    error.to_string()
}

impl Stream for Arc<Player> {
    fn play(&self) -> Result<(), String> {
        self.session().play().map_err(message)
    }

    fn pause(&self) -> Result<(), String> {
        self.session().pause().map_err(message)
    }

    fn seek(&self, pts_us: i64) -> Result<(), String> {
        let generation = self
            .session()
            .seek(pts_us, SeekMode::Exact)
            .map_err(message)?;
        self.awaited.store(generation.max(1), Ordering::Release);
        Ok(())
    }

    fn set_rate(&self, milli: u32) -> Result<(), String> {
        self.session()
            .set_playback_rate(milli)
            .map(drop)
            .map_err(message)
    }

    fn set_volume(&self, volume: f32) {
        self.session().set_volume(volume);
    }

    fn set_muted(&self, muted: bool) {
        self.session().set_muted(muted);
    }

    fn select(&self, kind: TrackKind, id: Option<u32>) -> Result<(), String> {
        self.session()
            .select_track(kind, id)
            .map(drop)
            .map_err(message)
    }

    fn clock_us(&self) -> i64 {
        self.session().clock_us()
    }

    fn ended(&self) -> bool {
        self.session().ended()
    }

    fn failure(&self) -> Option<String> {
        self.session().error().map(|error| error.to_string())
    }
}

/// Hands the page the session a background start made.
#[derive(Default)]
pub(in crate::reader) struct Handoff(Option<Result<Arc<Player>, String>>);

impl Streams for Handoff {
    type Stream = Arc<Player>;

    fn start(&mut self) -> Result<Arc<Player>, String> {
        self.0
            .take()
            .unwrap_or_else(|| Err("The video did not start".into()))
    }
}

/// The frame loop does the page's ticking.
pub(in crate::reader) struct Untimed;

impl Ticks for Untimed {
    type Ticking = ();

    fn start(&mut self) {}
}

/// A start in progress. Dropping it gives the start up.
struct Starting {
    task: Option<Task<()>>,
    cancel: Arc<StreamCancel>,
    stopped: Arc<AtomicBool>,
}

impl Starting {
    /// The start finished: nothing is left to give up.
    fn finish(mut self) {
        if let Some(task) = self.task.take() {
            task.detach();
        }
        self.stopped = Arc::new(AtomicBool::new(false));
        self.cancel = Arc::new(StreamCancel::default());
    }
}

impl Drop for Starting {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Release);
        self.cancel.cancel();
    }
}

/// One video page's playback in the reader.
pub(in crate::reader) struct VideoPlayback {
    id: u64,
    page: VideoPage<Handoff, Untimed>,
    starting: Option<Starting>,
    frames: Option<Task<()>>,
    /// The picture last offered to the atlas.
    shown: Option<Arc<RenderImage>>,
    /// Closes once the last start's session and charge are gone.
    finished: Vec<async_channel::Receiver<()>>,
    /// Where the seek bar was laid out.
    track: Rc<Cell<Option<Bounds<Pixels>>>>,
}

impl Default for VideoPlayback {
    fn default() -> Self {
        Self {
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            page: VideoPage::new(Handoff::default(), Untimed),
            starting: None,
            frames: None,
            shown: None,
            finished: Vec::new(),
            track: Rc::default(),
        }
    }
}

impl VideoPlayback {
    /// Gives the playback up, returning what closes once each session it
    /// started has stopped and released its charge.
    pub(in crate::reader) fn retire(self) -> Vec<async_channel::Receiver<()>> {
        self.finished
    }

    #[cfg(test)]
    pub(in crate::reader) fn phase(&self) -> &Phase {
        self.page.phase()
    }

    #[cfg(test)]
    pub(in crate::reader) fn is_starting(&self) -> bool {
        self.starting.is_some()
    }
}

/// The box a page's pictures fit: the poster's size, at most [`MAX_EDGE`]
/// on its longer side, and at least one pixel on each.
#[must_use]
pub(in crate::reader) fn frame_box(width: u32, height: u32) -> (u32, u32) {
    let (width, height) = (width.max(1), height.max(1));
    let longest = width.max(height);
    if longest <= MAX_EDGE {
        return (width, height);
    }
    let scale = |side: u32| {
        u32::try_from(u64::from(side) * u64::from(MAX_EDGE) / u64::from(longest))
            .unwrap_or(MAX_EDGE)
            .max(1)
    };
    (scale(width), scale(height))
}

/// Host memory a stream of `frame_box` pictures holds: the shared slots
/// and the copy in flight to the atlas.
#[must_use]
pub(in crate::reader) fn stream_bytes(frame_box: (u32, u32)) -> u64 {
    let picture = u64::from(frame_box.0) * u64::from(frame_box.1) * 4;
    FrameLayout::new(frame_box.0, frame_box.1, SLOTS)
        .map_or(picture * u64::from(SLOTS), |layout| layout.total_bytes())
        + picture
}

/// `seconds` as `m:ss`, or `h:mm:ss` from an hour.
#[must_use]
pub(in crate::reader) fn clock_text(us: i64) -> String {
    let seconds = us.max(0) / 1_000_000;
    let (hours, minutes, seconds) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

/// How far `keystroke` moves the focused seek bar: Left and Right step
/// back and forth, other keys leave it.
#[must_use]
pub(in crate::reader) fn seek_step(keystroke: &Keystroke) -> Option<i64> {
    if keystroke.modifiers.modified() {
        return None;
    }
    match keystroke.key.as_str() {
        "left" => Some(-SEEK_STEP_US),
        "right" => Some(SEEK_STEP_US),
        _ => None,
    }
}

/// The media time a press at `x` on a seek bar laid out at `track` asks
/// for, clamped to the media.
#[must_use]
pub(in crate::reader) fn seek_target(track: Bounds<Pixels>, x: Pixels, duration_us: i64) -> i64 {
    let width = f64::from(f32::from(track.size.width));
    if width <= 0.0 || duration_us <= 0 {
        return 0;
    }
    let fraction = (f64::from(f32::from(x - track.origin.x)) / width).clamp(0.0, 1.0);
    #[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
    // A fraction of a duration that fits an i64.
    let target = (fraction * duration_us as f64).round() as i64;
    target
}

fn failure_text(failure: &DecodeFailure) -> String {
    match failure {
        DecodeFailure::Page(reason) => reason.clone(),
        other => format!("{other:?}"),
    }
}

/// Charges a stream's memory to the decode service and keeps the charge
/// until the lease drops.
async fn charge(
    service: &DecodeService,
    bytes: u64,
    stopped: &Arc<AtomicBool>,
) -> Result<Arc<MotionLease>, DecodeFailure> {
    let charged: MotionWork = Arc::new(move |cancelled| {
        if cancelled.load(Ordering::Acquire) {
            return Err(DecodeFailure::Page("Video cancelled".into()));
        }
        Ok((MotionPixels::Size(bytes), bytes))
    });
    service
        .motion(
            Work {
                data: charged,
                device: Device::Memory,
                service: 0,
                cpu: 1,
                bytes: Bytes {
                    input: 0,
                    scratch: 0,
                    output: bytes,
                },
            },
            None,
            Arc::clone(stopped),
        )
        .await
}

/// Starts and binds `video`'s stream. Blocks: runs off the UI thread.
fn start(
    video: &dyn PageVideo,
    frame_box: (u32, u32),
    cancel: Arc<StreamCancel>,
    lease: Option<Arc<MotionLease>>,
    finished: async_channel::Sender<()>,
) -> Result<Arc<Player>, String> {
    let prepared = video.prepare(&cancel)?;
    let duration_us = prepared.info().duration_us;
    let caps = StreamCaps {
        max_width: frame_box.0,
        max_height: frame_box.1,
        max_fps: 0,
        audio: Some(AUDIO),
        audio_lead_ms: AUDIO_LEAD_MS,
        clock: ClockMaster::Host,
    };
    let session = bind(prepared, caps, || video.sink(AUDIO)).map_err(message)?;
    Ok(Arc::new(Player {
        session: Some(session),
        cancel,
        awaited: AtomicU32::new(0),
        duration_us,
        lease,
        finished: Some(finished),
    }))
}

impl ReaderView {
    /// The slot showing the playback `id`.
    fn video_slot(&self, id: u64) -> Option<usize> {
        self.visible.iter().position(|page| {
            page.as_ref()
                .and_then(|page| page.video.as_ref())
                .is_some_and(|video| video.id == id)
        })
    }

    fn video_mut(&mut self, id: u64) -> Option<&mut VideoPlayback> {
        let slot = self.video_slot(id)?;
        self.visible[slot].as_mut()?.video.as_mut()
    }

    /// Whether the page in `slot` can show a stream's pictures now: settled,
    /// in page mode, and drawn from its atlas.
    fn video_can_show(&self, slot: usize, composited: bool) -> bool {
        !self.strip.enabled
            && !composited
            && !self.page_moving()
            && self
                .visible
                .get(slot)
                .and_then(Option::as_ref)
                .is_some_and(|page| page.video_source.is_some() && page.drawn.is_some())
    }

    /// Plays or pauses the video page in `slot`. A press while the stream
    /// starts gives the start up.
    pub(in crate::reader) fn toggle_video(
        &mut self,
        slot: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.video_can_show(slot, false) {
            return;
        }
        let Some(page) = self.visible[slot].as_mut() else {
            return;
        };
        let playback = page.video.get_or_insert_with(VideoPlayback::default);
        if playback.starting.take().is_some() {
            cx.notify();
            return;
        }
        if matches!(playback.page.phase(), Phase::Poster | Phase::Failed(_)) {
            self.start_video(slot, window, cx);
        } else {
            playback.page.toggle();
            let id = playback.id;
            self.run_video_frames(id, window, cx);
        }
        cx.notify();
    }

    /// Silences or restores the video page in `slot`.
    pub(in crate::reader) fn toggle_video_mute(&mut self, slot: usize, cx: &mut Context<Self>) {
        let Some(page) = self.visible.get_mut(slot).and_then(Option::as_mut) else {
            return;
        };
        if page.video_source.is_none() {
            return;
        }
        let playback = page.video.get_or_insert_with(VideoPlayback::default);
        let muted = playback.page.choices().muted;
        playback.page.set_muted(!muted);
        cx.notify();
    }

    /// Moves the video page in `slot` to `pts_us`.
    pub(in crate::reader) fn seek_video(
        &mut self,
        slot: usize,
        pts_us: i64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(playback) = self
            .visible
            .get_mut(slot)
            .and_then(Option::as_mut)
            .and_then(|page| page.video.as_mut())
        else {
            return;
        };
        playback.page.seek(pts_us);
        let id = playback.id;
        self.run_video_frames(id, window, cx);
        cx.notify();
    }

    fn start_video(&mut self, slot: usize, window: &mut Window, cx: &mut Context<Self>) {
        let service = self.scheduled.then(|| cx.global::<DecodeService>().clone());
        let executor = cx.background_executor().clone();
        let Some(page) = self.visible[slot].as_mut() else {
            return;
        };
        let Some(source) = page.video_source.clone() else {
            return;
        };
        let pyramid = page.model.read(cx).source().pyramid();
        let frame_box = frame_box(pyramid.width(), pyramid.height());
        let Some(playback) = page.video.as_mut() else {
            return;
        };
        let id = playback.id;
        let cancel = Arc::new(StreamCancel::default());
        let stopped = Arc::new(AtomicBool::new(false));
        let (finished, done) = async_channel::bounded(1);
        let (starting_cancel, starting_stopped) = (Arc::clone(&cancel), Arc::clone(&stopped));
        let task = cx.spawn_in(window, async move |view, cx| {
            let lease = match service {
                Some(service) => match charge(&service, stream_bytes(frame_box), &stopped).await {
                    Ok(lease) => Some(lease),
                    Err(failure) => {
                        let failed = Err(failure_text(&failure));
                        let _ = view.update_in(cx, |view, window, cx| {
                            view.video_started(id, failed, window, cx);
                        });
                        return;
                    }
                },
                None => None,
            };
            let started = executor
                .spawn(async move { start(source.as_ref(), frame_box, cancel, lease, finished) })
                .await;
            // A page left meanwhile drops the session here, off this thread.
            let _ = view.update_in(cx, |view, window, cx| {
                view.video_started(id, started, window, cx);
            });
        });
        playback.starting = Some(Starting {
            task: Some(task),
            cancel: starting_cancel,
            stopped: starting_stopped,
        });
        playback.finished.retain(|done| !done.is_closed());
        playback.finished.push(done);
    }

    fn video_started(
        &mut self,
        id: u64,
        started: Result<Arc<Player>, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(playback) = self.video_mut(id) else {
            return;
        };
        let Some(starting) = playback.starting.take() else {
            return;
        };
        starting.finish();
        playback.page.streams.0 = Some(started);
        playback.page.play();
        if playback.page.phase() == &Phase::Playing {
            self.run_video_frames(id, window, cx);
        }
        cx.notify();
    }

    /// (Re)starts the loop that shows `id`'s pictures while its stream runs.
    fn run_video_frames(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let executor = cx.background_executor().clone();
        let task = cx.spawn_in(window, async move |view, cx| {
            loop {
                let Ok(Some(player)) =
                    view.update_in(cx, |view, window, _| view.video_player(id, window))
                else {
                    return;
                };
                let picture = executor.spawn(async move { player.next_picture() }).await;
                let Ok(Some(wait)) = view.update_in(cx, |view, window, cx| {
                    view.show_video_picture(id, picture, window, cx)
                }) else {
                    return;
                };
                executor.timer(wait).await;
            }
        });
        if let Some(playback) = self.video_mut(id) {
            playback.frames = Some(task);
        }
    }

    /// `id`'s running stream. Without one, as after a failed press, its
    /// last picture goes and the poster shows again.
    fn video_player(&mut self, id: u64, window: &mut Window) -> Option<Arc<Player>> {
        let slot = self.video_slot(id)?;
        let page = self.visible[slot].as_mut()?;
        let playback = page.video.as_mut()?;
        let player = playback.page.stream().cloned();
        if player.is_none() && playback.shown.take().is_some() {
            page.atlas.borrow_mut().clear_frames(window);
            // The poster will be on screen after the redraw.
            self.output = None;
        }
        player
    }

    /// Offers `picture` to the page's atlas and checks the stream; returns
    /// how long until the next look, or `None` to stop looking.
    fn show_video_picture(
        &mut self,
        id: u64,
        picture: Option<Arc<RenderImage>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Duration> {
        let slot = self.video_slot(id)?;
        let page = self.visible[slot].as_mut()?;
        let playback = page.video.as_mut()?;
        if let Some(image) = picture {
            let mut atlas = page.atlas.borrow_mut();
            if let Some(previous) = playback.shown.replace(Arc::clone(&image)) {
                atlas.forget_frames([&previous], window);
            }
            atlas.offer_frame(image, None);
            cx.notify();
        }
        let before = playback.page.phase().clone();
        playback.page.tick();
        if playback.page.phase() != &before {
            cx.notify();
        }
        match playback.page.phase() {
            Phase::Playing => Some(
                playback
                    .page
                    .stream()
                    .and_then(|player| player.session().until_next_frame())
                    .map_or(SOONEST * 4, |wait| wait.clamp(SOONEST, LATEST)),
            ),
            Phase::Paused | Phase::Ended
                if playback
                    .page
                    .stream()
                    .is_some_and(|player| player.settling()) =>
            {
                Some(SETTLE)
            }
            Phase::Failed(_) => {
                playback.shown = None;
                page.atlas.borrow_mut().clear_frames(window);
                // The poster will be on screen after the redraw.
                self.output = None;
                None
            }
            _ => None,
        }
    }

    /// Ends the playback of every page that can no longer show it: its
    /// poster shows again. Keys pressed on a transport bar that went with
    /// its page go to the reader.
    pub(in crate::reader) fn sync_videos(
        &mut self,
        composited: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        for slot in 0..self.visible.len() {
            if self.video_can_show(slot, composited) {
                continue;
            }
            if let Some(page) = self.visible[slot].as_mut()
                && page.video.take().is_some()
            {
                page.atlas.borrow_mut().clear_frames(window);
            }
        }
        if self.video_transport_slot().is_none()
            && self
                .video_focus
                .iter()
                .any(|focus| focus.is_focused(window))
        {
            self.focus.focus(window, cx);
        }
    }

    /// The first visible video page that can play, which the transport bar
    /// drives.
    pub(in crate::reader) fn video_transport_slot(&self) -> Option<usize> {
        (0..self.visible.len()).find(|&slot| self.video_can_show(slot, false))
    }

    /// The transport bar of the first visible video page, if any.
    pub(in crate::reader) fn video_transport(
        &self,
        ink: Hsla,
        surface: Hsla,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        let slot = self.video_transport_slot()?;
        let page = self.visible[slot].as_ref()?;
        let video = page.video.as_ref();
        let phase = video.map_or(&Phase::Poster, |video| video.page.phase());
        let starting = video.is_some_and(|video| video.starting.is_some());
        let player = video.and_then(|video| video.page.stream());
        let position = video.map_or(0, |video| video.page.position_us());
        let duration = player.and_then(|player| player.duration_us);
        let muted = video.is_some_and(|video| video.page.choices().muted);
        let playing = phase == &Phase::Playing;
        let label = if starting {
            crate::i18n::STOP
        } else if playing {
            crate::i18n::PAUSE
        } else {
            crate::i18n::PLAY
        };
        let metrics = self.appearance.metrics();
        let button = |id: &'static str, focus: &FocusHandle, text: gpui_kit::SharedString| {
            div()
                .id(id)
                .track_focus(focus)
                .role(Role::Button)
                .aria_label(text.clone())
                .cursor(CursorStyle::PointingHand)
                .flex_shrink_0()
                .px_2()
                .h(px(metrics.text_button))
                .min_w(px(metrics.min_target))
                .flex()
                .items_center()
                .justify_center()
                .rounded_md()
                .border_2()
                .border_color(ink.opacity(alpha::RULE))
                .hover(move |style| style.border_color(ink.opacity(alpha::HOVER_BORDER)))
                .focus_visible(move |style| style.border_color(ink))
                .child(text)
        };
        let play =
            button("video-play", &self.video_focus[0], label.shared()).on_click(cx.listener(
                move |reader, _: &ClickEvent, window, cx| reader.toggle_video(slot, window, cx),
            ));
        let mute = button(
            "video-mute",
            &self.video_focus[2],
            crate::i18n::MUTE.shared(),
        )
        .aria_toggled(if muted { Toggled::True } else { Toggled::False })
        .on_click(cx.listener(move |reader, _: &ClickEvent, _, cx| {
            reader.toggle_video_mute(slot, cx);
        }));
        let status = match phase {
            Phase::Failed(reason) => reason.clone(),
            _ if starting => format!("{}…", crate::i18n::VIDEO.get()),
            _ => match duration {
                Some(duration) => format!("{} / {}", clock_text(position), clock_text(duration)),
                None => clock_text(position),
            },
        };
        let mut bar = div()
            .id("video-transport")
            .occlude()
            .absolute()
            .left_0()
            .right_0()
            .bottom_0()
            .m_2()
            .p_1()
            .gap_2()
            .flex()
            .items_center()
            .rounded_md()
            .bg(surface)
            .text_color(ink)
            // Enter and Space press the focused button, not the page's keys.
            .on_key_down(|event: &KeyDownEvent, _, cx| {
                let key = event.keystroke.key.as_str();
                if matches!(key, "enter" | "space") && !event.keystroke.modifiers.modified() {
                    cx.stop_propagation();
                }
            })
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .child(play)
            .child(div().flex_shrink_0().child(status));
        // The seek bar keeps its place, and its focus, while no length is
        // known; it moves nothing then.
        let mut seek = div()
            .id("video-seek")
            .track_focus(&self.video_focus[1])
            .role(Role::Slider)
            .aria_label(crate::i18n::VIDEO.shared())
            .relative()
            .flex_1()
            .min_w_0()
            .h(px(16.0))
            .border_2()
            .rounded_md()
            .border_color(ink.opacity(0.0))
            .focus_visible(move |style| style.border_color(ink));
        if let (Some(duration), Some(video)) = (duration.filter(|&d| d > 0), video) {
            let track = Rc::clone(&video.track);
            let laid_out = Rc::clone(&video.track);
            #[allow(clippy::cast_precision_loss)]
            // A share of the media shown, far inside f32.
            let shown = position.clamp(0, duration) as f32 / duration as f32;
            seek = seek
                .aria_value(format!(
                    "{} / {}",
                    clock_text(position),
                    clock_text(duration)
                ))
                .cursor(CursorStyle::PointingHand)
                .child(
                    canvas(move |area, _, _| laid_out.set(Some(area)), |_, (), _, _| {})
                        .absolute()
                        .size_full(),
                )
                .child(
                    div()
                        .absolute()
                        .left_0()
                        .right_0()
                        .top(px(6.0))
                        .h(px(4.0))
                        .rounded_full()
                        .bg(ink.opacity(alpha::RULE)),
                )
                .child(
                    div()
                        .absolute()
                        .left_0()
                        .top(px(6.0))
                        .h(px(4.0))
                        .w(relative(shown))
                        .rounded_full()
                        .bg(ink),
                )
                .on_key_down(
                    cx.listener(move |reader, event: &KeyDownEvent, window, cx| {
                        let Some(step) = seek_step(&event.keystroke) else {
                            return;
                        };
                        cx.stop_propagation();
                        let target = (position + step).clamp(0, duration);
                        reader.seek_video(slot, target, window, cx);
                    }),
                )
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |reader, event: &MouseDownEvent, window, cx| {
                        cx.stop_propagation();
                        let Some(track) = track.get() else {
                            return;
                        };
                        let target = seek_target(track, event.position.x, duration);
                        reader.seek_video(slot, target, window, cx);
                    }),
                );
        }
        bar = bar.child(seek);
        Some(bar.child(mute))
    }
}

#[cfg(test)]
mod tests;
