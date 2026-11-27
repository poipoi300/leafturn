//! The recent-books panel (`panel.history.toggle`, NeeView's `HistoryPanel`):
//! the books the library remembers, newest first, each reopened at its saved
//! page through the application's own book opening.
//!
//! The reader does not read the library. The application installs a
//! [`HistoryHost`] that lists the books and reopens one. Rows are keyed by
//! the library's record identity, so a moved or relinked book keeps its row,
//! and a book that cannot be reached stays listed and says why.

use std::{path::PathBuf, rc::Rc, sync::Arc};

use gpui_kit::{
    AccessibleAction, AnyWindowHandle, App, ClickEvent, Context, CursorStyle, ElementId,
    FocusHandle, FontWeight, Global, Hsla, InteractiveElement as _, KeyDownEvent,
    ParentElement as _, Pixels, Role, ScrollStrategy, StatefulInteractiveElement as _, Styled as _,
    UniformListScrollHandle, Window, div, px, transparent_black, uniform_list,
};
use lt_command::{Argument, CommandId, Invocation, ToggleMode};

use super::{
    ReaderView,
    page_list::{self, RowColors},
    theme::alpha,
};

pub(super) const WIDTH: f32 = page_list::WIDTH;
/// A row at the default density, as the tests lay rows out.
#[cfg(test)]
const ROW_HEIGHT: f32 = lt_theme::Density::Comfortable.metrics().history_row;
/// Width of the keyboard focus outline. Every row reserves it.
const ROW_BORDER: f32 = 2.0;

/// The library behind the history panel, which the application provides.
pub trait HistoryHost: 'static {
    /// The books in history, newest first. Books that were last read at the
    /// same instant keep the library's own tie break.
    ///
    /// # Errors
    ///
    /// Why the library could not list them.
    fn recent(&self, cx: &App) -> Result<Vec<RecentBook>, String>;

    /// Opens `book` in place of the book `window` shows, as any other book
    /// opens there, so it starts at its remembered page. It runs once the
    /// reader that asked has finished updating.
    ///
    /// # Errors
    ///
    /// Why the book cannot be opened. The window is left as it was.
    fn reopen(
        &self,
        book: &RecentBook,
        window: AnyWindowHandle,
        cx: &mut App,
    ) -> Result<(), String>;
}

#[derive(Clone)]
struct Library(Rc<dyn HistoryHost>);

impl Global for Library {}

/// Makes `host` the library every reader window's history panel lists.
pub fn install_history_host(host: impl HistoryHost, cx: &mut App) {
    cx.set_global(Library(Rc::new(host)));
}

/// The library the history panel lists, for quick-open's recent books.
pub(super) fn library(cx: &App) -> Option<Rc<dyn HistoryHost>> {
    cx.try_global::<Library>().map(|Library(host)| host.clone())
}

/// Why a remembered book cannot be opened now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unreachable {
    /// Nothing is at its path now; its drive may be unmounted.
    Missing,
    /// It has no confirmed place on this machine and waits to be relinked.
    Unresolved,
    /// It is a NeeView virtual place, which Leafturn does not open.
    Virtual,
}

impl Unreachable {
    /// The badge the row shows.
    #[must_use]
    pub const fn badge(self) -> &'static str {
        match self {
            Self::Missing => "Missing",
            Self::Unresolved => "Not linked",
            Self::Virtual => "Virtual",
        }
    }

    /// Why the book does not open, as a sentence's end.
    #[must_use]
    pub const fn reason(self) -> &'static str {
        match self {
            Self::Missing => "it is not where it was, and its drive may be disconnected",
            Self::Unresolved => "it has no place on this computer yet",
            Self::Virtual => "it is a NeeView virtual place",
        }
    }
}

/// One book as the history panel lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecentBook {
    /// The library's identity for the book's record, which keys its row.
    pub key: i64,
    /// The name the row shows.
    pub name: String,
    /// Where the library last placed it, which reopening uses. A book with
    /// no place on this machine has none.
    pub path: Option<PathBuf>,
    /// The entry name of the page it reopens on, if one is remembered.
    pub page: Option<String>,
    /// Why it cannot be opened now, if it cannot.
    pub unreachable: Option<Unreachable>,
}

impl RecentBook {
    /// What assistive technology reads for the row.
    #[must_use]
    pub fn spoken(&self) -> String {
        let mut spoken = clean(&self.name);
        match &self.page {
            Some(page) => spoken.push_str(&format!(", saved at {}", clean(page))),
            None => spoken.push_str(", no saved page"),
        }
        if let Some(unreachable) = self.unreachable {
            spoken.push_str(&format!(", {}, cannot open", unreachable.badge()));
        }
        spoken
    }
}

/// Text with its control characters shown as replacement marks, so a name
/// cannot move or hide what is drawn after it.
pub(super) fn clean(text: &str) -> String {
    text.replace(char::is_control, "�")
}

pub(super) struct HistoryPanel {
    pub open: bool,
    pub focus: FocusHandle,
    scroll: UniformListScrollHandle,
    /// The books listed when the panel opened, or why none could be.
    books: Result<Arc<[RecentBook]>, String>,
    cursor: usize,
    /// Why the last book chosen did not open.
    refusal: Option<String>,
}

impl HistoryPanel {
    pub fn new(cx: &mut Context<ReaderView>) -> Self {
        Self {
            open: false,
            focus: cx.focus_handle().tab_stop(true),
            scroll: UniformListScrollHandle::new(),
            books: Ok(Arc::from([])),
            cursor: 0,
            refusal: None,
        }
    }

    /// Whether an application has installed a library to list.
    pub fn available(cx: &App) -> bool {
        cx.has_global::<Library>()
    }

    /// The width the panel takes from the canvas.
    pub fn width(&self) -> f32 {
        if self.open { WIDTH } else { 0.0 }
    }

    fn reveal(&mut self, index: usize) {
        self.cursor = index;
        self.scroll.scroll_to_item(index, ScrollStrategy::Nearest);
    }

    fn viewport_height(&self) -> Pixels {
        self.scroll
            .0
            .borrow()
            .last_item_size
            .map_or(px(0.0), |size| size.item.height)
    }

    fn count(&self) -> usize {
        self.books.as_ref().map_or(0, |books| books.len())
    }

    /// Draws the panel, if it is open, `right` pixels from the window's edge,
    /// sized by `metrics`.
    pub fn render(
        &self,
        ink: Hsla,
        surface: Hsla,
        colors: RowColors,
        (right, metrics): (f32, lt_theme::DensityMetrics),
        window: &Window,
        cx: &Context<ReaderView>,
    ) -> Option<gpui_kit::Stateful<gpui_kit::Div>> {
        if !self.open {
            return None;
        }
        let height = metrics.history_row;
        let muted = ink.opacity(alpha::MUTED_TEXT);
        let focused = self.focus.is_focused(window);
        let body = match &self.books {
            Err(error) => message(format!("Could not read history — {error}"), true, ink),
            Ok(books) if books.is_empty() => message("No recent books".into(), false, muted),
            Ok(books) => {
                let books = Arc::clone(books);
                let cursor = self.cursor;
                let reader = cx.entity().downgrade();
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .px_2()
                    .pb_2()
                    .child(
                        uniform_list("history-rows", books.len(), move |range, _, _| {
                            range
                                .map(|index| {
                                    let activate = {
                                        let reader = reader.clone();
                                        move |window: &mut Window, cx: &mut App| {
                                            let _ = reader.update(cx, |reader, cx| {
                                                reader.reopen_from_history(index, window, cx);
                                            });
                                        }
                                    };
                                    row(
                                        &books[index],
                                        Position {
                                            index,
                                            count: books.len(),
                                            selected: index == cursor,
                                            focused: focused && index == cursor,
                                        },
                                        Paint {
                                            ink,
                                            colors,
                                            height,
                                        },
                                        activate,
                                    )
                                })
                                .collect()
                        })
                        .track_scroll(&self.scroll)
                        .flex_1()
                        .min_h_0()
                        .w_full(),
                    )
            }
        };
        let refusal = self.refusal.clone().map(|refusal| {
            div()
                .id("history-refusal")
                .role(Role::Alert)
                .aria_label(refusal.clone())
                .px_4()
                .py_2()
                .border_t_1()
                .border_color(ink.opacity(alpha::RULE))
                .font_weight(FontWeight::MEDIUM)
                .child(refusal)
        });
        Some(
            div()
                .id("history-panel")
                // The Effects panel may slide over this one in a narrow
                // window; each panel keeps pointer events to itself.
                .occlude()
                .role(Role::ListBox)
                .aria_label(crate::i18n::RECENT_BOOKS.shared())
                .track_focus(&self.focus)
                .on_key_down(cx.listener(ReaderView::history_key))
                .absolute()
                .top(px(metrics.toolbar))
                .right(px(right))
                .bottom_0()
                .w(px(WIDTH))
                .flex()
                .flex_col()
                .text_size(px(13.0))
                .bg(surface)
                .border_l_1()
                .border_color(ink.opacity(alpha::RULE))
                .child(
                    div()
                        .px_4()
                        .py_3()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(crate::i18n::RECENT_BOOKS.shared()),
                )
                .child(body)
                .children(refusal),
        )
    }
}

/// Where a row sits and what marks it.
#[derive(Clone, Copy)]
struct Position {
    index: usize,
    count: usize,
    /// The row under the keyboard cursor, which Enter opens.
    selected: bool,
    /// The cursor's row while the list has the keyboard.
    focused: bool,
}

#[derive(Clone, Copy)]
struct Paint {
    ink: Hsla,
    colors: RowColors,
    /// The row's height.
    height: f32,
}

fn row(
    book: &RecentBook,
    position: Position,
    Paint {
        ink,
        colors,
        height,
    }: Paint,
    activate: impl Fn(&mut Window, &mut App) + Clone + 'static,
) -> gpui_kit::Stateful<gpui_kit::Div> {
    let muted = ink.opacity(alpha::MUTED_TEXT);
    let detail = book.page.as_deref().map_or_else(
        || "No saved page".to_owned(),
        |page| format!("Page {}", clean(page)),
    );
    let badge = book.unreachable.map(|unreachable| {
        div()
            .flex_shrink_0()
            .px_1()
            .rounded_sm()
            .border_1()
            .border_color(muted)
            .text_color(muted)
            .child(unreachable.badge())
    });
    let mut row = div()
        .id(ElementId::NamedInteger(
            "history-row".into(),
            book.key.cast_unsigned(),
        ))
        .role(Role::ListBoxOption)
        .aria_label(book.spoken())
        .aria_position_in_set(position.index + 1)
        .aria_size_of_set(position.count)
        .aria_selected(position.selected)
        .cursor(CursorStyle::PointingHand)
        .relative()
        .h(px(height))
        .w_full()
        .pl_3()
        .pr_2()
        .flex()
        .flex_col()
        .justify_center()
        .rounded_md()
        .border(px(ROW_BORDER))
        .border_color(if position.focused {
            colors.focus
        } else {
            transparent_black()
        })
        .bg(if position.selected {
            colors.current
        } else {
            transparent_black()
        })
        .active(move |style| style.bg(colors.pressed))
        .on_click({
            let activate = activate.clone();
            move |_: &ClickEvent, window, cx| activate(window, cx)
        })
        .on_a11y_action(AccessibleAction::Click, move |_, window, cx| {
            activate(window, cx);
        })
        .child(
            div()
                .w_full()
                .truncate()
                .font_weight(if position.selected {
                    FontWeight::MEDIUM
                } else {
                    FontWeight::NORMAL
                })
                .text_color(if book.unreachable.is_some() {
                    muted
                } else {
                    ink
                })
                .child(clean(&book.name)),
        )
        .child(
            div()
                .w_full()
                .flex()
                .items_center()
                .gap_2()
                .text_color(muted)
                .children(badge)
                .child(div().flex_1().min_w_0().truncate().child(detail)),
        );
    if position.focused {
        row = row.aria_active_descendant();
    }
    if position.selected {
        // As in the page list, a bar marks the row the fill alone cannot.
        row = row.child(
            div()
                .absolute()
                .left(px(4.0 - ROW_BORDER))
                .top(px(10.0 - ROW_BORDER))
                .bottom(px(10.0 - ROW_BORDER))
                .w(px(3.0))
                .rounded_full()
                .bg(colors.indicator),
        );
    } else {
        row = row.hover(move |style| style.bg(colors.hover));
    }
    row
}

fn message(text: String, alert: bool, color: Hsla) -> gpui_kit::Div {
    div().flex_1().px_4().text_color(color).child(
        div()
            .id("history-message")
            .role(if alert { Role::Alert } else { Role::Status })
            .aria_label(text.clone())
            .child(text),
    )
}

pub(super) fn toggle(mode: ToggleMode) -> Invocation {
    CommandId::ToggleHistory
        .spec()
        .invocation(Some(Argument::Toggle(mode)))
        .expect("the history panel accepts a toggle")
}

impl ReaderView {
    /// Shows, hides or toggles the recent-books panel through the registered
    /// panel command. Opening it reads the library afresh and gives it the
    /// keyboard; closing it gives the keyboard back to the page. Without a
    /// library the command does not run.
    pub fn dispatch_history(
        &mut self,
        command: Invocation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let (CommandId::ToggleHistory, Some(Argument::Toggle(mode))) =
            (command.id(), command.argument())
        else {
            return false;
        };
        let Some(Library(host)) = cx.try_global::<Library>().cloned() else {
            return false;
        };
        let history = &mut self.history;
        let open = match mode {
            ToggleMode::Toggle => !history.open,
            ToggleMode::On => true,
            ToggleMode::Off => false,
        };
        if open == history.open {
            return true;
        }
        history.open = open;
        if open {
            history.books = host.recent(cx).map(Arc::from);
            history.refusal = None;
            history.reveal(0);
            history.focus.focus(window, cx);
        } else {
            self.focus.focus(window, cx);
        }
        cx.notify();
        true
    }

    /// The books the open history panel lists and the row under its cursor.
    #[must_use]
    pub fn history_rows(&self) -> Option<(&[RecentBook], usize)> {
        let books = self.history.books.as_ref().ok()?;
        self.history.open.then_some((books, self.history.cursor))
    }

    /// Why the history panel could not list the library, or why the last
    /// book chosen from it did not open.
    #[must_use]
    pub fn history_message(&self) -> Option<&str> {
        match &self.history.books {
            Err(error) => Some(error),
            Ok(_) => self.history.refusal.as_deref(),
        }
    }

    /// Reopens the book on row `index`. A book that cannot be reached stays
    /// listed and the panel says why; one that can is opened by the host once
    /// this update is over, and replaces this reader.
    fn reopen_from_history(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(book) = self
            .history
            .books
            .as_ref()
            .ok()
            .and_then(|books| books.get(index))
            .cloned()
        else {
            return;
        };
        self.history.reveal(index);
        cx.notify();
        if let Some(unreachable) = book.unreachable {
            self.history.refusal = Some(format!(
                "Cannot open {} — {}.",
                clean(&book.name),
                unreachable.reason()
            ));
            return;
        }
        let Some(Library(host)) = cx.try_global::<Library>().cloned() else {
            return;
        };
        self.history.refusal = None;
        let handle = window.window_handle();
        let reader = cx.entity().downgrade();
        cx.defer(move |cx| {
            // A book opened meanwhile, such as by a second activation of this
            // row, has replaced this reader; this one no longer asks.
            if reader.upgrade().is_none() {
                return;
            }
            if let Err(error) = host.reopen(&book, handle, cx) {
                let message = format!("Cannot open {} — {error}", clean(&book.name));
                // The host refused before it replaced the reader, unless the
                // window closed meanwhile.
                if reader
                    .update(cx, |reader, cx| {
                        reader.history.refusal = Some(message.clone());
                        cx.notify();
                    })
                    .is_err()
                {
                    eprintln!("{message}");
                }
            }
        });
    }

    /// The panel's own keys. They never reach the viewer's bindings, so the
    /// arrows, Space and Enter move through and open books without turning
    /// the page behind. Other keys, such as the panel's toggle, still run
    /// their commands.
    fn history_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.modifiers.modified() {
            return;
        }
        let key = event.keystroke.key.as_str();
        match key {
            "escape" => {
                self.dispatch_history(toggle(ToggleMode::Off), window, cx);
            }
            "enter" | "space" => {
                if !event.is_held && self.history.count() > 0 {
                    self.reopen_from_history(self.history.cursor, window, cx);
                }
            }
            "left" | "right" => {}
            "up" | "down" | "home" | "end" | "pageup" | "pagedown" => {
                let history = &mut self.history;
                let Some(last) = history.count().checked_sub(1) else {
                    cx.stop_propagation();
                    return;
                };
                let index = history.cursor;
                let next = match key {
                    "up" => index.saturating_sub(1),
                    "down" => (index + 1).min(last),
                    "home" => 0,
                    "end" => last,
                    _ => {
                        let row = self.appearance.metrics().history_row;
                        let rows = (history.viewport_height() / px(row)).floor();
                        // The list's height is bounded by the window and the row height is positive.
                        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                        let step = (rows as usize).max(1);
                        if key == "pageup" {
                            index.saturating_sub(step)
                        } else {
                            (index + step).min(last)
                        }
                    }
                };
                if next != index {
                    // The refusal was about the row the cursor leaves.
                    history.refusal = None;
                }
                history.reveal(next);
                cx.notify();
            }
            _ => return,
        }
        cx.stop_propagation();
    }
}

#[cfg(test)]
mod tests;
