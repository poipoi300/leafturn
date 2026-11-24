//! Replayable input normalisation and gesture, long-press and drag recognition.
//! May use lt-core, lt-command and toml, for the keymap document. Window events
//! are translated at the UI boundary, and files are read and written by lt-settings.
//!
//! - [`chord`]: platform-neutral key chords with one canonical spelling.
//! - [`compose`]: an input method's preedit, commit and cancel in a text field.
//! - [`trigger`]: keys, clicks and wheel turns in NeeView's shortcut grammar.
//! - [`keymap`]: the preset defaults under sparse user overrides.
//! - [`keymap_file`]: those overrides as a sparse `keymap.toml` document.
//! - [`editor`]: the shortcut editor's rows, filter and one-trigger changes.
//! - [`mouse`]: clicks, double clicks and drags recognised from button events.
//! - [`wheel`]: wheel rotation counted into notches, with decay and a limit.
//! - [`router`]: one place that turns key, mouse and wheel events into commands.
//! - [`focus`]: the ring of focus regions that F6 cycles, and the binding
//!   scopes each region contributes.

pub mod chord;
pub mod compose;
pub mod editor;
pub mod focus;
pub mod keymap;
pub mod keymap_file;
pub mod mouse;
pub mod router;
pub mod trigger;
pub mod wheel;

pub use chord::{Chord, ChordError, Key, Modifiers, NamedKey};
pub use compose::{Composition, Ime};
pub use editor::{EditError, Proposal, Resolution, Shortcut, ShortcutEditor};
pub use focus::{Direction, FocusError, FocusRing, RegionId, RegionSpec};
pub use keymap::{Assignment, Binding, Conflict, Keymap, KeymapError, Overrides, Slot};
pub use router::{Context, InputRouter, Outcome, Scene};
pub use trigger::{Button, Buttons, MouseAction, MouseTrigger, Trigger, TriggerError, Wheel};
