//! The reveal layer of a reader window: which of its edges are up.
//!
//! Each edge follows its [`lt_layout::window::EdgeSetting`]. A pinned edge
//! lays its bars and dock out beside the content; an overlay edge draws them
//! over the content and always shows; an auto-hide edge draws them over the
//! content while [`EdgeReveal`] says so. The window feeds the pointer, the
//! focus inside each edge and commands in, and wakes when a pending show or
//! hide comes due.

use std::{
    cell::Cell,
    collections::BTreeMap,
    rc::Rc,
    time::{Duration, Instant},
};

use gpui_kit::{Bounds, Pixels, Point, Size, Task};
use lt_layout::{
    Edge, EdgeReveal, RevealMode,
    reveal::{FocusObservation, PointerState, SidePanelHover, StateRequest},
    window::Reader,
};

/// Where an edge's overlay was last drawn, or `None` while it is not.
pub(super) type Drawn = Rc<Cell<Option<Bounds<Pixels>>>>;

/// The reveal state of a reader window's four edges.
pub struct EdgeChrome {
    /// The clock every deadline is measured on.
    epoch: Instant,
    edges: BTreeMap<Edge, EdgeReveal>,
    drawn: BTreeMap<Edge, Drawn>,
    /// The deadline the wake-up is set for.
    pub(super) due: Option<Duration>,
    /// Applies the pending show or hide when it comes due.
    pub(super) wake: Option<Task<()>>,
}

impl EdgeChrome {
    pub(super) fn new() -> Self {
        Self {
            epoch: Instant::now(),
            edges: BTreeMap::new(),
            drawn: Edge::ALL
                .into_iter()
                .map(|edge| (edge, Drawn::default()))
                .collect(),
            due: None,
            wake: None,
        }
    }

    pub(super) fn now(&self) -> Duration {
        self.epoch.elapsed()
    }

    /// Follows the reader's edge settings. An auto-hide edge reveals; the
    /// others always show. An edge whose timing changed starts afresh.
    /// Returns whether an edge came up or went away.
    pub(super) fn configure(&mut self, reader: &Reader) -> bool {
        let now = self.now();
        let mut changed = false;
        for edge in Edge::ALL {
            let setting = reader.edge(edge);
            let auto_hide = setting.mode == RevealMode::AutoHide;
            match self.edges.get_mut(&edge) {
                Some(reveal) if *reveal.config() == setting.reveal => {
                    if reveal.is_enabled() != auto_hide {
                        changed |= reveal.set_enabled(now, auto_hide).is_some();
                    }
                }
                _ => {
                    let reveal = EdgeReveal::new(edge, setting.reveal, auto_hide);
                    changed |= self
                        .edges
                        .insert(edge, reveal)
                        .is_none_or(|before| before.is_visible() != !auto_hide);
                }
            }
        }
        changed
    }

    /// Whether `edge` is up. An edge not configured yet shows.
    pub fn visible(&self, edge: Edge) -> bool {
        self.edges.get(&edge).is_none_or(EdgeReveal::is_visible)
    }

    /// Whether `edge` auto-hides.
    pub fn auto_hides(&self, edge: Edge) -> bool {
        self.edges.get(&edge).is_some_and(EdgeReveal::is_enabled)
    }

    /// The cell the overlay of `edge` records where it is drawn in.
    pub(super) fn drawn(&self, edge: Edge) -> Drawn {
        Rc::clone(&self.drawn[&edge])
    }

    /// Feeds a pointer at `position` in a window of `area`, or one that left
    /// the window, to every edge. Returns whether an edge came up or went
    /// away.
    pub(super) fn pointer(&mut self, position: Option<Point<Pixels>>, area: Size<Pixels>) -> bool {
        let now = self.now();
        let drawn = &self.drawn;
        let over = |edge: Edge| -> Option<Bounds<Pixels>> {
            let bounds = drawn[&edge].get()?;
            position.filter(|at| bounds.contains(at)).map(|_| bounds)
        };
        // A revealed side panel under the pointer, which the top and bottom
        // edges' conflict rule asks about.
        let side_panel = [Edge::Left, Edge::Right]
            .into_iter()
            .find_map(over)
            .zip(position)
            .map(|(bounds, at)| SidePanelHover {
                y: f32::from(at.y - bounds.top()),
                height: f32::from(bounds.size.height),
            });
        let mut changed = false;
        for (edge, reveal) in &mut self.edges {
            let pointer = PointerState {
                position: position
                    .map(|at| lt_layout::Point::new(f32::from(at.x), f32::from(at.y))),
                area: lt_layout::Size::new(f32::from(area.width), f32::from(area.height)),
                over_panel: over(*edge).is_some(),
                side_panel: side_panel.filter(|_| matches!(edge, Edge::Top | Edge::Bottom)),
            };
            changed |= reveal.pointer(now, &pointer).is_some();
        }
        changed
    }

    /// Feeds what holds the keyboard inside `edge`.
    pub(super) fn focus(&mut self, edge: Edge, focus: FocusObservation) -> bool {
        let now = self.now();
        self.edges
            .get_mut(&edge)
            .is_some_and(|reveal| reveal.focus(now, focus).is_some())
    }

    /// A key went down: each edge waiting to hide waits afresh, so typing
    /// keeps a revealed edge up (`IsAutoHideKeyDownDelay`).
    pub(super) fn key_down(&mut self) {
        let now = self.now();
        for reveal in self.edges.values_mut() {
            reveal.key_down(now);
        }
    }

    /// Shows, hides or flips `edge` once, as a command or `F6` asks.
    pub(super) fn request(&mut self, edge: Edge, request: StateRequest) -> bool {
        let now = self.now();
        self.edges.get_mut(&edge).is_some_and(|reveal| {
            let before = reveal.is_visible();
            reveal.visible_once(now, request) != before
        })
    }

    /// Applies whatever came due by `now`.
    pub(super) fn tick(&mut self, now: Duration) -> bool {
        let mut changed = false;
        for reveal in self.edges.values_mut() {
            changed |= reveal.tick(now).is_some();
        }
        changed
    }

    /// The earliest pending show or hide.
    pub(super) fn next_wakeup(&self) -> Option<Duration> {
        self.edges
            .values()
            .filter_map(EdgeReveal::next_wakeup)
            .min()
    }
}
