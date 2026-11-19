//! Trash, reveal, file associations, clipboard, display profiles, printing and portals.
//! May use lt-core and native OS bindings.
//!
//! - [`activation`]: turning the strings a shell hands over (command-line
//!   arguments, `open-urls` events, `%U` expansions) into one ordered queue of
//!   paths.

pub mod activation;

pub use activation::{ActivationError, ActivationQueue, parse_activation};
