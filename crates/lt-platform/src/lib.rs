//! Trash, reveal, file associations, clipboard, display profiles, printing and portals.
//! May use lt-core and native OS bindings.
//!
//! - [`activation`]: turning the strings a shell hands over (command-line
//!   arguments, `open-urls` events, `%U` expansions) into one ordered queue of
//!   paths.
//! - [`instance`]: one running program per profile, and the hand-off of a
//!   second launch's arguments to it.
//! - [`profile`]: where a native or portable profile keeps its files.
//! - [`grant`]: the sandbox's folder grants, behind a portal trait.
//! - [`open`]: the recoverable ways opening a book fails.
//! - [`wheel`]: the user's pointer-wheel scroll setting.
//! - [`print`]: cross-platform OS print dispatch without shell invocation.
//! - [`external_app`]: parameterised external-application launch rules and
//!   private read-only temp extraction for archive-backed pages.

pub mod activation;
pub mod external_app;
pub mod grant;
pub mod instance;
pub mod open;
pub mod print;
pub mod profile;
pub mod wheel;

pub use activation::{ActivationError, ActivationQueue, OpenRequest, OpenSource, parse_activation};
pub use open::OpenError;
pub use wheel::{wheel_scroll_chars, wheel_scroll_lines};
