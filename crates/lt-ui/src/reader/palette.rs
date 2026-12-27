//! The command palette (PLAN §8.4, `app.palette`): every registered command,
//! found by its title, its dotted ID or a NeeView name, with whether it can run
//! now, whether it is on, and the shortcuts that run it in this reader's
//! keymap. A command that needs a value asks for it in the same field.
//!
//! The palette is a text field, so while it is open no viewer binding runs:
//! keys type or move through the list, and the page beneath takes no mouse or
//! wheel. Closing it gives the keyboard back to whatever had it before.

mod search;

use std::{rc::Rc, sync::Arc};

use gpui_kit::{
    AccessibleAction, AnyWindowHandle, App, AppContext as _, ClickEvent, Context, CursorStyle,
    ElementId, Entity, FocusHandle, Focusable as _, FontWeight, Global, Hsla,
    InteractiveElement as _, IntoElement, KeyDownEvent, MouseButton, MouseDownEvent,
    ParentElement as _, Role, ScrollStrategy, StatefulInteractiveElement as _, Styled as _,
    Subscription, Toggled, UniformListScrollHandle, WeakEntity, Window, WindowId,
    component::Theme as KitTheme,
    component::input::{
        Enter, Escape, IndentInline, Input, InputEvent, InputState, MoveDown, MoveEnd, MoveHome,
        MovePageDown, MovePageUp, MoveUp, OutdentInline,
    },
    div, px, transparent_black, uniform_list,
};
use lt_command::{
    Background, BookState, CommandId, CommandSpec, DisabledReason, Invocation, ParameterSchema,
    ReaderState, WindowState,
};
use lt_core::{reading::Turn, view_transform::FlipAxis};
use lt_input::{Chord, KeySequence, Keymap, Trigger};
use lt_theme::{BackgroundMode, ColorToken};

use self::search::{Ask, Field, Hit};
use super::{
    ReaderView, composition,
    page_list::RowColors,
    playlist_marks::PlaylistMarks,
    theme::{alpha, paint},
};

const WIDTH: f32 = 600.0;
/// Rows the list shows before it scrolls.
const VISIBLE_ROWS: usize = 10;
/// Width of the keyboard cursor's outline. Every row reserves it.
const ROW_BORDER: f32 = 2.0;
/// Width of the field's outline, which marks where typing goes.
const RING: f32 = 2.0;

/// Commands a reader window does not run itself, which the application runs
/// for it: opening, reloading and closing books, moving between books,
/// bookmarks and the playlist. The keymap and the palette offer them once a
/// host is installed.
pub trait CommandHost: 'static {
    /// Whether the application runs `id`.
    fn runs(&self, id: CommandId) -> bool;

    /// Adds what the application knows about the reader in `window`, such as
    /// whether its book can be reloaded or bookmarked, to `state`.
    fn describe(&self, window: WindowId, state: &mut ReaderState, cx: &App);

    /// Runs `invocation` for the reader in `window`, once the window is free.
    fn run(&self, invocation: Invocation, window: AnyWindowHandle, cx: &mut App);

    /// The pages of the book in `window` that the current playlist names,
    /// for the page slider and the in-book playlist commands. `None` when
    /// the application keeps no playlist or has not resolved them yet.
    fn playlist_marks(&self, _window: WindowId, _cx: &App) -> Option<Arc<PlaylistMarks>> {
        None
    }
}

#[derive(Clone)]
pub(super) struct Host(pub(super) Rc<dyn CommandHost>);

impl Global for Host {}

/// Makes `host` run the commands it owns for every reader window.
pub fn install_command_host(host: impl CommandHost, cx: &mut App) {
    cx.set_global(Host(Rc::new(host)));
}

/// Why the palette will not run a command now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unavailable {
    /// The registry's reason, from the reader's state.
    Disabled(DisabledReason),
    /// This window has nothing the command acts on, such as a book that
    /// cannot be sorted or has no page list.
    NotHere,
    /// Nothing in this build runs the command yet.
    NotYet,
}

impl Unavailable {
    /// The reason, as the palette shows it.
    #[must_use]
    pub const fn text(self) -> &'static str {
        match self {
            Self::Disabled(reason) => match reason {
                DisabledReason::NoWindow => "No reader window",
                DisabledReason::NoBook => "No book is open",
                DisabledReason::Loading => "The book is loading",
                DisabledReason::NoPages => "The book has no pages",
                DisabledReason::PageBoundary => "No page that way",
                DisabledReason::PageOutOfRange => "Not a page of this book",
                DisabledReason::FolderGrantDenied => "Needs access to the folder",
                DisabledReason::NoAdjacentBook => "No book that way",
                DisabledReason::NoParent => "No parent folder",
                DisabledReason::CannotBookmark => "Bookmarks need a library",
                DisabledReason::NoLibrary => "Playlists need a library",
                DisabledReason::NoPlaylistMarks => "No page of this book is in the playlist",
                DisabledReason::AlreadyInFullscreenState => "Already that way",
                DisabledReason::NoFilmstrip => "The filmstrip is hidden",
                DisabledReason::LoupeInactive => "Loupe is not active",
                DisabledReason::LoupeInStrip => "Loupe is unavailable in strip mode",
                DisabledReason::SlideshowInactive => "Slideshow is paused or stopped",
                DisabledReason::NoEffectProfile => "No effect profile has that id",
                DisabledReason::NoSlider => "The page slider is hidden",
                DisabledReason::RequiresSinglePage => "Only in single-page mode",
                DisabledReason::RequiresFacingPages => "Only in facing-page mode",
            },
            Self::NotHere => "Not available here",
            Self::NotYet => "Not available yet",
        }
    }
}

/// One command as the palette lists it.
#[derive(Clone, Debug, PartialEq)]
pub struct PaletteRow {
    /// The command.
    pub id: CommandId,
    /// The NeeView name the query matched, shown beside the title.
    pub alias: Option<&'static str>,
    /// Whether it can run, and why not.
    pub availability: Result<(), Unavailable>,
    /// Whether it is on, for a command that has a state.
    pub checked: Option<bool>,
    /// The triggers that run it in this reader's keymap, in roster order.
    /// A trigger another command took is left out.
    pub bindings: Vec<Trigger>,
    /// The key sequences that run it, such as `Ctrl+K P`. A sequence whose
    /// first chord a trigger took never starts, and is left out.
    pub sequences: Vec<KeySequence>,
    /// It asks for a value before it runs.
    pub asks: bool,
}

impl PaletteRow {
    /// The title in the interface language, with an ellipsis when the
    /// command asks for a value.
    #[must_use]
    pub fn title(&self) -> String {
        let title = crate::i18n::command_title(self.id.spec());
        if self.asks {
            format!("{title}…")
        } else {
            title.to_owned()
        }
    }

    /// The triggers, then the key sequences, comma-separated.
    #[must_use]
    pub fn shortcuts(&self) -> String {
        let shortcuts: Vec<String> = self
            .bindings
            .iter()
            .map(ToString::to_string)
            .chain(self.sequences.iter().map(ToString::to_string))
            .collect();
        shortcuts.join(", ")
    }

    /// What assistive technology reads for the row.
    fn spoken(&self) -> String {
        let mut spoken = self.title();
        if let Some(alias) = self.alias {
            spoken.push_str(&format!(", NeeView {alias}"));
        }
        match self.checked {
            Some(true) => spoken.push_str(", on"),
            Some(false) => spoken.push_str(", off"),
            None => {}
        }
        if let Err(reason) = self.availability {
            spoken.push_str(&format!(", unavailable: {}", reason.text()));
        }
        spoken
    }
}

/// The value prompt of the command being given its parameter.
#[derive(Clone, Debug)]
struct Prompt {
    id: CommandId,
    ask: Ask,
    /// The choice under the keyboard cursor.
    cursor: usize,
    /// Why the last submission was refused.
    error: Option<String>,
    /// The query to restore on going back to the list.
    query: String,
}

struct Session {
    /// What had the keyboard when the palette opened.
    previous: Option<FocusHandle>,
    query: String,
    rows: Vec<PaletteRow>,
    cursor: usize,
    /// Why the last command chosen could not run.
    refusal: Option<String>,
    prompt: Option<Prompt>,
    state: ReaderState,
    /// [`lt_i18n::generation`] when the rows were ranked, so a language
    /// switch ranks them again by the new names.
    generation: u64,
}

/// The palette's field, its subscription and the open session, if any.
pub(super) struct Palette {
    field: Option<(Entity<InputState>, Subscription)>,
    /// Keeps keys from the field's editing actions while it composes.
    guard: Option<Subscription>,
    session: Option<Session>,
    scroll: UniformListScrollHandle,
}

impl Palette {
    pub fn new() -> Self {
        Self {
            field: None,
            guard: None,
            session: None,
            scroll: UniformListScrollHandle::new(),
        }
    }

    pub(super) fn field(&self) -> &Entity<InputState> {
        &self.field.as_ref().expect("an open palette has a field").0
    }
}

/// Whether this reader runs `id` itself, through [`ReaderView::dispatch_registered`].
pub(super) const fn reader_runs(id: CommandId) -> bool {
    ReaderView::runs(id)
}

/// What a row found by a NeeView name stands for when that name fixes the
/// argument of a command that has a default for it: `SetFullScreen` is
/// fullscreen on, where the row found by its title toggles.
fn fixed(spec: &CommandSpec, alias: Option<&str>) -> Option<Invocation> {
    let ParameterSchema::Optional(_) = spec.parameters else {
        return None;
    };
    let argument = spec
        .legacy
        .iter()
        .find(|source| Some(source.name) == alias)?
        .argument?;
    Some(
        spec.invocation(Some(argument))
            .expect("a NeeView name supplies its command's kind of value"),
    )
}

/// The row's checkmark, for the argument its name fixes.
fn checked(spec: &CommandSpec, alias: Option<&str>, state: &ReaderState) -> Option<bool> {
    fixed(spec, alias).map_or_else(
        || spec.checked(state),
        |invocation| invocation.checked(state),
    )
}

/// The registry's canvas name for the reader's canvas.
const fn background(mode: BackgroundMode) -> Background {
    match mode {
        BackgroundMode::Themed => Background::Themed,
        BackgroundMode::Black => Background::Black,
        BackgroundMode::White => Background::White,
        BackgroundMode::Auto => Background::Auto,
        BackgroundMode::Check => Background::Check,
        BackgroundMode::CheckDark => Background::CheckDark,
        BackgroundMode::Custom => Background::Custom,
    }
}

/// The effective shortcuts of every command, in roster order: the triggers
/// the keymap lists for one of its slots and actually runs for that slot,
/// and the key sequences whose first chord no trigger takes.
fn bindings(keymap: &Keymap) -> Vec<(Vec<Trigger>, Vec<KeySequence>)> {
    let mut bindings = vec![(Vec::new(), Vec::new()); CommandId::all().len()];
    for slot in keymap.slots() {
        for assignment in keymap.assignments(slot) {
            if keymap
                .lookup(&assignment.trigger)
                .is_some_and(|binding| binding.slot == slot)
            {
                bindings[slot.command as usize].0.push(assignment.trigger);
            }
        }
    }
    for (sequence, binding) in keymap.sequences() {
        if keymap.lookup(&Trigger::Key(sequence.first())).is_none() {
            bindings[binding.slot.command as usize].1.push(*sequence);
        }
    }
    bindings
}

impl ReaderView {
    /// Opens the palette, or closes it when it is open, for `app.palette`.
    pub fn dispatch_palette(
        &mut self,
        command: Invocation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if command.id() != CommandId::CommandPalette {
            return false;
        }
        if self.palette.session.is_some() {
            self.close_palette(window, cx);
        } else {
            self.open_palette(window, cx);
        }
        true
    }

    /// Whether the palette is open.
    #[must_use]
    pub fn palette_open(&self) -> bool {
        self.palette.session.is_some()
    }

    /// The commands the palette lists now, best match first, and the row under
    /// the keyboard cursor. Empty while it is closed.
    #[must_use]
    pub fn palette_rows(&self) -> (&[PaletteRow], usize) {
        self.palette
            .session
            .as_ref()
            .map_or((&[], 0), |session| (&session.rows, session.cursor))
    }

    /// The command whose value the palette asks for, the label of the choice
    /// under the cursor, and why the last value was refused.
    #[must_use]
    pub fn palette_prompt(&self) -> Option<(CommandId, Option<&'static str>, Option<&str>)> {
        let prompt = self.palette.session.as_ref()?.prompt.as_ref()?;
        Some((
            prompt.id,
            prompt
                .ask
                .choices()
                .get(prompt.cursor)
                .map(|choice| choice.label),
            prompt.error.as_deref(),
        ))
    }

    /// The open palette's heading in the interface language: the title of
    /// the command being given a value, else the palette's own.
    #[must_use]
    pub fn palette_heading(&self) -> Option<&'static str> {
        let session = self.palette.session.as_ref()?;
        let id = session
            .prompt
            .as_ref()
            .map_or(CommandId::CommandPalette, |prompt| prompt.id);
        Some(crate::i18n::command_title(id.spec()))
    }

    /// Why the last command chosen from the list did not run.
    #[must_use]
    pub fn palette_refusal(&self) -> Option<&str> {
        self.palette.session.as_ref()?.refusal.as_deref()
    }

    /// The state the registry decides availability and checkmarks from: what
    /// this reader shows, and what the application adds.
    pub fn command_state(&self, window: &Window, cx: &App) -> ReaderState {
        let can_turn = |turn| {
            if self.strip.enabled {
                self.strip.can_step(turn, self.transforms.book.read_order)
            } else {
                self.can_turn(turn, self.turn_unit)
            }
        };
        let book = self.frame.map(|(_, count)| BookState {
            settings: self.transforms.book.clone(),
            page_count: count.get(),
            can_turn_next: can_turn(Turn::Next),
            can_turn_previous: can_turn(Turn::Previous),
            stretch: self.sizing.selection.mode(),
            flipped_horizontal: self.transforms.manual.flipped(FlipAxis::Horizontal),
            flipped_vertical: self.transforms.manual.flipped(FlipAxis::Vertical),
            loupe_active: self.loupe.is_active(),
            strip_mode: self.strip.enabled,
            strip_orientation: self.strip.orientation,
            slideshow_playing: self.slideshow.is_playing(),
            ..BookState::default()
        });
        let mut state = ReaderState {
            book,
            window: Some(WindowState {
                fullscreen: window.is_fullscreen(),
                maximized: self.maximized(window),
                background: Some(background(self.appearance.background)),
                ..self.window_state()
            }),
            loading: self.loading,
            retryable: false,
            effect_profiles: self.effect_profile_ids(),
        };
        self.describe_playlist(&mut state, window, cx);
        if let Some(Host(host)) = cx.try_global::<Host>() {
            host.describe(window.window_handle().window_id(), &mut state, cx);
        }
        state
    }

    /// Whether `id` can run now, from `state`.
    pub(super) fn availability(
        &self,
        spec: &CommandSpec,
        alias: Option<&'static str>,
        state: &ReaderState,
        cx: &App,
    ) -> Result<(), Unavailable> {
        let enabled = match fixed(spec, alias) {
            Some(invocation) => invocation.enabled(state),
            None => spec.enabled(state),
        };
        self.command_availability(spec.id, enabled, cx)
    }

    #[cfg(any(target_os = "linux", test))]
    pub(super) fn script_command_available(
        &self,
        command: Invocation,
        window: &Window,
        cx: &App,
    ) -> bool {
        // The navigation path uses the invocation's turn unit and can queue
        // behind another turn. The palette describes the frame on screen.
        if matches!(
            super::input::Owner::of(command.id()),
            Some(super::input::Owner::Turn)
        ) {
            return self.frame.is_some() && !self.commands.is_closed();
        }
        let enabled = command.enabled(&self.command_state(window, cx));
        self.command_availability(command.id(), enabled, cx).is_ok()
    }

    fn command_availability(
        &self,
        id: CommandId,
        enabled: Result<(), DisabledReason>,
        cx: &App,
    ) -> Result<(), Unavailable> {
        let host = cx.try_global::<Host>();
        let owned = reader_runs(id);
        if !owned && !host.is_some_and(|Host(host)| host.runs(id)) {
            return Err(Unavailable::NotYet);
        }
        enabled.map_err(Unavailable::Disabled)?;
        let here = match id {
            CommandId::TogglePageSort
            | CommandId::SortPagesByEntry
            | CommandId::SortPagesByName
            | CommandId::SortPagesByNameDescending => self.sort_mode.is_some(),
            CommandId::BaseScaleUp | CommandId::BaseScaleDown => !self.strip.enabled,
            CommandId::ExportImageAs | CommandId::ExportViewAs => self.can_save_image(id),
            CommandId::TogglePageList => self.page_list.listing.is_some(),
            CommandId::ToggleHistory => super::history::HistoryPanel::available(cx),
            _ => true,
        };
        here.then_some(()).ok_or(Unavailable::NotHere)
    }

    fn open_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let previous = window.focused(cx);
        if self.palette.field.is_none() {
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
                        reader.palette_typed(text, cx);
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
            self.palette.guard = Some(composition::intercept(
                window.window_handle(),
                move |_, _| vec![guarded.clone()],
                cx,
            ));
            self.palette.field = Some((field, changes));
        }
        super::settings::style_search(&self.appearance.theme, cx);
        let field = self.palette.field().clone();
        field.update(cx, |field, cx| {
            field.set_placeholder("Search commands by name, ID or NeeView name", window, cx);
            field.set_value("", window, cx);
            field.focus(window, cx);
        });
        let state = self.command_state(window, cx);
        self.palette.session = Some(Session {
            previous,
            query: String::new(),
            rows: Vec::new(),
            cursor: 0,
            refusal: None,
            prompt: None,
            state,
            generation: lt_i18n::generation(),
        });
        self.refresh_rows(cx);
        cx.notify();
    }

    /// Brings the open palette up to date with the reader: availability,
    /// checkmarks and bindings change with the book, the window and the
    /// keymap, while the order and the cursor stay where the reader left them.
    /// It runs when a frame arrives, when the keymap changes and before a
    /// command runs, never on every paint: the application's part may ask
    /// its library.
    pub(super) fn restate_palette(&mut self, window: &Window, cx: &App) {
        if self.palette.session.is_none() {
            return;
        }
        let state = self.command_state(window, cx);
        let mut bindings = bindings(self.input.keymap());
        let session = self.palette.session.as_ref().expect("checked above");
        let updated: Vec<_> = session
            .rows
            .iter()
            .map(|row| {
                let spec = row.id.spec();
                (
                    self.availability(spec, row.alias, &state, cx),
                    checked(spec, row.alias, &state),
                    std::mem::take(&mut bindings[row.id as usize]),
                )
            })
            .collect();
        let session = self.palette.session.as_mut().expect("checked above");
        for (row, (availability, checked, (bindings, sequences))) in
            session.rows.iter_mut().zip(updated)
        {
            row.availability = availability;
            row.checked = checked;
            row.bindings = bindings;
            row.sequences = sequences;
        }
        // A listing that finished while the jump was asked for has more pages.
        if let Some(prompt) = session.prompt.as_mut()
            && let Ask::Page { count } = &mut prompt.ask
            && let Some(book) = &state.book
        {
            *count = book.page_count;
        }
        session.state = state;
    }

    /// A click on the row at `index` runs it, as Enter does.
    fn click_row(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.palette.session.as_mut() else {
            return;
        };
        if session.prompt.is_some() || index >= session.rows.len() {
            return;
        }
        session.cursor = index;
        // A click ends the composition, as a change of focus does.
        composition::cancel(self.palette.field(), window, cx);
        self.choose(window, cx);
    }

    /// A click on the choice at `index` submits it.
    fn click_choice(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(label) = self
            .palette
            .session
            .as_ref()
            .and_then(|session| session.prompt.as_ref())
            .and_then(|prompt| prompt.ask.choices().get(index))
            .map(|choice| choice.label)
        else {
            return;
        };
        let field = self.palette.field().clone();
        composition::cancel(&field, window, cx);
        field.update(cx, |field, cx| field.set_value(label, window, cx));
        self.submit_prompt(window, cx);
    }

    /// Closes the palette and gives the keyboard back to what had it.
    pub fn close_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.palette.session.take() else {
            return;
        };
        composition::cancel(self.palette.field(), window, cx);
        session
            .previous
            .unwrap_or_else(|| self.focus.clone())
            .focus(window, cx);
        cx.notify();
    }

    /// Ranks an open palette's rows again when the interface language or
    /// direction changed since they were ranked, since the names did.
    pub(super) fn relabel_palette(&mut self, cx: &App) {
        if self
            .palette
            .session
            .as_ref()
            .is_some_and(|session| session.generation != lt_i18n::generation())
        {
            self.refresh_rows(cx);
        }
    }

    /// Ranks the commands for the session's query and states each one.
    fn refresh_rows(&mut self, cx: &App) {
        let keymap = self.input.keymap();
        let mut bindings = bindings(keymap);
        let Some(session) = self.palette.session.as_ref() else {
            return;
        };
        let specs = CommandId::all()
            .iter()
            .filter(|spec| spec.id != CommandId::CommandPalette);
        let rows: Vec<PaletteRow> = search::search(&session.query, specs)
            .into_iter()
            .map(|Hit { id, field, .. }| {
                let spec = id.spec();
                let asks = matches!(spec.parameters, ParameterSchema::Required(_));
                let alias = match field {
                    Field::Alias(alias) => Some(alias),
                    Field::Title | Field::Id => None,
                };
                let (bindings, sequences) = std::mem::take(&mut bindings[id as usize]);
                PaletteRow {
                    id,
                    alias,
                    availability: self.availability(spec, alias, &session.state, cx),
                    checked: checked(spec, alias, &session.state),
                    bindings,
                    sequences,
                    asks,
                }
            })
            .collect();
        let session = self.palette.session.as_mut().expect("checked above");
        session.generation = lt_i18n::generation();
        session.rows = rows;
        session.cursor = 0;
        session.refusal = None;
        self.palette.scroll.scroll_to_item(0, ScrollStrategy::Top);
    }

    fn palette_typed(&mut self, text: String, cx: &mut Context<Self>) {
        let Some(session) = self.palette.session.as_mut() else {
            return;
        };
        if let Some(prompt) = session.prompt.as_mut() {
            prompt.error = None;
            // A typed choice moves the cursor to it.
            let spec = prompt.id.spec();
            if let Ok(argument) = prompt.ask.parse(&text, spec)
                && let Some(position) = prompt
                    .ask
                    .choices()
                    .iter()
                    .position(|choice| choice.argument == argument)
            {
                prompt.cursor = position;
            }
        } else {
            session.query = text;
            self.refresh_rows(cx);
        }
        cx.notify();
    }

    /// Keys the field does not take as actions while the palette is open:
    /// the palette's own shortcut closes it, and Tab keeps focus inside.
    pub(super) fn palette_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let modifiers = event.keystroke.modifiers;
        // The shortcut that opened the palette closes it, as bound now,
        // unless the field uses it: a character or an editing key bound to
        // it still goes to the field.
        if let Ok(chord) =
            Chord::from_event(super::input::modifiers(modifiers), &event.keystroke.key)
            && !chord.leaves_to_text()
            && self
                .input
                .keymap()
                .lookup(&Trigger::Key(chord))
                .is_some_and(|binding| binding.invocation.id() == CommandId::CommandPalette)
        {
            if !event.is_held {
                self.close_palette(window, cx);
            }
            cx.stop_propagation();
        } else if event.keystroke.key == "tab" {
            cx.stop_propagation();
        }
    }

    /// Whether the open palette's field has an input-method composition open.
    pub(super) fn palette_composing(&self, window: &mut Window, cx: &mut App) -> bool {
        self.palette.session.is_some()
            && self
                .palette
                .field
                .as_ref()
                .is_some_and(|(field, _)| composition::composing(field, window, cx))
    }

    /// What the field's navigation keys do in the palette. The field turns
    /// them into actions before any key listener hears them, so the palette
    /// takes the actions on their way down to it.
    fn palette_act(&mut self, act: Act, window: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        let Some(session) = self.palette.session.as_ref() else {
            return;
        };
        let prompting = session.prompt.is_some();
        match act {
            Act::Back if prompting => self.leave_prompt(window, cx),
            Act::Back => self.close_palette(window, cx),
            Act::Submit if prompting => self.submit_prompt(window, cx),
            Act::Submit => self.choose(window, cx),
            Act::Step(step) if prompting => self.move_in_prompt(step, window, cx),
            Act::Step(step) => self.move_cursor(step, cx),
            Act::Stay => {}
        }
    }

    fn move_cursor(&mut self, step: Step, cx: &mut Context<Self>) {
        let session = self.palette.session.as_mut().expect("the palette is open");
        let Some(last) = session.rows.len().checked_sub(1) else {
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
        session.refusal = None;
        self.palette
            .scroll
            .scroll_to_item(session.cursor, ScrollStrategy::Nearest);
        cx.notify();
    }

    /// Runs the command under the cursor, or asks for its value. A command
    /// that cannot run now says why and stays listed.
    fn choose(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // The registry decides from the reader as it is now.
        self.restate_palette(window, cx);
        let Some(session) = self.palette.session.as_mut() else {
            return;
        };
        if session.prompt.is_some() {
            return;
        }
        let Some(row) = session.rows.get(session.cursor) else {
            return;
        };
        let spec = row.id.spec();
        if let Err(reason) = row.availability {
            let title = crate::i18n::command_title(spec);
            session.refusal = Some(format!("{title} — {}", reason.text()));
            cx.notify();
            return;
        }
        let ParameterSchema::Required(kind) = spec.parameters else {
            let invocation = fixed(spec, row.alias).unwrap_or_else(|| {
                spec.invocation(None)
                    .expect("a command without a required value takes its default")
            });
            self.run_from_palette(invocation, window, cx);
            return;
        };
        let count = session
            .state
            .book
            .as_ref()
            .map_or(0, |book| book.page_count);
        let Some(ask) = Ask::new(kind, count) else {
            let title = crate::i18n::command_title(spec);
            session.refusal = Some(format!("{title} — {}", Unavailable::NotHere.text()));
            cx.notify();
            return;
        };
        // The NeeView name the query matched names a value, which the field
        // starts with. Otherwise a page jump starts at the page on screen, as
        // NeeView's dialog does, and a choice at the current value or the
        // first one.
        let named = row
            .alias
            .and_then(|alias| spec.legacy.iter().find(|source| source.name == alias))
            .and_then(|source| source.argument)
            .and_then(|argument| ask.label(argument));
        let start = match ask {
            Ask::Page { .. } => self.frame.map(|(frame, _)| {
                let index = if self.strip.enabled {
                    self.strip_active_page()
                } else {
                    frame.first()
                };
                (index + 1).to_string()
            }),
            Ask::Choice(choices) => Some(
                named
                    .or_else(|| {
                        choices
                            .iter()
                            .find(|choice| {
                                spec.invocation(Some(choice.argument))
                                    .ok()
                                    .and_then(|invocation| invocation.checked(&session.state))
                                    == Some(true)
                            })
                            .map(|choice| choice.label)
                    })
                    .unwrap_or(choices[0].label)
                    .to_owned(),
            ),
        };
        let session = self.palette.session.as_mut().expect("checked above");
        let cursor = start
            .as_deref()
            .and_then(|text| ask.parse(text, spec).ok())
            .and_then(|argument| {
                ask.choices()
                    .iter()
                    .position(|choice| choice.argument == argument)
            })
            .unwrap_or(0);
        session.prompt = Some(Prompt {
            id: spec.id,
            ask,
            cursor,
            error: None,
            query: session.query.clone(),
        });
        session.refusal = None;
        let field = self.palette.field().clone();
        field.update(cx, |field, cx| {
            field.set_placeholder(ask.placeholder(), window, cx);
            field.set_value(start.unwrap_or_default(), window, cx);
            // What is typed replaces the value it starts with.
            field.select_all(window, cx);
        });
        cx.notify();
    }

    fn leave_prompt(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let session = self.palette.session.as_mut().expect("the palette is open");
        let Some(prompt) = session.prompt.take() else {
            return;
        };
        let field = self.palette.field().clone();
        field.update(cx, |field, cx| {
            field.set_placeholder("Search commands by name, ID or NeeView name", window, cx);
            field.set_value(prompt.query.clone(), window, cx);
        });
        cx.notify();
    }

    /// Arrows step through the choices, or the page number as NeeView's
    /// dialog does, and the field shows the result.
    fn move_in_prompt(&mut self, step: Step, window: &mut Window, cx: &mut Context<Self>) {
        let typed = self.palette.field().read(cx).value().to_string();
        let session = self.palette.session.as_mut().expect("the palette is open");
        let prompt = session.prompt.as_mut().expect("a prompt is open");
        let text = match prompt.ask {
            Ask::Page { count } => {
                let current = typed.trim().parse::<usize>().unwrap_or(1).clamp(1, count);
                let page = match step {
                    Step::Up => current.saturating_add(1),
                    Step::Down => current.saturating_sub(1),
                    Step::PageUp => current.saturating_add(10),
                    Step::PageDown => current.saturating_sub(10),
                    Step::Home => 1,
                    Step::End => count,
                };
                page.clamp(1, count).to_string()
            }
            Ask::Choice(choices) => {
                let last = choices.len() - 1;
                prompt.cursor = match step {
                    Step::Up | Step::PageUp => prompt.cursor.saturating_sub(1),
                    Step::Down | Step::PageDown => (prompt.cursor + 1).min(last),
                    Step::Home => 0,
                    Step::End => last,
                };
                choices[prompt.cursor].label.to_owned()
            }
        };
        prompt.error = None;
        let field = self.palette.field().clone();
        field.update(cx, |field, cx| {
            field.set_value(text, window, cx);
            field.select_all(window, cx);
        });
        cx.notify();
    }

    /// Runs the prompted command with the value typed, or says why the value
    /// will not do and leaves the prompt open.
    fn submit_prompt(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // The registry decides from the reader as it is now.
        self.restate_palette(window, cx);
        let Some((field, _)) = &self.palette.field else {
            return;
        };
        let typed = field.read(cx).value().to_string();
        let Some(session) = self.palette.session.as_mut() else {
            return;
        };
        let Some(prompt) = session.prompt.as_mut() else {
            return;
        };
        let spec = prompt.id.spec();
        let checked = prompt
            .ask
            .parse(&typed, spec)
            .map_err(|error| error.to_string());
        let invocation = checked.and_then(|argument| {
            let invocation = spec
                .invocation(Some(argument))
                .expect("a prompt supplies the kind its command needs");
            invocation
                .enabled(&session.state)
                .map(|()| invocation)
                .map_err(|reason| Unavailable::Disabled(reason).text().to_owned())
        });
        match invocation {
            Ok(invocation) => self.run_from_palette(invocation, window, cx),
            Err(error) => {
                prompt.error = Some(error);
                cx.notify();
            }
        }
    }

    /// Closes the palette, so the keyboard is back where it was, and then
    /// runs `invocation` through the dispatcher that owns it.
    fn run_from_palette(
        &mut self,
        invocation: Invocation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_palette(window, cx);
        self.dispatch_registered(invocation, window, cx);
    }

    /// Hands `invocation` to the application, once the window is free, if it
    /// runs the command. Returns whether it will.
    pub(super) fn dispatch_hosted(
        &mut self,
        invocation: Invocation,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(Host(host)) = cx.try_global::<Host>().cloned() else {
            return false;
        };
        if !host.runs(invocation.id()) {
            return false;
        }
        let handle = window.window_handle();
        cx.defer(move |cx| host.run(invocation, handle, cx));
        true
    }

    /// The palette over the reader while it is open.
    pub(super) fn palette_overlay(
        &self,
        window: &Window,
        cx: &Context<Self>,
    ) -> Option<impl IntoElement> {
        let session = self.palette.session.as_ref()?;
        let theme = &self.appearance.theme;
        let ink = paint(theme.color(ColorToken::OsdForeground));
        let muted = ink.opacity(alpha::MUTED_TEXT);
        // The canvas choice is for pages, not chrome.
        let surface = paint(theme.osd_background(BackgroundMode::Themed));
        let colors = RowColors::new(theme);
        let metrics = self.appearance.metrics();
        let row = metrics.palette_row;
        let field = self.palette.field();
        let field_focus = field.read(cx).focus_handle(cx);
        let focused = field_focus.is_focused(window);
        let reader = cx.entity().downgrade();
        let heading = self.palette_heading()?;
        let (list, detail, alert) = match &session.prompt {
            Some(prompt) => (
                choice_list(prompt, &session.state, reader, ink, (colors, row)).into_any_element(),
                prompt
                    .error
                    .clone()
                    .unwrap_or_else(|| prompt_hint(prompt.ask)),
                prompt.error.is_some(),
            ),
            None => (
                command_list(session, &self.palette.scroll, reader, ink, (colors, row))
                    .into_any_element(),
                session
                    .refusal
                    .clone()
                    .unwrap_or_else(|| selection_detail(session)),
                session.refusal.is_some(),
            ),
        };
        Some(
            div()
                .id("command-palette-scrim")
                .absolute()
                .inset_0()
                .occlude()
                .flex()
                .justify_center()
                .items_start()
                .pt(px(metrics.toolbar + 16.0))
                .px_4()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|reader, _: &MouseDownEvent, window, cx| {
                        reader.close_palette(window, cx);
                    }),
                )
                .child(
                    div()
                        .id("command-palette")
                        .role(Role::Dialog)
                        .aria_label(heading)
                        .capture_key_down(cx.listener(Self::palette_key))
                        .capture_action(act(cx, |_: &Escape| Act::Back))
                        .capture_action(act(cx, |_: &Enter| Act::Submit))
                        .capture_action(act(cx, |_: &MoveUp| Act::Step(Step::Up)))
                        .capture_action(act(cx, |_: &MoveDown| Act::Step(Step::Down)))
                        .capture_action(act(cx, |_: &MovePageUp| Act::Step(Step::PageUp)))
                        .capture_action(act(cx, |_: &MovePageDown| Act::Step(Step::PageDown)))
                        .capture_action(act(cx, |_: &MoveHome| Act::Step(Step::Home)))
                        .capture_action(act(cx, |_: &MoveEnd| Act::Step(Step::End)))
                        // Focus stays in the palette while it is open.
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
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(heading),
                        )
                        .child(
                            div()
                                .mx_3()
                                .h(px(36.0_f32.max(metrics.min_target)))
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
                                .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                                    field_focus.focus(window, cx);
                                })
                                .child(Input::new(field).appearance(false).aria_label(
                                    if session.prompt.is_some() {
                                        "Value"
                                    } else {
                                        "Search commands"
                                    },
                                )),
                        )
                        .child(div().p_2().child(list))
                        .child(
                            div()
                                .id("command-palette-detail")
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
}

/// The selected command's ID, NeeView names and why it cannot run.
fn selection_detail(session: &Session) -> String {
    let Some(row) = session.rows.get(session.cursor) else {
        return "No command matches".into();
    };
    let spec = row.id.spec();
    let mut detail = spec.id.as_str().to_owned();
    let names: Vec<&str> = spec.legacy.iter().map(|source| source.name).collect();
    if !names.is_empty() {
        detail.push_str(&format!(" · NeeView {}", names.join(", ")));
    }
    if let Err(reason) = row.availability {
        detail.push_str(&format!(" · {}", reason.text()));
    }
    detail
}

fn command_list(
    session: &Session,
    scroll: &UniformListScrollHandle,
    reader: WeakEntity<ReaderView>,
    ink: Hsla,
    (colors, height): (RowColors, f32),
) -> impl IntoElement {
    let rows = session.rows.clone();
    let count = rows.len();
    let cursor = session.cursor;
    let shown = VISIBLE_ROWS.min(count.max(1));
    let list = uniform_list("command-palette-rows", count, move |range, _, _| {
        range
            .map(|index| {
                let row = command_row(
                    &rows[index],
                    (index, count),
                    index == cursor,
                    ink,
                    (colors, height),
                );
                activated(row, &reader, ReaderView::click_row, index)
            })
            .collect()
    })
    .track_scroll(scroll)
    .w_full()
    .h(px(height) * shown as f32);
    div()
        .id("command-palette-list")
        .role(Role::ListBox)
        .aria_label("Commands")
        .child(list)
}

fn choice_list(
    prompt: &Prompt,
    state: &ReaderState,
    reader: WeakEntity<ReaderView>,
    ink: Hsla,
    (colors, height): (RowColors, f32),
) -> impl IntoElement {
    let spec = prompt.id.spec();
    let choices = prompt.ask.choices();
    let count = choices.len();
    div()
        .id("command-palette-choices")
        .role(Role::ListBox)
        .aria_label(crate::i18n::command_title(spec))
        .flex()
        .flex_col()
        .children(choices.iter().enumerate().map(|(index, choice)| {
            let checked = spec
                .invocation(Some(choice.argument))
                .ok()
                .and_then(|invocation| invocation.checked(state));
            let selected = index == prompt.cursor;
            let label = choice.label;
            let mut row = row_frame(
                ElementId::NamedInteger("command-palette-choice".into(), index as u64),
                selected,
                (colors, height),
            )
            .aria_label(if checked == Some(true) {
                format!("{label}, current")
            } else {
                label.to_owned()
            })
            .aria_position_in_set(index + 1)
            .aria_size_of_set(count)
            .aria_selected(selected)
            .child(check_mark(checked, ink))
            .child(div().flex_1().min_w_0().truncate().child(label));
            if checked.is_some() {
                row = row.aria_toggled(toggled(checked));
            }
            activated(row, &reader, ReaderView::click_choice, index)
        }))
}

/// Makes a row run `act` with its index on a click or an assistive
/// technology's click.
fn activated(
    row: gpui_kit::Stateful<gpui_kit::Div>,
    reader: &WeakEntity<ReaderView>,
    act: fn(&mut ReaderView, usize, &mut Window, &mut Context<ReaderView>),
    index: usize,
) -> gpui_kit::Stateful<gpui_kit::Div> {
    let run = {
        let reader = reader.clone();
        move |window: &mut Window, cx: &mut App| {
            // A reader that has closed has nothing to run.
            let _ = reader.update(cx, |reader, cx| act(reader, index, window, cx));
        }
    };
    let click = run.clone();
    row.on_click(move |_: &ClickEvent, window, cx| click(window, cx))
        .on_a11y_action(AccessibleAction::Click, move |_, window, cx| {
            run(window, cx)
        })
}

/// A move through the list or a prompt's values.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    Up,
    Down,
    PageUp,
    PageDown,
    Home,
    End,
}

/// What a navigation key does in the palette.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Act {
    /// Leave the prompt, or close the palette.
    Back,
    /// Run the command or the value, or ask for the value.
    Submit,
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
        reader.palette_act(act(action), window, cx);
    })
}

/// What a prompt says before anything is refused.
fn prompt_hint(ask: Ask) -> String {
    match ask {
        Ask::Page { count } => {
            format!(
                "Type a page from 1 to {count}. Up and Down step, Enter jumps, Escape goes back."
            )
        }
        Ask::Choice(_) => "Type or pick a value. Enter runs, Escape goes back.".into(),
    }
}

const fn toggled(checked: Option<bool>) -> Toggled {
    match checked {
        Some(true) => Toggled::True,
        Some(false) | None => Toggled::False,
    }
}

/// A row's box: fixed height, a reserved outline for the keyboard cursor and
/// the theme's list fills.
fn row_frame(
    id: ElementId,
    selected: bool,
    (colors, height): (RowColors, f32),
) -> gpui_kit::Stateful<gpui_kit::Div> {
    // The checkmark leads and the shortcuts trail, mirrored for a
    // right-to-left interface.
    let row = crate::i18n::mirror_row(div())
        .id(id)
        .role(Role::ListBoxOption)
        .cursor(CursorStyle::PointingHand)
        .relative()
        .h(px(height))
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
    if selected {
        row.aria_active_descendant()
    } else {
        row.hover(move |style| style.bg(colors.hover))
    }
}

/// A checkmark column that keeps titles aligned when nothing is checked.
fn check_mark(checked: Option<bool>, ink: Hsla) -> impl IntoElement {
    div()
        .w(px(16.0))
        .flex_shrink_0()
        .text_color(ink)
        .child(if checked == Some(true) { "✓" } else { "" })
}

fn command_row(
    row: &PaletteRow,
    (index, count): (usize, usize),
    selected: bool,
    ink: Hsla,
    rows: (RowColors, f32),
) -> gpui_kit::Stateful<gpui_kit::Div> {
    let muted = ink.opacity(alpha::MUTED_TEXT);
    let available = row.availability.is_ok();
    let mut frame = row_frame(
        ElementId::NamedInteger("command-palette-row".into(), row.id as u64),
        selected,
        rows,
    )
    .aria_label(row.spoken())
    .aria_position_in_set(index + 1)
    .aria_size_of_set(count)
    .aria_selected(selected);
    if row.checked.is_some() {
        frame = frame.aria_toggled(toggled(row.checked));
    }
    if !row.bindings.is_empty() || !row.sequences.is_empty() {
        frame = frame.aria_keyshortcuts(row.shortcuts());
    }
    let mut title = crate::i18n::mirror_row(div().flex_1().min_w_0().flex().gap_2()).child(
        div()
            .min_w_0()
            .truncate()
            .text_color(if available { ink } else { muted })
            .child(row.title()),
    );
    if let Some(alias) = row.alias {
        title = title.child(div().flex_shrink_0().text_color(muted).child(alias));
    }
    frame
        .child(check_mark(row.checked, ink))
        .child(title)
        .child(
            div()
                .flex_shrink_0()
                .max_w(px(220.0))
                .truncate()
                .text_color(muted)
                .child(match row.availability {
                    Ok(()) => row.shortcuts(),
                    Err(reason) => reason.text().to_owned(),
                }),
        )
}

#[cfg(test)]
mod tests;
