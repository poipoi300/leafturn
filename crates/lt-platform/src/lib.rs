//! Trash, reveal, file associations, clipboard, display profiles, printing and portals.
//! May use lt-core and native OS bindings.
//!
//! - [`activation`]: turning the strings a shell hands over (command-line
//!   arguments, `open-urls` events, `%U` expansions) into one ordered queue of
//!   paths.
//! - [`wheel`]: the user's pointer-wheel scroll setting.

pub mod activation;
pub mod wheel;

pub use activation::{ActivationError, ActivationQueue, parse_activation};
pub use wheel::{wheel_scroll_chars, wheel_scroll_lines};
