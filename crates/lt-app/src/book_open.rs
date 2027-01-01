//! Window-local book replacement and native reader options.

use std::{
    ffi::OsStr,
    num::NonZeroUsize,
    path::{Path, PathBuf},
    sync::Arc,
};

use crate::{
    adjacent::{ActiveBooks, Neighbours, ReloadPage, Status},
    bookmark,
    reader_window::ReaderWindow,
    routing::Target,
};
use gpui_kit::{App, AppContext, Context, KeyBinding, PathPromptOptions, Window};
use lt_command::InputSettings;
use lt_command::{CommandId, DisabledReason, ToggleMode};
use lt_core::book_setting::PageSortMode;
use lt_core::locator::{PageLocator, Resolution};
use lt_format_host::{
    adjacent::{AdjacentBooks, AdjacentError, AdjacentLimits},
    book::{FolderOptions, is_page},
    still::StillPolicy,
};
use lt_i18n::Language;
use lt_input::{InputRouter, Overrides, ShortcutEditor};
use lt_platform::{
    ActivationQueue, OpenError, OpenRequest, OpenSource,
    grant::{FileSystem, Sandbox},
    profile::Profile,
};
use lt_settings::{
    keymap::{KeymapFile, KeymapLoad, KeymapLoadError},
    native::{LoadError, LoadOutcome, NativeSettings, SettingsFile},
};
use lt_ui::reader::{
    BaseScaleChanged, OpeningPreview, PathsDropped, ReaderOptions, ReaderView, SpreadShiftChanged,
    StartPage, ThemeSource,
    settings::{SettingEdited, SettingsModel},
};

#[cfg(test)]
mod base_scale_tests;
mod close;
mod flow;
mod history;
mod palette;
#[cfg(test)]
mod quarantine_tests;
mod quick_open;
#[cfg(test)]
mod reading_mvp_tests;
#[cfg(test)]
mod rebind_tests;
#[cfg(test)]
mod remote_resume_tests;
#[cfg(test)]
mod roster_tests;
pub(super) use flow::Opening;
use flow::{Platform, Refusal};

use super::{
    OpenOptions, OpenedBook, ReaderBook, StillProviders, open, pdf, reader_policy, remember,
    still_version_with, stills_with, theme_source,
};
use crate::plugins::{AppPlugins, PluginPaths};

gpui_kit::actions!(
    leafturn,
    [
        /// Opens a folder as a book. The registry has no command for it, so
        /// this is the one open shortcut that stays outside the keymap.
        OpenBookFolder
    ]
);

/// Ctrl+Shift+O, with Cmd for Ctrl on macOS.
const OPEN_FOLDER_KEY: &str = if cfg!(target_os = "macos") {
    "cmd-shift-o"
} else {
    "ctrl-shift-o"
};

#[derive(Clone, Default)]
pub(super) struct ReaderLaunch {
    book: OpenOptions,
    still: StillPolicy,
    theme: ThemeSource,
    settings: NativeSettings,
    /// Where settings edits are saved, from `--settings`.
    settings_path: Option<PathBuf>,
    /// The user's shortcut changes, from `keymap.toml` beside the settings.
    keymap: Overrides,
    /// Where shortcut changes are saved: `keymap.toml` beside the settings.
    keymap_path: Option<PathBuf>,
    /// The library `--library` names, which wins over the profile's.
    library_path: Option<PathBuf>,
    /// Where reading position is remembered, once [`Self::with_library`] has
    /// opened the library.
    library: Option<remember::Library>,
    /// The profile's private thumbnail cache, opened with the library.
    thumbnails: Option<Arc<lt_catalog::thumbnails::ThumbnailCache>>,
    /// The profile, the sandbox and the folders granted in it.
    platform: Platform,
    /// The profile's plugins: found, and once the launch is the program
    /// that will run, started.
    plugins: AppPlugins,
}

/// Why the reader could not start from its saved files.
#[derive(Debug)]
pub(super) enum LaunchError {
    /// `settings.toml` and its previous copy do not load.
    Settings(LoadError),
    /// `keymap.toml` and its previous copy do not load.
    Keymap(KeymapLoadError),
}

impl std::fmt::Display for LaunchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Settings(error) => error.fmt(f),
            Self::Keymap(error) => error.fmt(f),
        }
    }
}

/// A book as a window opens it.
pub(crate) struct Loaded {
    book: OpenedBook,
    /// The path the library keys the book by.
    root: PathBuf,
    /// The settings the book opens with.
    opened: lt_core::book_setting::BookSetting,
    /// The page it opens on, when not the first.
    start: Option<StartPage>,
    /// Provisional remembered ZIP page waiting for `finish_listing`.
    pending: Option<Box<remember::PendingResume>>,
}

/// A book ready for the scheduler, before it belongs to a window.
struct Prepared {
    count: NonZeroUsize,
    root: PathBuf,
    folder: Option<PathBuf>,
    reader: ReaderBook,
    preview: Option<OpeningPreview>,
}

impl ReaderLaunch {
    /// The launch `args` ask for, with no profile: only the files the
    /// command line names are read and written.
    #[cfg(test)]
    pub fn from_args(args: &clap::ArgMatches) -> Result<Self, LaunchError> {
        Self::from_args_with(args, None).map(Self::with_library)
    }

    /// The launch `args` ask for. Settings and the library come from the
    /// command line when it names them, and otherwise from `profile`.
    pub fn from_args_with(
        args: &clap::ArgMatches,
        profile: Option<&Profile>,
    ) -> Result<Self, LaunchError> {
        let settings_path = args
            .get_one::<PathBuf>("settings")
            .cloned()
            .or_else(|| profile.map(|profile| profile.settings_path()));
        let settings = match &settings_path {
            Some(path) => load_settings(path).map_err(LaunchError::Settings)?,
            None => NativeSettings::default(),
        };
        let keymap_file = settings_path.as_deref().map(KeymapFile::beside);
        let keymap = match &keymap_file {
            Some(file) => load_keymap(file).map_err(LaunchError::Keymap)?,
            None => Overrides::default(),
        };
        let mut book = OpenOptions::from_args(args);
        let mut settings = settings;
        book.zip.nested = settings.nested_archive.effective_limits();
        // `--hide-page-loading` is a session choice, like `--theme`: it is not
        // saved, and the settings window replaces it.
        if !book.reader.show_loading {
            settings.loading_page_visible = false;
        }
        Ok(Self {
            book,
            still: reader_policy(args),
            theme: theme_source(args).unwrap_or_else(|| settings.theme.into()),
            settings,
            settings_path,
            keymap,
            keymap_path: keymap_file.map(|file| file.path().to_path_buf()),
            library_path: args.get_one::<PathBuf>("library").cloned(),
            library: None,
            thumbnails: None,
            platform: Platform {
                profile: profile.cloned(),
                ..Platform::default()
            },
            plugins: AppPlugins::discover(
                profile.map(PluginPaths::of).as_ref(),
                &crate::plugins::command_line_dirs(args),
            ),
        })
    }

    /// Starts the plugins the user approved. Like [`Self::with_library`], it
    /// waits until the launch is the program that will run: a launch that
    /// hands its books to another, or is refused, runs no plugin.
    #[must_use]
    pub fn with_plugins(self) -> Self {
        self.with_plugins_from(AppPlugins::start)
    }

    /// [`Self::with_plugins`], with `start` starting them.
    pub(crate) fn with_plugins_from(
        mut self,
        start: impl FnOnce(AppPlugins) -> AppPlugins,
    ) -> Self {
        self.plugins = start(self.plugins);
        self
    }

    /// Shows the banner of the plugins that run once Wasm plugins held for
    /// the confined worker start, or the reader gives up on it, in every
    /// reader window already open. Windows opened later read it themselves.
    fn bind_plugin_banner(&self, cx: &mut App) {
        let Some(settled) = self.plugins.settled() else {
            return;
        };
        let plugins = self.plugins.clone();
        cx.spawn(async move |cx| {
            // Closing is the signal.
            let _ = settled.recv().await;
            let banner = plugins.current().banner();
            cx.update(|cx| {
                for window in cx.windows() {
                    if let Some(reader) = ReaderWindow::from_window(window, cx) {
                        let _ = reader.update(cx, |reader, _, cx| {
                            reader.set_plugin_banner(banner.clone(), cx);
                        });
                    }
                }
            });
        })
        .detach();
    }

    /// Fetches the plugin index in the background when an interval the
    /// user opted into says it is due, and returns the thread that does.
    /// Call it after [`Self::with_plugins`], which records whether a fetch
    /// is due; before, it fetches nothing.
    pub fn refresh_plugin_index(&self) -> Option<std::thread::JoinHandle<Result<(), String>>> {
        self.plugins
            .refresh_index_if_due(&crate::plugins::Catalog::official())
    }

    /// The still-image providers this launch's registries get: the plugins
    /// running now, which stay the same for every page they decode.
    pub(super) fn still_providers(&self) -> StillProviders {
        StillProviders {
            svg: self.settings.image_svg.is_enabled,
            plugins: self.plugins.current(),
        }
    }

    /// Opens the library that remembers reading. It waits until the launch is
    /// the program that will run: a launch that hands its books to another, or
    /// is refused, must not open the running program's database.
    #[must_use]
    pub fn with_library(mut self) -> Self {
        self.library = library_path(self.library_path.as_deref(), self.profile())
            .and_then(|path| remember::Library::open(&path, self.settings.history.is_save_history));
        self.thumbnails = self.profile().and_then(|profile| {
            crate::thumbnails::open_cache(&profile.thumbnail_directory(), self.book.decode)
        });
        self
    }

    /// The profile this launch reads and writes, if it has one.
    pub fn profile(&self) -> Option<&Profile> {
        self.platform.profile.as_ref()
    }

    /// The library that remembers reading, if one was given.
    #[cfg(test)]
    pub fn library(&self) -> Option<remember::Library> {
        self.library.clone()
    }

    pub fn supports(&self, path: &Path) -> bool {
        path.is_dir()
            || self.is_archive(path)
            || self.plugins.current().lists(path)
            || is_page(
                &stills_with(self.still.clone(), &self.still_providers()),
                path,
            )
    }

    /// Whether `path` opens as a PDF document book.
    fn is_pdf(&self, path: &Path) -> bool {
        !path.is_dir() && self.settings.pdf.matches(path)
    }

    /// Whether `path` opens as an archive or paged-document book.
    fn is_archive(&self, path: &Path) -> bool {
        self.book.zip.matches(path) || crate::archive::is_worker_archive(path) || self.is_pdf(path)
    }

    /// Binds the open shortcuts and shares the settings with every window,
    /// saving edits when a settings file was given. Open windows' plugin
    /// banners follow Wasm plugins that start late.
    pub fn bind_open(&self, cx: &mut App) {
        self.bind_plugin_banner(cx);
        let model = SettingsModel::install(self.settings.clone(), self.settings_path.clone(), cx);
        #[cfg(target_os = "linux")]
        if let Some(profile) = self.profile() {
            crate::scripts::install(profile, cx);
        }
        let shortcuts =
            ShortcutEditor::new(&self.keymap).expect("a loaded keymap builds its keymap");
        model.update(cx, |model, cx| {
            model.use_keymap(shortcuts, self.keymap_path.clone(), cx);
        });
        if let Some(library) = self.library.clone() {
            cx.subscribe(&model, {
                let library = library.clone();
                move |model, SettingEdited(setting), cx| {
                    if setting.path == "History.IsSaveHistory" {
                        library.set_save_history(model.read(cx).settings().history.is_save_history);
                    }
                }
            })
            .detach();
            // Reading memory waits out a pause before it is written, so the
            // app flushes it as it quits.
            cx.on_app_quit(move |_| {
                library.flush();
                async {}
            })
            .detach();
        }
        // The book and bookmark commands run from the reader's keymap, where
        // the shortcut editor sets their keys. Only choosing a folder has no
        // command to bind.
        cx.bind_keys([KeyBinding::new(OPEN_FOLDER_KEY, OpenBookFolder, None)]);
        let folders = self.clone();
        cx.on_action(move |_: &OpenBookFolder, cx| folders.prompt(true, cx));
        // The reader runs these commands through the same host as its palette.
        lt_ui::reader::install_command_host(palette::PaletteCommands(self.clone()), cx);
        if self.library.is_some() {
            lt_ui::reader::install_history_host(history::RecentBooks(self.clone()), cx);
            lt_ui::reader::install_quick_open_host(quick_open::LibraryItems(self.clone()), cx);
        }
    }

    /// The registry decides from how opening the window's book has gone, and
    /// the library is changed before this returns. A deferred change could
    /// run out of order with the next one, or after the app has flushed the
    /// library on quitting. Toggling is a rare action, and one commit is short.
    fn bookmark_book(&self, mode: ToggleMode, window: ReaderWindow, cx: &mut App) {
        let status = ActiveBooks::status(window.window_id(), cx);
        match bookmark::run(self.library.as_ref(), status.as_ref(), mode) {
            bookmark::Outcome::Done { .. }
            | bookmark::Outcome::Refused(DisabledReason::NoBook | DisabledReason::Loading) => {}
            bookmark::Outcome::Refused(reason) => {
                eprintln!("Cannot bookmark this book — {reason:?}");
            }
            bookmark::Outcome::Failed(error) => eprintln!("{error}"),
        }
    }

    /// `playlist.page.toggle` with `mode` on the page `window` shows.
    fn toggle_playlist_page(&self, mode: ToggleMode, window: ReaderWindow, cx: &mut App) {
        let Some(playlist) = ActiveBooks::playlist(window.window_id(), cx) else {
            return;
        };
        let Ok(current) = window.read(cx).map(ReaderView::playlist_page) else {
            return;
        };
        match playlist.toggle(current, mode) {
            crate::playlist::Outcome::Done(_) => {
                let _ = window.update(cx, |_, _, cx| cx.notify());
            }
            crate::playlist::Outcome::Refused(DisabledReason::Loading) => {}
            crate::playlist::Outcome::Refused(reason) => {
                eprintln!("Cannot change the playlist now — {reason:?}");
            }
            crate::playlist::Outcome::Failed(error) => eprintln!("{error}"),
        }
    }

    /// Asks the active reader window for folders to open.
    fn prompt(&self, directory: bool, cx: &mut App) {
        if let Some(window) = ReaderWindow::active(cx) {
            self.prompt_for(directory, window, cx);
        }
    }

    /// `book.open` without a path for `window`: asks for books, and opens
    /// what is chosen as a request of the picker's own. The first book
    /// replaces the window that asked, and each other book opens in a window
    /// of its own.
    fn prompt_for(&self, directory: bool, window: ReaderWindow, cx: &mut App) {
        let status = ActiveBooks::status(window.window_id(), cx);
        if let Err(reason) = flow::gate(CommandId::OpenBook, status.as_ref(), false) {
            eprintln!("Cannot open a book — {reason:?}");
            return;
        }
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: !directory,
            directories: directory,
            multiple: true,
            prompt: None,
        });
        let launch = self.clone();
        cx.spawn(async move |cx| match picked.await {
            Ok(Ok(Some(paths))) => {
                let queue = ActivationQueue::from_paths(paths, Path::new(""));
                let request = OpenRequest::new(OpenSource::Picker, queue, false);
                let opened = cx.update(|cx| {
                    launch.open_request(&request, Target::Window(window.window_id()), cx)
                });
                if let Err(error) = opened {
                    eprintln!("Could not open the reader window — {error}");
                }
            }
            Ok(Err(error)) => eprintln!("Could not choose a book — {error}"),
            Ok(Ok(None)) | Err(_) => {}
        })
        .detach();
    }

    /// Lists the open book's parent directory off the main thread, asks the
    /// registry whether `id` can run against that listing and, if it can,
    /// replaces the window's book as the picker does, so the book opens with
    /// its remembered page and settings and the one it leaves is saved.
    fn open_adjacent(&self, id: CommandId, window: ReaderWindow, cx: &mut App) {
        let Some((active, ticket)) = ActiveBooks::begin_move(window.window_id(), cx) else {
            return;
        };
        let launch = self.clone().edited(cx);
        let target = cx
            .background_executor()
            .spawn(launch.clone().adjacent_target(active.clone(), id));
        cx.spawn(async move |cx| {
            let target = target.await;
            // The latest move wins, and a book opened meanwhile ends them all.
            if !cx.update(|cx| ActiveBooks::is_current(window.window_id(), ticket, cx)) {
                return;
            }
            match target {
                Ok(target) => {
                    if let Err(error) = launch.replace(target, window, cx) {
                        eprintln!("Could not open the reader window — {error}");
                    }
                }
                Err(DisabledReason::NoAdjacentBook | DisabledReason::NoParent) => {}
                // The folder still needs a grant, even if it can be listed.
                Err(DisabledReason::FolderGrantDenied) => {
                    launch
                        .grant_then_move(active, id, (window, ticket), cx)
                        .await;
                }
                Err(reason) => eprintln!("Cannot open another book — {reason:?}"),
            }
        })
        .detach();
    }

    async fn adjacent_target(
        self,
        active: PathBuf,
        id: CommandId,
    ) -> Result<PathBuf, DisabledReason> {
        let sandbox = self.platform.sandbox;
        let neighbours = Neighbours::new(self.listing(active.clone()).await, sandbox);
        let target = neighbours.target(id)?;
        if id == CommandId::ParentBook
            && sandbox == Sandbox::Flatpak
            && self.is_loose_picture(&active)
            && !self.can_open_picture_folder(target)
        {
            return Err(DisabledReason::FolderGrantDenied);
        }
        Ok(target.to_owned())
    }

    /// The books around `active`, in the order the commands use.
    pub(crate) async fn listing(&self, active: PathBuf) -> Result<AdjacentBooks, AdjacentError> {
        let stills = stills_with(self.still.clone(), &self.still_providers());
        AdjacentBooks::scan(
            &active,
            &FolderOptions::default().exclusions,
            AdjacentLimits::default(),
            |path| self.is_archive(path),
            |path| is_page(&stills, path),
        )
    }

    /// Replaces the book `handle` shows with the book at `path`.
    fn replace(
        self,
        path: PathBuf,
        handle: ReaderWindow,
        cx: &mut impl AppContext,
    ) -> gpui_kit::Result<()> {
        self.replace_with(Opening::book(path), handle, cx)
    }

    /// Replaces the book `handle` shows with `opening`, which may be an error
    /// or an empty window. The outgoing book is saved and keeps its settings
    /// and view, so a book that fails to open leaves a window that works.
    fn replace_with(
        self,
        opening: Opening,
        handle: ReaderWindow,
        cx: &mut impl AppContext,
    ) -> gpui_kit::Result<()> {
        self.replace_prepared(opening, None, handle, cx)
    }

    fn replace_prepared(
        mut self,
        opening: Opening,
        prepared: Option<Prepared>,
        handle: ReaderWindow,
        cx: &mut impl AppContext,
    ) -> gpui_kit::Result<()> {
        handle.update(cx, |reader, window, cx| {
            if let Some(base_scale) = reader.commit_active_drag(window, cx) {
                ActiveBooks::set_base_scale(window.window_handle().window_id(), base_scale, cx);
            }
            let (book, previous) = reader.release_book(window, cx);
            self.settings.current_book = book;
            self.theme = reader.theme_source();
            let theme_file = reader.theme_file().map(Path::to_path_buf);
            handle.replace_view(window, cx, |window, cx| {
                let mut next = self.reader_with(opening, prepared, window, cx);
                next.inherit_book_transform(previous);
                if let Some(file) = theme_file {
                    next.attach_theme_file(file, cx);
                }
                next
            });
        })
    }

    fn options(&self) -> ReaderOptions {
        ReaderOptions {
            book: self.settings.settings_for_open(None, false),
            transforms: self.settings.view_transforms,
            background: self.settings.background,
            canvas: self.settings.canvas.clone(),
            look: self.settings.look.clone(),
            page_end_action: self.settings.page_end_action,
            show_loading: self.settings.loading_page_visible,
            loading_style: self.settings.loading_style,
            film_strip: self.settings.film_strip,
            slider: self.settings.slider,
            loupe: self.settings.loupe_config(),
            strip: self.settings.strip,
            scroll_overlap_cue: self.settings.scroll_overlap_cue,
            slide_show: self.settings.slide_show,
            image_standard: self.settings.image_standard,
            input: InputRouter::new(
                InputSettings {
                    preset: self.keymap.base,
                    ..*self.book.reader.input.settings()
                },
                &self.keymap,
            )
            .expect("a loaded keymap builds its keymap"),
            ..self.book.reader.clone()
        }
    }

    /// The settings as edited since launch, keeping this window's current
    /// book values for Continue.
    pub(crate) fn edited(mut self, cx: &App) -> Self {
        if let Some(model) = SettingsModel::global(cx) {
            let current = self.settings.current_book.clone();
            self.settings = model.read(cx).settings().clone();
            self.settings.current_book = current;
            self.keymap = model.read(cx).shortcuts().overrides().clone();
        }
        self
    }

    /// The reader for `opening`: a book, or the reason there is none.
    pub fn reader_for(
        self,
        opening: Opening,
        window: &mut Window,
        cx: &mut Context<ReaderView>,
    ) -> ReaderView {
        self.reader_with(opening, None, window, cx)
    }

    fn reader_with(
        self,
        opening: Opening,
        prepared: Option<Prepared>,
        window: &mut Window,
        cx: &mut Context<ReaderView>,
    ) -> ReaderView {
        let Opening {
            path,
            start: reload,
            focus,
            refusal,
        } = opening;
        let id = window.window_handle().window_id();
        flow::select(id, cx);
        cx.observe_window_activation(window, move |_, window, cx| {
            if window.is_window_active() {
                flow::select(window.window_handle().window_id(), cx);
            }
        })
        .detach();
        let dropped = self.clone();
        // A drop opens in the window it landed on. The window is mid-update
        // here, so the request waits for it to finish.
        cx.subscribe_self(move |_, PathsDropped(paths), cx| {
            let queue = ActivationQueue::from_paths(paths.iter().cloned(), Path::new(""));
            let request = OpenRequest::new(OpenSource::Drop, queue, false);
            let launch = dropped.clone();
            cx.defer(move |cx| {
                if let Err(error) = launch.open_request(&request, Target::Window(id), cx) {
                    eprintln!("Could not open the reader window — {error}");
                }
            });
        })
        .detach();
        let prepared_language = prepared.as_ref().map(|_| self.filename_language(reload));
        let this = self.edited(cx);
        let filename_language = prepared_language.unwrap_or_else(|| this.filename_language(reload));
        let (progress, position) = ActiveBooks::record(id, &path, filename_language, cx);
        let playlist = this.library.clone().map(crate::playlist::BookPlaylist::new);
        ActiveBooks::set_playlist(id, playlist.clone(), cx);
        let theme = this.theme.clone();
        let banner = this.plugins.current().banner();
        let options = this.options();
        let journal = this.library.as_ref().map(remember::Library::handle);
        if let Some(journal) = journal.clone() {
            cx.subscribe_self(move |_, SpreadShiftChanged(shifted), cx| {
                if let Some(Status::Open(root)) = ActiveBooks::status(id, cx)
                    && let Err(error) = journal.set_spread_shift(root, Some(*shifted))
                {
                    eprintln!("Could not save spread.shift — {error}");
                }
            })
            .detach();
        }
        // A base scale a drag settled on is recorded as it is, in this update,
        // so a book opened next recalls it even if the loader has yet to hear.
        let reports = journal.clone().map(remember::BookJournal::new);
        ActiveBooks::set_journal(id, reports.clone(), cx);
        if let Some(reports) = reports.clone() {
            cx.subscribe_self(move |_, BaseScaleChanged(base_scale), _| {
                reports.set_base_scale(*base_scale);
            })
            .detach();
        }
        let window_title = if path.as_os_str().is_empty() {
            "Leafturn".to_owned()
        } else {
            title(&path)
        };
        let mut reader = ReaderView::with_scheduled_preview_loader(
            window_title,
            options,
            this.book.decode,
            move || {
                let opened = match refusal {
                    Some(Refusal::Empty) => Err((Status::Empty, flow::EMPTY.to_owned())),
                    Some(Refusal::Failed(message)) => Err((Status::Failed, message)),
                    None => (|| {
                        let Prepared {
                            count,
                            root,
                            folder,
                            mut reader,
                            preview,
                        } = match prepared {
                            Some(prepared) => prepared,
                            None => this.prepare_book(&path, reload, focus.as_deref(), None)?,
                        };
                        reader.journal = reports;
                        reader.position = position;
                        reader.playlist = playlist;
                        Ok((count, root, folder, reader, preview))
                    })()
                    .map_err(|error: String| (Status::Failed, error)),
                };
                // The window's commands act on a book only once it is open.
                let mut report = progress
                    .lock()
                    .expect("status lock is never held across a panic");
                match opened {
                    Ok((count, root, folder, book, preview)) => {
                        report.status = Status::Open(root);
                        report.folder = folder;
                        Ok((count, book, preview))
                    }
                    Err((outcome, error)) => {
                        report.status = outcome;
                        Err(error)
                    }
                }
            },
            window,
            cx,
        );
        reader.select_theme(theme, window, cx);
        reader.set_plugin_banner(banner, cx);
        #[cfg(target_os = "linux")]
        if let Some(scripts) = lt_ui::reader::scripts::ScriptsModel::global(cx) {
            reader.attach_scripts(scripts, window, cx);
        }
        reader
    }

    fn prepare_book(
        &self,
        path: &Path,
        reload: Option<ReloadPage>,
        focus: Option<&OsStr>,
        locator: Option<&PageLocator>,
    ) -> Result<Prepared, String> {
        self.openable(path).map_err(|error| error.to_string())?;
        let (loaded, folder) = match locator {
            Some(locator) => (self.load_with(path, reload, focus, Some(locator))?, None),
            None => match self.picture_folder(path) {
                Some((folder, loaded)) => (loaded, Some(folder)),
                None => (self.load(path, reload, focus)?, None),
            },
        };
        let Loaded {
            book,
            root,
            opened,
            start,
            pending,
        } = loaded;
        let count = if pending.is_some() {
            NonZeroUsize::MIN
        } else {
            NonZeroUsize::new(book.count()).ok_or("This folder has no supported image pages")?
        };
        let providers = self.still_providers();
        // A PDF's pages are its renderer's alone; asking the still registry
        // would start page workers it never uses.
        let provider = match &book {
            OpenedBook::Standard(_) => still_version_with(&self.still, &providers),
            OpenedBook::Pdf(pdf) => pdf.renderer(),
        };
        let window_title = folder.as_deref().map(title);
        Ok(Prepared {
            count,
            root,
            folder,
            preview: None,
            reader: ReaderBook {
                book,
                policy: self.still.clone(),
                providers,
                provider,
                initial: Some(opened),
                start,
                journal: None,
                position: Default::default(),
                thumbnails: self.thumbnails.clone(),
                title: window_title,
                pending,
                playlist: None,
            },
        })
    }

    /// Opens the book at `path` with the settings the library remembers for
    /// it, and decides its first page: `reload`'s, else the picture `focus`
    /// names, else the one reading memory keeps.
    pub(crate) fn load(
        &self,
        path: &Path,
        reload: Option<ReloadPage>,
        focus: Option<&OsStr>,
    ) -> Result<Loaded, String> {
        self.load_with(path, reload, focus, None)
    }

    fn load_with(
        &self,
        path: &Path,
        reload: Option<ReloadPage>,
        focus: Option<&OsStr>,
        locator: Option<&PageLocator>,
    ) -> Result<Loaded, String> {
        let filename_language = self.filename_language(reload);
        let mut book = if !path.is_dir()
            && !self.book.zip.matches(path)
            && !crate::archive::is_worker_archive(path)
            && self.settings.pdf.matches(path)
        {
            let options = pdf::document_options(
                &self.settings.pdf,
                self.still
                    .maximum_source_size
                    .map(|(w, h)| (w.get(), h.get())),
            );
            OpenedBook::Pdf(Box::new(pdf::PdfBook::open(path, options)?))
        } else {
            let book = open(
                path,
                &self.book,
                stills_with(self.still.clone(), &self.still_providers()),
            )?;
            let book = match filename_language {
                Some(language) => book.with_filename_language(language),
                None => book,
            };
            OpenedBook::Standard(Box::new(book))
        };
        let root = remember::root(&book).ok_or("The book has no first page")?;
        let remembered = self
            .library
            .as_ref()
            .and_then(|library| library.recall(&root));
        let policy = &self.settings.book_policy;
        let mut opened = self
            .settings
            .settings_for_open(remembered.as_ref().map(|memory| &memory.setting), false);
        if matches!(
            policy.single_first_page,
            lt_core::book_setting::SelectMode::RestoreOrDefault
                | lt_core::book_setting::SelectMode::RestoreOrDefaultReset
                | lt_core::book_setting::SelectMode::RestoreOrContinue
        ) && let Some(shifted) = self
            .library
            .as_ref()
            .and_then(|library| library.spread_shift(&root))
        {
            opened.single_first_page = shifted;
        }
        let (start, pending) = match (locator, reload, focus) {
            (Some(locator), _, _) => {
                remember::settle(&mut book, &opened)?;
                let handle = match book.resolve(locator) {
                    Resolution::Exact(handle) | Resolution::Recovered(handle) => handle,
                    _ => return Err("The saved playlist page could not be located".into()),
                };
                let index = book
                    .order()
                    .ordinal(handle)
                    .ok_or("The saved playlist page is outside the current listing")?;
                (Some(StartPage { index, half: None }), None)
            }
            (None, Some(reload), _) => {
                // The page was counted in the order of a completed, sorted
                // listing.
                opened.sort_mode = reload.sort_mode;
                remember::settle(&mut book, &opened)?;
                let mut start = reload.start;
                if book.count() > 0 {
                    start.index = start.index.min(book.count() - 1);
                }
                (Some(start), None)
            }
            (None, None, Some(name)) => (remember::focus(&mut book, name, &opened)?, None),
            (None, None, None) => {
                match remember::start(&mut book, remembered.as_ref(), policy, &opened)? {
                    remember::StartOutcome::Settled(start) => (start, None),
                    remember::StartOutcome::Provisional(pending) => (
                        Some(StartPage {
                            index: 0,
                            half: pending.half,
                        }),
                        Some(pending),
                    ),
                }
            }
        };
        if start.is_none()
            && filename_language.is_some()
            && opened.sort_mode.reader_mode() == PageSortMode::FileName
        {
            // A partial ZIP index might not hold the first page in this
            // language. Choose the opening page after the whole index sorts.
            remember::settle(&mut book, &opened)?;
        }
        Ok(Loaded {
            book,
            root,
            opened,
            start,
            pending,
        })
    }

    fn is_loose_picture(&self, path: &Path) -> bool {
        !path.is_dir()
            && !self.is_archive(path)
            && is_page(
                &stills_with(self.still.clone(), &self.still_providers()),
                path,
            )
    }

    fn can_open_picture_folder(&self, folder: &Path) -> bool {
        self.platform
            .grants
            .lock()
            .expect("the grants are never held across a panic")
            .opens_folder(self.platform.sandbox, &FileSystem, folder)
    }

    fn filename_language(&self, reload: Option<ReloadPage>) -> Option<Language> {
        reload.map_or_else(
            || {
                self.settings
                    .localized_filename_sort
                    .then_some(self.settings.language)
            },
            |page| page.filename_language,
        )
    }

    /// The folder that holds the picture or video at `path`, opened on it, as
    /// NeeView's `BookAddress` takes a page's folder as the book and the page
    /// as its entry. `None` for any other path, for a folder the sandbox keeps
    /// closed until the user grants it, and for a folder that cannot be opened
    /// or does not list the page: the page then opens alone.
    fn picture_folder(&self, path: &Path) -> Option<(PathBuf, Loaded)> {
        if !self.is_loose_picture(path) {
            return None;
        }
        let folder = path.parent()?;
        if !self.can_open_picture_folder(folder) {
            return None;
        }
        let opened = (|| {
            // The folder lists the picture by its name on disk: its case, its
            // long name, and the picture a link beside it leads to.
            let picture = path.canonicalize().map_err(|error| error.to_string())?;
            let root = folder.canonicalize().map_err(|error| error.to_string())?;
            let name = picture
                .file_name()
                .filter(|_| picture.parent() == Some(root.as_path()))
                .ok_or_else(|| "it leads to a picture in another folder".to_owned())?;
            // A reload position belonged to the picture alone, so the
            // folder opens on the picture.
            let loaded = self.load(folder, None, Some(name))?;
            if loaded.start.is_none() {
                return Err("its folder does not list it".to_owned());
            }
            Ok(loaded)
        })();
        match opened {
            // A folder spelled with `..` at its end has no name to show and
            // no parent to step to, so the window takes the folder's own path.
            Ok(loaded) if folder.file_name().is_none() => Some((loaded.root.clone(), loaded)),
            Ok(loaded) => Some((folder.to_path_buf(), loaded)),
            Err(error) => {
                eprintln!("Opening {} on its own — {error}", path.display());
                None
            }
        }
    }

    /// Whether `path` can be opened as a book, and if not, why. Reading its
    /// metadata tells a missing file from one the system refuses.
    fn openable(&self, path: &Path) -> Result<(), OpenError> {
        std::fs::metadata(path).map_err(|error| OpenError::from_io(path, &error))?;
        if self.supports(path) {
            Ok(())
        } else {
            Err(OpenError::Unsupported {
                path: path.to_path_buf(),
            })
        }
    }
}

/// The library the command line names, or else the profile's, whose
/// directory is made first because opening a database does not make one.
fn library_path(named: Option<&Path>, profile: Option<&Profile>) -> Option<PathBuf> {
    if let Some(path) = named {
        return Some(path.to_path_buf());
    }
    let path = profile?.library_path();
    if let Some(directory) = path.parent()
        && let Err(error) = std::fs::create_dir_all(directory)
    {
        eprintln!(
            "Could not create {} — {error}. Reading position will not be saved.",
            directory.display()
        );
        return None;
    }
    Some(path)
}

fn load_keymap(file: &KeymapFile) -> Result<Overrides, KeymapLoadError> {
    let loaded = file.load()?;
    if let KeymapLoad::Recovered {
        primary_error: Some(error),
        ..
    } = &loaded
    {
        eprintln!("{error}. Using the previous keymap copy.");
    }
    Ok(loaded.overrides().clone())
}

fn load_settings(path: &Path) -> Result<NativeSettings, LoadError> {
    let loaded = SettingsFile::new(path).load()?;
    if let LoadOutcome::Recovered {
        primary_error: Some(error),
        ..
    } = &loaded
    {
        eprintln!("{error}. Using the previous settings copy.");
    }
    Ok(loaded.settings().clone())
}

pub(super) fn title(path: &Path) -> String {
    let name = path
        .file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy();
    format!("Leafturn — {}", name.replace(char::is_control, "�"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use lt_core::{
        book_setting::{AutoRotate, PageMode, SelectMode},
        reading::PageEndAction,
        view_transform::TransformCenter,
    };

    #[test]
    fn filename_language_is_used_for_open_focus_and_retained_on_reload() {
        let directory = tempfile::tempdir().unwrap();
        let settings = directory.path().join("settings.toml");
        let mut preferences = NativeSettings::default();
        preferences.default_book.sort_mode = PageSortMode::FileName;
        preferences.book_policy.sort_mode = SelectMode::Default;
        preferences.language = Language::SimplifiedChinese;
        preferences.localized_filename_sort = true;
        SettingsFile::new(settings.clone())
            .save(&preferences)
            .unwrap();
        let args = crate::arguments()
            .try_get_matches_from([
                "lt-app".as_ref(),
                "--settings".as_ref(),
                settings.as_os_str(),
            ])
            .unwrap();
        let mut launch = ReaderLaunch::from_args(&args).unwrap();
        let folder = directory.path().join("book");
        std::fs::create_dir(&folder).unwrap();
        for name in ["阿 10.png", "阿 2.png", "中.png"] {
            std::fs::write(folder.join(name), b"synthetic page name").unwrap();
        }
        let page = OsStr::new("中.png");
        let focused = launch.load(&folder, None, Some(page)).unwrap();
        assert_eq!(focused.start.unwrap().index, 2);

        let reload = ReloadPage {
            start: focused.start.unwrap(),
            sort_mode: PageSortMode::FileName,
            filename_language: launch.filename_language(None),
        };
        launch.settings.language = Language::TraditionalChinese;
        let reloaded = launch.load(&folder, Some(reload), None).unwrap();
        let index = reloaded.start.unwrap().index;
        let handle = reloaded.book.order().request(index).unwrap().handle();
        assert_eq!(reloaded.book.label(handle).as_deref(), Some("中.png"));
        assert_eq!(
            launch
                .load(&folder, None, Some(page))
                .unwrap()
                .start
                .unwrap()
                .index,
            0
        );
    }

    #[test]
    fn localized_filename_order_starts_at_the_first_page_beyond_the_zip_prefix() {
        use lt_provider_zip::builder::{MemberSpec, Zip64, ZipBuilder};
        use std::io::Cursor;

        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("book.cbz");
        let mut zip = ZipBuilder::new(Cursor::new(Vec::new()));
        let page = |name: &'static str| MemberSpec {
            utf8_flag: true,
            ..MemberSpec::stored(name.as_bytes())
        };
        zip.add(page("中.png"), b"first listed").unwrap();
        for index in 0..100 {
            let name = format!("metadata/{index}.txt");
            zip.add(MemberSpec::stored(name.as_bytes()), b"").unwrap();
        }
        zip.add(page("阿 2.png"), b"first in pinyin order").unwrap();
        std::fs::write(&path, zip.finish(b"", Zip64::Auto).unwrap().into_inner()).unwrap();

        let mut launch = ReaderLaunch::default();
        launch.settings.language = Language::SimplifiedChinese;
        launch.settings.default_book.sort_mode = PageSortMode::FileName;
        launch.settings.book_policy.sort_mode = SelectMode::Default;
        let compatibility = launch.load(&path, None, None).unwrap();
        assert_eq!(compatibility.book.count(), 1);

        launch.settings.localized_filename_sort = true;
        let localized = launch.load(&path, None, None).unwrap();
        assert!(localized.start.is_none());
        assert_eq!(localized.book.count(), 2);
        let first = localized.book.order().request(0).unwrap().handle();
        assert_eq!(localized.book.label(first).as_deref(), Some("阿 2.png"));
    }

    #[test]
    fn command_line_settings_supply_book_rotation_and_view_preferences() {
        let directory = tempfile::tempdir().unwrap();
        let settings = directory.path().join("settings.toml");
        let args = super::super::arguments()
            .try_get_matches_from([
                "lt-app".as_ref(),
                "--settings".as_ref(),
                settings.as_os_str(),
                "--low-memory".as_ref(),
                "--hide-page-loading".as_ref(),
                "book.cbz".as_ref(),
            ])
            .unwrap();
        std::fs::write(&settings, "schema_version = 3").unwrap();
        assert!(ReaderLaunch::from_args(&args).is_err());
        std::fs::write(
            &settings,
            r#"
schema_version = 1
[BookSetting]
default_source = "neeview-46.3-book-setting-config"
AutoRotate = "ForcedLeft"
[View]
default_source = "neeview-46.3-view-config"
RotateCenter = "Cursor"
IsKeepAngle = true
IsKeepAngleBooks = true
[Book]
default_source = "neeview-46.3-book-config"
PageEndAction = "Loop"
"#,
        )
        .unwrap();
        let launch = ReaderLaunch::from_args(&args).unwrap();
        assert_eq!(launch.options().book.auto_rotate, AutoRotate::ForcedLeft);
        assert!(!launch.options().show_loading);
        assert_eq!(launch.options().page_end_action, PageEndAction::Loop);
        assert_eq!(launch.book.decode, lt_sched::still::Limits::low_memory());
        let view = launch.options().transforms;
        assert_eq!(view.rotate_center, TransformCenter::Cursor);
        assert!(view.keep_angle && view.keep_angle_books);

        std::fs::copy(&settings, directory.path().join("settings.toml.previous")).unwrap();
        std::fs::write(&settings, "schema_version = 3").unwrap();
        let recovered = ReaderLaunch::from_args(&args).unwrap();
        assert_eq!(recovered.options().book.auto_rotate, AutoRotate::ForcedLeft);
        assert_eq!(recovered.options().transforms, view);
    }

    #[test]
    fn the_loading_placeholder_comes_from_the_file_and_the_flag_hides_it_for_a_session() {
        use lt_core::notice::ShowMessageStyle;

        let directory = tempfile::tempdir().unwrap();
        let settings = directory.path().join("settings.toml");
        let launch_with = |file: &str, flags: &[&str]| {
            std::fs::write(&settings, format!("schema_version = 1\n{file}")).unwrap();
            let args = super::super::arguments()
                .try_get_matches_from(
                    [
                        "lt-app",
                        "--settings",
                        settings.to_str().unwrap(),
                        "book.cbz",
                    ]
                    .into_iter()
                    .chain(flags.iter().copied()),
                )
                .unwrap();
            ReaderLaunch::from_args(&args).unwrap()
        };
        let options = |launch: &ReaderLaunch| {
            let options = launch.options();
            (options.show_loading, options.loading_style)
        };
        // NeeView's defaults without a file entry.
        let launch = launch_with("", &[]);
        assert_eq!(options(&launch), (true, ShowMessageStyle::Normal));
        // The file's values.
        let launch = launch_with(
            "[Performance]\ndefault_source = \"neeview-46.3-performance-config\"\n\
             IsLoadingPageVisible = false\n\
             [Notice]\ndefault_source = \"neeview-46.3-notice-config\"\n\
             NowLoadingShowMessageStyle = \"TinyIconOnly\"\n",
            &[],
        );
        assert_eq!(options(&launch), (false, ShowMessageStyle::TinyIconOnly));
        // The flag hides it for the session, and leaves the style alone.
        let launch = launch_with("", &["--hide-page-loading"]);
        assert_eq!(options(&launch), (false, ShowMessageStyle::Normal));
        assert!(!launch.settings.loading_page_visible);
    }

    #[test]
    fn theme_choices_are_saved_and_survive_a_restart_and_a_new_book() {
        let directory = tempfile::tempdir().unwrap();
        let settings = directory.path().join("settings.toml");
        std::fs::write(
            &settings,
            "schema_version = 1\n[BookSetting]\ndefault_source = \"neeview-46.3-book-setting-config\"\nAutoRotate = \"ForcedLeft\"\n",
        )
        .unwrap();
        let launch_with = |options: &[&str]| {
            let args = super::super::arguments()
                .try_get_matches_from(
                    [
                        "lt-app",
                        "--settings",
                        settings.to_str().unwrap(),
                        "book.cbz",
                    ]
                    .into_iter()
                    .chain(options.iter().copied()),
                )
                .unwrap();
            ReaderLaunch::from_args(&args).unwrap()
        };
        let launch = launch_with(&[]);
        assert_eq!(launch.theme, ThemeSource::Dark);

        let source =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/kill-test/sample.cbz");
        let mut app = gpui_kit::TestAppContext::single();
        let window = app.update(|cx| {
            launch.bind_open(cx);
            super::super::open_window(source.clone(), launch.clone(), cx).unwrap()
        });
        app.run_until_parked();
        app.update_window(window.into(), |_, window, cx| {
            window.activate_window();
            window.draw(cx).clear(cx);
        })
        .unwrap();
        app.simulate_keystrokes(window.into(), "t");
        app.run_until_parked();
        let saved = SettingsFile::new(&settings).load().unwrap();
        assert!(matches!(saved, LoadOutcome::Primary(_)));
        assert_eq!(saved.settings().theme, lt_ui::reader::ThemeType::System);
        assert_eq!(
            saved.settings().current_book.auto_rotate,
            AutoRotate::ForcedLeft
        );

        // A replacement book keeps the window's current theme.
        app.update(|cx| launch.clone().replace(source.clone(), window, cx))
            .unwrap();
        app.run_until_parked();
        app.update(|cx| {
            assert_eq!(window.read(cx).unwrap().theme_source(), ThemeSource::System);
        });

        assert_eq!(launch_with(&[]).theme, ThemeSource::System);

        assert_eq!(launch_with(&["--theme", "light"]).theme, ThemeSource::Light);
        assert_eq!(launch_with(&["--safe-theme"]).theme, ThemeSource::Safe);
    }

    #[test]
    fn settings_edits_reach_the_next_book_and_the_file() {
        use lt_settings::native::catalog::{self, SettingValue};
        use lt_ui::reader::BackgroundMode;

        let directory = tempfile::tempdir().unwrap();
        let settings = directory.path().join("settings.toml");
        let args = super::super::arguments()
            .try_get_matches_from([
                "lt-app".as_ref(),
                "--settings".as_ref(),
                settings.as_os_str(),
                "book.cbz".as_ref(),
            ])
            .unwrap();
        let mut launch = ReaderLaunch::from_args(&args).unwrap();
        launch.settings.current_book.auto_rotate = AutoRotate::ForcedLeft;
        let app = gpui_kit::TestAppContext::single();
        app.update(|cx| {
            launch.bind_open(cx);
            let model = SettingsModel::global(cx).unwrap();
            assert_eq!(model.read(cx).file(), Some(settings.as_path()));
            model.update(cx, |model, cx| {
                for (path, value) in [
                    ("BookSettingDefault.PageMode", "WidePage"),
                    ("BookSettingPolicy.PageMode", "Default"),
                    ("View.RotateCenter", "Cursor"),
                    ("Background.BackgroundType", "White"),
                ] {
                    let setting = catalog::find(path).unwrap();
                    model
                        .edit(setting, SettingValue::Text(value.into()), cx)
                        .unwrap();
                }
            });
            // Before any edit is read, the launch keeps its own values.
            assert_eq!(launch.options().book.page_mode, PageMode::SinglePage);
            let options = launch.clone().edited(cx).options();
            assert_eq!(options.book.page_mode, PageMode::WidePage);
            assert_eq!(options.transforms.rotate_center, TransformCenter::Cursor);
            assert_eq!(options.background, BackgroundMode::White);
            // Continue still reads this window's current book.
            assert_eq!(options.book.auto_rotate, AutoRotate::ForcedLeft);
        });
        app.run_until_parked();
        let saved = SettingsFile::new(&settings).load().unwrap();
        assert_eq!(saved.settings().default_book.page_mode, PageMode::WidePage);
        assert_eq!(saved.settings().background, BackgroundMode::White);
        // The file never held the window's current book values.
        assert_eq!(saved.settings().current_book.auto_rotate, AutoRotate::None);
        // Quit as the app does, so the writer finishes before the test ends.
        app.update(|cx| cx.shutdown());
    }

    #[test]
    fn hiding_the_page_slider_is_saved_and_a_new_window_starts_hidden() {
        use lt_command::Argument;

        let directory = tempfile::tempdir().unwrap();
        let settings = directory.path().join("settings.toml");
        let args = super::super::arguments()
            .try_get_matches_from([
                "lt-app".as_ref(),
                "--settings".as_ref(),
                settings.as_os_str(),
                "book.cbz".as_ref(),
            ])
            .unwrap();
        let launch = ReaderLaunch::from_args(&args).unwrap();
        let source =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/kill-test/sample.cbz");
        let mut app = gpui_kit::TestAppContext::single();
        let first = app.update(|cx| {
            launch.bind_open(cx);
            super::super::open_window(source.clone(), launch.clone(), cx).unwrap()
        });
        app.run_until_parked();
        let shown = |app: &mut gpui_kit::TestAppContext, window: ReaderWindow| {
            app.update(|cx| window.read(cx).unwrap().window_state().slider_visible)
        };
        assert!(
            shown(&mut app, first),
            "NeeView shows the slider by default"
        );

        // `panel.page-slider.toggle` runs in the reader.
        let toggle = CommandId::TogglePageSlider
            .spec()
            .invocation(Some(Argument::Toggle(ToggleMode::Toggle)))
            .unwrap();
        app.update_window(first.into(), |_, window, cx| {
            window.activate_window();
            window.draw(cx).clear(cx);
        })
        .unwrap();
        app.update(|cx| {
            first
                .update(cx, |reader, window, cx| {
                    assert!(reader.dispatch_registered(toggle, window, cx));
                })
                .unwrap();
        });
        app.run_until_parked();
        assert!(!shown(&mut app, first));

        // The setting is saved, and nothing else changed in the file.
        let saved = SettingsFile::new(&settings).load().unwrap();
        assert!(!saved.settings().slider.is_enabled);
        assert_eq!(
            saved.settings().slider,
            lt_settings::native::SliderSettings {
                is_enabled: false,
                ..Default::default()
            }
        );

        // A window opened afterwards starts hidden, and so does the next
        // book in a window that was already open.
        let second =
            app.update(|cx| super::super::open_window(source.clone(), launch.clone(), cx).unwrap());
        app.run_until_parked();
        assert!(!shown(&mut app, second));
        app.update(|cx| launch.clone().replace(source.clone(), second, cx))
            .unwrap();
        app.run_until_parked();
        assert!(!shown(&mut app, second));
        // The window that hid it and the new one follow the same setting, so
        // showing it in either shows it in both and saves the default again.
        app.update(|cx| {
            second
                .update(cx, |reader, window, cx| {
                    assert!(reader.dispatch_registered(toggle, window, cx));
                })
                .unwrap();
        });
        app.run_until_parked();
        assert!(shown(&mut app, first) && shown(&mut app, second));
        assert!(
            SettingsFile::new(&settings)
                .load()
                .unwrap()
                .settings()
                .slider
                .is_enabled
        );
        // Quit as the app does, so the writer finishes before the test ends.
        app.update(|cx| cx.shutdown());
    }

    #[test]
    fn the_keymap_beside_the_settings_reaches_readers_and_the_file() {
        use lt_command::{CommandId, InputScheme, PageReadOrder, Preset};
        use lt_input::{Resolution, editor::first_slot};

        let directory = tempfile::tempdir().unwrap();
        let settings = directory.path().join("settings.toml");
        let keymap = directory.path().join("keymap.toml");
        let args = super::super::arguments()
            .try_get_matches_from([
                "lt-app".as_ref(),
                "--settings".as_ref(),
                settings.as_os_str(),
                "book.cbz".as_ref(),
            ])
            .unwrap();
        let runs = |launch: &ReaderLaunch, key: &str| {
            launch
                .options()
                .input
                .keymap()
                .lookup(&key.parse().unwrap())
                .map(|binding| binding.slot.command)
        };
        // No file: the default preset.
        let launch = ReaderLaunch::from_args(&args).unwrap();
        assert_eq!(launch.keymap_path.as_deref(), Some(keymap.as_path()));
        assert_eq!(runs(&launch, "r"), Some(CommandId::RefitView));

        std::fs::write(
            &keymap,
            r#"
schema_version = 1
[Command]
PresetInputScheme = "TypeB"
PresetPageReadOrder = "LeftToRight"
[Shortcuts]
"view.rotate.right" = ["r"]
"view.refit" = []
"#,
        )
        .unwrap();
        let launch = ReaderLaunch::from_args(&args).unwrap();
        let preset = Preset {
            scheme: InputScheme::TypeB,
            order: PageReadOrder::LeftToRight,
        };
        assert_eq!(launch.options().input.settings().preset, preset);
        assert_eq!(runs(&launch, "r"), Some(CommandId::RotateRight));

        // A broken keymap falls back to its previous copy, or stops the launch.
        std::fs::copy(&keymap, directory.path().join("keymap.toml.previous")).unwrap();
        std::fs::write(&keymap, "schema_version = 2").unwrap();
        let recovered = ReaderLaunch::from_args(&args).unwrap();
        assert_eq!(runs(&recovered, "r"), Some(CommandId::RotateRight));
        std::fs::remove_file(directory.path().join("keymap.toml.previous")).unwrap();
        let Err(error) = ReaderLaunch::from_args(&args) else {
            panic!("the launch must fail");
        };
        assert!(matches!(error, LaunchError::Keymap(_)), "{error}");
        assert!(error.to_string().contains("keymap.toml"), "{error}");
        std::fs::write(&settings, "schema_version = 2").unwrap();
        let Err(error) = ReaderLaunch::from_args(&args) else {
            panic!("the launch must fail");
        };
        assert!(matches!(error, LaunchError::Settings(_)), "{error}");
        std::fs::remove_file(&settings).unwrap();
        std::fs::remove_file(&keymap).unwrap();

        // An edit reaches the next reader and is saved beside the settings.
        let launch = ReaderLaunch::from_args(&args).unwrap();
        let app = gpui_kit::TestAppContext::single();
        app.update(|cx| {
            launch.bind_open(cx);
            let model = SettingsModel::global(cx).unwrap();
            assert_eq!(model.read(cx).keymap_file(), Some(keymap.as_path()));
            model.update(cx, |model, cx| {
                model
                    .edit_shortcuts(
                        |editor| {
                            editor.bind(
                                first_slot(CommandId::RotateRight),
                                "Shift+Q".parse().unwrap(),
                                Resolution::Refuse,
                            )
                        },
                        cx,
                    )
                    .unwrap();
            });
            assert_eq!(runs(&launch, "Shift+Q"), None);
            let edited = launch.clone().edited(cx);
            assert_eq!(runs(&edited, "Shift+Q"), Some(CommandId::RotateRight));
        });
        app.run_until_parked();
        let saved = KeymapFile::new(&keymap).load().unwrap();
        assert!(matches!(saved, KeymapLoad::Primary(_)));
        assert!(!saved.overrides().is_empty());
        app.update(|cx| cx.shutdown());
    }

    #[test]
    fn a_replacement_book_keeps_the_theme_file_in_the_toggle() {
        let directory = tempfile::tempdir().unwrap();
        let theme = directory.path().join("reader.json");
        std::fs::copy(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../lt-ui/data/reader-themes.json"),
            &theme,
        )
        .unwrap();
        let args = super::super::arguments()
            .try_get_matches_from([
                "lt-app".as_ref(),
                "--theme-file".as_ref(),
                theme.as_os_str(),
                "book.cbz".as_ref(),
            ])
            .unwrap();
        let launch = ReaderLaunch::from_args(&args).unwrap();
        let source =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/kill-test/sample.cbz");
        let mut app = gpui_kit::TestAppContext::single();
        let window = app.update(|cx| {
            launch.bind_open(cx);
            super::super::open_window(source.clone(), launch.clone(), cx).unwrap()
        });
        app.run_until_parked();
        let press = |app: &mut gpui_kit::TestAppContext, keys| {
            app.update_window(window.into(), |_, window, cx| {
                window.activate_window();
                window.draw(cx).clear(cx);
            })
            .unwrap();
            app.simulate_keystrokes(window.into(), keys);
            app.run_until_parked();
        };
        press(&mut app, "t");
        app.update(|cx| launch.clone().replace(source.clone(), window, cx))
            .unwrap();
        app.run_until_parked();
        app.update(|cx| {
            let reader = window.read(cx).unwrap();
            assert_eq!(reader.theme_source(), ThemeSource::System);
            assert_eq!(reader.theme_file(), Some(theme.as_path()));
        });
        press(&mut app, "t t t");
        app.update(|cx| {
            assert_eq!(
                window.read(cx).unwrap().theme_source(),
                ThemeSource::File(theme.clone())
            );
        });
    }

    #[test]
    fn the_book_picker_reuses_the_window_and_continues_the_page_mode() {
        let mut app = gpui_kit::TestAppContext::single();
        let mut launch = ReaderLaunch::default();
        launch.settings.book_policy.page_mode = SelectMode::Continue;
        app.update(|cx| launch.prompt(false, cx));
        assert!(!app.did_prompt_for_paths());

        let source =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/kill-test/sample.cbz");
        let directory = tempfile::tempdir().unwrap();
        let books = directory.path();
        std::fs::copy(&source, books.join("sample.cbz")).unwrap();
        std::fs::copy(&source, books.join("second.cbz")).unwrap();
        let folder = books.join("folder");
        std::fs::create_dir(&folder).unwrap();
        image::RgbaImage::from_pixel(3, 3, image::Rgba([40, 80, 120, 255]))
            .save(folder.join("folder-canary.png"))
            .unwrap();
        let window = app.update(|cx| {
            launch.bind_open(cx);
            super::super::open_window(books.join("sample.cbz"), launch, cx).unwrap()
        });
        app.run_until_parked();
        app.update_window(window.into(), |_, window, cx| {
            window.activate_window();
            window.draw(cx).clear(cx);
        })
        .unwrap();
        app.simulate_keystrokes(window.into(), "s");
        let first = app.update(|cx| {
            assert_eq!(
                window.read(cx).unwrap().book_setting().page_mode,
                PageMode::WidePage
            );
            window.root(cx).unwrap().entity_id()
        });

        app.dispatch_action(window.into(), OpenBookFolder);
        assert!(app.did_prompt_for_paths());
        app.simulate_path_prompt_response(|options| {
            assert!(options.directories && !options.files && options.multiple);
            None
        });
        app.run_until_parked();
        app.update(|cx| assert_eq!(window.root(cx).unwrap().entity_id(), first));

        let mut visual = gpui_kit::VisualTestContext::from_window(window.into(), &app);
        // A file that is not a book is shown as an error in the window, which
        // goes on working: the next pick opens a book in it.
        for (path, status) in [
            ("bad.txt", Status::Failed),
            (
                "second.cbz",
                Status::Open(books.join("second.cbz").canonicalize().unwrap()),
            ),
        ] {
            app.simulate_keystrokes(window.into(), "ctrl-o");
            assert!(app.did_prompt_for_paths());
            app.simulate_path_prompt_response(|options| {
                assert!(!options.directories && options.files && options.multiple);
                Some(vec![books.join(path)])
            });
            app.run_until_parked();
            app.update(|cx| {
                assert_ne!(window.root(cx).unwrap().entity_id(), first);
                assert_eq!(ActiveBooks::status(window.window_id(), cx), Some(status));
                assert_eq!(
                    window.read(cx).unwrap().book_setting().page_mode,
                    PageMode::WidePage
                );
            });
        }
        let archive_title = visual.window_title().unwrap();
        assert!(archive_title.contains("second.cbz") && archive_title.ends_with(" — page 10.png"));

        let archive_root = app.update(|cx| window.root(cx).unwrap().entity_id());
        app.dispatch_action(window.into(), OpenBookFolder);
        app.simulate_path_prompt_response(|options| {
            assert!(options.directories && !options.files && options.multiple);
            Some(vec![folder])
        });
        app.run_until_parked();
        assert!(
            visual
                .window_title()
                .unwrap()
                .ends_with(" — folder-canary.png")
        );
        app.update(|cx| {
            assert_ne!(window.root(cx).unwrap().entity_id(), archive_root);
            assert_eq!(
                window.read(cx).unwrap().book_setting().page_mode,
                PageMode::WidePage
            );
        });
    }

    /// A series folder with `Vol 1`, `Vol 2` and `Vol 10` archives (which sort
    /// in that order and not `Vol 1`, `Vol 10`, `Vol 2`), an `Extras` folder
    /// that sorts before them and a cover image beside them.
    pub(super) fn series(root: &Path) -> PathBuf {
        let source =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/kill-test/sample.cbz");
        let series = root.join("Series");
        let extras = series.join("Extras");
        std::fs::create_dir_all(&extras).unwrap();
        for name in ["Vol 10.cbz", "Vol 2.cbz", "Vol 1.cbz"] {
            std::fs::copy(&source, series.join(name)).unwrap();
        }
        for page in [extras.join("extra.png"), series.join("cover.png")] {
            image::RgbaImage::from_pixel(3, 3, image::Rgba([40, 80, 120, 255]))
                .save(page)
                .unwrap();
        }
        series
    }

    #[test]
    fn parent_and_sibling_commands_open_through_the_reader_queue() {
        let directory = tempfile::tempdir().unwrap();
        let library = directory.path().join("library.sqlite");
        let series = series(directory.path());
        let args = super::super::arguments()
            .try_get_matches_from([
                "lt-app".as_ref(),
                "--library".as_ref(),
                library.as_os_str(),
                series.join("Vol 2.cbz").as_os_str(),
            ])
            .unwrap();
        let launch = ReaderLaunch::from_args(&args).unwrap();
        let mut app = gpui_kit::TestAppContext::single();
        let window = app.update(|cx| {
            launch.bind_open(cx);
            super::super::open_window(series.join("Vol 2.cbz"), launch.clone(), cx).unwrap()
        });
        app.run_until_parked();
        app.update_window(window.into(), |_, window, cx| {
            window.activate_window();
            window.draw(cx).clear(cx);
        })
        .unwrap();
        let mut visual = gpui_kit::VisualTestContext::from_window(window.into(), &app);
        let root =
            |app: &gpui_kit::TestAppContext| app.update(|cx| window.root(cx).unwrap().entity_id());
        let settle = |app: &mut gpui_kit::TestAppContext| {
            app.run_until_parked();
            app.update_window(window.into(), |_, window, cx| {
                window.draw(cx).clear(cx);
            })
            .unwrap();
        };
        assert!(visual.window_title().unwrap().contains("Vol 2.cbz"));

        // Read a page, leave for the next volume and come back: the book
        // reopens where it was left, as it does from the picker.
        app.simulate_keystrokes(window.into(), "pagedown");
        app.run_until_parked();
        let page_two = visual.window_title().unwrap();
        assert!(page_two.ends_with(" — chapter/page 2.PNG"), "{page_two}");
        let first = root(&app);
        app.simulate_keystrokes(window.into(), "alt-pagedown");
        settle(&mut app);
        let last = visual.window_title().unwrap();
        assert!(last.contains("Vol 10.cbz"), "{last}");
        assert_ne!(root(&app), first);

        // The last volume is the end of the collection: no wrap, no new book.
        let at_end = root(&app);
        app.simulate_keystrokes(window.into(), "alt-pagedown");
        settle(&mut app);
        assert_eq!(root(&app), at_end);
        assert_eq!(visual.window_title().unwrap(), last);
        // Two commands before either has listed: the later one is the move, and
        // here it has nowhere to go, so the earlier does not open a book.
        app.update(|cx| {
            launch.open_adjacent(CommandId::PreviousBook, window, cx);
            launch.open_adjacent(CommandId::NextBook, window, cx);
        });
        settle(&mut app);
        assert_eq!(root(&app), at_end);

        app.simulate_keystrokes(window.into(), "alt-pageup");
        settle(&mut app);
        assert_eq!(visual.window_title().unwrap(), page_two);
        // Volume 1, then the folder that sorts before the archives.
        app.simulate_keystrokes(window.into(), "alt-pageup");
        settle(&mut app);
        assert!(visual.window_title().unwrap().contains("Vol 1.cbz"));
        app.simulate_keystrokes(window.into(), "alt-pageup");
        settle(&mut app);
        let extras = visual.window_title().unwrap();
        assert!(
            extras.contains("Extras") && extras.ends_with(" — extra.png"),
            "{extras}"
        );
        let at_start = root(&app);
        app.simulate_keystrokes(window.into(), "alt-pageup");
        settle(&mut app);
        assert_eq!(root(&app), at_start);

        // The parent has a cover page to open as a folder book. Its own parent
        // holds only this folder and the library, so there is nothing above.
        app.simulate_keystrokes(window.into(), "alt-up");
        settle(&mut app);
        let parent = visual.window_title().unwrap();
        assert!(
            parent.contains("Series") && parent.ends_with(" — cover.png"),
            "{parent}"
        );
        let top = root(&app);
        app.simulate_keystrokes(window.into(), "alt-up");
        settle(&mut app);
        assert_eq!(root(&app), top);
        app.simulate_keystrokes(window.into(), "alt-pageup");
        settle(&mut app);
        assert_eq!(root(&app), top);
        app.simulate_keystrokes(window.into(), "alt-pagedown");
        settle(&mut app);
        assert_eq!(root(&app), top);
        app.update(|cx| cx.shutdown());
    }

    #[test]
    fn the_bookmark_shortcut_targets_the_active_book_and_keeps_its_page() {
        use lt_catalog::store::Catalog;

        let directory = tempfile::tempdir().unwrap();
        let library = directory.path().join("library.sqlite");
        let series = series(directory.path());
        let (vol_1, vol_2, vol_10) = (
            series.join("Vol 1.cbz"),
            series.join("Vol 2.cbz"),
            series.join("Vol 10.cbz"),
        );
        let args = super::super::arguments()
            .try_get_matches_from([
                "lt-app".as_ref(),
                "--library".as_ref(),
                library.as_os_str(),
                vol_2.as_os_str(),
            ])
            .unwrap();
        let launch = ReaderLaunch::from_args(&args).unwrap();
        let books = launch.library().unwrap();
        let mut app = gpui_kit::TestAppContext::single();
        let window = app.update(|cx| {
            launch.bind_open(cx);
            super::super::open_window(vol_2.clone(), launch.clone(), cx).unwrap()
        });
        app.run_until_parked();
        app.update_window(window.into(), |_, window, cx| {
            window.activate_window();
            window.draw(cx).clear(cx);
        })
        .unwrap();
        let mut visual = gpui_kit::VisualTestContext::from_window(window.into(), &app);
        let bookmarked = |path: &Path| books.is_bookmarked(&path.canonicalize().unwrap());
        let press = |app: &mut gpui_kit::TestAppContext, keys: &str| {
            app.simulate_keystrokes(window.into(), keys);
            app.run_until_parked();
            app.update_window(window.into(), |_, window, cx| {
                window.draw(cx).clear(cx);
            })
            .unwrap();
        };

        // Read to the second page, then bookmark the book on screen.
        press(&mut app, "pagedown");
        assert!(
            visual
                .window_title()
                .unwrap()
                .ends_with(" — chapter/page 2.PNG")
        );
        press(&mut app, "secondary-d");
        assert!(bookmarked(&vol_2));
        assert!(!bookmarked(&vol_1) && !bookmarked(&vol_10));

        // The next volume is the active book now, and the shortcut leaves the
        // first one's bookmark alone, then clears only its own.
        press(&mut app, "alt-pagedown");
        assert!(visual.window_title().unwrap().contains("Vol 10.cbz"));
        assert!(!bookmarked(&vol_10));
        press(&mut app, "secondary-d");
        assert!(bookmarked(&vol_10) && bookmarked(&vol_2));
        press(&mut app, "secondary-d");
        assert!(!bookmarked(&vol_10) && bookmarked(&vol_2));

        // Back on the first volume the bookmark is still there, and so is the
        // page it was left on, which clearing the bookmark must not forget.
        press(&mut app, "alt-pageup");
        assert!(
            visual
                .window_title()
                .unwrap()
                .ends_with(" — chapter/page 2.PNG")
        );
        press(&mut app, "secondary-d");
        assert!(!bookmarked(&vol_2));
        app.update(|cx| cx.shutdown());
        drop((books, launch));

        let catalog = Catalog::open(&library).unwrap();
        assert!(catalog.bookmarks().unwrap().is_empty());
        let id = catalog
            .find_native(&vol_2.canonicalize().unwrap())
            .unwrap()
            .unwrap();
        assert_eq!(
            catalog
                .book(id)
                .unwrap()
                .unwrap()
                .memory
                .unwrap()
                .setting
                .page,
            "chapter/page 2.PNG"
        );
        assert!(
            catalog
                .history()
                .unwrap()
                .iter()
                .any(|entry| entry.book == id)
        );
    }

    #[test]
    fn a_book_that_failed_to_open_is_not_bookmarked() {
        use lt_catalog::store::Catalog;

        let directory = tempfile::tempdir().unwrap();
        let library = directory.path().join("library.sqlite");
        let empty = directory.path().join("empty");
        std::fs::create_dir(&empty).unwrap();
        let args = super::super::arguments()
            .try_get_matches_from([
                "lt-app".as_ref(),
                "--library".as_ref(),
                library.as_os_str(),
                empty.as_os_str(),
            ])
            .unwrap();
        let launch = ReaderLaunch::from_args(&args).unwrap();
        let mut app = gpui_kit::TestAppContext::single();
        let window = app.update(|cx| {
            launch.bind_open(cx);
            super::super::open_window(empty.clone(), launch.clone(), cx).unwrap()
        });
        app.run_until_parked();
        app.update_window(window.into(), |_, window, cx| {
            window.activate_window();
            window.draw(cx).clear(cx);
        })
        .unwrap();
        // The folder has no pages, so the window shows no book to bookmark.
        let status = app.update(|cx| ActiveBooks::status(window.window_id(), cx));
        assert_eq!(status, Some(Status::Failed));
        app.simulate_keystrokes(window.into(), "secondary-d");
        app.run_until_parked();
        app.update(|cx| cx.shutdown());
        drop(launch);
        assert!(
            Catalog::open(&library)
                .unwrap()
                .bookmarks()
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn the_bookmark_command_is_refused_without_a_library() {
        let directory = tempfile::tempdir().unwrap();
        let series = series(directory.path());
        let args = super::super::arguments()
            .try_get_matches_from(["lt-app".as_ref(), series.join("Vol 2.cbz").as_os_str()])
            .unwrap();
        let launch = ReaderLaunch::from_args(&args).unwrap();
        assert!(launch.library().is_none());
        let mut app = gpui_kit::TestAppContext::single();
        let window = app.update(|cx| {
            launch.bind_open(cx);
            super::super::open_window(series.join("Vol 2.cbz"), launch.clone(), cx).unwrap()
        });
        app.run_until_parked();
        app.update_window(window.into(), |_, window, cx| {
            window.activate_window();
            window.draw(cx).clear(cx);
        })
        .unwrap();
        // The reader keeps running, and no library file appears.
        app.simulate_keystrokes(window.into(), "secondary-d");
        app.run_until_parked();
        let mut visual = gpui_kit::VisualTestContext::from_window(window.into(), &app);
        assert!(visual.window_title().unwrap().contains("Vol 2.cbz"));
        assert!(!directory.path().join("library.sqlite").exists());
        app.update(|cx| cx.shutdown());
    }

    /// The command palette offers the book commands with their state and
    /// runs them for the active window, as their shortcuts do.
    #[test]
    fn the_command_palette_runs_book_commands_for_the_active_window() {
        use lt_ui::reader::{PaletteRow, Unavailable};

        let directory = tempfile::tempdir().unwrap();
        let library = directory.path().join("library.sqlite");
        let series = series(directory.path());
        let vol_2 = series.join("Vol 2.cbz");
        let args = super::super::arguments()
            .try_get_matches_from([
                "lt-app".as_ref(),
                "--library".as_ref(),
                library.as_os_str(),
                vol_2.as_os_str(),
            ])
            .unwrap();
        let launch = ReaderLaunch::from_args(&args).unwrap();
        let books = launch.library().unwrap();
        let mut app = gpui_kit::TestAppContext::single();
        let window = app.update(|cx| {
            launch.bind_open(cx);
            super::super::open_window(vol_2.clone(), launch.clone(), cx).unwrap()
        });
        let settle = |app: &mut gpui_kit::TestAppContext| {
            app.run_until_parked();
            app.update_window(window.into(), |_, window, cx| {
                window.activate_window();
                window.draw(cx).clear(cx);
            })
            .unwrap();
        };
        settle(&mut app);
        // The first command `query` finds, before Enter runs it.
        let find = |app: &mut gpui_kit::TestAppContext, query: &str| -> PaletteRow {
            app.simulate_keystrokes(window.into(), "ctrl-shift-p");
            app.simulate_input(window.into(), query);
            settle(app);
            app.update(|cx| {
                window
                    .update(cx, |view, _, _| view.palette_rows().0[0].clone())
                    .unwrap()
            })
        };
        let run = |app: &mut gpui_kit::TestAppContext, query: &str| -> PaletteRow {
            let row = find(app, query);
            app.simulate_keystrokes(window.into(), "enter");
            settle(app);
            row
        };
        let bookmarked = |path: &Path| books.is_bookmarked(&path.canonicalize().unwrap());

        let bookmark = run(&mut app, "ToggleBookmark");
        assert_eq!(
            (bookmark.id, bookmark.checked, bookmark.availability),
            (CommandId::BookmarkToggle, Some(false), Ok(()))
        );
        assert!(bookmarked(&vol_2));
        assert_eq!(find(&mut app, "ToggleBookmark").checked, Some(true));
        app.simulate_keystrokes(window.into(), "escape");

        let next = run(&mut app, "NextBook");
        assert_eq!((next.id, next.availability), (CommandId::NextBook, Ok(())));
        let mut visual = gpui_kit::VisualTestContext::from_window(window.into(), &app);
        assert!(visual.window_title().unwrap().contains("Vol 10.cbz"));

        // Reload opens the same book again, in the window it ran from.
        let reload = run(&mut app, "ReLoad");
        assert_eq!(
            (reload.id, reload.availability),
            (CommandId::ReloadBook, Ok(()))
        );
        assert!(visual.window_title().unwrap().contains("Vol 10.cbz"));

        run(&mut app, "Unload");
        let status = app.update(|cx| ActiveBooks::status(window.window_id(), cx));
        assert_eq!(status, Some(Status::Empty));
        let reload = find(&mut app, "ReLoad");
        assert_eq!(
            (reload.id, reload.availability),
            (
                CommandId::ReloadBook,
                Err(Unavailable::Disabled(DisabledReason::NoBook))
            )
        );
        app.simulate_keystrokes(window.into(), "escape");

        run(&mut app, "LoadAs");
        assert!(app.did_prompt_for_paths());
        app.update(|cx| cx.shutdown());
    }

    /// `TogglePlaylistItem` keeps the page on screen in the current playlist
    /// and the in-book moves come back to it, from the palette as from a
    /// key.
    #[test]
    fn the_playlist_toggle_marks_the_page_and_the_in_book_moves_return_to_it() {
        use lt_ui::reader::{PaletteRow, Unavailable};

        let directory = tempfile::tempdir().unwrap();
        let library = directory.path().join("library.sqlite");
        let series = series(directory.path());
        let vol_2 = series.join("Vol 2.cbz");
        let args = super::super::arguments()
            .try_get_matches_from([
                "lt-app".as_ref(),
                "--library".as_ref(),
                library.as_os_str(),
                vol_2.as_os_str(),
            ])
            .unwrap();
        let launch = ReaderLaunch::from_args(&args).unwrap();
        let mut app = gpui_kit::TestAppContext::single();
        let window = app.update(|cx| {
            launch.bind_open(cx);
            super::super::open_window(vol_2.clone(), launch.clone(), cx).unwrap()
        });
        let settle = |app: &mut gpui_kit::TestAppContext| {
            for _ in 0..3 {
                app.run_until_parked();
                app.update_window(window.into(), |_, window, cx| {
                    window.activate_window();
                    window.draw(cx).clear(cx);
                })
                .unwrap();
            }
        };
        settle(&mut app);
        let find = |app: &mut gpui_kit::TestAppContext, query: &str| -> PaletteRow {
            app.simulate_keystrokes(window.into(), "ctrl-shift-p");
            app.simulate_input(window.into(), query);
            settle(app);
            let row = app.update(|cx| {
                window
                    .update(cx, |view, _, _| view.palette_rows().0[0].clone())
                    .unwrap()
            });
            app.simulate_keystrokes(window.into(), "escape");
            row
        };
        let run = |app: &mut gpui_kit::TestAppContext, query: &str| {
            app.simulate_keystrokes(window.into(), "ctrl-shift-p");
            app.simulate_input(window.into(), query);
            settle(app);
            app.simulate_keystrokes(window.into(), "enter");
            settle(app);
        };
        let marked = |app: &mut gpui_kit::TestAppContext| find(app, "TogglePlaylistItem").checked;

        let toggle = find(&mut app, "TogglePlaylistItem");
        assert_eq!(
            (toggle.id, toggle.checked, toggle.availability),
            (CommandId::PlaylistPageToggle, Some(false), Ok(()))
        );
        assert_eq!(
            find(&mut app, "NextPlaylistItemInBook").availability,
            Err(Unavailable::Disabled(DisabledReason::NoPlaylistMarks))
        );

        app.simulate_keystrokes(window.into(), "ctrl-m");
        settle(&mut app);
        assert_eq!(marked(&mut app), Some(true));
        let catalog = lt_catalog::store::Catalog::open_read_only(&library).unwrap();
        let playlist = catalog
            .find_playlist(crate::playlist::CURRENT)
            .unwrap()
            .unwrap();
        let entries = catalog.playlist_entries(playlist).unwrap();
        assert_eq!(entries.len(), 1);
        assert!(entries[0].mark.is_some(), "the entry is pinned to its page");

        run(&mut app, "LastPage");
        assert_eq!(marked(&mut app), Some(false));
        assert_eq!(
            find(&mut app, "PrevPlaylistItemInBook").availability,
            Ok(())
        );
        run(&mut app, "PrevPlaylistItemInBook");
        assert_eq!(marked(&mut app), Some(true), "back on the marked page");

        run(&mut app, "TogglePlaylistItem");
        assert_eq!(marked(&mut app), Some(false));
        assert!(catalog.playlist_entries(playlist).unwrap().is_empty());
        app.update(|cx| cx.shutdown());
    }

    /// Reads a book in one process and reopens it in another, as a user does.
    #[test]
    fn a_reopened_book_returns_to_the_remembered_duplicate_member() {
        use lt_catalog::store::SavedOccurrence;
        use lt_core::locator::PageSelector;

        let directory = tempfile::tempdir().unwrap();
        let library = directory.path().join("library.sqlite");
        let book = directory.path().join("sample.cbz");
        std::fs::copy(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/kill-test/sample.cbz"),
            &book,
        )
        .unwrap();
        let launch_with = |options: &[&str]| {
            let args = super::super::arguments()
                .try_get_matches_from(
                    [
                        "lt-app".as_ref(),
                        "--library".as_ref(),
                        library.as_os_str(),
                        book.as_os_str(),
                    ]
                    .into_iter()
                    .chain(options.iter().map(AsRef::as_ref)),
                )
                .unwrap();
            ReaderLaunch::from_args(&args).unwrap()
        };
        // The members are `page 10.png`, `chapter/page 2.PNG` and a second
        // `page 10.png`. Press through to the last one, then leave.
        let session = |keys: &str, launch: &ReaderLaunch| {
            let mut app = gpui_kit::TestAppContext::single();
            let window = app.update(|cx| {
                launch.bind_open(cx);
                super::super::open_window(book.clone(), launch.clone(), cx).unwrap()
            });
            app.run_until_parked();
            app.update_window(window.into(), |_, window, cx| {
                window.activate_window();
                window.draw(cx).clear(cx);
            })
            .unwrap();
            let mut visual = gpui_kit::VisualTestContext::from_window(window.into(), &app);
            for key in keys.split_whitespace() {
                app.simulate_keystrokes(window.into(), key);
                app.run_until_parked();
            }
            let title = visual.window_title().unwrap();
            // The app flushes the library as it quits.
            app.update(|cx| cx.shutdown());
            title
        };
        let launch = launch_with(&[]);
        assert!(session("pagedown pagedown", &launch).ends_with(" — page 10.png"));
        let memory = launch.library().unwrap().recall(&book).unwrap();
        assert_eq!(memory.setting.page, "page 10.png");
        let Some(SavedOccurrence::Exact(saved)) = &memory.occurrence else {
            panic!("the reader saves the occurrence it showed");
        };
        assert!(matches!(
            saved.occurrence.selector,
            PageSelector::Member { duplicate: 1, .. }
        ));
        drop(launch);

        // The next process starts on the second `page 10.png`; one step back
        // shows the page before it, not the book's first page.
        let reopened = launch_with(&[]);
        let title = session("pageup", &reopened);
        assert!(title.ends_with(" — chapter/page 2.PNG"), "{title}");

        // With Page = Default the same record starts at the first page.
        let mut by_default = launch_with(&[]);
        by_default.settings.book_policy.page = lt_core::book_setting::PageSelectMode::Default;
        let first = session("pagedown", &by_default);
        assert!(first.ends_with(" — chapter/page 2.PNG"), "{first}");
        drop((reopened, by_default));

        // With History.IsSaveHistory off nothing new is written.
        let settings = directory.path().join("settings.toml");
        std::fs::write(
            &settings,
            "schema_version = 1\n[History]\ndefault_source = \"neeview-46.3-history-config\"\nIsSaveHistory = false\n",
        )
        .unwrap();
        let unsaved = launch_with(&["--settings", settings.to_str().unwrap()]);
        let before = unsaved.library().unwrap().recall(&book).unwrap();
        assert!(session("pageup pageup", &unsaved).ends_with(" — page 10.png"));
        assert_eq!(unsaved.library().unwrap().recall(&book).unwrap(), before);

        // Turning it off in the settings window stops the writes at once.
        let live = launch_with(&[]);
        let before = live.library().unwrap().recall(&book).unwrap();
        let mut app = gpui_kit::TestAppContext::single();
        let window = app.update(|cx| {
            live.bind_open(cx);
            let model = SettingsModel::global(cx).unwrap();
            model.update(cx, |model, cx| {
                let setting = lt_settings::native::catalog::find("History.IsSaveHistory").unwrap();
                model
                    .edit(
                        setting,
                        lt_settings::native::catalog::SettingValue::Bool(false),
                        cx,
                    )
                    .unwrap();
            });
            super::super::open_window(book.clone(), live.clone(), cx).unwrap()
        });
        app.run_until_parked();
        app.update_window(window.into(), |_, window, cx| {
            window.activate_window();
            window.draw(cx).clear(cx);
        })
        .unwrap();
        app.simulate_keystrokes(window.into(), "pageup");
        app.run_until_parked();
        app.update(|cx| cx.shutdown());
        assert_eq!(live.library().unwrap().recall(&book).unwrap(), before);
    }

    #[test]
    fn opening_regression_book_replacement_follows_scale_and_effect_policies() {
        let directory = tempfile::tempdir().unwrap();
        let library = directory.path().join("library.sqlite");
        let book_a = directory.path().join("alpha.cbz");
        let book_b = directory.path().join("beta.cbz");
        let fixture =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/kill-test/sample.cbz");
        std::fs::copy(&fixture, &book_a).unwrap();
        std::fs::copy(&fixture, &book_b).unwrap();

        for (policy, from, to) in [
            (SelectMode::RestoreOrDefault, (1.5, 2), (0.75, 1)),
            (SelectMode::Default, (1.25, 0), (1.25, 0)),
            (SelectMode::Continue, (2.0, 1), (2.0, 2)),
        ] {
            let args = crate::arguments()
                .try_get_matches_from([
                    "lt-app".as_ref(),
                    "--library".as_ref(),
                    library.as_os_str(),
                    book_a.as_os_str(),
                ])
                .unwrap();
            let mut launch = ReaderLaunch::from_args(&args).unwrap();
            assert_eq!(launch.settings.effect_profiles.create(), Some(1));
            assert_eq!(launch.settings.effect_profiles.create(), Some(2));
            launch.settings.book_policy.base_scale = policy;
            launch.settings.book_policy.effect_profile_id = policy;
            launch.settings.current_book.base_scale = 2.0;
            launch.settings.current_book.effect_profile_id = 1;
            launch.settings.default_book.base_scale = 1.25;
            let library = launch.library().unwrap();
            for (path, base_scale, effect_profile_id) in [(&book_a, 1.5, 2), (&book_b, 0.75, 1)] {
                let book = open(path, &launch.book, crate::stills(launch.still.clone())).unwrap();
                let setting = lt_core::book_setting::BookSetting {
                    base_scale,
                    effect_profile_id,
                    ..Default::default()
                };
                let shown = lt_ui::reader::Shown {
                    index: 0,
                    half: None,
                    setting: &setting,
                };
                let book = OpenedBook::Standard(Box::new(book));
                library
                    .handle()
                    .record(remember::reading(&book, &shown).unwrap());
            }
            library.flush();

            let mut app = gpui_kit::TestAppContext::single();
            let window = app.update(|cx| {
                launch.bind_open(cx);
                crate::open_window(book_a.clone(), launch.clone(), cx).unwrap()
            });
            let assert_book = |app: &mut gpui_kit::TestAppContext, (scale, profile): (f64, i32)| {
                app.run_until_parked();
                window
                    .update(app, |view, _, _| {
                        let setting = view.book_setting();
                        assert!(
                            (setting.base_scale - scale).abs() < f64::EPSILON,
                            "{policy:?}"
                        );
                        assert_eq!(setting.effect_profile_id, profile, "{policy:?}");
                    })
                    .unwrap();
            };
            assert_book(&mut app, from);
            if policy == SelectMode::Continue {
                window
                    .update(&mut app, |reader, window, cx| {
                        let select = CommandId::SetEffectProfile
                            .spec()
                            .invocation(Some(lt_command::Argument::EffectProfile(2)))
                            .unwrap();
                        assert!(reader.dispatch_registered(select, window, cx));
                    })
                    .unwrap();
            }
            app.update(|cx| launch.replace(book_b.clone(), window, cx).unwrap());
            assert_book(&mut app, to);
            app.update(|cx| cx.shutdown());
        }
    }

    #[test]
    fn per_book_spread_shift_persists_across_reopen() {
        let directory = tempfile::tempdir().unwrap();
        let library = directory.path().join("library.sqlite");
        let book_a = directory.path().join("alpha.cbz");
        let book_b = directory.path().join("beta.cbz");
        let fixture =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/kill-test/sample.cbz");
        std::fs::copy(&fixture, &book_a).unwrap();
        std::fs::copy(&fixture, &book_b).unwrap();

        let make_launch = |target: &Path| {
            let args = super::super::arguments()
                .try_get_matches_from([
                    "lt-app".as_ref(),
                    "--library".as_ref(),
                    library.as_os_str(),
                    target.as_os_str(),
                ])
                .unwrap();
            ReaderLaunch::from_args(&args).unwrap()
        };

        // A pathname used to open a book can differ from its canonical library key.
        #[cfg(unix)]
        let first_open = {
            let alias = directory.path().join("alias.cbz");
            std::os::unix::fs::symlink(&book_a, &alias).unwrap();
            alias
        };
        #[cfg(not(unix))]
        let first_open = book_a.clone();
        let launch_a = make_launch(&first_open);
        let mut app = gpui_kit::TestAppContext::single();
        let window = app.update(|cx| {
            launch_a.bind_open(cx);
            super::super::open_window(first_open.clone(), launch_a.clone(), cx).unwrap()
        });
        app.run_until_parked();
        app.update_window(window.into(), |_, window, cx| {
            window.activate_window();
            window.draw(cx).clear(cx);
        })
        .unwrap();
        let initial = app.update(|cx| {
            window
                .update(cx, |view, _, _| view.book_setting().single_first_page)
                .unwrap()
        });
        assert!(!initial);

        let toggle_shift = CommandId::ToggleSpreadShift
            .spec()
            .invocation(Some(lt_command::Argument::Toggle(ToggleMode::Toggle)))
            .unwrap();
        app.update(|cx| {
            window
                .update(cx, |reader, window, cx| {
                    assert!(reader.dispatch_registered(toggle_shift, window, cx));
                })
                .unwrap();
        });
        app.run_until_parked();
        let after = app.update(|cx| {
            window
                .update(cx, |view, _, _| view.book_setting().single_first_page)
                .unwrap()
        });
        assert!(after);
        app.update(|cx| cx.shutdown());
        assert_eq!(
            launch_a
                .library()
                .unwrap()
                .spread_shift(&book_a.canonicalize().unwrap()),
            Some(true)
        );
        drop(launch_a);

        for (book, policy, expected) in [
            (
                &book_a,
                lt_core::book_setting::SelectMode::RestoreOrDefault,
                true,
            ),
            (&book_a, lt_core::book_setting::SelectMode::Default, false),
            (&book_a, lt_core::book_setting::SelectMode::Continue, false),
            (
                &book_b,
                lt_core::book_setting::SelectMode::RestoreOrDefault,
                false,
            ),
        ] {
            let mut launch = make_launch(book);
            launch.settings.book_policy.single_first_page = policy;
            let app = gpui_kit::TestAppContext::single();
            let window = app.update(|cx| {
                launch.bind_open(cx);
                super::super::open_window(book.clone(), launch.clone(), cx).unwrap()
            });
            app.run_until_parked();
            let current = app.update(|cx| {
                window
                    .update(cx, |view, _, _| view.book_setting().single_first_page)
                    .unwrap()
            });
            assert_eq!(current, expected, "{book:?} with {policy:?}");
            app.update(|cx| cx.shutdown());
        }
    }

    #[test]
    fn per_field_book_setting_policy_resolves_independently_across_transitions_and_reopen() {
        use lt_core::book_setting::{
            BookSettingPolicy, PageMode, PageSortMode, ReadOrder, SelectMode,
        };

        let directory = tempfile::tempdir().unwrap();
        let library = directory.path().join("library.sqlite");
        let settings_path = directory.path().join("settings.toml");
        let series = series(directory.path());
        let vol_1 = series.join("Vol 1.cbz");
        let vol_2 = series.join("Vol 2.cbz");

        // Configure a mixed per-field policy exercising all five SelectMode variants:
        // - page_mode: Continue (carries current value across transitions and reopen)
        // - read_order: Default (always resets to default RightToLeft)
        // - sort_mode: RestoreOrDefault (unremembered -> default FileName; reopen -> restores Entry)
        // - divide_page: RestoreOrContinue (unremembered -> continues true; reopen -> restores true)
        // - wide_page: RestoreOrDefaultReset (unremembered -> default true; reopen -> restores false)
        let mut native = NativeSettings::default();
        native.default_book.page_mode = PageMode::SinglePage;
        native.default_book.read_order = ReadOrder::RightToLeft;
        native.default_book.sort_mode = PageSortMode::FileName;
        native.default_book.divide_page = false;
        native.default_book.wide_page = true;
        native.book_policy = BookSettingPolicy {
            page_mode: SelectMode::Continue,
            read_order: SelectMode::Default,
            sort_mode: SelectMode::RestoreOrDefault,
            divide_page: SelectMode::RestoreOrContinue,
            wide_page: SelectMode::RestoreOrDefaultReset,
            ..BookSettingPolicy::default()
        };
        SettingsFile::new(&settings_path).save(&native).unwrap();

        let args = super::super::arguments()
            .try_get_matches_from([
                "lt-app".as_ref(),
                "--settings".as_ref(),
                settings_path.as_os_str(),
                "--library".as_ref(),
                library.as_os_str(),
                vol_1.as_os_str(),
            ])
            .unwrap();
        let launch = ReaderLaunch::from_args(&args).unwrap();
        let mut app = gpui_kit::TestAppContext::single();
        let window = app.update(|cx| {
            launch.bind_open(cx);
            super::super::open_window(vol_1.clone(), launch.clone(), cx).unwrap()
        });
        app.run_until_parked();
        app.update_window(window.into(), |_, window, cx| {
            window.activate_window();
            window.draw(cx).clear(cx);
        })
        .unwrap();

        let run_book = |app: &mut gpui_kit::TestAppContext, id: CommandId| {
            let invocation = id.spec().invocation(None).unwrap();
            app.update_window(window.into(), |view, window, cx| {
                let reader = view.downcast::<ReaderView>().unwrap();
                reader.update(cx, |reader, cx| {
                    assert!(
                        reader.dispatch_book(invocation, window, cx),
                        "{id:?} from {:?}",
                        reader.book_setting()
                    );
                });
            })
            .unwrap();
            app.run_until_parked();
        };

        // On Vol 1: change all five independently governed fields away from default.
        run_book(&mut app, CommandId::ToggleDividePages); // false -> true
        run_book(&mut app, CommandId::TogglePageMode); // SinglePage -> WidePage
        run_book(&mut app, CommandId::ToggleReadOrder); // RightToLeft -> LeftToRight
        run_book(&mut app, CommandId::ToggleWidePages); // true -> false
        app.simulate_keystrokes(window.into(), "1"); // SortMode -> Entry
        app.run_until_parked();

        let vol1_setting = app.update(|cx| window.read(cx).unwrap().book_setting().clone());
        assert_eq!(vol1_setting.page_mode, PageMode::WidePage);
        assert_eq!(vol1_setting.read_order, ReadOrder::LeftToRight);
        assert_eq!(vol1_setting.sort_mode, PageSortMode::Entry);
        assert!(vol1_setting.divide_page);
        assert!(!vol1_setting.wide_page);

        // Transition Vol 1 -> Vol 2 (unremembered):
        // - page_mode (Continue): stays WidePage
        // - read_order (Default): resets to RightToLeft
        // - sort_mode (RestoreOrDefault): unremembered -> default FileName
        // - divide_page (RestoreOrContinue): unremembered -> continues true
        // - wide_page (RestoreOrDefaultReset): unremembered -> default true
        app.update(|cx| launch.clone().replace(vol_2.clone(), window, cx))
            .unwrap();
        app.run_until_parked();
        let vol2_setting = app.update(|cx| window.read(cx).unwrap().book_setting().clone());
        assert_eq!(vol2_setting.page_mode, PageMode::WidePage);
        assert_eq!(vol2_setting.read_order, ReadOrder::RightToLeft);
        assert_eq!(vol2_setting.sort_mode, PageSortMode::FileName);
        assert!(vol2_setting.divide_page);
        assert!(vol2_setting.wide_page);

        // Mutate Vol 2's page_mode (to SinglePage) and divide_page (to false) so
        // current_book differs from Vol 1's remembered values.
        run_book(&mut app, CommandId::TogglePageMode); // WidePage -> SinglePage
        run_book(&mut app, CommandId::ToggleDividePages); // true -> false
        let vol2_after = app.update(|cx| window.read(cx).unwrap().book_setting().clone());
        assert_eq!(vol2_after.page_mode, PageMode::SinglePage);
        assert!(!vol2_after.divide_page);

        // Reopen Vol 1 (remembered in library.sqlite):
        // - page_mode (Continue): carries Vol 2's SinglePage
        // - read_order (Default): stays default RightToLeft (ignores Vol 1's LeftToRight)
        // - sort_mode (RestoreOrDefault): restores Vol 1's remembered Entry
        // - divide_page (RestoreOrContinue): restores Vol 1's remembered true
        // - wide_page (RestoreOrDefaultReset): restores Vol 1's remembered false
        app.update(|cx| launch.clone().replace(vol_1.clone(), window, cx))
            .unwrap();
        app.run_until_parked();
        let reopened = app.update(|cx| window.read(cx).unwrap().book_setting().clone());
        assert_eq!(reopened.page_mode, PageMode::SinglePage);
        assert_eq!(reopened.read_order, ReadOrder::RightToLeft);
        assert_eq!(reopened.sort_mode, PageSortMode::Entry);
        assert!(reopened.divide_page);
        assert!(!reopened.wide_page);

        app.update(|cx| cx.shutdown());
    }
}
