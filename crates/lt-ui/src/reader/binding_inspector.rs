//! The binding inspector (`app.binding-inspector`): what an input does in
//! this reader, and why, without doing it.
//!
//! Its pad takes what is pressed while it has the keyboard or the pointer: a
//! key chord or a key sequence, a click, a double click or a wheel turn with
//! the keys and buttons held, or a gesture drawn with the right button. Its
//! field takes any input written out (`Ctrl+K I`, `RightButton+WheelUp`,
//! `Gesture:UD`, `TouchL1`), and its zone buttons take a tap zone. Nothing it
//! takes runs. Escape closes it and gives the keyboard back. Tab moves
//! between the pad and the field, so Tab itself is inspected by name.
//!
//! The answer is [`lt_input::InputRouter::explain`]'s, made by the rules the
//! router itself follows: the command that runs, with its title and ID, the
//! scope that decides and the scopes it shadows, the bindings that lose, and
//! who made each binding: NeeView's preset, Leafturn, or the user, with the
//! line of `keymap.toml` that holds the change.

use std::path::{Path, PathBuf};

use gpui_kit::{
    AccessibleAction, App, AppContext as _, ClickEvent, Context, CursorStyle, ElementId, Entity,
    FocusHandle, Focusable as _, FontWeight, Hsla, InteractiveElement as _, IntoElement,
    KeyDownEvent, KeyUpEvent, Keystroke, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    NavigationDirection, ParentElement as _, Role, ScrollEvent, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Task, Toggled, WeakEntity, Window,
    component::Theme as KitTheme,
    component::input::{
        Enter, Escape, IndentInline, Input as TextField, InputEvent, InputState, MoveDown, MoveUp,
        OutdentInline,
    },
    div, px,
};
use lt_command::{CommandId, InputScheme, Invocation, PageReadOrder, Preset};
use lt_input::{
    Bound, Button, Chord, Explanation, GestureBuilder, Input, KeySequence, Keymap, MouseAction,
    MouseTrigger, Origin, Overrides, Scene, ScopeState, Shadowed, ShadowedBy, TapZone, Trigger,
    Verdict, Wheel,
    gesture::MINIMUM_GESTURE_DISTANCE,
    keymap_file::{self, KeymapLocations},
    mouse::MouseRecognizer,
};
use lt_theme::{BackgroundMode, ColorToken};

use super::{
    ReaderView, composition, input,
    settings::SettingsModel,
    theme::{alpha, paint},
};

const WIDTH: f32 = 640.0;
const PAD_HEIGHT: f32 = 76.0;
/// Width of the outline that marks the pad or the field as the keyboard's.
const RING: f32 = 2.0;
const PAD_LABEL: &str = "Input pad. Press keys, click, double-click or turn the wheel here, or \
                         drag with the right button for a gesture. Tab moves to the field; \
                         Escape closes.";
const PAD_HINT: &str = "Press keys, click or turn the wheel here · Drag with the right button \
                        for a gesture · Tab: field · Escape: close";
const PLACEHOLDER: &str = "Or type an input: Ctrl+K I, LeftDoubleClick, Gesture:UD, TouchL1";
const START: &str = "Nothing inspected yet. Use the pad, or type an input and press Enter.";

/// The contexts an input can be explained in, as the switcher names them.
const CONTEXTS: [(lt_input::Context, &str); 3] = [
    (lt_input::Context::Viewer, "Page"),
    (lt_input::Context::TextInput, "Text field"),
    (lt_input::Context::Composing, "Composing"),
];

/// Every mouse button the pad listens for.
const BUTTONS: [MouseButton; 5] = [
    MouseButton::Left,
    MouseButton::Right,
    MouseButton::Middle,
    MouseButton::Navigate(NavigationDirection::Back),
    MouseButton::Navigate(NavigationDirection::Forward),
];

/// What the inspector says about the input it explained last.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InspectorReport {
    /// The input, spelled as a binding spells it.
    pub input: String,
    /// What happens, in words.
    pub verdict: String,
    /// The command that runs, if one does.
    pub command: Option<CommandId>,
    /// Who made the binding that runs, if one does.
    pub origin: Option<String>,
    /// The scope that decides, if one does.
    pub scope: Option<&'static str>,
    /// Each scope of the context, innermost first, and what it did.
    pub scopes: Vec<String>,
    /// The bindings of the input that do not run, and why.
    pub shadowed: Vec<String>,
    /// The chords that can follow, while a key sequence waits.
    pub continuations: Vec<String>,
}

impl InspectorReport {
    /// What assistive technology reads when the report changes.
    fn spoken(&self) -> String {
        let mut spoken = format!("{}: {}.", self.input, self.verdict);
        if let Some(origin) = &self.origin {
            spoken.push_str(&format!(" Made by {origin}."));
        }
        for line in self.shadowed.iter().chain(&self.continuations) {
            spoken.push_str(&format!(" {line}."));
        }
        spoken
    }
}

struct Session {
    /// What had the keyboard when the inspector opened.
    previous: Option<FocusHandle>,
    /// The context inputs are explained in.
    context: lt_input::Context,
    /// The input explained last, explained again when the keymap or the
    /// context changes.
    input: Option<Input>,
    explanation: Option<Explanation>,
    /// Why the typed input names nothing.
    error: Option<String>,
    /// The chords of a key sequence pressed on the pad that waits for more.
    chords: Vec<Chord>,
    /// The key held down on the pad, whose repeats are not new presses.
    held: Option<String>,
    /// Clicks and double clicks on the pad, recognised as the router does.
    mouse: MouseRecognizer,
    /// A gesture being drawn on the pad with the right button.
    gesture: Option<GestureBuilder>,
    /// `keymap.toml` as it was on disk when the inspector opened.
    file_text: Option<String>,
    /// Where the user's changes are saved, if anywhere.
    file: Option<PathBuf>,
    /// The line of `keymap.toml` that lists each changed entry.
    lines: KeymapLocations,
}

/// The inspector's pad, field, guards and open session, if any.
pub(super) struct Inspector {
    pad: Option<FocusHandle>,
    field: Option<(Entity<InputState>, Subscription)>,
    /// Keeps keys from the field's editing actions while it composes.
    guard: Option<Subscription>,
    /// Takes keys while the pad has focus, before any binding hears them.
    capture: Option<Subscription>,
    /// Forgets a held key and a gesture when the pad loses focus.
    blur: Option<Subscription>,
    session: Option<Session>,
    /// Reads `keymap.toml` off the UI thread.
    reading: Option<Task<()>>,
    /// The key being handled, while it is. A key that opens the inspector is
    /// still down when the pad takes the keyboard, and its repeats are not
    /// presses.
    pub(super) pressing: Option<String>,
}

impl Inspector {
    pub fn new() -> Self {
        Self {
            pad: None,
            field: None,
            guard: None,
            capture: None,
            blur: None,
            session: None,
            reading: None,
            pressing: None,
        }
    }

    fn field(&self) -> &Entity<InputState> {
        &self
            .field
            .as_ref()
            .expect("an open inspector has a field")
            .0
    }

    fn pad(&self) -> &FocusHandle {
        self.pad.as_ref().expect("an open inspector has a pad")
    }
}

/// The preset's name, as the settings window names its two parts.
fn preset_name(preset: Preset) -> String {
    let scheme = match preset.scheme {
        InputScheme::TypeA => "Type A",
        InputScheme::TypeB => "Type B",
        InputScheme::TypeC => "Type C",
    };
    let order = match preset.order {
        PageReadOrder::RightToLeft => "right to left",
        PageReadOrder::LeftToRight => "left to right",
    };
    format!("{scheme}, {order}")
}

/// The line of `keymap.toml` that lists each changed entry: in the file
/// as it is on disk when it holds exactly these changes, else in the text
/// the changes are saved as.
fn located(overrides: &Overrides, file_text: Option<&str>) -> KeymapLocations {
    match file_text.filter(|text| keymap_file::decode(text).is_ok_and(|read| read == *overrides)) {
        Some(text) => keymap_file::locate_all(text),
        None => keymap_file::encode(overrides)
            .map(|text| keymap_file::locate_all(&text))
            .unwrap_or_default(),
    }
}

fn overrides_binds(overrides: &Overrides, slot: lt_input::Slot, input: Input) -> bool {
    match input {
        Input::Trigger(trigger) => overrides
            .get(slot)
            .is_some_and(|list| list.iter().any(|item| item.trigger == trigger)),
        Input::Gesture(gesture) => overrides
            .get_gestures(slot)
            .is_some_and(|list| list.contains(&gesture)),
        Input::Tap(zone) => overrides
            .get_taps(slot)
            .is_some_and(|list| list.contains(&zone)),
        Input::Sequence(_) => false,
    }
}

/// Whether `overrides` explicitly binds `(slot, input)` as a change from its
/// own base preset, even if another active preset (such as a Look Pack's base
/// preset) happens to share that same default binding.
fn overrides_own_binding(overrides: &Overrides, slot: lt_input::Slot, input: Input) -> bool {
    overrides_binds(overrides, slot, input)
        && Keymap::new(overrides.base, overrides)
            .ok()
            .is_some_and(|keymap| keymap.origin(slot, input) == Origin::User)
}

fn title(id: CommandId) -> &'static str {
    id.spec().title
}

impl ReaderView {
    /// Opens the binding inspector, or closes it when it is open, for
    /// `app.binding-inspector`.
    pub fn dispatch_inspector(
        &mut self,
        command: Invocation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if command.id() != CommandId::BindingInspector {
            return false;
        }
        if self.binding_inspector.session.is_some() {
            self.close_binding_inspector(window, cx);
        } else {
            self.open_inspector(window, cx);
        }
        true
    }

    /// Whether the binding inspector is open.
    #[must_use]
    pub fn inspector_open(&self) -> bool {
        self.binding_inspector.session.is_some()
    }

    /// The context the inspector explains inputs in, while it is open.
    #[must_use]
    pub fn inspector_context(&self) -> Option<lt_input::Context> {
        self.binding_inspector
            .session
            .as_ref()
            .map(|session| session.context)
    }

    /// Why the typed input names nothing.
    #[must_use]
    pub fn inspector_message(&self) -> Option<&str> {
        self.binding_inspector.session.as_ref()?.error.as_deref()
    }

    /// What the inspector says about the input it explained last.
    #[must_use]
    pub fn inspector_report(&self) -> Option<InspectorReport> {
        let session = self.binding_inspector.session.as_ref()?;
        let explanation = session.explanation.as_ref()?;
        let (command, origin) = match &explanation.verdict {
            Verdict::Runs { invocation, bound } => (
                Some(invocation.id()),
                Some(self.origin_text(bound, session)),
            ),
            _ => (None, None),
        };
        let continuations = match &explanation.verdict {
            Verdict::Waits(continuations) => continuations
                .iter()
                .map(|continuation| {
                    let row = self.continuation_row(continuation);
                    format!("{} — {}", row.chord, row.label)
                })
                .collect(),
            _ => Vec::new(),
        };
        Some(InspectorReport {
            input: explanation.input.to_string(),
            verdict: verdict(explanation),
            command,
            origin,
            scope: explanation.deciding().map(lt_input::Scope::name),
            scopes: explanation
                .scopes
                .iter()
                .map(|report| {
                    let state = match report.state {
                        ScopeState::Decides => "decides",
                        ScopeState::Shadowed => "would answer, but is shadowed",
                        ScopeState::Passes => "passes it on",
                    };
                    format!("{}: {state}", report.scope.name())
                })
                .collect(),
            shadowed: explanation
                .shadowed
                .iter()
                .map(|shadowed| self.shadowed_text(shadowed, session))
                .collect(),
            continuations,
        })
    }

    /// Whether the inspector's field has an input-method composition open.
    pub(super) fn inspector_composing(&self, window: &mut Window, cx: &mut App) -> bool {
        self.binding_inspector.session.is_some()
            && self
                .binding_inspector
                .field
                .as_ref()
                .is_some_and(|(field, _)| composition::composing(field, window, cx))
    }

    fn open_inspector(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let previous = window.focused(cx);
        if self.binding_inspector.field.is_none() {
            if !cx.has_global::<KitTheme>() {
                // The field is a Kit component.
                gpui_kit::init(cx);
            }
            let field = cx.new(|cx| InputState::new(window, cx));
            // Focus left the field mid-composition: the preedit was never
            // accepted and must not outlive the focus.
            let changes = cx.subscribe_in(
                &field,
                window,
                |_, field, event: &InputEvent, window, cx| {
                    if matches!(event, InputEvent::Blur) {
                        composition::cancel(field, window, cx);
                    }
                },
            );
            self.track_text_input(field.read(cx).focus_handle(cx));
            let guarded = field.clone();
            self.binding_inspector.guard = Some(composition::intercept(
                window.window_handle(),
                move |_, _| vec![guarded.clone()],
                cx,
            ));
            self.binding_inspector.field = Some((field, changes));
            let pad = cx.focus_handle();
            let reader = cx.entity().downgrade();
            let handle = window.window_handle();
            self.binding_inspector.capture =
                Some(cx.intercept_keystrokes(move |event, window, cx| {
                    if window.window_handle() == handle {
                        // A closed reader takes nothing.
                        let _ = reader.update(cx, |reader, cx| {
                            reader.pad_keystroke(&event.keystroke, window, cx);
                        });
                    }
                }));
            self.binding_inspector.blur = Some(cx.on_blur(&pad, window, |reader, _, _| {
                reader.forget_inspector_input();
            }));
            self.binding_inspector.pad = Some(pad);
        }
        super::settings::style_search(&self.appearance.theme, cx);
        let field = self.binding_inspector.field().clone();
        field.update(cx, |field, cx| {
            field.set_placeholder(PLACEHOLDER, window, cx);
            field.set_value("", window, cx);
        });
        self.binding_inspector.pad().clone().focus(window, cx);
        self.binding_inspector.session = Some(Session {
            previous,
            context: lt_input::Context::Viewer,
            input: None,
            explanation: None,
            error: None,
            chords: Vec::new(),
            held: self.binding_inspector.pressing.clone(),
            mouse: MouseRecognizer::default(),
            gesture: None,
            file_text: None,
            file: None,
            lines: KeymapLocations::default(),
        });
        // The lines a change is on come from the file as it is on disk,
        // read off the UI thread, and meanwhile from the text it is saved as.
        let file = SettingsModel::global(cx)
            .and_then(|model| model.read(cx).keymap_file().map(Path::to_path_buf));
        self.binding_inspector.reading = file.map(|path| {
            let read = cx.background_spawn(async move { std::fs::read_to_string(path).ok() });
            cx.spawn(async move |reader, cx| {
                let text = read.await;
                // A closed reader has nothing to show it in.
                let _ = reader.update(cx, |reader, cx| {
                    if let Some(session) = reader.binding_inspector.session.as_mut() {
                        session.file_text = text;
                    }
                    reader.restate_inspector(cx);
                });
            })
        });
        self.restate_inspector(cx);
        cx.notify();
    }

    /// Closes the inspector and gives the keyboard back to what had it.
    pub fn close_binding_inspector(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.binding_inspector.session.take() else {
            return;
        };
        self.binding_inspector.reading = None;
        composition::cancel(self.binding_inspector.field(), window, cx);
        session
            .previous
            .unwrap_or_else(|| self.focus.clone())
            .focus(window, cx);
        cx.notify();
    }

    /// The window lost focus, so a key that was down may never be reported
    /// up, and a gesture being drawn is over.
    pub(super) fn forget_inspector_input(&mut self) {
        if let Some(session) = self.binding_inspector.session.as_mut() {
            session.held = None;
            session.gesture = None;
            session.mouse.reset();
        }
    }

    /// Brings the open inspector up to date with the keymap: where the
    /// user's changes are saved and on which lines, and what the input shown
    /// does now.
    pub(super) fn restate_inspector(&mut self, cx: &mut Context<Self>) {
        let Some(session) = self.binding_inspector.session.as_mut() else {
            return;
        };
        let file = SettingsModel::global(cx)
            .and_then(|model| model.read(cx).keymap_file().map(Path::to_path_buf));
        session.lines = located(&self.look.user_shortcuts, session.file_text.as_deref());
        session.file = file;
        if let Some(input) = session.input {
            self.inspect(input, cx);
        }
        cx.notify();
    }

    /// Explains `input` in the session's context and shows the answer.
    /// Returns whether a command would run.
    fn inspect(&mut self, input: Input, cx: &mut Context<Self>) -> bool {
        let Some(session) = self.binding_inspector.session.as_ref() else {
            return false;
        };
        let scene = Scene {
            context: session.context,
            book: self.transforms.book.read_order,
            at: self.transforms.now(),
        };
        let explanation = self.input.explain(scene, input);
        let runs = explanation.runs().is_some();
        let session = self
            .binding_inspector
            .session
            .as_mut()
            .expect("checked above");
        // Only a sequence that waits goes on with the next chord.
        if !matches!(explanation.verdict, Verdict::Waits(_)) {
            session.chords.clear();
        }
        session.input = Some(input);
        session.explanation = Some(explanation);
        session.error = None;
        cx.notify();
        runs
    }

    /// A chord pressed on the pad: on its own, or after the chords of a key
    /// sequence that waits for it.
    fn inspect_chord(&mut self, chord: Chord, cx: &mut Context<Self>) {
        let Some(session) = self.binding_inspector.session.as_mut() else {
            return;
        };
        session.chords.push(chord);
        let input = match session.chords.as_slice() {
            [single] => Input::Trigger(Trigger::Key(*single)),
            chords => Input::Sequence(
                KeySequence::new(chords)
                    .expect("a sequence waits only while it is shorter than the longest"),
            ),
        };
        self.inspect(input, cx);
    }

    /// A keystroke while the pad has focus. It reaches no binding: Escape
    /// closes the inspector, Tab moves to the field, and anything else is
    /// explained. A lone modifier and a key's repeats are nothing new.
    fn pad_keystroke(
        &mut self,
        keystroke: &Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.binding_inspector.session.is_none()
            || !self.binding_inspector.pad().is_focused(window)
        {
            return;
        }
        cx.stop_propagation();
        let modifiers = keystroke.modifiers;
        if keystroke.key == "escape" && !modifiers.modified() {
            // Repeats of the Escape that cancelled a gesture are spent: they
            // must not close an inspector opened since.
            if !self.escape_spent {
                self.close_binding_inspector(window, cx);
            }
            return;
        }
        self.escape_spent = false;
        if keystroke.key == "tab" && !modifiers.control && !modifiers.alt && !modifiers.platform {
            self.focus_inspector_field(window, cx);
            return;
        }
        let Ok(chord) = Chord::from_event(input::modifiers(modifiers), &keystroke.key) else {
            return;
        };
        let session = self
            .binding_inspector
            .session
            .as_mut()
            .expect("checked above");
        if session.held.as_deref() == Some(keystroke.key.as_str()) {
            return;
        }
        session.held = Some(keystroke.key.clone());
        self.inspect_chord(chord, cx);
    }

    /// A key came up on the pad, so its next press is a new one.
    fn pad_key_up(&mut self, event: &KeyUpEvent, _: &mut Window, _: &mut Context<Self>) {
        if let Some(session) = self.binding_inspector.session.as_mut()
            && session.held.as_deref() == Some(event.keystroke.key.as_str())
        {
            session.held = None;
        }
    }

    fn focus_inspector_field(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let field = self.binding_inspector.field().clone();
        field.update(cx, |field, cx| field.focus(window, cx));
        cx.notify();
    }

    fn focus_inspector_pad(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // A composition does not survive the field losing the keyboard.
        composition::cancel(self.binding_inspector.field(), window, cx);
        self.binding_inspector.pad().clone().focus(window, cx);
        cx.notify();
    }

    /// A button went down on the pad. The pad takes the keyboard, a key
    /// sequence being pressed ends, and the router's mouse rules decide what
    /// the press is.
    fn pad_pressed(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        if self.binding_inspector.session.is_none() {
            return;
        }
        self.focus_inspector_pad(window, cx);
        if let Some(button) = input::button(event.button) {
            let at = input::point(event.position);
            let modifiers = input::modifiers(event.modifiers);
            let session = self
                .binding_inspector
                .session
                .as_mut()
                .expect("checked above");
            session.chords.clear();
            // A left click inside a gesture is one of its strokes.
            if button == Button::Left
                && let Some(gesture) = session.gesture.as_mut().filter(|g| g.gesture().is_some())
            {
                gesture.click();
                return;
            }
            if button == Button::Right {
                session.gesture = Some(GestureBuilder::new(MINIMUM_GESTURE_DISTANCE, at));
            }
            if let Some(double) = session.mouse.press(button, at, modifiers, event.click_count)
                // A bound double click spends the press and its release, as
                // the router does.
                && self.inspect(Input::Trigger(Trigger::Mouse(double)), cx)
            {
                let session = self
                    .binding_inspector
                    .session
                    .as_mut()
                    .expect("checked above");
                session.mouse.cancel();
            }
        }
    }

    fn pad_moved(&mut self, event: &MouseMoveEvent, _: &mut Window, _: &mut Context<Self>) {
        if let Some(session) = self.binding_inspector.session.as_mut() {
            let at = input::point(event.position);
            session.mouse.moved(at);
            if let Some(gesture) = session.gesture.as_mut() {
                gesture.moved(at);
            }
        }
    }

    /// A button came up over the pad: the gesture it drew, or its click.
    fn pad_released(&mut self, event: &MouseUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        let (Some(button), Some(session)) = (
            input::button(event.button),
            self.binding_inspector.session.as_mut(),
        ) else {
            return;
        };
        let click = session
            .mouse
            .release(button, input::modifiers(event.modifiers));
        let gesture = if button == Button::Right {
            session.gesture.take().and_then(|gesture| gesture.gesture())
        } else {
            None
        };
        if let Some(gesture) = gesture {
            self.inspect(Input::Gesture(gesture), cx);
        } else if let Some(click) = click {
            self.inspect(Input::Trigger(Trigger::Mouse(click)), cx);
        }
    }

    /// A button came up away from the pad: no click, but a gesture drawn
    /// from the pad still ends.
    fn pad_released_away(&mut self, event: &MouseUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        let (Some(button), Some(session)) = (
            input::button(event.button),
            self.binding_inspector.session.as_mut(),
        ) else {
            return;
        };
        session.mouse.release_elsewhere(button);
        if button == Button::Right
            && let Some(gesture) = session.gesture.take().and_then(|gesture| gesture.gesture())
        {
            self.inspect(Input::Gesture(gesture), cx);
        }
    }

    /// The wheel over the pad, with the keys and buttons held.
    fn pad_scrolled(&mut self, event: &ScrollEvent, _: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        let vertical = input::wheel_units(event.delta, None);
        let tilt = input::tilt_units(event.delta, None);
        let wheel = if vertical.abs() >= tilt.abs() {
            match vertical {
                units if units > 0.0 => Wheel::Up,
                units if units < 0.0 => Wheel::Down,
                _ => return,
            }
        } else if tilt > 0.0 {
            Wheel::Right
        } else {
            Wheel::Left
        };
        let Some(session) = self.binding_inspector.session.as_mut() else {
            return;
        };
        session.chords.clear();
        let held = session.mouse.held();
        let trigger = MouseTrigger {
            modifiers: input::modifiers(event.modifiers),
            held,
            action: MouseAction::Wheel(wheel),
        };
        // A wheel turn that runs a command takes the click of the button
        // held, as the router decides.
        if self.inspect(Input::Trigger(Trigger::Mouse(trigger)), cx) {
            let session = self
                .binding_inspector
                .session
                .as_mut()
                .expect("checked above");
            session.mouse.cancel();
        }
    }

    /// A tap zone chosen from the zone buttons.
    fn inspect_tap(&mut self, zone: TapZone, cx: &mut Context<Self>) {
        if let Some(session) = self.binding_inspector.session.as_mut() {
            session.chords.clear();
            self.inspect(Input::Tap(zone), cx);
        }
    }

    /// Explains the input typed in the field, or says why it names nothing.
    fn submit_inspector(&mut self, cx: &mut Context<Self>) {
        let text = self.binding_inspector.field().read(cx).value().to_string();
        let Some(session) = self.binding_inspector.session.as_mut() else {
            return;
        };
        session.chords.clear();
        match text.parse::<Input>() {
            Ok(input) => {
                self.inspect(input, cx);
            }
            Err(error) => {
                session.error = Some(format!("“{}” is not an input — {error}", text.trim()));
                cx.notify();
            }
        }
    }

    /// Explains inputs in `context` from now on, and the input shown again.
    fn set_inspector_context(&mut self, context: lt_input::Context, cx: &mut Context<Self>) {
        let Some(session) = self.binding_inspector.session.as_mut() else {
            return;
        };
        session.context = context;
        session.chords.clear();
        if let Some(input) = session.input {
            self.inspect(input, cx);
        }
        cx.notify();
    }

    /// Up and Down in the field step through the contexts.
    fn step_inspector_context(&mut self, forward: bool, cx: &mut Context<Self>) {
        let Some(current) = self.inspector_context() else {
            return;
        };
        let at = CONTEXTS
            .iter()
            .position(|(context, _)| *context == current)
            .expect("every context is listed");
        let next = if forward {
            (at + 1) % CONTEXTS.len()
        } else {
            (at + CONTEXTS.len() - 1) % CONTEXTS.len()
        };
        self.set_inspector_context(CONTEXTS[next].0, cx);
    }

    fn inspector_act(&mut self, act: Act, window: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        if self.binding_inspector.session.is_none() {
            return;
        }
        match act {
            Act::Close => self.close_binding_inspector(window, cx),
            Act::Submit => self.submit_inspector(cx),
            Act::Context(forward) => self.step_inspector_context(forward, cx),
            Act::Pad => self.focus_inspector_pad(window, cx),
        }
    }

    /// Tab in the field goes back to the pad, as the field's actions do.
    fn inspector_field_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.keystroke.key == "tab" {
            self.focus_inspector_pad(window, cx);
            cx.stop_propagation();
        }
    }

    /// Who made a binding, and for the user's or look pack's change the file
    /// and the line that hold it.
    fn origin_text(&self, bound: &Bound, session: &Session) -> String {
        let user_changed =
            overrides_own_binding(&self.look.user_shortcuts, bound.slot, bound.input);
        let pack_changed = !user_changed
            && self
                .look
                .pack_shortcuts
                .as_ref()
                .is_some_and(|pack| overrides_own_binding(pack, bound.slot, bound.input));
        if user_changed {
            return Self::personal_origin_text(bound, session);
        }
        if pack_changed {
            return self.pack_origin_text(bound);
        }
        match bound.origin {
            Origin::Preset(preset) => format!("NeeView's preset ({})", preset_name(preset)),
            Origin::Leafturn => "Leafturn's default".to_owned(),
            Origin::User => Self::personal_origin_text(bound, session),
        }
    }

    fn pack_origin_text(&self, bound: &Bound) -> String {
        self.appearance.look_pack().map_or_else(
            || "the active look pack".to_owned(),
            |pack| {
                let line = pack
                    .keymap(self.look.settings.opt_in)
                    .and_then(|text| {
                        keymap_file::locate_all(text).line_for(bound.slot, bound.input)
                    })
                    .map_or_else(String::new, |line| format!(", line {line}"));
                format!(
                    "look pack {} ({}{line})",
                    pack.name(),
                    pack.root().join("keymap.toml").display()
                )
            },
        )
    }

    fn personal_origin_text(bound: &Bound, session: &Session) -> String {
        session.file.as_ref().map_or_else(
            || "your change, not saved to a file".to_owned(),
            |path| {
                let line = session
                    .lines
                    .line_for(bound.slot, bound.input)
                    .map_or_else(String::new, |line| format!(", line {line}"));
                format!("your change in {}{line}", path.display())
            },
        )
    }

    fn shadowed_text(&self, shadowed: &Shadowed, session: &Session) -> String {
        let bound = &shadowed.bound;
        let why = match shadowed.by {
            ShadowedBy::Binding(slot) => format!("loses to {}", title(slot.command)),
            ShadowedBy::Scope(scope) => format!("{} takes it first", scope.name()),
            ShadowedBy::FirstChord(slot) => {
                format!("its first key runs {} on its own", title(slot.command))
            }
        };
        format!(
            "{} → {}, by {}: {why}",
            bound.input,
            title(bound.slot.command),
            self.origin_text(bound, session)
        )
    }

    /// The inspector over the reader while it is open.
    pub(super) fn inspector_overlay(
        &self,
        window: &Window,
        cx: &Context<Self>,
    ) -> Option<impl IntoElement> {
        let session = self.binding_inspector.session.as_ref()?;
        let theme = &self.appearance.theme;
        let ink = paint(theme.color(ColorToken::OsdForeground));
        let muted = ink.opacity(alpha::MUTED_TEXT);
        // The canvas choice is for pages, not chrome.
        let surface = paint(theme.osd_background(BackgroundMode::Themed));
        let field = self.binding_inspector.field();
        let field_focused = field.read(cx).focus_handle(cx).is_focused(window);
        let pad_focused = self.binding_inspector.pad().is_focused(window);
        let reader = cx.entity().downgrade();
        let ring = |focused: bool| {
            if focused {
                ink
            } else {
                ink.opacity(alpha::HOVER_BORDER)
            }
        };
        let mut pad = div()
            .id("binding-inspector-pad")
            .track_focus(self.binding_inspector.pad())
            // The pad passes every key to the inspector, not to a screen
            // reader's own commands.
            .role(Role::Application)
            .aria_label(PAD_LABEL)
            .mx_3()
            .h(px(PAD_HEIGHT))
            .px_3()
            .flex()
            .items_center()
            .justify_center()
            .rounded_md()
            .border(px(RING))
            .border_color(ring(pad_focused))
            .text_color(muted)
            .cursor(CursorStyle::Crosshair)
            .on_any_mouse_down(cx.listener(Self::pad_pressed))
            .on_scroll(cx.listener(Self::pad_scrolled))
            .on_key_up(cx.listener(Self::pad_key_up))
            .child(PAD_HINT);
        for button in BUTTONS {
            pad = pad
                .on_mouse_up(button, cx.listener(Self::pad_released))
                .on_mouse_up_out(button, cx.listener(Self::pad_released_away));
        }
        Some(
            div()
                .id("binding-inspector-scrim")
                .absolute()
                .inset_0()
                .occlude()
                // A gesture goes on while the pointer is off the pad.
                .on_mouse_move(cx.listener(Self::pad_moved))
                .flex()
                .justify_center()
                .items_start()
                .pt(px(self.appearance.metrics().toolbar + 16.0))
                .px_4()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|reader, _: &MouseDownEvent, window, cx| {
                        reader.close_binding_inspector(window, cx);
                    }),
                )
                .child(
                    div()
                        .id("binding-inspector")
                        .role(Role::Dialog)
                        .aria_label("Binding inspector")
                        .capture_key_down(cx.listener(Self::inspector_field_key))
                        .capture_action(act(cx, |_: &Escape| Act::Close))
                        .capture_action(act(cx, |_: &Enter| Act::Submit))
                        .capture_action(act(cx, |_: &MoveUp| Act::Context(false)))
                        .capture_action(act(cx, |_: &MoveDown| Act::Context(true)))
                        .capture_action(act(cx, |_: &IndentInline| Act::Pad))
                        .capture_action(act(cx, |_: &OutdentInline| Act::Pad))
                        // A press inside the panel is not a press outside it.
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .w(px(WIDTH))
                        .max_w_full()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .pb_3()
                        .rounded_lg()
                        .bg(surface)
                        .text_color(ink)
                        .text_size(px(13.0))
                        .border_1()
                        .border_color(ink.opacity(alpha::RULE))
                        .child(
                            div()
                                .px_4()
                                .pt_3()
                                .flex()
                                .items_center()
                                .gap_3()
                                .child(
                                    div()
                                        .flex_1()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child("Binding inspector"),
                                )
                                .child(contexts(session.context, reader.clone(), ink)),
                        )
                        .child(pad)
                        .child(
                            div()
                                .mx_3()
                                .h(px(36.0))
                                .px_2()
                                .flex()
                                .items_center()
                                .rounded_md()
                                .border(px(RING))
                                .border_color(ring(field_focused))
                                .child(
                                    TextField::new(field)
                                        .appearance(false)
                                        .aria_label("Input to inspect"),
                                ),
                        )
                        .child(zones(reader, ink))
                        .child(self.inspector_answer(session, ink, muted)),
                ),
        )
    }

    /// The explanation of the input shown, or why the typed one names
    /// nothing.
    fn inspector_answer(&self, session: &Session, ink: Hsla, muted: Hsla) -> impl IntoElement {
        let answer = div()
            .id("binding-inspector-answer")
            .mx_4()
            .pt_2()
            .border_t_1()
            .border_color(ink.opacity(alpha::RULE))
            .flex()
            .flex_col()
            .gap_1();
        if let Some(error) = &session.error {
            return answer
                .role(Role::Alert)
                .aria_label(error.clone())
                .font_weight(FontWeight::MEDIUM)
                .child(error.clone());
        }
        let Some(report) = self.inspector_report() else {
            return answer
                .role(Role::Status)
                .aria_label(START)
                .text_color(muted)
                .child(START);
        };
        let line = |label: &'static str, text: String| {
            div()
                .flex()
                .gap_2()
                .child(
                    div()
                        .flex_shrink_0()
                        .w(px(88.0))
                        .text_color(muted)
                        .child(label),
                )
                .child(div().flex_1().min_w_0().child(text))
        };
        let mut answer = answer
            .role(Role::Status)
            .aria_label(report.spoken())
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(SharedString::from(report.input.clone())),
            )
            .child(line("What runs", report.verdict.clone()));
        if let Some(origin) = report.origin.clone() {
            answer = answer.child(line("Made by", origin));
        }
        answer
            .child(line("Scopes", report.scopes.join(" · ")))
            .children(
                report
                    .shadowed
                    .iter()
                    .map(|text| line("Not running", text.clone())),
            )
            .children(
                report
                    .continuations
                    .iter()
                    .map(|text| line("Next key", text.clone())),
            )
    }
}

/// What happens to the input, in words.
fn verdict(explanation: &Explanation) -> String {
    let mut text = match &explanation.verdict {
        Verdict::Runs { invocation, bound } => {
            let spec = invocation.id().spec();
            let mut text = format!("Runs {} ({})", spec.title, spec.id.as_str());
            if invocation.id() != bound.slot.command {
                text.push_str(&format!(
                    ", in place of {} in this reading order",
                    title(bound.slot.command)
                ));
            }
            text
        }
        Verdict::Waits(_) => "Waits for the next key of a key sequence".to_owned(),
        Verdict::Cancelled => {
            "Continues no key sequence, so the sequence ends and the key does nothing".to_owned()
        }
        Verdict::Captured(scope) => format!("Nothing runs: the {} takes it", scope.name()),
        Verdict::AccessKey => {
            "Nothing runs: the reader keeps Alt keys, as access keys are off".to_owned()
        }
        Verdict::Unbound => "Nothing is bound to it".to_owned(),
    };
    if let Input::Sequence(sequence) = explanation.input
        && explanation.used < sequence.chords().len()
    {
        text.push_str(&format!(
            ", decided after {} of its {} keys",
            explanation.used,
            sequence.chords().len()
        ));
    }
    text
}

/// The context switcher: which reader the inspector imagines the input in.
fn contexts(
    current: lt_input::Context,
    reader: WeakEntity<ReaderView>,
    ink: Hsla,
) -> impl IntoElement {
    div()
        .id("binding-inspector-contexts")
        .role(Role::RadioGroup)
        .aria_label("Explain in")
        .flex()
        .gap_1()
        .children(
            CONTEXTS
                .iter()
                .enumerate()
                .map(|(index, &(context, name))| {
                    let chosen = context == current;
                    let reader = reader.clone();
                    chip(
                        ElementId::NamedInteger("binding-inspector-context".into(), index as u64),
                        name,
                        chosen,
                        ink,
                        move |cx| {
                            let _ = reader
                                .update(cx, |reader, cx| reader.set_inspector_context(context, cx));
                        },
                    )
                    .role(Role::RadioButton)
                    .aria_toggled(if chosen {
                        Toggled::True
                    } else {
                        Toggled::False
                    })
                }),
        )
}

/// The tap zones, each a button that inspects it.
fn zones(reader: WeakEntity<ReaderView>, ink: Hsla) -> impl IntoElement {
    div()
        .id("binding-inspector-zones")
        .role(Role::Group)
        .aria_label("Tap zones")
        .mx_4()
        .flex()
        .flex_wrap()
        .items_center()
        .gap_1()
        .child(
            div()
                .mr_1()
                .text_color(ink.opacity(alpha::MUTED_TEXT))
                .child("Tap zones"),
        )
        .children(TapZone::ALL.into_iter().enumerate().map(|(index, zone)| {
            let reader = reader.clone();
            chip(
                ElementId::NamedInteger("binding-inspector-zone".into(), index as u64),
                zone.name(),
                false,
                ink,
                move |cx| {
                    let _ = reader.update(cx, |reader, cx| reader.inspect_tap(zone, cx));
                },
            )
            .role(Role::Button)
            .aria_label(format!("{}, {}", zone.name(), zone.place()))
        }))
}

/// A small outlined button that runs `choose` on a click or an assistive
/// technology's click.
fn chip(
    id: ElementId,
    name: &'static str,
    chosen: bool,
    ink: Hsla,
    choose: impl Fn(&mut App) + Clone + 'static,
) -> gpui_kit::Stateful<gpui_kit::Div> {
    let click = choose.clone();
    div()
        .id(id)
        .aria_label(name)
        .cursor(CursorStyle::PointingHand)
        .px_2()
        .rounded_md()
        .border_1()
        .border_color(if chosen {
            ink.opacity(alpha::HOVER_BORDER)
        } else {
            ink.opacity(alpha::RULE)
        })
        .text_color(if chosen {
            ink
        } else {
            ink.opacity(alpha::MUTED_TEXT)
        })
        .font_weight(if chosen {
            FontWeight::SEMIBOLD
        } else {
            FontWeight::NORMAL
        })
        // The chip is not a press on the pad or outside the panel.
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(move |_: &ClickEvent, _, cx| click(cx))
        .on_a11y_action(AccessibleAction::Click, move |_, _, cx| choose(cx))
        .child(name)
}

/// What one of the field's actions does in the inspector.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Act {
    Close,
    Submit,
    /// The next context, or the previous one.
    Context(bool),
    /// Back to the pad.
    Pad,
}

/// A capture listener that turns the field's action `A` into `act`.
fn act<A: gpui_kit::Action>(
    cx: &Context<ReaderView>,
    act: impl Fn(&A) -> Act + 'static,
) -> impl Fn(&A, &mut Window, &mut App) + 'static {
    cx.listener(move |reader, action: &A, window, cx| {
        reader.inspector_act(act(action), window, cx);
    })
}

#[cfg(test)]
mod tests;
