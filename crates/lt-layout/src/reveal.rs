//! Pinned, overlay and auto-hide edges.
//!
//! [`EdgeReveal`] ports the timing and hit-test rules of NeeView 46.3's
//! `AutoHideBehavior` (`NeeView/NeeView/Windows/Controls/AutoHideBehavior.cs`)
//! and of `DelayValue<T>` (`NeeView/NeeView/Windows/Data/DelayValue.cs`), with
//! the defaults of `NeeView/Config/AutoHideConfig.cs`. It is a pure state
//! machine: the caller feeds it pointer, focus and key events with a monotonic
//! timestamp and asks it when it next needs to wake, so an idle window needs
//! no timer.
//!
//! [`SliderOverlay`] decides whether the page slider docks below the page or
//! lies over it on the bottom edge's auto-hide layer, from the `Slider`
//! settings and the window's auto-hide mode, as NeeView's `MainWindowModel`
//! (`NeeView/MainWindow/MainWindowModel.cs`) does.

use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::geometry::{Edge, Point, Size};

/// Longest show or hide delay accepted, in seconds.
pub const MAX_DELAY_SECS: f64 = 3600.0;

/// Distance from the window edge, in logical pixels, below which a pointer
/// counts as being on the very edge for [`ConflictMode::AllowPixel`].
const EDGE_PIXEL: f32 = 1.5;

/// How an edge's content takes part in layout.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RevealMode {
    /// Always shown, and pushes the content aside.
    #[default]
    Pinned,
    /// Always shown, and floats over the content.
    Overlay,
    /// Shown while the pointer, focus or a command asks for it.
    AutoHide,
}

/// Which focus keeps an auto-hide edge visible (`AutoHideFocusLockMode`).
///
/// The `Logical` modes follow the element that owns focus within the edge even
/// while another window holds keyboard focus; the others need keyboard focus.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FocusLockMode {
    /// Focus never keeps the edge visible.
    None,
    /// Any logically focused element inside the edge.
    LogicalFocusLock,
    /// A logically focused text input inside the edge.
    #[default]
    LogicalTextBoxFocusLock,
    /// Keyboard focus anywhere inside the edge.
    FocusLock,
    /// Keyboard focus on a text input inside the edge.
    TextBoxFocusLock,
}

/// What happens when the pointer rests where a bar's hit margin overlaps a
/// revealed side panel (`AutoHideConflictMode`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConflictMode {
    /// The bar still reveals.
    Allow,
    /// The bar reveals only with the pointer on the outermost pixel row.
    AllowPixel,
    /// The bar never reveals while the side panel is hovered.
    Deny,
}

/// Timing and hit-test parameters of `AutoHideConfig`, with its defaults.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RevealConfig {
    /// Seconds the pointer must stay in the margin before the edge shows
    /// (`AutoHideDelayVisibleTime`).
    pub show_delay_secs: f64,
    /// Seconds without a reason to stay before the edge hides
    /// (`AutoHideDelayTime`).
    pub hide_delay_secs: f64,
    /// Which focus keeps the edge visible (`AutoHideFocusLockMode`).
    pub focus_lock: FocusLockMode,
    /// Whether a key press restarts a pending hide (`IsAutoHideKeyDownDelay`).
    pub key_down_delay: bool,
    /// Margin of the left and right hit zones (`AutoHideHitTestHorizontalMargin`).
    pub hit_margin_horizontal: f32,
    /// Margin of the top and bottom hit zones (`AutoHideHitTestVerticalMargin`).
    pub hit_margin_vertical: f32,
    /// Top bar against a hovered side panel (`AutoHideConflictTopMargin`).
    pub conflict_top: ConflictMode,
    /// Bottom bar against a hovered side panel (`AutoHideConflictBottomMargin`).
    pub conflict_bottom: ConflictMode,
}

impl Default for RevealConfig {
    fn default() -> Self {
        Self {
            show_delay_secs: 0.0,
            hide_delay_secs: 1.0,
            focus_lock: FocusLockMode::default(),
            key_down_delay: true,
            hit_margin_horizontal: 32.0,
            hit_margin_vertical: 32.0,
            conflict_top: ConflictMode::AllowPixel,
            conflict_bottom: ConflictMode::Allow,
        }
    }
}

/// A [`RevealConfig`] field that cannot be used.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InvalidRevealConfig(pub &'static str);

impl std::fmt::Display for InvalidRevealConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "reveal config field `{}` must be finite, not negative, and a delay at most {MAX_DELAY_SECS} seconds",
            self.0
        )
    }
}

impl std::error::Error for InvalidRevealConfig {}

impl RevealConfig {
    /// Reject delays or margins that are negative, infinite or NaN, and delays
    /// longer than [`MAX_DELAY_SECS`], so deadline arithmetic cannot overflow.
    pub fn validate(&self) -> Result<(), InvalidRevealConfig> {
        let fields = [
            ("show_delay_secs", self.show_delay_secs),
            ("hide_delay_secs", self.hide_delay_secs),
            (
                "hit_margin_horizontal",
                f64::from(self.hit_margin_horizontal),
            ),
            ("hit_margin_vertical", f64::from(self.hit_margin_vertical)),
        ];
        let delays = ["show_delay_secs", "hide_delay_secs"];
        let usable = |name: &str, value: f64| {
            value.is_finite()
                && value >= 0.0
                && (!delays.contains(&name) || value <= MAX_DELAY_SECS)
        };
        match fields.iter().find(|(name, value)| !usable(name, *value)) {
            Some((name, _)) => Err(InvalidRevealConfig(name)),
            None => Ok(()),
        }
    }

    fn show_delay(&self) -> Duration {
        Duration::from_secs_f64(self.show_delay_secs)
    }

    /// The hide delay, never below one millisecond so a menu that has just
    /// closed cannot hide the edge before the pointer position is known.
    fn hide_delay(&self) -> Duration {
        Duration::from_secs_f64(self.hide_delay_secs).max(Duration::from_millis(1))
    }

    fn margin(&self, edge: Edge) -> f32 {
        match edge {
            Edge::Left | Edge::Right => self.hit_margin_horizontal,
            Edge::Top | Edge::Bottom => self.hit_margin_vertical,
        }
    }
}

/// Where a piece of bottom chrome, such as the page slider, goes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ChromePlacement {
    /// Not shown at all.
    Hidden,
    /// Below the content, which gives way to it, at full opacity.
    Docked,
    /// Over the content on the bottom edge's auto-hide layer, shown when the
    /// pointer reaches the edge, its background at `opacity`.
    Overlay {
        /// How opaque the chrome's background is, from 0 to 1.
        opacity: f32,
    },
}

/// The `Slider` settings that decide whether the page slider lies over the
/// page: NeeView 46.3's `SliderConfig`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SliderOverlay {
    /// `Slider.IsEnabled`: whether the slider shows at all.
    pub enabled: bool,
    /// `Slider.IsHidePageSlider`: always auto-hide the slider.
    pub hide: bool,
    /// `Slider.IsHidePageSliderInAutoHideMode`: auto-hide the slider while the
    /// window is in auto-hide mode.
    pub hide_in_auto_hide_mode: bool,
    /// `Slider.Opacity`: the overlaid slider's background opacity, 0 to 1.
    pub opacity: f64,
}

impl SliderOverlay {
    /// `MainWindowModel.IsHidePageSlider`: the settings ask the slider to
    /// hide, always or in auto-hide mode, whether or not it is enabled.
    pub fn hides(&self, auto_hide_mode: bool) -> bool {
        self.hide || (self.hide_in_auto_hide_mode && auto_hide_mode)
    }

    /// `MainWindowModel.CanHidePageSlider` and
    /// `MainWindow.UpdatePageSliderLayout`: an enabled slider that hides,
    /// always or in auto-hide mode, moves to the overlay layer and takes
    /// `Opacity` for its background (`IsBackgroundOpacityEnabled`); otherwise
    /// it docks at full opacity.
    pub fn placement(&self, auto_hide_mode: bool) -> ChromePlacement {
        if !self.enabled {
            return ChromePlacement::Hidden;
        }
        if self.hides(auto_hide_mode) {
            // The setting is validated into [0, 1]; a stray value is clamped.
            #[allow(clippy::cast_possible_truncation)]
            let opacity = self.opacity.clamp(0.0, 1.0) as f32;
            ChromePlacement::Overlay {
                opacity: if opacity.is_nan() { 1.0 } else { opacity },
            }
        } else {
            ChromePlacement::Docked
        }
    }
}

/// The pointer's position inside a revealed side panel, for conflict checks.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SidePanelHover {
    /// Vertical pointer position inside the side panel frame.
    pub y: f32,
    /// Height of the side panel frame.
    pub height: f32,
}

/// Where the pointer is, as seen by one edge.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PointerState {
    /// The position in the window, or `None` once the pointer left it.
    pub position: Option<Point>,
    /// The window content area the margins are measured against.
    pub area: Size,
    /// Whether the pointer is over the edge's own content or its extra target.
    pub over_panel: bool,
    /// Set while the pointer is over a revealed side panel.
    pub side_panel: Option<SidePanelHover>,
}

/// What holds focus inside one edge.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FocusObservation {
    /// Keyboard focus is inside the edge.
    pub keyboard_within: bool,
    /// The keyboard-focused element is a text input inside the edge.
    pub keyboard_text_input: bool,
    /// An element inside the edge owns logical focus.
    pub logical_within: bool,
    /// The logically focused element inside the edge is a text input.
    pub logical_text_input: bool,
}

/// A command's request to show, hide or flip an edge once.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StateRequest {
    /// Show the edge.
    Enable,
    /// Hide the edge.
    Disable,
    /// Flip the current visibility.
    Toggle,
}

/// How a new target overrides a pending one that points the same way.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Overwrite {
    /// Keep the pending deadline when it is earlier.
    Shorten,
    /// Always restart the deadline.
    Force,
}

/// `DelayValue<bool>`: a value that reaches its target after a delay.
#[derive(Clone, Copy, Debug)]
struct Delayed {
    current: bool,
    target: bool,
    due: Option<Duration>,
}

impl Delayed {
    fn new(current: bool) -> Self {
        Self {
            current,
            target: current,
            due: None,
        }
    }

    fn set(&mut self, now: Duration, value: bool, delay: Duration, overwrite: Overwrite) {
        if self.target == value {
            match (self.due, overwrite) {
                (None, _) => return,
                (Some(due), Overwrite::Shorten) if due < now + delay => return,
                _ => {}
            }
        }
        self.target = value;
        if delay.is_zero() {
            self.flush();
        } else {
            self.due = Some(now + delay);
        }
    }

    fn flush(&mut self) {
        self.due = None;
        self.current = self.target;
    }

    fn tick(&mut self, now: Duration) {
        if self.due.is_some_and(|due| due <= now) {
            self.flush();
        }
    }
}

/// One edge's reveal state.
#[derive(Clone, Debug)]
pub struct EdgeReveal {
    edge: Edge,
    config: RevealConfig,
    enabled: bool,
    visibility: Delayed,
    mouse_over: bool,
    focus_lock: bool,
    locked: bool,
    /// The newest pointer sample, kept while the edge is not auto-hide so that
    /// enabling auto-hide can recompute hover without a new event.
    last_pointer: Option<PointerState>,
}

impl EdgeReveal {
    /// An edge that is visible when `enabled` is false, and otherwise starts
    /// hidden until the pointer, focus or a command asks for it.
    pub fn new(edge: Edge, config: RevealConfig, enabled: bool) -> Self {
        let mut reveal = Self {
            edge,
            config,
            enabled,
            visibility: Delayed::new(true),
            mouse_over: false,
            focus_lock: false,
            locked: false,
            last_pointer: None,
        };
        reveal.update(Duration::ZERO, true, true);
        reveal
    }

    /// Whether the edge auto-hides, rather than always showing.
    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// The timing and hit-test parameters the edge follows.
    pub fn config(&self) -> &RevealConfig {
        &self.config
    }

    /// Whether the edge is currently shown.
    pub fn is_visible(&self) -> bool {
        self.visibility.current
    }

    /// The time at which [`Self::tick`] will change the visibility, if any.
    pub fn next_wakeup(&self) -> Option<Duration> {
        self.visibility.due
    }

    /// Switch between auto-hide (`true`) and an always-visible mode.
    pub fn set_enabled(&mut self, now: Duration, enabled: bool) -> Option<bool> {
        self.enabled = enabled;
        self.apply(|reveal| {
            reveal.mouse_over = reveal
                .last_pointer
                .is_some_and(|pointer| reveal.is_pointer_inside(&pointer));
            reveal.update(now, true, true);
        })
    }

    /// Hold the edge visible, for example while a menu from it is open
    /// (`IsVisibleLocked`).
    pub fn set_locked(&mut self, now: Duration, locked: bool) -> Option<bool> {
        self.locked = locked;
        self.apply(|reveal| reveal.update(now, false, false))
    }

    /// Feed the pointer position.
    pub fn pointer(&mut self, now: Duration, pointer: &PointerState) -> Option<bool> {
        self.last_pointer = Some(*pointer);
        self.apply(|reveal| {
            reveal.mouse_over = reveal.is_pointer_inside(pointer);
            reveal.update(now, false, false);
        })
    }

    /// Feed a focus change inside the edge.
    pub fn focus(&mut self, now: Duration, focus: FocusObservation) -> Option<bool> {
        self.apply(|reveal| {
            reveal.focus_lock = reveal.is_focus_locked(focus);
            reveal.update(now, false, false);
        })
    }

    /// Feed a key press: a pending hide restarts, so typing keeps the edge up.
    pub fn key_down(&mut self, now: Duration) -> Option<bool> {
        if !self.enabled || !self.config.key_down_delay || self.can_show() {
            return None;
        }
        self.apply(|reveal| {
            reveal
                .visibility
                .set(now, false, reveal.config.hide_delay(), Overwrite::Force);
        })
    }

    /// Show, hide or flip the edge for a command, then let the normal rules
    /// take over again. Returns whether the edge is visible afterwards.
    pub fn visible_once(&mut self, now: Duration, request: StateRequest) -> bool {
        if !self.enabled {
            return self.is_visible();
        }
        let visible = match request {
            StateRequest::Enable => true,
            StateRequest::Disable => false,
            StateRequest::Toggle => !self.is_visible(),
        };
        self.visibility
            .set(now, visible, Duration::ZERO, Overwrite::Force);
        self.update(now, false, false);
        self.is_visible()
    }

    /// Advance time and apply a pending visibility change that came due.
    pub fn tick(&mut self, now: Duration) -> Option<bool> {
        self.apply(|reveal| reveal.visibility.tick(now))
    }

    fn apply(&mut self, change: impl FnOnce(&mut Self)) -> Option<bool> {
        let before = self.is_visible();
        change(self);
        let after = self.is_visible();
        (before != after).then_some(after)
    }

    fn can_show_now(&self) -> bool {
        !self.enabled || self.locked || self.focus_lock
    }

    fn can_show_after_delay(&self) -> bool {
        self.enabled && self.mouse_over
    }

    fn can_show(&self) -> bool {
        self.can_show_now() || self.can_show_after_delay()
    }

    /// `UpdateVisibility`: turn the three reasons to stay visible into a target.
    ///
    /// NeeView waits the show delay whenever the pointer is over the edge,
    /// even when a lock or focus would show it at once; here a reason to show
    /// now wins, so focus entering a hovered edge never waits for it.
    fn update(&mut self, now: Duration, immediately: bool, force: bool) {
        let overwrite = if force {
            Overwrite::Force
        } else {
            Overwrite::Shorten
        };
        if self.can_show() {
            let delay = if self.can_show_now() {
                Duration::ZERO
            } else {
                self.config.show_delay()
            };
            self.visibility.set(now, true, delay, overwrite);
        } else {
            let delay = if immediately {
                Duration::ZERO
            } else {
                self.config.hide_delay()
            };
            self.visibility.set(now, false, delay, overwrite);
        }
    }

    fn is_pointer_inside(&self, pointer: &PointerState) -> bool {
        let Some(position) = pointer.position else {
            return false;
        };
        if !self.enabled {
            return false;
        }
        if pointer.over_panel {
            return true;
        }
        if self.conflict_suppresses(pointer.side_panel) {
            return false;
        }
        let margin = self.config.margin(self.edge);
        match self.edge {
            Edge::Left => position.x < margin,
            Edge::Top => position.y < margin,
            Edge::Right => position.x > pointer.area.width - margin - 1.0,
            Edge::Bottom => position.y > pointer.area.height - margin - 1.0,
        }
    }

    /// `IsIgnoreMouseOverAppendix` of `NeeView/MainWindow/MenuAutoHideDescription.cs`
    /// and `StatusAutoHideDescription.cs`: only top and bottom bars conflict
    /// with a hovered side panel.
    fn conflict_suppresses(&self, hover: Option<SidePanelHover>) -> bool {
        let Some(hover) = hover else {
            return false;
        };
        let (mode, off_edge) = match self.edge {
            Edge::Top => (self.config.conflict_top, hover.y > EDGE_PIXEL),
            Edge::Bottom => (
                self.config.conflict_bottom,
                hover.y < hover.height - EDGE_PIXEL,
            ),
            Edge::Left | Edge::Right => return false,
        };
        match mode {
            ConflictMode::Allow => false,
            ConflictMode::AllowPixel => off_edge,
            ConflictMode::Deny => true,
        }
    }

    fn is_focus_locked(&self, focus: FocusObservation) -> bool {
        match self.config.focus_lock {
            FocusLockMode::None => false,
            FocusLockMode::FocusLock => focus.keyboard_within,
            FocusLockMode::TextBoxFocusLock => focus.keyboard_within && focus.keyboard_text_input,
            FocusLockMode::LogicalFocusLock => focus.logical_within,
            FocusLockMode::LogicalTextBoxFocusLock => {
                focus.logical_within && focus.logical_text_input
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const AREA: Size = Size::new(1000.0, 800.0);

    fn ms(value: u64) -> Duration {
        Duration::from_millis(value)
    }

    fn at(x: f32, y: f32) -> PointerState {
        PointerState {
            position: Some(Point::new(x, y)),
            area: AREA,
            over_panel: false,
            side_panel: None,
        }
    }

    fn left() -> EdgeReveal {
        EdgeReveal::new(Edge::Left, RevealConfig::default(), true)
    }

    #[test]
    fn auto_hide_edge_starts_hidden_and_pinned_edge_starts_visible() {
        assert!(!left().is_visible());
        assert!(left().is_enabled());
        assert_eq!(left().config(), &RevealConfig::default());
        let pinned = EdgeReveal::new(Edge::Left, RevealConfig::default(), false);
        assert!(pinned.is_visible());
        assert!(!pinned.is_enabled());
    }

    #[test]
    fn pointer_in_the_hit_margin_reveals_immediately_with_no_show_delay() {
        let mut edge = left();
        assert_eq!(edge.pointer(ms(10), &at(31.0, 400.0)), Some(true));
        assert!(edge.is_visible());
    }

    #[test]
    fn pointer_outside_the_hit_margin_does_nothing() {
        let mut edge = left();
        assert_eq!(edge.pointer(ms(10), &at(32.0, 400.0)), None);
        assert!(!edge.is_visible());
    }

    #[test]
    fn show_delay_postpones_the_reveal_until_it_elapses() {
        let config = RevealConfig {
            show_delay_secs: 0.25,
            ..RevealConfig::default()
        };
        let mut edge = EdgeReveal::new(Edge::Left, config, true);
        assert_eq!(edge.pointer(ms(100), &at(5.0, 5.0)), None);
        assert_eq!(edge.next_wakeup(), Some(ms(350)));
        assert_eq!(edge.tick(ms(349)), None);
        assert_eq!(edge.tick(ms(350)), Some(true));
        assert_eq!(edge.next_wakeup(), None);
    }

    #[test]
    fn a_lock_or_focus_shows_a_hovered_edge_without_the_show_delay() {
        let config = RevealConfig {
            show_delay_secs: 0.25,
            ..RevealConfig::default()
        };
        let mut edge = EdgeReveal::new(Edge::Left, config, true);
        edge.pointer(ms(100), &at(5.0, 5.0));
        assert!(!edge.is_visible());
        let focused = FocusObservation {
            logical_within: true,
            logical_text_input: true,
            ..FocusObservation::default()
        };
        assert_eq!(edge.focus(ms(110), focused), Some(true));
        assert_eq!(edge.next_wakeup(), None);

        let mut edge = EdgeReveal::new(Edge::Left, config, true);
        edge.pointer(ms(100), &at(5.0, 5.0));
        assert_eq!(edge.set_locked(ms(120), true), Some(true));
    }

    #[test]
    fn leaving_before_the_show_delay_cancels_the_reveal() {
        let config = RevealConfig {
            show_delay_secs: 0.25,
            ..RevealConfig::default()
        };
        let mut edge = EdgeReveal::new(Edge::Left, config, true);
        edge.pointer(ms(100), &at(5.0, 5.0));
        edge.pointer(ms(200), &at(500.0, 5.0));
        assert_eq!(edge.tick(ms(2_000)), None);
        assert!(!edge.is_visible());
    }

    #[test]
    fn leaving_hides_only_after_the_hide_delay() {
        let mut edge = left();
        edge.pointer(ms(0), &at(5.0, 400.0));
        assert_eq!(edge.pointer(ms(500), &at(500.0, 400.0)), None);
        assert_eq!(edge.next_wakeup(), Some(ms(1_500)));
        assert_eq!(edge.tick(ms(1_499)), None);
        assert_eq!(edge.tick(ms(1_500)), Some(false));
    }

    #[test]
    fn returning_within_the_hide_delay_cancels_the_hide() {
        let mut edge = left();
        edge.pointer(ms(0), &at(5.0, 400.0));
        edge.pointer(ms(500), &at(500.0, 400.0));
        assert_eq!(edge.pointer(ms(900), &at(5.0, 400.0)), None);
        assert_eq!(edge.next_wakeup(), None);
        assert_eq!(edge.tick(ms(5_000)), None);
        assert!(edge.is_visible());
    }

    #[test]
    fn a_pointer_that_left_the_window_hides_the_edge() {
        let mut edge = left();
        edge.pointer(ms(0), &at(5.0, 400.0));
        let gone = PointerState {
            position: None,
            ..at(0.0, 0.0)
        };
        edge.pointer(ms(10), &gone);
        assert_eq!(edge.tick(ms(1_010)), Some(false));
    }

    #[test]
    fn pointer_over_the_revealed_panel_keeps_it_visible() {
        let mut edge = left();
        edge.pointer(ms(0), &at(5.0, 400.0));
        let over = PointerState {
            over_panel: true,
            ..at(200.0, 400.0)
        };
        edge.pointer(ms(10), &over);
        assert_eq!(edge.next_wakeup(), None);
        assert!(edge.is_visible());
    }

    #[test]
    fn right_and_bottom_margins_are_measured_from_the_far_side() {
        let mut right = EdgeReveal::new(Edge::Right, RevealConfig::default(), true);
        assert_eq!(right.pointer(ms(0), &at(967.0, 10.0)), None);
        assert_eq!(right.pointer(ms(0), &at(968.0, 10.0)), Some(true));
        let mut bottom = EdgeReveal::new(Edge::Bottom, RevealConfig::default(), true);
        assert_eq!(bottom.pointer(ms(0), &at(10.0, 767.0)), None);
        assert_eq!(bottom.pointer(ms(0), &at(10.0, 768.0)), Some(true));
    }

    #[test]
    fn top_margin_uses_the_vertical_setting_and_left_the_horizontal_one() {
        let config = RevealConfig {
            hit_margin_horizontal: 10.0,
            hit_margin_vertical: 50.0,
            ..RevealConfig::default()
        };
        let mut left = EdgeReveal::new(Edge::Left, config, true);
        assert_eq!(left.pointer(ms(0), &at(20.0, 40.0)), None);
        let mut top = EdgeReveal::new(Edge::Top, config, true);
        assert_eq!(top.pointer(ms(0), &at(500.0, 40.0)), Some(true));
    }

    #[test]
    fn a_focused_text_input_keeps_the_edge_visible_until_focus_leaves() {
        let mut edge = left();
        edge.pointer(ms(0), &at(5.0, 400.0));
        edge.pointer(ms(10), &at(500.0, 400.0));
        let typing = FocusObservation {
            logical_within: true,
            logical_text_input: true,
            ..FocusObservation::default()
        };
        edge.focus(ms(20), typing);
        assert_eq!(edge.next_wakeup(), None);
        assert_eq!(edge.tick(ms(9_000)), None);
        assert_eq!(edge.focus(ms(9_100), FocusObservation::default()), None);
        assert_eq!(edge.tick(ms(10_100)), Some(false));
    }

    #[test]
    fn each_focus_lock_mode_reads_its_own_flags() {
        let keyboard = FocusObservation {
            keyboard_within: true,
            ..FocusObservation::default()
        };
        let keyboard_text = FocusObservation {
            keyboard_text_input: true,
            ..keyboard
        };
        let logical = FocusObservation {
            logical_within: true,
            ..FocusObservation::default()
        };
        let logical_text = FocusObservation {
            logical_text_input: true,
            ..logical
        };
        let table = [
            (FocusLockMode::None, [false, false, false, false]),
            (FocusLockMode::FocusLock, [true, true, false, false]),
            (FocusLockMode::TextBoxFocusLock, [false, true, false, false]),
            (FocusLockMode::LogicalFocusLock, [false, false, true, true]),
            (
                FocusLockMode::LogicalTextBoxFocusLock,
                [false, false, false, true],
            ),
        ];
        for (mode, expected) in table {
            let config = RevealConfig {
                focus_lock: mode,
                ..RevealConfig::default()
            };
            let edge = EdgeReveal::new(Edge::Left, config, true);
            let got = [keyboard, keyboard_text, logical, logical_text]
                .map(|focus| edge.is_focus_locked(focus));
            assert_eq!(got, expected, "{mode:?}");
        }
    }

    #[test]
    fn key_press_restarts_a_pending_hide() {
        let mut edge = left();
        edge.pointer(ms(0), &at(5.0, 400.0));
        edge.pointer(ms(100), &at(500.0, 400.0));
        assert_eq!(edge.next_wakeup(), Some(ms(1_100)));
        assert_eq!(edge.key_down(ms(900)), None);
        assert_eq!(edge.next_wakeup(), Some(ms(1_900)));
    }

    #[test]
    fn key_press_changes_nothing_when_disabled_or_when_visibility_is_justified() {
        let config = RevealConfig {
            key_down_delay: false,
            ..RevealConfig::default()
        };
        let mut off = EdgeReveal::new(Edge::Left, config, true);
        off.pointer(ms(0), &at(5.0, 400.0));
        off.pointer(ms(100), &at(500.0, 400.0));
        off.key_down(ms(900));
        assert_eq!(off.next_wakeup(), Some(ms(1_100)));

        let mut hovered = left();
        hovered.pointer(ms(0), &at(5.0, 400.0));
        assert_eq!(hovered.key_down(ms(10)), None);
        assert_eq!(hovered.next_wakeup(), None);

        let mut pinned = EdgeReveal::new(Edge::Left, RevealConfig::default(), false);
        assert_eq!(pinned.key_down(ms(10)), None);
    }

    #[test]
    fn a_locked_edge_stays_until_unlocked_then_hides_after_the_delay() {
        let mut edge = left();
        assert_eq!(edge.set_locked(ms(0), true), Some(true));
        assert_eq!(edge.tick(ms(9_000)), None);
        assert_eq!(edge.set_locked(ms(9_000), false), None);
        assert_eq!(edge.tick(ms(10_000)), Some(false));
    }

    #[test]
    fn disabling_auto_hide_shows_the_edge_and_enabling_hides_it_again() {
        let mut edge = left();
        assert_eq!(edge.set_enabled(ms(0), false), Some(true));
        assert_eq!(edge.set_enabled(ms(1), true), Some(false));
    }

    #[test]
    fn visible_once_shows_the_edge_then_lets_it_hide_after_the_delay() {
        let mut edge = left();
        assert!(edge.visible_once(ms(0), StateRequest::Enable));
        assert_eq!(edge.next_wakeup(), Some(ms(1_000)));
        assert_eq!(edge.tick(ms(1_000)), Some(false));
    }

    #[test]
    fn visible_once_toggle_flips_and_disable_hides_at_once() {
        let mut edge = left();
        assert!(edge.visible_once(ms(0), StateRequest::Toggle));
        assert!(!edge.visible_once(ms(1), StateRequest::Toggle));
        edge.visible_once(ms(2), StateRequest::Enable);
        assert!(!edge.visible_once(ms(3), StateRequest::Disable));
    }

    #[test]
    fn visible_once_is_ignored_when_the_edge_is_not_auto_hide() {
        let mut edge = EdgeReveal::new(Edge::Left, RevealConfig::default(), false);
        assert!(edge.visible_once(ms(0), StateRequest::Disable));
    }

    fn side_panel(y: f32) -> Option<SidePanelHover> {
        Some(SidePanelHover { y, height: 800.0 })
    }

    #[test]
    fn conflict_modes_decide_whether_the_top_bar_reveals_over_a_hovered_panel() {
        let reveals = |mode, y| {
            let config = RevealConfig {
                conflict_top: mode,
                ..RevealConfig::default()
            };
            let mut bar = EdgeReveal::new(Edge::Top, config, true);
            let state = PointerState {
                side_panel: side_panel(y),
                ..at(100.0, y)
            };
            bar.pointer(ms(0), &state) == Some(true)
        };
        assert!(reveals(ConflictMode::Allow, 20.0));
        assert!(!reveals(ConflictMode::AllowPixel, 20.0));
        assert!(reveals(ConflictMode::AllowPixel, 1.0));
        assert!(!reveals(ConflictMode::Deny, 1.0));
    }

    #[test]
    fn conflict_modes_decide_whether_the_bottom_bar_reveals_over_a_hovered_panel() {
        let reveals = |mode, y| {
            let config = RevealConfig {
                conflict_bottom: mode,
                ..RevealConfig::default()
            };
            let mut bar = EdgeReveal::new(Edge::Bottom, config, true);
            let state = PointerState {
                side_panel: side_panel(y),
                ..at(100.0, y)
            };
            bar.pointer(ms(0), &state) == Some(true)
        };
        assert!(reveals(ConflictMode::Allow, 790.0));
        assert!(!reveals(ConflictMode::AllowPixel, 790.0));
        assert!(reveals(ConflictMode::AllowPixel, 799.0));
        assert!(!reveals(ConflictMode::Deny, 799.0));
    }

    #[test]
    fn side_edges_ignore_conflicts_with_a_hovered_side_panel() {
        let mut edge = EdgeReveal::new(Edge::Right, RevealConfig::default(), true);
        let state = PointerState {
            side_panel: side_panel(400.0),
            ..at(990.0, 400.0)
        };
        assert_eq!(edge.pointer(ms(0), &state), Some(true));
    }

    #[test]
    fn a_pending_hide_that_is_earlier_is_not_postponed_by_a_repeat() {
        let mut edge = left();
        edge.pointer(ms(0), &at(5.0, 400.0));
        edge.pointer(ms(100), &at(500.0, 400.0));
        edge.pointer(ms(600), &at(501.0, 400.0));
        assert_eq!(edge.next_wakeup(), Some(ms(1_100)));
    }

    #[test]
    fn default_config_matches_neeview_autohide_defaults() {
        let config = RevealConfig::default();
        assert_eq!(config.hide_delay_secs, 1.0);
        assert_eq!(config.show_delay_secs, 0.0);
        assert_eq!(config.hit_margin_horizontal, 32.0);
        assert_eq!(config.hit_margin_vertical, 32.0);
        assert_eq!(config.focus_lock, FocusLockMode::LogicalTextBoxFocusLock);
        assert!(config.key_down_delay);
        assert_eq!(config.conflict_top, ConflictMode::AllowPixel);
        assert_eq!(config.conflict_bottom, ConflictMode::Allow);
    }

    #[test]
    fn a_stationary_pointer_in_the_margin_keeps_the_edge_when_auto_hide_turns_on() {
        let mut edge = EdgeReveal::new(Edge::Left, RevealConfig::default(), false);
        edge.pointer(ms(0), &at(5.0, 400.0));
        assert_eq!(edge.set_enabled(ms(10), true), None);
        assert!(edge.is_visible());
        assert_eq!(edge.next_wakeup(), None);
    }

    #[test]
    fn a_pointer_outside_the_margin_lets_auto_hide_turn_the_edge_off() {
        let mut edge = EdgeReveal::new(Edge::Left, RevealConfig::default(), false);
        edge.pointer(ms(0), &at(500.0, 400.0));
        assert_eq!(edge.set_enabled(ms(10), true), Some(false));
    }

    #[test]
    fn delays_beyond_an_hour_are_rejected_before_they_can_overflow() {
        let huge = RevealConfig {
            hide_delay_secs: 1e30,
            ..RevealConfig::default()
        };
        assert_eq!(huge.validate(), Err(InvalidRevealConfig("hide_delay_secs")));
        let edge = RevealConfig {
            show_delay_secs: MAX_DELAY_SECS,
            ..RevealConfig::default()
        };
        assert_eq!(edge.validate(), Ok(()));
        let over = RevealConfig {
            show_delay_secs: MAX_DELAY_SECS + 1.0,
            ..RevealConfig::default()
        };
        assert_eq!(over.validate(), Err(InvalidRevealConfig("show_delay_secs")));
    }

    #[test]
    fn validation_names_the_first_unusable_field() {
        assert_eq!(RevealConfig::default().validate(), Ok(()));
        let bad = RevealConfig {
            hide_delay_secs: -1.0,
            ..RevealConfig::default()
        };
        assert_eq!(bad.validate(), Err(InvalidRevealConfig("hide_delay_secs")));
        let nan = RevealConfig {
            hit_margin_vertical: f32::NAN,
            ..RevealConfig::default()
        };
        let error = nan.validate().unwrap_err();
        assert_eq!(error.0, "hit_margin_vertical");
        assert!(error.to_string().contains("hit_margin_vertical"));
    }

    fn slider(hide: bool, in_auto_hide_mode: bool) -> SliderOverlay {
        SliderOverlay {
            enabled: true,
            hide,
            hide_in_auto_hide_mode: in_auto_hide_mode,
            opacity: 0.5,
        }
    }

    #[test]
    fn the_slider_overlays_when_it_hides_always_or_in_auto_hide_mode() {
        let overlay = ChromePlacement::Overlay { opacity: 0.5 };
        assert_eq!(slider(true, false).placement(false), overlay);
        assert_eq!(slider(true, false).placement(true), overlay);
        assert_eq!(slider(false, true).placement(true), overlay);
        assert_eq!(
            slider(false, true).placement(false),
            ChromePlacement::Docked
        );
        assert_eq!(
            slider(false, false).placement(true),
            ChromePlacement::Docked
        );
    }

    #[test]
    fn a_disabled_slider_is_hidden_whatever_else_is_set() {
        let off = SliderOverlay {
            enabled: false,
            ..slider(true, true)
        };
        assert_eq!(off.placement(true), ChromePlacement::Hidden);
        // The settings still ask it to hide, which decides what showing it
        // does.
        assert!(off.hides(false));
        assert!(!slider(false, true).hides(false));
        assert!(slider(false, true).hides(true));
    }

    #[test]
    fn overlay_opacity_is_clamped_and_a_nan_draws_opaque() {
        let opacity = |value| {
            let overlay = SliderOverlay {
                opacity: value,
                ..slider(true, false)
            };
            match overlay.placement(false) {
                ChromePlacement::Overlay { opacity } => opacity,
                other => panic!("{other:?}"),
            }
        };
        assert_eq!(opacity(1.5), 1.0);
        assert_eq!(opacity(-1.0), 0.0);
        assert_eq!(opacity(0.25), 0.25);
        assert_eq!(opacity(f64::NAN), 1.0);
    }

    #[test]
    fn hide_delay_never_drops_below_one_millisecond() {
        let config = RevealConfig {
            hide_delay_secs: 0.0,
            ..RevealConfig::default()
        };
        let mut edge = EdgeReveal::new(Edge::Left, config, true);
        edge.pointer(ms(0), &at(5.0, 5.0));
        edge.pointer(ms(10), &at(500.0, 5.0));
        assert_eq!(edge.next_wakeup(), Some(ms(11)));
    }
}
