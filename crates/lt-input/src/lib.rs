//! Replayable input normalisation and gesture, long-press and drag recognition.
//! May use lt-core and lt-command. Window events are translated at the UI boundary.
//!
//! - [`chord`]: platform-neutral key chords with one canonical spelling.

pub mod chord;

pub use chord::{Chord, ChordError, Key, Modifiers, NamedKey};
