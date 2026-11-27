//! The data model for bars, docks, reveal layers and workspaces.
//! May use lt-core and headless data crates.
//!
//! Everything here is plain data, pure state machines and the small amount of
//! file handling that keeps a layout on disk. The UI crates translate
//! window-system events into these types and apply the results.
//!
//! The layout has three layers. Bars ([`bars`]) are ordered item lists along
//! the window edges. Docks ([`dock`], [`window`]) hold the panels ([`panel`])
//! in split and tab trees, in reader windows and floating windows. The reveal
//! layer ([`reveal`]) makes each edge pinned, overlaid or auto-hidden.
//! Workspaces ([`workspace`]) keep one layout per window state, and
//! [`persist`] keeps them in `layouts/*.toml`.
//!
//! - [`geometry`]: logical-pixel points, sizes and rectangles.
//! - [`panel`]: the panels Leafturn docks and their stable identities.
//! - [`bars`]: bars and the items on them.
//! - [`reveal`]: the pinned, overlay and auto-hide edge modes, with the timing
//!   and hit-test rules ported from NeeView's `AutoHideBehavior`, and the
//!   page slider's overlay rule.
//! - [`dock`]: the split and tab tree that hosts panels.
//! - [`window`]: windows, floating panels, and moving panels between them.
//! - [`drag`]: tearing a dragged tab off into a floating window.
//! - [`monitors`]: restoring a saved window placement onto the current monitors.
//! - [`workspace`]: the four built-in workspace presets.
//! - [`persist`]: the versioned TOML dump and load, and the layout directory.

pub mod bars;
pub mod dock;
pub mod drag;
pub mod geometry;
pub mod monitors;
pub mod panel;
pub mod persist;
pub mod reveal;
pub mod window;
pub mod workspace;

pub use bars::{Bar, BarId, BarItem, Bars};
pub use dock::{Axis, DockTree, PanelId, Slot};
pub use geometry::{Edge, Point, Rect, Size};
pub use monitors::{Monitor, MonitorId, PlacementPolicy, RestoredPlacement, WindowState};
pub use panel::PanelKind;
pub use persist::{LayoutStore, Origin, Restored};
pub use reveal::{
    ChromePlacement, ConflictMode, EdgeReveal, FocusLockMode, RevealConfig, RevealMode,
    SliderOverlay,
};
pub use window::{DockSide, FocusTarget, Layout, Place, Region, WindowId, WindowLayout};
pub use workspace::{Preset, StateLayout};
