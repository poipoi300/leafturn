//! Trash, reveal, file associations, clipboard, display profiles, printing and portals.
//! May use lt-core and native OS bindings.
//!
//! - [`clipboard`]: validated clipboard content and the owned Wayland image
//!   copy that GPUI lacks.
//! - [`activation`]: turning the strings a shell hands over (command-line
//!   arguments, `open-urls` events, `%U` expansions) into one ordered queue of
//!   paths.
//! - [`allocator`]: the C allocator's process-wide settings.
//! - [`instance`]: one running program per profile, the hand-off of a
//!   second launch's arguments to it, and the lock that gives one session at
//!   a time the profile's settings and library.
//! - [`lock_file`]: the private lock files a profile keeps, which other
//!   users of a shared profile directory can neither hold nor link
//!   elsewhere. lt-settings and lt-script take theirs here, and use nothing
//!   else from this crate.
//! - [`notice`]: startup messages the user must act on, shown in an alert
//!   when nothing carries standard error to a person.
//! - [`profile`]: where a native or portable profile keeps its files.
//! - [`grant`]: the sandbox's folder grants, behind a portal trait.
//! - [`open`]: the recoverable ways opening a book fails.
//! - [`wheel`]: the user's pointer-wheel scroll setting.
//! - [`window_move`]: handing a window to the window system to move, where
//!   GPUI cannot.
//! - [`print`]: cross-platform OS print dispatch without shell invocation.
//! - [`external_app`]: parameterised external-application launch rules and
//!   private read-only temp extraction for archive-backed pages.

pub mod activation;
pub mod allocator;
pub mod associations;
pub mod clipboard;
pub mod external_app;
pub mod grant;
pub mod instance;
pub mod lock_file;
pub mod notice;
pub mod open;
pub mod print;
pub mod profile;
pub mod wheel;
pub mod window_move;

/// The reverse-DNS identifier the desktop entry, the AppStream metadata, the
/// Flatpak and every window's Wayland `app_id` and X11 `WM_CLASS` share, so a
/// shell matches a window to its launcher.
pub const APP_ID: &str = "io.github.poipoi300.Leafturn";

pub use activation::{
    ActivationError, ActivationQueue, OpenRequest, OpenSource, open_request_from_shell_urls,
    parse_activation,
};
pub use open::OpenError;
pub use wheel::{wheel_scroll_chars, wheel_scroll_lines};
