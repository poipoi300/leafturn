//! The live gesture overlay: while a gesture is being drawn, a
//! small panel under the toolbar shows the strokes so far, the command that
//! releasing now would run, and the strokes that can follow it.
//!
//! The state is [`lt_input::GestureHudState`], which the router derives from
//! the keymap and the book's reading order alone. The overlay appears with the
//! first stroke, so a plain right click never flashes it, and leaves with the
//! gesture: on release, on Escape, on losing focus or when a text field takes
//! the pointer. It never takes focus and never answers the pointer.
//!
//! Escape also abandons a drag action, which ends the same way.

use gpui_kit::{
    Context, FontWeight, Hsla, InteractiveElement as _, IntoElement, KeyDownEvent, KeyUpEvent,
    ParentElement as _, Role, StatefulInteractiveElement as _, Styled as _, Window, div, px,
};
use lt_input::{Chord, GestureHudState, Outcome};
use lt_theme::{BackgroundMode, ColorToken};

use super::{
    ReaderView,
    theme::{alpha, paint},
};

/// Space between the overlay and the toolbar above it.
const GAP: f32 = 16.0;
const CANCEL_HINT: &str = "Escape cancels";
const NO_MATCH: &str = "No command";

/// One stroke the overlay lists as a way to go on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GestureHudRow {
    /// The stroke, as NeeView shows it: an arrow, or the word for a click.
    pub stroke: String,
    /// The title of the command the gesture then runs, or how many longer
    /// gestures go on from it.
    pub label: String,
    /// More strokes follow it.
    pub longer: bool,
}

/// What the overlay shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GestureHud {
    /// The strokes drawn so far, as NeeView shows them: `←→`.
    pub strokes: String,
    /// The title of the command that releasing now runs.
    pub matched: Option<String>,
    /// The strokes that can follow, in the order the router gives them.
    pub next: Vec<GestureHudRow>,
}

impl GestureHud {
    fn of(state: &GestureHudState) -> Self {
        let next = state
            .next
            .iter()
            .map(|next| {
                let (label, longer) = match (next.command, next.longer) {
                    (Some(command), 0) => (command.spec().title.to_owned(), false),
                    (Some(command), longer) => (
                        format!("{}, or {longer} longer", command.spec().title),
                        true,
                    ),
                    (None, 1) => ("1 gesture…".to_owned(), true),
                    (None, longer) => (format!("{longer} gestures…"), true),
                };
                GestureHudRow {
                    stroke: next.stroke.symbol().to_owned(),
                    label,
                    longer,
                }
            })
            .collect();
        Self {
            strokes: state.symbols(),
            matched: state.exact.map(|command| command.spec().title.to_owned()),
            next,
        }
    }

    fn spoken(&self) -> String {
        let mut spoken = format!("Gesture {}.", self.strokes);
        match &self.matched {
            Some(title) => spoken.push_str(&format!(" Releasing runs {title}.")),
            None => spoken.push_str(" Releasing runs nothing."),
        }
        for row in &self.next {
            spoken.push_str(&format!(" {}, {}.", row.stroke, row.label));
        }
        spoken.push_str(&format!(" {CANCEL_HINT}."));
        spoken
    }
}

impl ReaderView {
    /// The overlay for the gesture being drawn, once it has a stroke.
    #[must_use]
    pub fn gesture_hud(&self) -> Option<GestureHud> {
        self.gesture_hud.as_ref().map(GestureHud::of)
    }

    /// Shows, refreshes or hides the overlay for the gesture the router has
    /// in progress. Called wherever input can change it.
    pub(super) fn sync_gesture_hud(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.refresh_gesture_hud(window, cx) {
            cx.notify();
        }
    }

    /// [`Self::sync_gesture_hud`] without the redraw, for the frame that is
    /// already being drawn. Returns whether the overlay changed.
    pub(super) fn refresh_gesture_hud(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let scene = self.scene(window, cx);
        // An overlay, a text field or loupe mode that took the pointer ends
        // the gesture for good, not just while it holds it.
        self.input.end_gesture_outside_viewer(scene.context);
        // A pinch ends with the viewer's hold on the page, whether or not
        // another pinch event arrives while an overlay is open.
        if scene.context != lt_input::Context::Viewer {
            self.pinch.cancel();
            self.touch_hold_timer = None;
        }
        self.flush_drag_events(window, cx);
        let state = self
            .input
            .gesture_hud(scene)
            .filter(|state| !state.strokes.is_empty());
        let changed = state != self.gesture_hud;
        self.gesture_hud = state;
        changed
    }

    /// Escape while the overlay shows abandons the gesture, wherever the
    /// keyboard is: a panel must not take the key that cancels it, and the
    /// button's release then runs nothing.
    pub(super) fn gesture_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !event.is_held {
            self.escape_spent = false;
        }
        if event.keystroke.key != "escape" {
            return;
        }
        // Repeats of the Escape that cancelled the gesture stay consumed, so
        // none reaches a panel or a repeating binding after the overlay is
        // gone. Another key press ends that.
        if self.escape_spent && event.is_held {
            cx.stop_propagation();
            return;
        }
        // A drag ends on Escape with its modifiers still held. A gesture's
        // Escape is a plain one.
        let dragging = self.input.drag_in_progress();
        if event.keystroke.modifiers.modified() && !dragging {
            return;
        }
        if self.gesture_hud.is_none() && !dragging {
            return;
        }
        let Ok(chord) = Chord::from_event(
            super::input::modifiers(event.keystroke.modifiers),
            &event.keystroke.key,
        ) else {
            return;
        };
        let scene = self.scene(window, cx);
        let outcome = self.input.key(scene, chord, event.is_held);
        let consumed = !matches!(outcome, Outcome::Captured | Outcome::Unbound);
        // A repeat can be what cancels it: the repeats after it are spent too.
        self.escape_spent = matches!(outcome, Outcome::Cancelled | Outcome::Held);
        if self.escape_spent {
            self.touch_hold_timer = None;
        }
        self.apply_input(outcome, window, cx);
        if consumed {
            cx.stop_propagation();
        }
    }

    /// Escape came up: its repeats are over, and the next press is a new one.
    pub(super) fn gesture_key_up(&mut self, event: &KeyUpEvent) {
        if event.keystroke.key == "escape" {
            self.escape_spent = false;
        }
    }

    /// The overlay over the page, `toolbar` pixels below the window's top edge.
    pub(super) fn gesture_hud_overlay(&self, toolbar: f32) -> Option<impl IntoElement> {
        let hud = self.gesture_hud()?;
        let theme = &self.appearance.theme;
        let ink = paint(theme.color(ColorToken::OsdForeground));
        let muted = ink.opacity(alpha::MUTED_TEXT);
        // The canvas choice is for pages, not chrome.
        let surface = paint(theme.osd_background(BackgroundMode::Themed));
        let spoken = hud.spoken();
        let matched = hud.matched.clone();
        let verdict = div()
            .min_w_0()
            .truncate()
            .text_size(px(14.0))
            .text_color(if matched.is_some() { ink } else { muted })
            .child(matched.unwrap_or_else(|| NO_MATCH.to_owned()));
        let has_next = !hud.next.is_empty();
        Some(
            div()
                .id("gesture-hud")
                .absolute()
                .left_0()
                .right_0()
                .top(px(toolbar + GAP))
                .px_4()
                .flex()
                .justify_center()
                .child(
                    div()
                        .id("gesture-hud-panel")
                        .role(Role::Status)
                        .aria_label(spoken)
                        .min_w(px(220.0))
                        .max_w(px(480.0))
                        .flex()
                        .flex_col()
                        .gap_2()
                        .rounded_lg()
                        .bg(surface)
                        .text_color(ink)
                        .text_size(px(13.0))
                        .border_1()
                        .border_color(ink.opacity(alpha::RULE))
                        .px_4()
                        .py_3()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_3()
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .text_size(px(24.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child(hud.strokes),
                                )
                                .child(verdict),
                        )
                        .children(hud.next.into_iter().map(|row| {
                            div()
                                .flex()
                                .items_center()
                                .gap_3()
                                .child(stroke_cap(row.stroke, ink))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_color(if row.longer { muted } else { ink })
                                        .child(row.label),
                                )
                        }))
                        .child(
                            div()
                                .text_color(muted)
                                .text_size(px(12.0))
                                .child(if has_next {
                                    format!("Keep drawing, or release. {CANCEL_HINT}")
                                } else {
                                    format!("Release to run. {CANCEL_HINT}")
                                }),
                        ),
                ),
        )
    }
}

/// A stroke drawn as a small outlined key, in full ink so its text meets
/// WCAG's text contrast.
fn stroke_cap(stroke: String, ink: Hsla) -> impl IntoElement {
    div()
        .flex_shrink_0()
        .min_w(px(40.0))
        .px_2()
        .rounded_md()
        .border_1()
        .border_color(ink.opacity(alpha::HOVER_BORDER))
        .font_weight(FontWeight::SEMIBOLD)
        .flex()
        .justify_center()
        .child(stroke)
}

#[cfg(test)]
mod tests;
