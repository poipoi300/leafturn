//! Keeps the control that has the keyboard in view. Rows and cards scroll to
//! their top, which is not enough where a card is taller than the panel, as it
//! is at the window's smallest size: each control inside the panel reports
//! where it was laid out, and the panel is moved, in the next frame, by what a
//! requested control is short of being seen.
//!
//! The state belongs to one settings window, so two windows never answer each
//! other's requests, and it goes with the window.

use std::{cell::RefCell, rc::Rc};

use gpui_kit::{
    App, Bounds, FocusHandle, IntoElement, Pixels, ScrollHandle, Styled as _, Window, canvas,
    point, px,
};

/// How many frames a request may take to settle, so a control that cannot be
/// brought into view, because the panel cannot scroll that far, does not
/// redraw for ever.
const ATTEMPTS: u8 = 4;

struct Request {
    focus: FocusHandle,
    /// Frames spent on it so far.
    tries: u8,
    /// Whether a move is waiting for the next frame, so a second draw before
    /// it does not ask again.
    waiting: bool,
}

#[derive(Default)]
struct State {
    /// The controls laid out this frame, as the border box they occupy.
    bounds: Vec<(FocusHandle, Bounds<Pixels>)>,
    pending: Option<Request>,
    scroll: Option<ScrollHandle>,
}

/// What one settings window knows about where its controls are.
#[derive(Clone, Default)]
pub(in super::super) struct Reveal(Rc<RefCell<State>>);

impl Reveal {
    /// The panel that scrolls, from the frame being built.
    pub(super) fn follow(&self, scroll: &ScrollHandle) {
        let mut state = self.0.borrow_mut();
        state.scroll = Some(scroll.clone());
        // The controls of the frame about to be laid out report themselves.
        state.bounds.clear();
    }

    /// Asks for `focus` to be brought into view once it is laid out.
    pub(super) fn request(&self, focus: &FocusHandle) {
        self.0.borrow_mut().pending = Some(Request {
            focus: focus.clone(),
            tries: 0,
            waiting: false,
        });
    }

    /// Gives the keyboard to `focus` and asks for it to be brought into view.
    pub(in super::super) fn focus(&self, focus: &FocusHandle, window: &mut Window, cx: &mut App) {
        focus.focus(window, cx);
        self.request(focus);
    }

    /// Where `focus` was laid out last, in window coordinates.
    #[cfg(test)]
    pub(in super::super) fn bounds_of(&self, focus: &FocusHandle) -> Option<Bounds<Pixels>> {
        self.0
            .borrow()
            .bounds
            .iter()
            .find(|(handle, _)| handle == focus)
            .map(|(_, bounds)| *bounds)
    }

    /// Whether a request still waits to be settled.
    #[cfg(test)]
    pub(in super::super) fn pending(&self) -> bool {
        self.0.borrow().pending.is_some()
    }

    /// A zero-size mark inside a control of the scrolling panel that reports
    /// where the control is laid out. `border` is the width of the control's
    /// own border, which the mark sits inside: the control's ring is part of
    /// what must be seen.
    pub(super) fn probe(&self, focus: &FocusHandle, border: Pixels) -> impl IntoElement {
        let reveal = self.clone();
        let focus = focus.clone();
        canvas(
            move |inner, window, _| {
                reveal.laid_out(&focus, inner.dilate(border), window);
            },
            |_, (), _, _| {},
        )
        .absolute()
        .size_full()
    }

    /// Notes where `focus` is, and, if it was asked for and is not wholly in
    /// view, moves the panel in the next frame: a redraw cannot be asked for
    /// while this frame is being drawn.
    fn laid_out(&self, focus: &FocusHandle, bounds: Bounds<Pixels>, window: &mut Window) {
        let mut state = self.0.borrow_mut();
        let State {
            bounds: laid_out,
            pending,
            scroll,
        } = &mut *state;
        laid_out.push((focus.clone(), bounds));
        let (Some(request), Some(scroll)) = (pending.as_mut(), scroll.as_ref()) else {
            return;
        };
        if request.focus != *focus || request.waiting {
            return;
        }
        if delta(scroll, bounds) == px(0.0) || request.tries >= ATTEMPTS {
            *pending = None;
            return;
        }
        request.tries += 1;
        request.waiting = true;
        let reveal = self.clone();
        let focus = focus.clone();
        window.on_next_frame(move |window, _| reveal.move_panel(&focus, window));
    }

    /// The scheduled move: by what the control is still short of, if the
    /// control still has the keyboard.
    fn move_panel(&self, focus: &FocusHandle, window: &mut Window) {
        let mut state = self.0.borrow_mut();
        if !state
            .pending
            .as_ref()
            .is_some_and(|request| request.focus == *focus)
        {
            return;
        }
        // The keyboard moved on, or the control is gone: nothing to show.
        let bounds = state
            .bounds
            .iter()
            .find(|(handle, _)| handle == focus)
            .map(|(_, bounds)| *bounds);
        let (Some(bounds), Some(scroll)) = (bounds, state.scroll.clone()) else {
            state.pending = None;
            return;
        };
        if !focus.is_focused(window) {
            state.pending = None;
            return;
        }
        if let Some(request) = state.pending.as_mut() {
            request.waiting = false;
        }
        let offset = scroll.offset();
        scroll.set_offset(point(offset.x, offset.y + delta(&scroll, bounds)));
        window.refresh();
    }
}

/// How far the panel must move down (positive) or up (negative) to show
/// `bounds`: up to the top edge first, as what is taller than the panel shows
/// its top.
fn delta(scroll: &ScrollHandle, bounds: Bounds<Pixels>) -> Pixels {
    let view = scroll.bounds();
    if bounds.top() < view.top() {
        view.top() - bounds.top()
    } else if bounds.bottom() > view.bottom() {
        (view.bottom() - bounds.bottom()).max(view.top() - bounds.top())
    } else {
        px(0.0)
    }
}
