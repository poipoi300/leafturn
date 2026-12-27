//! Opening books from every source, and the commands that act on them.
//!
//! A launch, a hand-off from a second launch, a platform open event, the
//! picker and a drop each build one [`OpenRequest`]; [`ReaderLaunch::open_request`]
//! plans its windows with `routing` and shows each book there. A book that
//! cannot be opened is shown as an error in the window that was to hold it, so
//! the window keeps working: the reader can open another book, or reload once
//! the cause is fixed. `book.open` (`LoadAs`), `book.reload` (`ReLoad`) and
//! `book.close` (`Unload`) ask the command registry before they act.

use std::{
    ffi::OsString,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use gpui_kit::{App, AsyncApp, Global, PathPromptOptions, WindowId};
use lt_command::{BookState, CommandId, DisabledReason, ReaderState, WindowState};
use lt_format_host::book::is_page;
use lt_platform::{
    OpenRequest,
    grant::{Begin, BoxFuture, FileSystem, Grants, PortalError, Sandbox, Siblings},
    profile::Profile,
};

use super::{ReaderLaunch, ReaderWindow};
use crate::{
    adjacent::{ActiveBooks, ReloadPage, Status},
    routing::{Step, Target, plan},
    stills_with,
};

/// What an empty window says.
pub(in crate::book_open) const EMPTY: &str =
    "No book is open. Press Ctrl+O to open one, or drop a file or folder here.";

/// Why a window shows no book.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Refusal {
    /// The window was opened with no book, or its book was closed.
    Empty,
    /// The book cannot be opened, for this reason.
    Failed(String),
}

/// What one window is asked to show.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Opening {
    /// The book. Empty for a window with none.
    pub path: PathBuf,
    /// The page to open on, from a reload. Reading memory is the default.
    pub start: Option<ReloadPage>,
    /// The picture of a folder to open on, from a folder grant.
    pub focus: Option<OsString>,
    /// A reason to show an error in place of the book.
    pub refusal: Option<Refusal>,
}

impl Opening {
    /// The book at `path`, on the page it is remembered at.
    pub fn book(path: PathBuf) -> Self {
        Self {
            path,
            start: None,
            focus: None,
            refusal: None,
        }
    }

    /// A window with no book.
    pub fn empty() -> Self {
        Self {
            refusal: Some(Refusal::Empty),
            ..Self::book(PathBuf::new())
        }
    }

    /// An error where the book at `path`, if there was one, would have been.
    pub fn failed(path: PathBuf, message: String) -> Self {
        Self {
            refusal: Some(Refusal::Failed(message)),
            ..Self::book(path)
        }
    }
}

/// The sandbox, the folders the user granted in it, and how to ask for more.
#[derive(Clone)]
pub(in crate::book_open) struct Platform {
    /// The profile whose files this launch reads and writes.
    pub profile: Option<Profile>,
    /// What the program runs inside.
    pub sandbox: Sandbox,
    /// The folders granted during this run.
    pub grants: Arc<Mutex<Grants>>,
    /// How the user is asked to grant one.
    pub chooser: Arc<dyn Chooser + Send + Sync>,
}

impl Default for Platform {
    fn default() -> Self {
        let sandbox = Sandbox::current();
        Self {
            profile: None,
            sandbox,
            grants: Arc::new(Mutex::new(Grants::for_sandbox(sandbox))),
            chooser: Arc::new(PortalChooser),
        }
    }
}

/// The portal boundary on the window side: asks the user to choose a folder.
pub(in crate::book_open) trait Chooser {
    /// Starts asking for a folder near `near`. The answer is `None` when the
    /// user declines.
    fn choose(&self, near: &Path, cx: &mut App) -> Answer;
}

/// A pending answer from the portal.
pub(in crate::book_open) type Answer = BoxFuture<'static, Result<Option<PathBuf>, PortalError>>;

/// The system's folder picker, which is the portal's own under Flatpak.
struct PortalChooser;

impl Chooser for PortalChooser {
    fn choose(&self, _near: &Path, cx: &mut App) -> Answer {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Grant access".into()),
        });
        Box::pin(async move {
            match picked.await {
                Ok(Ok(chosen)) => Ok(chosen.and_then(|paths| paths.into_iter().next())),
                Ok(Err(error)) => Err(PortalError(error.to_string())),
                Err(_) => Err(PortalError(
                    "the folder picker closed without an answer".to_owned(),
                )),
            }
        })
    }
}

/// The window the reader last used, for requests that name none.
#[derive(Default)]
struct Selected(Option<WindowId>);

impl Global for Selected {}

/// Notes that `window` is the one the reader is using.
pub(in crate::book_open) fn select(window: WindowId, cx: &mut App) {
    cx.default_global::<Selected>().0 = Some(window);
}

/// The window requests go to when they name none: the active one, else the
/// last one the reader used, else any that is open.
pub(in crate::book_open) fn selected_window(cx: &App) -> Option<ReaderWindow> {
    let windows = cx.windows();
    ReaderWindow::active(cx)
        .or_else(|| {
            let last = cx.try_global::<Selected>()?.0?;
            windows
                .iter()
                .find(|handle| handle.window_id() == last)
                .copied()
                .and_then(|handle| ReaderWindow::from_window(handle, cx))
        })
        .or_else(|| {
            windows
                .iter()
                .rev()
                .copied()
                .find_map(|handle| ReaderWindow::from_window(handle, cx))
        })
}

fn window_by_id(id: WindowId, cx: &App) -> Option<ReaderWindow> {
    cx.windows()
        .into_iter()
        .find(|handle| handle.window_id() == id)
        .and_then(|handle| ReaderWindow::from_window(handle, cx))
}

/// The registry's answer for `id` against a window whose book is in `status`.
/// `address` says whether the window knows a book to open again.
pub(in crate::book_open) fn gate(
    id: CommandId,
    status: Option<&Status>,
    address: bool,
) -> Result<(), DisabledReason> {
    let state = ReaderState {
        window: Some(WindowState::default()),
        book: matches!(status, Some(Status::Loading | Status::Open(_))).then(BookState::default),
        loading: status == Some(&Status::Loading),
        retryable: status == Some(&Status::Failed) && address,
        ..ReaderState::default()
    };
    id.spec().enabled(&state)
}

impl ReaderLaunch {
    /// Opens what `request` asks for. The first book goes where `first`
    /// says, unless the request wants new windows, and every other book opens
    /// in a window of its own. The first window that cannot be made ends the
    /// request.
    pub fn open_request(
        &self,
        request: &OpenRequest,
        first: Target<WindowId>,
        cx: &mut App,
    ) -> gpui_kit::Result<()> {
        for step in plan(request, first) {
            match step {
                Step::Open { path, target } => self.show(Opening::book(path), target, cx)?,
                Step::Fail { message, target } => {
                    self.show(Opening::failed(PathBuf::new(), message), target, cx)?;
                }
                Step::Blank => self.show(Opening::empty(), Target::New, cx)?,
            }
        }
        Ok(())
    }

    /// Shows `opening` in the window `target` names. A window that has since
    /// closed, or no window at all, falls back to the selected one, and then
    /// to a new window.
    fn show(
        &self,
        opening: Opening,
        target: Target<WindowId>,
        cx: &mut App,
    ) -> gpui_kit::Result<()> {
        let window = match target {
            Target::Window(id) => window_by_id(id, cx).or_else(|| selected_window(cx)),
            Target::Selected => selected_window(cx),
            Target::New => None,
        };
        match window {
            Some(window) => {
                self.clone().replace_with(opening, window, cx)?;
                window.update(cx, |_, window, _| window.activate_window())
            }
            None => crate::open_window_for(opening, self.clone(), cx).map(drop),
        }
    }

    /// `book.reload`: opens `window`'s book again on the page it was left at.
    /// A window whose open failed tries again, which is how a book is retried
    /// once its folder is granted or its file has come back.
    pub fn reload(&self, window: ReaderWindow, cx: &mut App) {
        let id = window.window_id();
        let status = ActiveBooks::status(id, cx);
        let address = ActiveBooks::address(id, cx);
        if let Err(reason) = gate(CommandId::ReloadBook, status.as_ref(), address.is_some()) {
            if reason != DisabledReason::Loading {
                eprintln!("Cannot reload — {reason:?}");
            }
            return;
        }
        let Some(path) = address else {
            return;
        };
        let opening = Opening {
            start: ActiveBooks::position(id, cx),
            ..Opening::book(path)
        };
        // An action runs while its window is borrowed, so the window is
        // replaced once the action has returned.
        let launch = self.clone();
        cx.defer(move |cx| {
            // A mount that stopped answering takes work again for the book
            // opened anew, which reads through a source of its own.
            if let Err(error) = window.update(cx, |reader, _, _| reader.retry_blocked_mounts()) {
                eprintln!("Could not retry the book's mount — {error}");
            }
            Self::report(launch.replace_with(opening, window, cx));
        });
    }

    /// `book.close`: closes `window`'s book, or stops it opening, and leaves
    /// the window empty.
    pub fn close(&self, window: ReaderWindow, cx: &mut App) {
        let status = ActiveBooks::status(window.window_id(), cx);
        if let Err(reason) = gate(CommandId::CloseBook, status.as_ref(), false) {
            eprintln!("Cannot close — {reason:?}");
            return;
        }
        let launch = self.clone();
        cx.defer(move |cx| Self::report(launch.replace_with(Opening::empty(), window, cx)));
    }

    /// Says why a window could not be made.
    fn report(result: gpui_kit::Result<()>) {
        if let Err(error) = result {
            eprintln!("Could not open the reader window — {error}");
        }
    }

    /// After a move found the folder around `active` closed to it: asks the
    /// user to grant the folder, as the sandbox requires, then goes on with
    /// `id`. A grant the user withdrew, a refusal and a failed portal are
    /// shown in the window; a user who declines changes nothing.
    pub(super) async fn grant_then_move(
        self,
        active: PathBuf,
        id: CommandId,
        (window, ticket): (ReaderWindow, u64),
        cx: &mut AsyncApp,
    ) {
        let begin = self
            .platform
            .grants
            .lock()
            .expect("the grants are never held across a panic")
            .begin(self.platform.sandbox, &FileSystem, &active);
        let outcome = match begin {
            Ok(Begin::Folder(folder)) => Ok(Siblings::Folder(folder)),
            Ok(Begin::Ask { directory }) => {
                let answer = cx.update(|cx| self.platform.chooser.choose(&directory, cx));
                let answer = answer.await;
                self.platform
                    .grants
                    .lock()
                    .expect("the grants are never held across a panic")
                    .finish(&FileSystem, &active, answer)
            }
            Err(error) => Err(error),
        };
        // The user may have opened another book while the portal was asking.
        if !cx.update(|cx| ActiveBooks::is_current(window.window_id(), ticket, cx)) {
            return;
        }
        cx.update(|cx| match outcome {
            Ok(Siblings::Folder(folder)) => {
                let launch = self.edited(cx);
                let picture = !active.is_dir()
                    && is_page(
                        &stills_with(launch.still.clone(), &launch.still_providers()),
                        &active,
                    );
                if id == CommandId::ParentBook && picture {
                    let opening = Opening {
                        focus: active.file_name().map(OsString::from),
                        ..Opening::book(folder)
                    };
                    Self::report(launch.replace_with(opening, window, cx));
                } else {
                    launch.open_adjacent(id, window, cx);
                }
            }
            Ok(Siblings::Declined) => {}
            Err(error) => Self::report(self.clone().replace_with(
                Opening::failed(active, error.to_string()),
                window,
                cx,
            )),
        });
    }
}

#[cfg(test)]
mod tests {
    use std::{
        collections::VecDeque,
        process::ExitCode,
        sync::atomic::{AtomicUsize, Ordering},
    };

    use gpui_kit::{AnyWindowHandle, AppContext as _, TestAppContext, VisualTestContext};
    use lt_format_host::book::FolderRecursion;
    use lt_platform::{
        ActivationQueue, OpenSource,
        instance::{Claim, Handoff, ProfileLock, claim},
        profile::{Environment, Os, ProfileMode},
    };
    use lt_ui::reader::PathsDropped;

    use super::*;
    use crate::{
        adjacent::Status,
        shell_launch::{Launch, file_uri},
    };

    fn sample() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/kill-test/sample.cbz")
    }

    fn picture(path: &Path) {
        image::RgbaImage::from_pixel(3, 3, image::Rgba([40, 80, 120, 255]))
            .save(path)
            .unwrap();
    }

    #[test]
    fn parent_book_listing_uses_live_svg_setting() {
        use lt_settings::native::catalog::{self, SettingValue};
        use lt_ui::reader::settings::SettingsModel;

        let dir = tempfile::tempdir().unwrap();
        let child = dir.path().join("child");
        std::fs::create_dir(&child).unwrap();
        picture(&child.join("page.png"));
        std::fs::write(
            dir.path().join("parent.svg"),
            br#"<svg xmlns="http://www.w3.org/2000/svg" width="2" height="2"/>"#,
        )
        .unwrap();

        let launch = ReaderLaunch::default();
        let mut app = TestAppContext::single();
        let model = app.update(|cx| SettingsModel::install(launch.settings.clone(), None, cx));
        open(
            &mut app,
            &launch,
            &request(OpenSource::Picker, &[&child], false),
            Target::New,
        );
        let window = windows(&app).pop().unwrap();
        settle(&mut app, window);
        assert_eq!(
            status(&app, window),
            Some(Status::Open(child.canonicalize().unwrap()))
        );

        let setting = catalog::find("Image.Svg.IsEnabled").unwrap();
        for enabled in [false, true] {
            app.update(|cx| {
                model.update(cx, |model, cx| {
                    model
                        .edit(setting, SettingValue::Bool(enabled), cx)
                        .unwrap()
                });
                launch.open_adjacent(CommandId::ParentBook, window, cx);
            });
            settle(&mut app, window);
            let expected = if enabled { dir.path() } else { &child };
            assert_eq!(
                status(&app, window),
                Some(Status::Open(expected.canonicalize().unwrap()))
            );
        }
    }

    fn request(source: OpenSource, strings: &[&Path], new_window: bool) -> OpenRequest {
        let strings: Vec<_> = strings.iter().map(|path| path.as_os_str()).collect();
        let queue = ActivationQueue::from_os_strings(strings, Path::new("/"));
        OpenRequest::new(source, queue, new_window)
    }

    /// A launch whose profile is portable, beside `program`.
    fn portable(program: &Path) -> ReaderLaunch {
        let environment = Environment {
            os: Os::current(),
            home: None,
            xdg_config_home: None,
            xdg_data_home: None,
            app_data: None,
            executable_directory: Some(program.to_path_buf()),
        };
        let profile = Profile::resolve(ProfileMode::Portable, &environment).unwrap();
        let args = crate::arguments()
            .try_get_matches_from(["lt-app", "--portable", "--blank"])
            .unwrap();
        ReaderLaunch::from_args_with(&args, Some(&profile))
            .unwrap()
            .with_library()
    }

    fn windows(app: &TestAppContext) -> Vec<ReaderWindow> {
        app.update(|cx| {
            cx.windows()
                .into_iter()
                .filter_map(|handle| ReaderWindow::from_window(handle, cx))
                .collect()
        })
    }

    fn settle(app: &mut TestAppContext, window: ReaderWindow) {
        app.run_until_parked();
        app.update_window(window.into(), |_, window, cx| {
            window.draw(cx).clear(cx);
        })
        .unwrap();
    }

    fn title(app: &TestAppContext, window: ReaderWindow) -> String {
        VisualTestContext::from_window(AnyWindowHandle::from(window), app)
            .window_title()
            .unwrap()
    }

    fn root(app: &TestAppContext, window: ReaderWindow) -> gpui_kit::EntityId {
        app.update(|cx| window.root(cx).unwrap().entity_id())
    }

    fn status(app: &TestAppContext, window: ReaderWindow) -> Option<Status> {
        app.update(|cx| ActiveBooks::status(window.window_id(), cx))
    }

    /// Makes `window` the one the reader is using.
    fn activate(app: &mut TestAppContext, window: ReaderWindow) {
        app.update_window(window.into(), |_, window, cx| {
            window.activate_window();
            window.draw(cx).clear(cx);
        })
        .unwrap();
        app.run_until_parked();
    }

    fn open(
        app: &mut TestAppContext,
        launch: &ReaderLaunch,
        request: &OpenRequest,
        first: Target<WindowId>,
    ) {
        app.update(|cx| launch.open_request(request, first, cx))
            .unwrap();
        app.run_until_parked();
    }

    /// The command line and the shell hand books to the right window, cold
    /// and warm.
    fn cold_and_warm_command_line_opens(
        app: &mut TestAppContext,
        launch: &ReaderLaunch,
        books: &Path,
    ) {
        let [a, b, c, d] = ["a.cbz", "b.cbz", "c.cbz", "d.cbz"].map(|name| books.join(name));

        // Cold: no window yet, so two books make two windows.
        assert!(windows(app).is_empty());
        open(
            app,
            launch,
            &request(OpenSource::CommandLine, &[&a, &b], false),
            Target::Selected,
        );
        let opened = windows(app);
        assert_eq!(opened.len(), 2);
        let [first, second] = [opened[0], opened[1]];
        assert!(title(app, first).contains("a.cbz"));
        assert!(title(app, second).contains("b.cbz"));

        // Warm: a book goes to the selected window and no other changes.
        activate(app, second);
        let (kept, replaced) = (root(app, first), root(app, second));
        open(
            app,
            launch,
            &request(OpenSource::CommandLine, &[&c], false),
            Target::Selected,
        );
        assert_eq!(windows(app).len(), 2);
        assert!(title(app, second).contains("c.cbz"));
        assert_ne!(root(app, second), replaced);
        assert_eq!(root(app, first), kept);

        // The selection follows the reader.
        activate(app, first);
        open(
            app,
            launch,
            &request(OpenSource::CommandLine, &[&d], false),
            Target::Selected,
        );
        assert!(title(app, first).contains("d.cbz"));
        assert!(title(app, second).contains("c.cbz"));

        // A shell open event is the same request from another source.
        let uri = format!("file://{}", c.display());
        let queue = ActivationQueue::from_strings([uri.as_str()], Path::new(""));
        let shell = OpenRequest::new(OpenSource::Shell, queue, false);
        if cfg!(unix) {
            open(app, launch, &shell, Target::Selected);
            assert!(title(app, first).contains("c.cbz"));
        }

        // `--new-window` leaves every open window as it is.
        let (one, two) = (root(app, first), root(app, second));
        open(
            app,
            launch,
            &request(OpenSource::CommandLine, &[&a, &b], true),
            Target::Selected,
        );
        assert_eq!(windows(app).len(), 4);
        assert_eq!((root(app, first), root(app, second)), (one, two));
        let all = windows(app);
        assert!(title(app, all[2]).contains("a.cbz") && title(app, all[3]).contains("b.cbz"));
    }

    /// The picker and a drop open in the window that asked, and the extra books
    /// of a request open in windows of their own.
    fn picker_and_drop_dispatch(app: &mut TestAppContext, books: &Path) {
        let all = windows(app);
        let count = all.len();
        let (asking, other) = (all[0], all[1]);

        activate(app, asking);
        app.simulate_keystrokes(asking.into(), "ctrl-o");
        assert!(app.did_prompt_for_paths());
        let (a, b) = (books.join("a.cbz"), books.join("b.cbz"));
        let picked = vec![a.clone(), b.clone()];
        app.simulate_path_prompt_response(|options| {
            assert!(options.files && options.multiple);
            Some(picked)
        });
        app.run_until_parked();
        assert_eq!(windows(app).len(), count + 1);
        assert!(title(app, asking).contains("a.cbz"));
        let made = windows(app).pop().unwrap();
        assert!(title(app, made).contains("b.cbz"));

        // A drop lands on its own window even when another is selected.
        activate(app, other);
        let before = root(app, other);
        let folder = books.join("pics");
        let dropped = vec![folder.clone()];
        app.update(|cx| {
            asking
                .update(cx, |_, _, cx| cx.emit(PathsDropped(dropped)))
                .unwrap();
        });
        app.run_until_parked();
        assert!(
            title(app, asking).contains("pics"),
            "{}",
            title(app, asking)
        );
        assert_eq!(root(app, other), before);
        assert_eq!(windows(app).len(), count + 1);
        // Files that are not books are an error in the window, not a crash.
        let bad = books.join("notes.txt");
        let dropped = vec![bad];
        app.update(|cx| {
            asking
                .update(cx, |_, _, cx| cx.emit(PathsDropped(dropped)))
                .unwrap();
        });
        app.run_until_parked();
        assert_eq!(status(app, asking), Some(Status::Failed));
    }

    /// Reload returns to the page, close empties the window, and a book that
    /// failed to open is retried by reload once the cause is gone.
    fn unload_reload_and_recovery(app: &mut TestAppContext, launch: &ReaderLaunch, books: &Path) {
        let a = books.join("a.cbz");
        open(
            app,
            launch,
            &request(OpenSource::CommandLine, &[&a], true),
            Target::Selected,
        );
        let window = windows(app).pop().unwrap();
        activate(app, window);
        app.simulate_keystrokes(window.into(), "pagedown");
        settle(app, window);
        let page_two = title(app, window);
        assert!(page_two.ends_with(" — chapter/page 2.PNG"), "{page_two}");

        // Reload opens the book again on the page it was left on.
        let before = root(app, window);
        app.simulate_keystrokes(window.into(), "f5");
        settle(app, window);
        assert_ne!(root(app, window), before);
        assert_eq!(title(app, window), page_two);

        // Close leaves an empty window with nothing to reload or close again.
        app.simulate_keystrokes(window.into(), "secondary-shift-w");
        settle(app, window);
        assert_eq!(status(app, window), Some(Status::Empty));
        let empty = root(app, window);
        assert_eq!(title(app, window), "Leafturn");
        assert_eq!(
            app.update(|cx| window.read(cx).unwrap().status_message().map(str::to_owned)),
            Some(EMPTY.to_owned())
        );
        for action in [0, 1] {
            if action == 0 {
                app.simulate_keystrokes(window.into(), "f5");
            } else {
                app.simulate_keystrokes(window.into(), "secondary-shift-w");
            }
            settle(app, window);
            assert_eq!(root(app, window), empty);
        }

        // A book that is not there is an error in the window, and reload
        // opens it once it has come back.
        let late = books.join("late.cbz");
        open(
            app,
            launch,
            &request(OpenSource::CommandLine, &[&late], false),
            Target::Window(window.window_id()),
        );
        assert_eq!(status(app, window), Some(Status::Failed));
        let message = app.update(|cx| window.read(cx).unwrap().status_message().map(str::to_owned));
        assert!(
            message
                .as_deref()
                .is_some_and(|text| text.contains("does not exist")),
            "{message:?}"
        );
        std::fs::copy(sample(), &late).unwrap();
        app.simulate_keystrokes(window.into(), "f5");
        settle(app, window);
        assert!(matches!(status(app, window), Some(Status::Open(_))));
        assert!(title(app, window).contains("late.cbz"));

        // A file that is no book says what is accepted, and the window opens
        // the next book as usual.
        let notes = books.join("notes.txt");
        open(
            app,
            launch,
            &request(OpenSource::CommandLine, &[&notes], false),
            Target::Window(window.window_id()),
        );
        assert_eq!(status(app, window), Some(Status::Failed));
        let message = app.update(|cx| window.read(cx).unwrap().status_message().map(str::to_owned));
        assert!(
            message
                .as_deref()
                .is_some_and(|text| text.contains("not a folder")),
            "{message:?}"
        );
        open(
            app,
            launch,
            &request(OpenSource::CommandLine, &[&a], false),
            Target::Window(window.window_id()),
        );
        assert!(matches!(status(app, window), Some(Status::Open(_))));
        // A string that is not a path takes a window's place with its reason.
        let queue = ActivationQueue::from_strings(["https://example.com/a.cbz"], Path::new(""));
        let refused = OpenRequest::new(OpenSource::Shell, queue, false);
        open(app, launch, &refused, Target::Window(window.window_id()));
        assert_eq!(status(app, window), Some(Status::Failed));
        let message = app.update(|cx| window.read(cx).unwrap().status_message().map(str::to_owned));
        assert!(
            message
                .as_deref()
                .is_some_and(|text| text.contains("only file: URIs")),
            "{message:?}"
        );
    }

    /// A second launch of the same profile hands its arguments to the running
    /// one, and they open as a cold launch's would.
    fn warm_handoff_reaches_the_selected_window(
        app: &mut TestAppContext,
        launch: &ReaderLaunch,
        books: &Path,
    ) {
        let directory = launch.profile().unwrap().instance_directory().to_path_buf();
        let nothing = |new_window| Handoff {
            directory: books.to_path_buf(),
            arguments: Vec::new(),
            new_window,
        };
        let Claim::Primary(running) = claim(&directory, &nothing(false)).unwrap() else {
            panic!("nothing was running");
        };
        let lock = running.lock;
        let server = running.server;
        let listener = std::thread::spawn(move || server.wait().unwrap());
        // A relative name resolves against the second launch's own directory.
        let sent = Handoff {
            arguments: vec!["-x.cbz".into(), "c.cbz".into()],
            ..nothing(false)
        };
        assert!(matches!(
            claim(&directory, &sent).unwrap(),
            Claim::Delivered
        ));
        let received = listener.join().unwrap();
        assert_eq!(received, sent);
        let request = received.into_request();
        assert_eq!(request.paths()[1], books.join("c.cbz"));
        let before = windows(app).len();
        let selected = app.update(|cx| selected_window(cx).unwrap());
        open(app, launch, &request, Target::Selected);
        assert_eq!(windows(app).len(), before + 1);
        // `-x.cbz` is a book name, not an option: the first book is the
        // selected window's, and the second has a window of its own.
        assert!(title(app, selected).contains("-x.cbz"));
        let made = windows(app).pop().unwrap();
        assert!(title(app, made).contains("c.cbz"));
        drop(lock);
        assert!(!directory.join("instance.lock").exists());
    }

    /// Native and portable profiles keep their files apart, and a path on the
    /// command line wins over the profile's.
    fn profiles_choose_where_files_live(directory: &Path) {
        let base = directory.join("profiles");
        let environment = Environment {
            os: Os::Linux,
            home: None,
            xdg_config_home: Some(base.join("config")),
            xdg_data_home: Some(base.join("data")),
            app_data: None,
            executable_directory: Some(base.join("program")),
        };
        let args = |extra: &[&str]| {
            crate::arguments()
                .try_get_matches_from(
                    ["lt-app", "--blank"]
                        .into_iter()
                        .chain(extra.iter().copied()),
                )
                .unwrap()
        };
        let native = Profile::resolve(ProfileMode::Native, &environment).unwrap();
        let launch = ReaderLaunch::from_args_with(&args(&[]), Some(&native)).unwrap();
        assert_eq!(launch.profile(), Some(&native));
        // The library waits until the launch is the program that runs.
        assert!(!native.library_path().exists());
        let launch = launch.with_library();
        assert!(launch.library().is_some());
        assert!(native.library_path().exists());
        assert!(!directory.join("explicit.sqlite").exists());
        let explicit = directory.join("explicit.sqlite");
        let chosen = explicit.to_str().unwrap();
        let launch = ReaderLaunch::from_args_with(&args(&["--library", chosen]), Some(&native))
            .unwrap()
            .with_library();
        assert!(explicit.exists());
        assert_eq!(
            launch.profile().map(Profile::mode),
            Some(ProfileMode::Native)
        );
        // No profile: nothing is kept unless the command line says so.
        assert!(
            ReaderLaunch::from_args_with(&args(&[]), None)
                .unwrap()
                .library()
                .is_none()
        );
        // The profiles do not share a running program.
        std::fs::create_dir_all(base.join("program")).unwrap();
        let portable = Profile::resolve(ProfileMode::Portable, &environment).unwrap();
        assert_ne!(portable.instance_directory(), native.instance_directory());
        let handoff = Handoff {
            directory: base.clone(),
            arguments: Vec::new(),
            new_window: false,
        };
        let first = claim(native.instance_directory(), &handoff).unwrap();
        let second = claim(portable.instance_directory(), &handoff).unwrap();
        assert!(matches!(
            (first, second),
            (Claim::Primary(_), Claim::Primary(_))
        ));
    }

    /// What each platform's shell sends reaches the selected window: a macOS
    /// open event and Linux `%U` are `file://` URIs, and a Windows share is a
    /// UNC path.
    fn native_activation_smoke(app: &mut TestAppContext, launch: &ReaderLaunch, books: &Path) {
        let spaced = books.join("vol 1 ü.cbz");
        std::fs::copy(sample(), &spaced).unwrap();
        let queue = ActivationQueue::from_strings([file_uri(&spaced)], Path::new(""));
        let event = OpenRequest::new(OpenSource::Shell, queue, false);
        assert_eq!(event.paths(), std::slice::from_ref(&spaced));
        let window = windows(app)[0];
        activate(app, window);
        open(app, launch, &event, Target::Selected);
        assert!(title(app, window).contains("vol 1 ü.cbz"));
        assert!(matches!(status(app, window), Some(Status::Open(_))));
        if cfg!(windows) {
            // The share does not exist here, which is an error in the window.
            let queue = ActivationQueue::from_strings(
                ["file://server/share/a%20b.cbz", r"\\server\share\a b.cbz"],
                Path::new(""),
            );
            let share = OpenRequest::new(OpenSource::CommandLine, queue, false);
            assert_eq!(share.paths(), [PathBuf::from(r"\\server\share\a b.cbz")]);
            open(app, launch, &share, Target::Selected);
            assert_eq!(status(app, window), Some(Status::Failed));
        }
    }

    /// The next request the reader's queue receives, which another thread
    /// may still be sending.
    fn next(incoming: &async_channel::Receiver<OpenRequest>) -> OpenRequest {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            if let Ok(request) = incoming.try_recv() {
                return request;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the request did not arrive"
            );
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }

    /// A Finder launch has an empty command line and gets its books as open
    /// events once the program runs, maybe in more than one. It waits for
    /// them and then runs the profile with every book, hands every book to
    /// the program that runs it, or fails when a session that takes no books
    /// holds it, without taking the profile.
    fn finder_opens_reach_the_program_that_runs_the_profile(
        app: &mut TestAppContext,
        launch: &ReaderLaunch,
        books: &Path,
    ) {
        let target = crate::import::profile_target(launch.profile().unwrap());
        let published = target.config_dir.join("instance.lock");
        let args = crate::arguments().try_get_matches_from(["lt-app"]).unwrap();
        let finder = || {
            let (reader, incoming) = async_channel::unbounded();
            let empty = crate::command_line_request(&args, books);
            let start = crate::launch_start(&args, empty, false, books, false, Some(&target), true)
                .unwrap();
            (Launch::new(start, reader), incoming)
        };
        let uris = |names: &[&str]| -> Vec<String> {
            names
                .iter()
                .map(|name| file_uri(&books.join(name)))
                .collect()
        };
        let paths = |names: &[&str]| -> Vec<PathBuf> {
            names.iter().map(|name| books.join(name)).collect()
        };

        // Cold: nothing runs the profile, so this launch does, with every
        // book. The first goes to the selected window and each other to a
        // window of its own.
        let (running, incoming) = finder();
        running.receive(uris(&["a.cbz"]));
        running.receive(uris(&["b.cbz", "pics"]));
        let request = running.begin().unwrap();
        assert_eq!(request.paths(), paths(&["a.cbz", "b.cbz", "pics"]));
        assert!(published.exists());
        let selected = app.update(|cx| selected_window(cx).unwrap());
        let before = windows(app).len();
        open(app, launch, &request, Target::Selected);
        assert_eq!(windows(app).len(), before + 2);
        assert!(title(app, selected).contains("a.cbz"));
        // A later Finder open reaches the running reader.
        running.receive(uris(&["d.cbz"]));
        assert_eq!(next(&incoming).paths(), paths(&["d.cbz"]));

        // Warm: another Finder launch hands every book to the one that runs
        // the profile, and they open as the cold launch's did.
        let (second, _) = finder();
        second.receive(uris(&["c.cbz", "d.cbz"]));
        assert_eq!(second.begin().unwrap_err(), ExitCode::SUCCESS);
        let handed = next(&incoming);
        assert_eq!(handed.paths(), paths(&["c.cbz", "d.cbz"]));
        let selected = app.update(|cx| selected_window(cx).unwrap());
        let before = windows(app).len();
        open(app, launch, &handed, Target::Selected);
        assert_eq!(windows(app).len(), before + 1);
        assert!(title(app, selected).contains("c.cbz"));
        assert!(title(app, windows(app).pop().unwrap()).contains("d.cbz"));
        // Opening the app itself asks for an empty window.
        let (third, _) = finder();
        assert_eq!(third.begin().unwrap_err(), ExitCode::SUCCESS);
        let empty = next(&incoming);
        assert!(empty.is_empty() && empty.new_window());
        drop(running);
        assert!(!published.exists());

        // A reader that runs alone holds the profile and takes no books. The
        // launch fails, naming them, and neither takes the profile nor
        // publishes itself.
        let alone = ProfileLock::take(&target.config_dir).unwrap();
        let (refused, nothing) = finder();
        refused.receive(uris(&["a.cbz", "b.cbz"]));
        assert_eq!(refused.begin().unwrap_err(), ExitCode::FAILURE);
        assert!(!published.exists() && nothing.is_empty());
        drop(alone);
        drop(refused);
        drop(ProfileLock::take(&target.config_dir).unwrap());
    }

    /// Answers the portal question from a script, and grants the folder the
    /// way a portal does when the answer is yes.
    struct Scripted {
        answers: Mutex<VecDeque<Result<Option<PathBuf>, PortalError>>>,
        asked: Arc<AtomicUsize>,
        grant: Box<dyn Fn(&Path) + Send + Sync>,
    }

    impl Chooser for Scripted {
        fn choose(&self, near: &Path, _: &mut App) -> Answer {
            self.asked.fetch_add(1, Ordering::SeqCst);
            let answer = self.answers.lock().unwrap().pop_front().unwrap();
            if matches!(answer, Ok(Some(_))) {
                (self.grant)(near);
            }
            Box::pin(async move { answer })
        }
    }

    #[cfg(unix)]
    fn set_mode(path: &Path, mode: u32) {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    /// Gives a folder its permissions back, so the temporary directory can go.
    #[cfg(unix)]
    struct Restore(PathBuf);

    #[cfg(unix)]
    impl Drop for Restore {
        fn drop(&mut self) {
            set_mode(&self.0, 0o700);
        }
    }

    /// A folder the program can enter but not list is what a Flatpak portal
    /// leaves around a picture it was given.
    #[cfg(unix)]
    fn flatpak_grant_and_revocation(directory: &Path) {
        let shots = directory.join("shots");
        std::fs::create_dir(&shots).unwrap();
        for name in ["a.png", "b.png"] {
            picture(&shots.join(name));
        }
        let _restore = Restore(shots.clone());
        set_mode(&shots, 0o300);
        assert!(
            std::fs::read_dir(&shots).is_err(),
            "the permission check needs a user that is not root"
        );

        let asked = Arc::new(AtomicUsize::new(0));
        let granted = shots.clone();
        let chooser = Scripted {
            answers: Mutex::new(VecDeque::from([
                Ok(Some(shots.clone())),
                Ok(Some(shots.clone())),
                Ok(None),
                Err(PortalError("no portal on the bus".to_owned())),
            ])),
            asked: Arc::clone(&asked),
            grant: Box::new(move |near| {
                assert_eq!(near, granted);
                set_mode(&granted, 0o700);
            }),
        };
        let mut launch = ReaderLaunch::default();
        launch.platform.sandbox = Sandbox::Flatpak;
        launch.platform.grants = Arc::new(Mutex::new(Grants::with_runtime_dir(
            directory.join("runtime"),
        )));
        launch.platform.chooser = Arc::new(chooser);
        let mut app = TestAppContext::single();
        app.update(|cx| launch.bind_open(cx));
        let image = shots.join("b.png");
        let open_alone = |app: &mut TestAppContext, window: Option<ReaderWindow>| {
            let target = window.map_or(Target::New, |window| Target::Window(window.window_id()));
            open(
                app,
                &launch,
                &request(OpenSource::Picker, &[&image], false),
                target,
            );
            let window = window.unwrap_or_else(|| windows(app).pop().unwrap());
            activate(app, window);
            window
        };
        let ask_for_siblings = |app: &mut TestAppContext, window: ReaderWindow| {
            app.simulate_keystrokes(window.into(), "alt-up");
            settle(app, window);
        };

        // The picture opens alone; asking for its folder asks the portal, near
        // that folder, and opens the folder on the same picture.
        let window = open_alone(&mut app, None);
        let alone = status(&app, window);
        assert!(matches!(alone, Some(Status::Open(_))));
        ask_for_siblings(&mut app, window);
        assert_eq!(asked.load(Ordering::SeqCst), 1);
        assert_eq!(
            status(&app, window),
            Some(Status::Open(shots.canonicalize().unwrap()))
        );
        assert!(
            title(&app, window).ends_with(" — b.png"),
            "{}",
            title(&app, window)
        );

        // The user withdraws the grant: the next try is a recoverable error in
        // the window, with no second question.
        set_mode(&shots, 0o300);
        let window = open_alone(&mut app, Some(window));
        ask_for_siblings(&mut app, window);
        assert_eq!(asked.load(Ordering::SeqCst), 1);
        assert_eq!(status(&app, window), Some(Status::Failed));
        let message = app.update(|cx| window.read(cx).unwrap().status_message().map(str::to_owned));
        assert!(
            message
                .as_deref()
                .is_some_and(|text| text.contains("was revoked")),
            "{message:?}"
        );

        // Opening the picture again asks again, and a fresh grant works.
        let window = open_alone(&mut app, Some(window));
        ask_for_siblings(&mut app, window);
        assert_eq!(asked.load(Ordering::SeqCst), 2);
        assert_eq!(
            status(&app, window),
            Some(Status::Open(shots.canonicalize().unwrap()))
        );

        // A user who declines leaves the picture as it was, and a portal that
        // fails is an error in the window.
        set_mode(&shots, 0o300);
        let window = open_alone(&mut app, Some(window));
        ask_for_siblings(&mut app, window);
        let window = open_alone(&mut app, Some(window));
        ask_for_siblings(&mut app, window);
        assert_eq!(asked.load(Ordering::SeqCst), 3);
        assert_eq!(status(&app, window), Some(alone.clone().unwrap()));
        ask_for_siblings(&mut app, window);
        assert_eq!(asked.load(Ordering::SeqCst), 4);
        assert_eq!(status(&app, window), Some(Status::Failed));
        let message = app.update(|cx| window.read(cx).unwrap().status_message().map(str::to_owned));
        assert!(
            message
                .as_deref()
                .is_some_and(|text| text.contains("no portal on the bus")),
            "{message:?}"
        );
        app.update(|cx| cx.shutdown());
    }

    #[test]
    fn cold_and_warm_book_opens_route_to_the_selected_window() {
        let directory = tempfile::tempdir().unwrap();
        let books = directory.path().join("books");
        std::fs::create_dir(&books).unwrap();
        for name in ["a.cbz", "b.cbz", "c.cbz", "d.cbz"] {
            std::fs::copy(sample(), books.join(name)).unwrap();
        }
        std::fs::create_dir(books.join("pics")).unwrap();
        picture(&books.join("pics/one.png"));
        std::fs::write(books.join("notes.txt"), "not a book").unwrap();

        let program = directory.path().join("program");
        std::fs::create_dir(&program).unwrap();
        let launch = portable(&program);
        let mut app = TestAppContext::single();
        app.update(|cx| launch.bind_open(cx));

        cold_and_warm_command_line_opens(&mut app, &launch, &books);
        picker_and_drop_dispatch(&mut app, &books);
        unload_reload_and_recovery(&mut app, &launch, &books);
        warm_handoff_reaches_the_selected_window(&mut app, &launch, &books);
        native_activation_smoke(&mut app, &launch, &books);
        finder_opens_reach_the_program_that_runs_the_profile(&mut app, &launch, &books);
        profiles_choose_where_files_live(directory.path());
        // The portable profile put its library beside the program.
        assert!(program.join("library.sqlite").exists());
        app.update(|cx| cx.shutdown());
        #[cfg(unix)]
        flatpak_grant_and_revocation(directory.path());
    }

    fn address(app: &TestAppContext, window: ReaderWindow) -> Option<PathBuf> {
        app.update(|cx| ActiveBooks::address(window.window_id(), cx))
    }

    /// `shots`, holding the pictures `a`, `b` and `c`, in `directory`.
    fn shots(directory: &Path) -> PathBuf {
        let shots = directory.join("shots");
        std::fs::create_dir_all(&shots).unwrap();
        for name in ["a.png", "b.png", "c.png"] {
            picture(&shots.join(name));
        }
        shots
    }

    /// Presses `keys` and returns the window title they lead to.
    fn press(app: &mut TestAppContext, window: ReaderWindow, keys: &str) -> String {
        app.simulate_keystrokes(window.into(), keys);
        settle(app, window);
        title(app, window)
    }

    #[test]
    fn reload_keeps_the_page_after_switching_to_localized_filename_order() {
        use lt_core::book_setting::{PageSortMode, SelectMode};
        use lt_i18n::Language;

        let directory = tempfile::tempdir().unwrap();
        let folder = directory.path().join("book");
        std::fs::create_dir(&folder).unwrap();
        for name in ["中.png", "阿 2.png", "阿 10.png"] {
            picture(&folder.join(name));
        }
        let mut launch = ReaderLaunch::default();
        launch.settings.language = Language::SimplifiedChinese;
        launch.settings.localized_filename_sort = true;
        launch.settings.default_book.sort_mode = PageSortMode::Entry;
        launch.settings.book_policy.sort_mode = SelectMode::Default;
        let mut app = TestAppContext::single();
        app.update(|cx| launch.bind_open(cx));
        open(
            &mut app,
            &launch,
            &request(OpenSource::CommandLine, &[&folder], true),
            Target::Selected,
        );
        let window = windows(&app).pop().unwrap();
        settle(&mut app, window);
        assert!(title(&app, window).ends_with(" — 1/3 — 中.png"));
        let filename = press(&mut app, window, "2");
        assert!(filename.ends_with(" — 3/3 — 中.png"), "{filename}");
        let before = root(&app, window);
        assert_eq!(press(&mut app, window, "f5"), filename);
        assert_ne!(root(&app, window), before);

        let descending = CommandId::SortPagesByNameDescending
            .spec()
            .invocation(None)
            .unwrap();
        app.update(|cx| {
            window
                .update(cx, |reader, window, cx| {
                    assert!(reader.dispatch_registered(descending, window, cx));
                })
                .unwrap();
        });
        settle(&mut app, window);
        let filename = title(&app, window);
        assert!(filename.ends_with(" — 1/3 — 中.png"), "{filename}");
        let selected = press(&mut app, window, "pagedown");
        assert!(selected.ends_with(" — 2/3 — 阿 10.png"), "{selected}");
        let before = root(&app, window);
        assert_eq!(press(&mut app, window, "f5"), selected);
        assert_eq!(
            app.update(|cx| window.read(cx).unwrap().book_setting().sort_mode),
            PageSortMode::FileNameDescending
        );
        assert_ne!(root(&app, window), before);

        app.update(|cx| cx.shutdown());
    }

    /// `window` shows the picture `path` as a book of its own.
    fn alone(app: &mut TestAppContext, window: ReaderWindow, path: &Path) {
        settle(app, window);
        let picture = path.canonicalize().unwrap();
        assert_eq!(status(app, window), Some(Status::Open(picture.clone())));
        assert_eq!(address(app, window).as_deref(), Some(path));
        let name = picture.file_name().unwrap().to_string_lossy();
        let shown = title(app, window);
        assert!(shown.ends_with(&format!(" — 1/1 — {name}")), "{shown}");
    }

    /// The middle picture of a folder, opened from the command line or
    /// dropped on a window, opens that folder on the picture, and the pages
    /// turn to the pictures on either side. The window then holds the folder:
    /// reload opens it again, the book commands step from it, and the library
    /// remembers it. The picture opened wins over the remembered page.
    #[test]
    fn a_picture_opens_its_folder_on_that_picture() {
        let directory = tempfile::tempdir().unwrap();
        let photos = directory.path().join("photos");
        let shots = shots(&photos);
        let middle = shots.join("b.png");
        // A folder beside the picture, and a sibling of its folder, for the
        // book commands to reach.
        std::fs::create_dir(shots.join("extras")).unwrap();
        picture(&shots.join("extras/extra.png"));
        std::fs::create_dir(photos.join("summer")).unwrap();
        picture(&photos.join("summer/sun.png"));
        let program = directory.path().join("program");
        std::fs::create_dir(&program).unwrap();
        let mut launch = portable(&program);
        launch.platform.sandbox = Sandbox::None;
        let mut app = TestAppContext::single();
        app.update(|cx| launch.bind_open(cx));
        let on_middle = |app: &mut TestAppContext, window| {
            settle(app, window);
            assert_eq!(
                status(app, window),
                Some(Status::Open(shots.canonicalize().unwrap()))
            );
            assert_eq!(address(app, window), Some(shots.clone()));
            assert_eq!(title(app, window), "Leafturn — shots — 2/3 — b.png");
        };

        open(
            &mut app,
            &launch,
            &request(OpenSource::CommandLine, &[&middle], false),
            Target::Selected,
        );
        let window = windows(&app).pop().unwrap();
        activate(&mut app, window);
        on_middle(&mut app, window);
        assert_eq!(
            press(&mut app, window, "pagedown"),
            "Leafturn — shots — 3/3 — c.png"
        );
        // Reload opens the folder again on its page, not the picture alone.
        assert_eq!(
            press(&mut app, window, "f5"),
            "Leafturn — shots — 3/3 — c.png"
        );
        assert_eq!(
            press(&mut app, window, "pageup pageup"),
            "Leafturn — shots — 1/3 — a.png"
        );
        // The next book is the folder's sibling, not one beside the picture.
        assert!(press(&mut app, window, "alt-pagedown").starts_with("Leafturn — summer — "));

        // A drop replaces that book. The folder is remembered on `a.png`, and
        // the picture dropped is where it opens.
        let dropped = vec![middle.clone()];
        app.update(|cx| {
            window
                .update(cx, |_, _, cx| cx.emit(PathsDropped(dropped)))
                .unwrap();
        });
        app.run_until_parked();
        assert_eq!(windows(&app), [window]);
        on_middle(&mut app, window);
        assert_eq!(
            press(&mut app, window, "pageup"),
            "Leafturn — shots — 1/3 — a.png"
        );
        assert_eq!(
            press(&mut app, window, "pagedown pagedown"),
            "Leafturn — shots — 3/3 — c.png"
        );

        // The folder itself opens where it was left, so the library keyed the
        // book by the folder.
        open(
            &mut app,
            &launch,
            &request(OpenSource::CommandLine, &[&shots], false),
            Target::Selected,
        );
        settle(&mut app, window);
        assert_eq!(title(&app, window), "Leafturn — shots — 3/3 — c.png");

        // A move asked for while the folder is still opening has no place to
        // step from yet, so it does nothing.
        app.update(|cx| {
            let request = request(OpenSource::CommandLine, &[&middle], false);
            launch
                .open_request(&request, Target::Window(window.window_id()), cx)
                .unwrap();
            launch.open_adjacent(CommandId::NextBook, window, cx);
        });
        on_middle(&mut app, window);
        app.update(|cx| cx.shutdown());
    }

    /// A picture's own path decides its folder and its page: a folder named
    /// like a picture is a folder, a path through `..` names the folder by its
    /// own name, and a picture of the same name in a subfolder of a recursive
    /// book is not the one opened.
    #[test]
    fn a_picture_path_names_its_folder_and_page() {
        let directory = tempfile::tempdir().unwrap();
        let photos = directory.path().join("photos");
        let shots = shots(&photos);
        picture(&photos.join("cover.png"));
        let named = shots.join("d.png");
        std::fs::create_dir(&named).unwrap();
        picture(&named.join("inside.png"));
        // `a/b.png` comes before `b.png` in the recursive listing.
        let deep = directory.path().join("deep");
        std::fs::create_dir_all(deep.join("a")).unwrap();
        picture(&deep.join("b.png"));
        picture(&deep.join("a/b.png"));
        let mut launch = ReaderLaunch::default();
        launch.platform.sandbox = Sandbox::None;
        let mut app = TestAppContext::single();
        app.update(|cx| launch.bind_open(cx));
        let open_from = |app: &mut TestAppContext, launch: &ReaderLaunch, path: &Path| {
            let request = request(OpenSource::CommandLine, &[path], false);
            open(app, launch, &request, Target::Selected);
            let window = windows(app).pop().unwrap();
            settle(app, window);
            window
        };

        let window = open_from(&mut app, &launch, &named);
        assert_eq!(
            status(&app, window),
            Some(Status::Open(named.canonicalize().unwrap()))
        );
        open_from(&mut app, &launch, &shots.join("../cover.png"));
        let canonical = photos.canonicalize().unwrap();
        assert_eq!(address(&app, window), Some(canonical.clone()));
        assert_eq!(status(&app, window), Some(Status::Open(canonical)));
        assert_eq!(title(&app, window), "Leafturn — photos — 1/1 — cover.png");

        let mut recursive = launch.clone();
        recursive.book.recursion = FolderRecursion::On;
        open_from(&mut app, &recursive, &deep.join("b.png"));
        assert_eq!(title(&app, window), "Leafturn — deep — 2/2 — b.png");
        app.update(|cx| cx.shutdown());
    }

    /// A picture whose folder cannot show it opens on its own: under Flatpak
    /// when it arrives through the document portal (or a symlink into it)
    /// until the user grants the folder, in a folder the reader cannot list,
    /// and through a link to a picture in another folder. A link beside its
    /// picture opens the folder on the picture it leads to.
    #[test]
    fn a_picture_whose_folder_cannot_be_listed_opens_alone() {
        let directory = tempfile::tempdir().unwrap();
        let runtime = directory.path().join("runtime");
        let portal_shots = shots(&runtime.join("doc/1a2b"));
        let portal_middle = portal_shots.join("b.png");
        let portal_other = shots(&runtime.join("doc/other"));
        let portal_other_middle = portal_other.join("b.png");
        let mut launch = ReaderLaunch::default();
        launch.platform.sandbox = Sandbox::Flatpak;
        launch.platform.grants = Arc::new(Mutex::new(Grants::with_runtime_dir(&runtime)));
        let mut app = TestAppContext::single();
        app.update(|cx| launch.bind_open(cx));
        let open_with = |app: &mut TestAppContext, launch: &ReaderLaunch, path: &Path| {
            let request = request(OpenSource::Picker, &[path], false);
            open(app, launch, &request, Target::Selected);
            let window = windows(app).pop().unwrap();
            activate(app, window);
            window
        };

        // A document-portal path sits in a folder that lists, but it is not
        // the user's: the picture stays alone, also on reload.
        let window = open_with(&mut app, &launch, &portal_middle);
        alone(&mut app, window, &portal_middle);
        press(&mut app, window, "f5");
        alone(&mut app, window, &portal_middle);
        // Once the user grants the folder, the picture opens with it, without
        // broadening to another document-portal path.
        launch
            .platform
            .grants
            .lock()
            .unwrap()
            .finish(&FileSystem, &portal_middle, Ok(Some(portal_shots.clone())))
            .unwrap();
        open_with(&mut app, &launch, &portal_middle);
        assert_eq!(title(&app, window), "Leafturn — shots — 2/3 — b.png");
        open_with(&mut app, &launch, &portal_other_middle);
        alone(&mut app, window, &portal_other_middle);

        #[cfg(unix)]
        {
            // A symlink outside the portal pointing at an ungranted portal
            // directory still opens alone under Flatpak.
            let link_to_portal = directory.path().join("portal-link");
            std::os::unix::fs::symlink(&portal_other, &link_to_portal).unwrap();
            let linked_picture = link_to_portal.join("b.png");
            open_with(&mut app, &launch, &linked_picture);
            alone(&mut app, window, &linked_picture);

            // An unlistable non-portal folder also stays alone under Flatpak.
            let locked = self::shots(&directory.path().join("locked"));
            let locked_middle = locked.join("b.png");
            let _restore_locked = Restore(locked.clone());
            set_mode(&locked, 0o300);
            assert!(
                std::fs::read_dir(&locked).is_err(),
                "the permission check needs a user that is not root"
            );
            open_with(&mut app, &launch, &locked_middle);
            alone(&mut app, window, &locked_middle);

            let shots = self::shots(directory.path());
            let middle = shots.join("b.png");
            let mut plain = launch.clone();
            plain.platform.sandbox = Sandbox::None;
            // A link beside its picture is the picture; one to a picture in
            // another folder is not a page of the folder it is in.
            let alias = shots.join("alias.png");
            std::os::unix::fs::symlink("b.png", &alias).unwrap();
            open_with(&mut app, &plain, &alias);
            settle(&mut app, window);
            assert_eq!(address(&app, window), Some(shots.clone()));
            assert_eq!(title(&app, window), "Leafturn — shots — 2/3 — b.png");
            // That folder holds a picture named like the link's target, which
            // is not the picture the link leads to.
            let elsewhere = directory.path().join("elsewhere");
            std::fs::create_dir(&elsewhere).unwrap();
            picture(&elsewhere.join("a.png"));
            picture(&elsewhere.join("b.png"));
            let link = elsewhere.join("link.png");
            std::os::unix::fs::symlink(&middle, &link).unwrap();
            open_with(&mut app, &plain, &link);
            alone(&mut app, window, &link);

            let _restore = Restore(shots.clone());
            set_mode(&shots, 0o300);
            assert!(
                std::fs::read_dir(&shots).is_err(),
                "the permission check needs a user that is not root"
            );
            open_with(&mut app, &plain, &middle);
            alone(&mut app, window, &middle);
        }
        app.update(|cx| cx.shutdown());
    }

    #[test]
    fn alt_up_asks_for_a_listable_document_portal_folder() {
        let directory = tempfile::tempdir().unwrap();
        let runtime = directory.path().join("runtime");
        let folder = runtime.join("doc/1a2b");
        std::fs::create_dir_all(&folder).unwrap();
        for name in ["a.png", "b.png", "c.png"] {
            picture(&folder.join(name));
        }
        let middle = folder.join("b.png");
        let asked = Arc::new(AtomicUsize::new(0));
        let granted = folder.clone();
        let mut launch = ReaderLaunch::default();
        launch.platform.sandbox = Sandbox::Flatpak;
        launch.platform.grants = Arc::new(Mutex::new(Grants::with_runtime_dir(&runtime)));
        launch.platform.chooser = Arc::new(Scripted {
            answers: Mutex::new(VecDeque::from([Ok(None), Ok(Some(folder.clone()))])),
            asked: Arc::clone(&asked),
            grant: Box::new(move |near| assert_eq!(near, granted)),
        });
        let mut app = TestAppContext::single();
        app.update(|cx| launch.bind_open(cx));
        open(
            &mut app,
            &launch,
            &request(OpenSource::Picker, &[&middle], false),
            Target::Selected,
        );
        let window = windows(&app).pop().unwrap();
        activate(&mut app, window);
        alone(&mut app, window, &middle);
        assert_eq!(asked.load(Ordering::SeqCst), 0);

        press(&mut app, window, "alt-up");
        assert_eq!(asked.load(Ordering::SeqCst), 1);
        alone(&mut app, window, &middle);
        assert!(!launch.platform.grants.lock().unwrap().covers(&folder));

        assert_eq!(
            press(&mut app, window, "alt-up"),
            "Leafturn — 1a2b — 2/3 — b.png"
        );
        assert_eq!(asked.load(Ordering::SeqCst), 2);
        assert_eq!(address(&app, window), Some(folder.clone()));
        assert!(launch.platform.grants.lock().unwrap().covers(&folder));
        app.update(|cx| cx.shutdown());
    }

    /// Under Flatpak, a picture in a listable folder outside the document
    /// portal (such as a `--filesystem` override) opens its folder on that
    /// picture and sees its neighbours without asking for a grant.
    #[test]
    fn a_picture_in_a_listable_non_portal_folder_opens_under_flatpak() {
        let directory = tempfile::tempdir().unwrap();
        let runtime = directory.path().join("runtime");
        std::fs::create_dir_all(runtime.join("doc")).unwrap();
        let photos = directory.path().join("photos");
        let shots = shots(&photos);
        let middle = shots.join("b.png");
        let nested = self::shots(&shots.join("nested"));
        let nested_middle = nested.join("b.png");
        std::fs::create_dir(photos.join("summer")).unwrap();
        picture(&photos.join("summer/sun.png"));

        let mut launch = ReaderLaunch::default();
        launch.platform.sandbox = Sandbox::Flatpak;
        launch.platform.grants = Arc::new(Mutex::new(Grants::with_runtime_dir(&runtime)));
        let asked = Arc::new(AtomicUsize::new(0));
        launch.platform.chooser = Arc::new(Scripted {
            answers: Mutex::new(VecDeque::new()),
            asked: Arc::clone(&asked),
            grant: Box::new(|_| {}),
        });
        let mut app = TestAppContext::single();
        app.update(|cx| launch.bind_open(cx));

        open(
            &mut app,
            &launch,
            &request(OpenSource::CommandLine, &[&middle], false),
            Target::Selected,
        );
        let window = windows(&app).pop().unwrap();
        activate(&mut app, window);
        settle(&mut app, window);

        assert!(!launch.platform.grants.lock().unwrap().covers(&shots));
        assert_eq!(
            status(&app, window),
            Some(Status::Open(shots.canonicalize().unwrap()))
        );
        assert_eq!(address(&app, window), Some(shots.clone()));
        assert_eq!(title(&app, window), "Leafturn — shots — 2/3 — b.png");
        assert_eq!(
            press(&mut app, window, "pagedown"),
            "Leafturn — shots — 3/3 — c.png"
        );
        assert_eq!(
            press(&mut app, window, "f5"),
            "Leafturn — shots — 3/3 — c.png"
        );
        assert_eq!(
            press(&mut app, window, "pageup pageup"),
            "Leafturn — shots — 1/3 — a.png"
        );
        assert!(press(&mut app, window, "alt-pagedown").starts_with("Leafturn — summer — "));

        // A deeper descendant non-portal folder also opens directly without a
        // grant.
        open(
            &mut app,
            &launch,
            &request(OpenSource::CommandLine, &[&nested_middle], false),
            Target::Window(window.window_id()),
        );
        settle(&mut app, window);
        assert_eq!(title(&app, window), "Leafturn — shots — 2/3 — b.png");
        assert_eq!(
            status(&app, window),
            Some(Status::Open(nested.canonicalize().unwrap()))
        );
        assert!(!launch.platform.grants.lock().unwrap().covers(&nested));

        #[cfg(unix)]
        {
            // A linked picture whose target is outside its containing
            // folder opens alone, even where its parent is listable.
            let alias = shots.join("alias.png");
            std::os::unix::fs::symlink(&nested_middle, &alias).unwrap();
            open(
                &mut app,
                &launch,
                &request(OpenSource::Picker, &[&alias], false),
                Target::Window(window.window_id()),
            );
            alone(&mut app, window, &alias);
            press(&mut app, window, "alt-up");
            assert_eq!(address(&app, window), Some(shots.clone()));

            let linked = directory.path().join("linked-shots");
            std::os::unix::fs::symlink(&shots, &linked).unwrap();
            let linked_middle = linked.join("b.png");
            open(
                &mut app,
                &launch,
                &request(OpenSource::CommandLine, &[&linked_middle], false),
                Target::Window(window.window_id()),
            );
            settle(&mut app, window);
            assert_eq!(title(&app, window), "Leafturn — linked-shots — 2/3 — b.png");
            assert_eq!(
                status(&app, window),
                Some(Status::Open(shots.canonicalize().unwrap()))
            );
        }

        assert_eq!(asked.load(Ordering::SeqCst), 0);
        app.update(|cx| cx.shutdown());
    }
}
