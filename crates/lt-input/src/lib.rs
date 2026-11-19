//! Replayable input normalisation and gesture, long-press and drag recognition.
//! May use lt-core and lt-command. Window events are translated at the UI boundary.
//!
//! - [`chord`]: platform-neutral key chords with one canonical spelling.
//! - [`focus`]: the ring of focus regions that F6 cycles, and the binding
//!   scopes each region contributes.

pub mod chord;
pub mod focus;

pub use chord::{Chord, ChordError, Key, Modifiers, NamedKey};
pub use focus::{Direction, FocusError, FocusRing, RegionId, RegionSpec};
