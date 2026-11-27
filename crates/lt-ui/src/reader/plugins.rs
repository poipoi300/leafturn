//! The plugin manager window and "Open with" (RFC 176).
//!
//! [`PluginManagerView`] lists every provider with its trust level and
//! whether it runs. A plugin's page shows what its review covers: the exact
//! SHA-256 and size of its payload, its signer and what it asks for, and for
//! an update what changed while the approved payload keeps serving. Enabling
//! applies exactly what the page showed, so a plugin that changed meanwhile
//! is refused until it is reviewed again. The page also renders the flat
//! settings the plugin declares. [`OpenWithPicker`] chooses the provider for
//! an extension or for one book.
//!
//! Both views edit one [`PluginsModel`]. Its manager checks and saves every
//! change, and each change is announced with [`PluginsChanged`].

use gpui_kit::{
    App, AppContext as _, ClickEvent, Context, CursorStyle, Div, Entity, EventEmitter, FocusHandle,
    Focusable as _, FontWeight, Hsla, InteractiveElement as _, IntoElement, KeyDownEvent,
    ParentElement as _, Render, Role, ScrollHandle, SharedString, Stateful,
    StatefulInteractiveElement as _, Styled as _, Subscription, Toggled, Window,
    component::Theme as KitTheme,
    component::input::{Input, InputEvent, InputState},
    div, px, transparent_black,
};
use lt_format_host::plugins::{
    Activation, ManagerError, PluginKind, PluginManager, PluginStatus, Problem, Review,
    SettingKind, SettingSpec, SettingValue,
};
use lt_theme::{BackgroundMode, ColorToken, ReaderTheme};

use super::{
    composition,
    page_list::RowColors,
    settings::style_search,
    theme::{alpha, paint},
};

const LIST_WIDTH: f32 = 240.0;
/// Width of keyboard focus rings. Controls reserve it.
const RING: f32 = 2.0;
/// The page's buttons: at most three actions, then "Look again".
const BUTTONS: usize = 4;
/// The page's children: what the review shows, then the actions, then the
/// settings heading, then one row per setting.
const PAGE_ACTIONS: usize = 1;
const PAGE_SETTINGS: usize = 3;

/// What the page of every native plugin says.
const NATIVE_NOTE: &str = "A native plugin is a program that runs with your permissions. \
Leafturn starts only the approved copy and holds it to the memory you grant. The plugin must \
lock itself down before it gets any work, but it sets its own limits, so Leafturn cannot \
guarantee what it does. Enable native plugins only from publishers you trust.";

/// The plugin manager the windows share.
pub struct PluginsModel {
    manager: PluginManager,
}

/// The plugins, their approvals, settings or "Open with" choices changed.
/// Readers rebuild their registries and their banner from the manager.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PluginsChanged;

impl EventEmitter<PluginsChanged> for PluginsModel {}

impl PluginsModel {
    /// Shares `manager` with the views built on this model.
    #[must_use]
    pub const fn new(manager: PluginManager) -> Self {
        Self { manager }
    }

    /// The manager, for reading.
    #[must_use]
    pub const fn manager(&self) -> &PluginManager {
        &self.manager
    }

    /// Applies `change` to the manager and announces it when it succeeds.
    ///
    /// # Errors
    ///
    /// The manager's refusal, which leaves everything as it was.
    pub fn change<T>(
        &mut self,
        change: impl FnOnce(&mut PluginManager) -> Result<T, ManagerError>,
        cx: &mut Context<Self>,
    ) -> Result<T, ManagerError> {
        let result = change(&mut self.manager);
        if result.is_ok() {
            cx.emit(PluginsChanged);
            cx.notify();
        }
        result
    }

    /// Looks for plugins again, as after the user adds one.
    pub fn rescan(&mut self, cx: &mut Context<Self>) {
        self.manager.rescan();
        cx.emit(PluginsChanged);
        cx.notify();
    }
}

/// What the persistent banner says while unsigned plugins run: each one's
/// name and trust level. `None` while none runs.
#[must_use]
pub fn banner(manager: &PluginManager) -> Option<String> {
    let running = manager.banner();
    (!running.is_empty()).then(|| {
        let names: Vec<String> = running
            .iter()
            .map(|(status, trust)| format!("{} ({})", status.name, trust.label()))
            .collect();
        format!("Unsigned plugins are running: {}", names.join(", "))
    })
}

/// Whether a provider runs, as the list and its page say it.
fn activation_label(activation: &Activation) -> &'static str {
    match activation {
        Activation::Disabled => "Off",
        Activation::Enabled => "On",
        Activation::Pending(pending) if pending.keeps_running => {
            "Update waiting for review; the approved version runs"
        }
        Activation::Pending(_) => "Update waiting for review; nothing runs",
        Activation::Blocked => "Blocked",
    }
}

/// The review's facts about `status`, label then text, in page order.
fn facts(status: &PluginStatus) -> Vec<(&'static str, String)> {
    let mut facts = vec![
        ("Provider ID", status.id.clone()),
        ("Version", status.version.clone()),
        ("Trust", status.trust.label().to_owned()),
    ];
    let Some(plugin) = &status.plugin else {
        facts.push(("Source", "Built into Leafturn".to_owned()));
        return facts;
    };
    let rejected = plugin.problems.iter().any(|problem| {
        matches!(
            problem,
            Problem::BadSignature(_) | Problem::UnpinnedSignedPayload
        )
    });
    facts.push((
        "Signature",
        match (&plugin.signer, plugin.foreign_signature) {
            _ if rejected => "Present but rejected".to_owned(),
            (Some(signer), _) => format!("Signed by {signer}"),
            (None, true) => "Signed by a key you have not trusted".to_owned(),
            (None, false) => "None".to_owned(),
        },
    ));
    let kind = match plugin.kind {
        PluginKind::Wasm => "Wasm component",
        PluginKind::Native => "native worker",
    };
    facts.push(("Payload", format!("{kind}, {} bytes", plugin.payload_bytes)));
    facts.push(("SHA-256", plugin.hash.to_string()));
    facts.push(("License", plugin.license.clone()));
    if !plugin.authors.is_empty() {
        facts.push(("Authors", plugin.authors.join(", ")));
    }
    if let Some(homepage) = &plugin.homepage {
        facts.push(("Homepage", homepage.clone()));
    }
    facts.push((
        "Folder",
        format!("{} ({})", plugin.dir.display(), plugin.root.label()),
    ));
    facts
}

/// What a pending update changes, line by line.
fn pending_lines(status: &PluginStatus) -> Vec<String> {
    let (Activation::Pending(pending), Some(plugin)) = (&status.activation, &status.plugin) else {
        return Vec::new();
    };
    let mut lines = Vec::new();
    if pending.approved_trust != status.trust {
        lines.push(format!(
            "Approved as {}; the update is {}",
            pending.approved_trust.label(),
            status.trust.label()
        ));
    }
    if pending.payload_changed {
        lines.push(format!(
            "New payload: SHA-256 {}, replacing the approved {}",
            plugin.hash, pending.approved
        ));
    }
    lines.extend(pending.added.describe());
    lines.push(if pending.keeps_running {
        "Until you accept it, the approved version keeps running with what you approved".to_owned()
    } else {
        "The approved version is gone or cannot run here, so nothing runs until you accept the update"
            .to_owned()
    });
    lines
}

/// Something the page offers to do.
#[derive(Clone, Debug, PartialEq)]
enum Action {
    /// Enable exactly the payload and grant shown.
    Enable(Review),
    /// Accept a pending update as shown.
    Accept(Review),
    TurnOff(String),
    Forget(String),
    /// Turn a built-in provider on or off.
    Builtin {
        id: String,
        on: bool,
    },
    Rescan,
}

impl Action {
    const fn label(&self) -> &'static str {
        match self {
            Self::Enable(_) => "Enable",
            Self::Accept(_) => "Accept update",
            Self::TurnOff(_) | Self::Builtin { on: false, .. } => "Turn off",
            Self::Forget(_) => "Forget approval",
            Self::Builtin { on: true, .. } => "Turn on",
            Self::Rescan => "Look for plugins again",
        }
    }

    fn spoken(&self, name: &str) -> String {
        match self {
            Self::Enable(_) => format!("Enable {name}"),
            Self::Accept(_) => format!("Accept the update to {name}"),
            Self::TurnOff(_) | Self::Builtin { on: false, .. } => format!("Turn off {name}"),
            Self::Forget(_) => format!("Forget the approval of {name}"),
            Self::Builtin { on: true, .. } => format!("Turn on {name}"),
            Self::Rescan => self.label().to_owned(),
        }
    }
}

/// What the page offers for `status`, in order. A blocked plugin, or an
/// update with problems, offers no way on; an approval can always be
/// forgotten.
fn actions(status: &PluginStatus, approved: bool) -> Vec<Action> {
    if status.plugin.is_none() {
        return vec![Action::Builtin {
            id: status.id.clone(),
            on: status.activation != Activation::Enabled,
        }];
    }
    let mut actions = Vec::new();
    match &status.activation {
        Activation::Disabled => actions.extend(status.review().map(Action::Enable)),
        Activation::Pending(_) => {
            actions.extend(status.review().map(Action::Accept));
            actions.push(Action::TurnOff(status.id.clone()));
        }
        Activation::Enabled => actions.push(Action::TurnOff(status.id.clone())),
        Activation::Blocked => {}
    }
    if approved {
        actions.push(Action::Forget(status.id.clone()));
    }
    actions
}

/// A setting edited in a field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Typed {
    Int,
    Float,
    Text,
}

impl Typed {
    /// How a setting of `kind` is typed; `None` for a switch or a choice
    /// group.
    const fn of(kind: &SettingKind) -> Option<Self> {
        match kind {
            SettingKind::Int { .. } => Some(Self::Int),
            SettingKind::Float { .. } => Some(Self::Float),
            SettingKind::Text { .. } => Some(Self::Text),
            SettingKind::Bool | SettingKind::Choice(_) => None,
        }
    }

    /// Reads what was typed. The manager checks the bounds.
    fn parse(self, typed: &str) -> Result<SettingValue, String> {
        let trimmed = typed.trim();
        match self {
            Self::Int => trimmed
                .parse()
                .map(SettingValue::Int)
                .map_err(|_| format!("`{trimmed}` is not a whole number")),
            Self::Float => trimmed
                .parse()
                .map(SettingValue::Float)
                .map_err(|_| format!("`{trimmed}` is not a number")),
            Self::Text => Ok(SettingValue::Text(typed.to_owned())),
        }
    }
}

/// A value as a button names it.
fn spoken(value: &SettingValue) -> String {
    match value {
        SettingValue::Text(text) if text.is_empty() => "empty".to_owned(),
        value => value.to_string(),
    }
}

/// The colours of both views, all from the reader theme's tokens.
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

/// A radio button labelled `label`. While its group has the keyboard, the
/// checked one is what assistive technology reports and wears a ring
/// outside its fill, as the settings window's chips do: the gap keeps the
/// ring visible in themes whose focus colour is the ink.
fn chip(
    id: (&'static str, usize),
    label: String,
    checked: bool,
    group_focused: bool,
    palette: Palette,
) -> Stateful<Div> {
    let Palette { ink, surface, .. } = palette;
    let ring = checked && group_focused;
    let chip = div()
        .id(id)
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
                .rounded_md()
                .border_1()
                .border_color(if checked { ink } else { palette.boundary() })
                .bg(if checked { ink } else { transparent_black() })
                .text_color(if checked { surface } else { ink })
                .hover(move |style| style.border_color(ink))
                .child(label),
        );
    if checked {
        chip.aria_active_descendant()
    } else {
        chip
    }
}

/// One setting's focusable parts, for the plugin they were made for.
struct SettingControl {
    plugin: String,
    key: String,
    /// The switch or the choice group. A field has its own focus.
    focus: FocusHandle,
    reset: FocusHandle,
    /// How the field reads, for a typed setting.
    typed: Option<Typed>,
    field: Option<Entity<InputState>>,
    _subscriptions: Vec<Subscription>,
}

impl SettingControl {
    /// Where the keyboard edits this setting: its field, or its switch or
    /// group.
    fn target(&self, cx: &App) -> FocusHandle {
        self.field.as_ref().map_or_else(
            || self.focus.clone(),
            |field| field.read(cx).focus_handle(cx),
        )
    }
}

/// The plugin manager: the providers on the left, the selected one's review,
/// actions and settings on the right.
pub struct PluginManagerView {
    model: Entity<PluginsModel>,
    theme: ReaderTheme,
    selected: Option<String>,
    /// Why the last change was refused.
    error: Option<String>,
    list: FocusHandle,
    list_scroll: ScrollHandle,
    page_scroll: ScrollHandle,
    /// The page's buttons, by position.
    buttons: [FocusHandle; BUTTONS],
    /// The selected plugin's settings, in manifest order.
    controls: Vec<SettingControl>,
    _subscriptions: Vec<Subscription>,
}

impl PluginManagerView {
    /// Builds the view on `model` in `theme`'s colours, with the first
    /// provider selected.
    pub fn new(
        model: Entity<PluginsModel>,
        theme: ReaderTheme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        if !cx.has_global::<KitTheme>() {
            // Number and text settings are Kit fields.
            gpui_kit::init(cx);
        }
        style_search(&theme, cx);
        let view = cx.weak_entity();
        let mut subscriptions = vec![
            cx.subscribe_in(&model, window, |view, _, PluginsChanged, window, cx| {
                view.refresh(window, cx);
            }),
            // While an input method composes in a field, it owns every key.
            composition::intercept(
                window.window_handle(),
                move |_, cx| {
                    view.upgrade().map_or_else(Vec::new, |view| {
                        view.read(cx)
                            .controls
                            .iter()
                            .filter_map(|control| control.field.clone())
                            .collect()
                    })
                },
                cx,
            ),
        ];
        let selected = model
            .read(cx)
            .manager()
            .statuses()
            .first()
            .map(|status| status.id.clone());
        let buttons: [FocusHandle; BUTTONS] =
            std::array::from_fn(|_| cx.focus_handle().tab_stop(true));
        // The page's buttons scroll into view as the keyboard reaches them;
        // the last one sits below the page.
        for button in &buttons[..BUTTONS - 1] {
            subscriptions.push(cx.on_focus(button, window, |view, window, cx| {
                view.reveal(PAGE_ACTIONS, window, cx);
            }));
        }
        let mut view = Self {
            model,
            theme,
            selected,
            error: None,
            list: cx.focus_handle().tab_stop(true),
            list_scroll: ScrollHandle::new(),
            page_scroll: ScrollHandle::new(),
            buttons,
            controls: Vec::new(),
            _subscriptions: subscriptions,
        };
        view.rebuild(window, cx);
        view
    }

    /// Shows the page of the provider `id`.
    pub fn select(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected.as_deref() != Some(id) {
            self.selected = Some(id.to_owned());
            self.error = None;
            self.rebuild(window, cx);
            self.page_scroll.scroll_to_top_of_item(0);
        }
        self.reveal_selected(cx);
        cx.notify();
    }

    /// Scrolls the page's child `index` into view. Focus listeners run
    /// while the window draws, when a notification is dropped, so the
    /// frame that scrolls is asked for once the draw is over.
    fn reveal(&self, index: usize, window: &Window, cx: &mut Context<Self>) {
        self.page_scroll.scroll_to_item(index);
        cx.defer_in(window, |_, _, cx| cx.notify());
    }

    /// Scrolls the list to the selected provider's row.
    fn reveal_selected(&self, cx: &App) {
        let manager = self.model.read(cx).manager();
        if let Some(row) = self
            .selected
            .as_deref()
            .and_then(|id| manager.statuses().iter().position(|status| status.id == id))
        {
            self.list_scroll.scroll_to_item(row);
        }
    }

    fn status<'a>(&self, cx: &'a App) -> Option<&'a PluginStatus> {
        self.model
            .read(cx)
            .manager()
            .status(self.selected.as_deref()?)
    }

    /// After a change: the selection stays while its provider is listed.
    fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let manager = self.model.read(cx).manager();
        if !self
            .selected
            .as_deref()
            .is_some_and(|id| manager.status(id).is_some())
        {
            self.selected = manager.statuses().first().map(|status| status.id.clone());
            self.page_scroll.scroll_to_top_of_item(0);
        }
        self.rebuild(window, cx);
        self.reveal_selected(cx);
        cx.notify();
    }

    /// The selected plugin's settings with the values in effect.
    fn settings(&self, cx: &App) -> Vec<(SettingSpec, SettingValue)> {
        let manager = self.model.read(cx).manager();
        let Some((status, resolved)) = self
            .selected
            .as_deref()
            .and_then(|id| Some((manager.status(id)?, manager.settings(id)?)))
        else {
            return Vec::new();
        };
        let specs = status
            .plugin
            .as_ref()
            .map_or(&[][..], |plugin| plugin.settings.specs());
        specs
            .iter()
            .zip(resolved.values)
            .map(|(spec, (_, value))| (spec.clone(), value))
            .collect()
    }

    /// Keeps one control per setting of the selected plugin, its field
    /// showing the value in effect. Controls for the same plugin, keys and
    /// kinds of control are kept, so the keyboard stays where it was.
    fn rebuild(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let settings = self.settings(cx);
        let plugin = self.selected.clone().unwrap_or_default();
        let same = self.controls.len() == settings.len()
            && self
                .controls
                .iter()
                .zip(&settings)
                .all(|(control, (spec, _))| {
                    control.plugin == plugin
                        && control.key == spec.key
                        && control.typed == Typed::of(&spec.kind)
                });
        if same {
            for (control, (_, value)) in self.controls.iter().zip(&settings) {
                let text = value.to_string();
                if let Some(field) = &control.field
                    && *field.read(cx).value() != *text
                {
                    field.update(cx, |field, cx| field.set_value(text, window, cx));
                }
            }
            return;
        }
        self.controls = settings
            .into_iter()
            .enumerate()
            .map(|(index, (spec, value))| {
                let typed = Typed::of(&spec.kind);
                let field = typed.map(|_| {
                    cx.new(|cx| InputState::new(window, cx).default_value(value.to_string()))
                });
                let (focus, reset) = (
                    cx.focus_handle().tab_stop(true),
                    cx.focus_handle().tab_stop(true),
                );
                // Each part scrolls its row into view as the keyboard
                // reaches it.
                let reveal = move |view: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
                    view.reveal(PAGE_SETTINGS + index, window, cx);
                };
                let mut subscriptions = vec![
                    cx.on_focus(&focus, window, reveal),
                    cx.on_focus(&reset, window, reveal),
                ];
                if let Some(field) = &field {
                    let handle = field.read(cx).focus_handle(cx);
                    subscriptions.push(cx.on_focus(&handle, window, reveal));
                    let (plugin, key) = (plugin.clone(), spec.key.clone());
                    subscriptions.push(cx.subscribe_in(
                        field,
                        window,
                        move |view, field, event, window, cx| {
                            if matches!(event, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                                // A preedit is not part of the value.
                                composition::cancel(field, window, cx);
                                view.commit(&plugin, &key, field, window, cx);
                            }
                        },
                    ));
                }
                SettingControl {
                    plugin: plugin.clone(),
                    key: spec.key,
                    focus,
                    reset,
                    typed,
                    field,
                    _subscriptions: subscriptions,
                }
            })
            .collect();
    }

    /// Stores what was typed into the field of `plugin`'s setting `key`.
    fn commit(
        &mut self,
        plugin: &str,
        key: &str,
        field: &Entity<InputState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let manager = self.model.read(cx).manager();
        let spec = manager
            .status(plugin)
            .and_then(|status| status.plugin.as_ref()?.settings.get(key).cloned());
        let current = manager
            .settings(plugin)
            .and_then(|resolved| resolved.get(key).cloned());
        let typed = field.read(cx).value().to_string();
        // A plugin that went away meanwhile, or a setting no longer typed,
        // has nothing left to store.
        if let Some((kind, spec)) = spec.and_then(|spec| Some((Typed::of(&spec.kind)?, spec))) {
            match kind.parse(&typed) {
                Err(problem) => {
                    self.error = Some(format!("{}: {problem}", spec.label));
                    cx.notify();
                }
                Ok(value) if Some(&value) == current.as_ref() => {
                    self.error = None;
                    let shown = value.to_string();
                    if typed != shown {
                        field.update(cx, |field, cx| field.set_value(shown, window, cx));
                    }
                    cx.notify();
                }
                Ok(value) => self.edit(plugin, &spec, value, cx),
            }
        }
    }

    /// Arrow keys move a choice group's selection, as in the settings window.
    fn step_choice(
        &mut self,
        plugin: &str,
        spec: &SettingSpec,
        choices: &[String],
        event: &KeyDownEvent,
        cx: &mut Context<Self>,
    ) {
        let value = self
            .model
            .read(cx)
            .manager()
            .settings(plugin)
            .and_then(|resolved| resolved.get(&spec.key).cloned());
        let current = choices
            .iter()
            .position(|choice| value == Some(SettingValue::Text(choice.clone())))
            .unwrap_or(0);
        let next = match event.keystroke.key.as_str() {
            "up" | "left" => current.saturating_sub(1),
            "down" | "right" => (current + 1).min(choices.len() - 1),
            _ => return,
        };
        cx.stop_propagation();
        if next != current {
            self.edit(plugin, spec, SettingValue::Text(choices[next].clone()), cx);
        }
    }

    fn edit(
        &mut self,
        plugin: &str,
        spec: &SettingSpec,
        value: SettingValue,
        cx: &mut Context<Self>,
    ) {
        let result = self.model.update(cx, |model, cx| {
            model.change(|manager| manager.set_setting(plugin, &spec.key, value), cx)
        });
        self.error = result.err().map(|error| format!("{}: {error}", spec.label));
        cx.notify();
    }

    fn reset(
        &mut self,
        index: usize,
        plugin: &str,
        key: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The button goes once the value is the default, so the keyboard
        // moves to the setting first.
        if let Some(control) = self.controls.get(index) {
            control.target(cx).focus(window, cx);
        }
        let result = self.model.update(cx, |model, cx| {
            model.change(|manager| manager.reset_setting(plugin, key), cx)
        });
        self.error = result.err().map(|error| error.to_string());
        cx.notify();
    }

    fn run(&mut self, action: &Action, window: &mut Window, cx: &mut Context<Self>) {
        let result = self.model.update(cx, |model, cx| match action {
            Action::Enable(review) | Action::Accept(review) => {
                model.change(|manager| manager.enable(review), cx)
            }
            Action::TurnOff(id) => model.change(|manager| manager.disable(id), cx),
            Action::Forget(id) => model.change(|manager| manager.forget(id), cx),
            Action::Builtin { id, on } => model.change(|manager| manager.set_builtin(id, *on), cx),
            Action::Rescan => {
                model.rescan(cx);
                Ok(())
            }
        });
        // The page's buttons change with the provider's state; its row in
        // the list says what the state is now.
        if result.is_ok() && *action != Action::Rescan {
            self.list.focus(window, cx);
        }
        self.error = result.err().map(|error| error.to_string());
        cx.notify();
    }

    fn list_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let ids: Vec<String> = self
            .model
            .read(cx)
            .manager()
            .statuses()
            .iter()
            .map(|status| status.id.clone())
            .collect();
        let Some(current) = self
            .selected
            .as_ref()
            .and_then(|id| ids.iter().position(|listed| listed == id))
        else {
            return;
        };
        let next = match event.keystroke.key.as_str() {
            "up" => current.saturating_sub(1),
            "down" => (current + 1).min(ids.len() - 1),
            "home" => 0,
            "end" => ids.len() - 1,
            _ => return,
        };
        cx.stop_propagation();
        self.select(&ids[next], window, cx);
    }

    fn list(&self, palette: Palette, window: &Window, cx: &Context<Self>) -> Stateful<Div> {
        let statuses = self.model.read(cx).manager().statuses();
        let focused = self.list.is_focused(window);
        let count = statuses.len();
        let rows =
            statuses.iter().enumerate().map(|(index, status)| {
                let selected = self.selected.as_deref() == Some(status.id.as_str());
                let id = status.id.clone();
                let rows = palette.rows;
                let row =
                    div()
                        .id(("plugin-row", index))
                        .role(Role::ListBoxOption)
                        .aria_label(format!(
                            "{}, {}, {}",
                            status.name,
                            status.trust.label(),
                            activation_label(&status.activation)
                        ))
                        .aria_position_in_set(index + 1)
                        .aria_size_of_set(count)
                        .aria_selected(selected)
                        .cursor(CursorStyle::PointingHand)
                        .px_3()
                        .py_2()
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .rounded_md()
                        .border(px(RING))
                        .border_color(if focused && selected {
                            rows.focus
                        } else {
                            transparent_black()
                        })
                        .bg(if selected {
                            rows.current
                        } else {
                            transparent_black()
                        })
                        .hover(move |style| style.bg(rows.hover))
                        .on_click(cx.listener(move |view, _: &ClickEvent, window, cx| {
                            view.list.focus(window, cx);
                            view.select(&id, window, cx);
                        }))
                        .child(
                            div()
                                .truncate()
                                .font_weight(FontWeight::MEDIUM)
                                .child(status.name.clone()),
                        )
                        .child(div().text_size(px(12.0)).text_color(palette.muted()).child(
                            format!(
                                "{} · {}",
                                status.trust.label(),
                                activation_label(&status.activation)
                            ),
                        ));
                // Assistive technology follows the selection while the list
                // has the keyboard.
                if selected {
                    row.aria_active_descendant()
                } else {
                    row
                }
            });
        div()
            .id("plugin-list")
            .role(Role::ListBox)
            .aria_label("Format providers")
            .track_focus(&self.list)
            .track_scroll(&self.list_scroll)
            .on_key_down(cx.listener(Self::list_key))
            .w(px(LIST_WIDTH))
            .flex_shrink_0()
            .h_full()
            .overflow_y_scroll()
            .p_2()
            .flex()
            .flex_col()
            .gap_1()
            .border_r_1()
            .border_color(palette.rule())
            .children(rows)
    }

    fn button(
        &self,
        slot: usize,
        action: Action,
        name: &str,
        palette: Palette,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let ink = palette.ink;
        div()
            .id(("plugin-action", slot))
            .track_focus(&self.buttons[slot])
            .role(Role::Button)
            .aria_label(action.spoken(name))
            .cursor(CursorStyle::PointingHand)
            .h_8()
            .px_3()
            .flex()
            .items_center()
            .rounded_md()
            .border(px(RING))
            .border_color(palette.boundary())
            .hover(move |style| style.border_color(ink))
            .focus_visible(move |style| style.border_color(ink))
            .child(action.label())
            .on_click(cx.listener(move |view, _: &ClickEvent, window, cx| {
                view.run(&action, window, cx);
            }))
    }

    fn section(title: &'static str, lines: Vec<String>, palette: Palette) -> Stateful<Div> {
        div()
            .id(title)
            .role(Role::Group)
            .aria_label(title)
            .aria_description(lines.join(". "))
            .flex()
            .flex_col()
            .gap_1()
            .child(div().font_weight(FontWeight::SEMIBOLD).child(title))
            .children(
                lines
                    .into_iter()
                    .map(|line| div().text_color(palette.ink).child(line)),
            )
    }

    /// The selected provider's page. Its children are what
    /// [`PAGE_ACTIONS`] and [`PAGE_SETTINGS`] count, so the keyboard's
    /// position can be scrolled into view.
    fn page(
        &self,
        status: &PluginStatus,
        palette: Palette,
        window: &Window,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let manager = self.model.read(cx).manager();
        let mut info = div().flex().flex_col().gap_4().child(
            div()
                .text_size(px(18.0))
                .font_weight(FontWeight::SEMIBOLD)
                .child(format!("{} {}", status.name, status.version)),
        );
        if let Some(plugin) = status
            .plugin
            .as_ref()
            .filter(|plugin| !plugin.description.is_empty())
        {
            info = info.child(
                div()
                    .text_color(palette.muted())
                    .child(plugin.description.clone()),
            );
        }
        info =
            info.child(
                div().flex().flex_col().gap_1().children(
                    facts(status)
                        .into_iter()
                        .enumerate()
                        .map(|(index, (label, text))| {
                            div()
                                .id(("plugin-fact", index))
                                .role(Role::Group)
                                .aria_label(format!("{label}: {text}"))
                                .flex()
                                .gap_3()
                                .child(
                                    div()
                                        .w(px(96.0))
                                        .flex_shrink_0()
                                        .text_color(palette.muted())
                                        .child(label),
                                )
                                .child(div().flex_1().min_w_0().child(text))
                        }),
                ),
            );
        if let Some(plugin) = &status.plugin {
            info = info.child(Self::section(
                "Asks for",
                plugin.requested.describe(),
                palette,
            ));
            if plugin.kind == PluginKind::Native {
                info = info.child(
                    div()
                        .id("plugin-native-note")
                        .role(Role::Note)
                        .aria_label(NATIVE_NOTE)
                        .font_weight(FontWeight::MEDIUM)
                        .child(NATIVE_NOTE),
                );
            }
        }
        let pending = pending_lines(status);
        if !pending.is_empty() {
            info = info.child(Self::section("Update waiting for review", pending, palette));
        }
        if let Some(plugin) = &status.plugin {
            info = info.children(plugin.problems.iter().enumerate().map(|(index, problem)| {
                let text = problem.describe();
                div()
                    .id(("plugin-problem", index))
                    .role(Role::Alert)
                    .aria_label(text.clone())
                    .font_weight(FontWeight::MEDIUM)
                    .child(text)
            }));
        }
        let actions = actions(status, manager.approval(&status.id).is_some());
        let mut page = div()
            .id("plugin-page")
            .track_scroll(&self.page_scroll)
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_y_scroll()
            .p_4()
            .flex()
            .flex_col()
            .gap_4()
            .child(info)
            .child(
                div().flex().flex_wrap().gap_2().children(
                    actions
                        .into_iter()
                        .enumerate()
                        .map(|(slot, action)| self.button(slot, action, &status.name, palette, cx)),
                ),
            );
        if !self.controls.is_empty() {
            let settings = self.settings(cx);
            page = page.child(self.settings_heading(status, cx)).children(
                self.controls.iter().zip(settings).enumerate().map(
                    |(index, (control, (spec, value)))| {
                        self.setting(index, control, &spec, &value, palette, window, cx)
                    },
                ),
            );
        }
        page
    }

    /// The settings' heading, and the saved values the schema refused.
    fn settings_heading(&self, status: &PluginStatus, cx: &Context<Self>) -> Div {
        let issues = self
            .model
            .read(cx)
            .manager()
            .settings(&status.id)
            .map(|resolved| resolved.issues)
            .unwrap_or_default();
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(div().font_weight(FontWeight::SEMIBOLD).child("Settings"))
            .children(issues.into_iter().enumerate().map(|(index, issue)| {
                let text = format!("The saved {} was ignored: {}", issue.key, issue.problem);
                div()
                    .id(("plugin-setting-issue", index))
                    .role(Role::Alert)
                    .aria_label(text.clone())
                    .child(text)
            }))
    }

    /// A number or text setting's field, with its bounds beside it.
    fn field(
        control: &SettingControl,
        spec: &SettingSpec,
        bounds: String,
        palette: Palette,
        window: &Window,
        cx: &App,
    ) -> gpui_kit::AnyElement {
        div()
            .flex()
            .items_center()
            .gap_2()
            .children(control.field.as_ref().map(|field| {
                let focused = field.read(cx).focus_handle(cx).is_focused(window);
                div()
                    .w(px(220.0))
                    .h_8()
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
                        Input::new(field)
                            .appearance(false)
                            .aria_label(spec.label.clone()),
                    )
            }))
            .child(div().text_color(palette.muted()).child(bounds))
            .into_any_element()
    }

    #[expect(clippy::too_many_arguments, reason = "one row needs all of them")]
    fn setting(
        &self,
        index: usize,
        control: &SettingControl,
        spec: &SettingSpec,
        value: &SettingValue,
        palette: Palette,
        window: &Window,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let ink = palette.ink;
        let (plugin, key) = (control.plugin.clone(), spec.key.clone());
        let reset = (*value != spec.default).then(|| {
            let (plugin, key) = (plugin.clone(), key.clone());
            div()
                .id(("plugin-setting-reset", index))
                .track_focus(&control.reset)
                .role(Role::Button)
                .aria_label(format!("Reset {} to {}", spec.label, spoken(&spec.default)))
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
                    view.reset(index, &plugin, &key, window, cx);
                }))
                .child("Reset")
        });
        let group_focused = control.focus.is_focused(window);
        let input = match &spec.kind {
            SettingKind::Bool => {
                let on = *value == SettingValue::Bool(true);
                div()
                    .id(("plugin-setting-switch", index))
                    .track_focus(&control.focus)
                    .role(Role::Switch)
                    .aria_label(spec.label.clone())
                    .aria_toggled(if on { Toggled::True } else { Toggled::False })
                    .cursor(CursorStyle::PointingHand)
                    .self_start()
                    .h_7()
                    .px_3()
                    .flex()
                    .items_center()
                    .rounded_md()
                    .border(px(RING))
                    .border_color(if group_focused {
                        ink
                    } else {
                        palette.boundary()
                    })
                    .on_click(cx.listener({
                        let spec = spec.clone();
                        move |view, _: &ClickEvent, _, cx| {
                            view.edit(&plugin, &spec, SettingValue::Bool(!on), cx);
                        }
                    }))
                    .child(if on { "On" } else { "Off" })
                    .into_any_element()
            }
            SettingKind::Choice(choices) => div()
                .id(("plugin-setting-choices", index))
                .track_focus(&control.focus)
                .role(Role::RadioGroup)
                .aria_label(spec.label.clone())
                .on_key_down(cx.listener({
                    let (plugin, spec, choices) = (plugin.clone(), spec.clone(), choices.clone());
                    move |view, event: &KeyDownEvent, _, cx| {
                        view.step_choice(&plugin, &spec, &choices, event, cx);
                    }
                }))
                .flex()
                .flex_wrap()
                .gap_1()
                .children(choices.iter().enumerate().map(|(offset, choice)| {
                    let checked = *value == SettingValue::Text(choice.clone());
                    let (plugin, spec, choice) = (plugin.clone(), spec.clone(), choice.clone());
                    chip(
                        ("plugin-setting-choice", index * 64 + offset),
                        choice.clone(),
                        checked,
                        group_focused,
                        palette,
                    )
                    .aria_position_in_set(offset + 1)
                    .aria_size_of_set(choices.len())
                    .on_click(cx.listener(
                        move |view, _: &ClickEvent, _, cx| {
                            view.edit(&plugin, &spec, SettingValue::Text(choice.clone()), cx);
                        },
                    ))
                }))
                .into_any_element(),
            SettingKind::Int { min, max } => Self::field(
                control,
                spec,
                format!("{min} to {max}"),
                palette,
                window,
                cx,
            ),
            SettingKind::Float { min, max } => Self::field(
                control,
                spec,
                format!("{min} to {max}"),
                palette,
                window,
                cx,
            ),
            SettingKind::Text { max_length } => Self::field(
                control,
                spec,
                format!("Up to {max_length} characters"),
                palette,
                window,
                cx,
            ),
        };
        div()
            .id(("plugin-setting", index))
            .role(Role::Group)
            .aria_label(spec.label.clone())
            .aria_description(spec.help.clone().unwrap_or_default())
            .flex()
            .flex_col()
            .gap_2()
            .py_1()
            .child(
                div()
                    .flex()
                    .items_start()
                    .gap_3()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(spec.label.clone()),
                            )
                            .children(
                                spec.help
                                    .clone()
                                    .map(|help| div().text_color(palette.muted()).child(help)),
                            ),
                    )
                    .children(reset),
            )
            .child(input)
    }
}

impl Render for PluginManagerView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::new(&self.theme);
        let banner = banner(self.model.read(cx).manager()).map(|text| {
            div()
                .id("plugin-banner")
                .role(Role::Status)
                .aria_label(text.clone())
                .px_4()
                .py_2()
                .border_b_1()
                .border_color(palette.rule())
                .font_weight(FontWeight::MEDIUM)
                .child(text)
        });
        let error = self.error.clone().map(|error| {
            div()
                .id("plugin-error")
                .role(Role::Alert)
                .aria_label(error.clone())
                .px_4()
                .py_2()
                .border_b_1()
                .border_color(palette.rule())
                .child(error)
        });
        let page = match self.status(cx) {
            Some(status) => self.page(status, palette, window, cx).into_any_element(),
            None => div()
                .id("plugin-empty")
                .role(Role::Status)
                .aria_label("No format providers")
                .flex_1()
                .p_4()
                .text_color(palette.muted())
                .child("No format providers")
                .into_any_element(),
        };
        let rescan = Action::Rescan;
        div()
            .id("plugin-manager")
            .size_full()
            .flex()
            .flex_col()
            .text_size(px(13.0))
            .bg(palette.surface)
            .text_color(palette.ink)
            .children(banner)
            .children(error)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .child(self.list(palette, window, cx))
                    .child(page),
            )
            .child(
                div()
                    .px_4()
                    .py_2()
                    .flex()
                    .border_t_1()
                    .border_color(palette.rule())
                    .child(self.button(BUTTONS - 1, rescan, "", palette, cx)),
            )
    }
}

/// What "Open with" chooses a provider for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OpenWithTarget {
    /// Every file with this extension, without the dot.
    Extension(String),
    /// One book, under the key the application gives it.
    Book {
        /// The book's key: its path.
        key: String,
        /// The extension of its pages, which orders the choices.
        extension: String,
    },
}

/// One choice "Open with" offers.
struct Entry {
    /// The provider, or `None` to leave the choice to Leafturn.
    provider: Option<String>,
    label: String,
}

/// "Open with": the automatic choice, then every active provider, those
/// listing the extension first, then a chosen provider that is not active.
/// A choice must still recognise the bytes.
pub struct OpenWithPicker {
    model: Entity<PluginsModel>,
    palette: Palette,
    target: OpenWithTarget,
    error: Option<String>,
    focus: FocusHandle,
    _subscription: Subscription,
}

impl OpenWithPicker {
    /// Builds the picker for `target` in `theme`'s colours.
    pub fn new(
        model: Entity<PluginsModel>,
        target: OpenWithTarget,
        theme: &ReaderTheme,
        cx: &mut Context<Self>,
    ) -> Self {
        let subscription = cx.subscribe(&model, |_, _, PluginsChanged, cx| cx.notify());
        Self {
            model,
            palette: Palette::new(theme),
            target,
            error: None,
            focus: cx.focus_handle().tab_stop(true),
            _subscription: subscription,
        }
    }

    /// What is offered, and which entry is chosen.
    fn entries(&self, cx: &App) -> (Vec<Entry>, usize) {
        let manager = self.model.read(cx).manager();
        let (extension, chosen, fallback) = match &self.target {
            OpenWithTarget::Extension(extension) => {
                (extension, manager.extension_pin(extension), None)
            }
            // Without a choice of its own, a book's pages go where the
            // extension's choice sends them.
            OpenWithTarget::Book { key, extension } => (
                extension,
                manager.book_pin(key),
                manager.extension_pin(extension),
            ),
        };
        let choices = manager.open_with_choices(extension);
        let active = |id: &str| choices.iter().find(|choice| choice.id == id);
        let automatic = match fallback.and_then(active) {
            Some(choice) => format!("As other .{extension} files: {}", choice.name),
            None => "Automatically: the provider that recognises it best".to_owned(),
        };
        let mut entries = vec![Entry {
            provider: None,
            label: automatic,
        }];
        entries.extend(choices.iter().map(|choice| Entry {
            provider: Some(choice.id.clone()),
            label: if choice.lists_extension {
                format!(
                    "{} ({}), lists .{extension}",
                    choice.name,
                    choice.trust.label()
                )
            } else {
                format!("{} ({})", choice.name, choice.trust.label())
            },
        }));
        // A choice whose provider is off or gone still shows, so the user
        // sees why the automatic order applies.
        if let Some(id) = chosen.filter(|id| active(id).is_none()) {
            let name = manager.status(id).map_or(id, |status| status.name.as_str());
            entries.push(Entry {
                provider: Some(id.to_owned()),
                label: format!("{name}, not available now"),
            });
        }
        let current = entries
            .iter()
            .position(|entry| entry.provider.as_deref() == chosen)
            .unwrap_or(0);
        (entries, current)
    }

    /// Chooses `provider` for the target, or `None` for the automatic choice.
    pub fn choose(&mut self, provider: Option<&str>, cx: &mut Context<Self>) {
        let target = self.target.clone();
        let result = self.model.update(cx, |model, cx| {
            model.change(
                |manager| match &target {
                    OpenWithTarget::Extension(extension) => {
                        manager.pin_extension(extension, provider)
                    }
                    OpenWithTarget::Book { key, .. } => manager.pin_book(key, provider),
                },
                cx,
            )
        });
        self.error = result.err().map(|error| error.to_string());
        cx.notify();
    }

    fn key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let (entries, current) = self.entries(cx);
        let next = match event.keystroke.key.as_str() {
            "up" | "left" => current.saturating_sub(1),
            "down" | "right" => (current + 1).min(entries.len() - 1),
            _ => return,
        };
        cx.stop_propagation();
        if next != current {
            self.choose(entries[next].provider.as_deref(), cx);
        }
    }

    fn title(&self) -> String {
        match &self.target {
            OpenWithTarget::Extension(extension) => format!("Open .{extension} files with"),
            OpenWithTarget::Book { key, .. } => format!("Open {key} with"),
        }
    }
}

impl Render for OpenWithPicker {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = self.palette;
        let (entries, current) = self.entries(cx);
        let focused = self.focus.is_focused(window);
        let count = entries.len();
        let options = entries.into_iter().enumerate().map(|(index, entry)| {
            let provider = entry.provider;
            chip(
                ("open-with-choice", index),
                entry.label,
                index == current,
                focused,
                palette,
            )
            .aria_position_in_set(index + 1)
            .aria_size_of_set(count)
            .on_click(cx.listener(move |picker, _: &ClickEvent, _, cx| {
                picker.choose(provider.as_deref(), cx);
            }))
        });
        let error = self.error.clone().map(|error| {
            div()
                .id("open-with-error")
                .role(Role::Alert)
                .aria_label(error.clone())
                .child(error)
        });
        let title: SharedString = self.title().into();
        div()
            .id("open-with")
            .track_focus(&self.focus)
            .role(Role::RadioGroup)
            .aria_label(title.clone())
            .on_key_down(cx.listener(Self::key))
            .size_full()
            .p_4()
            .flex()
            .flex_col()
            .items_start()
            .gap_2()
            .text_size(px(13.0))
            .bg(palette.surface)
            .text_color(palette.ink)
            .child(div().font_weight(FontWeight::SEMIBOLD).child(title))
            .children(options)
            .children(error)
    }
}

#[cfg(test)]
mod tests;
