//! Keeps the control that has the keyboard in view. Rows and cards scroll to
//! their top, which is not enough where a card is taller than the panel, as it
//! is at the window's smallest size: each control reports where it was laid
//! out, and the panel is moved by what a requested control is short of being
//! seen, after the frame that laid it out.

use std::cell::RefCell;

use gpui_kit::{
    Bounds, FocusHandle, IntoElement, Pixels, ScrollHandle, Styled as _, Window, canvas, point, px,
};

/// How many frames a request may take to settle, so a control that cannot be
/// brought into view, because the panel cannot scroll that far, does not
/// redraw for ever.
const ATTEMPTS: u8 = 4;

#[derive(Default)]
struct State {
    /// The controls laid out this frame.
    bounds: Vec<(FocusHandle, Bounds<Pixels>)>,
    pending: Option<(FocusHandle, u8)>,
    scroll: Option<ScrollHandle>,
}

thread_local! {
    // The UI runs on one thread, and the settings window is one.
    static STATE: RefCell<State> = RefCell::new(State::default());
}

/// The panel that scrolls, from the frame being built.
pub(super) fn follow(scroll: &ScrollHandle) {
    STATE.with_borrow_mut(|state| {
        state.scroll = Some(scroll.clone());
        // The controls of the frame about to be laid out report themselves.
        state.bounds.clear();
    });
}

/// Asks for `focus` to be brought into view once it is laid out.
pub(super) fn request(focus: &FocusHandle) {
    STATE.with_borrow_mut(|state| state.pending = Some((focus.clone(), 0)));
}

/// Gives the keyboard to `focus` and asks for it to be brought into view.
pub(super) fn focus(focus: &FocusHandle, window: &mut Window, cx: &mut gpui_kit::App) {
    focus.focus(window, cx);
    request(focus);
}

/// Where `focus` was laid out last, in window coordinates.
#[cfg(test)]
pub(in super::super) fn bounds_of(focus: &FocusHandle) -> Option<Bounds<Pixels>> {
    STATE.with_borrow(|state| {
        state
            .bounds
            .iter()
            .find(|(handle, _)| handle == focus)
            .map(|(_, bounds)| *bounds)
    })
}

/// A zero-size mark inside a control that reports where it is laid out.
pub(super) fn probe(focus: &FocusHandle) -> impl IntoElement {
    let focus = focus.clone();
    canvas(
        move |bounds, window, _| {
            STATE.with_borrow_mut(|state| {
                state.bounds.push((focus.clone(), bounds));
                let Some((pending, tries)) = state.pending.clone() else {
                    return;
                };
                let Some(scroll) = state.scroll.clone().filter(|_| pending == focus) else {
                    return;
                };
                let view = scroll.bounds();
                // Up to the top edge first; what is taller than the panel
                // shows its top.
                let delta = if bounds.top() < view.top() {
                    view.top() - bounds.top()
                } else if bounds.bottom() > view.bottom() {
                    (view.bottom() - bounds.bottom()).max(view.top() - bounds.top())
                } else {
                    px(0.0)
                };
                if delta == px(0.0) || tries >= ATTEMPTS {
                    state.pending = None;
                    return;
                }
                state.pending = Some((focus.clone(), tries + 1));
                let offset = scroll.offset();
                scroll.set_offset(point(offset.x, offset.y + delta));
                window.refresh();
            });
        },
        |_, (), _, _| {},
    )
    .absolute()
    .size_full()
}
