//! What the reader tells assistive technology, and how the keyboard moves
//! between its regions (PLAN §8.5).
//!
//! The viewport is an image node named for the pages it shows, "Page 3 of
//! 10, c.png". A polite live region repeats that name once for each page
//! change that completes: a frame for the newest command that shows other
//! pages than the one settled on. Stale frames, a sharper copy of the pages
//! on screen, a turn refused at the book's end and the pages a slider drag
//! passes over say nothing; the drag says where it ends.
//!
//! F6 and Shift+F6 move the keyboard between the regions on screen: the
//! toolbar, the page, the page slider, the filmstrip, the page list and the
//! recent books. Escape in any of them returns the keyboard to the page, as
//! `window.focus.reader` does, and neither moves the reading cursor. When
//! the keyboard arrives at the page it draws a ring of two bands, ink outside
//! the chrome surface, far enough apart that one stands out over any page
//! (WCAG technique C40). Reading with the keyboard puts the ring away, so it
//! never frames the art for long.
//!
//! GPUI 0.3.12 drops the accessibility nodes of a cached view from every
//! frame that reuses it (the `gpui_drops_a_cached_views_nodes_on_a_partial_redraw`
//! test reproduces this). Spike A lost the viewer that way inside Kit's dock.
//! The reader therefore draws every accessible node from views that render
//! each frame and caches none of them, so a redraw of one part of the window
//! never takes the rest out of the tree.

use std::num::NonZeroUsize;

use gpui_kit::{
    App, Bounds, Element, ElementId, GlobalElementId, InspectorElementId, IntoElement, LayoutId,
    Pixels, Role, Style, Window, accesskit, px,
};
use lt_core::{page_order::PageHandle, spread::PagePortion};
use lt_input::{Direction, FocusRing, RegionId, RegionSpec};

use super::ReaderView;

/// One page the viewport shows.
pub(super) struct Shown<'a> {
    pub index: usize,
    pub portion: PagePortion,
    /// The page's file name, or `None` when it failed to load.
    pub name: Option<&'a str>,
    /// The occurrence in the book's listing, which outlasts a sort.
    pub page: Option<PageHandle>,
}

/// The viewport's accessible name: "Page 3 of 10, c.png", "Pages 3 and 4 of
/// 10, c.png and d.png" for a spread, in book order, and the half of a
/// divided page. A page that failed to load says so in place of its name.
pub(super) fn describe(count: NonZeroUsize, shown: &[Shown<'_>]) -> Option<String> {
    let mut pages: Vec<&Shown<'_>> = shown.iter().collect();
    pages.sort_by_key(|page| page.index);
    pages.dedup_by_key(|page| page.index);
    let part = |page: &Shown<'_>| {
        let name = page.name.map_or_else(
            || "not loaded".into(),
            |name| name.replace(char::is_control, "�"),
        );
        match page.portion {
            PagePortion::Whole => name,
            PagePortion::Left => format!("{name}, left half"),
            PagePortion::Right => format!("{name}, right half"),
        }
    };
    match pages.as_slice() {
        [] => None,
        [page] => Some(format!(
            "Page {} of {count}, {}",
            page.index + 1,
            part(page)
        )),
        [first, .., last] => Some(format!(
            "Pages {} and {} of {count}, {} and {}",
            first.index + 1,
            last.index + 1,
            part(first),
            part(last),
        )),
    }
}

/// The viewport's name before a book has a page to show.
pub(super) const NO_PAGE: &str = "Page view, no page";

/// One page of a frame: its occurrence when the book lists them, so a sort
/// that moves it is not a change and one that puts another page in its
/// place is, else its ordinal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Page {
    Listed(PageHandle),
    At(usize),
}

/// The pages a frame shows, in book order: what makes it a different frame
/// from another, however sharp its pixels.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Pages {
    count: NonZeroUsize,
    pages: Vec<(Page, PagePortion)>,
}

impl Pages {
    fn new(count: NonZeroUsize, shown: &[Shown<'_>]) -> Self {
        let mut shown: Vec<_> = shown.iter().collect();
        shown.sort_unstable_by_key(|page| page.index);
        let pages = shown
            .into_iter()
            .map(|page| {
                (
                    page.page.map_or(Page::At(page.index), Page::Listed),
                    page.portion,
                )
            })
            .collect();
        Self { count, pages }
    }
}

/// The polite announcements of completed page changes.
#[derive(Default)]
pub(super) struct Announcer {
    /// The pages on screen, and their description.
    shown: Option<(Pages, String)>,
    /// The pages last settled on: announced, or the book's first frame.
    settled: Option<Pages>,
    /// What the live region says.
    spoken: Option<String>,
}

impl Announcer {
    /// A frame for the newest command is on screen, described as
    /// `description`. A sharper copy of the frame already settled on says
    /// nothing, and neither does a book's first frame: focus on the page
    /// names it. While `scrubbing`, the frames on the way wait for
    /// [`Self::settle`].
    pub fn show(
        &mut self,
        count: NonZeroUsize,
        shown: &[Shown<'_>],
        description: &str,
        scrubbing: bool,
    ) {
        self.shown = Some((Pages::new(count, shown), description.to_owned()));
        if !scrubbing {
            self.settle();
        }
    }

    /// Discards a scrubbed frame when its destination is still loading.
    pub fn wait_for_page(&mut self) {
        self.shown = None;
    }

    /// Settles on the frame on screen, announcing it if it is a change.
    pub fn settle(&mut self) {
        let Some((pages, description)) = &self.shown else {
            return;
        };
        if self
            .settled
            .as_ref()
            .is_some_and(|settled| settled != pages)
        {
            self.spoken = Some(description.clone());
        }
        self.settled = Some(pages.clone());
    }

    /// What the live region says.
    pub fn spoken(&self) -> Option<&str> {
        self.spoken.as_deref()
    }
}

/// A polite live region: a node assistive technology announces whenever its
/// name changes, invisible and outside the tab order.
pub(super) struct LiveRegion {
    text: Option<String>,
}

impl LiveRegion {
    pub fn new(text: Option<&str>) -> Self {
        Self {
            text: text.map(str::to_owned),
        }
    }
}

impl IntoElement for LiveRegion {
    type Element = Self;

    fn into_element(self) -> Self {
        self
    }
}

impl Element for LiveRegion {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        Some("reader-announcement".into())
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let style = Style {
            position: gpui_kit::Position::Absolute,
            size: gpui_kit::size(px(1.0).into(), px(1.0).into()),
            ..Style::default()
        };
        (window.request_layout(style, None, cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        (): &mut (),
        _: &mut Window,
        _: &mut App,
    ) {
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        (): &mut (),
        (): &mut (),
        _: &mut Window,
        _: &mut App,
    ) {
    }

    fn a11y_role(&self) -> Option<Role> {
        Some(Role::Status)
    }

    fn write_a11y_info(&self, node: &mut accesskit::Node) {
        node.set_live(accesskit::Live::Polite);
        if let Some(text) = &self.text {
            node.set_label(text.clone());
        }
    }
}

/// A part of the reader window that F6 visits, in the order it visits them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Region {
    Toolbar,
    Page,
    Slider,
    Filmstrip,
    PageList,
    History,
    Effects,
    FileInfo,
}

impl Region {
    const ORDER: [Self; 8] = [
        Self::Toolbar,
        Self::Page,
        Self::Slider,
        Self::Filmstrip,
        Self::PageList,
        Self::History,
        Self::Effects,
        Self::FileInfo,
    ];

    fn name(self) -> &'static str {
        match self {
            Self::Toolbar => "toolbar",
            Self::Page => "page",
            Self::Slider => "slider",
            Self::Filmstrip => "filmstrip",
            Self::PageList => "page-list",
            Self::History => "history",
            Self::Effects => "effects",
            Self::FileInfo => "file-info",
        }
    }

    fn id(self) -> RegionId {
        RegionId::new(self.name()).expect("region names are not empty")
    }
}

impl ReaderView {
    /// Whether `region` is on screen and can take the keyboard. An enabled
    /// filmstrip that hides itself counts: the keyboard brings it back.
    fn region_open(&self, region: Region) -> bool {
        match region {
            Region::Toolbar | Region::Page => true,
            // The slider draws its track once a frame gives it a position.
            Region::Slider => self.page_slider.visible && self.slider_position().is_some(),
            Region::Filmstrip => self.filmstrip.visible && self.page_list.listing.is_some(),
            Region::PageList => self.page_list.open && self.page_list.listing.is_some(),
            Region::History => self.history.open,
            Region::Effects => self.effects.open,
            Region::FileInfo => self.file_info.open,
        }
    }

    /// The region holding the keyboard.
    pub(super) fn focused_region(&self, window: &Window) -> Option<Region> {
        let toolbar = self
            .appearance
            .toolbar_focus()
            .iter()
            .chain([
                &self.sort_focus,
                self.page_list.button_focus(),
                &self.settings_focus,
            ])
            .any(|handle| handle.is_focused(window));
        Region::ORDER.into_iter().find(|region| match region {
            Region::Toolbar => toolbar,
            Region::Page => self.focus.is_focused(window),
            Region::Slider => self.page_slider.focus.is_focused(window),
            Region::Filmstrip => self.filmstrip.focus.is_focused(window),
            Region::PageList => self.page_list.focus.is_focused(window),
            Region::History => self.history.focus.is_focused(window),
            Region::Effects => self
                .effects
                .active_controls()
                .iter()
                .any(|control| control.is_focused(window)),
            Region::FileInfo => self.file_info.focus.is_focused(window),
        })
    }

    /// F6 and Shift+F6: the keyboard goes to the next or previous region on
    /// screen, wrapping around. Only the keyboard moves.
    /// The name of the region holding the keyboard, for tests outside the
    /// reader.
    #[cfg(test)]
    pub(crate) fn focused_region_name(&self, window: &Window) -> Option<&'static str> {
        self.focused_region(window).map(Region::name)
    }

    /// The handle that gives the page the keyboard.
    pub fn page_focus(&self) -> gpui_kit::FocusHandle {
        self.focus.clone()
    }

    /// Lets `F6` and `Shift+F6` leave the reader past its last and first
    /// open regions, for a host that cycles the keyboard through panels
    /// around it, instead of wrapping around inside the reader.
    pub fn set_hands_off_f6(&mut self, hands_off: bool) {
        self.hands_off_f6 = hands_off;
    }

    /// Takes the keyboard from a host's `F6` cycle: at the first open region
    /// going forward, at the last one going back.
    pub fn enter_regions(
        &mut self,
        direction: Direction,
        window: &mut Window,
        cx: &mut gpui_kit::Context<Self>,
    ) {
        let mut open = Region::ORDER
            .into_iter()
            .filter(|region| self.region_open(*region));
        let region = match direction {
            Direction::Forward => open.next(),
            Direction::Backward => open.last(),
        };
        self.focus_region(region.unwrap_or(Region::Page), window, cx);
    }

    /// Moves the keyboard to the next or previous open region. Returns
    /// `false`, moving nothing, when the reader hands `F6` off and the
    /// keyboard is at the end it would wrap around.
    pub(super) fn cycle_region(
        &mut self,
        direction: Direction,
        window: &mut Window,
        cx: &mut gpui_kit::Context<Self>,
    ) -> bool {
        if self.hands_off_f6 {
            let open: Vec<Region> = Region::ORDER
                .into_iter()
                .filter(|region| self.region_open(*region))
                .collect();
            let end = match direction {
                Direction::Forward => open.last(),
                Direction::Backward => open.first(),
            };
            if self.focused_region(window).as_ref() == end {
                return false;
            }
        }
        let regions = Region::ORDER
            .into_iter()
            .map(|region| RegionSpec {
                id: region.id(),
                scopes: Vec::new(),
                focusable: self.region_open(region),
            })
            .collect();
        let mut ring = FocusRing::new(regions).expect("region names are distinct");
        // A region that closed around the keyboard is left behind.
        if let Some(current) = self
            .focused_region(window)
            .filter(|region| self.region_open(*region))
        {
            ring.focus(&current.id())
                .expect("a region with the keyboard is on screen");
        }
        let next = ring
            .cycle(direction)
            .and_then(|id| Region::ORDER.into_iter().find(|region| region.id() == *id))
            .expect("the page is always on screen");
        self.focus_region(next, window, cx);
        true
    }

    fn focus_region(
        &mut self,
        region: Region,
        window: &mut Window,
        cx: &mut gpui_kit::Context<Self>,
    ) {
        match region {
            Region::Toolbar => self.appearance.toolbar_focus()[0].focus(window, cx),
            Region::Page => self.focus.focus(window, cx),
            Region::Slider => self.page_slider.focus.focus(window, cx),
            Region::Filmstrip => self.filmstrip.focus.focus(window, cx),
            Region::PageList => self.page_list.focus(window, cx),
            Region::History => self.history.focus.focus(window, cx),
            Region::Effects => self.focus_effects(window, cx),
            Region::FileInfo => self.file_info.focus(window, cx),
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests;
#[cfg(test)]
pub(crate) mod tree;
