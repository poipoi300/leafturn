//! The searchable settings window. Its pages, rows and controls come from the
//! settings catalogue alone, and its colours from the reader that opened it.
//! A last page, Shortcuts, lists and edits the keymap.

mod shortcuts;

use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, Bounds, ClickEvent, Context, CursorStyle, Div, Entity,
    FocusHandle, Focusable as _, FontWeight, Global, Hsla, InteractiveElement as _, IntoElement,
    KeyDownEvent, ParentElement as _, Render, Role, ScrollHandle, SharedString, Stateful,
    StatefulInteractiveElement as _, Styled as _, Subscription, TitlebarOptions, Toggled,
    WeakEntity, Window, WindowBounds, WindowHandle, WindowOptions,
    component::Theme as KitTheme,
    component::input::{Enter, Escape, Input, InputEvent, InputState},
    div, px, size, transparent_black,
};
use lt_input::{Key, Modifiers, Trigger};
use lt_settings::native::catalog::{self, Choice, Control, Page, Range, Setting, SettingValue};
use lt_theme::{BackgroundMode, ColorToken, ReaderTheme, ThemeType};

use super::{KeymapEdited, SettingEdited, SettingsModel};
use crate::reader::{
    ReaderView, composition,
    page_list::RowColors,
    theme::{alpha, built_in_theme, is_dark, paint},
};

const NAV_WIDTH: f32 = 184.0;
/// Width of keyboard focus rings. Controls reserve it.
const RING: f32 = 2.0;

/// The pages of the window: the catalogue's, then Shortcuts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Section {
    /// A page of catalogued settings.
    Settings(Page),
    /// The keymap editor.
    Shortcuts,
}

impl Section {
    /// Every section, in tab order.
    pub const ALL: [Self; Page::ALL.len() + 1] = {
        let mut all = [Self::Shortcuts; Page::ALL.len() + 1];
        let mut position = 0;
        while position < Page::ALL.len() {
            all[position] = Self::Settings(Page::ALL[position]);
            position += 1;
        }
        all
    };

    /// The tab's name.
    #[must_use]
    pub const fn title(self) -> &'static str {
        match self {
            Self::Settings(page) => page.title(),
            Self::Shortcuts => "Shortcuts",
        }
    }

    fn index(self) -> usize {
        Self::ALL
            .iter()
            .position(|candidate| *candidate == self)
            .expect("every section is listed")
    }
}

/// The one settings window, while it is open.
#[derive(Clone, Copy)]
struct Open(WindowHandle<SettingsWindow>);

impl Global for Open {}

/// Searchable pages of reader settings, generated from the catalogue.
pub struct SettingsWindow {
    model: Entity<SettingsModel>,
    theme: ReaderTheme,
    search: Entity<InputState>,
    query: String,
    section: Section,
    /// The best match of the current search.
    found: Option<&'static Setting>,
    /// Why the last edit was refused.
    error: Option<String>,
    tabs: [FocusHandle; Section::ALL.len()],
    /// One focus handle per catalogued setting, for its control.
    controls: Vec<FocusHandle>,
    /// One focus handle per catalogued setting, for its reset button.
    resets: Vec<FocusHandle>,
    /// The `#RRGGBB` field of each colour setting, by catalogue position.
    hex: Vec<Option<Entity<InputState>>>,
    scroll: ScrollHandle,
    /// The reader whose theme the window takes, while it is open.
    opener: WeakEntity<ReaderView>,
    reader: Option<Subscription>,
    /// The Shortcuts page's controls and the binding being recorded.
    shortcuts: shortcuts::State,
    _subscriptions: Vec<Subscription>,
}

/// The colours of the window, all from the reader theme's tokens.
#[derive(Clone, Copy)]
struct Palette {
    ink: Hsla,
    surface: Hsla,
    rows: RowColors,
}

impl Palette {
    fn new(theme: &ReaderTheme) -> Self {
        Self {
            ink: paint(theme.color(ColorToken::OsdForeground)),
            // The canvas choice is for pages, not chrome.
            surface: paint(theme.osd_background(BackgroundMode::Themed)),
            rows: RowColors::new(theme),
        }
    }

    fn muted(self) -> Hsla {
        self.ink.opacity(alpha::MUTED_TEXT)
    }

    fn rule(self) -> Hsla {
        self.ink.opacity(alpha::RULE)
    }

    /// Boundaries that identify a control, held to WCAG 1.4.11.
    fn boundary(self) -> Hsla {
        self.ink.opacity(alpha::HOVER_BORDER)
    }
}

impl SettingsWindow {
    /// Opens the settings window themed like `reader`, or brings the open
    /// one forward and themes it like `reader`.
    ///
    /// # Errors
    ///
    /// Returns the platform's error when a new window cannot open.
    pub fn open(reader: &Entity<ReaderView>, cx: &mut App) -> gpui_kit::Result<WindowHandle<Self>> {
        if let Some(Open(handle)) = cx.try_global::<Open>().copied()
            && handle
                .update(cx, |view, window, cx| {
                    view.follow(reader, cx);
                    window.activate_window();
                })
                .is_ok()
        {
            return Ok(handle);
        }
        if !cx.has_global::<KitTheme>() {
            // The search field is a Kit component.
            gpui_kit::init(cx);
        }
        let model = SettingsModel::global(cx).expect("the reader installs a settings model");
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                None,
                size(px(760.0), px(600.0)),
                cx,
            ))),
            window_min_size: Some(size(px(480.0), px(360.0))),
            titlebar: Some(TitlebarOptions {
                title: Some("Leafturn settings".into()),
                ..TitlebarOptions::default()
            }),
            ..WindowOptions::default()
        };
        let reader = reader.clone();
        let handle = cx.open_window(options, |window, cx| {
            cx.new(|cx| Self::new(model, &reader, window, cx))
        })?;
        cx.set_global(Open(handle));
        Ok(handle)
    }

    /// The open settings window, if any.
    #[must_use]
    pub fn handle(cx: &App) -> Option<AnyWindowHandle> {
        let Open(handle) = cx.try_global::<Open>().copied()?;
        let handle: AnyWindowHandle = handle.into();
        cx.windows().contains(&handle).then_some(handle)
    }

    /// Builds the window's view. [`Self::open`] is the usual way in.
    pub fn new(
        model: Entity<SettingsModel>,
        reader: &Entity<ReaderView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search settings"));
        search.update(cx, |search, cx| search.focus(window, cx));
        let focus = |cx: &mut Context<Self>| cx.focus_handle().tab_stop(true);
        let count = catalog::all().len();
        let hex: Vec<_> = catalog::all()
            .iter()
            .map(|setting| {
                matches!(setting.control, Control::Color(_)).then(|| {
                    let SettingValue::Text(value) = setting.value(model.read(cx).settings()) else {
                        unreachable!("a colour is text");
                    };
                    cx.new(|cx| InputState::new(window, cx).default_value(value))
                })
            })
            .collect();
        let mut subscriptions = vec![
            cx.subscribe_in(
                &search,
                window,
                |view, search, event: &InputEvent, window, cx| match event {
                    InputEvent::Change => {
                        let query = search.read(cx).value().to_string();
                        view.set_query(&query, cx);
                    }
                    // Focus left the field mid-composition: the preedit is
                    // dropped, and the query stays what was accepted.
                    InputEvent::Blur => {
                        composition::cancel(search, window, cx);
                    }
                    _ => {}
                },
            ),
            // Edits from readers, such as the toolbar theme, show here. A
            // theme edit restyles the window even after its reader is gone.
            cx.subscribe_in(
                &model,
                window,
                |view, model, SettingEdited(setting), window, cx| {
                    if setting.table() == "Theme" {
                        let theme = model.read(cx).settings().theme;
                        view.restyle(built_in_theme(theme, is_dark(window.appearance())), cx);
                    }
                    // A colour's field shows the value saved, as the file spells it.
                    if let Some(field) = &view.hex[index(setting)]
                        && let SettingValue::Text(value) = setting.value(model.read(cx).settings())
                        && *field.read(cx).value() != *value
                    {
                        field.update(cx, |field, cx| field.set_value(value, window, cx));
                    }
                    cx.notify();
                },
            ),
            // A shortcut changed elsewhere, or by this window, redraws it.
            cx.subscribe(&model, |_, _, KeymapEdited, cx| cx.notify()),
            cx.observe_window_appearance(window, |view, window, cx| {
                let theme = view.model.read(cx).settings().theme;
                if view.opener.upgrade().is_none() && theme == ThemeType::System {
                    view.restyle(built_in_theme(theme, is_dark(window.appearance())), cx);
                }
            }),
        ];
        for (setting, field) in catalog::all().iter().zip(&hex) {
            let Some(field) = field else { continue };
            subscriptions.push(cx.subscribe_in(
                field,
                window,
                move |view, field, event: &InputEvent, window, cx| {
                    if matches!(event, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                        // A preedit is not part of the colour.
                        composition::cancel(field, window, cx);
                        view.commit_colour(setting, field, window, cx);
                    }
                },
            ));
        }
        let theme = reader.read(cx).appearance.theme.clone();
        style_search(&theme, cx);
        let mut view = Self {
            model,
            theme,
            search,
            query: String::new(),
            section: Section::Settings(Page::Appearance),
            found: None,
            error: None,
            // Arrows move between pages; Tab enters at the selected one.
            tabs: std::array::from_fn(|_| cx.focus_handle()),
            controls: (0..count).map(|_| focus(cx)).collect(),
            resets: (0..count).map(|_| focus(cx)).collect(),
            hex,
            scroll: ScrollHandle::new(),
            opener: reader.downgrade(),
            reader: None,
            shortcuts: shortcuts::State::new(cx),
            _subscriptions: subscriptions,
        };
        view.follow(reader, cx);
        view
    }

    /// Takes the theme of `reader` from now on.
    fn follow(&mut self, reader: &Entity<ReaderView>, cx: &mut Context<Self>) {
        self.opener = reader.downgrade();
        self.reader = Some(cx.observe(reader, |view, reader, cx| {
            let theme = reader.read(cx).appearance.theme.clone();
            view.restyle(theme, cx);
        }));
        let theme = reader.read(cx).appearance.theme.clone();
        self.restyle(theme, cx);
    }

    fn restyle(&mut self, theme: ReaderTheme, cx: &mut Context<Self>) {
        if theme != self.theme {
            self.theme = theme;
            style_search(&self.theme, cx);
            cx.notify();
        }
    }

    /// The selected page.
    #[must_use]
    pub fn page(&self) -> Section {
        self.section
    }

    /// The best match of the current search, if any.
    #[must_use]
    pub fn found(&self) -> Option<&'static Setting> {
        self.found
    }

    /// Whether the control of `setting` has keyboard focus.
    #[must_use]
    pub fn is_editing(&self, setting: &Setting, window: &Window) -> bool {
        self.controls[index(setting)].is_focused(window)
    }

    /// Searches settings and shortcuts. A key that a shortcut uses opens
    /// Shortcuts, which otherwise stays while it has a match; failing that
    /// the best setting's page opens, or Shortcuts when only a shortcut
    /// matches.
    fn set_query(&mut self, query: &str, cx: &mut Context<Self>) {
        query.trim().clone_into(&mut self.query);
        self.found = catalog::search(&self.query).first().copied();
        let rows = self.visible_shortcuts(cx);
        let shortcuts = !rows.is_empty();
        // A key with a modifier, a named key or a mouse trigger asks what
        // it does; a bare letter is more likely the start of a word.
        let asks_for_key = match self.query.parse::<Trigger>() {
            Ok(Trigger::Key(chord)) => {
                chord.modifiers != Modifiers::default() || !matches!(chord.key, Key::Char(_))
            }
            Ok(Trigger::Mouse(_)) => true,
            Err(_) => false,
        };
        let answers_key = asks_for_key
            && rows.first().is_some_and(|row| {
                self.query
                    .parse::<Trigger>()
                    .is_ok_and(|key| row.triggers.contains(&key))
            });
        if answers_key {
            self.section = Section::Shortcuts;
            self.scroll.scroll_to_item(0);
        } else if self.query.is_empty() || (self.section == Section::Shortcuts && shortcuts) {
            self.scroll.scroll_to_item(0);
        } else if let Some(found) = self.found {
            self.section = Section::Settings(found.page);
            self.reveal(found);
        } else if shortcuts {
            self.section = Section::Shortcuts;
            self.scroll.scroll_to_item(0);
        }
        // A recording whose row is no longer shown ends.
        if self.section != Section::Shortcuts
            || self
                .shortcuts
                .recording()
                .is_some_and(|slot| rows.iter().all(|row| row.slot != slot))
        {
            self.shortcuts.drop_recording();
        }
        cx.notify();
    }

    fn clear_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search
            .update(cx, |search, cx| search.set_value("", window, cx));
        self.set_query("", cx);
        self.reveal_focus(window, cx);
    }

    /// The settings a page shows: all of them, or those matching the search.
    fn visible(&self, page: Page) -> Vec<&'static Setting> {
        page.settings()
            .filter(|setting| self.query.is_empty() || setting.matches(&self.query))
            .collect()
    }

    fn reveal(&self, setting: &'static Setting) {
        if self.section != Section::Settings(setting.page) {
            return;
        }
        if let Some(row) = self
            .visible(setting.page)
            .iter()
            .position(|visible| std::ptr::eq(*visible, setting))
        {
            // The page heading is the first child.
            self.scroll.scroll_to_item(row + 1);
        }
    }

    /// Scrolls the row whose control, colour field or reset button has focus
    /// into view.
    fn reveal_focus(&self, window: &Window, cx: &App) {
        let Section::Settings(page) = self.section else {
            self.reveal_shortcut_focus(window, cx);
            return;
        };
        let focused = self.visible(page).into_iter().position(|setting| {
            let position = index(setting);
            self.controls[position].is_focused(window)
                || self.resets[position].is_focused(window)
                || self.hex[position]
                    .as_ref()
                    .is_some_and(|field| field.read(cx).focus_handle(cx).is_focused(window))
        });
        if let Some(row) = focused {
            self.scroll.scroll_to_item(row + 1);
        }
    }

    /// Moves to the best match and focuses its control.
    fn go_to_found(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.section == Section::Shortcuts {
            self.go_to_found_shortcut(window, cx);
            return;
        }
        let Some(found) = self.found else { return };
        self.section = Section::Settings(found.page);
        self.reveal(found);
        self.controls[index(found)].focus(window, cx);
        cx.notify();
    }

    fn select_page(&mut self, section: Section, window: &mut Window, cx: &mut Context<Self>) {
        if section != Section::Shortcuts {
            self.shortcuts.drop_recording();
        }
        self.section = section;
        self.scroll.scroll_to_item(0);
        self.tabs[section.index()].focus(window, cx);
        cx.notify();
    }

    fn edit(&mut self, setting: &'static Setting, value: SettingValue, cx: &mut Context<Self>) {
        self.error = self
            .model
            .update(cx, |model, cx| model.edit(setting, value, cx))
            .err()
            .map(|issue| format!("{}: {issue}", setting.label));
        cx.notify();
    }

    /// Applies a colour field's text. A spelling of the colour already saved
    /// changes nothing but the field, which shows it as the file does, and
    /// clears a refusal it corrects.
    fn commit_colour(
        &mut self,
        setting: &'static Setting,
        field: &Entity<InputState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let typed = field.read(cx).value().trim().to_ascii_uppercase();
        let value = if typed.starts_with('#') {
            typed
        } else {
            format!("#{typed}")
        };
        let value = SettingValue::Text(value);
        if value != setting.value(self.model.read(cx).settings()) {
            self.edit(setting, value, cx);
            return;
        }
        self.error = None;
        if let SettingValue::Text(saved) = value
            && *field.read(cx).value() != *saved
        {
            field.update(cx, |field, cx| field.set_value(saved, window, cx));
        }
        cx.notify();
    }

    /// The search or colour field whose input method has a composition open.
    fn composing(&self, window: &mut Window, cx: &mut App) -> Option<Entity<InputState>> {
        std::iter::once(&self.search)
            .chain(self.hex.iter().flatten())
            .find(|field| composition::composing(field, window, cx))
            .cloned()
    }

    /// Escape while an input method composes cancels the preedit and nothing
    /// else: the field's own Escape would accept it as text, and the window's
    /// would clear the search or close. Enter belongs to the candidate window.
    fn composition_action(&mut self, escape: bool, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(field) = self.composing(window, cx) {
            if escape {
                composition::cancel(&field, window, cx);
            }
            cx.stop_propagation();
        }
    }

    fn capture_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        // The input method owns every key while it composes.
        if self.composing(window, cx).is_some() {
            cx.stop_propagation();
            return;
        }
        // A binding being recorded takes every key, and Escape cancels it.
        if self.record_key(event, window, cx) {
            cx.stop_propagation();
            return;
        }
        let modifiers = event.keystroke.modifiers;
        let searching = self.search.read(cx).focus_handle(cx).is_focused(window);
        let plain = !modifiers.modified();
        match event.keystroke.key.as_str() {
            "escape" if plain => {
                if event.is_held {
                    // A held Escape that cleared the search does not also close.
                } else if self.search.read(cx).value().is_empty() {
                    window.remove_window();
                } else {
                    self.clear_search(window, cx);
                }
            }
            "f" if modifiers.secondary(cx) && modifiers.number_of_modifiers() == 1 => {
                self.search
                    .update(cx, |search, cx| search.focus(window, cx));
            }
            "tab" if !modifiers.control && !modifiers.alt && !modifiers.platform => {
                let selected = &self.tabs[self.section.index()];
                let in_tabs = self.tabs.iter().any(|tab| tab.is_focused(window));
                if modifiers.shift {
                    window.focus_prev(cx);
                    // The page tabs sit between the search and the panel.
                    let at_search = self.search.read(cx).focus_handle(cx).is_focused(window);
                    if at_search && !in_tabs {
                        selected.focus(window, cx);
                    }
                } else if searching {
                    selected.focus(window, cx);
                } else {
                    window.focus_next(cx);
                }
                self.reveal_focus(window, cx);
            }
            "enter" | "down" if searching && plain => self.go_to_found(window, cx),
            _ => return,
        }
        cx.stop_propagation();
    }

    fn page_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.modifiers.modified() {
            return;
        }
        let current = self.section.index();
        let last = Section::ALL.len() - 1;
        let next = match event.keystroke.key.as_str() {
            "up" => current.saturating_sub(1),
            "down" => (current + 1).min(last),
            "home" => 0,
            "end" => last,
            _ => return,
        };
        self.select_page(Section::ALL[next], window, cx);
        cx.stop_propagation();
    }

    fn choice_key(
        &mut self,
        setting: &'static Setting,
        choices: &'static [Choice],
        event: &KeyDownEvent,
        cx: &mut Context<Self>,
    ) {
        if event.keystroke.modifiers.modified() {
            return;
        }
        let value = setting.value(self.model.read(cx).settings());
        let current = choices
            .iter()
            .position(|choice| value == text(choice.value));
        let last = choices.len() - 1;
        let next = match (event.keystroke.key.as_str(), current) {
            ("left" | "up", Some(0)) => last,
            ("left" | "up", Some(index)) => index - 1,
            ("right" | "down", Some(index)) if index < last => index + 1,
            ("right" | "down", _) | ("home", _) => 0,
            ("left" | "up", None) | ("end", _) => last,
            _ => return,
        };
        self.edit(setting, text(choices[next].value), cx);
        cx.stop_propagation();
    }

    fn number_key(
        &mut self,
        setting: &'static Setting,
        range: Range,
        event: &KeyDownEvent,
        cx: &mut Context<Self>,
    ) {
        if event.keystroke.modifiers.modified() {
            return;
        }
        let SettingValue::Number(value) = setting.value(self.model.read(cx).settings()) else {
            unreachable!("a number control edits a number");
        };
        let next = match event.keystroke.key.as_str() {
            "left" | "down" => range.step(value, -1),
            "right" | "up" => range.step(value, 1),
            "pagedown" => range.step(value, -10),
            "pageup" => range.step(value, 10),
            "home" => range.min,
            "end" => range.max,
            _ => return,
        };
        self.edit(setting, SettingValue::Number(next), cx);
        cx.stop_propagation();
    }
}

impl Render for SettingsWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::new(&self.theme);
        div()
            .id("settings")
            .role(Role::Group)
            .aria_label("Settings")
            .size_full()
            .flex()
            .flex_col()
            .bg(palette.surface)
            .text_color(palette.ink)
            .text_size(px(13.0))
            .capture_key_down(cx.listener(Self::capture_key))
            .capture_action(cx.listener(|view, _: &Escape, window, cx| {
                view.composition_action(true, window, cx);
            }))
            .capture_action(cx.listener(|view, _: &Enter, window, cx| {
                view.composition_action(false, window, cx);
            }))
            .child(self.search_bar(palette, window, cx))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .child(self.navigation(palette, window, cx))
                    .child(match self.section {
                        Section::Settings(page) => {
                            self.content(page, palette, window, cx).into_any_element()
                        }
                        Section::Shortcuts => {
                            self.shortcuts_page(palette, window, cx).into_any_element()
                        }
                    }),
            )
            .child(self.footer(palette, cx))
    }
}

impl SettingsWindow {
    fn search_bar(&self, palette: Palette, window: &Window, cx: &Context<Self>) -> Div {
        let focused = self.search.read(cx).focus_handle(cx).is_focused(window);
        let status = if self.query.is_empty() {
            String::new()
        } else {
            match catalog::search(&self.query).len() + self.visible_shortcuts(cx).len() {
                0 => "No matches".into(),
                1 => "1 match".into(),
                count => format!("{count} matches"),
            }
        };
        div()
            .flex()
            .items_center()
            .gap_3()
            .px_4()
            .py_3()
            .border_b_1()
            .border_color(palette.rule())
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h(px(36.0))
                    .px_2()
                    .flex()
                    .items_center()
                    .rounded_md()
                    .border(px(RING))
                    .border_color(if focused {
                        palette.ink
                    } else {
                        palette.boundary()
                    })
                    .child(
                        Input::new(&self.search)
                            .appearance(false)
                            .aria_label("Search settings by Leafturn or NeeView name"),
                    ),
            )
            .child(
                div()
                    .id("search-status")
                    .role(Role::Status)
                    .aria_label(status.clone())
                    .flex_shrink_0()
                    .text_color(palette.muted())
                    .child(status),
            )
    }

    fn navigation(&self, palette: Palette, window: &Window, cx: &Context<Self>) -> Stateful<Div> {
        let mut list = div()
            .id("settings-pages")
            .role(Role::TabList)
            .aria_label("Settings pages")
            .w(px(NAV_WIDTH))
            .flex_shrink_0()
            .flex()
            .flex_col()
            .gap_0p5()
            .p_2()
            .border_r_1()
            .border_color(palette.rule());
        for (position, section) in Section::ALL.into_iter().enumerate() {
            list = list.child(self.tab(section, position, palette, window, cx));
        }
        list
    }

    fn tab(
        &self,
        section: Section,
        position: usize,
        palette: Palette,
        window: &Window,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let selected = section == self.section;
        let count = (!self.query.is_empty()).then(|| match section {
            Section::Settings(page) => self.visible(page).len(),
            Section::Shortcuts => self.visible_shortcuts(cx).len(),
        });
        let focus = &self.tabs[position];
        let rows = palette.rows;
        let tab = div()
            .id(("settings-page", position))
            .track_focus(focus)
            .role(Role::Tab)
            .aria_label(section.title())
            .aria_selected(selected)
            .aria_position_in_set(position + 1)
            .aria_size_of_set(Section::ALL.len())
            .cursor(CursorStyle::PointingHand)
            .relative()
            .h(px(34.0))
            .px_3()
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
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
            .active(move |style| style.bg(rows.pressed))
            .on_click(cx.listener(move |view, _: &ClickEvent, window, cx| {
                view.select_page(section, window, cx);
            }))
            .on_key_down(cx.listener(Self::page_key))
            .child(
                div()
                    .truncate()
                    .font_weight(if selected {
                        FontWeight::MEDIUM
                    } else {
                        FontWeight::NORMAL
                    })
                    .child(section.title()),
            )
            .children(count.map(|count| {
                div()
                    .flex_shrink_0()
                    .text_color(palette.muted())
                    .child(count.to_string())
            }));
        if selected {
            tab.child(indicator(rows.indicator))
        } else {
            tab.hover(move |style| style.bg(rows.hover))
        }
    }

    fn content(
        &self,
        page: Page,
        palette: Palette,
        window: &Window,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let visible = self.visible(page);
        let mut panel = div()
            .id("settings-panel")
            .role(Role::TabPanel)
            .aria_label(page.title())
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
                    .child(
                        div()
                            .text_size(px(18.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(page.title()),
                    )
                    .child(div().text_color(palette.muted()).child(page.summary())),
            );
        if visible.is_empty() {
            panel = panel.child(
                div()
                    .px_3()
                    .text_color(palette.muted())
                    .child(format!("No setting on this page matches “{}”.", self.query)),
            );
        }
        for setting in visible {
            panel = panel.child(self.row(setting, palette, window, cx));
        }
        panel
    }

    fn row(
        &self,
        setting: &'static Setting,
        palette: Palette,
        window: &Window,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let position = index(setting);
        let value = setting.value(self.model.read(cx).settings());
        let default = setting.default_value();
        let highlighted =
            !self.query.is_empty() && self.found.is_some_and(|found| std::ptr::eq(found, setting));
        let mut description = setting.description.to_owned();
        if let Some(name) = setting.neeview {
            if !description.is_empty() {
                description.push(' ');
            }
            description.push_str("NeeView: ");
            description.push_str(name);
        }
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
                    .child(setting.label),
            );
        if !setting.description.is_empty() {
            text = text.child(div().text_color(palette.muted()).child(setting.description));
        }
        text = text.child(
            div()
                .text_size(px(12.0))
                .text_color(palette.muted())
                .child(setting.path),
        );
        let mut heading = div().flex().items_start().gap_3().child(text);
        if value != default {
            heading = heading.child(self.reset(setting, &default, palette, cx));
        }
        let control = match setting.control {
            Control::Choice(choices) => self
                .choices(setting, choices, &value, palette, window, cx)
                .into_any_element(),
            Control::Toggle => self
                .toggle(
                    setting,
                    value == SettingValue::Bool(true),
                    palette,
                    window,
                    cx,
                )
                .into_any_element(),
            Control::Number(range) => self
                .number(setting, range, &value, palette, window, cx)
                .into_any_element(),
            Control::Color(presets) => self
                .color(setting, presets, &value, palette, window, cx)
                .into_any_element(),
        };
        let mut row = div()
            .id(("setting", position))
            .role(Role::Group)
            .aria_label(setting.label)
            .aria_description(description)
            .relative()
            .flex()
            .flex_col()
            .gap_2()
            .px_3()
            .py_3()
            .rounded_md()
            .child(heading)
            .child(control);
        if highlighted {
            row = row
                .bg(palette.rows.current)
                .child(indicator(palette.rows.indicator));
        }
        row
    }

    fn reset(
        &self,
        setting: &'static Setting,
        default: &SettingValue,
        palette: Palette,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let ink = palette.ink;
        let value = default.clone();
        div()
            .id(("reset", index(setting)))
            .track_focus(&self.resets[index(setting)])
            .role(Role::Button)
            .aria_label(format!(
                "Reset {} to {}",
                setting.label,
                describe(setting, default)
            ))
            .cursor(CursorStyle::PointingHand)
            .flex_shrink_0()
            .px_2()
            .h_7()
            .flex()
            .items_center()
            .rounded_md()
            .border(px(RING))
            .border_color(transparent_black())
            .hover(move |style| style.border_color(ink.opacity(alpha::HOVER_BORDER)))
            .focus_visible(move |style| style.border_color(ink))
            .on_click(cx.listener(move |view, _: &ClickEvent, window, cx| {
                // The button leaves with the custom value; its control stays.
                view.controls[index(setting)].focus(window, cx);
                view.edit(setting, value.clone(), cx);
            }))
            .child("Reset")
    }

    fn choices(
        &self,
        setting: &'static Setting,
        choices: &'static [Choice],
        value: &SettingValue,
        palette: Palette,
        window: &Window,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let position = index(setting);
        let focus = &self.controls[position];
        let focused = focus.is_focused(window);
        let mut group = div()
            .id(("choices", position))
            .track_focus(focus)
            .role(Role::RadioGroup)
            .aria_label(setting.label)
            .flex()
            .flex_wrap()
            .gap_1()
            .on_key_down(cx.listener(move |view, event, _, cx| {
                view.choice_key(setting, choices, event, cx);
            }));
        let known = choices.iter().any(|choice| *value == text(choice.value));
        let count = choices.len() + usize::from(!known);
        for (offset, choice) in choices.iter().enumerate() {
            let checked = *value == text(choice.value);
            let chip = chip(
                (position, offset),
                choice.label,
                checked,
                focused && checked,
                palette,
            )
            .aria_position_in_set(offset + 1)
            .aria_size_of_set(count)
            .on_click(cx.listener(move |view, _: &ClickEvent, window, cx| {
                view.controls[position].focus(window, cx);
                view.edit(setting, text(choice.value), cx);
            }));
            group = group.child(chip);
        }
        if let (false, SettingValue::Text(other)) = (known, value) {
            // A value upstream allows that this window does not offer yet.
            group = group.child(
                chip((position, count), other.clone(), true, focused, palette)
                    .aria_position_in_set(count)
                    .aria_size_of_set(count),
            );
        }
        group
    }

    fn toggle(
        &self,
        setting: &'static Setting,
        on: bool,
        palette: Palette,
        window: &Window,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let position = index(setting);
        let focus = &self.controls[position];
        let Palette { ink, surface, .. } = palette;
        let knob =
            div()
                .size(px(12.0))
                .rounded_full()
                .bg(if on { surface } else { palette.boundary() });
        div()
            .id(("toggle", position))
            .track_focus(focus)
            .role(Role::Switch)
            .aria_label(setting.label)
            .aria_toggled(if on { Toggled::True } else { Toggled::False })
            .cursor(CursorStyle::PointingHand)
            .self_start()
            .flex()
            .items_center()
            .gap_2()
            .on_click(cx.listener(move |view, _: &ClickEvent, window, cx| {
                view.controls[position].focus(window, cx);
                view.edit(setting, SettingValue::Bool(!on), cx);
            }))
            .child(
                div()
                    .p(px(1.0))
                    .rounded_full()
                    .border(px(RING))
                    .border_color(if focus.is_focused(window) {
                        ink
                    } else {
                        transparent_black()
                    })
                    .child(
                        div()
                            .w(px(36.0))
                            .h(px(20.0))
                            .px(px(2.0))
                            .flex()
                            .items_center()
                            .justify_start()
                            .rounded_full()
                            .border(px(1.5))
                            .border_color(if on { ink } else { palette.boundary() })
                            .bg(if on { ink } else { transparent_black() })
                            .child(if on { div().flex_1() } else { div() })
                            .child(knob),
                    ),
            )
            .child(
                div()
                    .text_color(palette.muted())
                    .child(if on { "On" } else { "Off" }),
            )
    }

    fn number(
        &self,
        setting: &'static Setting,
        range: Range,
        value: &SettingValue,
        palette: Palette,
        window: &Window,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let position = index(setting);
        let focus = &self.controls[position];
        let &SettingValue::Number(number) = value else {
            unreachable!("a number control shows a number");
        };
        let ink = palette.ink;
        let step = |label: &'static str, name: String, steps: i32| {
            div()
                .id((label, position))
                .role(Role::Button)
                .aria_label(name)
                .cursor(CursorStyle::PointingHand)
                .size(px(28.0))
                .flex()
                .items_center()
                .justify_center()
                .rounded_md()
                .border_1()
                .border_color(palette.boundary())
                .hover(move |style| style.border_color(ink))
                .on_click(cx.listener(move |view, _: &ClickEvent, window, cx| {
                    view.controls[position].focus(window, cx);
                    let next = range.step(number, steps);
                    view.edit(setting, SettingValue::Number(next), cx);
                }))
                .child(label)
        };
        div()
            .id(("number", position))
            .track_focus(focus)
            .role(Role::SpinButton)
            .aria_label(setting.label)
            .aria_value(range.format(number))
            .aria_numeric_value(number)
            .aria_min_numeric_value(range.min)
            .aria_max_numeric_value(range.max)
            .aria_numeric_value_step(range.step)
            .on_key_down(cx.listener(move |view, event, _, cx| {
                view.number_key(setting, range, event, cx);
            }))
            .flex()
            .items_center()
            .gap_1()
            .p(px(1.0))
            .self_start()
            .rounded_lg()
            .border(px(RING))
            .border_color(if focus.is_focused(window) {
                ink
            } else {
                transparent_black()
            })
            .child(step("−", format!("Decrease {}", setting.label), -1))
            .child(
                div()
                    .min_w(px(72.0))
                    .flex()
                    .justify_center()
                    .font_weight(FontWeight::MEDIUM)
                    .child(range.format(number)),
            )
            .child(step("+", format!("Increase {}", setting.label), 1))
    }

    /// Named swatches as a radio group, and a field for any `#RRGGBB`,
    /// applied on Enter or when it loses focus.
    fn color(
        &self,
        setting: &'static Setting,
        presets: &'static [Choice],
        value: &SettingValue,
        palette: Palette,
        window: &Window,
        cx: &Context<Self>,
    ) -> Div {
        let position = index(setting);
        let focus = &self.controls[position];
        let focused = focus.is_focused(window);
        let known = presets.iter().any(|preset| *value == text(preset.value));
        let mut swatches = div()
            .id(("swatches", position))
            .track_focus(focus)
            .role(Role::RadioGroup)
            .aria_label(setting.label)
            .flex()
            .flex_wrap()
            .gap_1()
            .rounded_lg()
            // With no preset checked, no chip can show the group's focus.
            .border(px(RING))
            .border_color(if focused && !known {
                palette.ink
            } else {
                transparent_black()
            })
            .on_key_down(cx.listener(move |view, event, _, cx| {
                view.choice_key(setting, presets, event, cx);
            }));
        for (offset, preset) in presets.iter().enumerate() {
            let checked = *value == text(preset.value);
            let chip = swatch_chip(
                (position, offset),
                preset.label,
                Some(paint(hex_color(preset.value))),
                checked,
                focused && checked,
                palette,
            )
            .aria_description(preset.value)
            .aria_position_in_set(offset + 1)
            .aria_size_of_set(presets.len())
            .on_click(cx.listener(move |view, _: &ClickEvent, window, cx| {
                view.controls[position].focus(window, cx);
                view.edit(setting, text(preset.value), cx);
            }));
            swatches = swatches.child(chip);
        }
        let field = self.hex[position]
            .as_ref()
            .expect("a colour setting has a field");
        let editing = field.read(cx).focus_handle(cx).is_focused(window);
        let current = match value {
            SettingValue::Text(spelling) => hex_color(spelling),
            _ => unreachable!("a colour is text"),
        };
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .child(swatches)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .size(px(28.0))
                            .rounded_md()
                            .border_1()
                            .border_color(palette.boundary())
                            .bg(paint(current)),
                    )
                    .child(
                        div()
                            .w(px(112.0))
                            .h(px(32.0))
                            .px_2()
                            .flex()
                            .items_center()
                            .rounded_md()
                            .border(px(RING))
                            .border_color(if editing {
                                palette.ink
                            } else {
                                palette.boundary()
                            })
                            .child(
                                Input::new(field)
                                    .appearance(false)
                                    .aria_label(format!("{} as #RRGGBB", setting.label)),
                            ),
                    ),
            )
    }

    fn footer(&self, palette: Palette, cx: &Context<Self>) -> Div {
        let model = self.model.read(cx);
        let file = match self.section {
            Section::Settings(_) => model.file(),
            Section::Shortcuts => model.keymap_file(),
        };
        let saved = match file {
            Some(path) => format!("Saved to {}", path.display()),
            None => {
                "Changes last until Leafturn closes. Start it with --settings to keep them.".into()
            }
        };
        let mut footer = div()
            .flex()
            .flex_col()
            .gap_1()
            .px_4()
            .py_2()
            .border_t_1()
            .border_color(palette.rule())
            .text_size(px(12.0))
            .text_color(palette.muted());
        if let Some(error) = &self.error {
            footer = footer.child(
                div()
                    .id("settings-error")
                    .role(Role::Alert)
                    .aria_label(error.clone())
                    .text_color(palette.ink)
                    .child(error.clone()),
            );
        }
        footer.child(
            div()
                .flex()
                .justify_between()
                .gap_4()
                .child(div().min_w_0().truncate().child(saved))
                .child(div().flex_shrink_0().child("Esc closes")),
        )
    }
}

/// One choice of a radio group: an ink tile when checked, with a ring one
/// pixel outside it while the group has keyboard focus.
fn chip(
    id: (usize, usize),
    label: impl Into<SharedString>,
    checked: bool,
    ring: bool,
    palette: Palette,
) -> Stateful<Div> {
    swatch_chip(id, label, None, checked, ring, palette)
}

/// A [`chip`] that leads with a square of `swatch`, outlined so that it
/// shows on the surface and on the checked ink tile alike.
fn swatch_chip(
    id: (usize, usize),
    label: impl Into<SharedString>,
    swatch: Option<Hsla>,
    checked: bool,
    ring: bool,
    palette: Palette,
) -> Stateful<Div> {
    let Palette { ink, surface, .. } = palette;
    let label = label.into();
    let (group, offset) = id;
    let chip = div()
        .id(("choice", group * 64 + offset))
        .role(Role::RadioButton)
        .aria_label(label.clone())
        .aria_toggled(if checked {
            Toggled::True
        } else {
            Toggled::False
        })
        .cursor(CursorStyle::PointingHand)
        .p(px(1.0))
        .rounded_lg()
        .border(px(RING))
        .border_color(if ring { ink } else { transparent_black() })
        .child(
            div()
                .h(px(28.0))
                .px_3()
                .flex()
                .items_center()
                .gap_2()
                .rounded_md()
                .border_1()
                .border_color(if checked { ink } else { palette.rule() })
                .bg(if checked { ink } else { transparent_black() })
                .text_color(if checked { surface } else { ink })
                .hover(move |style| {
                    if checked {
                        style
                    } else {
                        style.border_color(ink.opacity(alpha::HOVER_BORDER))
                    }
                })
                .font_weight(if checked {
                    FontWeight::MEDIUM
                } else {
                    FontWeight::NORMAL
                })
                .children(swatch.map(|color| {
                    div()
                        .size(px(14.0))
                        .flex_shrink_0()
                        .rounded_sm()
                        .border_1()
                        .border_color(if checked { surface } else { palette.boundary() })
                        .bg(color)
                }))
                .child(label),
        );
    if ring {
        // The focused group's checked choice is what assistive technology reads.
        chip.aria_active_descendant()
    } else {
        chip
    }
}

/// The bar beside the current page tab or the found setting, inside its
/// reserved focus ring.
fn indicator(color: Hsla) -> Div {
    div()
        .absolute()
        .left(px(4.0 - RING))
        .top(px(8.0 - RING))
        .bottom(px(8.0 - RING))
        .w(px(3.0))
        .rounded_full()
        .bg(color)
}

/// A value as its control names it.
fn describe(setting: &Setting, value: &SettingValue) -> String {
    match (setting.control, value) {
        (Control::Choice(choices), SettingValue::Text(spelling)) => choices
            .iter()
            .find(|choice| choice.value == spelling)
            .map_or_else(|| spelling.clone(), |choice| choice.label.to_owned()),
        (Control::Number(range), SettingValue::Number(number)) => range.format(*number),
        (Control::Color(presets), SettingValue::Text(spelling)) => presets
            .iter()
            .find(|preset| preset.value == spelling)
            .map_or_else(|| spelling.clone(), |preset| preset.label.to_owned()),
        (_, SettingValue::Bool(true)) => "On".into(),
        (_, SettingValue::Bool(false)) => "Off".into(),
        _ => unreachable!("controls edit values of their own kind"),
    }
}

/// An opaque colour from a `#RRGGBB` value the catalogue has validated.
fn hex_color(value: &str) -> [u8; 4] {
    let digits = value.trim_start_matches('#');
    let channel = |at: usize| {
        digits
            .get(at..at + 2)
            .and_then(|pair| u8::from_str_radix(pair, 16).ok())
            .unwrap_or(0)
    };
    [channel(0), channel(2), channel(4), 255]
}

fn text(value: &str) -> SettingValue {
    SettingValue::Text(value.into())
}

fn index(setting: &Setting) -> usize {
    catalog::all()
        .iter()
        .position(|catalogued| std::ptr::eq(catalogued, setting))
        .expect("the window shows catalogued settings")
}

/// Gives the Kit search field the reader theme's ink, caret and selection.
/// Colours the Kit text fields, the settings search and the command palette's
/// field, from `theme`.
pub(in crate::reader) fn style_search(theme: &ReaderTheme, cx: &mut App) {
    let palette = Palette::new(theme);
    let selection = paint(theme.color(ColorToken::ListCurrentBackground));
    KitTheme::update(cx, |kit| {
        kit.colors.foreground = palette.ink;
        kit.colors.muted_foreground = palette.muted();
        kit.colors.caret = palette.ink;
        kit.colors.selection = selection;
        kit.colors.background = palette.surface;
        kit.colors.input = palette.boundary();
    });
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
