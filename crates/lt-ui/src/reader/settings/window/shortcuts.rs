//! The Shortcuts page. Four sub-tabs edit what `keymap.toml` holds: Keys &
//! Clicks lists every command's slots with their effective triggers; Drag
//! Actions, Mouse Gestures and Tap Zones edit the other three sections and the
//! tap-zone grid. Each filters by the window's search, records, removes,
//! resolves conflicts and resets. Every accepted change goes through the
//! settings model, which saves `keymap.toml` and rebuilds every reader's
//! keymap.

mod drags;
mod gestures;
pub(in super::super) mod reveal;
mod taps;

#[cfg(test)]
pub(super) use gestures::PAD_DESCRIPTION;
#[cfg(test)]
pub(super) use taps::grid::{
    Edge, ZONE_ALTERNATE_FILL, ZONE_FILL, preview_caption, preview_description, preview_fills,
    preview_zones,
};

use std::{collections::HashMap, time::Duration};

use gpui_kit::{
    App, ClickEvent, Context, CursorStyle, Div, FocusHandle, FontWeight, InteractiveElement as _,
    KeyDownEvent, MouseButton, MouseDownEvent, MouseUpEvent, NavigationDirection,
    ParentElement as _, Role, ScrollEvent, SharedString, Stateful, StatefulInteractiveElement as _,
    Styled as _, Task, Toggled, Window, div, px, transparent_black,
};
use lt_command::{InputScheme, PageReadOrder, Preset};
use lt_input::{
    Chord, EditError, Keymap, Proposal, Resolution, Shortcut, Slot, Trigger,
    mouse::MouseRecognizer,
    trigger::{MouseAction, MouseTrigger, Wheel},
};

use self::reveal::Reveal;
use super::{Palette, RING, Section, SettingsWindow, indicator};
use crate::reader::{
    input::{button as mouse_button, modifiers, point, tilt_units, wheel_units},
    theme::alpha,
};

/// The status line's line height, which it sets itself rather than inherit,
/// so that the room for two lines is the height of two lines.
const STATUS_LINE_HEIGHT: f32 = 18.0;

/// How many children of the panel come before the first row: the page's
/// summary. Rows scroll to `LEAD + rank`.
pub(super) const LEAD: usize = 1;

/// How long a recorded click waits for a second press that would make it a
/// double click. Windows' default double-click time.
const DOUBLE_CLICK: Duration = Duration::from_millis(500);

/// The four kinds of binding the page edits, one sub-tab each.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SubTab {
    /// Keys, clicks and the wheel: `[Shortcuts]`.
    Keys,
    /// Mouse-button drags: `[DragActions]`.
    Drags,
    /// Strokes drawn with the mouse: `[Gestures]`.
    Gestures,
    /// Taps on regions of the page, and the grid that places them:
    /// `[TapZones]` and `[TapGrid]`.
    Taps,
}

impl SubTab {
    /// Every sub-tab, in tab order.
    pub const ALL: [Self; 4] = [Self::Keys, Self::Drags, Self::Gestures, Self::Taps];

    /// The tab's name.
    #[must_use]
    pub const fn title(self) -> &'static str {
        match self {
            Self::Keys => "Keys & Clicks",
            Self::Drags => "Drag Actions",
            Self::Gestures => "Mouse Gestures",
            Self::Taps => "Tap Zones",
        }
    }

    pub(super) fn index(self) -> usize {
        Self::ALL
            .iter()
            .position(|candidate| *candidate == self)
            .expect("every sub-tab is listed")
    }
}

/// A row's line under its title: its command ID, and whether the user changed
/// it, kept it as it is over a look pack, or left it to the preset.
pub(super) fn row_note(row: &Shortcut) -> String {
    let id = row.slot.command.as_str();
    if row.kept {
        format!("{id} · Saved, matches the preset (kept over a look pack)")
    } else if row.modified {
        format!("{id} · Changed from the preset")
    } else {
        format!("{id} · Preset")
    }
}

/// The two parts of a preset the switcher chooses.
#[derive(Clone, Copy)]
enum PresetPart {
    Scheme,
    Order,
}

/// A reading order as the switcher's choice names it.
const fn order_title(order: PageReadOrder) -> &'static str {
    match order {
        PageReadOrder::RightToLeft => "Right to left",
        PageReadOrder::LeftToRight => "Left to right",
    }
}

/// The page's focusable controls and the binding being recorded.
pub(super) struct State {
    /// The sub-tab shown.
    pub(super) tab: SubTab,
    /// One focus handle per sub-tab. Arrows move between them; Tab leaves.
    pub(super) sub_tabs: [FocusHandle; SubTab::ALL.len()],
    pub(super) drags: drags::State,
    pub(super) gestures: gestures::State,
    pub(super) taps: taps::State,
    /// Every slot, in roster order; a row's position names its elements.
    pub(super) slots: Vec<Slot>,
    /// The preset switcher's two radio groups: the input scheme and the
    /// reading order. Each is one Tab stop.
    pub(super) preset_scheme: FocusHandle,
    pub(super) preset_order: FocusHandle,
    pub(super) add: Vec<FocusHandle>,
    pub(super) reset: Vec<FocusHandle>,
    pub(super) remove: HashMap<(Slot, Trigger), FocusHandle>,
    pub(super) reset_all: FocusHandle,
    pub(super) pad: FocusHandle,
    pub(super) reassign: FocusHandle,
    pub(super) cancel: FocusHandle,
    recording: Option<Recording>,
    /// What the last change did, for the status line.
    pub(super) notice: Option<String>,
    /// Where this window's controls are, to bring the focused one into view.
    pub(super) reveal: Reveal,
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
        let drags = drags::State::new(cx);
        let gestures = gestures::State::new(&slots, cx);
        let taps = taps::State::new(&slots, cx);
        let sub_tabs = std::array::from_fn(|_| cx.focus_handle());
        let stop = || cx.focus_handle().tab_stop(true);
        Self {
            tab: SubTab::Keys,
            sub_tabs,
            drags,
            gestures,
            taps,
            preset_scheme: stop(),
            preset_order: stop(),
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
            reveal: Reveal::default(),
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
        self.drags.drop_recording();
        self.gestures.drop_recording();
        self.taps.drop_recording();
    }
}

/// A sub-tab's page while it is built: the fixed heading, and the panel the
/// rows go into.
pub(super) struct Frame {
    pub(super) header: Div,
    pub(super) panel: Stateful<Div>,
}

impl Frame {
    pub(super) fn child(mut self, child: impl gpui_kit::IntoElement) -> Self {
        self.panel = self.panel.child(child);
        self
    }

    pub(super) fn page(self) -> Stateful<Div> {
        div()
            .id("shortcuts-page")
            .flex_1()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .child(self.header)
            .child(self.panel)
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
        // Whatever has the keyboard is brought into view once it is laid out;
        // the rows scroll to their top meanwhile.
        if let Some(focused) = window.focused(cx) {
            self.shortcuts.reveal.request(&focused);
        }
        match self.shortcuts.tab {
            SubTab::Keys => self.reveal_key_focus(window, cx),
            SubTab::Drags => self.reveal_drag_focus(window, cx),
            SubTab::Gestures => self.reveal_gesture_focus(window, cx),
            SubTab::Taps => self.reveal_tap_focus(window, cx),
        }
    }

    /// Ends a recording whose row the search no longer shows. `keys` are the
    /// rows of Keys & Clicks it shows.
    pub(super) fn drop_hidden_recordings(&mut self, keys: &[Shortcut], cx: &App) {
        let state = &self.shortcuts;
        if state
            .recording()
            .is_some_and(|slot| keys.iter().all(|row| row.slot != slot))
        {
            self.shortcuts.recording = None;
        }
        if self.shortcuts.drags.recording().is_some_and(|action| {
            self.visible_drags(cx)
                .iter()
                .all(|row| row.action != action)
        }) {
            self.shortcuts.drags.drop_recording();
        }
        if self
            .shortcuts
            .gestures
            .recording()
            .is_some_and(|slot| self.visible_gestures(cx).iter().all(|row| row.slot != slot))
        {
            self.shortcuts.gestures.drop_recording();
        }
        if self
            .shortcuts
            .taps
            .recording()
            .is_some_and(|slot| self.visible_taps(cx).iter().all(|row| row.slot != slot))
        {
            self.shortcuts.taps.drop_recording();
        }
    }

    /// How many rows the search shows on each sub-tab, in [`SubTab::ALL`] order.
    pub(super) fn shortcut_counts(&self, cx: &App) -> [usize; SubTab::ALL.len()] {
        let editor = self.model.read(cx).shortcuts();
        [
            editor.find(&self.query).len(),
            editor.find_drag_actions(&self.query).len(),
            editor.find_gestures(&self.query).len(),
            editor.find_taps(&self.query).len(),
        ]
    }

    /// The sub-tab the search is answered on: the one shown while it has a
    /// match, else the kind the query names (`Gesture:`, `Touch`), else the
    /// first with a match. The one shown when none has.
    pub(super) fn routed_tab(&self, cx: &App) -> SubTab {
        let counts = self.shortcut_counts(cx);
        let shown = self.shortcuts.tab;
        if counts[shown.index()] > 0 {
            return shown;
        }
        let query = self.query.to_lowercase();
        let named = if query.starts_with("gesture:") {
            Some(SubTab::Gestures)
        } else if query.starts_with("touch") {
            Some(SubTab::Taps)
        } else {
            None
        };
        named
            .filter(|tab| counts[tab.index()] > 0)
            .or_else(|| SubTab::ALL.into_iter().find(|tab| counts[tab.index()] > 0))
            .unwrap_or(shown)
    }

    /// How many rows the search shows where it is answered: the count the
    /// Shortcuts tab and the status line report, and the page Enter goes to.
    pub(super) fn shortcut_match_count(&self, cx: &App) -> usize {
        self.shortcut_counts(cx)[self.routed_tab(cx).index()]
    }

    /// The sub-tab shown.
    #[must_use]
    pub fn shortcut_tab(&self) -> SubTab {
        self.shortcuts.tab
    }

    /// Shows `tab`. A recording on the sub-tab left ends, and its last notice
    /// goes with it.
    pub fn select_shortcut_tab(
        &mut self,
        tab: SubTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.shortcuts.drop_recording();
        self.shortcuts.notice = None;
        self.error = None;
        self.shortcuts.tab = tab;
        self.scroll.scroll_to_item(0);
        self.shortcuts.sub_tabs[tab.index()].focus(window, cx);
        cx.notify();
    }

    /// Whether a sub-tab has the keyboard.
    pub(super) fn sub_tab_focused(&self, window: &Window) -> bool {
        self.shortcuts
            .sub_tabs
            .iter()
            .any(|handle| handle.is_focused(window))
    }

    /// Moves the keyboard to the shown sub-tab.
    pub(super) fn focus_sub_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.shortcuts.sub_tabs[self.shortcuts.tab.index()].focus(window, cx);
    }

    /// Arrows, Home and End move between the sub-tabs; Up returns to the
    /// page tabs.
    pub(super) fn sub_tab_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.keystroke.modifiers.modified() || !self.sub_tab_focused(window) {
            return;
        }
        let current = self.shortcuts.tab.index();
        let last = SubTab::ALL.len() - 1;
        let next = match event.keystroke.key.as_str() {
            "left" => (current + last) % SubTab::ALL.len(),
            "right" => (current + 1) % SubTab::ALL.len(),
            "home" => 0,
            "end" => last,
            "up" => {
                self.tabs[Section::Shortcuts.index()].focus(window, cx);
                cx.stop_propagation();
                return;
            }
            _ => return,
        };
        self.select_shortcut_tab(SubTab::ALL[next], window, cx);
        cx.stop_propagation();
    }

    /// The sub-tabs: one tab each, the shown one selected.
    pub(super) fn shortcut_tabs(
        &self,
        palette: Palette,
        window: &Window,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let rows = palette.rows;
        let mut bar = div()
            .id("shortcut-tabs")
            .role(Role::TabList)
            .aria_label("Kinds of shortcut")
            .flex()
            .flex_wrap()
            .gap_0p5()
            .py_0p5();
        for (position, tab) in SubTab::ALL.into_iter().enumerate() {
            let selected = tab == self.shortcuts.tab;
            let focus = &self.shortcuts.sub_tabs[position];
            let tab_element = div()
                .id(("shortcut-tab", position))
                .track_focus(focus)
                .role(Role::Tab)
                .aria_label(tab.title())
                .aria_selected(selected)
                .aria_position_in_set(position + 1)
                .aria_size_of_set(SubTab::ALL.len())
                .cursor(CursorStyle::PointingHand)
                .h(px(26.0))
                .px_2()
                .text_size(px(12.0))
                .flex()
                .items_center()
                .rounded_md()
                .border(px(RING))
                .border_color(if focus.is_focused(window) {
                    rows.focus
                } else {
                    transparent_black()
                })
                .bg(if selected {
                    rows.current
                } else {
                    transparent_black()
                })
                .font_weight(if selected {
                    FontWeight::MEDIUM
                } else {
                    FontWeight::NORMAL
                })
                .active(move |style| style.bg(rows.pressed))
                .on_click(cx.listener(move |view, _: &ClickEvent, window, cx| {
                    view.select_shortcut_tab(tab, window, cx);
                }))
                .on_key_down(cx.listener(Self::sub_tab_key))
                .child(tab.title());
            bar = bar.child(if selected {
                tab_element
            } else {
                tab_element.hover(move |style| style.bg(rows.hover))
            });
        }
        bar
    }

    /// The frame every sub-tab shares: a heading with its summary, the
    /// sub-tab bar and the status line stay in view above a scrolling panel
    /// that holds the rows. A Reset all button joins the heading when
    /// something changed.
    pub(super) fn shortcuts_frame(
        &self,
        summary: &str,
        reset_all: Option<Stateful<Div>>,
        palette: Palette,
        window: &Window,
        cx: &Context<Self>,
    ) -> Frame {
        self.shortcuts_frame_leading(summary, None, reset_all, palette, window, cx)
    }

    /// [`Self::shortcuts_frame`] with `controls` under the summary. They
    /// scroll with it, as one of the panel's first LEAD children, so the
    /// fixed heading stays as small as it is on every sub-tab.
    pub(super) fn shortcuts_frame_leading(
        &self,
        summary: &str,
        controls: Option<Div>,
        reset_all: Option<Stateful<Div>>,
        palette: Palette,
        window: &Window,
        cx: &Context<Self>,
    ) -> Frame {
        let mut heading = div().flex().items_start().gap_3().child(
            div().flex_1().min_w_0().flex().flex_col().gap_1().child(
                div()
                    .text_size(px(18.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("Shortcuts"),
            ),
        );
        if let Some(reset_all) = reset_all {
            heading = heading.child(reset_all);
        }
        self.shortcuts.reveal.follow(&self.scroll);
        let header = div().flex().flex_col().gap_1().px_4().pt_3().child(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .px_3()
                .pb_2()
                .child(heading)
                .child(self.shortcut_tabs(palette, window, cx))
                .child(self.status_line()),
        );
        // The tab list names the kinds; the panel is the one shown.
        let panel = div()
            .id("shortcuts-panel")
            .role(Role::TabPanel)
            .aria_label(self.shortcuts.tab.title())
            .flex_1()
            .min_h_0()
            .min_w_0()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .flex()
            .flex_col()
            .gap_1()
            .px_4()
            .pb_4()
            // What the page is for scrolls with the rows, so that the
            // heading, the tabs and the status stay small: LEAD children
            // come before the first row.
            .child(
                div()
                    .px_3()
                    .pb_2()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .text_color(palette.muted())
                            .child(SharedString::from(summary.to_owned())),
                    )
                    .children(controls),
            );
        Frame { header, panel }
    }

    /// What the last change did, in a line that never grows past two: the
    /// whole of a long notice, such as every slot a trigger was taken from,
    /// scrolls inside it and is what assistive technology reads.
    pub(super) fn status_line(&self) -> Stateful<Div> {
        let notice = self.shortcuts.notice.clone().unwrap_or_default();
        div()
            .id("shortcuts-status")
            .role(Role::Status)
            .aria_label(notice.clone())
            .line_height(px(STATUS_LINE_HEIGHT))
            .max_h(px(STATUS_LINE_HEIGHT * 2.0))
            .overflow_y_scroll()
            .child(notice)
    }

    /// The page: the sub-tab shown.
    pub(super) fn shortcuts_page(
        &mut self,
        palette: Palette,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        match self.shortcuts.tab {
            SubTab::Keys => self.keys_page(palette, window, cx),
            SubTab::Drags => self.drags_page(palette, window, cx),
            SubTab::Gestures => self.gestures_page(palette, window, cx),
            SubTab::Taps => self.taps_page(palette, window, cx),
        }
    }

    fn reveal_key_focus(&self, window: &Window, cx: &App) {
        let state = &self.shortcuts;
        let recording = state.recording();
        let in_recorder = self.in_key_recorder(window);
        let focused = self.visible_shortcuts(cx).iter().position(|row| {
            let position = state.position(row.slot);
            state.add[position].is_focused(window)
                || state.reset[position].is_focused(window)
                || (in_recorder && recording == Some(row.slot))
                || row.triggers.iter().any(|trigger| {
                    state
                        .remove
                        .get(&(row.slot, *trigger))
                        .is_some_and(|handle| handle.is_focused(window))
                })
        });
        if let Some(row) = focused {
            self.scroll.scroll_to_item(LEAD + row);
        }
    }

    /// Whether the keyboard is in the open recorder or its conflict prompt.
    fn in_key_recorder(&self, window: &Window) -> bool {
        let state = &self.shortcuts;
        state.recording.is_some()
            && (state.pad.is_focused(window)
                || state.reassign.is_focused(window)
                || state.cancel.is_focused(window))
    }

    /// Focuses the first row the search shows.
    pub(super) fn go_to_found_shortcut(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // The kind the counts say answers the search is the one Enter goes to,
        // however the page was left.
        let route = self.routed_tab(cx);
        if route != self.shortcuts.tab {
            self.shortcuts.drop_recording();
            self.shortcuts.tab = route;
        }
        match self.shortcuts.tab {
            SubTab::Keys => self.go_to_found_key(window, cx),
            SubTab::Drags => self.go_to_found_drag(window, cx),
            SubTab::Gestures => self.go_to_found_gesture(window, cx),
            SubTab::Taps => self.go_to_found_tap(window, cx),
        }
    }

    fn go_to_found_key(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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
        self.shortcuts.reveal.focus(
            &self.shortcuts.add[self.shortcuts.position(first)],
            window,
            cx,
        );
        self.scroll.scroll_to_item(LEAD + rank);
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
        self.shortcuts.reveal.focus(&self.shortcuts.pad, window, cx);
        if let Some(rank) = self
            .visible_shortcuts(cx)
            .iter()
            .position(|row| row.slot == slot)
        {
            self.scroll.scroll_to_item(LEAD + rank);
        }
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
        match self.shortcuts.tab {
            SubTab::Keys => self.record_trigger_key(event, window, cx),
            SubTab::Drags => self.record_drag_key(event, window, cx),
            SubTab::Gestures => self.record_gesture_key(event, window, cx),
            SubTab::Taps => self.record_tap_key(event, window, cx),
        }
    }

    fn record_trigger_key(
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
        // Keys reach the recorder only while the keyboard is in it or its
        // prompt, so the search, and Escape in it, still work.
        if !self.in_key_recorder(window) {
            return false;
        }
        if recording.conflict.is_some() {
            // The choice is made with its buttons; Escape cancels.
            if escape {
                self.cancel_recording(window, cx);
            }
            return escape;
        }
        if !self.shortcuts.pad.is_focused(window) {
            // On the Cancel button, Escape cancels and the rest is its own.
            if escape {
                self.cancel_recording(window, cx);
            }
            return escape;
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
                self.shortcuts
                    .reveal
                    .focus(&self.shortcuts.reassign, window, cx);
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

    /// Starts every command from `preset`, keeping what the user changed. An
    /// open recording ends, because the keys it was recording against are
    /// about to change.
    pub fn set_preset(&mut self, preset: Preset, cx: &mut Context<Self>) {
        self.shortcuts.drop_recording();
        let pack = self.model.read(cx).pack_keymap_state().clone();
        let result = self.model.update(cx, |model, cx| {
            model.edit_shortcuts(
                |editor| match &pack {
                    super::super::PackKeymap::None => editor.set_preset_preserving(preset, None),
                    super::super::PackKeymap::Pending => {
                        editor.set_preset_with_pending_pack(preset)
                    }
                    super::super::PackKeymap::Loaded(overrides) => {
                        editor.set_preset_preserving(preset, Some(overrides))
                    }
                },
                cx,
            )
        });
        self.error = result.as_ref().err().map(|error| error.to_string());
        self.shortcuts.notice = result.ok().map(|changed| {
            if changed {
                format!("Preset set to {}.", preset.label())
            } else {
                format!("The preset is already {}.", preset.label())
            }
        });
        cx.notify();
    }

    /// The preset the shortcuts start from.
    #[must_use]
    pub fn preset(&self, cx: &App) -> Preset {
        self.model.read(cx).shortcuts().preset()
    }

    /// The choice of each preset group that holds the group's keyboard ring,
    /// and is what assistive technology reads as focused: the checked one,
    /// while the group has the keyboard.
    #[must_use]
    pub fn ringed_preset_choices(
        &self,
        window: &Window,
        cx: &App,
    ) -> (Option<usize>, Option<usize>) {
        let current = self.preset(cx);
        let scheme = self
            .shortcuts
            .preset_scheme
            .is_focused(window)
            .then(|| InputScheme::ALL.iter().position(|s| *s == current.scheme))
            .flatten();
        let order = self
            .shortcuts
            .preset_order
            .is_focused(window)
            .then(|| PageReadOrder::ALL.iter().position(|o| *o == current.order))
            .flatten();
        (scheme, order)
    }

    /// What to tell the user while a look pack's keymap is on, which decides
    /// the preset the readers start from.
    #[must_use]
    pub fn look_pack_notice(&self, cx: &App) -> Option<&'static str> {
        let look = &self.model.read(cx).settings().look;
        (look.pack.is_some() && look.opt_in.keymap).then_some(
            "A look pack's keymap is on. Readers use the pack's reading order and \
             its own bindings. Choosing a scheme other than Type A supplies that \
             scheme's keys wherever the pack's keymap is silent; Type A leaves the \
             pack's scheme in place. Your changes apply over both.",
        )
    }

    /// The preset's two parts as radio groups: the input scheme, then the
    /// reading order its page keys assume. They sit in the scrolling panel so
    /// that the fixed heading stays compact in a small window. Each group is
    /// one Tab stop, as the Settings pages' groups are, and the arrows, Home
    /// and End move its choice.
    pub(super) fn preset_switcher(
        &self,
        palette: Palette,
        window: &Window,
        cx: &Context<Self>,
    ) -> Div {
        let current = self.preset(cx);
        let group =
            |id: &'static str, label: &'static str, focus: &FocusHandle, kind: PresetPart| {
                div()
                    .id(id)
                    .track_focus(focus)
                    .role(Role::RadioGroup)
                    .aria_label(label)
                    .flex()
                    .flex_wrap()
                    .gap_1()
                    .on_key_down(cx.listener(move |view, event: &KeyDownEvent, window, cx| {
                        view.preset_key(kind, event, window, cx);
                    }))
                    .child(self.shortcuts.reveal.probe(focus, px(RING)))
            };
        let choice = |id: (&'static str, usize),
                      label: &'static str,
                      selected: bool,
                      ring: bool,
                      position: usize,
                      of: usize| {
            let ink = palette.ink;
            let rows = palette.rows;
            let chip = div()
                .id(id)
                .role(Role::RadioButton)
                .aria_label(label)
                .aria_toggled(if selected {
                    Toggled::True
                } else {
                    Toggled::False
                })
                .aria_position_in_set(position + 1)
                .aria_size_of_set(of)
                .cursor(CursorStyle::PointingHand)
                .flex_shrink_0()
                .h_7()
                .px_2()
                .flex()
                .items_center()
                .rounded_md()
                .border(px(RING))
                .border_color(if ring {
                    ink
                } else if selected {
                    palette.boundary()
                } else {
                    transparent_black()
                })
                .bg(if selected {
                    rows.current
                } else {
                    transparent_black()
                })
                .font_weight(if selected {
                    FontWeight::MEDIUM
                } else {
                    FontWeight::NORMAL
                })
                .hover(move |style| style.bg(rows.hover))
                .active(move |style| style.bg(rows.pressed))
                .child(label);
            // The focused group's checked choice is what assistive technology
            // reads as focused.
            if ring {
                chip.aria_active_descendant()
            } else {
                chip
            }
        };
        let (ringed_scheme, ringed_order) = self.ringed_preset_choices(window, cx);
        let focus = &self.shortcuts.preset_scheme;
        let mut schemes = group("preset-schemes", "Preset", focus, PresetPart::Scheme);
        for (position, scheme) in InputScheme::ALL.into_iter().enumerate() {
            let selected = scheme == current.scheme;
            schemes = schemes.child(
                choice(
                    ("preset-scheme", position),
                    scheme.label(),
                    selected,
                    ringed_scheme == Some(position),
                    position,
                    InputScheme::ALL.len(),
                )
                .on_click(cx.listener(move |view, _: &ClickEvent, window, cx| {
                    view.shortcuts.preset_scheme.focus(window, cx);
                    let order = view.preset(cx).order;
                    view.set_preset(Preset { scheme, order }, cx);
                })),
            );
        }
        let focus = &self.shortcuts.preset_order;
        let mut orders = group(
            "preset-orders",
            "Preset reading order",
            focus,
            PresetPart::Order,
        );
        for (position, order) in PageReadOrder::ALL.into_iter().enumerate() {
            let selected = order == current.order;
            orders = orders.child(
                choice(
                    ("preset-order", position),
                    order_title(order),
                    selected,
                    ringed_order == Some(position),
                    position,
                    PageReadOrder::ALL.len(),
                )
                .on_click(cx.listener(move |view, _: &ClickEvent, window, cx| {
                    view.shortcuts.preset_order.focus(window, cx);
                    let scheme = view.preset(cx).scheme;
                    view.set_preset(Preset { scheme, order }, cx);
                })),
            );
        }
        let heading = |text: &'static str| {
            div()
                .text_size(px(12.0))
                .text_color(palette.muted())
                .child(text)
        };
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(heading(
                "Preset: the keys every command starts with. What you changed stays.",
            ))
            .children(self.look_pack_notice(cx).map(|notice| {
                div()
                    .id("preset-look-pack")
                    .role(Role::Note)
                    .aria_label(notice)
                    .text_size(px(12.0))
                    .text_color(palette.ink)
                    .child(notice)
            }))
            .child(schemes)
            .child(heading("Reading order the preset's page keys assume"))
            .child(orders)
    }

    /// Arrows and Home and End move a preset group's choice, wrapping at the
    /// ends; Enter and Space choose what is chosen again, which saves a
    /// preset the last write lost. Keys with a modifier are not the group's.
    fn preset_key(
        &mut self,
        part: PresetPart,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let focus = match part {
            PresetPart::Scheme => self.shortcuts.preset_scheme.clone(),
            PresetPart::Order => self.shortcuts.preset_order.clone(),
        };
        if event.keystroke.modifiers.modified() || !focus.is_focused(window) {
            return;
        }
        let current = self.preset(cx);
        let (position, last) = match part {
            PresetPart::Scheme => (
                InputScheme::ALL
                    .iter()
                    .position(|scheme| *scheme == current.scheme),
                InputScheme::ALL.len() - 1,
            ),
            PresetPart::Order => (
                PageReadOrder::ALL
                    .iter()
                    .position(|order| *order == current.order),
                PageReadOrder::ALL.len() - 1,
            ),
        };
        let position = position.expect("every choice is listed");
        let next = match event.keystroke.key.as_str() {
            "enter" | "space" => position,
            "left" | "up" => position.checked_sub(1).unwrap_or(last),
            "right" | "down" if position < last => position + 1,
            "right" | "down" | "home" => 0,
            "end" => last,
            _ => return,
        };
        let chosen = match part {
            PresetPart::Scheme => Preset {
                scheme: InputScheme::ALL[next],
                ..current
            },
            PresetPart::Order => Preset {
                order: PageReadOrder::ALL[next],
                ..current
            },
        };
        self.set_preset(chosen, cx);
        // The group may have been scrolled away while it held the keyboard.
        self.shortcuts.reveal.focus(&focus, window, cx);
        cx.stop_propagation();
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
        let what = self.title(slot, cx);
        self.apply(&what, cx, change)
    }

    /// Applies `change` through the settings model on behalf of `what`.
    /// Returns whether it was accepted; a refusal names `what` in the footer
    /// and clears the last notice.
    fn apply<E: std::fmt::Display>(
        &mut self,
        what: &str,
        cx: &mut Context<Self>,
        change: impl FnOnce(&mut lt_input::ShortcutEditor) -> Result<bool, E>,
    ) -> bool {
        let result = self
            .model
            .update(cx, |model, cx| model.edit_shortcuts(change, cx));
        self.error = result
            .as_ref()
            .err()
            .map(|error| format!("{what}: {error}"));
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
        self.shortcuts.reveal.focus(
            &self.shortcuts.add[self.shortcuts.position(slot)],
            window,
            cx,
        );
        cx.notify();
    }

    /// The Keys & Clicks page: one row per slot the search shows.
    fn keys_page(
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
        let reset_all = self
            .model
            .read(cx)
            .shortcuts()
            .has_shortcut_changes()
            .then(|| {
                plain_button(
                    ("shortcuts-reset-all", 0),
                    &self.shortcuts.reset_all,
                    "Reset all",
                    "Reset all shortcuts to the preset",
                    palette,
                )
                .on_click(cx.listener(|view, _: &ClickEvent, window, cx| {
                    view.reset_all_shortcuts(window, cx);
                }))
            });
        let mut panel = self.shortcuts_frame_leading(
            "What keys, clicks and the wheel do in the reader. Search by command \
             or by key, such as Shift+R or WheelUp.",
            // A search shows the rows that answer it and nothing else.
            self.query
                .is_empty()
                .then(|| self.preset_switcher(palette, window, cx)),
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
                    .child(format!("No shortcut matches “{}”.", self.query)),
            );
        }
        for (rank, row) in rows.iter().enumerate() {
            let highlighted = rank == 0 && !self.query.is_empty();
            panel = panel.child(self.shortcut_row(row, highlighted, palette, window, cx));
        }
        panel.page()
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
        let state = match (row.kept, row.modified) {
            (true, _) => "kept",
            (false, true) => "changed",
            (false, false) => "preset",
        };
        let mut description = format!("{id}, {state}.");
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
                    .child(title.clone()),
            )
            .child(
                div()
                    .text_size(px(12.0))
                    .text_color(palette.muted())
                    .child(row_note(row)),
            );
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
                    &self.shortcuts.reveal,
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
                    &self.shortcuts.reveal,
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
                    &self.shortcuts.reveal,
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
            .child("Press a key, click or turn the wheel here… Esc cancels.")
            .child(self.shortcuts.reveal.probe(focus, px(RING)));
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
                &self.shortcuts.reveal,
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
                            &self.shortcuts.reveal,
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
                            &self.shortcuts.reveal,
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

/// A text button with a boundary, and a ring while it has keyboard focus,
/// that scrolls into view with the keyboard: it is in the panel that scrolls.
fn button(
    reveal: &Reveal,
    id: (&'static str, usize),
    focus: &FocusHandle,
    label: &str,
    name: &str,
    palette: Palette,
) -> Stateful<Div> {
    plain_button(id, focus, label, name, palette).child(reveal.probe(focus, px(RING)))
}

/// The same button for the heading, which does not scroll: the panel does not
/// move to show it.
fn plain_button(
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
    reveal: &Reveal,
    id: (&'static str, usize),
    focus: &FocusHandle,
    trigger: Trigger,
    title: &str,
    focused: bool,
    palette: Palette,
) -> Stateful<Div> {
    removable_chip(
        reveal,
        id,
        focus,
        trigger.to_string(),
        format!("Remove {trigger} from {title}"),
        focused,
        palette,
    )
}

/// A binding of a row, with a ×, which removes itself when activated.
fn removable_chip(
    reveal: &Reveal,
    id: (&'static str, usize),
    focus: &FocusHandle,
    label: String,
    name: String,
    focused: bool,
    palette: Palette,
) -> Stateful<Div> {
    let ink = palette.ink;
    div()
        .id(id)
        .track_focus(focus)
        .role(Role::Button)
        .aria_label(name)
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
                .child(label)
                .child(div().text_color(palette.muted()).child("×")),
        )
        .child(reveal.probe(focus, px(RING)))
}

/// A recorded input that other rows hold, with the choice to take it from
/// them or to keep things as they are.
#[allow(clippy::too_many_arguments)]
fn conflict_card(
    reveal: &Reveal,
    id: &'static str,
    message: String,
    use_label: &str,
    use_name: &str,
    reassign: &FocusHandle,
    cancel: &FocusHandle,
    palette: Palette,
    cx: &Context<SettingsWindow>,
    on_reassign: impl Fn(&mut SettingsWindow, &mut Window, &mut Context<SettingsWindow>) + 'static,
    on_cancel: impl Fn(&mut SettingsWindow, &mut Window, &mut Context<SettingsWindow>) + 'static,
) -> Div {
    div()
        .flex()
        .flex_col()
        .gap_2()
        .child(
            div()
                .id((id, 0_usize))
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
                    button(reveal, (id, 1), reassign, use_label, use_name, palette).on_click(
                        cx.listener(move |view, _: &ClickEvent, window, cx| {
                            on_reassign(view, window, cx);
                        }),
                    ),
                )
                .child(
                    button(
                        reveal,
                        (id, 2),
                        cancel,
                        "Cancel",
                        "Cancel and keep things as they are",
                        palette,
                    )
                    .on_click(cx.listener(
                        move |view, _: &ClickEvent, window, cx| {
                            on_cancel(view, window, cx);
                        },
                    )),
                ),
        )
}

fn spelled_with<T>(items: &[T], spell: impl Fn(&T) -> String) -> String {
    items.iter().map(spell).collect::<Vec<_>>().join(", ")
}

fn spelled(triggers: &[Trigger]) -> String {
    triggers
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}
