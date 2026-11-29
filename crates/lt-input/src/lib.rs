//! Replayable input normalisation and gesture, long-press and drag recognition.
//! May use lt-core, lt-command and toml, for the keymap document. Window events
//! are translated at the UI boundary, and files are read and written by lt-settings.
//!
//! - [`chord`]: platform-neutral key chords with one canonical spelling.
//! - [`compose`]: an input method's preedit, commit and cancel in a text field.
//! - [`trigger`]: keys, clicks and wheel turns in NeeView's shortcut grammar.
//! - [`keymap`]: the preset defaults under sparse user overrides.
//! - [`keymap_file`]: those overrides as a sparse `keymap.toml` document.
//! - [`layer`]: a look pack's keymap with the user's changes over it.
//! - [`editor`]: the shortcut editor's rows, filter and one-trigger changes.
//! - [`mouse`]: clicks, double clicks and drags recognised from button events.
//! - [`drag`]: NeeView's drag actions, the keys that start them, and the
//!   steps of a drag in progress.
//! - [`wheel`]: wheel rotation counted into notches, with decay and a limit.
//! - [`pinch`]: a trackpad pinch's deltas counted into one magnification factor.
//! - [`router`]: one place that turns key, mouse and wheel events into commands.
//! - [`focus`]: the ring of focus regions that F6 cycles, and the binding
//!   scopes each region contributes.
//! - [`sequence`]: key sequences such as `Ctrl+K I`, which wait after a prefix.
//! - [`gesture`]: mouse gestures and tap zones in NeeView's spelling, and what
//!   a gesture in progress would do.
//! - [`tap_grid`]: the editable grid that places a tap in a zone, mirrored for
//!   right-to-left books.
//! - [`inspect`]: any input in one spelling, and the router's explanation of
//!   what it does, for the binding inspector and the which-key overlay.

pub mod chord;
pub mod compose;
pub mod drag;
pub mod editor;
pub mod focus;
pub mod gesture;
pub mod inspect;
pub mod keymap;
pub mod keymap_file;
pub mod layer;
pub mod mouse;
pub mod pinch;
pub mod router;
pub mod sequence;
pub mod tap_grid;
pub mod trigger;
pub mod wheel;

pub use chord::{Chord, ChordError, Key, Modifiers, NamedKey};
pub use compose::{Composition, Ime};
pub use drag::{
    ActiveDrag, DragActionError, DragActionId, DragCancel, DragCategory, DragEvent, DragKey,
    DragKeyError, DragKeymap, DragPhase,
};
pub use editor::{
    DragBinding, DragProposal, EditError, GestureBinding, Proposal, Resolution, Shortcut,
    ShortcutEditor, TapBinding,
};
pub use focus::{Direction, FocusError, FocusRing, RegionId, RegionSpec};
pub use gesture::{
    Gesture, GestureBuilder, GestureError, GestureHudState, GestureNext, Stroke, TapZone,
    TapZoneError,
};
pub use inspect::{
    Bound, Continuation, Explanation, Input, InputError, Next, Origin, Scope, ScopeReport,
    ScopeState, Shadowed, ShadowedBy, Verdict,
};
pub use keymap::{
    Assignment, Binding, Conflict, GestureConflict, GestureStep, Keymap, KeymapError, Overrides,
    Slot, TapConflict,
};
pub use layer::layered;
pub use router::{Context, InputRouter, Outcome, Scene};
pub use sequence::{KeySequence, SequenceError};
pub use tap_grid::{TapArea, TapRect, TapZoneGrid, TapZoneGridError};
pub use trigger::{Button, Buttons, MouseAction, MouseTrigger, Trigger, TriggerError, Wheel};
