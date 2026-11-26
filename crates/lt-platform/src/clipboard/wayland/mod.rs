//! Image copy on Wayland, owned by Leafturn rather than the UI toolkit.
//!
//! GPUI's Wayland data source offers text only and claims the selection with
//! the last input serial, which a compositor ignores without a word once the
//! serial is stale. This writer avoids both problems:
//!
//! - It opens its own connection and claims the selection through a
//!   data-control protocol, `ext-data-control-v1` or the older
//!   `wlr-data-control-unstable-v1` (sway 1.11 and later offer both).
//!   Data-control takes no input serial, so
//!   a copy started by a command, a menu or a timer works the same as one
//!   started by a key press.
//! - A copy reports success only after the compositor echoes the new
//!   selection back (see `ownership`), so a refused copy is an error, never
//!   a silent no-op.
//! - A compositor without either data-control protocol fails at
//!   [`WaylandClipboard::connect`] with [`ClipboardError::Unsupported`]. A
//!   connection of our own has no focused surface and so no serial that
//!   `wl_data_device` would accept; the caller offers another route instead,
//!   such as saving the image to a file.
//!
//! One worker thread per clipboard serves every paste through non-blocking
//! pipes and stops when the handle is dropped.

use std::{
    ffi::OsStr,
    future::Future,
    io::{self, PipeWriter, Write},
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    pin::Pin,
    sync::{Arc, Mutex, PoisonError, mpsc},
    task::{Context, Poll, Waker},
    thread::{self, JoinHandle},
    time::Duration,
};

use crate::clipboard::ImagePng;

mod ownership;
mod transfer;
mod worker;

use worker::Command;

/// The data-control protocols a clipboard can claim the selection through.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DataControl {
    /// `ext-data-control-v1`, the standardised protocol.
    Ext,
    /// `wlr-data-control-unstable-v1`, its wlroots predecessor.
    Wlr,
}

/// How a clipboard connects and how long a copy may take to be confirmed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClipboardOptions {
    /// The protocols to use, most preferred first.
    pub protocols: Vec<DataControl>,
    /// How long a copy waits for the compositor to echo the new selection
    /// before it fails with [`ClipboardError::NotConfirmed`].
    pub confirm_timeout: Duration,
}

impl Default for ClipboardOptions {
    fn default() -> Self {
        Self {
            protocols: vec![DataControl::Ext, DataControl::Wlr],
            confirm_timeout: Duration::from_secs(2),
        }
    }
}

/// Why an image copy did not reach the clipboard.
#[derive(Debug, thiserror::Error)]
pub enum ClipboardError {
    /// The environment names no Wayland display.
    #[error("no Wayland display to copy to: {0}")]
    NoDisplay(&'static str),
    /// The display socket refused the connection or the handshake failed.
    #[error("cannot connect to the Wayland display: {0}")]
    Connect(String),
    /// The compositor offers neither data-control protocol, and a separate
    /// connection holds no input serial for `wl_data_device`.
    #[error(
        "the compositor offers no data-control protocol (ext-data-control-v1 or \
         wlr-data-control-unstable-v1), so the image cannot be copied"
    )]
    Unsupported,
    /// The compositor advertises no seat to own a selection on.
    #[error("the compositor has no seat to own a clipboard on")]
    NoSeat,
    /// The compositor did not make the copy the selection in time: it kept
    /// the previous owner, which is how a stale serial fails.
    #[error("the compositor kept the previous clipboard owner")]
    NotConfirmed,
    /// Another program took the clipboard before the copy was confirmed.
    #[error("another program took the clipboard before the copy was confirmed")]
    Replaced,
    /// A newer copy from this clipboard replaced this one first.
    #[error("a newer copy replaced this one before it was confirmed")]
    Superseded,
    /// The connection, the worker or the clipboard itself went away.
    #[error("the clipboard connection closed: {0}")]
    Disconnected(String),
}

/// The Wayland socket the environment names: `display` absolute as is,
/// otherwise inside `runtime_dir`, as libwayland resolves `WAYLAND_DISPLAY`.
///
/// # Errors
///
/// [`ClipboardError::NoDisplay`] when `display` is unset or empty, or when a
/// relative name has no runtime directory to live in.
pub fn socket_path(
    display: Option<&OsStr>,
    runtime_dir: Option<&OsStr>,
) -> Result<PathBuf, ClipboardError> {
    let display = display
        .filter(|name| !name.is_empty())
        .map(Path::new)
        .ok_or(ClipboardError::NoDisplay("WAYLAND_DISPLAY is not set"))?;
    if display.is_absolute() {
        return Ok(display.to_owned());
    }
    let runtime_dir = runtime_dir
        .filter(|dir| !dir.is_empty())
        .map(Path::new)
        .ok_or(ClipboardError::NoDisplay("XDG_RUNTIME_DIR is not set"))?;
    if !runtime_dir.is_absolute() {
        return Err(ClipboardError::NoDisplay(
            "XDG_RUNTIME_DIR is not an absolute path",
        ));
    }
    Ok(runtime_dir.join(display))
}

/// A connection that owns the clipboard for image copies.
///
/// Dropping it withdraws the current copy, gives pastes in flight up to a
/// second to finish, and joins the worker thread.
pub struct WaylandClipboard {
    commands: Option<mpsc::Sender<Command>>,
    wake: PipeWriter,
    worker: Option<JoinHandle<()>>,
    protocol: DataControl,
}

impl WaylandClipboard {
    /// Connects to the display named by `WAYLAND_DISPLAY`.
    ///
    /// Waits for one compositor round trip, so call it off the UI thread.
    ///
    /// # Errors
    ///
    /// See [`Self::connect_to`] and [`socket_path`].
    pub fn connect(options: &ClipboardOptions) -> Result<Self, ClipboardError> {
        let socket = socket_path(
            std::env::var_os("WAYLAND_DISPLAY").as_deref(),
            std::env::var_os("XDG_RUNTIME_DIR").as_deref(),
        )?;
        Self::connect_to(&socket, options)
    }

    /// Connects to the compositor listening on `socket`.
    ///
    /// Waits for one compositor round trip, so call it off the UI thread.
    ///
    /// # Errors
    ///
    /// [`ClipboardError::Connect`] when the socket or handshake fails,
    /// [`ClipboardError::Unsupported`] when the compositor offers none of
    /// `options.protocols`, and [`ClipboardError::NoSeat`] without a seat.
    pub fn connect_to(socket: &Path, options: &ClipboardOptions) -> Result<Self, ClipboardError> {
        let connect_error = |error: io::Error| ClipboardError::Connect(error.to_string());
        let stream = UnixStream::connect(socket).map_err(connect_error)?;
        let (worker, protocol) =
            worker::connect(stream, &options.protocols, options.confirm_timeout)?;
        let (wake_reader, wake) = io::pipe().map_err(connect_error)?;
        rustix::io::ioctl_fionbio(&wake_reader, true)
            .map_err(|error| connect_error(error.into()))?;
        rustix::io::ioctl_fionbio(&wake, true).map_err(|error| connect_error(error.into()))?;
        let (commands, received) = mpsc::channel();
        let worker = thread::Builder::new()
            .name("lt-wayland-clipboard".into())
            .spawn(move || worker.run(&received, &wake_reader))
            .map_err(connect_error)?;
        Ok(Self {
            commands: Some(commands),
            wake,
            worker: Some(worker),
            protocol,
        })
    }

    /// The protocol this clipboard claims the selection through.
    #[must_use]
    pub const fn protocol(&self) -> DataControl {
        self.protocol
    }

    /// Makes `image` the clipboard selection, served as `image/png` until
    /// another program or a later copy replaces it.
    ///
    /// Returns at once; the copy resolves once the compositor confirms it.
    pub fn copy_image(&self, image: ImagePng) -> PendingCopy {
        let (reply, pending) = completion();
        // A send to a stopped worker drops the reply, which fails the copy.
        if let Some(commands) = &self.commands
            && commands.send(Command::Copy(image, reply)).is_ok()
        {
            self.wake();
        }
        pending
    }

    fn wake(&self) {
        // A full pipe already holds a wake-up, so a refused write is fine.
        let _ = (&self.wake).write(&[1]);
    }
}

impl Drop for WaylandClipboard {
    fn drop(&mut self) {
        self.commands = None;
        self.wake();
        if let Some(worker) = self.worker.take() {
            // A panicked worker already failed its copies through `Reply`.
            let _ = worker.join();
        }
    }
}

impl std::fmt::Debug for WaylandClipboard {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("WaylandClipboard")
            .field("protocol", &self.protocol)
            .finish_non_exhaustive()
    }
}

#[derive(Default)]
struct Slot {
    result: Option<Result<(), ClipboardError>>,
    waker: Option<Waker>,
}

/// A copy waiting for the compositor; resolves once it took effect or failed.
#[must_use = "a copy's failure is only reported through its result"]
pub struct PendingCopy(Arc<Mutex<Slot>>);

impl Future for PendingCopy {
    type Output = Result<(), ClipboardError>;

    fn poll(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Self::Output> {
        let mut slot = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        match slot.result.take() {
            Some(result) => Poll::Ready(result),
            None => {
                slot.waker = Some(context.waker().clone());
                Poll::Pending
            }
        }
    }
}

impl std::fmt::Debug for PendingCopy {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PendingCopy")
            .finish_non_exhaustive()
    }
}

/// The worker's side of a [`PendingCopy`]. Dropping it unresolved fails the
/// copy, so a copy lost in a stopped worker still gets an answer.
pub(super) struct Reply(Option<Arc<Mutex<Slot>>>);

impl Reply {
    fn resolve(mut self, result: Result<(), ClipboardError>) {
        self.finish(result);
    }

    fn finish(&mut self, result: Result<(), ClipboardError>) {
        let Some(slot) = self.0.take() else { return };
        let waker = {
            let mut slot = slot.lock().unwrap_or_else(PoisonError::into_inner);
            slot.result = Some(result);
            slot.waker.take()
        };
        if let Some(waker) = waker {
            waker.wake();
        }
    }
}

impl Drop for Reply {
    fn drop(&mut self) {
        self.finish(Err(ClipboardError::Disconnected(
            "the clipboard worker stopped".into(),
        )));
    }
}

fn completion() -> (Reply, PendingCopy) {
    let slot = Arc::new(Mutex::new(Slot::default()));
    (Reply(Some(Arc::clone(&slot))), PendingCopy(slot))
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;

    use super::*;

    #[test]
    fn a_relative_display_lives_in_the_runtime_dir() {
        let path = socket_path(
            Some(OsStr::new("wayland-1")),
            Some(OsStr::new("/run/user/7")),
        )
        .unwrap();
        assert_eq!(path, Path::new("/run/user/7/wayland-1"));
    }

    #[test]
    fn an_absolute_display_needs_no_runtime_dir() {
        let path = socket_path(Some(OsStr::new("/tmp/compositor.sock")), None).unwrap();
        assert_eq!(path, Path::new("/tmp/compositor.sock"));
    }

    #[test]
    fn a_missing_display_or_runtime_dir_is_named() {
        let empty = OsString::new();
        for display in [None, Some(empty.as_os_str())] {
            let error = socket_path(display, Some(OsStr::new("/run/user/7"))).unwrap_err();
            assert_eq!(
                error.to_string(),
                "no Wayland display to copy to: WAYLAND_DISPLAY is not set"
            );
        }
        for runtime in [None, Some(empty.as_os_str())] {
            let error = socket_path(Some(OsStr::new("wayland-0")), runtime).unwrap_err();
            assert_eq!(
                error.to_string(),
                "no Wayland display to copy to: XDG_RUNTIME_DIR is not set"
            );
        }
        let error = socket_path(
            Some(OsStr::new("wayland-0")),
            Some(OsStr::new("relative/runtime")),
        )
        .unwrap_err();
        assert_eq!(
            error.to_string(),
            "no Wayland display to copy to: XDG_RUNTIME_DIR is not an absolute path"
        );
    }

    #[test]
    fn a_dropped_reply_fails_its_copy() {
        let (reply, pending) = completion();
        drop(reply);
        let error = pollster::block_on(pending).unwrap_err();
        assert_eq!(
            error.to_string(),
            "the clipboard connection closed: the clipboard worker stopped"
        );
    }

    #[test]
    fn a_reply_wakes_the_task_waiting_on_it() {
        let (reply, pending) = completion();
        let resolver = thread::spawn(move || {
            thread::sleep(Duration::from_millis(20));
            reply.resolve(Ok(()));
        });
        assert!(pollster::block_on(pending).is_ok());
        resolver.join().unwrap();
        let (_reply, pending) = completion();
        assert_eq!(format!("{pending:?}"), "PendingCopy { .. }");
    }

    #[test]
    fn an_inline_waker_can_repoll_without_deadlocking() {
        use std::task::Wake;

        struct InlineRepoll {
            pending: Mutex<Option<PendingCopy>>,
            outcome: Mutex<Option<Result<(), ClipboardError>>>,
        }

        impl Wake for InlineRepoll {
            fn wake(self: Arc<Self>) {
                let mut pending = self.pending.lock().unwrap().take().unwrap();
                let noop = Waker::noop();
                let mut cx = Context::from_waker(noop);
                if let Poll::Ready(result) = Pin::new(&mut pending).poll(&mut cx) {
                    *self.outcome.lock().unwrap() = Some(result);
                }
            }
        }

        let (reply, mut pending) = completion();
        let state = Arc::new(InlineRepoll {
            pending: Mutex::new(None),
            outcome: Mutex::new(None),
        });
        let waker = Waker::from(Arc::clone(&state));
        let mut cx = Context::from_waker(&waker);
        assert!(matches!(
            Pin::new(&mut pending).poll(&mut cx),
            Poll::Pending
        ));
        *state.pending.lock().unwrap() = Some(pending);
        reply.resolve(Ok(()));
        assert!(matches!(state.outcome.lock().unwrap().take(), Some(Ok(()))));
    }

    #[test]
    fn a_missing_socket_is_a_connect_error() {
        let directory = tempfile::tempdir().unwrap();
        let error = WaylandClipboard::connect_to(
            &directory.path().join("wayland-9"),
            &ClipboardOptions::default(),
        )
        .unwrap_err();
        assert!(matches!(error, ClipboardError::Connect(_)), "{error:?}");
    }
}
