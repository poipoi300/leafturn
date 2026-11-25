//! Native input-method composition in Kit's text fields.
//!
//! Kit's [`InputState`] already speaks GPUI's input-handler protocol: the
//! window system's preedit arrives as a marked range that its text element
//! underlines, a commit replaces the range once, and an empty preedit cancels.
//! What it does not know is what the reader around it must do meanwhile, which
//! [`lt_input::Composition`] states. While a range is marked the input method
//! owns the keyboard, so Escape, Enter and the arrows belong to its candidate
//! window; Escape cancels the preedit instead of closing the palette or the
//! window; and a field that loses focus drops the preedit instead of keeping
//! it as text. These helpers read and end the mark so the palette and the
//! settings window follow those rules.
//!
//! The keys must be stopped before GPUI turns them into Kit's editing
//! actions, which run ahead of every key listener: Backspace, the arrows,
//! Undo and Select all would otherwise edit the field beneath the preedit.
//! [`intercept`] does that from the keystroke interceptors, which run first.
//! Text the platform delivers as a keystroke is the exception: it is how
//! Wayland and XKB commit, and the field takes it as one.
//! GPUI still offers the key to the first key listener on the way down, so
//! the settings window's returns at once while a composition is open.

use gpui_kit::{
    AnyWindowHandle, App, Entity, EntityInputHandler as _, Focusable as _, Subscription, Window,
    component::input::InputState,
};

/// Whether `field` has a composition open: a marked preedit the input method
/// has neither committed nor cancelled.
pub(super) fn composing(field: &Entity<InputState>, window: &mut Window, cx: &mut App) -> bool {
    field.update(cx, |field, cx| {
        field.marked_text_range(window, cx).is_some()
    })
}

/// Cancels the composition in `field`, if one is open: the preedit leaves the
/// field and the text accepted before it stays. Returns whether there was one.
pub(super) fn cancel(field: &Entity<InputState>, window: &mut Window, cx: &mut App) -> bool {
    field.update(cx, |field, cx| {
        let open = field.marked_text_range(window, cx).is_some();
        if open {
            // What an engine sends for a cancel: an empty preedit.
            field.replace_and_mark_text_in_range(None, "", None, window, cx);
            // Ends the engine's edit with the text as it stands: the field
            // reports a change if cancelling over a selection took the
            // selected text with it, and forgets the text it kept for undoing
            // the composition.
            field.unmark_text(window, cx);
        }
        open
    })
}

/// Stops every key typed in `window` while one of `fields` has a composition
/// open. The input method owns the keyboard then: Escape cancels the preedit,
/// and nothing else reaches the field, a binding or the page.
pub(super) fn intercept(
    window: AnyWindowHandle,
    fields: impl Fn(&Window, &App) -> Vec<Entity<InputState>> + 'static,
    cx: &mut App,
) -> Subscription {
    cx.intercept_keystrokes(move |event, typed_in, cx| {
        let keystroke = &event.keystroke;
        if typed_in.window_handle() != window || delivers_text(keystroke) {
            return;
        }
        let Some(field) = fields(typed_in, cx).into_iter().find(|field| {
            field.read(cx).focus_handle(cx).is_focused(typed_in) && composing(field, typed_in, cx)
        }) else {
            return;
        };
        if keystroke.key == "escape" && !keystroke.modifiers.modified() {
            // After the key has been offered to the listeners, which return
            // at once while the preedit is open: an Escape that has ended it
            // must not also close what it is in.
            cx.defer(move |cx| {
                window
                    .update(cx, |_, window, cx| cancel(&field, window, cx))
                    .ok();
            });
        }
        cx.stop_propagation();
    })
}

/// Whether a keystroke is how the platform hands over text, which the field
/// must still see. Wayland delivers a one-character commit from the input
/// method as a plain keystroke, and a dead key or Compose sequence arrives as
/// the finished character, each while the preedit is still marked; the
/// field's text handler turns it into the commit. Enter, Tab, Escape,
/// Backspace and Delete carry control characters, the space bar is named, and
/// a chord is no text.
fn delivers_text(keystroke: &gpui_kit::Keystroke) -> bool {
    keystroke.key != "space"
        && keystroke
            .modifiers
            .is_subset_of(&gpui_kit::Modifiers::shift())
        && keystroke
            .key_char
            .as_deref()
            .is_some_and(|text| !text.is_empty() && !text.chars().any(char::is_control))
}
