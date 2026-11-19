//! The data model for bars, docks, reveal layers and workspaces.
//! May use lt-core and headless data crates.
//!
//! Everything here is plain data and pure state machines. The UI crates
//! translate window-system events into these types and apply the results.
//!
//! - [`geometry`]: logical-pixel points, sizes and rectangles.
//! - [`reveal`]: the pinned, overlay and auto-hide edge modes, with the timing
//!   and hit-test rules ported from NeeView's `AutoHideBehavior`.
//! - [`dock`]: the split and tab tree that hosts panels.
//! - [`window`]: windows, floating panels, and detach and re-attach.
//! - [`monitors`]: restoring a saved window placement onto the current monitors.
//! - [`persist`]: the versioned TOML dump and load.

pub mod dock;
pub mod geometry;
pub mod monitors;
pub mod persist;
pub mod reveal;
pub mod window;

pub use dock::{Axis, DockTree, PanelId, Slot};
pub use geometry::{Edge, Point, Rect, Size};
pub use monitors::{Monitor, MonitorId, PlacementPolicy, RestoredPlacement};
pub use reveal::{ConflictMode, EdgeReveal, FocusLockMode, RevealConfig, RevealMode};
pub use window::{DockSide, Layout, Region, WindowId, WindowLayout};
