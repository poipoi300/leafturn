//! The Shortcuts page: every command's slots with their effective triggers,
//! filtered by the window's search, with recording, removal, conflict
//! resolution and reset. Every accepted change goes through the settings
//! model, which saves `keymap.toml` and rebuilds every reader's keymap.

use std::{collections::HashMap, time::Duration};

use gpui_kit::{
    App, ClickEvent, Context, CursorStyle, Div, FocusHandle, FontWeight, InteractiveElement as _,
    KeyDownEvent, MouseButton, MouseDownEvent, MouseUpEvent, NavigationDirection,
    ParentElement as _, Role, ScrollEvent, SharedString, Stateful, StatefulInteractiveElement as _,
    Styled as _, Task, Window, div, px, transparent_black,
};
use lt_command::Preset;
use lt_input::{
    Chord, EditError, Keymap, Proposal, Resolution, Shortcut, Slot, Trigger,
    mouse::MouseRecognizer,
    trigger::{MouseAction, MouseTrigger, Wheel},
};

use super::{Palette, RING, Section, SettingsWindow, indicator};
use crate::reader::{
    input::{button as mouse_button, modifiers, point, tilt_units, wheel_units},
    theme::alpha,
};

/// How long a recorded click waits for a second press that would make it a
/// double click. Windows' default double-click time.
const DOUBLE_CLICK: Duration = Duration::from_millis(500);

/// The page's focusable controls and the binding being recorded.
pub(super) struct State {
    /// Every slot, in roster order; a row's position names its elements.
    pub(super) slots: Vec<Slot>,
    pub(super) add: Vec<FocusHandle>,
    pub(super) reset: Vec<FocusHandle>,
    pub(super) remove: HashMap<(Slot, Trigger), FocusHandle>,
    pub(super) reset_all: FocusHandle,
    pub(super) pad: FocusHandle,
    pub(super) reassign: FocusHandle,
    pub(super) cancel: FocusHandle,
    recording: Option<Recording>,
    /// What the last change did, for the status line.
    notice: Option<String>,
}

/// A binding being recorded for one slot.
struct Recording {
    slot: Slot,
    mouse: MouseRecognizer,
    /// A click waiting out the double-click time.
    click: Option<(Trigger, Task<()>)>,
    /// A recorded trigger that other slots hold, waiting for the user.
    conflict: Option<(Trigger, Vec<Slot>)>,
}

impl State {
    pub(super) fn new(cx: &mut Context<SettingsWindow>) -> Self {
        let slots: Vec<Slot> = Keymap::preset(Preset::default())
            .expect("the preset's shortcuts are triggers")
            .slots()
            .collect();
        let stop = || cx.focus_handle().tab_stop(true);
        Self {
            add: slots.iter().map(|_| stop()).collect(),
            reset: slots.iter().map(|_| stop()).collect(),
            slots,
            remove: HashMap::new(),
            reset_all: stop(),
            pad: stop(),
            reassign: stop(),
            cancel: stop(),
            recording: None,
            notice: None,
        }
    }

    pub(super) fn position(&self, slot: Slot) -> usize {
        self.slots
            .iter()
            .position(|candidate| *candidate == slot)
            .expect("every slot has a row")
    }

    /// The slot being recorded for, if any.
    pub(super) fn recording(&self) -> Option<Slot> {
        self.recording.as_ref().map(|recording| recording.slot)
    }

    /// The recording, while it still takes input: not while a conflict
    /// waits for the user's choice.
    fn listening(&mut self) -> Option<&mut Recording> {
        self.recording
            .as_mut()
            .filter(|recording| recording.conflict.is_none())
    }

    /// Stops recording without moving focus, as when its row leaves the
    /// screen. A click waiting for a second press goes with it.
    pub(super) fn drop_recording(&mut self) {
        self.recording = None;
    }
}

impl SettingsWindow {
    /// The rows the search shows: every row, or those that answer it.
    pub(super) fn visible_shortcuts(&self, cx: &App) -> Vec<Shortcut> {
        self.model.read(cx).shortcuts().find(&self.query)
    }

    fn title(&self, slot: Slot, cx: &App) -> String {
        self.model.read(cx).shortcuts().shortcut(slot).title()
    }

    /// Scrolls the row that holds the focused control into view.
    pub(super) fn reveal_shortcut_focus(&self, window: &Window, cx: &App) {
        let state = &self.shortcuts;
        let focused = self.visible_shortcuts(cx).iter().position(|row| {
            let position = state.position(row.slot);
            state.add[position].is_focused(window)
                || state.reset[position].is_focused(window)
                || row.triggers.iter().any(|trigger| {
                    state
                        .remove
                        .get(&(row.slot, *trigger))
                        .is_some_and(|handle| handle.is_focused(window))
                })
        });
        if let Some(row) = focused {
            // The page heading is the first child.
            self.scroll.scroll_to_item(row + 1);
        }
    }

    /// Focuses the first row the search shows.
    pub(super) fn go_to_found_shortcut(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // The first row with an Add button; a row that cannot take a
        // shortcut has none.
        let first = self
            .visible_shortcuts(cx)
            .iter()
            .enumerate()
            .find(|(_, row)| row.bindable)
            .map(|(rank, row)| (rank, row.slot));
        let Some((rank, first)) = first else {
            // Nothing to land on: the page's tab keeps the keyboard.
            self.tabs[Section::Shortcuts.index()].focus(window, cx);
            cx.notify();
            return;
        };
        self.shortcuts.add[self.shortcuts.position(first)].focus(window, cx);
        // The page heading is the first child.
        self.scroll.scroll_to_item(rank + 1);
        cx.notify();
    }

    /// Starts recording a trigger for `slot`.
    pub fn record(&mut self, slot: Slot, window: &mut Window, cx: &mut Context<Self>) {
        self.shortcuts.recording = Some(Recording {
            slot,
            mouse: MouseRecognizer::default(),
            click: None,
            conflict: None,
        });
        self.shortcuts.notice = None;
        self.error = None;
        self.shortcuts.pad.focus(window, cx);
        cx.notify();
    }

    /// Stops recording without changing anything.
    pub fn cancel_recording(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(recording) = self.shortcuts.recording.take() else {
            return;
        };
        self.error = None;
        self.shortcuts.notice = Some(format!(
            "Nothing changed for {}.",
            self.title(recording.slot, cx)
        ));
        self.finish(recording.slot, window, cx);
    }

    /// The conflict waiting for a choice: the trigger and the slots that
    /// hold it.
    #[must_use]
    pub fn conflict(&self) -> Option<(Trigger, Vec<Slot>)> {
        self.shortcuts
            .recording
            .as_ref()
            .and_then(|recording| recording.conflict.clone())
    }

    /// What the last change did.
    #[must_use]
    pub fn shortcut_notice(&self) -> Option<&str> {
        self.shortcuts.notice.as_deref()
    }

    /// A key while a binding is recorded. Returns whether it was used.
    pub(super) fn record_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(recording) = &self.shortcuts.recording else {
            return false;
        };
        let keystroke = &event.keystroke;
        let escape = keystroke.key == "escape" && !keystroke.modifiers.modified();
        if recording.conflict.is_some() {
            // The choice is made with its buttons; Escape cancels.
            if escape {
                self.cancel_recording(window, cx);
            }
            return escape;
        }
        if !self.shortcuts.pad.is_focused(window) {
            // Keys reach the recorder only while it has focus, so its Cancel
            // button and the search still work.
            return false;
        }
        if escape {
            self.cancel_recording(window, cx);
            return true;
        }
        if event.is_held {
            return true;
        }
        match Chord::from_event(modifiers(keystroke.modifiers), &keystroke.key) {
            Ok(chord) => self.recorded(Trigger::Key(chord), window, cx),
            Err(error) => {
                self.error = Some(format!("That key cannot be a shortcut: {error}"));
                cx.notify();
            }
        }
        true
    }

    pub(super) fn pad_pressed(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(pressed) = mouse_button(event.button) else {
            return;
        };
        let Some(recording) = self.shortcuts.listening() else {
            return;
        };
        // A press completes the click waiting for it as a double click, or
        // starts over.
        recording.click = None;
        let double = recording.mouse.press(
            pressed,
            point(event.position),
            modifiers(event.modifiers),
            event.click_count,
        );
        if let Some(double) = double {
            recording.mouse.cancel();
            self.recorded(Trigger::Mouse(double), window, cx);
        }
        cx.stop_propagation();
    }

    pub(super) fn pad_released(
        &mut self,
        event: &MouseUpEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(released) = mouse_button(event.button) else {
            return;
        };
        let Some(recording) = self.shortcuts.listening() else {
            return;
        };
        cx.stop_propagation();
        let Some(click) = recording
            .mouse
            .release(released, modifiers(event.modifiers))
        else {
            return;
        };
        // A second press within the double-click time makes a double click.
        let timer = cx.background_executor().timer(DOUBLE_CLICK);
        let wait = cx.spawn_in(window, async move |view, cx| {
            timer.await;
            let _ = view.update_in(cx, |view, window, cx| {
                let click = view
                    .shortcuts
                    .recording
                    .as_mut()
                    .and_then(|recording| recording.click.take());
                if let Some((trigger, _)) = click {
                    view.recorded(trigger, window, cx);
                }
            });
        });
        recording.click = Some((Trigger::Mouse(click), wait));
    }

    /// A button came up outside the recorder: no click, and no longer held.
    pub(super) fn pad_released_away(
        &mut self,
        event: &MouseUpEvent,
        _: &mut Window,
        _: &mut Context<Self>,
    ) {
        if let (Some(released), Some(recording)) = (
            mouse_button(event.button),
            self.shortcuts.recording.as_mut(),
        ) {
            recording.mouse.release_elsewhere(released);
        }
    }

    pub(super) fn pad_wheel(
        &mut self,
        event: &ScrollEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(recording) = self.shortcuts.listening() else {
            return;
        };
        cx.stop_propagation();
        let vertical = wheel_units(event.delta, lt_platform::wheel_scroll_lines());
        let tilt = tilt_units(event.delta, lt_platform::wheel_scroll_chars());
        let wheel = match (vertical, tilt) {
            (units, _) if units > 0.0 => Wheel::Up,
            (units, _) if units < 0.0 => Wheel::Down,
            (_, units) if units > 0.0 => Wheel::Right,
            (_, units) if units < 0.0 => Wheel::Left,
            _ => return,
        };
        // The buttons held turn the wheel into a chord, and spend their click.
        let held = recording.mouse.held();
        recording.mouse.cancel();
        recording.click = None;
        let trigger = Trigger::Mouse(MouseTrigger {
            modifiers: modifiers(event.modifiers),
            held,
            action: MouseAction::Wheel(wheel),
        });
        self.recorded(trigger, window, cx);
    }

    /// Binds a recorded trigger, or holds it for a choice when other slots
    /// have it.
    fn recorded(&mut self, trigger: Trigger, window: &mut Window, cx: &mut Context<Self>) {
        let Some(recording) = self.shortcuts.listening() else {
            return;
        };
        recording.click = None;
        let slot = recording.slot;
        self.error = None;
        let proposal = self.model.read(cx).shortcuts().propose(slot, trigger);
        let title = self.title(slot, cx);
        match proposal {
            Proposal::Taken(holders) => {
                if let Some(recording) = &mut self.shortcuts.recording {
                    recording.conflict = Some((trigger, holders));
                }
                self.shortcuts.reassign.focus(window, cx);
                cx.notify();
            }
            Proposal::Unchanged => {
                self.shortcuts.recording = None;
                self.shortcuts.notice = Some(format!("{trigger} already runs {title}."));
                self.finish(slot, window, cx);
            }
            Proposal::Free => {
                self.shortcuts.recording = None;
                if self.change(slot, cx, |editor| {
                    editor.bind(slot, trigger, Resolution::Refuse)
                }) {
                    self.shortcuts.notice = Some(format!("{trigger} now runs {title}."));
                }
                self.finish(slot, window, cx);
            }
        }
    }

    /// Settles a conflict: `reassign` takes the trigger from the slots that
    /// hold it; otherwise nothing changes.
    pub fn resolve(&mut self, reassign: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !reassign {
            self.cancel_recording(window, cx);
            return;
        }
        let Some(Recording {
            slot,
            conflict: Some((trigger, holders)),
            ..
        }) = self.shortcuts.recording.take()
        else {
            return;
        };
        let others: Vec<String> = holders
            .iter()
            .map(|holder| self.title(*holder, cx))
            .collect();
        if self.change(slot, cx, |editor| {
            editor.bind(slot, trigger, Resolution::Reassign)
        }) {
            self.shortcuts.notice = Some(format!(
                "{trigger} now runs {} and no longer runs {}.",
                self.title(slot, cx),
                others.join(", ")
            ));
        }
        self.finish(slot, window, cx);
    }

    /// Removes one trigger from a slot.
    pub fn remove_binding(
        &mut self,
        slot: Slot,
        trigger: Trigger,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.change(slot, cx, |editor| {
            editor.unbind(slot, trigger).map_err(EditError::from)
        }) {
            self.shortcuts.notice = Some(format!(
                "{trigger} no longer runs {}.",
                self.title(slot, cx)
            ));
        }
        self.finish(slot, window, cx);
    }

    /// Returns a slot to the preset's triggers.
    pub fn reset_shortcut(&mut self, slot: Slot, window: &mut Window, cx: &mut Context<Self>) {
        if !self.change(slot, cx, |editor| {
            editor.reset(slot).map_err(EditError::from)
        }) {
            self.finish(slot, window, cx);
            return;
        }
        let row = self.model.read(cx).shortcuts().shortcut(slot);
        let mut notice = format!("{} has the preset's shortcuts again.", row.title());
        for (trigger, runner) in &row.shadowed {
            notice.push_str(&format!(
                " {trigger} stays with {}.",
                self.title(*runner, cx)
            ));
        }
        self.shortcuts.notice = Some(notice);
        self.finish(slot, window, cx);
    }

    /// Returns every shortcut slot to the preset, leaving drag actions,
    /// gestures, tap zones and the tap-zone grid as they are.
    pub fn reset_all_shortcuts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.shortcuts.recording = None;
        let result = self.model.update(cx, |model, cx| {
            model.edit_shortcuts(|editor| editor.reset_all_shortcuts(), cx)
        });
        self.error = result.err().map(|error| error.to_string());
        self.shortcuts.notice = self
            .error
            .is_none()
            .then(|| "Every shortcut follows the preset again.".into());
        self.go_to_found_shortcut(window, cx);
    }

    /// Applies `change` through the settings model. Returns whether it was
    /// accepted; a refusal is shown and clears the last notice.
    fn change(
        &mut self,
        slot: Slot,
        cx: &mut Context<Self>,
        change: impl FnOnce(&mut lt_input::ShortcutEditor) -> Result<bool, EditError>,
    ) -> bool {
        let result = self
            .model
            .update(cx, |model, cx| model.edit_shortcuts(change, cx));
        self.error = result
            .as_ref()
            .err()
            .map(|error| format!("{}: {error}", self.title(slot, cx)));
        if self.error.is_some() {
            self.shortcuts.notice = None;
        }
        result.is_ok()
    }

    /// Returns the keyboard to the row's add button.
    /// A row the search no longer shows hands it to the first row that
    /// remains.
    fn finish(&mut self, slot: Slot, window: &mut Window, cx: &mut Context<Self>) {
        self.shortcuts.drop_recording();
        if !self
            .visible_shortcuts(cx)
            .iter()
            .any(|row| row.slot == slot && row.bindable)
        {
            self.go_to_found_shortcut(window, cx);
            return;
        }
        self.shortcuts.add[self.shortcuts.position(slot)].focus(window, cx);
        cx.notify();
    }

    /// The page: a heading with the status and Reset all, then one row per
    /// slot the search shows.
    pub(super) fn shortcuts_page(
        &mut self,
        palette: Palette,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let rows = self.visible_shortcuts(cx);
        for row in &rows {
            for trigger in &row.triggers {
                self.shortcuts
                    .remove
                    .entry((row.slot, *trigger))
                    .or_insert_with(|| cx.focus_handle().tab_stop(true));
            }
        }
        let modified = self.model.read(cx).shortcuts().has_shortcut_changes();
        let mut heading = div().flex().items_start().gap_3().child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .text_size(px(18.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child("Shortcuts"),
                )
                .child(div().text_color(palette.muted()).child(
                    "What keys, clicks and the wheel do in the reader. Search by command \
                         or by key, such as Shift+R or WheelUp.",
                )),
        );
        if modified {
            heading = heading.child(
                button(
                    ("shortcuts-reset-all", 0),
                    &self.shortcuts.reset_all,
                    "Reset all",
                    "Reset all shortcuts to the preset",
                    palette,
                )
                .on_click(cx.listener(|view, _: &ClickEvent, window, cx| {
                    view.reset_all_shortcuts(window, cx);
                })),
            );
        }
        let notice = self.shortcuts.notice.clone().unwrap_or_default();
        let mut panel = div()
            .id("shortcuts-panel")
            .role(Role::TabPanel)
            .aria_label("Shortcuts")
            .flex_1()
            .min_w_0()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .flex()
            .flex_col()
            .gap_1()
            .px_4()
            .py_4()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .px_3()
                    .pb_2()
                    .child(heading)
                    .child(
                        div()
                            .id("shortcuts-status")
                            .role(Role::Status)
                            .aria_label(notice.clone())
                            .child(notice),
                    ),
            );
        if rows.is_empty() {
            panel = panel.child(
                div()
                    .px_3()
                    .text_color(palette.muted())
                    .child(format!("No shortcut matches “{}”.", self.query)),
            );
        }
        for (rank, row) in rows.iter().enumerate() {
            let highlighted = rank == 0 && !self.query.is_empty();
            panel = panel.child(self.shortcut_row(row, highlighted, palette, window, cx));
        }
        panel
    }

    pub(super) fn shortcut_row(
        &self,
        row: &Shortcut,
        highlighted: bool,
        palette: Palette,
        window: &Window,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let slot = row.slot;
        let position = self.shortcuts.position(slot);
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
        for (trigger, runner) in &row.shadowed {
            let note = format!("{trigger} runs {} instead.", self.title(*runner, cx));
            description.push(' ');
            description.push_str(&note);
            text = text.child(div().text_color(palette.muted()).child(note));
        }
        let mut heading = div().flex().items_start().gap_3().child(text);
        if row.modified {
            let defaults = if row.defaults.is_empty() {
                "none".to_owned()
            } else {
                spelled(&row.defaults)
            };
            heading = heading.child(
                button(
                    ("shortcut-reset", position),
                    &self.shortcuts.reset[position],
                    "Reset",
                    &format!("Reset {title} to the preset's shortcuts: {defaults}"),
                    palette,
                )
                .on_click(cx.listener(move |view, _: &ClickEvent, window, cx| {
                    view.reset_shortcut(slot, window, cx);
                })),
            );
        }
        let mut bindings = div().flex().flex_wrap().items_center().gap_1();
        if row.triggers.is_empty() {
            bindings = bindings.child(
                div()
                    .px_1()
                    .text_color(palette.muted())
                    .child("No shortcut"),
            );
        }
        for (offset, trigger) in row.triggers.iter().copied().enumerate() {
            let focus = &self.shortcuts.remove[&(slot, trigger)];
            bindings = bindings.child(
                binding_chip(
                    ("shortcut-remove", position * 64 + offset),
                    focus,
                    trigger,
                    &title,
                    focus.is_focused(window),
                    palette,
                )
                .on_click(cx.listener(move |view, _: &ClickEvent, window, cx| {
                    view.remove_binding(slot, trigger, window, cx);
                })),
            );
        }
        if !row.bindable {
            let reason = "A shortcut cannot give the parameter this command needs yet.";
            description.push(' ');
            description.push_str(reason);
            bindings = bindings.child(div().px_1().text_color(palette.muted()).child(reason));
        } else {
            bindings = bindings.child(
                button(
                    ("shortcut-add", position),
                    &self.shortcuts.add[position],
                    "Add shortcut",
                    &format!("Add a shortcut to {title}"),
                    palette,
                )
                .on_click(cx.listener(move |view, _: &ClickEvent, window, cx| {
                    view.record(slot, window, cx);
                })),
            );
        }
        let mut element = div()
            .id(("shortcut", position))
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
            .recording
            .as_ref()
            .filter(|recording| recording.slot == slot)
        {
            element = element.child(match &recording.conflict {
                None => self.recorder(&title, palette, window, cx),
                Some((trigger, holders)) => {
                    self.conflict_prompt(*trigger, holders, &title, palette, cx)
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

    /// The area that listens for the new trigger.
    fn recorder(&self, title: &str, palette: Palette, window: &Window, cx: &Context<Self>) -> Div {
        let focus = &self.shortcuts.pad;
        let mut pad = div()
            .id("shortcut-recorder")
            .track_focus(focus)
            .role(Role::Group)
            .aria_label(format!("Recording a shortcut for {title}"))
            .aria_description(
                "Press a key, click or turn the wheel here. Escape cancels.".to_owned(),
            )
            .flex_1()
            .min_w_0()
            .h(px(40.0))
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
            .on_scroll(cx.listener(Self::pad_wheel))
            .child("Press a key, click or turn the wheel here… Esc cancels.");
        for pressed in [
            MouseButton::Left,
            MouseButton::Right,
            MouseButton::Middle,
            MouseButton::Navigate(NavigationDirection::Back),
            MouseButton::Navigate(NavigationDirection::Forward),
        ] {
            pad = pad
                .on_mouse_down(pressed, cx.listener(Self::pad_pressed))
                .on_mouse_up(pressed, cx.listener(Self::pad_released))
                .on_mouse_up_out(pressed, cx.listener(Self::pad_released_away));
        }
        div().flex().items_center().gap_2().child(pad).child(
            button(
                ("shortcut-cancel", 0),
                &self.shortcuts.cancel,
                "Cancel",
                "Cancel recording",
                palette,
            )
            .on_click(cx.listener(|view, _: &ClickEvent, window, cx| {
                view.cancel_recording(window, cx);
            })),
        )
    }

    /// Names the slots that hold a recorded trigger and asks what to do.
    fn conflict_prompt(
        &self,
        trigger: Trigger,
        holders: &[Slot],
        title: &str,
        palette: Palette,
        cx: &Context<Self>,
    ) -> Div {
        let names: Vec<String> = holders
            .iter()
            .map(|holder| format!("{} ({})", self.title(*holder, cx), holder.command))
            .collect();
        let message = format!("{trigger} already runs {}.", names.join(" and "));
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .id("shortcut-conflict")
                    .role(Role::Alert)
                    .aria_label(message.clone())
                    .font_weight(FontWeight::MEDIUM)
                    .child(message),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        button(
                            ("shortcut-reassign", 0),
                            &self.shortcuts.reassign,
                            &format!("Use {trigger} for {title}"),
                            &format!(
                                "Use {trigger} for {title} and remove it from {}",
                                names.join(" and ")
                            ),
                            palette,
                        )
                        .on_click(cx.listener(
                            |view, _: &ClickEvent, window, cx| {
                                view.resolve(true, window, cx);
                            },
                        )),
                    )
                    .child(
                        button(
                            ("shortcut-keep", 0),
                            &self.shortcuts.cancel,
                            "Cancel",
                            &format!("Cancel and keep {trigger} where it is"),
                            palette,
                        )
                        .on_click(cx.listener(
                            |view, _: &ClickEvent, window, cx| {
                                view.resolve(false, window, cx);
                            },
                        )),
                    ),
            )
    }
}

/// A text button with a boundary, and a ring while it has keyboard focus.
fn button(
    id: (&'static str, usize),
    focus: &FocusHandle,
    label: &str,
    name: &str,
    palette: Palette,
) -> Stateful<Div> {
    let ink = palette.ink;
    div()
        .id(id)
        .track_focus(focus)
        .role(Role::Button)
        .aria_label(SharedString::from(name.to_owned()))
        .cursor(CursorStyle::PointingHand)
        .flex_shrink_0()
        .px_2()
        .h_7()
        .flex()
        .items_center()
        .rounded_md()
        .border(px(RING))
        .border_color(palette.boundary())
        .hover(move |style| style.border_color(ink))
        .focus_visible(move |style| style.border_color(ink))
        .child(SharedString::from(label.to_owned()))
}

/// One trigger of a row, which removes itself when activated.
fn binding_chip(
    id: (&'static str, usize),
    focus: &FocusHandle,
    trigger: Trigger,
    title: &str,
    focused: bool,
    palette: Palette,
) -> Stateful<Div> {
    let ink = palette.ink;
    div()
        .id(id)
        .track_focus(focus)
        .role(Role::Button)
        .aria_label(format!("Remove {trigger} from {title}"))
        .cursor(CursorStyle::PointingHand)
        .p(px(1.0))
        .rounded_lg()
        .border(px(RING))
        .border_color(if focused { ink } else { transparent_black() })
        .child(
            div()
                .h(px(28.0))
                .px_2()
                .flex()
                .items_center()
                .gap_2()
                .rounded_md()
                .border_1()
                .border_color(palette.boundary())
                .hover(move |style| style.border_color(ink.opacity(alpha::HOVER_BORDER)))
                .font_weight(FontWeight::MEDIUM)
                .child(trigger.to_string())
                .child(div().text_color(palette.muted()).child("×")),
        )
}

fn spelled(triggers: &[Trigger]) -> String {
    triggers
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}
