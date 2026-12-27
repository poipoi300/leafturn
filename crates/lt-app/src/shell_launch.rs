//! A launch the shell starts to open books. macOS Finder starts the program
//! with an empty command line and sends the books as open events once it
//! runs. Such a launch waits for those events before it decides who runs the
//! profile, so its books go where a command line's would: to this launch, to
//! the program that already runs the profile, or into the error that says
//! why neither took them.
//!
//! Every launch passes through here. One that already knows its books has
//! decided before the program starts, and opens later events at once.

use std::{
    cell::{Cell, RefCell},
    process::ExitCode,
};

use async_channel::Sender;
use lt_platform::{
    OpenRequest,
    instance::{InstanceLock, ProfileLock},
};

use crate::{Session, session};

/// Decides who runs the profile for the books the shell sent: this launch,
/// with the request it opens, or another program. `Err` is the exit code of
/// a launch with nothing to start, as `start_session` gives it.
pub(super) type Decide = Box<dyn FnOnce(&[String]) -> Result<(OpenRequest, Session), ExitCode>>;

/// How a launch starts.
pub(super) enum Start {
    /// The launch knows its books and who runs the profile.
    Ready(OpenRequest, Session),
    /// The launch waits for the shell's open events, then decides.
    AfterShell(Decide),
}

/// Whether a launch waits for the shell's open events before it decides. It
/// does where the shell sends its books that way (`events`), when its
/// command line names nothing and asks for nothing else: no `--blank`, no
/// measurement run, and nothing that keeps it from handing its books over.
pub(super) fn waits(
    events: bool,
    request: &OpenRequest,
    blank: bool,
    probing: bool,
    alone: bool,
) -> bool {
    events && request.is_empty() && !blank && !probing && !alone
}

/// A launch, from the program's start to its end.
pub(super) struct Launch {
    /// Decides for a launch that waits for the shell's books, until it does.
    decide: Cell<Option<Decide>>,
    state: RefCell<State>,
    /// The reader's queue of requests that arrive while it runs.
    reader: Sender<OpenRequest>,
}

enum State {
    /// The shell's books wait for the launch to decide.
    Waiting(Vec<String>),
    /// The reader runs here and holds the profile, and its published address
    /// while it has one. The request it starts with waits for it to begin;
    /// later books go to its queue.
    Reading {
        request: Option<OpenRequest>,
        _instance: Option<InstanceLock>,
        _profile: Option<ProfileLock>,
    },
}

impl Launch {
    /// A launch that starts as `start` says. A launch that runs the profile
    /// starts receiving later launches' books into `reader` at once, so they
    /// need not wait for the program's windows.
    pub(super) fn new(start: Start, reader: Sender<OpenRequest>) -> Self {
        let (decide, state) = match start {
            Start::Ready(request, session) => {
                (None, Self::reading(Some(request), session, &reader))
            }
            Start::AfterShell(decide) => (Some(decide), State::Waiting(Vec::new())),
        };
        Self {
            decide: Cell::new(decide),
            state: RefCell::new(state),
            reader,
        }
    }

    fn reading(
        request: Option<OpenRequest>,
        session: Session,
        reader: &Sender<OpenRequest>,
    ) -> State {
        let Session { primary, profile } = session;
        let instance = primary.map(|primary| {
            if let Err(error) = session::listen(primary.server, reader.clone()) {
                eprintln!("Could not listen for a second launch — {error}");
            }
            primary.lock
        });
        State::Reading {
            request,
            _instance: instance,
            _profile: profile,
        }
    }

    /// Takes the books a shell open event carries.
    pub(super) fn receive(&self, urls: Vec<String>) {
        match &mut *self.state.borrow_mut() {
            State::Waiting(waiting) => waiting.extend(urls),
            State::Reading { .. } => session::open_urls(&urls, &self.reader),
        }
    }

    /// Decides who runs the profile, once the shell's launch events are in,
    /// and gives the request this launch starts with. `Err` is the exit code
    /// of a launch that has nothing to start, which then ends at once: books
    /// that would arrive later have nowhere to go.
    pub(super) fn begin(&self) -> Result<OpenRequest, ExitCode> {
        let urls = match &mut *self.state.borrow_mut() {
            State::Reading { request, .. } => {
                return Ok(request.take().expect("a launch begins once"));
            }
            State::Waiting(urls) => std::mem::take(urls),
        };
        // Without holding the state: a decision takes locks and may wait on
        // another program.
        let decide = self.decide.take().expect("a waiting launch decides once");
        let (request, session) = decide(&urls)?;
        let reading = Self::reading(None, session, &self.reader);
        // Were a book to arrive while it decided, it goes where later ones do.
        if let State::Waiting(late) = self.state.replace(reading)
            && !late.is_empty()
        {
            self.receive(late);
        }
        Ok(request)
    }
}

/// The `file:` URI a shell sends for `path`, percent-encoded.
#[cfg(test)]
pub(crate) fn file_uri(path: &std::path::Path) -> String {
    let text = path.to_string_lossy().replace('\\', "/");
    let mut out = String::from(if text.starts_with('/') {
        "file://"
    } else {
        "file:///"
    });
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"/:._-~".contains(&byte) {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// The books a request names, for a message.
pub(super) fn books(request: &OpenRequest) -> String {
    request
        .paths()
        .iter()
        .map(|path| path.display().to_string())
        .chain(request.rejected().iter().map(|(text, _)| text.clone()))
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use std::{path::PathBuf, rc::Rc};

    use lt_platform::{ActivationQueue, OpenSource, open_request_from_shell_urls};

    use super::*;

    /// The `file:` URIs Finder sends for books under a directory that is
    /// absolute on every platform.
    fn urls(names: &[&str]) -> Vec<String> {
        books_in(names).iter().map(|path| file_uri(path)).collect()
    }

    fn shell(urls: &[String]) -> OpenRequest {
        open_request_from_shell_urls(urls, &std::env::temp_dir(), false)
    }

    fn paths(request: &OpenRequest) -> Vec<PathBuf> {
        request.paths().to_vec()
    }

    fn books_in(names: &[&str]) -> Vec<PathBuf> {
        names
            .iter()
            .map(|name| std::env::temp_dir().join(name))
            .collect()
    }

    #[test]
    fn only_an_empty_launch_that_may_hand_over_waits_for_the_shell() {
        let empty = OpenRequest::new(OpenSource::CommandLine, ActivationQueue::default(), false);
        let named = shell(&urls(&["a.cbz"]));
        assert!(waits(true, &empty, false, false, false));
        // Where the shell names its books on the command line, nothing waits.
        assert!(!waits(false, &empty, false, false, false));
        assert!(!waits(true, &named, false, false, false));
        assert!(!waits(true, &empty, true, false, false));
        assert!(!waits(true, &empty, false, true, false));
        assert!(!waits(true, &empty, false, false, true));
    }

    #[test]
    fn a_launch_that_knows_its_books_opens_later_ones_at_once() {
        let (reader, incoming) = async_channel::unbounded();
        let request = shell(&urls(&["a.cbz"]));
        let launch = Launch::new(Start::Ready(request, Session::default()), reader);
        launch.receive(urls(&["b.cbz"]));
        assert_eq!(paths(&incoming.try_recv().unwrap()), books_in(&["b.cbz"]));
        assert_eq!(paths(&launch.begin().unwrap()), books_in(&["a.cbz"]));
    }

    #[test]
    fn the_shell_books_wait_for_the_decision_and_later_ones_go_to_the_reader() {
        let asked = Rc::new(Cell::new(0));
        let counted = Rc::clone(&asked);
        let decide: Decide = Box::new(move |urls| {
            counted.set(counted.get() + 1);
            Ok((shell(urls), Session::default()))
        });
        let (reader, incoming) = async_channel::unbounded();
        let launch = Launch::new(Start::AfterShell(decide), reader);
        // Finder may send one open in more than one event.
        launch.receive(urls(&["a.cbz"]));
        launch.receive(urls(&["b.cbz", "c.cbz"]));
        assert_eq!(asked.get(), 0);
        assert!(incoming.is_empty());
        let request = launch.begin().unwrap();
        assert_eq!(asked.get(), 1);
        assert_eq!(paths(&request), books_in(&["a.cbz", "b.cbz", "c.cbz"]));
        launch.receive(urls(&["d.cbz"]));
        assert_eq!(paths(&incoming.try_recv().unwrap()), books_in(&["d.cbz"]));
        assert_eq!(asked.get(), 1);
    }

    #[test]
    fn books_that_arrive_while_the_launch_decides_follow_the_decision() {
        let launch: Rc<RefCell<Option<Rc<Launch>>>> = Rc::default();
        let during = Rc::clone(&launch);
        let decide: Decide = Box::new(move |urls| {
            let launch = during.borrow().clone().unwrap();
            launch.receive(self::urls(&["b.cbz"]));
            Ok((shell(urls), Session::default()))
        });
        let (reader, incoming) = async_channel::unbounded();
        let deciding = Rc::new(Launch::new(Start::AfterShell(decide), reader));
        *launch.borrow_mut() = Some(Rc::clone(&deciding));
        deciding.receive(urls(&["a.cbz"]));
        assert_eq!(paths(&deciding.begin().unwrap()), books_in(&["a.cbz"]));
        assert_eq!(paths(&incoming.try_recv().unwrap()), books_in(&["b.cbz"]));
        launch.borrow_mut().take();
    }

    #[test]
    fn a_launch_that_hands_its_books_over_opens_none() {
        let decide: Decide = Box::new(|_| Err(ExitCode::SUCCESS));
        let (reader, incoming) = async_channel::unbounded();
        let launch = Launch::new(Start::AfterShell(decide), reader);
        launch.receive(urls(&["a.cbz"]));
        assert_eq!(launch.begin().unwrap_err(), ExitCode::SUCCESS);
        assert!(incoming.is_empty());
    }

    #[test]
    fn a_message_names_every_book_a_request_carries() {
        let mut sent = urls(&["a b.cbz"]);
        sent.push("https://example.com/c.cbz".to_owned());
        let named = books_in(&["a b.cbz"])[0].display().to_string();
        assert_eq!(
            books(&shell(&sent)),
            format!("{named}, https://example.com/c.cbz")
        );
    }
}
