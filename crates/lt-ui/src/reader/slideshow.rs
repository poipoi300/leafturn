//! Slideshow playback controller for [`ReaderView`].
//!
//! Wraps the pure [`lt_core::slideshow::Slideshow`] state machine and manages a
//! single GPUI background timer task. The timer is armed ONLY while
//! [`Slideshow::needs_timer`] is true and is dropped immediately on pause,
//! stop, end-of-book stop, user interaction (when `pause_on_interaction` is
//! enabled), book close, or while a dialog holds the page
//! ([`ReaderView::hold_slideshow`]), ensuring zero idle wakeups.

use gpui_kit::{Context, Task, Window};
use lt_command::{Argument, CommandId, Invocation, ToggleMode};
use lt_core::slideshow::{
    Slideshow, SlideshowAction, SlideshowConfig, SlideshowDirection, SlideshowState,
};
use lt_settings::native::SlideShowSettings;

use super::{Command, ReaderView};

/// Reader-owned slideshow playback state and its optional timer task.
pub(super) struct SlideshowController {
    model: Slideshow,
    timer: Option<Task<()>>,
    /// How many open dialogs act on the shown page; the timer stays unarmed
    /// while any is open.
    holds: usize,
}

impl SlideshowController {
    pub const fn new(settings: SlideShowSettings) -> Self {
        Self {
            model: Slideshow::new(settings.to_config()),
            timer: None,
            holds: 0,
        }
    }

    pub const fn is_playing(&self) -> bool {
        self.model.is_playing()
    }

    pub const fn state(&self) -> SlideshowState {
        self.model.state()
    }

    pub const fn config(&self) -> SlideshowConfig {
        self.model.config()
    }

    pub const fn has_timer(&self) -> bool {
        self.timer.is_some()
    }
}

impl ReaderView {
    /// Whether slideshow playback is currently running.
    #[must_use]
    pub const fn is_slideshow_playing(&self) -> bool {
        self.slideshow.is_playing()
    }

    /// Current slideshow lifecycle state (`Stopped`, `Playing`, or `Paused`).
    #[must_use]
    pub const fn slideshow_state(&self) -> SlideshowState {
        self.slideshow.state()
    }

    /// Active slideshow configuration.
    #[must_use]
    pub const fn slideshow_config(&self) -> SlideshowConfig {
        self.slideshow.config()
    }

    /// Whether a slideshow timer task is currently armed. Always `false` when
    /// stopped, paused, or held by an open dialog.
    #[must_use]
    pub const fn has_active_slideshow_timer(&self) -> bool {
        self.slideshow.has_timer()
    }

    /// Dispatches `slideshow.toggle`, `slideshow.play` and `slideshow.pause`.
    pub fn dispatch_slideshow(
        &mut self,
        command: Invocation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let page_count = if self.commands.is_closed() {
            0
        } else {
            self.frame.map_or(0, |(_, count)| count.get())
        };
        let generation = self.slideshow.model.generation();
        match (command.id(), command.argument()) {
            (CommandId::ToggleSlideshow, Some(Argument::Toggle(ToggleMode::Off)))
            | (CommandId::PauseSlideshow, _) => {
                self.slideshow.model.pause();
            }
            (CommandId::ToggleSlideshow, Some(Argument::Toggle(ToggleMode::On)))
            | (CommandId::PlaySlideshow, _) => {
                if !self.slideshow.model.play(page_count) {
                    return false;
                }
            }
            (CommandId::ToggleSlideshow, _) => {
                if page_count == 0 && !self.slideshow.is_playing() {
                    return false;
                }
                self.slideshow.model.toggle(page_count);
            }
            _ => return false,
        }
        if self.slideshow.model.generation() != generation {
            self.sync_slideshow_timer(window, cx);
            self.restate_palette(window, cx);
            cx.notify();
        }
        true
    }

    /// Applies updated `[SlideShow]` settings live.
    pub(super) fn apply_slideshow_settings(
        &mut self,
        settings: SlideShowSettings,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        self.apply_slideshow_config(settings.to_config(), window, cx);
    }

    pub(super) fn apply_slideshow_config(
        &mut self,
        config: SlideshowConfig,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let before = self.slideshow.model.generation();
        if self.slideshow.model.set_config(config) {
            if !self.slideshow.model.needs_timer() {
                self.slideshow.timer = None;
            } else if self.slideshow.model.generation() != before {
                self.sync_slideshow_timer(window, cx);
            }
            cx.notify();
        }
    }

    /// Pauses playback when the user manually interacts with the reader and
    /// `pause_on_interaction` is enabled, dropping the timer immediately.
    pub(super) fn pause_slideshow_on_interaction(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if self.slideshow.model.on_user_interaction() {
            self.slideshow.timer = None;
            self.restate_palette(window, cx);
            cx.notify();
        }
    }

    /// Stops playback and drops any armed timer immediately when the current
    /// book closes or is replaced.
    pub(super) fn stop_slideshow_for_close(&mut self) {
        self.slideshow.model.on_book_closed();
        self.slideshow.timer = None;
    }

    /// Arms a single one-shot timer if and only if `model.needs_timer()` is
    /// true; drops any existing timer otherwise.
    fn sync_slideshow_timer(&mut self, window: &Window, cx: &mut Context<Self>) {
        if !self.slideshow.model.needs_timer()
            || self.slideshow.holds > 0
            || (!self.strip.enabled && self.completed_intent != self.intent)
            || self.strip.navigation_pending
        {
            self.slideshow.timer = None;
            return;
        }
        let Some(delay) = self.slideshow.model.next_delay() else {
            self.slideshow.timer = None;
            return;
        };
        let generation = self.slideshow.model.generation();
        let timer = cx.background_executor().timer(delay);
        self.slideshow.timer = Some(cx.spawn_in(window, async move |reader, cx| {
            timer.await;
            let _ = reader.update_in(cx, |reader, window, cx| {
                reader.on_slideshow_tick(generation, window, cx);
            });
        }));
    }

    /// Keeps playback from turning the page while a dialog acts on it,
    /// whatever the pause-on-interaction setting says. Playback stays in its
    /// state; only its timer waits for [`Self::release_slideshow`].
    pub(super) fn hold_slideshow(&mut self) {
        self.slideshow.holds += 1;
        self.slideshow.timer = None;
    }

    /// Ends one [`Self::hold_slideshow`], restarting the interval once none
    /// is left.
    pub(super) fn release_slideshow(&mut self, window: &Window, cx: &mut Context<Self>) {
        self.slideshow.holds = self
            .slideshow
            .holds
            .checked_sub(1)
            .expect("a slideshow hold is released once");
        self.sync_slideshow_timer(window, cx);
    }

    pub(super) fn resume_slideshow_after_turn(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self.slideshow.timer.is_none() && self.slideshow.model.needs_timer() {
            self.sync_slideshow_timer(window, cx);
        }
    }

    fn on_slideshow_tick(&mut self, generation: u64, window: &mut Window, cx: &mut Context<Self>) {
        if self.slideshow.model.generation() != generation || !self.slideshow.model.is_playing() {
            if !self.slideshow.model.needs_timer() {
                self.slideshow.timer = None;
            }
            return;
        }
        // Clear the finished handle before deciding whether to re-arm.
        self.slideshow.timer = None;
        if (!self.strip.enabled && self.completed_intent != self.intent)
            || self.strip.navigation_pending
        {
            return;
        }
        let Some((_, count)) = self.frame else {
            self.slideshow.model.stop();
            self.restate_palette(window, cx);
            cx.notify();
            return;
        };
        let page_count = count.get();
        let direction = self.slideshow.model.config().direction;
        let turn = direction.turn();
        let can_advance = if self.strip.enabled {
            self.strip.can_step(turn, self.transforms.book.read_order)
        } else {
            self.can_turn(turn, self.turn_unit)
        };
        let action = self.slideshow.model.tick(can_advance, page_count);
        match action {
            SlideshowAction::Advance(turn) => {
                if self.strip.enabled {
                    self.strip_step(turn, window, cx);
                } else {
                    self.queue_navigation(Command::Turn(turn, self.turn_unit), window, cx);
                }
            }
            SlideshowAction::WrapToFirst => {
                if self.strip.enabled {
                    self.strip_jump_to(0, window, cx);
                } else {
                    self.queue_navigation(Command::Jump(0, None), window, cx);
                }
            }
            SlideshowAction::WrapToLast => {
                if self.strip.enabled {
                    self.strip_jump_to(page_count - 1, window, cx);
                } else {
                    self.queue_navigation(Command::Jump(page_count - 1, None), window, cx);
                }
            }
            SlideshowAction::StopAtEnd => {
                let notice = match direction {
                    SlideshowDirection::Forward => "Last page",
                    SlideshowDirection::Backward => "First page",
                };
                self.post_notice(notice, cx);
            }
            SlideshowAction::None => {}
        }
        self.sync_slideshow_timer(window, cx);
        self.restate_palette(window, cx);
        cx.notify();
    }
}
