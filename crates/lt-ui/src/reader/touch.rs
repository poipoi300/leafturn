//! Single-finger input over the page. GPUI offers a contact at touchdown and
//! only supplies its two-dimensional motion if the reader claims it then.
//! Chrome retains GPUI's normal tap, scroll, and long-press handling.

use gpui_kit::{
    Context, DispatchPhase, GestureTuning, HitboxBehavior, IntoElement, Styled as _,
    TouchDragEvent, TouchPhase, Window, canvas,
};
use lt_input::{TapArea, mouse::Point};

use super::{
    ReaderView,
    input::{modifiers, point},
};

impl ReaderView {
    pub(super) fn touch_target(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let reader = cx.entity().downgrade();
        canvas(
            |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
            move |_, hitbox, window, _| {
                window.on_mouse_event(move |event: &TouchDragEvent, phase, window, cx| {
                    if event.phase == TouchPhase::Started {
                        if phase == DispatchPhase::Capture {
                            // A fresh contact replaces an unclaimed strip tap,
                            // even if it started on chrome.
                            let _ = reader.update(cx, |reader, _| reader.cancel_touch_input());
                        } else if hitbox.is_hovered_at(event.start_position, window) {
                            let _ = reader.update(cx, |reader, cx| {
                                reader.touch_started(event, window, cx);
                            });
                        }
                    } else if phase == DispatchPhase::Capture {
                        let on_page = hitbox.is_hovered_at(event.position, window);
                        let _ = reader.update(cx, |reader, cx| {
                            reader.touch_continued(event, on_page, window, cx);
                        });
                    }
                });
            },
        )
        .absolute()
        .size_full()
    }

    fn touch_started(
        &mut self,
        event: &TouchDragEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if window.default_prevented()
            || !self.on_page(event.start_position, window)
            || self.scene(window, cx).context != lt_input::Context::Viewer
            || !self.input.held().is_empty()
        {
            return;
        }
        self.input.touch_started(point(event.start_position));
        // The continuous strip uses GPUI's pan and momentum. GPUI still
        // synthesizes a mouse pair for a tap, carrying the lift position.
        if self.strip.enabled {
            return;
        }
        window.prevent_default();
        cx.stop_propagation();
        self.focus.focus(window, cx);
        self.pause_slideshow_on_interaction(window, cx);

        if self.can_start_touch_hold() {
            let hold_time = GestureTuning::default().long_press_duration;
            let timer = cx.background_executor().timer(hold_time);
            self.touch_hold_timer = Some(cx.spawn_in(window, async move |reader, cx| {
                timer.await;
                let _ = reader.update_in(cx, |reader, window, cx| {
                    reader.touch_hold_timer = None;
                    if let Some(at) = reader.input.touch_hold_position() {
                        reader.start_touch_hold(at, window, cx);
                    }
                });
            }));
        }
    }

    fn touch_continued(
        &mut self,
        event: &TouchDragEvent,
        on_page: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let at = point(event.position);
        match event.phase {
            TouchPhase::Moved => {
                if self.loupe.is_touch_hold() {
                    self.move_touch_hold(at, window, cx);
                    return;
                }
                self.input
                    .touch_moved(at, f64::from(GestureTuning::default().touch_slop));
                if self.input.touch_hold_position().is_none() {
                    self.touch_hold_timer = None;
                }
                self.sync_gesture_hud(window, cx);
            }
            TouchPhase::Ended => {
                self.touch_hold_timer = None;
                if self.loupe.is_touch_hold() {
                    self.exit_loupe(window, cx);
                    return;
                }
                self.finish_page_touch(at, on_page, window, cx);
            }
            TouchPhase::Cancelled => {
                self.cancel_touch_input();
                if self.loupe.is_touch_hold() {
                    self.exit_loupe(window, cx);
                }
                self.sync_gesture_hud(window, cx);
            }
            TouchPhase::Started => {}
        }
    }

    pub(super) fn finish_page_touch(
        &mut self,
        at: Point,
        on_page: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let scene = self.scene(window, cx);
        let area = on_page.then(|| {
            let scale = f64::from(window.scale_factor());
            let page = self.viewport_rect(window);
            TapArea {
                left: page.min.x / scale,
                top: page.min.y / scale,
                width: page.width() / scale,
                height: page.height() / scale,
            }
        });
        let outcome = self
            .input
            .touch_finished(scene, modifiers(window.modifiers()), at, area);
        if self.apply_input(outcome, window, cx) {
            cx.stop_propagation();
        }
    }

    pub(super) fn cancel_touch_input(&mut self) {
        self.input.cancel_touch();
        self.touch_hold_timer = None;
    }
}
