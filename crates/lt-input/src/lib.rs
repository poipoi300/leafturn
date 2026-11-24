//! Replayable input normalisation and gesture, long-press and drag recognition.
//! May use lt-core and lt-command. Window events are translated at the UI boundary.
//!
//! - [`chord`]: platform-neutral key chords with one canonical spelling.
//! - [`trigger`]: keys, clicks and wheel turns in NeeView's shortcut grammar.
//! - [`keymap`]: the preset defaults under sparse user overrides.
//! - [`mouse`]: clicks, double clicks and drags recognised from button events.
//! - [`wheel`]: wheel rotation counted into notches, with decay and a limit.
//! - [`router`]: one place that turns key, mouse and wheel events into commands.
//! - [`focus`]: the ring of focus regions that F6 cycles, and the binding
//!   scopes each region contributes.

pub mod chord;
pub mod focus;
pub mod keymap;
pub mod mouse;
pub mod router;
pub mod trigger;
pub mod wheel;

pub use chord::{Chord, ChordError, Key, Modifiers, NamedKey};
pub use focus::{Direction, FocusError, FocusRing, RegionId, RegionSpec};
pub use keymap::{Assignment, Binding, Conflict, Keymap, KeymapError, Overrides, Slot};
pub use router::{Context, InputRouter, Outcome, Scene};
pub use trigger::{Button, Buttons, MouseAction, MouseTrigger, Trigger, TriggerError, Wheel};
