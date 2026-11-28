//! The Drag Actions sub-tab: NeeView's thirteen drag actions with the mouse
//! buttons and modifiers that start each, recording, clearing, conflict
//! resolution and reset. Changes land in `[DragActions]` of `keymap.toml`.

use gpui_kit::{
    ClickEvent, Context, Div, FocusHandle, FontWeight, InteractiveElement as _, MouseButton,
    MouseDownEvent, MouseUpEvent, NavigationDirection, ParentElement as _, Role, SharedString,
    Stateful, StatefulInteractiveElement as _, Styled as _, Window, div, px,
};
use lt_input::{
    Buttons, DragActionId, DragBinding, DragKey, DragProposal, EditError, Resolution,
    editor::drag_title,
};

use super::{LEAD, Palette, RING, SettingsWindow, button, conflict_card, indicator, plain_button};
use crate::reader::input::{button as mouse_button, modifiers};

/// The page's focusable controls and the drag key being recorded.
pub(in super::super) struct State {
    /// One per action, in [`DragActionId::ALL`] order.
    pub(in super::super) record: Vec<FocusHandle>,
    pub(in super::super) clear: Vec<FocusHandle>,
    pub(in super::super) reset: Vec<FocusHandle>,
    pub(in super::super) reset_all: FocusHandle,
    pub(in super::super) pad: FocusHandle,
    pub(in super::super) reassign: FocusHandle,
    pub(in super::super) cancel: FocusHandle,
    recording: Option<Recording>,
}

/// A drag key being recorded for one action.
struct Recording {
    action: DragActionId,
    /// The widest chord held at once so far, with the modifiers held as its
    /// last button went down: what commits.
    captured: DragKey,
    /// The buttons still down. The key commits when the last one comes up.
    down: Buttons,
    /// A recorded key that other actions hold, waiting for the user.
    conflict: Option<(DragKey, Vec<DragActionId>)>,
}

impl State {
    pub(in super::super) fn new(cx: &mut Context<SettingsWindow>) -> Self {
        let each = |cx: &mut Context<SettingsWindow>| {
            DragActionId::ALL
                .iter()
                .map(|_| cx.focus_handle().tab_stop(true))
                .collect::<Vec<_>>()
        };
        let (record, clear, reset) = (each(cx), each(cx), each(cx));
        let stop = || cx.focus_handle().tab_stop(true);
        Self {
            record,
            clear,
            reset,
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

    /// The action being recorded for, if any.
    pub(in super::super) fn recording(&self) -> Option<DragActionId> {
        self.recording.as_ref().map(|recording| recording.action)
    }
}

fn position(action: DragActionId) -> usize {
    DragActionId::ALL
        .iter()
        .position(|candidate| *candidate == action)
        .expect("every action is listed")
}

fn key_text(key: DragKey) -> String {
    if key.is_valid() {
        key.to_string()
    } else {
        "Unbound".into()
    }
}

impl SettingsWindow {
    /// The rows the search shows.
    pub(in super::super) fn visible_drags(&self, cx: &gpui_kit::App) -> Vec<DragBinding> {
        self.model
            .read(cx)
            .shortcuts()
            .find_drag_actions(&self.query)
    }

    /// The conflict waiting for a choice: the key and the actions that hold it.
    #[must_use]
    pub fn drag_conflict(&self) -> Option<(DragKey, Vec<DragActionId>)> {
        self.shortcuts
            .drags
            .recording
            .as_ref()
            .and_then(|recording| recording.conflict.clone())
    }

    pub(in super::super) fn reveal_drag_focus(&self, window: &Window, cx: &gpui_kit::App) {
        let state = &self.shortcuts.drags;
        let recording = state.recording();
        let in_recorder = self.in_drag_recorder(window);
        let focused = self.visible_drags(cx).iter().position(|row| {
            let at = position(row.action);
            state.record[at].is_focused(window)
                || state.clear[at].is_focused(window)
                || state.reset[at].is_focused(window)
                || (in_recorder && recording == Some(row.action))
        });
        if let Some(row) = focused {
            self.scroll.scroll_to_item(LEAD + row);
        }
    }

    /// Whether the keyboard is in the open recorder or its conflict prompt.
    fn in_drag_recorder(&self, window: &Window) -> bool {
        let state = &self.shortcuts.drags;
        state.recording.is_some()
            && (state.pad.is_focused(window)
                || state.reassign.is_focused(window)
                || state.cancel.is_focused(window))
    }

    pub(in super::super) fn go_to_found_drag(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(first) = self.visible_drags(cx).first().map(|row| row.action) else {
            self.focus_sub_tab(window, cx);
            cx.notify();
            return;
        };
        self.shortcuts
            .reveal
            .focus(&self.shortcuts.drags.record[position(first)], window, cx);
        self.scroll.scroll_to_item(LEAD);
        cx.notify();
    }

    /// Starts recording a drag key for `action`.
    pub fn record_drag(
        &mut self,
        action: DragActionId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.shortcuts.drags.recording = Some(Recording {
            action,
            captured: DragKey::NONE,
            down: Buttons::NONE,
            conflict: None,
        });
        self.shortcuts.notice = None;
        self.error = None;
        self.shortcuts
            .reveal
            .focus(&self.shortcuts.drags.pad, window, cx);
        if let Some(rank) = self
            .visible_drags(cx)
            .iter()
            .position(|row| row.action == action)
        {
            self.scroll.scroll_to_item(LEAD + rank);
        }
        cx.notify();
    }

    /// Stops recording without changing anything.
    pub fn cancel_drag_recording(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(recording) = self.shortcuts.drags.recording.take() else {
            return;
        };
        self.error = None;
        self.shortcuts.notice = Some(format!(
            "Nothing changed for {}.",
            drag_title(recording.action)
        ));
        self.finish_drag(recording.action, window, cx);
    }

    /// The recording still takes buttons: not while a conflict waits.
    fn dragging(&mut self) -> Option<&mut Recording> {
        self.shortcuts
            .drags
            .recording
            .as_mut()
            .filter(|recording| recording.conflict.is_none())
    }

    /// A key while a drag key is recorded. Escape cancels. Returns whether it
    /// was used.
    pub(in super::super) fn record_drag_key(
        &mut self,
        event: &gpui_kit::KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.shortcuts.drags.recording.is_none() {
            return false;
        }
        let escape = event.keystroke.key == "escape" && !event.keystroke.modifiers.modified();
        // Only the recorder and its prompt take Escape: in the search, or
        // anywhere else, it means what it always does.
        if !escape || !self.in_drag_recorder(window) {
            return false;
        }
        self.cancel_drag_recording(window, cx);
        true
    }

    pub(in super::super) fn drag_pad_pressed(
        &mut self,
        event: &MouseDownEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(pressed) = mouse_button(event.button) else {
            return;
        };
        let held = modifiers(event.modifiers);
        let Some(recording) = self.dragging() else {
            return;
        };
        recording.down.insert(pressed);
        // Only what was held together counts: the widest chord so far, with
        // the modifiers of the press that completed it.
        if recording.down.iter().count() >= recording.captured.buttons.iter().count() {
            recording.captured = DragKey::of(held, recording.down);
        }
        cx.stop_propagation();
        cx.notify();
    }

    /// A button came up, on the pad or away from it. The key commits once
    /// the last button is up.
    pub(in super::super) fn drag_pad_released(
        &mut self,
        event: &MouseUpEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(released) = mouse_button(event.button) else {
            return;
        };
        let Some(recording) = self.dragging() else {
            return;
        };
        // A button this recording never saw go down is somebody else's
        // click, such as one on Cancel: it goes on to them.
        if !recording.down.contains(released) {
            return;
        }
        cx.stop_propagation();
        recording.down.remove(released);
        if recording.down.is_empty() && recording.captured.is_valid() {
            let key = recording.captured;
            self.drag_recorded(key, window, cx);
        } else {
            cx.notify();
        }
    }

    /// Binds a recorded key, or holds it for a choice when other actions have it.
    fn drag_recorded(&mut self, key: DragKey, window: &mut Window, cx: &mut Context<Self>) {
        let Some(recording) = self.dragging() else {
            return;
        };
        let action = recording.action;
        self.error = None;
        let proposal = self.model.read(cx).shortcuts().propose_drag(action, key);
        let title = drag_title(action);
        match proposal {
            DragProposal::Taken(holders) => {
                if let Some(recording) = &mut self.shortcuts.drags.recording {
                    recording.conflict = Some((key, holders));
                }
                self.shortcuts
                    .reveal
                    .focus(&self.shortcuts.drags.reassign, window, cx);
                cx.notify();
            }
            DragProposal::Unchanged => {
                self.shortcuts.drags.recording = None;
                self.shortcuts.notice = Some(format!("{key} already starts {title}."));
                self.finish_drag(action, window, cx);
            }
            DragProposal::Free => {
                self.shortcuts.drags.recording = None;
                if self.apply(title, cx, |editor| {
                    editor.bind_drag(action, key, Resolution::Refuse)
                }) {
                    self.shortcuts.notice = Some(format!("{key} now starts {title}."));
                }
                self.finish_drag(action, window, cx);
            }
        }
    }

    /// Settles a conflict: `reassign` takes the key from the actions that
    /// hold it; otherwise nothing changes.
    pub fn resolve_drag(&mut self, reassign: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !reassign {
            self.cancel_drag_recording(window, cx);
            return;
        }
        let Some(Recording {
            action,
            conflict: Some((key, holders)),
            ..
        }) = self.shortcuts.drags.recording.take()
        else {
            return;
        };
        let title = drag_title(action);
        if self.apply(title, cx, |editor| {
            editor.bind_drag(action, key, Resolution::Reassign)
        }) {
            let others: Vec<&str> = holders.iter().map(|holder| drag_title(*holder)).collect();
            self.shortcuts.notice = Some(format!(
                "{key} now starts {title} and no longer starts {}.",
                others.join(", ")
            ));
        }
        self.finish_drag(action, window, cx);
    }

    /// Unbinds `action`.
    pub fn clear_drag(
        &mut self,
        action: DragActionId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let title = drag_title(action);
        if self.apply(title, cx, |editor| {
            editor.clear_drag(action).map_err(EditError::from)
        }) {
            self.shortcuts.notice = Some(format!("{title} has no drag key."));
        }
        self.finish_drag(action, window, cx);
    }

    /// Returns `action` to NeeView's drag key.
    pub fn reset_drag(
        &mut self,
        action: DragActionId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let title = drag_title(action);
        if self.apply(title, cx, |editor| {
            editor.reset_drag(action).map_err(EditError::from)
        }) {
            let default = action.default_key();
            self.shortcuts.notice = Some(format!(
                "{title} starts with {} again.",
                if default.is_valid() {
                    default.to_string()
                } else {
                    "no drag key".into()
                }
            ));
        }
        self.finish_drag(action, window, cx);
    }

    /// Returns every drag action to NeeView's keys, leaving shortcuts,
    /// gestures, tap zones and the tap-zone grid as they are.
    pub fn reset_all_drag_actions(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.shortcuts.drags.recording = None;
        if self.apply("Drag actions", cx, |editor| {
            editor.reset_all_drags().map_err(EditError::from)
        }) {
            self.shortcuts.notice = Some("Every drag action has NeeView's key again.".into());
        }
        self.go_to_found_drag(window, cx);
    }

    /// Returns the keyboard to the row's Record button, or to the first row
    /// the search still shows.
    fn finish_drag(&mut self, action: DragActionId, window: &mut Window, cx: &mut Context<Self>) {
        self.shortcuts.drags.drop_recording();
        if !self
            .visible_drags(cx)
            .iter()
            .any(|row| row.action == action)
        {
            self.go_to_found_drag(window, cx);
            return;
        }
        self.shortcuts
            .reveal
            .focus(&self.shortcuts.drags.record[position(action)], window, cx);
        cx.notify();
    }

    pub(in super::super) fn drags_page(
        &mut self,
        palette: Palette,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let rows = self.visible_drags(cx);
        let reset_all = self.model.read(cx).shortcuts().has_drag_changes().then(|| {
            plain_button(
                ("drag-reset-all", 0),
                &self.shortcuts.drags.reset_all,
                "Reset all",
                "Reset all drag actions to NeeView's keys",
                palette,
            )
            .on_click(cx.listener(|view, _: &ClickEvent, window, cx| {
                view.reset_all_drag_actions(window, cx);
            }))
        });
        let mut panel = self.shortcuts_frame(
            "Which mouse buttons, with which modifier keys, start each drag. Search by \
             action, category or key, such as Scale or Ctrl+LeftButton.",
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
                    .child(format!("No drag action matches “{}”.", self.query)),
            );
        }
        for (rank, row) in rows.iter().enumerate() {
            let highlighted = rank == 0 && !self.query.is_empty();
            panel = panel.child(self.drag_row(row, highlighted, palette, window, cx));
        }
        panel.page()
    }

    pub(in super::super) fn drag_row(
        &self,
        row: &DragBinding,
        highlighted: bool,
        palette: Palette,
        window: &Window,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let action = row.action;
        let at = position(action);
        let title = row.title();
        let state = if row.changed { "changed" } else { "default" };
        let key = key_text(row.key);
        let mut description = format!("{}, {}, {key}, {state}.", action.name(), row.category());
        let mut text = div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(2.0))
            .child(
                div()
                    .text_size(px(14.0))
                    .font_weight(FontWeight::MEDIUM)
                    .child(title),
            )
            .child(
                div()
                    .text_size(px(12.0))
                    .text_color(palette.muted())
                    .child(format!(
                        "{} · {} · {}",
                        action.name(),
                        row.category(),
                        if row.changed {
                            "Changed from the default"
                        } else {
                            "Default"
                        }
                    )),
            );
        if !row.conflicts.is_empty() {
            let others: Vec<&str> = row
                .conflicts
                .iter()
                .map(|other| drag_title(*other))
                .collect();
            let note = format!("{key} also starts {}.", others.join(" and "));
            description.push(' ');
            description.push_str(&note);
            text = text.child(div().text_color(palette.muted()).child(note));
        }
        let mut heading = div().flex().items_start().gap_3().child(text);
        if row.changed {
            let default = if row.default.is_valid() {
                row.default.to_string()
            } else {
                "no drag key".into()
            };
            heading = heading.child(
                button(
                    &self.shortcuts.reveal,
                    ("drag-reset", at),
                    &self.shortcuts.drags.reset[at],
                    "Reset",
                    &format!("Reset {title} to NeeView's drag key: {default}"),
                    palette,
                )
                .on_click(cx.listener(move |view, _: &ClickEvent, window, cx| {
                    view.reset_drag(action, window, cx);
                })),
            );
        }
        let ink = palette.ink;
        let mut bindings = div().flex().flex_wrap().items_center().gap_2().child(
            div()
                .id(("drag-key", at))
                .role(Role::Status)
                .aria_label(format!("{title} starts with {key}"))
                .h(px(28.0))
                .px_2()
                .flex()
                .items_center()
                .rounded_md()
                .border_1()
                .border_color(palette.boundary())
                .font_weight(FontWeight::MEDIUM)
                .text_color(if row.key.is_valid() {
                    ink
                } else {
                    palette.muted()
                })
                .child(key),
        );
        bindings = bindings.child(
            button(
                &self.shortcuts.reveal,
                ("drag-record", at),
                &self.shortcuts.drags.record[at],
                "Record drag key",
                &format!("Record a drag key for {title}"),
                palette,
            )
            .on_click(cx.listener(move |view, _: &ClickEvent, window, cx| {
                view.record_drag(action, window, cx);
            })),
        );
        if row.key.is_valid() {
            bindings = bindings.child(
                button(
                    &self.shortcuts.reveal,
                    ("drag-clear", at),
                    &self.shortcuts.drags.clear[at],
                    "Clear",
                    &format!("Clear the drag key of {title}"),
                    palette,
                )
                .on_click(cx.listener(move |view, _: &ClickEvent, window, cx| {
                    view.clear_drag(action, window, cx);
                })),
            );
        }
        let mut element = div()
            .id(("drag-action", at))
            .role(Role::Group)
            .aria_label(title)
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
            .drags
            .recording
            .as_ref()
            .filter(|recording| recording.action == action)
        {
            element = element.child(match &recording.conflict {
                None => self.drag_recorder(recording, title, palette, window, cx),
                Some((key, holders)) => {
                    self.drag_conflict_prompt(*key, holders, title, palette, cx)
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

    /// The area that listens for the buttons of the new drag key.
    fn drag_recorder(
        &self,
        recording: &Recording,
        title: &str,
        palette: Palette,
        window: &Window,
        cx: &Context<Self>,
    ) -> Div {
        let focus = &self.shortcuts.drags.pad;
        let held = if recording.captured.is_valid() {
            format!("{}… release to finish.", recording.captured)
        } else {
            "Press mouse buttons here, with any modifier keys held… Esc cancels.".to_owned()
        };
        let mut pad = div()
            .id("drag-recorder")
            .track_focus(focus)
            .role(Role::Group)
            .aria_label(format!("Recording a drag key for {title}"))
            .aria_description(
                "Press one or more mouse buttons here with any modifier keys held, then release. \
                 Escape cancels."
                    .to_owned(),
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
            .child(SharedString::from(held))
            .child(self.shortcuts.reveal.probe(focus, px(RING)));
        for pressed in [
            MouseButton::Left,
            MouseButton::Right,
            MouseButton::Middle,
            MouseButton::Navigate(NavigationDirection::Back),
            MouseButton::Navigate(NavigationDirection::Forward),
        ] {
            pad = pad
                .on_mouse_down(pressed, cx.listener(Self::drag_pad_pressed))
                .on_mouse_up(pressed, cx.listener(Self::drag_pad_released))
                .on_mouse_up_out(pressed, cx.listener(Self::drag_pad_released));
        }
        let row = div().id("drag-recorder-row").flex().items_center().gap_2();
        #[cfg(test)]
        let row = row.track_scroll(&self.recorder_parts);
        div().child(
            row.child(pad).child(
                button(
                    &self.shortcuts.reveal,
                    ("drag-cancel", 0),
                    &self.shortcuts.drags.cancel,
                    "Cancel",
                    "Cancel recording",
                    palette,
                )
                .on_click(cx.listener(|view, _: &ClickEvent, window, cx| {
                    view.cancel_drag_recording(window, cx);
                })),
            ),
        )
    }

    /// Names the actions that hold a recorded key and asks what to do.
    fn drag_conflict_prompt(
        &self,
        key: DragKey,
        holders: &[DragActionId],
        title: &str,
        palette: Palette,
        cx: &Context<Self>,
    ) -> Div {
        let names: Vec<String> = holders
            .iter()
            .map(|holder| format!("{} ({})", drag_title(*holder), holder.name()))
            .collect();
        conflict_card(
            &self.shortcuts.reveal,
            "drag-conflict",
            format!("{key} already starts {}.", names.join(" and ")),
            &format!("Use {key} for {title}"),
            &format!(
                "Use {key} for {title} and remove it from {}",
                names.join(" and ")
            ),
            &self.shortcuts.drags.reassign,
            &self.shortcuts.drags.cancel,
            palette,
            cx,
            |view, window, cx| view.resolve_drag(true, window, cx),
            |view, window, cx| view.resolve_drag(false, window, cx),
        )
    }
}
