//! GPUI Kit view for the first-run NeeView import wizard.

use gpui_kit::base::TestTextExt as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, AppContext as _, Bounds, ClickEvent, Context, CursorStyle, Div, Entity, EventEmitter,
    FocusHandle, Focusable, FontWeight, Hsla, InteractiveElement as _, IntoElement, KeyDownEvent,
    ParentElement as _, Render, Role, SharedString, StatefulInteractiveElement as _, Styled as _,
    Subscription, TitlebarOptions, Window, WindowBounds, WindowHandle, WindowOptions,
    component::Theme as KitTheme,
    component::input::{Input, InputEvent, InputState},
    div, px, size, transparent_black,
};
use lt_settings::neeview::apply::{ProfileApplyReport, ProfileTarget};
use lt_settings::neeview::report::Report;
use lt_theme::{BackgroundMode, ColorToken, ReaderTheme};

use crate::reader::{
    page_list::RowColors,
    theme::{alpha, paint},
};

use super::controller::{ImportWizardController, WizardStep};

/// Width of keyboard focus rings. Controls reserve it so layout never shifts.
const RING: f32 = 2.0;
const REVIEW_ROWS: usize = 24;

/// Events emitted when the first-run import wizard finishes or is skipped.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ImportWizardEvent {
    /// The user applied the import into their profile.
    Completed(ProfileApplyReport),
    /// The user skipped the wizard without importing.
    Skipped,
}

/// Theme-token palette derived exclusively from [`ReaderTheme`].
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

    fn boundary(self) -> Hsla {
        self.ink.opacity(alpha::HOVER_BORDER)
    }
}

struct ButtonSpec {
    id: &'static str,
    label: &'static str,
    primary: bool,
}

/// First-run NeeView import wizard view.
pub struct ImportWizardView {
    controller: ImportWizardController,
    theme: ReaderTheme,
    root_focus: FocusHandle,
    primary_focus: FocusHandle,
    secondary_focus: FocusHandle,
    add_rule_focus: FocusHandle,
    review_focus: FocusHandle,
    remove_rule_focus: Vec<FocusHandle>,
    review_scroll: gpui_kit::ScrollHandle,
    source_input: Entity<InputState>,
    rule_input: Entity<InputState>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<ImportWizardEvent> for ImportWizardView {}

impl Focusable for ImportWizardView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.root_focus.clone()
    }
}

impl ImportWizardView {
    /// Reader palette for a first-run wizard, before there is a reader window.
    #[must_use]
    pub fn default_theme() -> ReaderTheme {
        crate::reader::theme::built_in_theme(lt_theme::ThemeType::Dark, true)
    }

    /// Opens a standalone wizard window targeting `target` with `theme`.
    ///
    /// # Errors
    ///
    /// Returns the platform error if a new window cannot be opened.
    pub fn open(
        target: ProfileTarget,
        theme: ReaderTheme,
        cx: &mut App,
    ) -> gpui_kit::Result<WindowHandle<Self>> {
        if !cx.has_global::<KitTheme>() {
            gpui_kit::init(cx);
        }
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                None,
                size(px(680.0), px(540.0)),
                cx,
            ))),
            window_min_size: Some(size(px(500.0), px(380.0))),
            titlebar: Some(TitlebarOptions {
                title: Some("Leafturn — Import from NeeView".into()),
                ..TitlebarOptions::default()
            }),
            ..WindowOptions::default()
        };
        crate::window::open(options, cx, |window, cx| {
            cx.new(|cx| Self::new(ImportWizardController::new(target), theme, window, cx))
        })
    }

    /// Creates a wizard view driven by `controller` and styled with `theme`.
    pub fn new(
        controller: ImportWizardController,
        theme: ReaderTheme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let source_default = controller.source_path().to_owned();
        let remove_rule_focus = controller
            .path_rules()
            .iter()
            .map(|_| cx.focus_handle().tab_stop(true))
            .collect();
        let source_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Path to NeeView profile folder or backup.nvzip")
                .default_value(source_default)
        });
        let rule_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(r"Mapping rule, e.g. D:\Manga=/mnt/manga or \\NAS\Comics=/mnt/comics")
        });

        let root_focus = cx.focus_handle();
        let primary_focus = cx.focus_handle().tab_stop(true);
        let secondary_focus = cx.focus_handle().tab_stop(true);
        let add_rule_focus = cx.focus_handle().tab_stop(true);
        let review_focus = cx.focus_handle().tab_stop(true);
        primary_focus.focus(window, cx);

        let subscriptions = vec![
            cx.subscribe_in(
                &source_input,
                window,
                |view, input, event: &InputEvent, _window, cx| {
                    if matches!(event, InputEvent::Change) {
                        let value = input.read(cx).value().to_string();
                        view.controller.set_source_path(value);
                        cx.notify();
                    }
                },
            ),
            cx.subscribe_in(
                &rule_input,
                window,
                |view, _, event: &InputEvent, window, cx| {
                    if let InputEvent::PressEnter { secondary, .. } = event {
                        if *secondary {
                            let _ = view.preview(window, cx);
                        } else {
                            let _ = view.add_rule_from_input(window, cx);
                        }
                    }
                },
            ),
        ];

        Self {
            controller,
            theme,
            root_focus,
            primary_focus,
            secondary_focus,
            add_rule_focus,
            review_focus,
            remove_rule_focus,
            review_scroll: gpui_kit::ScrollHandle::new(),
            source_input,
            rule_input,
            _subscriptions: subscriptions,
        }
    }

    /// Read-only access to the underlying controller state.
    #[must_use]
    pub const fn controller(&self) -> &ImportWizardController {
        &self.controller
    }

    /// Current wizard step.
    #[must_use]
    pub const fn step(&self) -> WizardStep {
        self.controller.step()
    }

    /// Switches the active theme immediately.
    pub fn set_theme(&mut self, theme: ReaderTheme, cx: &mut Context<Self>) {
        self.theme = theme;
        cx.notify();
    }

    /// Sets the source path in both the input state and the controller.
    pub fn set_source(&mut self, path: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.controller.set_source_path(path);
        self.source_input.update(cx, |input, cx| {
            input.set_value(path.to_owned(), window, cx);
        });
        cx.notify();
    }

    /// Adds a path mapping rule directly (for programmatic/headless driving).
    pub fn add_rule(&mut self, rule: &str, cx: &mut Context<Self>) -> Result<(), String> {
        let result = self.controller.add_mapping_rule(rule);
        if self.remove_rule_focus.len() < self.controller.path_rules().len() {
            self.remove_rule_focus
                .push(cx.focus_handle().tab_stop(true));
        }
        cx.notify();
        result
    }

    /// Removes the path mapping rule at `index`.
    pub fn remove_rule(&mut self, index: usize, cx: &mut Context<Self>) {
        if index < self.remove_rule_focus.len() {
            self.remove_rule_focus.remove(index);
            self.controller.remove_mapping_rule(index);
            cx.notify();
        }
    }

    /// Advances from Welcome to SourceAndMapping.
    pub fn begin(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.controller.begin();
        self.source_input
            .update(cx, |input, cx| input.focus(window, cx));
        cx.notify();
    }

    /// Runs the dry-run preview and advances to Review on success.
    pub fn preview(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Result<(), String> {
        self.add_rule_from_input(window, cx)?;
        let result = self.controller.run_dry_run().map(|_| ());
        if result.is_ok() {
            self.review_scroll
                .set_offset(gpui_kit::point(px(0.0), px(0.0)));
            self.review_focus.focus(window, cx);
        }
        cx.notify();
        result
    }

    /// Applies the reviewed plan atomically and emits [`ImportWizardEvent::Completed`].
    pub fn confirm_apply(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let report = self.controller.apply().cloned()?;
        self.primary_focus.focus(window, cx);
        cx.emit(ImportWizardEvent::Completed(report));
        cx.notify();
        Ok(())
    }

    /// Skips the wizard and emits [`ImportWizardEvent::Skipped`].
    pub fn skip(&mut self, cx: &mut Context<Self>) {
        if self.controller.skip().is_ok() {
            cx.emit(ImportWizardEvent::Skipped);
        }
        cx.notify();
    }

    /// Navigates back one step (or skips when on Welcome).
    pub fn back_or_skip(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.controller.step() {
            WizardStep::Welcome => self.skip(cx),
            WizardStep::SourceAndMapping => {
                self.controller.back();
                self.primary_focus.focus(window, cx);
                cx.notify();
            }
            WizardStep::Review => {
                self.controller.back();
                self.source_input
                    .update(cx, |input, cx| input.focus(window, cx));
                cx.notify();
            }
            WizardStep::Complete => {}
        }
    }

    fn add_rule_from_input(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let text = self.rule_input.read(cx).value().to_string();
        if text.trim().is_empty() {
            return Ok(());
        }
        let result = self.add_rule(&text, cx);
        if result.is_ok() {
            self.rule_input.update(cx, |input, cx| {
                input.set_value(String::new(), window, cx);
            });
        }
        cx.notify();
        result
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event.keystroke.key.as_str() {
            "escape" => {
                self.back_or_skip(window, cx);
                cx.stop_propagation();
            }
            "enter"
                if event.keystroke.modifiers.control
                    || event.keystroke.modifiers.platform
                    || self.primary_focus.is_focused(window) =>
            {
                self.activate_primary(window, cx);
                cx.stop_propagation();
            }
            "up" | "down" | "pageup" | "pagedown" | "home" | "end"
                if self.controller.step() == WizardStep::Review
                    && self.review_focus.is_focused(window) =>
            {
                let offset = self.review_scroll.offset();
                let delta = match event.keystroke.key.as_str() {
                    "up" => px(32.0),
                    "down" => px(-32.0),
                    "pageup" => self.review_scroll.bounds().size.height,
                    "pagedown" => -self.review_scroll.bounds().size.height,
                    "home" => -offset.y,
                    _ => -self.review_scroll.max_offset().y - offset.y,
                };
                let y = (offset.y + delta).clamp(-self.review_scroll.max_offset().y, px(0.0));
                self.review_scroll.set_offset(gpui_kit::point(offset.x, y));
                cx.notify();
                cx.stop_propagation();
            }
            "enter" if self.secondary_focus.is_focused(window) => {
                self.back_or_skip(window, cx);
                cx.stop_propagation();
            }
            "enter" if self.add_rule_focus.is_focused(window) => {
                let _ = self.add_rule_from_input(window, cx);
                cx.stop_propagation();
            }
            _ => {}
        }
    }

    fn activate_primary(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.controller.step() {
            WizardStep::Welcome => self.begin(window, cx),
            WizardStep::SourceAndMapping => {
                let _ = self.preview(window, cx);
            }
            WizardStep::Review => {
                let _ = self.confirm_apply(window, cx);
            }
            WizardStep::Complete => window.remove_window(),
        }
    }

    fn render_button(
        &self,
        spec: ButtonSpec,
        focus: &FocusHandle,
        palette: Palette,
        window: &Window,
        on_click: impl Fn(&mut Self, &ClickEvent, &mut Window, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let focused = focus.is_focused(window);
        let border = if focused {
            palette.rows.focus
        } else {
            palette.boundary()
        };
        let fill = if spec.primary {
            palette.ink.opacity(alpha::SELECTED_FILL)
        } else {
            transparent_black()
        };
        div()
            .id(spec.id)
            .role(Role::Button)
            .aria_label(spec.label)
            .track_focus(focus)
            .cursor(CursorStyle::PointingHand)
            .px(px(14.0))
            .py(px(7.0))
            .rounded(px(6.0))
            .border(px(RING))
            .border_color(border)
            .bg(fill)
            .text_color(palette.ink)
            .font_weight(if spec.primary {
                FontWeight::SEMIBOLD
            } else {
                FontWeight::NORMAL
            })
            .on_click(cx.listener(on_click))
            .child(spec.label)
    }

    fn render_body(&self, palette: Palette, window: &Window, cx: &mut Context<Self>) -> Div {
        match self.controller.step() {
            WizardStep::Welcome => div()
                .flex()
                .flex_col()
                .gap(px(10.0))
                .child(
                    div()
                        .text_color(palette.ink)
                        .child("Bring your NeeView 46.3 settings, per-field opening policies, shortcuts, history, bookmarks, and playlists into Leafturn."),
                )
                .child(
                    div()
                        .text_color(palette.muted())
                        .child("• Your NeeView profile or .nvzip backup is read-only and never modified."),
                )
                .child(
                    div()
                        .text_color(palette.muted())
                        .child("• Thumbnail caches and native plugin binaries are never read or imported."),
                )
                .child(
                    div()
                        .text_color(palette.muted())
                        .child("• If saving fails, Leafturn restores the profile files it changed."),
                ),
            WizardStep::SourceAndMapping => {
                let mut rules_list = div().flex().flex_col().gap(px(6.0));
                for (idx, (rule, focus)) in self.controller.path_rules().iter().zip(&self.remove_rule_focus).enumerate() {
                    let rule_text = rule.clone();
                    rules_list = rules_list.child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .px(px(10.0))
                            .py(px(6.0))
                            .rounded(px(4.0))
                            .border(px(1.0))
                            .border_color(palette.rule())
                            .child(div().text_color(palette.ink).child(rule_text))
                            .child(
                                div()
                                    .id(("remove-rule", idx))
                                    .role(Role::Button)
                                    .aria_label(format!("Remove rule {rule}"))
                                    .track_focus(focus)
                                    .border(px(1.0))
                                    .border_color(if focus.is_focused(window) {
                                        palette.ink
                                    } else {
                                        transparent_black()
                                    })
                                    .on_key_down(cx.listener(move |view, event: &KeyDownEvent, window, cx| {
                                        if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                                            view.remove_rule(idx, cx);
                                            view.add_rule_focus.focus(window, cx);
                                            cx.stop_propagation();
                                        }
                                    }))
                                    .cursor(CursorStyle::PointingHand)
                                    .px(px(8.0))
                                    .py(px(2.0))
                                    .text_color(palette.muted())
                                    .on_click(cx.listener(move |view, _, _, cx| {
                                        view.remove_rule(idx, cx);
                                    }))
                                    .child("Remove"),
                            ),
                    );
                }
                div()
                    .flex()
                    .flex_col()
                    .gap(px(12.0))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(4.0))
                            .child(
                                div()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette.ink)
                                    .child("NeeView profile folder or .nvzip backup"),
                            )
                            .child(Input::new(&self.source_input)),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette.ink)
                                    .child("Windows-to-native path mappings (optional)"),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .gap(px(8.0))
                                    .items_center()
                                    .child(div().flex_1().child(Input::new(&self.rule_input)))
                                    .child(self.render_button(
                                        ButtonSpec {
                                            id: "add-rule",
                                            label: "Add Rule",
                                            primary: false,
                                        },
                                        &self.add_rule_focus,
                                        palette,
                                        window,
                                        |view, _, window, cx| { let _ = view.add_rule_from_input(window, cx); },
                                        cx,
                                    )),
                            )
                            .child(rules_list),
                    )
            }
            WizardStep::Review => {
                let mut body = div().flex().flex_col().gap(px(8.0));
                if let Some(plan) = self.controller.plan() {
                    let report = &plan.report;
                    body = body
                        .child(
                            div()
                                .text_color(palette.ink)
                                .font_weight(FontWeight::MEDIUM)
                                .child(format!(
                                    "Files read: {} · Declined: {} · Unmapped: {} · Conflicts: {}",
                                    report.files.len() + report.files_not_listed,
                                    report.declined.len() + report.declined_not_listed,
                                    report.unmapped.len() + report.unmapped_not_listed,
                                    report.conflicts.len() + report.conflicts_not_listed
                                )),
                        )
                        .child(
                            div()
                                .text_color(palette.muted())
                                .child(format!("Source fingerprint: {}", plan.fingerprint.0)),
                        );
                    for (kind, amount) in &report.counts {
                        body = body.child(
                            div()
                                .text_color(palette.ink)
                                .child(format!("  {kind}: {amount}")),
                        );
                    }
                    body = body.child(review_scripts(report, palette));
                    body = body.child(review_list(
                        "Unresolved Windows roots", report.unresolved_roots.len(), report.unresolved_roots_not_listed,
                        report.unresolved_roots.iter().map(|(root, count)| format!("{root} ({count} locations)")), palette,
                    ))
                    .child(review_list(
                        "Unresolvable paths", report.unresolvable.len(), report.unresolvable_not_listed,
                        report.unresolvable.iter().cloned(), palette,
                    ))
                    .child(review_list(
                        "Declined", report.declined.len(), report.declined_not_listed,
                        report.declined.iter().map(|item| format!("[{}] {} {}: {}", item.category, item.file, item.at, item.reason)), palette,
                    ))
                    .child(review_list(
                        "Unmapped", report.unmapped.len(), report.unmapped_not_listed,
                        report.unmapped.iter().map(|item| format!("{} {}: {}", item.file, item.at, item.why)), palette,
                    ))
                    .child(review_list(
                        "Conflicts", report.conflicts.len(), report.conflicts_not_listed,
                        report.conflicts.iter().map(|item| format!("{} {}: {}", item.file, item.at, item.detail)), palette,
                    ))
                    .child(review_list(
                        "Notes", report.notes.len(), report.notes_not_listed, report.notes.iter().cloned(), palette,
                    ));

                }
                body
            }
            WizardStep::Complete => {
                let mut body = div().flex().flex_col().gap(px(8.0));
                if let Some(report) = self.controller.apply_report() {
                    let headline = if report.is_noop() {
                        "Already up to date — no files were modified."
                    } else {
                        "Import complete."
                    };
                    body = body
                        .child(
                            div()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette.ink)
                                .child(headline),
                        )
                        .child(div().text_color(palette.muted()).child(format!(
                            "Books written: {} · History: {} · Bookmarks: {} · Search terms added: {}",
                            report.books_written,
                            report.history_written,
                            report.bookmarks_written,
                            report.search_histories_added
                        )))
                        .child(
                            div()
                                .text_color(palette.muted())
                                .child(format!("Source fingerprint: {}", report.fingerprint)),
                        );
                }
                body
            }
        }
    }

    fn render_footer(&self, palette: Palette, window: &Window, cx: &mut Context<Self>) -> Div {
        let mut row = div()
            .flex()
            .flex_row()
            .justify_between()
            .items_center()
            .pt(px(12.0))
            .border_t(px(1.0))
            .border_color(palette.rule());

        match self.controller.step() {
            WizardStep::Welcome => {
                row = row
                    .child(self.render_button(
                        ButtonSpec {
                            id: "wizard-skip",
                            label: "Skip for Now",
                            primary: false,
                        },
                        &self.secondary_focus,
                        palette,
                        window,
                        |view, _, _, cx| view.skip(cx),
                        cx,
                    ))
                    .child(self.render_button(
                        ButtonSpec {
                            id: "wizard-start",
                            label: "Start Import",
                            primary: true,
                        },
                        &self.primary_focus,
                        palette,
                        window,
                        |view, _, window, cx| view.begin(window, cx),
                        cx,
                    ));
            }
            WizardStep::SourceAndMapping => {
                row = row
                    .child(self.render_button(
                        ButtonSpec {
                            id: "wizard-back",
                            label: "Back",
                            primary: false,
                        },
                        &self.secondary_focus,
                        palette,
                        window,
                        |view, _, window, cx| view.back_or_skip(window, cx),
                        cx,
                    ))
                    .child(self.render_button(
                        ButtonSpec {
                            id: "wizard-preview",
                            label: "Preview Import",
                            primary: true,
                        },
                        &self.primary_focus,
                        palette,
                        window,
                        |view, _, window, cx| {
                            let _ = view.preview(window, cx);
                        },
                        cx,
                    ));
            }
            WizardStep::Review => {
                row = row
                    .child(self.render_button(
                        ButtonSpec {
                            id: "wizard-back",
                            label: "Back",
                            primary: false,
                        },
                        &self.secondary_focus,
                        palette,
                        window,
                        |view, _, window, cx| view.back_or_skip(window, cx),
                        cx,
                    ))
                    .child(self.render_button(
                        ButtonSpec {
                            id: "wizard-apply",
                            label: "Apply Import",
                            primary: true,
                        },
                        &self.primary_focus,
                        palette,
                        window,
                        |view, _, window, cx| {
                            let _ = view.confirm_apply(window, cx);
                        },
                        cx,
                    ));
            }
            WizardStep::Complete => {
                row = row.child(div()).child(self.render_button(
                    ButtonSpec {
                        id: "wizard-finish",
                        label: "Done",
                        primary: true,
                    },
                    &self.primary_focus,
                    palette,
                    window,
                    |_view, _, window, _cx| {
                        window.remove_window();
                    },
                    cx,
                ));
            }
        }
        row
    }
}

fn review_scripts(report: &Report, palette: Palette) -> Div {
    let mut section = div().flex().flex_col().gap(px(8.0));
    if report.legacy_scripts.is_empty() {
        return section;
    }
    let title = "Legacy script porting guidance";
    section = section.child(
        div()
            .font_weight(FontWeight::MEDIUM)
            .child(title.test_text(title)),
    );
    let omitted =
        report.legacy_scripts_not_listed + report.legacy_scripts.len().saturating_sub(REVIEW_ROWS);
    if omitted > 0 {
        let message = SharedString::from(format!("{omitted} scripts not listed"));
        section = section.child(div().child(message.clone().test_text(message)));
    }
    for script in report.legacy_scripts.iter().take(REVIEW_ROWS) {
        let mut rows = div().flex().flex_col().gap(px(3.0)).pl(px(8.0));
        for (index, line) in script.lines(REVIEW_ROWS).into_iter().enumerate() {
            let line = SharedString::from(line);
            rows = rows.child(
                div()
                    .text_color(palette.ink)
                    .when(index == 0, |row| row.font_weight(FontWeight::MEDIUM))
                    .child(line.clone().test_text(line)),
            );
        }
        section = section.child(rows);
    }
    section
}

fn review_list(
    title: &'static str,
    listed: usize,
    overflow: usize,
    entries: impl Iterator<Item = String>,
    palette: Palette,
) -> Div {
    let mut section = div().flex().flex_col().gap(px(3.0));
    if listed + overflow == 0 {
        return section;
    }
    section = section.child(
        div()
            .font_weight(FontWeight::MEDIUM)
            .child(title.test_text(title)),
    );
    for entry in entries.take(REVIEW_ROWS) {
        let entry = SharedString::from(entry);
        section = section.child(
            div()
                .text_color(palette.ink)
                .child(entry.clone().test_text(entry)),
        );
    }
    let remaining = listed.saturating_sub(REVIEW_ROWS) + overflow;
    if remaining > 0 {
        section = section.child(
            div()
                .text_color(palette.ink)
                .child(format!("{remaining} more items")),
        );
    }
    section
}

impl Render for ImportWizardView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::new(&self.theme);
        let step = self.controller.step();
        let mut root = div()
            .id("neeview-import-wizard")
            .role(Role::Dialog)
            .aria_label(step.title())
            .track_focus(&self.root_focus)
            .on_key_down(cx.listener(Self::on_key_down))
            .flex()
            .flex_col()
            .justify_between()
            .size_full()
            .p(px(20.0))
            .gap(px(14.0))
            .bg(palette.surface)
            .text_color(palette.ink)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .pb(px(10.0))
                    .border_b(px(1.0))
                    .border_color(palette.rule())
                    .child(
                        div()
                            .text_color(palette.muted())
                            .child(format!("Step {} of 4", step.number())),
                    )
                    .child(
                        div()
                            .font_weight(FontWeight::BOLD)
                            .text_color(palette.ink)
                            .child(step.title()),
                    ),
            )
            .child(
                div()
                    .id("wizard-content")
                    .flex_1()
                    .min_h(px(0.0))
                    .overflow_y_scroll()
                    .track_scroll(&self.review_scroll)
                    .when(step == WizardStep::Review, |body| {
                        body.track_focus(&self.review_focus)
                            .border(px(1.0))
                            .border_color(if self.review_focus.is_focused(window) {
                                palette.ink
                            } else {
                                transparent_black()
                            })
                            .aria_label("Import review details")
                    })
                    .child(self.render_body(palette, window, cx)),
            );

        if let Some(error) = self.controller.error() {
            root = root.child(
                div()
                    .id("wizard-error")
                    .role(Role::Alert)
                    .px(px(12.0))
                    .py(px(8.0))
                    .rounded(px(6.0))
                    .border(px(1.0))
                    .border_color(palette.boundary())
                    .text_color(palette.ink)
                    .child(error.to_owned()),
            );
        }

        root.child(self.render_footer(palette, window, cx))
    }
}
