//! Docking side panels, the auto-hide reveal layer, floating windows, tab
//! drag-out and workspaces, over GPUI Kit's dock.
//!
//! [`DockHost`] keeps the `lt-layout` model of every window of the active
//! workspace and realises it: a reader window holds the page view and the
//! docks, and each floating window holds one panel. Kit owns the live docks;
//! before any edit or save the host reads them back into the model, so the
//! two cannot drift.
//!
//! - `bridge`: Kit's dock state to and from the model.
//! - [`panels`]: the dockable panels, one entity per
//!   [`PanelKind`](lt_layout::PanelKind). The page view panel shows the
//!   host's main view.
//! - [`chrome`]: the reveal layer. An edge in overlay or auto-hide mode
//!   keeps its Kit dock closed and draws its bars and dock over the content
//!   instead, revealed as `lt_layout::reveal` decides.
//! - [`windows`]: the window roots: bars, the dock area, the reveal layer,
//!   `F6`, and tearing a dragged tab off into a floating window.
//! - [`host`]: workspaces and window states, saving, moving panels between
//!   windows, and the `F6` ring across windows, which a page view with
//!   regions of its own (`ReaderView::set_hands_off_f6`) joins.

mod bridge;
pub mod chrome;
pub mod host;
pub mod panels;
pub mod windows;

pub use chrome::EdgeChrome;
pub use host::{AutoHideHook, DockHost};
pub use panels::DockPanel;
pub use windows::{DockWindow, DraggedBar, FloatWindow, shows_page_view};

#[cfg(test)]
mod tests;
