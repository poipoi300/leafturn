//! Clicks, double clicks and drags, recognised from button events.
//!
//! This follows NeeView's `MouseInputNormal`. A press arms the recogniser. A
//! release fires the click, from the button that was released, with the
//! buttons still down as its modifiers, and disarms it, so the second
//! release of a chord fires nothing. Anything that takes the gesture over
//! disarms it too: moving past the drag distance, or a wheel turn that ran a
//! command. A second press within the system's double-click time fires its
//! double click on the press, as upstream does. If a binding takes it, the
//! press and its release are spent; if not, the release is a click.

use crate::{
    chord::Modifiers,
    trigger::{Button, Buttons, MouseAction, MouseTrigger},
};

/// A pointer position in logical pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Point {
    /// Distance from the left edge.
    pub x: f64,
    /// Distance from the top edge.
    pub y: f64,
}

/// NeeView's `Mouse.MinimumDragDistance`, in pixels.
pub const MINIMUM_DRAG_DISTANCE: f64 = 5.0;

/// The buttons held and whether a click is still possible.
#[derive(Clone, Debug)]
pub struct MouseRecognizer {
    drag_distance: f64,
    held: Buttons,
    armed: bool,
    start: Point,
}

impl Default for MouseRecognizer {
    fn default() -> Self {
        Self::new(MINIMUM_DRAG_DISTANCE)
    }
}

impl MouseRecognizer {
    /// A recogniser that treats movement beyond `drag_distance` pixels on
    /// either axis while a button is down as a drag.
    #[must_use]
    pub const fn new(drag_distance: f64) -> Self {
        Self {
            drag_distance,
            held: Buttons::NONE,
            armed: false,
            start: Point { x: 0.0, y: 0.0 },
        }
    }

    /// The buttons that are down.
    pub const fn held(&self) -> Buttons {
        self.held
    }

    /// Whether a release would fire a click.
    pub const fn armed(&self) -> bool {
        self.armed
    }

    /// A button went down. `click_count` is the system's count of presses in
    /// a row, 1 for an ordinary press. Returns the double click the press
    /// makes, which the caller runs if it is bound and then answers with
    /// [`Self::cancel`].
    pub fn press(
        &mut self,
        button: Button,
        at: Point,
        modifiers: Modifiers,
        click_count: usize,
    ) -> Option<MouseTrigger> {
        self.held.insert(button);
        self.armed = true;
        self.start = at;
        (click_count >= 2).then_some(MouseTrigger {
            modifiers,
            held: self.held.without(button),
            action: MouseAction::DoubleClick(button),
        })
    }

    /// A button came up over the page. Returns the click, if one is due.
    pub fn release(&mut self, button: Button, modifiers: Modifiers) -> Option<MouseTrigger> {
        // A release of a button that did not go down on the page is no click,
        // and does not spend the click of one that did.
        if !self.held.contains(button) {
            return None;
        }
        self.held.remove(button);
        if !std::mem::take(&mut self.armed) {
            return None;
        }
        // A release is always a click: WPF reports it with a click count of
        // one, so a second press that no double click binding took still
        // clicks, and rapid clicks keep turning pages.
        Some(MouseTrigger {
            modifiers,
            held: self.held,
            action: MouseAction::Click(button),
        })
    }

    /// A button came up somewhere else, such as outside the window. That is
    /// no click.
    pub fn release_elsewhere(&mut self, button: Button) {
        if !self.held.contains(button) {
            return;
        }
        self.held.remove(button);
        self.armed = false;
    }

    /// The pointer moved. Far enough from where the button went down, that is
    /// a drag and the click is gone.
    pub fn moved(&mut self, at: Point) {
        if self.armed
            && ((at.x - self.start.x).abs() > self.drag_distance
                || (at.y - self.start.y).abs() > self.drag_distance)
        {
            self.armed = false;
        }
    }

    /// Something else took the gesture, such as a wheel turn that ran a
    /// command. Releasing the buttons then fires no click.
    pub const fn cancel(&mut self) {
        self.armed = false;
    }

    /// Forgets every button, as when the window loses focus.
    pub fn reset(&mut self) {
        *self = Self::new(self.drag_distance);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const AT: Point = Point { x: 10.0, y: 10.0 };

    fn plain() -> Modifiers {
        Modifiers::default()
    }

    fn action(trigger: Option<MouseTrigger>) -> Option<MouseAction> {
        trigger.map(|trigger| trigger.action)
    }

    #[test]
    fn a_press_and_release_in_place_is_a_click_of_that_button() {
        let mut mouse = MouseRecognizer::default();
        assert_eq!(mouse.press(Button::Left, AT, plain(), 1), None);
        assert!(mouse.armed());
        assert_eq!(
            action(mouse.release(Button::Left, plain())),
            Some(MouseAction::Click(Button::Left))
        );
        assert!(mouse.held().is_empty() && !mouse.armed());
        // A release with no press, such as one that began outside, is nothing.
        assert_eq!(mouse.release(Button::Left, plain()), None);
    }

    #[test]
    fn movement_within_the_drag_distance_still_clicks_and_beyond_it_does_not() {
        let mut mouse = MouseRecognizer::default();
        mouse.press(Button::Right, AT, plain(), 1);
        mouse.moved(Point { x: 15.0, y: 5.0 });
        assert!(mouse.armed(), "exactly the distance is not past it");
        mouse.moved(Point { x: 10.0, y: 15.5 });
        assert!(!mouse.armed());
        assert_eq!(mouse.release(Button::Right, plain()), None);
        // The next press is a fresh gesture.
        mouse.press(Button::Right, AT, plain(), 1);
        assert!(mouse.release(Button::Right, plain()).is_some());
    }

    #[test]
    fn a_cancelled_gesture_fires_nothing_when_the_button_comes_up() {
        let mut mouse = MouseRecognizer::default();
        mouse.press(Button::Right, AT, plain(), 1);
        mouse.cancel();
        assert_eq!(mouse.release(Button::Right, plain()), None);
        assert!(mouse.held().is_empty());
    }

    #[test]
    fn the_first_release_of_a_chord_fires_with_the_other_button_as_a_modifier() {
        let mut mouse = MouseRecognizer::default();
        mouse.press(Button::Left, AT, plain(), 1);
        mouse.press(Button::Right, AT, plain(), 1);
        let click = mouse.release(Button::Right, plain()).unwrap();
        assert_eq!(click.action, MouseAction::Click(Button::Right));
        assert!(click.held.contains(Button::Left));
        // The rest of the chord is spent.
        assert_eq!(mouse.release(Button::Left, plain()), None);
    }

    #[test]
    fn a_second_press_reports_its_double_click_and_still_clicks_on_release() {
        let mut mouse = MouseRecognizer::default();
        mouse.press(Button::Left, AT, plain(), 1);
        mouse.release(Button::Left, plain());
        let double = mouse.press(Button::Left, AT, plain(), 2).unwrap();
        assert_eq!(double.action, MouseAction::DoubleClick(Button::Left));
        // Nothing took the press, so its release is a click and rapid
        // clicking keeps turning pages.
        assert_eq!(
            action(mouse.release(Button::Left, plain())),
            Some(MouseAction::Click(Button::Left))
        );
        // A bound double click ends the gesture, and the release is spent.
        mouse.press(Button::Left, AT, plain(), 2);
        mouse.cancel();
        assert_eq!(mouse.release(Button::Left, plain()), None);
    }

    #[test]
    fn a_release_of_a_button_that_was_not_pressed_here_spends_nothing() {
        let mut mouse = MouseRecognizer::default();
        mouse.press(Button::Right, AT, plain(), 1);
        assert_eq!(mouse.release(Button::Left, plain()), None);
        assert!(mouse.armed(), "the right click is still pending");
        assert_eq!(
            action(mouse.release(Button::Right, plain())),
            Some(MouseAction::Click(Button::Right))
        );
    }

    #[test]
    fn leaving_the_page_or_the_window_forgets_the_button() {
        let mut mouse = MouseRecognizer::default();
        mouse.press(Button::Middle, AT, plain(), 1);
        mouse.release_elsewhere(Button::Middle);
        assert!(mouse.held().is_empty() && !mouse.armed());
        // A button that was never pressed here leaves a pending click alone.
        mouse.press(Button::Left, AT, plain(), 1);
        mouse.release_elsewhere(Button::Right);
        assert!(mouse.armed());
        mouse.reset();
        mouse.press(Button::Left, AT, plain(), 1);
        mouse.reset();
        assert!(mouse.held().is_empty() && !mouse.armed());
        assert_eq!(mouse.release(Button::Left, plain()), None);
    }
}
