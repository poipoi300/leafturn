//! The review side of the Scripts page, where scripts run: the files, and
//! for the selected one what its review covers and the actions on it.

use std::sync::Arc;

use gpui_kit::base::{Scrollbar, ScrollbarMode};
use gpui_kit::{
    App, ClickEvent, Context, CursorStyle, Div, Entity, FocusHandle, FontWeight,
    InteractiveElement as _, IntoElement as _, ListAlignment, ListState, ParentElement as _, Role,
    SharedString, Stateful, StatefulInteractiveElement as _, Styled as _, Window,
    component::Theme as KitTheme, div, list, px, relative, transparent_black,
};
use lt_command::ScriptEvent;
use lt_script::registry::{MAX_SCRIPTS, review_lines, sha256_hex, visible};
use lt_script::{Grant, ReviewError, Script};

use super::super::{Palette, RING, SettingsWindow};
use super::note;
use crate::reader::scripts::{Listed, ReviewState, ScriptsModel};

const ROW_HEIGHT: f32 = 18.0;
/// The source view's tallest height; longer texts scroll.
const SOURCE_HEIGHT: f32 = 320.0;
/// Rows of room the source view keeps beyond one per line, for lines that
/// wrap.
const SPARE_ROWS: usize = 4;

/// The page's selection, focus and the source lines drawn for it.
pub(super) struct Review {
    /// The stem whose review the page shows.
    pub(super) selected: Option<String>,
    rows: Vec<FocusHandle>,
    pub(super) approve: FocusHandle,
    pub(super) withdraw: FocusHandle,
    source: ListState,
    /// What the last action said.
    pub(super) notice: Option<String>,
    /// The text whose lines are drawn, by digest, and the lines.
    pub(super) drawn: Option<([u8; 32], Arc<[SharedString]>)>,
}

impl Review {
    pub(super) fn new(cx: &mut App) -> Self {
        Self {
            selected: None,
            rows: Vec::new(),
            approve: cx.focus_handle().tab_stop(true),
            withdraw: cx.focus_handle().tab_stop(true),
            source: ListState::new(0, ListAlignment::Top, px(ROW_HEIGHT * 8.0)),
            notice: None,
            drawn: None,
        }
    }
}

/// What a grant lets an approved script do, for the review.
const fn grant_line(grant: Grant) -> &'static str {
    match grant {
        Grant::Config => "Change settings (config)",
        Grant::Command => "Run reader commands (command)",
        Grant::Message => "Show messages and toasts (message)",
    }
}

fn state_line(state: &ReviewState) -> String {
    match state {
        ReviewState::Unreviewed => "Not approved: it does not run".to_owned(),
        ReviewState::Approved(grants) if grants.is_empty() => "Approved to read only".to_owned(),
        ReviewState::Approved(grants) => format!(
            "Approved: {}",
            grants
                .iter()
                .map(|grant| grant.name())
                .collect::<Vec<_>>()
                .join(", ")
        ),
        ReviewState::Changed => "Changed since its approval: it does not run".to_owned(),
        ReviewState::MoreGrants => {
            "Changed since its approval and asks for more: it does not run".to_owned()
        }
        ReviewState::Unloadable(problem) => format!("Cannot be reviewed: {problem}"),
    }
}

/// What starts the script: its event, or its command.
fn trigger_line(script: &Script) -> String {
    match script.event() {
        Some(ScriptEvent::Startup) => "Once as Leafturn starts".to_owned(),
        Some(ScriptEvent::BookLoaded) => "After a book opens".to_owned(),
        Some(ScriptEvent::PageChanged) => "After the pages on screen change".to_owned(),
        Some(ScriptEvent::PageEnd) => "When a turn goes past either end of the book".to_owned(),
        Some(ScriptEvent::WindowStateChanged) => {
            "After the window's state changes (not raised yet)".to_owned()
        }
        None => format!("As the command Script_{}", visible(script.stem())),
    }
}

/// One listed file as the page shows it.
struct FileRow {
    stem: String,
    name: String,
    state: String,
}

impl SettingsWindow {
    /// Shows the review of `stem`.
    pub(super) fn select_script(&mut self, stem: &str, cx: &mut Context<Self>) {
        self.scripts.review.selected = Some(stem.to_owned());
        self.scripts.review.notice = None;
        cx.notify();
    }

    /// Approves the selected script's text as the page drew it.
    pub(super) fn approve_script(&mut self, shown: [u8; 32], cx: &mut Context<Self>) {
        let (Some(model), Some(stem)) = (
            ScriptsModel::global(cx),
            self.scripts.review.selected.clone(),
        ) else {
            return;
        };
        let result = model.update(cx, |model, cx| {
            let result = model.approve_shown(&stem, shown, cx);
            if matches!(result, Err(ReviewError::Stale)) {
                model.rescan(cx);
            }
            result
        });
        self.scripts.review.notice = Some(match result {
            Ok(()) => format!(
                "Approved {}. It runs from its next trigger.",
                visible(&stem)
            ),
            Err(ReviewError::Stale) => {
                "The file changed after this page showed it. Nothing was approved; \
                 review the new text."
                    .to_owned()
            }
            Err(error) => format!("Nothing was approved: {error}."),
        });
        cx.notify();
    }

    /// Withdraws the selected script's approval.
    pub(super) fn withdraw_script(&mut self, cx: &mut Context<Self>) {
        let (Some(model), Some(stem)) = (
            ScriptsModel::global(cx),
            self.scripts.review.selected.clone(),
        ) else {
            return;
        };
        model.update(cx, |model, cx| model.withdraw(&stem, cx));
        self.scripts.review.notice = Some(format!(
            "Withdrew the approval of {}. It no longer runs.",
            visible(&stem)
        ));
        cx.notify();
    }

    pub(super) fn scripts_body(
        &mut self,
        panel: Stateful<Div>,
        palette: Palette,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let Some(entity) = ScriptsModel::global(cx) else {
            return panel.child(note(
                "Scripts are not available: Leafturn needs a profile and its script \
                 worker, lt-script-worker, installed beside the program.",
                palette,
            ));
        };
        let model = entity.read(cx);
        let mut panel = panel;
        if let Some(folder) = model.folder() {
            panel = panel.child(note(&format!("Folder: {}", folder.display()), palette));
        }
        if let Some(problem) = model.problem() {
            panel = panel.child(alert("scripts-problem", problem.to_owned()));
        }
        if !model.loaded() {
            return panel.child(note("Reading the scripts folder…", palette));
        }
        if model.files().is_empty() {
            return panel.child(note(
                "No scripts yet. Put .luau files in the folder, then open this page again.",
                palette,
            ));
        }
        if model.omitted() > 0 {
            panel = panel.child(note(
                &format!(
                    "{} more files were not read: Leafturn reads the first {MAX_SCRIPTS} by name.",
                    model.omitted(),
                ),
                palette,
            ));
        }
        let files: Vec<FileRow> = model
            .files()
            .iter()
            .map(|listed: &Listed| FileRow {
                stem: listed.stem.clone(),
                name: visible(&listed.name),
                state: state_line(&model.state_of(listed)),
            })
            .collect();
        let review = &mut self.scripts.review;
        if review
            .selected
            .as_ref()
            .is_none_or(|selected| !files.iter().any(|file| file.stem == *selected))
        {
            review.selected = files.first().map(|file| file.stem.clone());
        }
        while review.rows.len() < files.len() {
            review.rows.push(cx.focus_handle().tab_stop(true));
        }
        let selected = review.selected.clone();
        let mut list = div()
            .id("script-files")
            .role(Role::ListBox)
            .aria_label("Script files")
            .flex()
            .flex_col()
            .gap_0p5();
        for (position, file) in files.iter().enumerate() {
            let chosen = selected.as_deref() == Some(file.stem.as_str());
            list = list.child(self.file_row(position, file, chosen, palette, window, cx));
        }
        panel = panel.child(list);
        if let Some(stem) = selected {
            panel = panel.child(self.review(&entity, &stem, palette, cx));
        }
        panel
    }

    fn file_row(
        &self,
        position: usize,
        file: &FileRow,
        chosen: bool,
        palette: Palette,
        window: &Window,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let rows = palette.rows;
        let ink = palette.ink;
        let focus = &self.scripts.review.rows[position];
        let stem = file.stem.clone();
        div()
            .id(("script-file", position))
            .track_focus(focus)
            .role(Role::ListBoxOption)
            .aria_label(format!("{}: {}", file.name, file.state))
            .aria_selected(chosen)
            .cursor(CursorStyle::PointingHand)
            .px_3()
            .py_1()
            .flex()
            .justify_between()
            .gap_3()
            .rounded_md()
            .border(px(RING))
            .border_color(if focus.is_focused(window) {
                rows.focus
            } else {
                transparent_black()
            })
            .bg(if chosen {
                rows.current
            } else {
                transparent_black()
            })
            .focus_visible(move |style| style.border_color(ink))
            .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
                view.select_script(&stem, cx);
            }))
            // The name keeps up to half the row; a long state is cut here and
            // shown whole in the review below.
            .child(
                div()
                    .flex_shrink_0()
                    .max_w(relative(0.5))
                    .truncate()
                    .child(file.name.clone()),
            )
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_color(palette.muted())
                    .child(file.state.clone()),
            )
    }

    fn review(
        &mut self,
        model: &Entity<ScriptsModel>,
        stem: &str,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let model = model.read(cx);
        let state = model.state(stem);
        let file = model
            .files()
            .iter()
            .find(|listed| listed.stem == stem)
            .map(|listed| visible(&listed.name))
            .unwrap_or_default();
        let mut page = div()
            .id("script-review")
            .role(Role::Group)
            .aria_label(format!("Review of {file}"))
            .flex()
            .flex_col()
            .gap_3()
            .px_3();
        let Some(script) = model.script(stem).cloned() else {
            return page.child(note(&state_line(&state), palette));
        };
        let header = script.header();
        let title = header
            .name
            .as_deref()
            .map_or_else(|| visible(stem), |name| review_lines(name).join(" "));
        let digest = script.digest();
        page = page.child(
            div()
                .text_size(px(16.0))
                .font_weight(FontWeight::SEMIBOLD)
                .child(title),
        );
        let facts = [
            ("File", file),
            ("Runs", trigger_line(&script)),
            ("State", state_line(&state)),
            ("SHA-256", sha256_hex(&digest)),
        ];
        page = page.child(div().flex().flex_col().gap_1().children(
            facts.into_iter().enumerate().map(|(index, (label, text))| {
                div()
                    .id(("script-fact", index))
                    .role(Role::Group)
                    .aria_label(format!("{label}: {text}"))
                    .flex()
                    .gap_3()
                    .child(
                        div()
                            .w(px(72.0))
                            .flex_shrink_0()
                            .text_color(palette.muted())
                            .child(label),
                    )
                    .child(div().flex_1().min_w_0().child(text))
            }),
        ));
        if let Some(description) = &header.description {
            page = page.child(
                div()
                    .text_color(palette.muted())
                    .child(review_lines(description).join("\n")),
            );
        }
        let asks: Vec<String> = if header.grants.is_empty() {
            vec!["Nothing beyond reading the book and its settings".to_owned()]
        } else {
            header
                .grants
                .iter()
                .map(|grant| grant_line(*grant).to_owned())
                .collect()
        };
        page = page.child(
            div()
                .id("script-asks")
                .role(Role::Group)
                .aria_label("Approving lets it")
                .aria_description(asks.join(". "))
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child("Approving lets it"),
                )
                .children(asks.into_iter().map(|line| div().child(line))),
        );
        let approved = matches!(state, ReviewState::Approved(_));
        let reviewed = approved || matches!(state, ReviewState::Changed | ReviewState::MoreGrants);
        let mut actions = div().flex().flex_wrap().gap_2();
        if !approved {
            actions = actions.child(action_button(
                "script-approve",
                "Approve this text",
                &self.scripts.review.approve,
                palette,
                cx.listener(move |view, _: &ClickEvent, _, cx| view.approve_script(digest, cx)),
            ));
        }
        if reviewed {
            actions = actions.child(action_button(
                "script-withdraw",
                "Withdraw approval",
                &self.scripts.review.withdraw,
                palette,
                cx.listener(|view, _: &ClickEvent, _, cx| view.withdraw_script(cx)),
            ));
        }
        page = page.child(actions);
        if let Some(notice) = &self.scripts.review.notice {
            page = page.child(
                div()
                    .id("script-notice")
                    .role(Role::Status)
                    .aria_label(notice.clone())
                    .font_weight(FontWeight::MEDIUM)
                    .child(notice.clone()),
            );
        }
        let review = &mut self.scripts.review;
        let lines = match &review.drawn {
            Some((drawn, lines)) if *drawn == digest => lines.clone(),
            _ => {
                let lines: Arc<[SharedString]> = review_lines(script.source())
                    .into_iter()
                    .map(SharedString::from)
                    .collect();
                review.source.reset(lines.len());
                review.drawn = Some((digest, lines.clone()));
                lines
            }
        };
        let count = lines.len();
        let mono = cx
            .try_global::<KitTheme>()
            .map(|theme| theme.mono_font_family.clone());
        let muted = palette.muted();
        // Lines wrap at the view's width, so no part of one is ever out of
        // sight; the number column marks where each line starts.
        let mut source = list(review.source.clone(), move |index, _, _| {
            // A list lays each row out alone: without its width the row
            // takes its text's and nothing wraps.
            // The right padding keeps text clear of the scrollbar.
            div()
                .w_full()
                .pr_3()
                .flex()
                .gap_2()
                .min_h(px(ROW_HEIGHT))
                .child(
                    div()
                        .w(px(48.0))
                        .flex_shrink_0()
                        .text_right()
                        .text_color(muted)
                        .child(format!("{}", index + 1)),
                )
                .child(div().flex_1().min_w_0().child(lines[index].clone()))
                .into_any_element()
        });
        // A list that sized itself to its rows would measure them unwrapped,
        // so the view guesses its height and always shows its scrollbar
        // when the rows run past it.
        #[allow(clippy::cast_precision_loss)]
        let rows = (count + SPARE_ROWS) as f32;
        source = source.size_full();
        if let Some(mono) = mono {
            source = source.font_family(mono);
        }
        page.child(
            div()
                .id("script-text")
                .role(Role::Group)
                .aria_label(format!("The text that runs, {count} lines"))
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(format!("The text that runs ({count} lines)")),
                )
                .child(
                    div()
                        .p_2()
                        .rounded_md()
                        .border_1()
                        .border_color(palette.rule())
                        .text_size(px(12.0))
                        .child(
                            div()
                                .relative()
                                .h(px(SOURCE_HEIGHT.min(ROW_HEIGHT * rows)))
                                .child(source)
                                .child(
                                    Scrollbar::vertical(&review.source).mode(ScrollbarMode::Always),
                                ),
                        ),
                ),
        )
    }
}

fn action_button(
    id: &'static str,
    label: &'static str,
    focus: &FocusHandle,
    palette: Palette,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let ink = palette.ink;
    div()
        .id(id)
        .track_focus(focus)
        .role(Role::Button)
        .aria_label(label)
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
        .child(label)
        .on_click(on_click)
}

fn alert(id: &'static str, text: String) -> Stateful<Div> {
    div()
        .id(id)
        .role(Role::Alert)
        .aria_label(text.clone())
        .px_3()
        .font_weight(FontWeight::MEDIUM)
        .child(text)
}
