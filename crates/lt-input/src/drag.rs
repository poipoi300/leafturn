//! NeeView's drag actions: their names, the button and modifier keys that
//! start them, and the events a drag in progress emits.
//!
//! This follows `DragActionTable`, `DragKey` and `MouseInputDrag`. Pressing a
//! button while holding modifiers arms a click. Moving past the drag distance
//! with that exact combination held starts the drag action bound to it, which
//! spends the click. The router emits [`DragEvent`]s for it, with no window or
//! clock in them, so replaying the same input gives the same events.

use std::{collections::BTreeMap, fmt, str::FromStr};

use crate::{
    chord::Modifiers,
    mouse::Point,
    trigger::{Button, Buttons},
};

/// A drag action, named as the keys of NeeView's `DragActionTable`.
///
/// The variants are in the table's order, which decides which action wins when
/// two are bound to the same [`DragKey`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DragActionId {
    /// Rotate about the rotate centre by the angle the pointer sweeps.
    Angle,
    /// Rotate by how far the pointer moves sideways.
    AngleSlider,
    /// Zoom by how far the pointer is from the scale centre.
    Scale,
    /// Zoom by how far the pointer moves sideways.
    ScaleSlider,
    /// Like `Scale`, for the book's base scale.
    BaseScale,
    /// Like `ScaleSlider`, for the book's base scale.
    BaseScaleSlider,
    /// Flip left to right when the pointer crosses a threshold sideways.
    FlipHorizontal,
    /// Flip top to bottom when the pointer crosses a threshold vertically.
    FlipVertical,
    /// Pan the page with the pointer.
    Move,
    /// Pan faster the larger the page is against the view.
    MoveScale,
    /// Rubber-band a region of the page and zoom to it on release.
    MarqueeZoom,
    /// Move the window.
    WindowMove,
    /// The right-button mouse gesture, which the router draws itself.
    Gesture,
}

/// NeeView's `DragActionCategory`, which groups the actions in its editor.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DragCategory {
    /// Not grouped.
    None,
    /// Zoom.
    Scale,
    /// Rotation.
    Angle,
    /// Mirroring.
    Flip,
    /// Panning.
    Point,
}

impl DragActionId {
    /// Every action, in `DragActionTable` order.
    pub const ALL: [Self; 13] = [
        Self::Angle,
        Self::AngleSlider,
        Self::Scale,
        Self::ScaleSlider,
        Self::BaseScale,
        Self::BaseScaleSlider,
        Self::FlipHorizontal,
        Self::FlipVertical,
        Self::Move,
        Self::MoveScale,
        Self::MarqueeZoom,
        Self::WindowMove,
        Self::Gesture,
    ];

    /// The name NeeView keys the action by: its class name without
    /// `DragAction`.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Angle => "Angle",
            Self::AngleSlider => "AngleSlider",
            Self::Scale => "Scale",
            Self::ScaleSlider => "ScaleSlider",
            Self::BaseScale => "BaseScale",
            Self::BaseScaleSlider => "BaseScaleSlider",
            Self::FlipHorizontal => "FlipHorizontal",
            Self::FlipVertical => "FlipVertical",
            Self::Move => "Move",
            Self::MoveScale => "MoveScale",
            Self::MarqueeZoom => "MarqueeZoom",
            Self::WindowMove => "WindowMove",
            Self::Gesture => "Gesture",
        }
    }

    /// The group NeeView lists the action under.
    pub const fn category(self) -> DragCategory {
        match self {
            Self::Angle | Self::AngleSlider => DragCategory::Angle,
            Self::Scale
            | Self::ScaleSlider
            | Self::BaseScale
            | Self::BaseScaleSlider
            | Self::MarqueeZoom => DragCategory::Scale,
            Self::FlipHorizontal | Self::FlipVertical => DragCategory::Flip,
            Self::Move | Self::MoveScale => DragCategory::Point,
            Self::WindowMove | Self::Gesture => DragCategory::None,
        }
    }

    /// NeeView's default key, from each action's constructor. Most actions
    /// have none, which is [`DragKey::NONE`].
    pub const fn default_key(self) -> DragKey {
        match self {
            Self::Move => DragKey::of(Modifiers::NONE, Buttons::LEFT),
            Self::Angle => DragKey::of(Modifiers::SHIFT, Buttons::LEFT),
            Self::ScaleSlider => DragKey::of(Modifiers::CTRL, Buttons::LEFT),
            Self::FlipHorizontal => DragKey::of(Modifiers::ALT, Buttons::LEFT),
            Self::WindowMove => DragKey::of(Modifiers::NONE, Buttons::LEFT_AND_RIGHT),
            Self::Gesture => DragKey::of(Modifiers::NONE, Buttons::RIGHT),
            Self::AngleSlider
            | Self::Scale
            | Self::BaseScale
            | Self::BaseScaleSlider
            | Self::FlipVertical
            | Self::MoveScale
            | Self::MarqueeZoom => DragKey::NONE,
        }
    }

    /// Whether the router starts the action as a drag and the reader runs it.
    /// Only the gesture is left out: the router's own recogniser draws it.
    pub const fn starts_drag(self) -> bool {
        !matches!(self, Self::Gesture)
    }
}

impl fmt::Display for DragActionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// A name that is no drag action.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0:?} is not a drag action")]
pub struct DragActionError(pub String);

impl FromStr for DragActionId {
    type Err = DragActionError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .into_iter()
            .find(|action| action.name() == text)
            .ok_or_else(|| DragActionError(text.to_owned()))
    }
}

impl Modifiers {
    const NONE: Self = Self {
        ctrl: false,
        alt: false,
        shift: false,
        meta: false,
    };
    const CTRL: Self = Self {
        ctrl: true,
        ..Self::NONE
    };
    const ALT: Self = Self {
        alt: true,
        ..Self::NONE
    };
    const SHIFT: Self = Self {
        shift: true,
        ..Self::NONE
    };
}

impl Buttons {
    const LEFT: Self = Self::NONE.with(Button::Left);
    const RIGHT: Self = Self::NONE.with(Button::Right);
    const LEFT_AND_RIGHT: Self = Self::NONE.with(Button::Left).with(Button::Right);

    const fn with(mut self, button: Button) -> Self {
        self.insert(button);
        self
    }
}

/// The mouse buttons and modifier keys that start a drag action: NeeView's
/// `DragKey`. The match is exact, so `LeftButton` does not start with Shift
/// held. A key with no button is unbound.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DragKey {
    /// The modifier keys held.
    pub modifiers: Modifiers,
    /// Every mouse button held.
    pub buttons: Buttons,
}

impl DragKey {
    /// The unbound key, NeeView's `DragKey.Empty`.
    pub const NONE: Self = Self::of(Modifiers::NONE, Buttons::NONE);

    /// A key of `buttons` held with `modifiers`.
    pub const fn of(modifiers: Modifiers, buttons: Buttons) -> Self {
        Self { modifiers, buttons }
    }

    /// Whether any button is named, which is NeeView's `IsValid`.
    pub const fn is_valid(self) -> bool {
        !self.buttons.is_empty()
    }

    /// Parses a `keymap.toml` drag-key spelling case-insensitively (`LeftButton`,
    /// `ctrl+middlebutton`, or empty for [`Self::NONE`]), without discarding
    /// trailing comma-separated entries.
    ///
    /// # Errors
    ///
    /// Refuses unknown modifier or button names and non-empty chords that name
    /// no mouse button.
    pub fn parse_insensitive(text: &str) -> Result<Self, DragKeyError> {
        let text = text.trim();
        if text.is_empty() {
            return Ok(Self::NONE);
        }
        let mut key = Self::NONE;
        for raw in text.split('+') {
            let part = raw.trim();
            match part.to_ascii_lowercase().as_str() {
                "ctrl" | "control" => key.modifiers.ctrl = true,
                "alt" | "option" | "opt" => key.modifiers.alt = true,
                "shift" => key.modifiers.shift = true,
                "windows" | "meta" | "cmd" | "command" | "super" | "win" => {
                    key.modifiers.meta = true;
                }
                "leftbutton" | "leftdrag" => key.buttons.insert(Button::Left),
                "middlebutton" | "middledrag" => key.buttons.insert(Button::Middle),
                "rightbutton" | "rightdrag" => key.buttons.insert(Button::Right),
                "xbutton1" | "xbutton1button" | "xbutton1drag" => key.buttons.insert(Button::Back),
                "xbutton2" | "xbutton2button" | "xbutton2drag" => {
                    key.buttons.insert(Button::Forward);
                }
                _ => return Err(DragKeyError::Unsupported(part.to_owned())),
            }
        }
        if key.buttons.is_empty() {
            return Err(DragKeyError::NoButton(text.to_owned()));
        }
        Ok(key)
    }
}

/// Why text is not a drag key.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum DragKeyError {
    /// A part is neither a modifier nor a mouse button.
    #[error("{0:?} is neither a modifier nor a mouse button")]
    Unsupported(String),
    /// Modifiers without a button start nothing.
    #[error("{0:?} names no mouse button")]
    NoButton(String),
}

/// The button a NeeView `MouseButtonBits` name stands for.
fn button_of(name: &str) -> Option<Button> {
    Some(match name {
        "LeftButton" => Button::Left,
        "MiddleButton" => Button::Middle,
        "RightButton" => Button::Right,
        "XButton1" => Button::Back,
        "XButton2" => Button::Forward,
        _ => return None,
    })
}

const fn button_name(button: Button) -> &'static str {
    match button {
        Button::Left => "LeftButton",
        Button::Middle => "MiddleButton",
        Button::Right => "RightButton",
        Button::Back => "XButton1",
        Button::Forward => "XButton2",
    }
}

impl FromStr for DragKey {
    type Err = DragKeyError;

    /// `DragKeyConverter.ConvertFromString`. Text is `+`-joined `Alt`, `Ctrl`
    /// or `Control`, `Shift`, `Windows`, and `LeftButton`, `MiddleButton`,
    /// `RightButton`, `XButton1` and `XButton2`, matched exactly. `Drag` may
    /// stand for `Button`, and only the first of several comma-separated keys
    /// counts. Empty text is the unbound key.
    fn from_str(text: &str) -> Result<Self, Self::Err> {
        if text.is_empty() {
            return Ok(Self::NONE);
        }
        let first = text.split(',').next().unwrap_or_default();
        let source = first.replace("Drag", "Button");
        let mut key = Self::NONE;
        for part in source.split('+') {
            match part {
                "None" => {}
                "Ctrl" | "Control" => key.modifiers.ctrl = true,
                "Alt" => key.modifiers.alt = true,
                "Shift" => key.modifiers.shift = true,
                "Windows" => key.modifiers.meta = true,
                other => match button_of(other) {
                    Some(button) => key.buttons.insert(button),
                    None => return Err(DragKeyError::Unsupported(other.to_owned())),
                },
            }
        }
        if key.buttons.is_empty() {
            return Err(DragKeyError::NoButton(first.to_owned()));
        }
        Ok(key)
    }
}

impl fmt::Display for DragKey {
    /// `DragKeyConverter.ConvertToString`: modifiers in `ModifierKeys` order,
    /// then the buttons, or nothing for an unbound key.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if !self.is_valid() {
            return Ok(());
        }
        let modifiers = self.modifiers;
        for (on, name) in [
            (modifiers.alt, "Alt"),
            (modifiers.ctrl, "Ctrl"),
            (modifiers.shift, "Shift"),
            (modifiers.meta, "Windows"),
        ] {
            if on {
                write!(f, "{name}+")?;
            }
        }
        let mut buttons = self.buttons.iter();
        if let Some(first) = buttons.next() {
            f.write_str(button_name(first))?;
        }
        for button in buttons {
            write!(f, "+{}", button_name(button))?;
        }
        Ok(())
    }
}

/// The key of every drag action: NeeView's defaults under sparse overrides,
/// as `DragActionTable` keeps them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DragKeymap {
    overrides: BTreeMap<DragActionId, DragKey>,
}

impl DragKeymap {
    /// NeeView's default keys.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The defaults with each of `overrides` replacing its action's key. An
    /// unbound key unbinds the action.
    pub fn with_overrides(overrides: impl IntoIterator<Item = (DragActionId, DragKey)>) -> Self {
        let mut keymap = Self::new();
        for (action, key) in overrides {
            keymap.bind(action, key);
        }
        keymap
    }

    /// The key that starts `action`.
    #[must_use]
    pub fn key(&self, action: DragActionId) -> DragKey {
        self.overrides
            .get(&action)
            .copied()
            .unwrap_or_else(|| action.default_key())
    }

    /// Makes `key` start `action`. A key with no button unbinds it, and the
    /// default key is no override.
    pub fn bind(&mut self, action: DragActionId, key: DragKey) {
        let key = if key.is_valid() { key } else { DragKey::NONE };
        if key == action.default_key() {
            self.overrides.remove(&action);
        } else {
            self.overrides.insert(action, key);
        }
    }

    /// Leaves `action` with no key.
    pub fn unbind(&mut self, action: DragActionId) {
        self.bind(action, DragKey::NONE);
    }

    /// Gives `action` its default key back.
    pub fn reset(&mut self, action: DragActionId) {
        self.overrides.remove(&action);
    }

    /// The actions whose key is not the default, with their keys.
    pub fn overrides(&self) -> impl Iterator<Item = (DragActionId, DragKey)> {
        self.overrides.iter().map(|(action, key)| (*action, *key))
    }

    /// The action `key` starts: the first in table order that has it, as
    /// `DragActionTable.GetAction`. The gesture takes part like any other, so
    /// an action earlier in the table wins the right button from it; the
    /// router draws the gesture itself.
    #[must_use]
    pub fn resolve(&self, key: DragKey) -> Option<DragActionId> {
        if !key.is_valid() {
            return None;
        }
        DragActionId::ALL
            .into_iter()
            .find(|action| self.key(*action) == key)
    }
}

/// Why a drag ended without finishing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DragCancel {
    /// Escape was pressed.
    Escape,
    /// The window lost focus or was deactivated, and the buttons are
    /// forgotten.
    Deactivated,
    /// A text field, an overlay or loupe mode took the pointer.
    Context,
    /// Another button went down, or one of the drag's buttons changed.
    Button,
    /// A command ran or something else took the gesture, such as a wheel turn.
    Command,
    /// The reader replaced the frame the drag was moving.
    Replaced,
    /// The modifiers changed to another action's, which takes the drag over.
    Modifiers,
    /// The pointer moved with no button down, so the release was missed.
    Lost,
}

impl DragCancel {
    /// Whether the view should go back to how it was when the drag started.
    /// A command that ran or a new frame changes what "before" means, so
    /// those keep what the drag did.
    pub const fn restores(self) -> bool {
        !matches!(self, Self::Command | Self::Replaced | Self::Modifiers)
    }
}

/// How far a drag in the router has got.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DragPhase {
    /// The action started. The event carries the move from where its
    /// [`DragEvent::origin`] is, which is the press when the pointer crossed
    /// the drag distance, and the pointer itself when the modifiers handed an
    /// earlier drag over, so that move is zero then.
    Start,
    /// The pointer moved. The event carries the move since the last event.
    Update,
    /// The button came up and the drag finished. The event is where it came
    /// up, and carries the move from the last event.
    End,
    /// The drag was abandoned.
    Cancel(DragCancel),
}

/// One step of a drag, in the pointer's logical pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DragEvent {
    /// The action the drag runs.
    pub action: DragActionId,
    /// Which step.
    pub phase: DragPhase,
    /// Where the action started: where the button went down, or where the
    /// pointer was when a change of modifiers started this action in a drag
    /// already running.
    pub origin: Point,
    /// Where the pointer is. For an end, where the button came up, which may
    /// be somewhere it never moved to. For a cancel, where it last was.
    pub at: Point,
    /// How far it moved since the previous event, or since `origin` for the
    /// start. For an end, how far the release is from the last event. Zero
    /// for a cancel.
    pub delta: Point,
}

impl DragEvent {
    /// Whether the drag goes on after this event.
    pub const fn continues(&self) -> bool {
        matches!(self.phase, DragPhase::Start | DragPhase::Update)
    }
}

/// The drag the router is running.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ActiveDrag {
    /// The action it runs.
    pub action: DragActionId,
    /// The buttons held when it started.
    pub buttons: Buttons,
    /// Where the action started, as [`DragEvent::origin`].
    pub origin: Point,
    /// Where the pointer was last seen.
    pub last: Point,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(text: &str) -> DragKey {
        text.parse().unwrap()
    }

    #[test]
    fn names_round_trip_and_follow_the_table_order() {
        let names: Vec<_> = DragActionId::ALL.iter().map(|id| id.to_string()).collect();
        assert_eq!(
            names,
            [
                "Angle",
                "AngleSlider",
                "Scale",
                "ScaleSlider",
                "BaseScale",
                "BaseScaleSlider",
                "FlipHorizontal",
                "FlipVertical",
                "Move",
                "MoveScale",
                "MarqueeZoom",
                "WindowMove",
                "Gesture",
            ]
        );
        for id in DragActionId::ALL {
            assert_eq!(id.name().parse::<DragActionId>(), Ok(id));
        }
        assert_eq!(
            "move".parse::<DragActionId>(),
            Err(DragActionError("move".into())),
            "NeeView's names are case sensitive"
        );
        assert!(DragActionError("x".into()).to_string().contains("\"x\""));
    }

    #[test]
    fn defaults_are_neeviews() {
        let bound: Vec<_> = DragActionId::ALL
            .into_iter()
            .filter(|id| id.default_key().is_valid())
            .map(|id| format!("{id}={}", id.default_key()))
            .collect();
        assert_eq!(
            bound,
            [
                "Angle=Shift+LeftButton",
                "ScaleSlider=Ctrl+LeftButton",
                "FlipHorizontal=Alt+LeftButton",
                "Move=LeftButton",
                "WindowMove=LeftButton+RightButton",
                "Gesture=RightButton",
            ]
        );
    }

    #[test]
    fn categories_and_the_actions_that_start_drags() {
        use DragCategory::{Angle, Flip, None, Point, Scale};
        let categories: Vec<_> = DragActionId::ALL.iter().map(|id| id.category()).collect();
        assert_eq!(
            categories,
            [
                Angle, Angle, Scale, Scale, Scale, Scale, Flip, Flip, Point, Point, Scale, None,
                None
            ]
        );
        let not_dragged: Vec<_> = DragActionId::ALL
            .into_iter()
            .filter(|id| !id.starts_drag())
            .map(DragActionId::name)
            .collect();
        assert_eq!(
            not_dragged,
            ["Gesture"],
            "only the router's own gesture is no drag"
        );
    }

    #[test]
    fn keys_parse_in_neeviews_spelling_and_print_in_one_order() {
        for (spelling, canonical) in [
            ("LeftButton", "LeftButton"),
            ("Shift+Ctrl+LeftButton", "Ctrl+Shift+LeftButton"),
            ("Control+Alt+MiddleButton", "Alt+Ctrl+MiddleButton"),
            ("RightButton+LeftButton", "LeftButton+RightButton"),
            (
                "Ctrl+XButton2+XButton1+LeftButton",
                "Ctrl+LeftButton+XButton1+XButton2",
            ),
            (
                "Windows+Shift+Alt+Ctrl+RightButton",
                "Alt+Ctrl+Shift+Windows+RightButton",
            ),
            ("Ctrl+LeftDrag", "Ctrl+LeftButton"),
            ("None+LeftButton", "LeftButton"),
            ("Shift+LeftButton, Ctrl+RightButton", "Shift+LeftButton"),
        ] {
            let parsed = key(spelling);
            assert_eq!(parsed.to_string(), canonical, "{spelling}");
            assert_eq!(key(canonical), parsed);
        }
        assert_eq!(key(""), DragKey::NONE);
        assert_eq!(DragKey::NONE.to_string(), "");
        assert_eq!(
            DragKey::of(Modifiers::CTRL, Buttons::NONE).to_string(),
            "",
            "modifiers alone are unbound"
        );
        for (spelling, canonical) in [
            ("leftbutton", "LeftButton"),
            ("  ctrl + shift + middlebutton ", "Ctrl+Shift+MiddleButton"),
            ("windows+alt+rightdrag", "Alt+Windows+RightButton"),
            ("opt+cmd+xbutton1button", "Alt+Windows+XButton1"),
            ("super+xbutton2drag", "Windows+XButton2"),
            ("", ""),
            ("   ", ""),
        ] {
            let parsed = DragKey::parse_insensitive(spelling).unwrap();
            assert_eq!(parsed.to_string(), canonical, "{spelling}");
        }
        for bad in [
            "Hyper+LeftButton",
            "LeftButton, RightButton",
            "Ctrl+",
            "+LeftButton",
        ] {
            assert!(matches!(
                DragKey::parse_insensitive(bad),
                Err(DragKeyError::Unsupported(_))
            ));
        }
        assert_eq!(
            DragKey::parse_insensitive("ctrl+shift"),
            Err(DragKeyError::NoButton("ctrl+shift".into()))
        );
    }

    #[test]
    fn bad_keys_say_what_is_wrong() {
        assert_eq!(
            "Hyper+LeftButton".parse::<DragKey>(),
            Err(DragKeyError::Unsupported("Hyper".into()))
        );
        assert_eq!(
            "leftbutton".parse::<DragKey>(),
            Err(DragKeyError::Unsupported("leftbutton".into())),
            "the match is case sensitive, as `Enum.TryParse` is"
        );
        assert_eq!(
            "Ctrl+Shift".parse::<DragKey>(),
            Err(DragKeyError::NoButton("Ctrl+Shift".into()))
        );
        for error in [
            DragKeyError::Unsupported("x".into()),
            DragKeyError::NoButton("x".into()),
        ] {
            assert!(!error.to_string().is_empty());
        }
    }

    #[test]
    fn the_keymap_resolves_exact_keys_in_table_order() {
        let keymap = DragKeymap::new();
        for (text, action) in [
            ("LeftButton", Some(DragActionId::Move)),
            ("Shift+LeftButton", Some(DragActionId::Angle)),
            ("Ctrl+LeftButton", Some(DragActionId::ScaleSlider)),
            ("Alt+LeftButton", Some(DragActionId::FlipHorizontal)),
            ("LeftButton+RightButton", Some(DragActionId::WindowMove)),
            ("Ctrl+Shift+LeftButton", None),
            ("MiddleButton", None),
            // The gesture is last in the table, so any action before it wins.
            ("RightButton", Some(DragActionId::Gesture)),
        ] {
            assert_eq!(keymap.resolve(key(text)), action, "{text}");
        }
        assert_eq!(keymap.resolve(DragKey::NONE), None);
    }

    #[test]
    fn overrides_are_sparse_and_replace_or_remove_a_key() {
        let mut keymap = DragKeymap::new();
        keymap.bind(DragActionId::MarqueeZoom, key("Shift+RightButton"));
        keymap.bind(DragActionId::Move, key("MiddleButton"));
        keymap.unbind(DragActionId::Angle);
        assert_eq!(
            keymap.resolve(key("Shift+RightButton")),
            Some(DragActionId::MarqueeZoom)
        );
        assert_eq!(keymap.resolve(key("LeftButton")), None, "Move left it");
        assert_eq!(
            keymap.resolve(key("MiddleButton")),
            Some(DragActionId::Move)
        );
        assert_eq!(keymap.resolve(key("Shift+LeftButton")), None, "unbound");
        assert_eq!(keymap.key(DragActionId::Angle), DragKey::NONE);
        assert_eq!(keymap.overrides().count(), 3);

        // The default key is not an override, and a reset forgets one.
        keymap.bind(DragActionId::Move, key("LeftButton"));
        keymap.reset(DragActionId::Angle);
        keymap.reset(DragActionId::MarqueeZoom);
        assert_eq!(keymap, DragKeymap::new());
        // A key with no button unbinds, like the empty key.
        keymap.bind(
            DragActionId::Move,
            DragKey::of(Modifiers::CTRL, Buttons::NONE),
        );
        assert_eq!(keymap.key(DragActionId::Move), DragKey::NONE);
        let built = DragKeymap::with_overrides([(DragActionId::Scale, key("Ctrl+MiddleButton"))]);
        assert_eq!(
            built.resolve(key("Ctrl+MiddleButton")),
            Some(DragActionId::Scale)
        );
    }

    #[test]
    fn two_actions_on_one_key_go_to_the_earlier_in_the_table() {
        let keymap = DragKeymap::with_overrides([
            (DragActionId::MarqueeZoom, key("Alt+LeftButton")),
            (DragActionId::Scale, key("Alt+LeftButton")),
        ]);
        assert_eq!(
            keymap.resolve(key("Alt+LeftButton")),
            Some(DragActionId::Scale),
            "Scale comes before FlipHorizontal and MarqueeZoom"
        );
    }

    #[test]
    fn cancellations_say_whether_the_view_goes_back() {
        for (reason, restores) in [
            (DragCancel::Escape, true),
            (DragCancel::Deactivated, true),
            (DragCancel::Context, true),
            (DragCancel::Button, true),
            (DragCancel::Lost, true),
            (DragCancel::Command, false),
            (DragCancel::Replaced, false),
            (DragCancel::Modifiers, false),
        ] {
            assert_eq!(reason.restores(), restores, "{reason:?}");
        }
        let event = |phase| DragEvent {
            action: DragActionId::Move,
            phase,
            origin: Point::default(),
            at: Point::default(),
            delta: Point::default(),
        };
        assert!(event(DragPhase::Start).continues());
        assert!(event(DragPhase::Update).continues());
        assert!(!event(DragPhase::End).continues());
        assert!(!event(DragPhase::Cancel(DragCancel::Escape)).continues());
    }
}
