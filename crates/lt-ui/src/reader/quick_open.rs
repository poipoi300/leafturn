//! Unified quick-open (PLAN §8.4, `app.quick-open`): one keyboard switcher
//! over the library's recent books, its bookmarks and playlists, and the
//! pages of the open book.
//!
//! The reader does not read the library. Recent books come from the
//! [`HistoryHost`](super::HistoryHost) the history panel lists, bookmarks and
//! playlists from a [`QuickOpenHost`] the application installs, and pages
//! from the open book's listing. Everything is gathered once when quick-open
//! opens and ranked on every keystroke by [`search`]. The field is a text
//! field, so while quick-open is open no viewer binding runs, an input
//! method composes undisturbed, and closing it gives the keyboard back to
//! whatever had it before.
//!
//! Sources are gathered once, when quick-open opens: a book list or a page
//! listing that arrives later is not in the open session. Reopening it shows
//! the new state.

mod search;

use std::rc::Rc;

use gpui_kit::{
    AccessibleAction, AnyWindowHandle, App, AppContext as _, ClickEvent, Context, CursorStyle,
    ElementId, Entity, FocusHandle, Focusable as _, FontWeight, Global, HighlightStyle, Hsla,
    InteractiveElement as _, IntoElement, KeyDownEvent, MouseButton, MouseDownEvent,
    ParentElement as _, Role, ScrollStrategy, SharedString, StatefulInteractiveElement as _,
    Styled as _, StyledText, Subscription, Task, UnderlineStyle, UniformListScrollHandle,
    WeakEntity, Window,
    component::Theme as KitTheme,
    component::input::{
        Enter, Escape, IndentInline, Input, InputEvent, InputState, MoveDown, MoveEnd, MoveHome,
        MovePageDown, MovePageUp, MoveUp, OutdentInline,
    },
    div, px, transparent_black, uniform_list,
};
use lt_command::{Argument, CommandId};
use lt_core::page_order::PageRequest;
use lt_input::{Chord, Trigger};
use lt_theme::{BackgroundMode, ColorToken};

pub use self::search::Category;
use self::search::{Corpus, Entry, Hit, Query};
use super::{
    ReaderView, composition,
    history::{self, RecentBook, Unreachable, clean},
    page_list::RowColors,
    theme::{alpha, paint},
};

const WIDTH: f32 = 640.0;
const ROW_HEIGHT: f32 = 44.0;
/// Rows the list shows before it scrolls.
const VISIBLE_ROWS: usize = 9;
/// Width of the keyboard cursor's outline. Every row reserves it.
const ROW_BORDER: f32 = 2.0;
/// Width of the field's outline, which marks where typing goes.
const RING: f32 = 2.0;
const PLACEHOLDER: &str = "Search recent books, bookmarks, playlists and pages";
const HINT: &str = "Enter opens · Filter with h: recent, b: bookmarks, l: playlists, p: pages";

/// The application's library, which quick-open lists beside current pages.
pub trait QuickOpenHost: 'static {
    /// Takes a fresh snapshot, with library and filesystem work off the UI thread.
    fn snapshot(&self, cx: &App) -> Task<QuickOpenLibrary>;

    /// Prepares a selection after the reader has finished updating. On
    /// success the overlay applies the result only if the request is current.
    fn prepare(
        &self,
        selection: QuickOpenSelection,
        window: AnyWindowHandle,
        cx: &mut App,
    ) -> Task<Result<QuickOpenCommit, String>>;
}

/// The library sources, each in library order. A failed source leaves the
/// others searchable.
pub struct QuickOpenLibrary {
    /// Recent books, newest first.
    pub recent: Result<Vec<RecentBook>, String>,
    /// Bookmark placements followed by playlist entries.
    pub items: Result<Vec<QuickOpenItem>, String>,
}

/// A library row chosen from quick-open.
pub enum QuickOpenSelection {
    /// A book from the history journal.
    Recent(RecentBook),
    /// A bookmark or playlist entry identified by its catalog key.
    Item(QuickOpenItem),
}

/// Installs a prepared book in its original window on the UI thread.
pub type QuickOpenCommit = Box<dyn FnOnce(&mut App) -> Result<(), String>>;

/// Which of the application's collections an item belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Collection {
    /// A bookmarked book.
    Bookmark,
    /// A playlist, or an entry of one.
    Playlist,
}

impl Collection {
    const fn category(self) -> Category {
        match self {
            Self::Bookmark => Category::Bookmark,
            Self::Playlist => Category::Playlist,
        }
    }
}

/// One bookmark or playlist entry, as the application lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QuickOpenItem {
    /// The collection it belongs to.
    pub collection: Collection,
    /// The library's identity for the item, which the host opens it by.
    pub key: i64,
    /// The name its row shows.
    pub name: String,
    /// The line beneath: where the book is, or which playlist holds it.
    pub detail: String,
    /// Why it cannot be opened now, if it cannot.
    pub unreachable: Option<Unreachable>,
}

#[derive(Clone)]
struct Host(Rc<dyn QuickOpenHost>);

impl Global for Host {}

/// Makes `host` the source of the bookmarks and playlists every reader
/// window's quick-open lists.
pub fn install_quick_open_host(host: impl QuickOpenHost, cx: &mut App) {
    cx.set_global(Host(Rc::new(host)));
}

/// What choosing an entry opens.
#[derive(Clone, Debug)]
enum Target {
    Book(RecentBook),
    Item(QuickOpenItem),
    Page {
        index: usize,
        request: Option<PageRequest>,
    },
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct RowKey(Category, u64);

impl Target {
    fn key(&self) -> RowKey {
        match self {
            Self::Book(book) => RowKey(Category::History, book.key.cast_unsigned()),
            Self::Item(item) => RowKey(item.collection.category(), item.key.cast_unsigned()),
            Self::Page { index, .. } => RowKey(Category::Page, *index as u64),
        }
    }

    const fn unreachable(&self) -> Option<Unreachable> {
        match self {
            Self::Book(book) => book.unreachable,
            Self::Item(item) => item.unreachable,
            Self::Page { .. } => None,
        }
    }
}

/// One entry as quick-open lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QuickOpenRow {
    /// Where it comes from, which its badge names.
    pub category: Category,
    /// The name the row shows.
    pub label: String,
    /// The line beneath it.
    pub detail: String,
    /// The characters of the label the query matched, by position.
    pub highlights: Vec<usize>,
    /// Why it cannot be opened, if it cannot.
    pub unreachable: Option<Unreachable>,
}

impl QuickOpenRow {
    /// The row of the entry `hit` found, and why it cannot be opened, if it
    /// cannot.
    fn new(corpus: &Corpus, query: &Query, hit: Hit, unreachable: Option<Unreachable>) -> Self {
        let entry = &corpus.entries()[hit.index];
        Self {
            category: entry.category,
            label: entry.label.clone(),
            detail: entry.detail.clone(),
            highlights: corpus.highlights(query, hit.index),
            unreachable,
        }
    }

    /// What assistive technology reads for the row.
    fn spoken(&self) -> String {
        let mut spoken = format!("{}, {}", self.label, self.category.badge());
        if !self.detail.is_empty() {
            spoken.push_str(&format!(", {}", self.detail));
        }
        if let Some(unreachable) = self.unreachable {
            spoken.push_str(&format!(", {}, cannot open", unreachable.badge()));
        }
        spoken
    }
}

struct Session {
    /// What had the keyboard when quick-open opened.
    previous: Option<FocusHandle>,
    query: String,
    corpus: Rc<Corpus>,
    /// What each corpus entry opens, by the same index.
    targets: Vec<Target>,
    hits: Vec<Hit>,
    cursor: usize,
    /// Whether keyboard navigation chose a page while library rows are pending.
    moved_cursor: bool,
    /// Why the last entry chosen did not open.
    refusal: Option<String>,
    /// Why a source could not be listed.
    problems: Vec<String>,
    /// Dropping the session cancels delivery of its unfinished work.
    listing: Option<Task<()>>,
    opening: Option<Task<()>>,
}

/// Quick-open's field, its subscriptions and the open session, if any.
pub(super) struct QuickOpen {
    field: Option<(Entity<InputState>, Subscription)>,
    /// Keeps keys from the field's editing actions while it composes.
    guard: Option<Subscription>,
    session: Option<Session>,
    scroll: UniformListScrollHandle,
}

impl QuickOpen {
    pub fn new() -> Self {
        Self {
            field: None,
            guard: None,
            session: None,
            scroll: UniformListScrollHandle::new(),
        }
    }

    fn field(&self) -> &Entity<InputState> {
        &self
            .field
            .as_ref()
            .expect("an open quick-open has a field")
            .0
    }
}

/// The entries every source offers, what each opens, and what could not be
/// listed.
struct Sources {
    entries: Vec<Entry>,
    targets: Vec<Target>,
    problems: Vec<String>,
}

impl ReaderView {
    /// Opens quick-open, or closes it when it is open, for `app.quick-open`.
    pub fn dispatch_quick_open(
        &mut self,
        command: lt_command::Invocation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if command.id() != CommandId::QuickOpen {
            return false;
        }
        if self.quick_open.session.is_some() {
            self.close_quick_open(window, cx);
        } else {
            self.open_quick_open(window, cx);
        }
        true
    }

    /// Whether quick-open is open.
    #[must_use]
    pub fn quick_open_open(&self) -> bool {
        self.quick_open.session.is_some()
    }

    /// The entries quick-open lists now, best match first, and the row under
    /// the keyboard cursor. Empty while it is closed.
    #[must_use]
    pub fn quick_open_rows(&self) -> (Vec<QuickOpenRow>, usize) {
        self.quick_open
            .session
            .as_ref()
            .map_or((Vec::new(), 0), |session| {
                let query = Query::parse(&session.query);
                let rows = session
                    .hits
                    .iter()
                    .map(|&hit| {
                        let unreachable = session.targets[hit.index].unreachable();
                        QuickOpenRow::new(&session.corpus, &query, hit, unreachable)
                    })
                    .collect();
                (rows, session.cursor)
            })
    }

    /// Why the last entry chosen did not open, or why a source could not be
    /// listed.
    #[must_use]
    pub fn quick_open_message(&self) -> Option<String> {
        let session = self.quick_open.session.as_ref()?;
        session
            .refusal
            .clone()
            .or_else(|| (!session.problems.is_empty()).then(|| session.problems.join(" ")))
    }

    /// Whether quick-open's field has an input-method composition open.
    pub(super) fn quick_open_composing(&self, window: &mut Window, cx: &mut App) -> bool {
        self.quick_open.session.is_some()
            && self
                .quick_open
                .field
                .as_ref()
                .is_some_and(|(field, _)| composition::composing(field, window, cx))
    }

    fn open_quick_open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let previous = window.focused(cx);
        if self.quick_open.field.is_none() {
            if !cx.has_global::<KitTheme>() {
                // The field is a Kit component.
                gpui_kit::init(cx);
            }
            let field = cx.new(|cx| InputState::new(window, cx));
            let changes = cx.subscribe_in(
                &field,
                window,
                |reader, field, event: &InputEvent, window, cx| match event {
                    InputEvent::Change => {
                        let text = field.read(cx).value().to_string();
                        reader.quick_open_typed(text, cx);
                    }
                    // Focus left the field mid-composition: the preedit was
                    // never accepted and must not outlive the focus.
                    InputEvent::Blur => {
                        composition::cancel(field, window, cx);
                    }
                    _ => {}
                },
            );
            self.track_text_input(field.read(cx).focus_handle(cx));
            let guarded = field.clone();
            self.quick_open.guard = Some(composition::intercept(
                window.window_handle(),
                move |_, _| vec![guarded.clone()],
                cx,
            ));
            self.quick_open.field = Some((field, changes));
        }
        super::settings::style_search(&self.appearance.theme, cx);
        let field = self.quick_open.field().clone();
        field.update(cx, |field, cx| {
            field.set_placeholder(PLACEHOLDER, window, cx);
            field.set_value("", window, cx);
            field.focus(window, cx);
        });
        let (entries, targets) = self.quick_open_pages();
        self.quick_open.session = Some(Session {
            previous,
            query: String::new(),
            corpus: Rc::new(Corpus::new(entries)),
            targets,
            hits: Vec::new(),
            cursor: 0,
            moved_cursor: false,
            refusal: None,
            problems: Vec::new(),
            listing: None,
            opening: None,
        });
        if let Some(Host(host)) = cx.try_global::<Host>().cloned() {
            let snapshot = host.snapshot(cx);
            let listing = cx.spawn(async move |reader, cx| {
                let library = snapshot.await;
                let _ = reader.update(cx, |reader, cx| reader.list_quick_open(library, cx));
            });
            if let Some(session) = self.quick_open.session.as_mut() {
                session.listing = Some(listing);
            }
        } else if let Some(host) = history::library(cx) {
            self.list_quick_open(
                QuickOpenLibrary {
                    recent: host.recent(cx),
                    items: Ok(Vec::new()),
                },
                cx,
            );
            return;
        }
        self.rank_quick_open(None);
        cx.notify();
    }

    fn list_quick_open(&mut self, library: QuickOpenLibrary, cx: &mut Context<Self>) {
        let Some(session) = self.quick_open.session.as_mut() else {
            return;
        };
        session.listing = None;
        let mut sources = Sources {
            entries: Vec::new(),
            targets: Vec::new(),
            problems: Vec::new(),
        };
        match library.recent {
            Ok(books) => {
                for book in books {
                    sources.entries.push(Entry {
                        category: Category::History,
                        label: clean(&book.name),
                        detail: book
                            .path
                            .as_ref()
                            .map_or_else(String::new, |path| clean(&path.to_string_lossy())),
                        number: None,
                    });
                    sources.targets.push(Target::Book(book));
                }
            }
            Err(error) => sources.problems.push(format!(
                "Recent books could not be listed — {}.",
                clean(&error)
            )),
        }
        match library.items {
            Ok(items) => {
                for item in items {
                    sources.entries.push(Entry {
                        category: item.collection.category(),
                        label: clean(&item.name),
                        detail: clean(&item.detail),
                        number: None,
                    });
                    sources.targets.push(Target::Item(item));
                }
            }
            Err(error) => sources.problems.push(format!(
                "Bookmarks and playlists could not be listed — {}.",
                clean(&error)
            )),
        }
        // Ties keep the source order. Pages are already searchable while the
        // library loads, so append them to the completed library snapshot.
        let selected = if session.moved_cursor {
            session
                .hits
                .get(session.cursor)
                .map(|hit| sources.entries.len() + hit.index)
        } else {
            None
        };
        sources.entries.extend_from_slice(session.corpus.entries());
        sources.targets.append(&mut session.targets);
        session.corpus = Rc::new(Corpus::new(sources.entries));
        session.targets = sources.targets;
        session.problems = sources.problems;
        self.rank_quick_open(selected);
        cx.notify();
    }

    fn quick_open_pages(&self) -> (Vec<Entry>, Vec<Target>) {
        let mut entries = Vec::new();
        let mut targets = Vec::new();
        let count = self.frame.map_or(0, |(_, count)| count.get());
        let listing = self.page_list.listing.as_ref();
        for index in 0..count {
            let request = listing.and_then(|listing| listing.order().request(index));
            let label = listing
                .zip(request)
                .and_then(|(listing, request)| listing.label(request.handle()))
                .map_or_else(|| format!("Page {}", index + 1), |label| clean(&label));
            entries.push(Entry {
                category: Category::Page,
                label,
                detail: format!("Page {}", index + 1),
                number: Some(index + 1),
            });
            targets.push(Target::Page { index, request });
        }
        (entries, targets)
    }

    /// Ranks the corpus for the session's query.
    fn rank_quick_open(&mut self, selected: Option<usize>) {
        let Some(session) = self.quick_open.session.as_mut() else {
            return;
        };
        session.hits = session.corpus.search(&Query::parse(&session.query));
        session.cursor = selected
            .and_then(|index| session.hits.iter().position(|hit| hit.index == index))
            .unwrap_or_default();
        session.moved_cursor = false;
        session.refusal = None;
        self.quick_open
            .scroll
            .scroll_to_item(session.cursor, ScrollStrategy::Top);
    }

    fn quick_open_typed(&mut self, text: String, cx: &mut Context<Self>) {
        let Some(session) = self.quick_open.session.as_mut() else {
            return;
        };
        session.opening = None;
        session.query = text;
        self.rank_quick_open(None);
        cx.notify();
    }

    /// Closes quick-open and gives the keyboard back to what had it.
    pub fn close_quick_open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.quick_open.session.take() else {
            return;
        };
        composition::cancel(self.quick_open.field(), window, cx);
        session
            .previous
            .unwrap_or_else(|| self.focus.clone())
            .focus(window, cx);
        cx.notify();
    }

    /// Keys the field does not take as actions while quick-open is open:
    /// its own shortcut closes it, and Tab keeps focus inside.
    fn quick_open_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let modifiers = event.keystroke.modifiers;
        if let Ok(chord) =
            Chord::from_event(super::input::modifiers(modifiers), &event.keystroke.key)
            && !chord.leaves_to_text()
            && self
                .input
                .keymap()
                .lookup(&Trigger::Key(chord))
                .is_some_and(|binding| binding.invocation.id() == CommandId::QuickOpen)
        {
            if !event.is_held {
                self.close_quick_open(window, cx);
            }
            cx.stop_propagation();
        } else if event.keystroke.key == "tab" {
            cx.stop_propagation();
        }
    }

    fn quick_open_act(&mut self, act: Act, window: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        if self.quick_open.session.is_none() {
            return;
        }
        match act {
            Act::Close => self.close_quick_open(window, cx),
            Act::Open => self.choose_quick_open(window, cx),
            Act::Step(step) => self.move_quick_open(step, cx),
            Act::Stay => {}
        }
    }

    fn move_quick_open(&mut self, step: Step, cx: &mut Context<Self>) {
        let session = self
            .quick_open
            .session
            .as_mut()
            .expect("quick-open is open");
        let Some(last) = session.hits.len().checked_sub(1) else {
            return;
        };
        let cursor = session.cursor;
        session.cursor = match step {
            Step::Up => cursor.saturating_sub(1),
            Step::Down => (cursor + 1).min(last),
            Step::PageUp => cursor.saturating_sub(VISIBLE_ROWS),
            Step::PageDown => (cursor + VISIBLE_ROWS).min(last),
            Step::Home => 0,
            Step::End => last,
        };
        if session.cursor != cursor {
            session.opening = None;
        }
        session.moved_cursor = true;
        session.refusal = None;
        self.quick_open
            .scroll
            .scroll_to_item(session.cursor, ScrollStrategy::Nearest);
        cx.notify();
    }

    /// Resolves the clicked row in the current matches. A library snapshot
    /// can insert results between the press and release of the mouse.
    fn click_quick_open(&mut self, key: RowKey, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.quick_open.session.as_mut() else {
            return;
        };
        let Some(index) = session
            .hits
            .iter()
            .position(|hit| session.targets[hit.index].key() == key)
        else {
            return;
        };
        session.cursor = index;
        // A click ends the composition, as a change of focus does.
        composition::cancel(self.quick_open.field(), window, cx);
        self.choose_quick_open(window, cx);
    }

    /// Opens the entry under the cursor. A page is shown at once; a book or
    /// an item is opened by the application once this update is over, and
    /// one that cannot be reached stays listed and says why.
    fn choose_quick_open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.quick_open.session.as_mut() else {
            return;
        };
        let Some(hit) = session.hits.get(session.cursor) else {
            return;
        };
        let target = session.targets[hit.index].clone();
        let label = session.corpus.entries()[hit.index].label.clone();
        session.opening = None;
        if let Some(unreachable) = target.unreachable() {
            session.refusal = Some(format!("Cannot open {label} — {}.", unreachable.reason()));
            cx.notify();
            return;
        }
        session.refusal = None;
        let selection = match target {
            Target::Page { index, request } => {
                self.close_quick_open(window, cx);
                let jump = CommandId::JumpPage
                    .spec()
                    .invocation(Some(Argument::PageNumber(index + 1)))
                    .expect("page jumps use one-based positions");
                self.queue_jump(jump, request, window, cx);
                return;
            }
            Target::Book(book) => QuickOpenSelection::Recent(book),
            Target::Item(item) => QuickOpenSelection::Item(item),
        };
        let host = cx.try_global::<Host>().cloned();
        let handle = window.window_handle();
        session.opening = Some(cx.spawn(async move |reader, cx| {
            let is_current = |cx: &mut App| {
                handle
                    .update(cx, |root, _, cx| {
                        crate::dock::shows_page_view(root, reader.entity_id(), cx)
                    })
                    .unwrap_or(false)
            };
            if !cx.update(is_current) {
                return;
            }
            let prepare = cx.update(|cx| match host {
                Some(Host(host)) => host.prepare(selection, handle, cx),
                None => Task::ready(match (selection, history::library(cx)) {
                    (QuickOpenSelection::Recent(book), Some(host)) => {
                        let commit: QuickOpenCommit =
                            Box::new(move |cx| host.reopen(&book, handle, cx));
                        Ok(commit)
                    }
                    _ => Err("The library is unavailable".into()),
                }),
            });
            let result = prepare.await;
            cx.update(|cx| {
                if !is_current(cx) {
                    return;
                }
                let result = result.and_then(|commit| commit(cx));
                if !is_current(cx) {
                    return;
                }
                let _ = handle.update(cx, |_, window, cx| {
                    let _ = reader.update(cx, |reader, cx| match result {
                        Ok(()) => reader.close_quick_open(window, cx),
                        Err(error) => {
                            if let Some(session) = reader.quick_open.session.as_mut() {
                                session.opening = None;
                                session.refusal =
                                    Some(format!("Cannot open {label} — {}", clean(&error)));
                            }
                            cx.notify();
                        }
                    });
                });
            });
        }));
        cx.notify();
    }

    /// Quick-open over the reader while it is open.
    pub(super) fn quick_open_overlay(
        &self,
        window: &Window,
        cx: &Context<Self>,
    ) -> Option<impl IntoElement> {
        let session = self.quick_open.session.as_ref()?;
        let theme = &self.appearance.theme;
        let ink = paint(theme.color(ColorToken::OsdForeground));
        let muted = ink.opacity(alpha::MUTED_TEXT);
        // The canvas choice is for pages, not chrome.
        let surface = paint(theme.osd_background(BackgroundMode::Themed));
        let colors = RowColors::new(theme);
        let field = self.quick_open.field();
        let focused = field.read(cx).focus_handle(cx).is_focused(window);
        let reader = cx.entity().downgrade();
        let filter = Query::parse(&session.query).filter;
        let message = self.quick_open_message();
        let alert = message.is_some();
        let detail = message.unwrap_or_else(|| {
            if session.opening.is_some() {
                return "Opening…".to_owned();
            }
            match session.hits.len() {
                0 if session.listing.is_some() => "Listing the library…".to_owned(),
                0 => "Nothing matches".to_owned(),
                1 => format!("1 match · {HINT}"),
                count => format!("{count} matches · {HINT}"),
            }
        });
        Some(
            div()
                .id("quick-open-scrim")
                .absolute()
                .inset_0()
                .occlude()
                .flex()
                .justify_center()
                .items_start()
                .pt(px(self.appearance.metrics().toolbar + 16.0))
                .px_4()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|reader, _: &MouseDownEvent, window, cx| {
                        reader.close_quick_open(window, cx);
                    }),
                )
                .child(
                    div()
                        .id("quick-open")
                        .role(Role::Dialog)
                        .aria_label("Quick open")
                        .capture_key_down(cx.listener(Self::quick_open_key))
                        .capture_action(act(cx, |_: &Escape| Act::Close))
                        .capture_action(act(cx, |_: &Enter| Act::Open))
                        .capture_action(act(cx, |_: &MoveUp| Act::Step(Step::Up)))
                        .capture_action(act(cx, |_: &MoveDown| Act::Step(Step::Down)))
                        .capture_action(act(cx, |_: &MovePageUp| Act::Step(Step::PageUp)))
                        .capture_action(act(cx, |_: &MovePageDown| Act::Step(Step::PageDown)))
                        .capture_action(act(cx, |_: &MoveHome| Act::Step(Step::Home)))
                        .capture_action(act(cx, |_: &MoveEnd| Act::Step(Step::End)))
                        // Focus stays in quick-open while it is open.
                        .capture_action(act(cx, |_: &IndentInline| Act::Stay))
                        .capture_action(act(cx, |_: &OutdentInline| Act::Stay))
                        // A press inside the panel is not a press outside it.
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .w(px(WIDTH))
                        .max_w_full()
                        .flex()
                        .flex_col()
                        .rounded_lg()
                        .bg(surface)
                        .text_color(ink)
                        .text_size(px(13.0))
                        .border_1()
                        .border_color(ink.opacity(alpha::RULE))
                        .child(
                            div()
                                .px_4()
                                .pt_3()
                                .pb_2()
                                .flex()
                                .items_center()
                                .gap_3()
                                .child(div().font_weight(FontWeight::SEMIBOLD).child("Quick open"))
                                .child(filters(session, filter, reader.clone(), ink)),
                        )
                        .child(
                            div()
                                .mx_3()
                                .h(px(36.0))
                                .px_2()
                                .flex()
                                .items_center()
                                .rounded_md()
                                .border(px(RING))
                                .border_color(if focused {
                                    ink
                                } else {
                                    ink.opacity(alpha::HOVER_BORDER)
                                })
                                .child(Input::new(field).appearance(false).aria_label(
                                    "Search recent books, bookmarks, playlists and pages",
                                )),
                        )
                        .child(div().p_2().child(entry_list(
                            session,
                            &self.quick_open.scroll,
                            reader,
                            ink,
                            colors,
                        )))
                        .child(
                            div()
                                .id("quick-open-detail")
                                .role(if alert { Role::Alert } else { Role::Status })
                                .aria_label(detail.clone())
                                .px_4()
                                .py_2()
                                .border_t_1()
                                .border_color(ink.opacity(alpha::RULE))
                                .text_color(if alert { ink } else { muted })
                                .font_weight(if alert {
                                    FontWeight::MEDIUM
                                } else {
                                    FontWeight::NORMAL
                                })
                                .child(detail),
                        ),
                ),
        )
    }

    /// Sets the query's filter to `category`, or clears it, keeping the
    /// words typed after it.
    fn filter_quick_open(
        &mut self,
        category: Option<Category>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = self.quick_open.session.as_ref() else {
            return;
        };
        let words = match Query::parse(&session.query).filter {
            Some(_) => session
                .query
                .split_once(':')
                .map_or("", |(_, words)| words)
                .trim_start()
                .to_owned(),
            None => session.query.trim_start().to_owned(),
        };
        let text = category.map_or(words.clone(), |category| {
            format!("{}: {words}", category.key())
        });
        let field = self.quick_open.field().clone();
        composition::cancel(&field, window, cx);
        field.update(cx, |field, cx| {
            field.set_value(text.clone(), window, cx);
            field.focus(window, cx);
        });
        // Setting the value is not a change the field reports.
        self.quick_open_typed(text, cx);
    }
}

/// The filter chips: every category with its count, the active one marked.
fn filters(
    session: &Session,
    active: Option<Category>,
    reader: WeakEntity<ReaderView>,
    ink: Hsla,
) -> impl IntoElement {
    let counts = session.corpus.counts();
    let total: usize = counts.iter().sum();
    let chips = std::iter::once((None, "All", total)).chain(
        Category::ALL
            .into_iter()
            .map(|category| (Some(category), category.badge(), counts[category as usize])),
    );
    div()
        .id("quick-open-filters")
        .role(Role::Group)
        .aria_label("Filters")
        .flex()
        .gap_1()
        .children(chips.enumerate().map(|(index, (category, name, count))| {
            let selected = category == active;
            let reader = reader.clone();
            let choose = move |window: &mut Window, cx: &mut App| {
                let _ = reader.update(cx, |reader, cx| {
                    reader.filter_quick_open(category, window, cx);
                });
            };
            let click = choose.clone();
            div()
                .id(ElementId::NamedInteger(
                    "quick-open-filter".into(),
                    index as u64,
                ))
                .role(Role::Button)
                .aria_label(format!("{name}, {count}"))
                .aria_selected(selected)
                .cursor(CursorStyle::PointingHand)
                .px_2()
                .rounded_md()
                .border_1()
                .border_color(if selected {
                    ink.opacity(alpha::HOVER_BORDER)
                } else {
                    ink.opacity(alpha::RULE)
                })
                .text_color(if selected {
                    ink
                } else {
                    ink.opacity(alpha::MUTED_TEXT)
                })
                .font_weight(if selected {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::NORMAL
                })
                .on_click(move |_: &ClickEvent, window, cx| click(window, cx))
                .on_a11y_action(AccessibleAction::Click, move |_, window, cx| {
                    choose(window, cx);
                })
                .child(format!("{name} {count}"))
        }))
}

fn entry_list(
    session: &Session,
    scroll: &UniformListScrollHandle,
    reader: WeakEntity<ReaderView>,
    ink: Hsla,
    colors: RowColors,
) -> impl IntoElement {
    // Only the rows on screen are built, so a query that finds the whole
    // library costs no more to draw than one that finds a screenful.
    let rows: Vec<(RowKey, Hit, Option<Unreachable>)> = session
        .hits
        .iter()
        .map(|&hit| {
            let target = &session.targets[hit.index];
            (target.key(), hit, target.unreachable())
        })
        .collect();
    let corpus = Rc::clone(&session.corpus);
    let query = Query::parse(&session.query);
    let count = rows.len();
    let cursor = session.cursor;
    let shown = VISIBLE_ROWS.min(count.max(1));
    let list = uniform_list("quick-open-rows", count, move |range, _, _| {
        range
            .map(|index| {
                let (key, hit, unreachable) = rows[index];
                let row = QuickOpenRow::new(&corpus, &query, hit, unreachable);
                let row = entry_row(&row, key, index, count, index == cursor, ink, colors);
                let reader = reader.clone();
                let run = move |window: &mut Window, cx: &mut App| {
                    // A reader that has closed has nothing to open.
                    let _ = reader.update(cx, |reader, cx| {
                        reader.click_quick_open(key, window, cx);
                    });
                };
                let click = run.clone();
                row.on_click(move |_: &ClickEvent, window, cx| click(window, cx))
                    .on_a11y_action(AccessibleAction::Click, move |_, window, cx| {
                        run(window, cx);
                    })
            })
            .collect()
    })
    .track_scroll(scroll)
    .w_full()
    .h(px(ROW_HEIGHT) * shown as f32);
    div()
        .id("quick-open-list")
        .role(Role::ListBox)
        .aria_label("Matches")
        .child(list)
}

/// The byte ranges of `label` that the matched characters (by position,
/// ascending) cover, with neighbours joined.
fn highlight_ranges(label: &str, highlights: &[usize]) -> Vec<std::ops::Range<usize>> {
    let mut ranges: Vec<std::ops::Range<usize>> = Vec::new();
    for (index, (offset, ch)) in label.char_indices().enumerate() {
        if highlights.binary_search(&index).is_err() {
            continue;
        }
        let end = offset + ch.len_utf8();
        match ranges.last_mut() {
            Some(range) if range.end == offset => range.end = end,
            _ => ranges.push(offset..end),
        }
    }
    ranges
}

/// The label with the matched characters bold and underlined, so a match
/// shows without relying on colour.
fn highlighted(label: &str, highlights: &[usize], ink: Hsla) -> StyledText {
    let style = HighlightStyle {
        font_weight: Some(FontWeight::BOLD),
        underline: Some(UnderlineStyle {
            thickness: px(1.0),
            color: Some(ink),
            wavy: false,
        }),
        ..HighlightStyle::default()
    };
    StyledText::new(SharedString::from(label.to_owned())).with_highlights(
        highlight_ranges(label, highlights)
            .into_iter()
            .map(|range| (range, style)),
    )
}

fn entry_row(
    row: &QuickOpenRow,
    key: RowKey,
    index: usize,
    count: usize,
    selected: bool,
    ink: Hsla,
    colors: RowColors,
) -> gpui_kit::Stateful<gpui_kit::Div> {
    let muted = ink.opacity(alpha::MUTED_TEXT);
    let frame = div()
        .id(ElementId::NamedInteger(key.0.name().into(), key.1))
        .role(Role::ListBoxOption)
        .aria_label(row.spoken())
        .aria_position_in_set(index + 1)
        .aria_size_of_set(count)
        .aria_selected(selected)
        .cursor(CursorStyle::PointingHand)
        .relative()
        .h(px(ROW_HEIGHT))
        .w_full()
        .px_2()
        .gap_2()
        .flex()
        .items_center()
        .rounded_md()
        .border(px(ROW_BORDER))
        .border_color(if selected {
            colors.focus
        } else {
            transparent_black()
        })
        .bg(if selected {
            colors.current
        } else {
            transparent_black()
        })
        .active(move |style| style.bg(colors.pressed));
    let frame = if selected {
        frame.aria_active_descendant()
    } else {
        frame.hover(move |style| style.bg(colors.hover))
    };
    let badge = |text: &'static str| {
        div()
            .flex_shrink_0()
            .w(px(72.0))
            .px_1()
            .rounded_sm()
            .border_1()
            .border_color(ink.opacity(alpha::RULE))
            .text_color(muted)
            .text_size(px(11.0))
            .flex()
            .justify_center()
            .child(text)
    };
    frame
        .child(badge(row.category.badge()))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_color(if row.unreachable.is_some() {
                            muted
                        } else {
                            ink
                        })
                        .child(highlighted(&row.label, &row.highlights, ink)),
                )
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_color(muted)
                        .text_size(px(11.0))
                        .child(row.detail.clone()),
                ),
        )
        .children(
            row.unreachable
                .map(|unreachable| badge(unreachable.badge())),
        )
}

/// A move through the list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    Up,
    Down,
    PageUp,
    PageDown,
    Home,
    End,
}

/// What a navigation key does in quick-open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Act {
    Close,
    Open,
    Step(Step),
    /// Nothing, but the key goes no further.
    Stay,
}

/// A capture listener that turns the field's action `A` into `act`.
fn act<A: gpui_kit::Action>(
    cx: &Context<ReaderView>,
    act: impl Fn(&A) -> Act + 'static,
) -> impl Fn(&A, &mut Window, &mut App) + 'static {
    cx.listener(move |reader, action: &A, window, cx| {
        reader.quick_open_act(act(action), window, cx);
    })
}

#[cfg(test)]
mod tests;
