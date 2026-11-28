//! Clicks, double clicks and drags, recognised from button events.
//!
//! This follows NeeView's `MouseInputNormal`. A press arms the recogniser. A
//! release fires the click, from the button that was released, with the
//! buttons still down as its modifiers, and disarms it, so the second
//! release of a chord fires nothing. Movement past the drag distance starts
//! a drag, and a wheel turn that runs a command cancels both clicks and drags.
//! A second press within the system's double-click time fires its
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

/// NeeView's `Touch.GestureMinimumDistance`, in pixels: how far a touch moves
/// on either axis before it is a drag rather than a tap.
pub const TOUCH_DRAG_DISTANCE: f64 = 16.0;

#[derive(Clone, Copy, Debug, Default)]
enum Motion {
    #[default]
    Idle,
    Pressed(Point),
    /// The click is spent, but moving past the distance still drags.
    Spent(Point),
    Dragging(Point),
}

/// The buttons held and the click or drag in progress.
#[derive(Clone, Debug)]
pub struct MouseRecognizer {
    drag_distance: f64,
    held: Buttons,
    motion: Motion,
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
            motion: Motion::Idle,
        }
    }

    /// The buttons that are down.
    pub const fn held(&self) -> Buttons {
        self.held
    }

    /// Whether the pointer has moved past the drag distance and the click is
    /// spent, until the buttons come up or something cancels it.
    pub const fn dragging(&self) -> bool {
        matches!(self.motion, Motion::Dragging(_))
    }

    /// Whether a release would fire a click.
    pub const fn armed(&self) -> bool {
        matches!(self.motion, Motion::Pressed(_))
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
        self.motion = Motion::Pressed(at);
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
        if !matches!(std::mem::take(&mut self.motion), Motion::Pressed(_)) {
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
        self.cancel();
    }

    /// Returns the drag displacement in logical pixels. The first delta is
    /// from the press, and subsequent deltas are from the last move.
    pub fn moved(&mut self, at: Point) -> Option<Point> {
        let delta = |from: Point| Point {
            x: at.x - from.x,
            y: at.y - from.y,
        };
        let movement = match self.motion {
            Motion::Idle => return None,
            Motion::Pressed(start) | Motion::Spent(start) => {
                let movement = delta(start);
                if !(movement.x.abs() > self.drag_distance || movement.y.abs() > self.drag_distance)
                {
                    return None;
                }
                movement
            }
            Motion::Dragging(last) => delta(last),
        };
        self.motion = Motion::Dragging(at);
        Some(movement)
    }

    /// Something else took the gesture, such as a wheel turn that ran a
    /// command. Releasing the buttons then fires no click.
    pub const fn cancel(&mut self) {
        self.motion = Motion::Idle;
    }

    /// Spends the click of the buttons held now, as NeeView's drag state does
    /// when a second button joins a press that already moved, while moving
    /// past the drag distance can still start a drag.
    pub(crate) const fn spend_click(&mut self) {
        if let Motion::Pressed(start) = self.motion {
            self.motion = Motion::Spent(start);
        }
    }

    /// Stops a drag whose target disappeared, preserving a pending click.
    pub(crate) fn cancel_drag(&mut self) {
        if matches!(self.motion, Motion::Dragging(_)) {
            self.cancel();
        }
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
    fn a_spent_click_fires_nothing_but_can_still_become_a_drag() {
        let mut mouse = MouseRecognizer::default();
        mouse.press(Button::Right, AT, plain(), 1);
        mouse.press(Button::Left, AT, plain(), 1);
        mouse.spend_click();
        assert!(!mouse.armed() && !mouse.dragging());
        assert_eq!(mouse.moved(Point { x: 12.0, y: 10.0 }), None);
        let delta = mouse.moved(Point { x: 20.0, y: 10.0 }).unwrap();
        assert_eq!(delta.x, 10.0, "from the press");
        assert!(mouse.dragging());
        // A spent click that never drags fires nothing on release.
        mouse.reset();
        mouse.press(Button::Right, AT, plain(), 1);
        mouse.press(Button::Left, AT, plain(), 1);
        mouse.spend_click();
        assert_eq!(mouse.release(Button::Left, plain()), None);
        assert_eq!(mouse.release(Button::Right, plain()), None);
        // Spending nothing pressed leaves the recogniser idle.
        mouse.spend_click();
        assert!(!mouse.armed());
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
