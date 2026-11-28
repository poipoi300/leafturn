//! The Mouse Gestures sub-tab: each command slot's gestures, drawn on a pad
//! with the pointer or typed as strokes, with removal, conflict resolution and
//! reset. Changes land in `[Gestures]` of `keymap.toml`.

use std::collections::HashMap;

use gpui_kit::{
    App, ClickEvent, Context, DispatchPhase, Div, FocusHandle, FontWeight, InteractiveElement as _,
    KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, NavigationDirection,
    ParentElement as _, Role, SharedString, Stateful, StatefulInteractiveElement as _, Styled as _,
    Window, canvas, div, px,
};
use lt_input::{
    Button, EditError, Gesture, GestureBinding, GestureBuilder, Proposal, Resolution, Slot, Stroke,
    gesture::{MAX_STROKES, MINIMUM_GESTURE_DISTANCE},
};

use super::{
    LEAD, Palette, RING, SettingsWindow, button, conflict_card, indicator, plain_button,
    removable_chip, spelled_with,
};
use crate::reader::input::{button as mouse_button, point};

/// What assistive technology reads of the pad: how to draw, and which button
/// clicks.
pub(in super::super) const PAD_DESCRIPTION: &str = "Press a mouse button here and move to draw \
    strokes, and press the left mouse button to click. Or type U, D, L, R and C, Backspace to \
    take one away, Enter to confirm. Escape cancels.";

/// The page's focusable controls and the gesture being recorded.
pub(in super::super) struct State {
    /// One per slot, in roster order.
    pub(in super::super) add: Vec<FocusHandle>,
    pub(in super::super) reset: Vec<FocusHandle>,
    pub(in super::super) remove: HashMap<(Slot, Gesture), FocusHandle>,
    pub(in super::super) reset_all: FocusHandle,
    pub(in super::super) pad: FocusHandle,
    pub(in super::super) reassign: FocusHandle,
    pub(in super::super) cancel: FocusHandle,
    recording: Option<Recording>,
}

/// A gesture being recorded for one slot.
struct Recording {
    slot: Slot,
    /// The strokes typed or drawn so far.
    strokes: Vec<Stroke>,
    /// The button the pointer is drawing with, and what it has recognised.
    drawing: Option<(Button, GestureBuilder)>,
    /// A recorded gesture that other slots hold, waiting for the user.
    conflict: Option<(Gesture, Vec<Slot>)>,
}

impl State {
    pub(in super::super) fn new(slots: &[Slot], cx: &mut Context<SettingsWindow>) -> Self {
        let stop = || cx.focus_handle().tab_stop(true);
        Self {
            add: slots.iter().map(|_| stop()).collect(),
            reset: slots.iter().map(|_| stop()).collect(),
            remove: HashMap::new(),
            reset_all: stop(),
            pad: stop(),
            reassign: stop(),
            cancel: stop(),
            recording: None,
        }
    }

    pub(in super::super) fn drop_recording(&mut self) {
        self.recording = None;
    }

    /// The slot being recorded for, if any.
    pub(in super::super) fn recording(&self) -> Option<Slot> {
        self.recording.as_ref().map(|recording| recording.slot)
    }

    /// The strokes typed or drawn so far.
    #[cfg(test)]
    pub(in super::super) fn strokes(&self) -> Option<&[Stroke]> {
        self.recording
            .as_ref()
            .map(|recording| recording.strokes.as_slice())
    }
}

/// The stroke a typed key stands for.
fn stroke_of(key: &str) -> Option<Stroke> {
    Some(match key {
        "u" => Stroke::Up,
        "d" => Stroke::Down,
        "l" => Stroke::Left,
        "r" => Stroke::Right,
        "c" => Stroke::Click,
        _ => return None,
    })
}

fn letters(strokes: &[Stroke]) -> String {
    strokes.iter().map(|stroke| stroke.letter()).collect()
}

fn symbols(strokes: &[Stroke]) -> String {
    strokes.iter().map(|stroke| stroke.symbol()).collect()
}

impl SettingsWindow {
    /// The rows the search shows.
    pub(in super::super) fn visible_gestures(&self, cx: &App) -> Vec<GestureBinding> {
        self.model.read(cx).shortcuts().find_gestures(&self.query)
    }

    fn gesture_title(&self, slot: Slot, cx: &App) -> String {
        self.model
            .read(cx)
            .shortcuts()
            .gesture_binding(slot)
            .title()
    }

    /// The conflict waiting for a choice: the gesture and the slots that hold it.
    #[must_use]
    pub fn gesture_conflict(&self) -> Option<(Gesture, Vec<Slot>)> {
        self.shortcuts
            .gestures
            .recording
            .as_ref()
            .and_then(|recording| recording.conflict.clone())
    }

    pub(in super::super) fn reveal_gesture_focus(&self, window: &Window, cx: &App) {
        let state = &self.shortcuts;
        let recording = state.gestures.recording();
        let in_recorder = self.in_gesture_recorder(window);
        let focused = self.visible_gestures(cx).iter().position(|row| {
            let at = state.position(row.slot);
            state.gestures.add[at].is_focused(window)
                || state.gestures.reset[at].is_focused(window)
                || (in_recorder && recording == Some(row.slot))
                || row.gestures.iter().any(|gesture| {
                    state
                        .gestures
                        .remove
                        .get(&(row.slot, *gesture))
                        .is_some_and(|handle| handle.is_focused(window))
                })
        });
        if let Some(row) = focused {
            self.scroll.scroll_to_item(LEAD + row);
        }
    }

    /// Whether the keyboard is in the open recorder or its conflict prompt.
    fn in_gesture_recorder(&self, window: &Window) -> bool {
        let state = &self.shortcuts.gestures;
        state.recording.is_some()
            && (state.pad.is_focused(window)
                || state.reassign.is_focused(window)
                || state.cancel.is_focused(window))
    }

    pub(in super::super) fn go_to_found_gesture(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let first = self
            .visible_gestures(cx)
            .iter()
            .enumerate()
            .find(|(_, row)| row.bindable)
            .map(|(rank, row)| (rank, row.slot));
        let Some((rank, first)) = first else {
            self.focus_sub_tab(window, cx);
            cx.notify();
            return;
        };
        self.shortcuts.reveal.focus(
            &self.shortcuts.gestures.add[self.shortcuts.position(first)],
            window,
            cx,
        );
        self.scroll.scroll_to_item(LEAD + rank);
        cx.notify();
    }

    /// Starts recording a gesture for `slot`.
    pub fn record_gesture(&mut self, slot: Slot, window: &mut Window, cx: &mut Context<Self>) {
        self.shortcuts.gestures.recording = Some(Recording {
            slot,
            strokes: Vec::new(),
            drawing: None,
            conflict: None,
        });
        self.shortcuts.notice = None;
        self.error = None;
        self.shortcuts
            .reveal
            .focus(&self.shortcuts.gestures.pad, window, cx);
        if let Some(rank) = self
            .visible_gestures(cx)
            .iter()
            .position(|row| row.slot == slot)
        {
            self.scroll.scroll_to_item(LEAD + rank);
        }
        cx.notify();
    }

    /// Stops recording without changing anything.
    pub fn cancel_gesture_recording(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(recording) = self.shortcuts.gestures.recording.take() else {
            return;
        };
        self.error = None;
        self.shortcuts.notice = Some(format!(
            "Nothing changed for {}.",
            self.gesture_title(recording.slot, cx)
        ));
        self.finish_gesture(recording.slot, window, cx);
    }

    /// The recording still takes strokes: not while a conflict waits.
    fn drawing(&mut self) -> Option<&mut Recording> {
        self.shortcuts
            .gestures
            .recording
            .as_mut()
            .filter(|recording| recording.conflict.is_none())
    }

    /// A key while a gesture is recorded: `U`, `D`, `L`, `R` and `C` add a
    /// stroke, Backspace takes the last away, Enter confirms and Escape
    /// cancels. Returns whether it was used.
    pub(in super::super) fn record_gesture_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(recording) = &self.shortcuts.gestures.recording else {
            return false;
        };
        let keystroke = &event.keystroke;
        let escape = keystroke.key == "escape" && !keystroke.modifiers.modified();
        // Keys reach the recorder only while the keyboard is in it or its
        // prompt, so the search, and Escape in it, still work.
        if !self.in_gesture_recorder(window) {
            return false;
        }
        if recording.conflict.is_some() {
            // The choice is made with its buttons; Escape cancels.
            if escape {
                self.cancel_gesture_recording(window, cx);
            }
            return escape;
        }
        if !self.shortcuts.gestures.pad.is_focused(window) {
            // On the Cancel button, Escape cancels and the rest is its own.
            if escape {
                self.cancel_gesture_recording(window, cx);
            }
            return escape;
        }
        if escape {
            self.cancel_gesture_recording(window, cx);
            return true;
        }
        if keystroke.modifiers.modified() {
            return false;
        }
        let key = keystroke.key.as_str();
        if let Some(stroke) = stroke_of(key) {
            if !event.is_held {
                self.add_stroke(stroke, cx);
            }
        } else if key == "backspace" {
            if let Some(recording) = self.drawing() {
                recording.strokes.pop();
                recording.drawing = None;
            }
            self.error = None;
            cx.notify();
        } else if key == "enter" {
            if !event.is_held {
                self.commit_gesture(window, cx);
            }
        } else {
            return false;
        }
        true
    }

    fn add_stroke(&mut self, stroke: Stroke, cx: &mut Context<Self>) {
        let Some(recording) = self.drawing() else {
            return;
        };
        recording.drawing = None;
        if recording.strokes.len() == MAX_STROKES {
            self.error = Some(format!(
                "A mouse gesture holds at most {MAX_STROKES} strokes."
            ));
        } else {
            recording.strokes.push(stroke);
            self.error = None;
        }
        cx.notify();
    }

    /// A press on the pad that starts a stroke. Presses while a stroke is
    /// drawn are [`Self::gesture_secondary_pressed`]'s, which hears them
    /// wherever the pointer is.
    pub(in super::super) fn gesture_pad_pressed(
        &mut self,
        event: &MouseDownEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(pressed) = mouse_button(event.button) else {
            return;
        };
        let Some(recording) = self.drawing() else {
            return;
        };
        cx.stop_propagation();
        if recording.drawing.is_none() {
            recording.strokes.clear();
            recording.drawing = Some((
                pressed,
                GestureBuilder::new(MINIMUM_GESTURE_DISTANCE, point(event.position)),
            ));
            self.error = None;
            cx.notify();
        }
    }

    /// Another button pressed while a stroke is drawn, wherever the pointer
    /// is, as the reader hears it. The left button, when it is not the one
    /// drawing, clicks: it ends the gesture with `C`. Any other button
    /// cancels the stroke, which leaves the pad open and empty, even before
    /// a direction is drawn. The left button before any direction is refused.
    /// Returns whether it was used.
    pub(in super::super) fn gesture_secondary_pressed(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(pressed) = mouse_button(event.button) else {
            return false;
        };
        let Some(recording) = self.drawing() else {
            return false;
        };
        let Some((drawing, builder)) = &mut recording.drawing else {
            return false;
        };
        if *drawing == pressed {
            return false;
        }
        cx.stop_propagation();
        let drawn = builder.strokes().len();
        if pressed != Button::Left {
            // Whether or not a direction is drawn: the stroke is let go of,
            // and the button still held draws nothing more.
            recording.drawing = None;
            recording.strokes.clear();
            self.error = None;
            self.shortcuts.notice = Some("The stroke was cancelled.".to_owned());
            cx.notify();
        } else if drawn == 0 {
            self.error = Some("Draw a direction before clicking.".to_owned());
            cx.notify();
        } else if drawn >= MAX_STROKES {
            self.error = Some(format!(
                "A mouse gesture holds at most {MAX_STROKES} strokes."
            ));
            cx.notify();
        } else {
            builder.click();
            recording.strokes = builder.strokes().to_vec();
            recording.drawing = None;
            self.error = None;
            self.commit_gesture(window, cx);
        }
        true
    }

    pub(in super::super) fn gesture_pad_moved(
        &mut self,
        event: &MouseMoveEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(recording) = self.drawing() else {
            return;
        };
        let Some((_, builder)) = &mut recording.drawing else {
            return;
        };
        builder.moved(point(event.position));
        recording.strokes = builder.strokes().to_vec();
        cx.notify();
    }

    /// The drawing button came up, on the pad or away from it: the gesture
    /// drawn is the one recorded.
    pub(in super::super) fn gesture_pad_released(
        &mut self,
        event: &MouseUpEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(released) = mouse_button(event.button) else {
            return;
        };
        let Some(recording) = self.drawing() else {
            return;
        };
        if recording
            .drawing
            .as_ref()
            .is_none_or(|(button, _)| *button != released)
        {
            return;
        }
        cx.stop_propagation();
        recording.drawing = None;
        if recording.strokes.is_empty() {
            // A click that drew nothing.
            cx.notify();
            return;
        }
        self.commit_gesture(window, cx);
    }

    /// Binds the strokes typed or drawn, holds them for a choice when other
    /// slots have them, or says why they cannot be drawn.
    fn commit_gesture(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(recording) = self.drawing() else {
            return;
        };
        let slot = recording.slot;
        let strokes = recording.strokes.clone();
        let title = self.gesture_title(slot, cx);
        let gesture = match Gesture::new(&strokes) {
            Ok(gesture) => gesture,
            Err(error) => {
                self.error = Some(format!("{title}: {error}"));
                cx.notify();
                return;
            }
        };
        let proposal = match self
            .model
            .read(cx)
            .shortcuts()
            .propose_gesture(slot, gesture)
        {
            Ok(proposal) => proposal,
            Err(error) => {
                self.error = Some(format!("{title}: {error}"));
                cx.notify();
                return;
            }
        };
        self.error = None;
        match proposal {
            Proposal::Taken(holders) => {
                if let Some(recording) = &mut self.shortcuts.gestures.recording {
                    recording.conflict = Some((gesture, holders));
                }
                self.shortcuts
                    .reveal
                    .focus(&self.shortcuts.gestures.reassign, window, cx);
                cx.notify();
            }
            Proposal::Unchanged => {
                self.shortcuts.gestures.recording = None;
                self.shortcuts.notice = Some(format!("Gesture:{gesture} already runs {title}."));
                self.finish_gesture(slot, window, cx);
            }
            Proposal::Free => {
                self.shortcuts.gestures.recording = None;
                if self.apply(&title, cx, |editor| {
                    editor.bind_gesture(slot, gesture, Resolution::Refuse)
                }) {
                    self.shortcuts.notice = Some(format!("Gesture:{gesture} now runs {title}."));
                }
                self.finish_gesture(slot, window, cx);
            }
        }
    }

    /// Settles a conflict: `reassign` takes the gesture from the slots that
    /// hold it; otherwise nothing changes.
    pub fn resolve_gesture(&mut self, reassign: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !reassign {
            self.cancel_gesture_recording(window, cx);
            return;
        }
        let Some(Recording {
            slot,
            conflict: Some((gesture, holders)),
            ..
        }) = self.shortcuts.gestures.recording.take()
        else {
            return;
        };
        let title = self.gesture_title(slot, cx);
        let others: Vec<String> = holders
            .iter()
            .map(|holder| self.gesture_title(*holder, cx))
            .collect();
        if self.apply(&title, cx, |editor| {
            editor.bind_gesture(slot, gesture, Resolution::Reassign)
        }) {
            self.shortcuts.notice = Some(format!(
                "Gesture:{gesture} now runs {title} and no longer runs {}.",
                others.join(", ")
            ));
        }
        self.finish_gesture(slot, window, cx);
    }

    /// Removes one gesture from a slot.
    pub fn remove_gesture(
        &mut self,
        slot: Slot,
        gesture: Gesture,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let title = self.gesture_title(slot, cx);
        if self.apply(&title, cx, |editor| {
            editor
                .unbind_gesture(slot, gesture)
                .map_err(EditError::from)
        }) {
            self.shortcuts.notice = Some(format!("Gesture:{gesture} no longer runs {title}."));
        }
        self.finish_gesture(slot, window, cx);
    }

    /// Returns a slot to the preset's gestures.
    pub fn reset_gesture(&mut self, slot: Slot, window: &mut Window, cx: &mut Context<Self>) {
        let title = self.gesture_title(slot, cx);
        if self.apply(&title, cx, |editor| {
            editor.reset_gestures(slot).map_err(EditError::from)
        }) {
            self.shortcuts.notice = Some(format!("{title} has the preset's gestures again."));
        }
        self.finish_gesture(slot, window, cx);
    }

    /// Returns every slot's gestures to the preset, leaving shortcuts, drag
    /// actions, tap zones and the tap-zone grid as they are.
    pub fn reset_all_gesture_bindings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.shortcuts.gestures.recording = None;
        if self.apply("Mouse gestures", cx, |editor| {
            editor.reset_all_gestures().map_err(EditError::from)
        }) {
            self.shortcuts.notice = Some("Every mouse gesture follows the preset again.".into());
        }
        self.go_to_found_gesture(window, cx);
    }

    /// Returns the keyboard to the row's Add button, or to the first row the
    /// search still shows.
    fn finish_gesture(&mut self, slot: Slot, window: &mut Window, cx: &mut Context<Self>) {
        self.shortcuts.gestures.drop_recording();
        if !self
            .visible_gestures(cx)
            .iter()
            .any(|row| row.slot == slot && row.bindable)
        {
            self.go_to_found_gesture(window, cx);
            return;
        }
        self.shortcuts.reveal.focus(
            &self.shortcuts.gestures.add[self.shortcuts.position(slot)],
            window,
            cx,
        );
        cx.notify();
    }

    pub(in super::super) fn gestures_page(
        &mut self,
        palette: Palette,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let rows = self.visible_gestures(cx);
        for row in &rows {
            for gesture in &row.gestures {
                self.shortcuts
                    .gestures
                    .remove
                    .entry((row.slot, *gesture))
                    .or_insert_with(|| cx.focus_handle().tab_stop(true));
            }
        }
        let reset_all = self
            .model
            .read(cx)
            .shortcuts()
            .has_gesture_changes()
            .then(|| {
                plain_button(
                    ("gesture-reset-all", 0),
                    &self.shortcuts.gestures.reset_all,
                    "Reset all",
                    "Reset all mouse gestures to the preset",
                    palette,
                )
                .on_click(cx.listener(|view, _: &ClickEvent, window, cx| {
                    view.reset_all_gesture_bindings(window, cx);
                }))
            });
        let mut panel = self.shortcuts_frame(
            "Strokes drawn with the mouse, such as UD for up then down. Search by command \
             or by strokes, such as UD or Gesture:L.",
            reset_all,
            palette,
            window,
            cx,
        );
        if rows.is_empty() {
            panel = panel.child(
                div()
                    .px_3()
                    .text_color(palette.muted())
                    .child(format!("No mouse gesture matches “{}”.", self.query)),
            );
        }
        for (rank, row) in rows.iter().enumerate() {
            let highlighted = rank == 0 && !self.query.is_empty();
            panel = panel.child(self.gesture_row(row, highlighted, palette, window, cx));
        }
        panel.page()
    }

    pub(in super::super) fn gesture_row(
        &self,
        row: &GestureBinding,
        highlighted: bool,
        palette: Palette,
        window: &Window,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let slot = row.slot;
        let at = self.shortcuts.position(slot);
        let title = row.title();
        let id = slot.command.as_str();
        let state = if row.modified { "changed" } else { "preset" };
        let mut description = format!("{id}, {state}.");
        let mut text =
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .child(
                    div()
                        .text_size(px(14.0))
                        .font_weight(FontWeight::MEDIUM)
                        .child(title.clone()),
                )
                .child(div().text_size(px(12.0)).text_color(palette.muted()).child(
                    if row.modified {
                        format!("{id} · Changed from the preset")
                    } else {
                        format!("{id} · Preset")
                    },
                ));
        for (gesture, runner) in &row.shadowed {
            let note = format!(
                "Gesture:{gesture} runs {} instead.",
                self.gesture_title(*runner, cx)
            );
            description.push(' ');
            description.push_str(&note);
            text = text.child(div().text_color(palette.muted()).child(note));
        }
        let mut heading = div().flex().items_start().gap_3().child(text);
        if row.modified {
            let defaults = if row.defaults.is_empty() {
                "none".to_owned()
            } else {
                spelled_with(&row.defaults, |gesture| gesture.to_string())
            };
            heading = heading.child(
                button(
                    &self.shortcuts.reveal,
                    ("gesture-reset", at),
                    &self.shortcuts.gestures.reset[at],
                    "Reset",
                    &format!("Reset {title} to the preset's gestures: {defaults}"),
                    palette,
                )
                .on_click(cx.listener(move |view, _: &ClickEvent, window, cx| {
                    view.reset_gesture(slot, window, cx);
                })),
            );
        }
        let mut bindings = div().flex().flex_wrap().items_center().gap_1();
        if row.gestures.is_empty() {
            bindings = bindings.child(div().px_1().text_color(palette.muted()).child("No gesture"));
        }
        for (offset, gesture) in row.gestures.iter().copied().enumerate() {
            let focus = &self.shortcuts.gestures.remove[&(slot, gesture)];
            bindings = bindings.child(
                removable_chip(
                    &self.shortcuts.reveal,
                    ("gesture-remove", at * 64 + offset),
                    focus,
                    format!("{gesture} {}", gesture.symbols()),
                    format!("Remove gesture {gesture} from {title}"),
                    focus.is_focused(window),
                    palette,
                )
                .on_click(cx.listener(move |view, _: &ClickEvent, window, cx| {
                    view.remove_gesture(slot, gesture, window, cx);
                })),
            );
        }
        if row.bindable {
            bindings = bindings.child(
                button(
                    &self.shortcuts.reveal,
                    ("gesture-add", at),
                    &self.shortcuts.gestures.add[at],
                    "Add gesture",
                    &format!("Add a mouse gesture to {title}"),
                    palette,
                )
                .on_click(cx.listener(move |view, _: &ClickEvent, window, cx| {
                    view.record_gesture(slot, window, cx);
                })),
            );
        } else {
            let reason = "A gesture cannot give the parameter this command needs yet.";
            description.push(' ');
            description.push_str(reason);
            bindings = bindings.child(div().px_1().text_color(palette.muted()).child(reason));
        }
        let mut element = div()
            .id(("gesture", at))
            .role(Role::Group)
            .aria_label(title.clone())
            .aria_description(description)
            .relative()
            .flex()
            .flex_col()
            .gap_2()
            .px_3()
            .py_3()
            .rounded_md()
            .child(heading)
            .child(bindings);
        if let Some(recording) = self
            .shortcuts
            .gestures
            .recording
            .as_ref()
            .filter(|recording| recording.slot == slot)
        {
            element = element.child(match &recording.conflict {
                None => self.gesture_recorder(recording, &title, palette, window, cx),
                Some((gesture, holders)) => {
                    self.gesture_conflict_prompt(*gesture, holders, &title, palette, cx)
                }
            });
        }
        if highlighted {
            element = element
                .bg(palette.rows.current)
                .child(indicator(palette.rows.indicator));
        }
        element
    }

    /// The pad that listens for the new gesture, with what it has so far.
    fn gesture_recorder(
        &self,
        recording: &Recording,
        title: &str,
        palette: Palette,
        window: &Window,
        cx: &Context<Self>,
    ) -> Div {
        let focus = &self.shortcuts.gestures.pad;
        let drawn = if recording.strokes.is_empty() {
            "Draw with the right button, or type U D L R and C… Enter confirms, Esc cancels."
                .to_owned()
        } else {
            let text = format!(
                "{} · {}",
                letters(&recording.strokes),
                symbols(&recording.strokes)
            );
            match Gesture::new(&recording.strokes).and_then(Gesture::bindable) {
                Ok(_) => format!("{text} · Enter confirms"),
                Err(error) => format!("{text} · {error}"),
            }
        };
        let mut pad = div()
            .id("gesture-recorder")
            .track_focus(focus)
            .role(Role::Group)
            .aria_label(format!("Recording a mouse gesture for {title}"))
            .aria_description(PAD_DESCRIPTION.to_owned())
            .flex_1()
            .min_w_0()
            .h(px(64.0))
            .px_3()
            .flex()
            .items_center()
            .rounded_md()
            .border(px(RING))
            .border_color(if focus.is_focused(window) {
                palette.ink
            } else {
                palette.boundary()
            })
            .child(SharedString::from(drawn))
            .child(self.shortcuts.reveal.probe(focus, px(RING)));
        for pressed in [
            MouseButton::Left,
            MouseButton::Right,
            MouseButton::Middle,
            MouseButton::Navigate(NavigationDirection::Back),
            MouseButton::Navigate(NavigationDirection::Forward),
        ] {
            pad = pad
                .on_mouse_down(pressed, cx.listener(Self::gesture_pad_pressed))
                .on_mouse_up(pressed, cx.listener(Self::gesture_pad_released))
                .on_mouse_up_out(pressed, cx.listener(Self::gesture_pad_released));
        }
        // While a stroke is drawn the pointer is followed wherever it goes,
        // as the reader follows a held gesture, so a stroke that leaves the
        // pad still counts.
        let pad_view = cx.entity().downgrade();
        let follower = canvas(
            |_, _, _| (),
            move |_, (), window, _| {
                let pad_view = pad_view.clone();
                let pressed = pad_view.clone();
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                    if phase == DispatchPhase::Capture {
                        let _ = pad_view.update(cx, |view, cx| {
                            view.gesture_pad_moved(event, window, cx);
                        });
                    }
                });
                window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
                    if phase == DispatchPhase::Capture {
                        let _ = pressed.update(cx, |view, cx| {
                            view.gesture_secondary_pressed(event, window, cx);
                        });
                    }
                });
            },
        )
        .absolute()
        .size_0();
        let row = div()
            .id("gesture-recorder-row")
            .flex()
            .items_center()
            .gap_2();
        #[cfg(test)]
        let row = row.track_scroll(&self.recorder_parts);
        div().child(
            row.child(pad)
                .child(
                    button(
                        &self.shortcuts.reveal,
                        ("gesture-cancel", 0),
                        &self.shortcuts.gestures.cancel,
                        "Cancel",
                        "Cancel recording",
                        palette,
                    )
                    .on_click(cx.listener(
                        |view, _: &ClickEvent, window, cx| {
                            view.cancel_gesture_recording(window, cx);
                        },
                    )),
                )
                .child(follower),
        )
    }

    /// Names the slots that hold a recorded gesture and asks what to do.
    fn gesture_conflict_prompt(
        &self,
        gesture: Gesture,
        holders: &[Slot],
        title: &str,
        palette: Palette,
        cx: &Context<Self>,
    ) -> Div {
        let names: Vec<String> = holders
            .iter()
            .map(|holder| format!("{} ({})", self.gesture_title(*holder, cx), holder.command))
            .collect();
        conflict_card(
            &self.shortcuts.reveal,
            "gesture-conflict",
            format!("Gesture:{gesture} already runs {}.", names.join(" and ")),
            &format!("Use {gesture} for {title}"),
            &format!(
                "Use gesture {gesture} for {title} and remove it from {}",
                names.join(" and ")
            ),
            &self.shortcuts.gestures.reassign,
            &self.shortcuts.gestures.cancel,
            palette,
            cx,
            |view, window, cx| view.resolve_gesture(true, window, cx),
            |view, window, cx| view.resolve_gesture(false, window, cx),
        )
    }
}
