//! The data model for bars, docks, reveal layers and workspaces.
//! May use lt-core and headless data crates.
//!
//! Everything here is plain data and pure state machines. The UI crates
//! translate window-system events into these types and apply the results.
//!
//! - [`geometry`]: logical-pixel points, sizes and rectangles.
//! - [`reveal`]: the pinned, overlay and auto-hide edge modes, with the timing
//!   and hit-test rules ported from NeeView's `AutoHideBehavior`.

pub mod geometry;
pub mod reveal;

pub use geometry::{Edge, Point, Rect, Size};
pub use reveal::{ConflictMode, EdgeReveal, FocusLockMode, RevealConfig, RevealMode};
