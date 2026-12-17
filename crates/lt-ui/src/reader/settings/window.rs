//! The searchable settings window. Its pages, rows and controls come from the
//! settings catalogue alone, and its colours from the reader that opened it.
//! Shortcuts lists and edits the keymap, and a last page, Scripts, reviews
//! the profile's scripts.

mod scripts;
mod shortcuts;

pub use shortcuts::SubTab;

use gpui_kit::{
    Anchor, AnchoredPositionMode, AnyWindowHandle, App, AppContext as _, Bounds, ClickEvent,
    Context, CursorStyle, Div, Entity, FocusHandle, Focusable as _, FontWeight, Global, Hsla,
    InteractiveElement as _, IntoElement, KeyDownEvent, MouseButton, MouseDownEvent,
    ParentElement as _, Render, Role, ScrollHandle, SharedString, Stateful,
    StatefulInteractiveElement as _, Styled as _, Subscription, TitlebarOptions, Toggled,
    WeakEntity, Window, WindowBounds, WindowHandle, WindowOptions, anchored,
    component::Theme as KitTheme,
    component::input::{Input, InputEvent, InputState},
    deferred, div, point, px, size, svg, transparent_black,
};
use lt_input::{Key, Modifiers, Trigger};
use lt_settings::native::catalog::{self, Choice, Control, Page, Range, Setting, SettingValue};
use lt_theme::{BackgroundMode, ColorToken, ReaderTheme, ThemeType};

use super::{KeymapEdited, SettingEdited, SettingsModel};
use crate::i18n::{self, mirror_row};
use crate::reader::{
    ReaderView, composition,
    page_list::RowColors,
    theme::{alpha, built_in_theme, is_dark, paint},
};

const NAV_WIDTH: f32 = 184.0;
/// Width of the menu of shades beside a canvas choice.
const SHADE_MENU_WIDTH: f32 = 248.0;
/// Width of keyboard focus rings. Controls reserve it.
const RING: f32 = 2.0;
const CHEVRON: &[u8] = include_bytes!("../../../data/icons/chevron-down.svg");

/// The pages of the window: the catalogue's, then Shortcuts and Scripts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Section {
    /// A page of catalogued settings.
    Settings(Page),
    /// The keymap editor.
    Shortcuts,
    /// The profile's scripts and their reviews.
    Scripts,
}

impl Section {
    /// Every section, in tab order.
    pub const ALL: [Self; Page::ALL.len() + 2] = {
        let mut all = [Self::Shortcuts; Page::ALL.len() + 2];
        let mut position = 0;
        while position < Page::ALL.len() {
            all[position] = Self::Settings(Page::ALL[position]);
            position += 1;
        }
        all[Page::ALL.len()] = Self::Shortcuts;
        all[Page::ALL.len() + 1] = Self::Scripts;
        all
    };

    /// The tab's name.
    #[must_use]
    pub const fn title(self) -> &'static str {
        match self {
            Self::Settings(page) => page.title(),
            Self::Shortcuts => "Shortcuts",
            Self::Scripts => "Scripts",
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
    /// The setting whose edit was refused, and why.
    refused: Option<(&'static Setting, String)>,
    /// The colour setting whose menu of shades is open beside the choice it
    /// refines.
    shade: Option<&'static Setting>,
    /// The open shade menu. Focus leaving it closes it.
    menu: FocusHandle,
    /// The open shade menu's named shades.
    presets: FocusHandle,
    /// Where the chips of a choice with shades were laid out, for tests to
    /// click them.
    #[cfg(test)]
    chips: ScrollHandle,
    /// Where the open shade menu's named shades were laid out, for tests to
    /// click them.
    #[cfg(test)]
    shade_rows: ScrollHandle,
    /// Where the open shade menu's parts were laid out, Reset last.
    #[cfg(test)]
    shade_parts: ScrollHandle,
    /// Where the open recorder's pad and Cancel button were laid out.
    #[cfg(test)]
    recorder_parts: ScrollHandle,
    tabs: [FocusHandle; Section::ALL.len()],
    /// One focus handle per catalogued setting, for its control: for a
    /// colour that refines a choice, the button that opens its menu.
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
    /// The Scripts page's selection and controls.
    scripts: scripts::State,
    /// Redraws the Scripts page as the profile's registry changes.
    _scripts_subscription: Option<Subscription>,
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
                title: Some(settings_title().into()),
                ..TitlebarOptions::default()
            }),
            app_id: Some(lt_platform::APP_ID.to_owned()),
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
        let menu = cx.focus_handle();
        let mut subscriptions = vec![
            cx.subscribe_in(
                &search,
                window,
                |view, search, event: &InputEvent, window, cx| match event {
                    InputEvent::Change => {
                        let query = search.read(cx).value().to_string();
                        view.set_query(&query, window, cx);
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
                    if setting.path == "System.Language" {
                        window.set_window_title(&settings_title());
                        view.set_query(&view.query.clone(), window, cx);
                    }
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
            // A write of the shortcuts finished, well or badly: the footer
            // says which.
            cx.observe(&model, |_, _, cx| cx.notify()),
            cx.observe_window_appearance(window, |view, window, cx| {
                let theme = view.model.read(cx).settings().theme;
                if view.opener.upgrade().is_none() && theme == ThemeType::System {
                    view.restyle(built_in_theme(theme, is_dark(window.appearance())), cx);
                }
            }),
            // The keyboard left the menu of shades without the window
            // moving it, as when the window loses activation: the menu
            // closes.
            cx.on_focus_out(&menu, window, |view, _, window, cx| {
                // Losing activation leaves the keyboard in the menu. It goes
                // back to the button, as when the menu closes any other way.
                let kept = view.in_shade_menu(window, cx);
                let Some(shade) = view.leave_shade(window, cx) else {
                    return;
                };
                if kept {
                    view.controls[index(shade)].focus(window, cx);
                }
                // Focus events come as the window draws, when a notification
                // asks for no frame, and the frame being drawn still shows
                // the menu and the backdrop that takes clicks. Once the draw
                // is done, the window asks for the frame that paints it away.
                cx.defer_in(window, |_, _, cx| cx.notify());
            }),
        ];
        for (setting, field) in catalog::all().iter().zip(&hex) {
            let Some(field) = field else { continue };
            subscriptions.push(cx.subscribe_in(
                field,
                window,
                move |view, field, event: &InputEvent, window, cx| {
                    let pressed = matches!(event, InputEvent::PressEnter { .. });
                    if pressed || matches!(event, InputEvent::Blur) {
                        // A preedit is not part of the colour.
                        composition::cancel(field, window, cx);
                        view.commit_colour(setting, field, pressed, window, cx);
                    }
                },
            ));
        }
        // While an input method composes in the field that has the keyboard,
        // it owns every key.
        let typing: Vec<_> = std::iter::once(search.clone())
            .chain(hex.iter().flatten().cloned())
            .collect();
        subscriptions.push(composition::intercept(
            window.window_handle(),
            move |_, _| typing.clone(),
            cx,
        ));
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
            refused: None,
            shade: None,
            menu,
            presets: cx.focus_handle(),
            #[cfg(test)]
            chips: ScrollHandle::new(),
            #[cfg(test)]
            shade_rows: ScrollHandle::new(),
            #[cfg(test)]
            shade_parts: ScrollHandle::new(),
            #[cfg(test)]
            recorder_parts: ScrollHandle::new(),
            // Arrows move between pages; Tab enters at the selected one.
            tabs: std::array::from_fn(|_| cx.focus_handle()),
            controls: (0..count).map(|_| focus(cx)).collect(),
            resets: (0..count).map(|_| focus(cx)).collect(),
            hex,
            scroll: ScrollHandle::new(),
            opener: reader.downgrade(),
            reader: None,
            shortcuts: shortcuts::State::new(cx),
            scripts: scripts::State::new(cx),
            _scripts_subscription: None,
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
    fn set_query(&mut self, query: &str, window: &mut Window, cx: &mut Context<Self>) {
        query.trim().clone_into(&mut self.query);
        self.found = catalog::search(&self.query).first().copied();
        let rows = self.visible_shortcuts(cx);
        // The page answers on the sub-tab shown while that has a match, else
        // on the kind that does.
        let route = self.routed_tab(cx);
        let page_matches = self.shortcut_counts(cx)[route.index()] > 0;
        let on_other_sub_tab =
            self.section == Section::Shortcuts && self.shortcuts.tab != SubTab::Keys;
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
            && !on_other_sub_tab
            && rows.first().is_some_and(|row| {
                self.query
                    .parse::<Trigger>()
                    .is_ok_and(|key| row.triggers.contains(&key))
            });
        if answers_key {
            if self.section != Section::Shortcuts {
                self.shortcuts.tab = SubTab::Keys;
            }
            self.section = Section::Shortcuts;
            self.scroll.scroll_to_item(0);
        } else if self.query.is_empty() || (self.section == Section::Shortcuts && page_matches) {
            if !self.query.is_empty() && route != self.shortcuts.tab {
                self.shortcuts.drop_recording();
                self.shortcuts.tab = route;
            }
            self.scroll.scroll_to_item(0);
        } else if let Some(found) = self.found {
            self.section = Section::Settings(found.page);
            self.reveal(found.row());
        } else if page_matches {
            if route != self.shortcuts.tab {
                self.shortcuts.drop_recording();
                self.shortcuts.tab = route;
            }
            self.section = Section::Shortcuts;
            self.scroll.scroll_to_item(0);
        }
        // A recording whose row is no longer shown ends.
        if self.section != Section::Shortcuts {
            self.shortcuts.drop_recording();
        }
        self.drop_hidden_recordings(&rows, cx);
        // A shade menu whose row is no longer shown closes.
        if self.shade.is_some_and(|shade| !self.shows(shade.row())) {
            self.leave_shade(window, cx);
        }
        cx.notify();
    }

    fn clear_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search
            .update(cx, |search, cx| search.set_value("", window, cx));
        self.set_query("", window, cx);
        self.reveal_focus(window, cx);
    }

    /// The rows a page shows: all of them, or those matching the search
    /// by their setting or a shade it offers.
    fn visible(&self, page: Page) -> Vec<&'static Setting> {
        page.rows()
            .filter(|setting| self.query.is_empty() || setting.row_matches(&self.query))
            .collect()
    }

    /// Whether `row` is on the page shown and matches the search.
    fn shows(&self, row: &'static Setting) -> bool {
        self.section == Section::Settings(row.page)
            && self
                .visible(row.page)
                .iter()
                .any(|visible| std::ptr::eq(*visible, row))
    }

    /// The row the search highlights: the best match's own, or the row of
    /// the choice it refines.
    fn highlighted(&self) -> Option<&'static Setting> {
        self.found
            .filter(|_| !self.query.is_empty())
            .map(Setting::row)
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

    /// Scrolls the row whose control, shade button or reset button has focus
    /// into view.
    fn reveal_focus(&self, window: &Window, cx: &App) {
        let Section::Settings(page) = self.section else {
            self.reveal_shortcut_focus(window, cx);
            return;
        };
        let focused = self.visible(page).into_iter().position(|row| {
            std::iter::once(row)
                .chain(row.refinements())
                .any(|setting| {
                    let position = index(setting);
                    self.controls[position].is_focused(window)
                        || self.resets[position].is_focused(window)
                })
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
        self.reveal(found.row());
        // A shade's control is the button that opens its menu.
        self.controls[index(found)].focus(window, cx);
        cx.notify();
    }

    fn select_page(&mut self, section: Section, window: &mut Window, cx: &mut Context<Self>) {
        // The keyboard goes to the page tabs, so an open shade menu closes.
        self.leave_shade(window, cx);
        if section != Section::Shortcuts {
            self.shortcuts.drop_recording();
        }
        if section == Section::Scripts && self.section != Section::Scripts {
            self.scripts_opened(cx);
        }
        self.section = section;
        self.scroll.scroll_to_item(0);
        self.tabs[section.index()].focus(window, cx);
        cx.notify();
    }

    /// Changes a setting, or shows why it cannot. Returns whether it changed.
    fn edit(
        &mut self,
        setting: &'static Setting,
        value: SettingValue,
        cx: &mut Context<Self>,
    ) -> bool {
        let result = self
            .model
            .update(cx, |model, cx| model.edit(setting, value, cx));
        self.error = result
            .as_ref()
            .err()
            .map(|issue| format!("{}: {issue}", setting.localized_label()));
        self.refused = result.err().map(|issue| (setting, issue.to_string()));
        cx.notify();
        self.error.is_none()
    }

    /// Chooses a shade from its menu: the colour, then the choice it refines,
    /// so the canvas shows what was picked.
    /// Its field shows the shade at once, so that the field leaving focus
    /// as the menu closes does not apply what it held before.
    fn choose_shade(
        &mut self,
        shade: &'static Setting,
        value: SettingValue,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.edit(shade, value, cx) {
            self.show_saved(shade, window, cx);
            self.select_refined(shade, cx);
        }
    }

    /// Shows the saved colour in `setting`'s field, as the file spells it.
    fn show_saved(&self, setting: &'static Setting, window: &mut Window, cx: &mut App) {
        if let (Some(field), SettingValue::Text(saved)) = (
            &self.hex[index(setting)],
            setting.value(self.model.read(cx).settings()),
        ) && *field.read(cx).value() != *saved
        {
            field.update(cx, |field, cx| field.set_value(saved, window, cx));
        }
    }

    /// Drops the refusal of an edit of `setting`, and its message.
    fn forget_refusal(&mut self, setting: &'static Setting) {
        let Some((refused, issue)) = self
            .refused
            .take_if(|(refused, _)| std::ptr::eq(*refused, setting))
        else {
            return;
        };
        if self.error.as_deref() == Some(format!("{}: {issue}", refused.localized_label()).as_str())
        {
            self.error = None;
        }
    }

    /// Shows the saved colour in `setting`'s field again and drops a refusal
    /// of what it held.
    fn restore_colour(&mut self, setting: &'static Setting, window: &mut Window, cx: &mut App) {
        self.show_saved(setting, window, cx);
        self.forget_refusal(setting);
    }

    /// Settles the field of a shade whose menu just closed: a colour it
    /// holds is applied, and anything else gives way to the saved colour, so
    /// no unapplied text or refusal outlives the menu.
    fn settle_shade(
        &mut self,
        shade: &'static Setting,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let field = self.hex[index(shade)].clone().expect("a shade has a field");
        composition::cancel(&field, window, cx);
        self.commit_colour(shade, &field, false, window, cx);
    }

    /// Selects the choice `shade` refines, unless it is selected already.
    fn select_refined(&mut self, shade: &'static Setting, cx: &mut Context<Self>) {
        let refines = shade.refines.expect("a shade refines a choice");
        let owner = shade.row();
        let choice = text(refines.choice);
        if owner.value(self.model.read(cx).settings()) != choice {
            self.edit(owner, choice, cx);
        }
    }

    /// Opens the menu of shades beside the choice `shade` refines, with the
    /// keyboard on its named shades.
    fn open_shade(&mut self, shade: &'static Setting, window: &mut Window, cx: &mut Context<Self>) {
        self.shade = Some(shade);
        self.presets.focus(window, cx);
        cx.notify();
    }

    /// Closes the menu of shades, settles its field and gives the keyboard
    /// back to the button that opened it.
    fn close_shade(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(shade) = self.leave_shade(window, cx) {
            self.controls[index(shade)].focus(window, cx);
        }
    }

    /// Closes the menu of shades and settles its field, leaving the
    /// keyboard to whatever takes it next. Returns the shade it showed.
    fn leave_shade(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<&'static Setting> {
        let shade = self.shade.take()?;
        self.settle_shade(shade, window, cx);
        cx.notify();
        Some(shade)
    }

    /// Whether the keyboard is in the open shade menu. The frame last drawn
    /// knows every part of the menu, down to the frame of its field, but
    /// may not show the menu yet, or a Reset the colour just brought; the
    /// named shades, the field and Reset are asked by their focus handles.
    fn in_shade_menu(&self, window: &Window, cx: &App) -> bool {
        let Some(shade) = self.shade else {
            return false;
        };
        let position = index(shade);
        let field = self.hex[position].as_ref().expect("a shade has a field");
        self.menu.contains_focused(window, cx)
            || self.presets.is_focused(window)
            || self.resets[position].is_focused(window)
            || field.read(cx).focus_handle(cx).is_focused(window)
    }

    /// Closes the menu of shades and drops what its field holds unapplied.
    fn dismiss_shade(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(shade) = self.shade else { return };
        self.restore_colour(shade, window, cx);
        self.close_shade(window, cx);
    }

    /// The open shade menu's parts in Tab order: the named shades, the
    /// field and, for a shade that is not the default, Reset.
    fn shade_menu_stops(&self, shade: &'static Setting, cx: &App) -> Vec<FocusHandle> {
        let position = index(shade);
        let field = self.hex[position]
            .as_ref()
            .expect("a shade has a field")
            .read(cx)
            .focus_handle(cx);
        let mut stops = vec![self.presets.clone(), field];
        if !shade.is_default(self.model.read(cx).settings()) {
            stops.push(self.resets[position].clone());
        }
        stops
    }

    /// Moves the keyboard round the open shade menu's parts, which keep it
    /// until Escape, a choice or a click elsewhere closes the menu.
    fn cycle_shade_menu(&mut self, backwards: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(shade) = self.shade else { return };
        // Leaving the field applies it first, since a colour that is or is
        // not the default changes whether Reset is one of the stops.
        let field = self.hex[index(shade)].clone().expect("a shade has a field");
        if field.read(cx).focus_handle(cx).is_focused(window) {
            composition::cancel(&field, window, cx);
            self.commit_colour(shade, &field, false, window, cx);
        }
        let stops = self.shade_menu_stops(shade, cx);
        let count = stops.len();
        let next = match stops.iter().position(|stop| stop.is_focused(window)) {
            Some(current) if backwards => (current + count - 1) % count,
            Some(current) => (current + 1) % count,
            None => 0,
        };
        stops[next].focus(window, cx);
        cx.notify();
    }

    /// Applies a colour field's text. A spelling of the colour already saved
    /// changes nothing but the field, which shows it as the file does, and
    /// clears a refusal it corrects. Enter in a shade's field also selects
    /// the choice it refines and closes its menu once the colour is valid.
    /// A refusal shows beside the open menu's field; with the menu closed
    /// it has nowhere to show, so the field shows the saved colour again.
    fn commit_colour(
        &mut self,
        setting: &'static Setting,
        field: &Entity<InputState>,
        pressed: bool,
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
        let changed = value != setting.value(self.model.read(cx).settings());
        if !changed {
            self.restore_colour(setting, window, cx);
        } else if !self.edit(setting, value, cx) {
            if self.shade != Some(setting) {
                self.restore_colour(setting, window, cx);
            }
            return;
        }
        // A new colour, or Enter on the saved one, picks the choice it refines.
        if changed || pressed {
            self.select_refined(setting, cx);
        }
        if pressed && self.shade == Some(setting) {
            self.close_shade(window, cx);
        }
        cx.notify();
    }

    /// Whether the field that has the keyboard has an input-method
    /// composition open. The keys are the engine's then.
    fn composing(&self, window: &mut Window, cx: &mut App) -> bool {
        std::iter::once(&self.search)
            .chain(self.hex.iter().flatten())
            .any(|field| {
                field.read(cx).focus_handle(cx).is_focused(window)
                    && composition::composing(field, window, cx)
            })
    }

    fn capture_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.composing(window, cx) {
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
        let tab = !modifiers.control && !modifiers.alt && !modifiers.platform;
        let in_menu = self.in_shade_menu(window, cx);
        match event.keystroke.key.as_str() {
            // Escape closes an open shade menu, not the window.
            "escape" if plain && self.shade.is_some() => self.dismiss_shade(window, cx),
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
                // The keyboard leaves an open shade menu, which closes.
                self.leave_shade(window, cx);
                self.search
                    .update(cx, |search, cx| search.focus(window, cx));
            }
            // Tab goes round an open shade menu, which keeps the keyboard.
            "tab" if tab && in_menu => self.cycle_shade_menu(modifiers.shift, window, cx),
            // From a sub-tab, Tab goes into the page and Shift+Tab back to its tab.
            "tab" if tab && self.section == Section::Shortcuts && self.sub_tab_focused(window) => {
                if modifiers.shift {
                    self.tabs[self.section.index()].focus(window, cx);
                } else {
                    window.focus_next(cx);
                }
                self.reveal_focus(window, cx);
            }
            "tab" if tab => {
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
        let inward = if i18n::ui_direction().is_rtl() {
            "left"
        } else {
            "right"
        };
        let next = match event.keystroke.key.as_str() {
            // Enter the kinds of shortcut by moving towards the pane.
            key if key == inward
                && self.section == Section::Shortcuts
                && self.tabs[Section::Shortcuts.index()].is_focused(window) =>
            {
                self.focus_sub_tab(window, cx);
                cx.stop_propagation();
                return;
            }
            "up" => current.saturating_sub(1),
            "down" => (current + 1).min(last),
            "home" => 0,
            "end" => last,
            _ => return,
        };
        self.select_page(Section::ALL[next], window, cx);
        cx.stop_propagation();
    }

    /// Arrows and Home and End move a radio group's choice. Keys typed in
    /// a shade button or menu inside the group are theirs.
    fn choice_key(
        &mut self,
        setting: &'static Setting,
        choices: &'static [Choice],
        event: &KeyDownEvent,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if event.keystroke.modifiers.modified() || !self.controls[index(setting)].is_focused(window)
        {
            return;
        }
        let value = setting.value(self.model.read(cx).settings());
        let current = choices
            .iter()
            .position(|choice| value == text(choice.value));
        let last = choices.len() - 1;
        let key = event.keystroke.key.as_str();
        let key = match (key, i18n::ui_direction().is_rtl()) {
            ("left", true) => "right",
            ("right", true) => "left",
            _ => key,
        };
        let next = match (key, current) {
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

    /// Down, Up and Alt-Down open a shade's menu from its button. Enter and
    /// Space click it.
    fn shade_button_key(
        &mut self,
        shade: &'static Setting,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let modifiers = event.keystroke.modifiers;
        let alone = !modifiers.control && !modifiers.platform && !modifiers.shift;
        if !self.controls[index(shade)].is_focused(window)
            || !alone
            || !matches!(event.keystroke.key.as_str(), "down" | "up")
        {
            return;
        }
        self.open_shade(shade, window, cx);
        cx.stop_propagation();
    }

    /// The arrows and Home and End choose among the menu's named shades at
    /// once; Enter and Space keep the shade, select its choice and close.
    fn shade_key(
        &mut self,
        shade: &'static Setting,
        presets: &'static [Choice],
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.keystroke.modifiers.modified() || !self.presets.is_focused(window) {
            return;
        }
        let value = shade.value(self.model.read(cx).settings());
        let current = presets
            .iter()
            .position(|preset| value == text(preset.value));
        let last = presets.len() - 1;
        let next = match (event.keystroke.key.as_str(), current) {
            ("enter" | "space", _) => {
                self.select_refined(shade, cx);
                self.close_shade(window, cx);
                cx.stop_propagation();
                return;
            }
            ("up" | "left", Some(0)) => last,
            ("up" | "left", Some(index)) => index - 1,
            ("down" | "right", Some(index)) if index < last => index + 1,
            ("down" | "right", _) | ("home", _) => 0,
            ("up" | "left", None) | ("end", _) => last,
            _ => return,
        };
        self.choose_shade(shade, text(presets[next].value), window, cx);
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
            .aria_label(i18n::SETTINGS.shared())
            .size_full()
            .flex()
            .flex_col()
            .bg(palette.surface)
            .text_color(palette.ink)
            .text_size(px(13.0))
            .capture_key_down(cx.listener(Self::capture_key))
            .child(self.search_bar(palette, window, cx))
            .child(
                mirror_row(div().flex().flex_1().min_h_0())
                    .child(self.navigation(palette, window, cx))
                    .child(match self.section {
                        Section::Settings(page) => {
                            self.content(page, palette, window, cx).into_any_element()
                        }
                        Section::Shortcuts => {
                            self.shortcuts_page(palette, window, cx).into_any_element()
                        }
                        Section::Scripts => {
                            self.scripts_page(palette, window, cx).into_any_element()
                        }
                    }),
            )
            .child(self.footer(palette, cx))
    }
}

impl SettingsWindow {
    fn search_bar(&self, palette: Palette, window: &Window, cx: &Context<Self>) -> Div {
        let focused = self.search.read(cx).focus_handle(cx).is_focused(window);
        let status = self.status(cx);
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

    /// How many rows and shortcuts the search shows, or nothing without one.
    fn status(&self, cx: &App) -> String {
        if self.query.is_empty() {
            return String::new();
        }
        let rows: usize = Page::ALL.iter().map(|page| self.visible(*page).len()).sum();
        match rows + self.shortcut_match_count(cx) {
            0 => "No matches".into(),
            1 => "1 match".into(),
            count => format!("{count} matches"),
        }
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
            .border_color(palette.rule());
        list = if i18n::ui_direction().is_rtl() {
            list.border_l_1()
        } else {
            list.border_r_1()
        };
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
            Section::Shortcuts => self.shortcut_match_count(cx),
            // The search covers settings and shortcuts.
            Section::Scripts => 0,
        });
        let focus = &self.tabs[position];
        let rows = palette.rows;
        let title = match section {
            Section::Settings(page) => SharedString::from(page.localized_title().into_owned()),
            Section::Shortcuts | Section::Scripts => section.title().into(),
        };
        let tab = mirror_row(div().flex())
            .id(("settings-page", position))
            .track_focus(focus)
            .role(Role::Tab)
            .aria_label(title.clone())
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
                    .child(title),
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
        let title = SharedString::from(page.localized_title().into_owned());
        let mut panel = div()
            .id("settings-panel")
            .role(Role::TabPanel)
            .aria_label(title.clone())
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
                            .child(title),
                    )
                    .child(
                        div()
                            .text_color(palette.muted())
                            .child(page.localized_summary()),
                    ),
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
        let highlighted = self
            .highlighted()
            .is_some_and(|row| std::ptr::eq(row, setting));
        let summary = setting.localized_description();
        let mut description = summary.to_owned();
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
                    .child(setting.localized_label()),
            );
        if !summary.is_empty() {
            text = text.child(div().text_color(palette.muted()).child(summary));
        }
        text = text.child(
            div()
                .text_size(px(12.0))
                .text_color(palette.muted())
                .child(setting.path),
        );
        let mut heading = mirror_row(div().flex().items_start().gap_3()).child(text);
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
            Control::Color(_) => unreachable!("a colour refines a choice, whose row shows it"),
        };
        let mut row = div()
            .id(("setting", position))
            .role(Role::Group)
            .aria_label(setting.localized_label())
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
                setting.localized_label(),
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
        let mut group = mirror_row(div().flex())
            .id(("choices", position))
            .track_focus(focus)
            .role(Role::RadioGroup)
            .aria_label(setting.localized_label())
            .flex()
            .flex_wrap()
            .gap_1()
            .on_key_down(cx.listener(move |view, event, window, cx| {
                view.choice_key(setting, choices, event, window, cx);
            }));
        #[cfg(test)]
        if setting.refinements().next().is_some() {
            group = group.track_scroll(&self.chips);
        }
        let known = choices.iter().any(|choice| *value == text(choice.value));
        let count = choices.len() + usize::from(!known);
        for (offset, choice) in choices.iter().enumerate() {
            if let Some(shade) = setting.refinement(choice.value) {
                group = group.child(self.shade_chip(shade, count, palette, window, cx));
                continue;
            }
            let checked = *value == text(choice.value);
            let chip = chip(
                (position, offset),
                setting.localized_choice_label(choice),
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
            .aria_label(setting.localized_label())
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
            .aria_label(setting.localized_label())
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
            .child(step(
                "−",
                format!("Decrease {}", setting.localized_label()),
                -1,
            ))
            .child(
                div()
                    .min_w(px(72.0))
                    .flex()
                    .justify_center()
                    .font_weight(FontWeight::MEDIUM)
                    .child(range.format(number)),
            )
            .child(step(
                "+",
                format!("Increase {}", setting.localized_label()),
                1,
            ))
    }

    /// A choice that a colour refines, in one tile: the choice as a radio
    /// button, and a button that shows the colour and opens its menu.
    /// `count` is the size of the group the choice is in.
    fn shade_chip(
        &self,
        shade: &'static Setting,
        count: usize,
        palette: Palette,
        window: &Window,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let Palette { ink, surface, .. } = palette;
        let setting = shade.row();
        let (Control::Choice(choices), Some(refines)) = (setting.control, shade.refines) else {
            unreachable!("a shade refines a choice");
        };
        let (offset, choice) = choices
            .iter()
            .enumerate()
            .find(|(_, choice)| choice.value == refines.choice)
            .expect("the refined choice is offered");
        let group = index(setting);
        let position = index(shade);
        let settings = self.model.read(cx).settings();
        let checked = setting.value(settings) == text(choice.value);
        let ring = checked && self.controls[group].is_focused(window);
        let open = self.shade == Some(shade);
        // On the checked ink tile the button's marks are surface-coloured.
        let mark = if checked { surface } else { ink };
        let radio = div()
            .id(("choice", group * 64 + offset))
            .role(Role::RadioButton)
            .aria_label(setting.localized_choice_label(choice))
            .aria_toggled(toggled(checked))
            .aria_position_in_set(offset + 1)
            .aria_size_of_set(count)
            .cursor(CursorStyle::PointingHand)
            .h_full()
            .pl_3()
            .pr_2()
            .flex()
            .items_center()
            .on_click(cx.listener(move |view, _: &ClickEvent, window, cx| {
                view.controls[group].focus(window, cx);
                view.edit(setting, text(choice.value), cx);
            }))
            .child(setting.localized_choice_label(choice));
        let radio = if ring {
            radio.aria_active_descendant()
        } else {
            radio
        };
        let tile = div()
            .h(px(28.0))
            .flex()
            .items_center()
            .rounded_md()
            .border_1()
            .border_color(if checked { ink } else { palette.rule() })
            .bg(if checked { ink } else { transparent_black() })
            .text_color(mark)
            .font_weight(if checked {
                FontWeight::MEDIUM
            } else {
                FontWeight::NORMAL
            })
            .child(radio)
            .child(div().w(px(1.0)).h(px(16.0)).bg(mark.opacity(alpha::RULE)))
            .child(self.shade_button(shade, checked, palette, window, cx));
        let tile = if checked {
            tile
        } else {
            tile.hover(move |style| style.border_color(ink.opacity(alpha::HOVER_BORDER)))
        };
        let chip = div()
            .id(("shade-chip", position))
            .relative()
            .p(px(1.0))
            .rounded_lg()
            .border(px(RING))
            .border_color(if ring { ink } else { transparent_black() })
            .child(tile);
        if open {
            chip.child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .child(deferred(self.shade_backdrop(window, cx)).with_priority(1))
                    .child(
                        deferred(
                            anchored()
                                .position_mode(AnchoredPositionMode::Local)
                                // Below the tile, or above it where the window ends.
                                .attach(
                                    Bounds::new(point(px(1.0), px(1.0)), size(px(0.0), px(28.0))),
                                    Anchor::BottomLeft,
                                )
                                .offset(point(px(0.0), px(6.0)))
                                .snap_to_window_with_margin(px(8.0))
                                .child(self.shade_menu(shade, palette, window, cx)),
                        )
                        .with_priority(2),
                    ),
            )
        } else {
            chip
        }
    }

    /// The button that shows a shade and opens its menu, at the end of the
    /// tile of the choice it refines.
    fn shade_button(
        &self,
        shade: &'static Setting,
        checked: bool,
        palette: Palette,
        window: &Window,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let Palette { ink, surface, .. } = palette;
        let mark = if checked { surface } else { ink };
        let position = index(shade);
        let value = shade.value(self.model.read(cx).settings());
        let SettingValue::Text(spelling) = &value else {
            unreachable!("a colour is text");
        };
        let open = self.shade == Some(shade);
        let button = &self.controls[position];
        let trigger = div()
            .id(("shade", position))
            .track_focus(button)
            .role(Role::Button)
            .aria_label(shade.localized_label())
            .aria_description(describe(shade, &value))
            .aria_expanded(open)
            .cursor(CursorStyle::PointingHand)
            .h(px(24.0))
            .mr(px(1.0))
            .px(px(5.0))
            .flex()
            .items_center()
            .gap(px(5.0))
            .rounded(px(5.0))
            .border(px(RING))
            // While the menu is open its backdrop takes the clicks.
            .on_click(cx.listener(move |view, _: &ClickEvent, window, cx| {
                view.open_shade(shade, window, cx);
            }))
            .on_key_down(cx.listener(move |view, event, window, cx| {
                view.shade_button_key(shade, event, window, cx);
            }))
            .child(swatch(
                paint(hex_color(spelling)),
                if checked { surface } else { palette.boundary() },
            ))
            .child(svg().data(CHEVRON).size(px(12.0)).text_color(mark));
        if button.is_focused(window) || open {
            trigger.border_color(mark)
        } else {
            trigger
                .border_color(transparent_black())
                .hover(move |style| style.border_color(mark.opacity(alpha::HOVER_BORDER)))
        }
    }

    /// Covers the window under an open shade menu, so a press anywhere else
    /// closes it and does nothing more.
    fn shade_backdrop(&self, window: &Window, cx: &Context<Self>) -> impl IntoElement {
        let viewport = window.viewport_size();
        anchored().position(point(px(0.0), px(0.0))).child(
            div()
                .id("shade-backdrop")
                .w(viewport.width)
                .h(viewport.height)
                .occlude()
                .on_any_mouse_down(cx.listener(|view, _: &MouseDownEvent, window, cx| {
                    view.close_shade(window, cx);
                    cx.stop_propagation();
                })),
        )
    }

    /// The menu of a shade: its named shades, a field for any `#RRGGBB`
    /// applied on Enter or when it loses focus, and Reset.
    fn shade_menu(
        &self,
        shade: &'static Setting,
        palette: Palette,
        window: &Window,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let Control::Color(presets) = shade.control else {
            unreachable!("a shade is a colour");
        };
        let ink = palette.ink;
        let position = index(shade);
        let value = shade.value(self.model.read(cx).settings());
        let focused = self.presets.is_focused(window);
        let known = presets.iter().any(|preset| value == text(preset.value));
        let mut list = div()
            .id("shade-presets")
            .track_focus(&self.presets)
            .role(Role::RadioGroup)
            .aria_label(format!("{} presets", shade.localized_label()))
            .flex()
            .flex_col()
            .gap(px(2.0))
            .rounded_lg()
            // With no preset checked, no row can show the group's focus.
            .border(px(RING))
            .border_color(if focused && !known {
                ink
            } else {
                transparent_black()
            })
            .on_key_down(cx.listener(move |view, event, window, cx| {
                view.shade_key(shade, presets, event, window, cx);
            }));
        #[cfg(test)]
        {
            list = list.track_scroll(&self.shade_rows);
        }
        for (offset, preset) in presets.iter().enumerate() {
            let checked = value == text(preset.value);
            list = list.child(
                shade_row(preset, checked, focused && checked, palette)
                    .aria_position_in_set(offset + 1)
                    .aria_size_of_set(presets.len())
                    // The keyboard stays put until the click, so the field
                    // does not apply or refuse what it holds on the press.
                    .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                    .on_click(cx.listener(move |view, _: &ClickEvent, window, cx| {
                        view.choose_shade(shade, text(preset.value), window, cx);
                        view.close_shade(window, cx);
                    })),
            );
        }
        let field = self.hex[position].as_ref().expect("a shade has a field");
        let editing = field.read(cx).focus_handle(cx).is_focused(window);
        let SettingValue::Text(spelling) = &value else {
            unreachable!("a colour is text");
        };
        let refused = self
            .refused
            .as_ref()
            .filter(|(setting, _)| std::ptr::eq(*setting, shade))
            .map(|(_, issue)| issue.clone());
        let rule = || div().mx_1().h(px(1.0)).bg(palette.rule());
        let mut menu = div()
            .id(("shade-menu", position))
            .track_focus(&self.menu)
            .role(Role::Dialog)
            .aria_label(shade.localized_label())
            .occlude()
            .w(px(SHADE_MENU_WIDTH))
            .flex()
            .flex_col()
            .gap_2()
            .p_2()
            .rounded_lg()
            .border_1()
            .border_color(palette.boundary())
            .bg(palette.surface)
            .shadow_lg()
            .text_color(ink)
            .text_size(px(13.0))
            .font_weight(FontWeight::NORMAL)
            .child(
                div()
                    .px(px(RING + 6.0))
                    .pt_1()
                    .text_size(px(12.0))
                    .text_color(palette.muted())
                    .child(shade.localized_label()),
            )
            .child(list)
            .child(rule())
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px(px(RING))
                    .child(
                        div()
                            .size(px(28.0))
                            .flex_shrink_0()
                            .rounded_md()
                            .border_1()
                            .border_color(palette.boundary())
                            .bg(paint(hex_color(spelling))),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .h(px(32.0))
                            .px_2()
                            .flex()
                            .items_center()
                            .rounded_md()
                            .border(px(RING))
                            .border_color(if editing || refused.is_some() {
                                ink
                            } else {
                                palette.boundary()
                            })
                            .child(
                                Input::new(field)
                                    .appearance(false)
                                    .aria_label(format!("{} as #RRGGBB", shade.localized_label())),
                            ),
                    ),
            );
        if let Some(issue) = refused {
            menu = menu.child(refusal(issue));
        }
        let default = shade.default_value();
        if value != default {
            menu = menu
                .child(rule())
                .child(self.shade_reset(shade, &default, palette, cx));
        }
        #[cfg(test)]
        {
            menu = menu.track_scroll(&self.shade_parts);
        }
        menu
    }

    /// Reset in a shade's menu: the default shade, chosen like a preset.
    fn shade_reset(
        &self,
        shade: &'static Setting,
        default: &SettingValue,
        palette: Palette,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let ink = palette.ink;
        let rows = palette.rows;
        let value = default.clone();
        let name = describe(shade, default);
        div()
            .id(("reset", index(shade)))
            .track_focus(&self.resets[index(shade)])
            .role(Role::Button)
            .aria_label(format!("Reset {} to {name}", shade.localized_label()))
            .cursor(CursorStyle::PointingHand)
            .h(px(32.0))
            .px_2()
            .flex()
            .items_center()
            .rounded_md()
            .border(px(RING))
            .border_color(transparent_black())
            .hover(move |style| style.bg(rows.hover))
            .active(move |style| style.bg(rows.pressed))
            .focus_visible(move |style| style.border_color(ink))
            // As for a named shade, the press leaves the keyboard where it is.
            .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
            .on_click(cx.listener(move |view, _: &ClickEvent, window, cx| {
                view.choose_shade(shade, value.clone(), window, cx);
                view.close_shade(window, cx);
            }))
            .child(format!("Reset to {name}"))
    }

    /// The footer's line about where changes go: the file they were saved to,
    /// or that they were not.
    pub(super) fn saved_line(&self, cx: &App) -> String {
        let model = self.model.read(cx);
        let file = match self.section {
            Section::Settings(_) => model.file(),
            Section::Shortcuts => model.keymap_file(),
            Section::Scripts => return Self::scripts_saved_line(cx),
        };
        match file {
            Some(path) if self.save_failure(cx).is_some() => {
                format!("Not saved to {}", path.display())
            }
            Some(path) => format!("Saved to {}", path.display()),
            None => {
                "Changes last until Leafturn closes. Start it with --settings to keep them.".into()
            }
        }
    }

    /// The alert for a write of `keymap.toml` that failed, on the page that
    /// edits it.
    pub(super) fn save_failure(&self, cx: &App) -> Option<String> {
        match self.section {
            Section::Shortcuts => self.model.read(cx).keymap_save_error().map(|failure| {
                format!("Could not save the shortcuts: {failure}. Choose again to retry.")
            }),
            Section::Scripts => Self::scripts_save_failure(cx),
            Section::Settings(_) => None,
        }
    }

    /// The footer's alert for a failed write of the shortcuts, if there is one.
    fn save_alert(&self, palette: Palette, cx: &App) -> Option<Stateful<Div>> {
        let message = self.save_failure(cx)?;
        Some(
            div()
                .id("settings-save-error")
                .role(Role::Alert)
                .aria_label(message.clone())
                .text_color(palette.ink)
                .child(message),
        )
    }

    fn footer(&self, palette: Palette, cx: &Context<Self>) -> Div {
        let saved = self.saved_line(cx);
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
        if let Some(alert) = self.save_alert(palette, cx) {
            footer = footer.child(alert);
        }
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
    let Palette { ink, surface, .. } = palette;
    let label = label.into();
    let (group, offset) = id;
    let chip = div()
        .id(("choice", group * 64 + offset))
        .role(Role::RadioButton)
        .aria_label(label.clone())
        .aria_toggled(toggled(checked))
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
                .child(label),
        );
    if ring {
        // The focused group's checked choice is what assistive technology reads.
        chip.aria_active_descendant()
    } else {
        chip
    }
}

/// A named shade in a shade menu: a list row, filled and marked when it is
/// the colour, with a ring while the menu's shades have keyboard focus.
fn shade_row(
    preset: &'static Choice,
    checked: bool,
    ring: bool,
    palette: Palette,
) -> Stateful<Div> {
    let Palette { ink, rows, .. } = palette;
    let row = div()
        .id(preset.value)
        .role(Role::RadioButton)
        .aria_label(preset.label)
        .aria_description(preset.value)
        .aria_toggled(toggled(checked))
        .cursor(CursorStyle::PointingHand)
        .relative()
        .h(px(32.0))
        .px_2()
        .flex()
        .items_center()
        .gap_2()
        .rounded_md()
        .border(px(RING))
        .border_color(if ring { ink } else { transparent_black() })
        .active(move |style| style.bg(rows.pressed))
        .child(swatch(paint(hex_color(preset.value)), palette.boundary()))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .font_weight(if checked {
                    FontWeight::MEDIUM
                } else {
                    FontWeight::NORMAL
                })
                .child(preset.label),
        )
        .child(
            div()
                .flex_shrink_0()
                .text_size(px(12.0))
                .text_color(palette.muted())
                .child(preset.value),
        );
    let row = if ring {
        row.aria_active_descendant()
    } else {
        row
    };
    if checked {
        row.bg(rows.current).child(indicator(rows.indicator))
    } else {
        row.hover(move |style| style.bg(rows.hover))
    }
}

/// Why a shade menu's field was refused, under the field. The footer's
/// alert announces it; this names it in place.
fn refusal(issue: String) -> Stateful<Div> {
    div()
        .id("shade-refused")
        .role(Role::Status)
        .aria_label(issue.clone())
        .px(px(RING))
        .text_size(px(12.0))
        .child(issue)
}

/// A square of `color`, outlined so that it shows on any fill.
fn swatch(color: Hsla, outline: Hsla) -> Div {
    div()
        .size(px(14.0))
        .flex_shrink_0()
        .rounded_sm()
        .border_1()
        .border_color(outline)
        .bg(color)
}

fn toggled(checked: bool) -> Toggled {
    if checked {
        Toggled::True
    } else {
        Toggled::False
    }
}

/// The bar beside the current page tab or the found setting, inside its
/// reserved focus ring.
fn settings_title() -> String {
    format!("Leafturn — {}", i18n::SETTINGS.get())
}

fn indicator(color: Hsla) -> Div {
    let marker = div().absolute();
    let marker = if i18n::ui_direction().is_rtl() {
        marker.right(px(4.0 - RING))
    } else {
        marker.left(px(4.0 - RING))
    };
    marker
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
            .map_or_else(
                || spelling.clone(),
                |choice| setting.localized_choice_label(choice).to_owned(),
            ),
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
