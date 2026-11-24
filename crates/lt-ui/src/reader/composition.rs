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

use gpui_kit::{App, Entity, EntityInputHandler as _, Window, component::input::InputState};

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
        }
        open
    })
}
