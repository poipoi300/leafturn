//! The Tap Zones sub-tab: the editable tap-zone grid with a live preview, and
//! each command slot's tap zones with removal, conflict resolution and reset.
//! Changes land in `[TapGrid]` and `[TapZones]` of `keymap.toml`.

pub(super) mod grid;

use std::collections::HashMap;

use gpui_kit::{
    App, ClickEvent, Context, Div, FocusHandle, FontWeight, InteractiveElement as _, KeyDownEvent,
    ParentElement as _, Role, Stateful, StatefulInteractiveElement as _, Styled as _, Window, div,
    px,
};
use lt_input::{EditError, Proposal, Resolution, Slot, TapBinding, TapZone};

use grid::GridControls;

use super::{
    LEAD, Palette, RING, SettingsWindow, button, conflict_card, indicator, plain_button,
    removable_chip, reveal, spelled_with,
};

/// The page's focusable controls and the zone being chosen.
pub(in super::super) struct State {
    pub(in super::super) grid: GridControls,
    /// One per slot, in roster order.
    pub(in super::super) add: Vec<FocusHandle>,
    pub(in super::super) reset: Vec<FocusHandle>,
    pub(in super::super) remove: HashMap<(Slot, TapZone), FocusHandle>,
    pub(in super::super) reset_all: FocusHandle,
    /// One button per zone, in [`TapZone::ALL`] order.
    pub(in super::super) zones: [FocusHandle; TapZone::ALL.len()],
    pub(in super::super) reassign: FocusHandle,
    pub(in super::super) cancel: FocusHandle,
    /// Whether the preview shows a right-to-left book.
    pub(in super::super) rtl_preview: bool,
    recording: Option<Recording>,
}

/// A zone being chosen for one slot.
struct Recording {
    slot: Slot,
    /// A chosen zone that other slots hold, waiting for the user.
    conflict: Option<(TapZone, Vec<Slot>)>,
}

impl State {
    pub(in super::super) fn new(slots: &[Slot], cx: &mut Context<SettingsWindow>) -> Self {
        let stop = || cx.focus_handle().tab_stop(true);
        Self {
            grid: GridControls {
                column: stop(),
                row: stop(),
                left: stop(),
                right: stop(),
                top: stop(),
                bottom: stop(),
                mirror: stop(),
                center: stop(),
                reset: stop(),
                ltr: stop(),
                rtl: stop(),
            },
            add: slots.iter().map(|_| stop()).collect(),
            reset: slots.iter().map(|_| stop()).collect(),
            remove: HashMap::new(),
            reset_all: stop(),
            zones: std::array::from_fn(|_| stop()),
            reassign: stop(),
            cancel: stop(),
            rtl_preview: false,
            recording: None,
        }
    }

    pub(in super::super) fn drop_recording(&mut self) {
        self.recording = None;
    }

    /// The slot a zone is being chosen for, if any.
    pub(in super::super) fn recording(&self) -> Option<Slot> {
        self.recording.as_ref().map(|recording| recording.slot)
    }
}

fn zone_label(zone: TapZone) -> &'static str {
    match zone {
        TapZone::L1 => "L1",
        TapZone::L2 => "L2",
        TapZone::R1 => "R1",
        TapZone::R2 => "R2",
        TapZone::Center => "Center",
    }
}

impl SettingsWindow {
    /// The rows the search shows.
    pub(in super::super) fn visible_taps(&self, cx: &App) -> Vec<TapBinding> {
        self.model.read(cx).shortcuts().find_taps(&self.query)
    }

    fn tap_title(&self, slot: Slot, cx: &App) -> String {
        self.model.read(cx).shortcuts().tap_binding(slot).title()
    }

    /// The conflict waiting for a choice: the zone and the slots that hold it.
    #[must_use]
    pub fn tap_conflict(&self) -> Option<(TapZone, Vec<Slot>)> {
        self.shortcuts
            .taps
            .recording
            .as_ref()
            .and_then(|recording| recording.conflict.clone())
    }

    pub(in super::super) fn reveal_tap_focus(&self, window: &Window, cx: &App) {
        let state = &self.shortcuts;
        // The grid card is the panel's first child.
        if state.taps.grid.any_focused(window) {
            self.scroll.scroll_to_item(LEAD);
            return;
        }
        let recording = state.taps.recording();
        let in_recorder = self.in_tap_recorder(window);
        let focused = self.visible_taps(cx).iter().position(|row| {
            let at = state.position(row.slot);
            state.taps.add[at].is_focused(window)
                || state.taps.reset[at].is_focused(window)
                || (in_recorder && recording == Some(row.slot))
                || row.zones.iter().any(|zone| {
                    state
                        .taps
                        .remove
                        .get(&(row.slot, *zone))
                        .is_some_and(|handle| handle.is_focused(window))
                })
        });
        if let Some(row) = focused {
            // The grid card comes first.
            self.scroll.scroll_to_item(LEAD + 1 + row);
        }
    }

    /// Whether the keyboard is in the open zone chooser or its conflict prompt.
    fn in_tap_recorder(&self, window: &Window) -> bool {
        let state = &self.shortcuts.taps;
        state.recording.is_some()
            && (state.cancel.is_focused(window)
                || state.reassign.is_focused(window)
                || state.zones.iter().any(|zone| zone.is_focused(window)))
    }

    pub(in super::super) fn go_to_found_tap(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let first = self
            .visible_taps(cx)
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
            &self.shortcuts.taps.add[self.shortcuts.position(first)],
            window,
            cx,
        );
        self.scroll.scroll_to_item(LEAD + 1 + rank);
        cx.notify();
    }

    // The grid.

    // The zones of each command.

    /// Starts choosing a zone for `slot`.
    pub fn record_tap(&mut self, slot: Slot, window: &mut Window, cx: &mut Context<Self>) {
        self.shortcuts.taps.recording = Some(Recording {
            slot,
            conflict: None,
        });
        self.shortcuts.notice = None;
        self.error = None;
        self.shortcuts
            .reveal
            .focus(&self.shortcuts.taps.zones[0], window, cx);
        if let Some(rank) = self
            .visible_taps(cx)
            .iter()
            .position(|row| row.slot == slot)
        {
            // The grid card comes first.
            self.scroll.scroll_to_item(LEAD + 1 + rank);
        }
        cx.notify();
    }

    /// Stops choosing without changing anything.
    pub fn cancel_tap_recording(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(recording) = self.shortcuts.taps.recording.take() else {
            return;
        };
        self.error = None;
        self.shortcuts.notice = Some(format!(
            "Nothing changed for {}.",
            self.tap_title(recording.slot, cx)
        ));
        self.finish_tap(recording.slot, window, cx);
    }

    /// Escape while a zone is being chosen. Returns whether it was used.
    pub(in super::super) fn record_tap_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.shortcuts.taps.recording.is_none() {
            return false;
        }
        let escape = event.keystroke.key == "escape" && !event.keystroke.modifiers.modified();
        // Only the chooser and its prompt take Escape: in the search, or
        // anywhere else, it means what it always does.
        if !escape || !self.in_tap_recorder(window) {
            return false;
        }
        self.cancel_tap_recording(window, cx);
        true
    }

    /// Chooses `zone` for the slot being recorded: binds it, or holds it for
    /// a choice when other slots have it.
    pub fn choose_tap_zone(&mut self, zone: TapZone, window: &mut Window, cx: &mut Context<Self>) {
        let Some(recording) = self
            .shortcuts
            .taps
            .recording
            .as_ref()
            .filter(|recording| recording.conflict.is_none())
        else {
            return;
        };
        let slot = recording.slot;
        let title = self.tap_title(slot, cx);
        self.error = None;
        match self.model.read(cx).shortcuts().propose_tap(slot, zone) {
            Proposal::Taken(holders) => {
                if let Some(recording) = &mut self.shortcuts.taps.recording {
                    recording.conflict = Some((zone, holders));
                }
                self.shortcuts
                    .reveal
                    .focus(&self.shortcuts.taps.reassign, window, cx);
                cx.notify();
            }
            Proposal::Unchanged => {
                self.shortcuts.taps.recording = None;
                self.shortcuts.notice = Some(format!("{zone} already runs {title}."));
                self.finish_tap(slot, window, cx);
            }
            Proposal::Free => {
                self.shortcuts.taps.recording = None;
                if self.apply(&title, cx, |editor| {
                    editor.bind_tap(slot, zone, Resolution::Refuse)
                }) {
                    self.shortcuts.notice = Some(format!("{zone} now runs {title}."));
                }
                self.finish_tap(slot, window, cx);
            }
        }
    }

    /// Settles a conflict: `reassign` takes the zone from the slots that
    /// hold it; otherwise nothing changes.
    pub fn resolve_tap(&mut self, reassign: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !reassign {
            self.cancel_tap_recording(window, cx);
            return;
        }
        let Some(Recording {
            slot,
            conflict: Some((zone, holders)),
        }) = self.shortcuts.taps.recording.take()
        else {
            return;
        };
        let title = self.tap_title(slot, cx);
        let others: Vec<String> = holders
            .iter()
            .map(|holder| self.tap_title(*holder, cx))
            .collect();
        if self.apply(&title, cx, |editor| {
            editor.bind_tap(slot, zone, Resolution::Reassign)
        }) {
            self.shortcuts.notice = Some(format!(
                "{zone} now runs {title} and no longer runs {}.",
                others.join(", ")
            ));
        }
        self.finish_tap(slot, window, cx);
    }

    /// Removes one zone from a slot.
    pub fn remove_tap(
        &mut self,
        slot: Slot,
        zone: TapZone,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let title = self.tap_title(slot, cx);
        if self.apply(&title, cx, |editor| {
            editor.unbind_tap(slot, zone).map_err(EditError::from)
        }) {
            self.shortcuts.notice = Some(format!("{zone} no longer runs {title}."));
        }
        self.finish_tap(slot, window, cx);
    }

    /// Returns a slot to the preset's tap zones.
    pub fn reset_tap(&mut self, slot: Slot, window: &mut Window, cx: &mut Context<Self>) {
        let title = self.tap_title(slot, cx);
        if self.apply(&title, cx, |editor| {
            editor.reset_taps(slot).map_err(EditError::from)
        }) {
            self.shortcuts.notice = Some(format!("{title} has the preset's tap zones again."));
        }
        self.finish_tap(slot, window, cx);
    }

    /// Returns every slot's tap zones to the preset, leaving shortcuts, drag
    /// actions, gestures and the tap-zone grid as they are.
    pub fn reset_all_tap_zones(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.shortcuts.taps.recording = None;
        if self.apply("Tap zones", cx, |editor| {
            editor.reset_all_taps().map_err(EditError::from)
        }) {
            self.shortcuts.notice = Some("Every tap zone follows the preset again.".into());
        }
        self.go_to_found_tap(window, cx);
    }

    /// Returns the keyboard to the row's Add button, or to the first row the
    /// search still shows.
    fn finish_tap(&mut self, slot: Slot, window: &mut Window, cx: &mut Context<Self>) {
        self.shortcuts.taps.drop_recording();
        if !self
            .visible_taps(cx)
            .iter()
            .any(|row| row.slot == slot && row.bindable)
        {
            self.go_to_found_tap(window, cx);
            return;
        }
        self.shortcuts.reveal.focus(
            &self.shortcuts.taps.add[self.shortcuts.position(slot)],
            window,
            cx,
        );
        cx.notify();
    }

    // Drawing.

    pub(in super::super) fn taps_page(
        &mut self,
        palette: Palette,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let rows = self.visible_taps(cx);
        for row in &rows {
            for zone in &row.zones {
                self.shortcuts
                    .taps
                    .remove
                    .entry((row.slot, *zone))
                    .or_insert_with(|| cx.focus_handle().tab_stop(true));
            }
        }
        let reset_all = self.model.read(cx).shortcuts().has_tap_changes().then(|| {
            plain_button(
                ("tap-reset-all", 0),
                &self.shortcuts.taps.reset_all,
                "Reset all",
                "Reset all tap zones to the preset",
                palette,
            )
            .on_click(cx.listener(|view, _: &ClickEvent, window, cx| {
                view.reset_all_tap_zones(window, cx);
            }))
        });
        let mut panel = self
            .shortcuts_frame(
                "Where on the page a tap lands, and what each zone does. Search by command \
                 or zone, such as TouchL1 or Center.",
                reset_all,
                palette,
                window,
                cx,
            )
            .child(self.tap_grid_card(palette, window, cx));
        if rows.is_empty() {
            panel = panel.child(
                div()
                    .px_3()
                    .text_color(palette.muted())
                    .child(format!("No tap zone matches “{}”.", self.query)),
            );
        }
        for (rank, row) in rows.iter().enumerate() {
            let highlighted = rank == 0 && !self.query.is_empty();
            panel = panel.child(self.tap_row(row, highlighted, palette, window, cx));
        }
        panel.page()
    }

    pub(in super::super) fn tap_row(
        &self,
        row: &TapBinding,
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
        for (zone, runner) in &row.shadowed {
            let note = format!("{zone} runs {} instead.", self.tap_title(*runner, cx));
            description.push(' ');
            description.push_str(&note);
            text = text.child(div().text_color(palette.muted()).child(note));
        }
        let mut heading = div().flex().items_start().gap_3().child(text);
        if row.modified {
            let defaults = if row.defaults.is_empty() {
                "none".to_owned()
            } else {
                spelled_with(&row.defaults, |zone| zone.to_string())
            };
            heading = heading.child(
                button(
                    &self.shortcuts.reveal,
                    ("tap-reset", at),
                    &self.shortcuts.taps.reset[at],
                    "Reset",
                    &format!("Reset {title} to the preset's tap zones: {defaults}"),
                    palette,
                )
                .on_click(cx.listener(move |view, _: &ClickEvent, window, cx| {
                    view.reset_tap(slot, window, cx);
                })),
            );
        }
        let mut bindings = div().flex().flex_wrap().items_center().gap_1();
        if row.zones.is_empty() {
            bindings = bindings.child(
                div()
                    .px_1()
                    .text_color(palette.muted())
                    .child("No tap zone"),
            );
        }
        for (offset, zone) in row.zones.iter().copied().enumerate() {
            let focus = &self.shortcuts.taps.remove[&(slot, zone)];
            bindings = bindings.child(
                removable_chip(
                    &self.shortcuts.reveal,
                    ("tap-remove", at * 64 + offset),
                    focus,
                    zone.to_string(),
                    format!("Remove {zone} ({}) from {title}", zone.place()),
                    focus.is_focused(window),
                    palette,
                )
                .on_click(cx.listener(move |view, _: &ClickEvent, window, cx| {
                    view.remove_tap(slot, zone, window, cx);
                })),
            );
        }
        if row.bindable {
            bindings = bindings.child(
                button(
                    &self.shortcuts.reveal,
                    ("tap-add", at),
                    &self.shortcuts.taps.add[at],
                    "Add tap zone",
                    &format!("Add a tap zone to {title}"),
                    palette,
                )
                .on_click(cx.listener(move |view, _: &ClickEvent, window, cx| {
                    view.record_tap(slot, window, cx);
                })),
            );
        } else {
            let reason = "A tap zone cannot give the parameter this command needs yet.";
            description.push(' ');
            description.push_str(reason);
            bindings = bindings.child(div().px_1().text_color(palette.muted()).child(reason));
        }
        let mut element = div()
            .id(("tap", at))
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
            .taps
            .recording
            .as_ref()
            .filter(|recording| recording.slot == slot)
        {
            element = element.child(match &recording.conflict {
                None => self.zone_chooser(&title, palette, cx),
                Some((zone, holders)) => {
                    self.tap_conflict_prompt(*zone, holders, &title, palette, cx)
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

    /// One button per zone, to choose the zone to add.
    fn zone_chooser(&self, title: &str, palette: Palette, cx: &Context<Self>) -> Div {
        let mut chooser = div()
            .id("tap-zone-chooser")
            .role(Role::Group)
            .aria_label(format!("Choose a tap zone for {title}"))
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .child(div().text_color(palette.muted()).child("Tap zone:"));
        for (position, zone) in TapZone::ALL.into_iter().enumerate() {
            chooser = chooser.child(
                button(
                    &self.shortcuts.reveal,
                    ("tap-zone", position),
                    &self.shortcuts.taps.zones[position],
                    zone_label(zone),
                    &format!("Use {zone} ({}) for {title}", zone.place()),
                    palette,
                )
                .on_click(cx.listener(move |view, _: &ClickEvent, window, cx| {
                    view.choose_tap_zone(zone, window, cx);
                })),
            );
        }
        div().child(
            chooser.child(
                button(
                    &self.shortcuts.reveal,
                    ("tap-cancel", 0),
                    &self.shortcuts.taps.cancel,
                    "Cancel",
                    "Cancel choosing a tap zone",
                    palette,
                )
                .on_click(cx.listener(|view, _: &ClickEvent, window, cx| {
                    view.cancel_tap_recording(window, cx);
                })),
            ),
        )
    }

    /// Names the slots that hold a chosen zone and asks what to do.
    fn tap_conflict_prompt(
        &self,
        zone: TapZone,
        holders: &[Slot],
        title: &str,
        palette: Palette,
        cx: &Context<Self>,
    ) -> Div {
        let names: Vec<String> = holders
            .iter()
            .map(|holder| format!("{} ({})", self.tap_title(*holder, cx), holder.command))
            .collect();
        conflict_card(
            &self.shortcuts.reveal,
            "tap-conflict",
            format!("{zone} already runs {}.", names.join(" and ")),
            &format!("Use {zone} for {title}"),
            &format!(
                "Use {zone} for {title} and remove it from {}",
                names.join(" and ")
            ),
            &self.shortcuts.taps.reassign,
            &self.shortcuts.taps.cancel,
            palette,
            cx,
            |view, window, cx| view.resolve_tap(true, window, cx),
            |view, window, cx| view.resolve_tap(false, window, cx),
        )
    }
}
