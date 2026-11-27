//! The which-key overlay: after the first chord of a key sequence, such as
//! `Ctrl+K`, the reader waits for the next chord and lists each chord that
//! can follow, with the command it runs or how many sequences go on from it,
//! in the order [`lt_input::Keymap::continuations`] gives.
//!
//! The overlay leaves with the sequence: when a chord completes it, when
//! Escape or a chord that continues nothing cancels it, when
//! [`sequence::TIMEOUT`] passes, and when the window loses focus. It never
//! takes focus, so the keyboard stays where it was. A sequence starts only on
//! the page, never while a text field or an input method has the keys, so
//! the overlay never opens over a composition.

use gpui_kit::{
    Context, FontWeight, Hsla, InteractiveElement as _, IntoElement, KeyDownEvent,
    ParentElement as _, Role, StatefulInteractiveElement as _, Styled as _, Task, Window, div, px,
};
use lt_command::Source;
use lt_input::{Chord, Continuation, KeySequence, Next, Outcome, sequence};
use lt_theme::{BackgroundMode, ColorToken};

use super::{
    ReaderView,
    theme::{alpha, paint},
};

/// Space between the overlay and the chrome docked at the bottom.
const GAP: f32 = 24.0;
const KEYCAP_WIDTH: f32 = 64.0;
const CANCEL_HINT: &str = "Escape cancels";

/// The sequence the overlay shows and the wait that ends it.
#[derive(Default)]
pub(super) struct WhichKey {
    pub(super) shown: Option<KeySequence>,
    /// Forgets the sequence when its time is up. Dropping it cancels the
    /// wait, so it exists only while the overlay shows.
    timer: Option<Task<()>>,
}

/// One chord the overlay lists.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WhichKeyRow {
    /// The chord, spelled as the palette spells shortcuts.
    pub chord: String,
    /// The title of the command it runs, or how many sequences go on from it.
    pub label: String,
    /// More chords follow it.
    pub prefix: bool,
}

impl WhichKeyRow {
    fn spoken(&self) -> String {
        format!("{}, {}", self.chord, self.label)
    }
}

impl ReaderView {
    /// The chords of the key sequence pressed so far and what can follow
    /// them, while which-key shows.
    #[must_use]
    pub fn which_key(&self) -> Option<(String, Vec<WhichKeyRow>)> {
        let sequence = self.which_key.shown?;
        let rows = self
            .input
            .keymap()
            .continuations(sequence.chords())
            .iter()
            .map(|continuation| self.continuation_row(continuation))
            .collect();
        Some((sequence.to_string(), rows))
    }

    /// How which-key and the inspector list a chord that can follow.
    pub(super) fn continuation_row(&self, continuation: &Continuation) -> WhichKeyRow {
        let (label, prefix) = match continuation.next {
            // The command a chord runs is the one the reading order makes it
            // run.
            Next::Runs(binding) => (
                self.input
                    .settings()
                    .resolve(
                        binding.invocation,
                        Source::Discrete,
                        self.transforms.book.read_order,
                    )
                    .id()
                    .spec()
                    .title
                    .to_owned(),
                false,
            ),
            Next::Prefix { commands: 1 } => ("1 command…".to_owned(), true),
            Next::Prefix { commands } => (format!("{commands} commands…"), true),
        };
        WhichKeyRow {
            chord: continuation.chord.to_string(),
            label,
            prefix,
        }
    }

    /// Shows, refreshes or hides which-key for the sequence the router waits
    /// in, and forgets that sequence once its time is up.
    pub(super) fn sync_which_key(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let pending = self.input.pending();
        if pending == self.which_key.shown {
            return;
        }
        self.which_key.shown = pending;
        self.which_key.timer = pending.map(|_| {
            let timer = cx.background_executor().timer(sequence::TIMEOUT);
            cx.spawn_in(window, async move |reader, cx| {
                timer.await;
                // A closed window has nothing to forget.
                let _ = reader.update_in(cx, |reader, window, cx| {
                    reader.input.cancel_sequence();
                    reader.sync_which_key(window, cx);
                });
            })
        });
        cx.notify();
    }

    /// While a key sequence waits, its next chord goes to the router before
    /// any panel or field hears it, wherever the keyboard is: a panel must
    /// neither take the Escape that cancels the sequence nor act on the
    /// chord that completes it.
    pub(super) fn sequence_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.input.pending().is_none() {
            return;
        }
        // A key no chord spells, such as a lone modifier, is not the next
        // chord, and the wait goes on.
        let Ok(chord) = Chord::from_event(
            super::input::modifiers(event.keystroke.modifiers),
            &event.keystroke.key,
        ) else {
            return;
        };
        let scene = self.scene(window, cx);
        let outcome = self.input.key(scene, chord, event.is_held);
        // Whatever the sequence made of the chord, nothing else acts on it.
        let consumed = !matches!(outcome, Outcome::Captured | Outcome::Unbound);
        // An overlay this chord opens ignores the key's own repeats.
        self.binding_inspector.pressing = Some(event.keystroke.key.clone());
        self.apply_input(outcome, window, cx);
        self.binding_inspector.pressing = None;
        if consumed {
            cx.stop_propagation();
        }
    }

    /// Which-key over the page while a sequence waits, `bottom` pixels above
    /// the window's lower edge so the docked chrome stays visible.
    pub(super) fn which_key_overlay(&self, bottom: f32) -> Option<impl IntoElement> {
        let (pressed, rows) = self.which_key()?;
        let theme = &self.appearance.theme;
        let ink = paint(theme.color(ColorToken::OsdForeground));
        let muted = ink.opacity(alpha::MUTED_TEXT);
        // The canvas choice is for pages, not chrome.
        let surface = paint(theme.osd_background(BackgroundMode::Themed));
        let mut spoken = format!("{pressed}, waiting for the next key.");
        for row in &rows {
            spoken.push_str(&format!(" {}.", row.spoken()));
        }
        spoken.push_str(&format!(" {CANCEL_HINT}."));
        Some(
            div()
                .id("which-key")
                .absolute()
                .left_0()
                .right_0()
                .bottom(px(bottom + GAP))
                .px_4()
                .flex()
                .justify_center()
                .child(
                    div()
                        .id("which-key-panel")
                        .role(Role::Status)
                        .aria_label(spoken)
                        .min_w(px(280.0))
                        .max_w(px(520.0))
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
                                .child(keycap(pressed, ink))
                                .child(div().text_color(muted).child("then")),
                        )
                        .children(rows.into_iter().map(|row| {
                            div()
                                .flex()
                                .items_center()
                                .gap_3()
                                .child(keycap(row.chord, ink))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_color(if row.prefix { muted } else { ink })
                                        .child(row.label),
                                )
                        }))
                        .child(div().text_color(muted).child(CANCEL_HINT)),
                ),
        )
    }
}

/// A chord drawn as a key: outlined so it reads as one, in full ink so its
/// text meets WCAG's text contrast.
fn keycap(chord: String, ink: Hsla) -> impl IntoElement {
    div()
        .flex_shrink_0()
        .min_w(px(KEYCAP_WIDTH))
        .px_2()
        .rounded_md()
        .border_1()
        .border_color(ink.opacity(alpha::HOVER_BORDER))
        .font_weight(FontWeight::SEMIBOLD)
        .flex()
        .justify_center()
        .child(chord)
}

#[cfg(test)]
mod tests;
