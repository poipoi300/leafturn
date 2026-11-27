//! The reader's filmstrip, NeeView's `FilmStrip`: page thumbnails in a row
//! docked above the page slider.
//!
//! The strip lays out one cell per occurrence of the current order and
//! builds only the cells its viewport meets, plus one on either side, so a
//! long book asks for a handful of thumbnails, never all of them. Cells are
//! keyed by occurrence, so two pages with one file name stay two cells. A
//! right-to-left book mirrors the strip, as NeeView's default
//! `Slider.SliderDirection` (`SyncBookReadDirection`) mirrors it, so the first
//! page sits at the right end. The strip keeps the first page of the frame
//! on screen in view, and a click or Enter jumps with the registered
//! `page.jump`.
//!
//! NeeView 46.3 hides the strip by default (`FilmStrip.IsEnabled = false`).
//! `FilmStrip.IsHideFilmStrip` docks it only while the slider or the strip is
//! in use: under the pointer or holding the keyboard.

use std::{num::NonZeroUsize, ops::Range};

use gpui_kit::{
    AccessibleAction, App, ClickEvent, Context, CursorStyle, Div, ElementId, FocusHandle, Hsla,
    InteractiveElement as _, KeyDownEvent, ParentElement as _, Role, ScrollEvent, Stateful,
    StatefulInteractiveElement as _, Styled as _, Window, div, px, transparent_black,
};
use lt_command::{Argument, CommandId, Invocation, ToggleMode};
use lt_core::page_order::PageRequest;
use lt_layout::ChromePlacement;
use lt_theme::{ColorToken, ReaderTheme};

use super::{
    ReaderView,
    theme::{alpha, paint},
    thumbnails::{Thumbnail, Want, picture},
};

/// The space around the thumbnail inside its cell.
const PAD: f32 = 4.0;
/// Width of the keyboard focus outline. Every cell reserves it.
const BORDER: f32 = 2.0;
/// The bar under a page the canvas shows, as NeeView's selected mark.
const MARK: f32 = 4.0;
/// The space between cells.
const GAP: f32 = 2.0;
/// The space between the cells and the edges of the bar.
const BAR_PAD: f32 = 4.0;
/// Cells built beyond either edge of the viewport, so a short scroll shows
/// a thumbnail that is already on its way.
const OVERSCAN: usize = 1;
/// One wheel line, in logical pixels.
const WHEEL_LINE: f32 = 24.0;

/// The cell geometry for one thumbnail size.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Cells {
    image: f32,
}

impl Cells {
    pub fn new(image: f32) -> Self {
        Self { image }
    }

    fn width(self) -> f32 {
        self.image + 2.0 * (PAD + BORDER)
    }

    /// The distance from one cell's left edge to the next one's.
    pub fn pitch(self) -> f32 {
        self.width() + GAP
    }

    fn height(self) -> f32 {
        self.width() + MARK
    }

    /// The bar's height.
    pub fn bar_height(self) -> f32 {
        self.height() + 2.0 * BAR_PAD
    }
}

/// Where a book's occurrences sit along the strip, and which of them a
/// viewport meets. Positions are logical pixels from the strip's left end;
/// slots count cells from that end.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Strip {
    count: usize,
    pitch: f32,
    reversed: bool,
}

impl Strip {
    pub fn new(count: NonZeroUsize, pitch: f32, reversed: bool) -> Self {
        Self {
            count: count.get(),
            pitch,
            reversed,
        }
    }

    /// The slot of an ordinal: mirrored in a right-to-left book. Slots and
    /// ordinals map onto each other the same way in both directions.
    pub fn slot(self, ordinal: usize) -> usize {
        let ordinal = ordinal.min(self.count - 1);
        if self.reversed {
            self.count - 1 - ordinal
        } else {
            ordinal
        }
    }

    fn extent(self) -> f32 {
        self.count as f32 * self.pitch
    }

    /// `offset` kept between the strip's ends for a viewport `width` wide.
    pub fn clamp(self, offset: f32, width: f32) -> f32 {
        let end = (self.extent() - width).max(0.0);
        if offset.is_nan() {
            0.0
        } else {
            offset.clamp(0.0, end)
        }
    }

    /// The slots whose cells meet the viewport.
    pub fn visible(self, offset: f32, width: f32) -> Range<usize> {
        if width <= 0.0 {
            return 0..0;
        }
        // Both bounds are in [0, count] after clamping.
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let first = (offset / self.pitch).floor().max(0.0) as usize;
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let end = ((offset + width) / self.pitch).ceil().max(0.0) as usize;
        first.min(self.count)..end.min(self.count)
    }

    /// The slots to build for a viewport at `offset`: the visible ones and
    /// their overscan, and none while no cell is visible.
    pub fn built(self, offset: f32, width: f32) -> Range<usize> {
        let shown = self.visible(offset, width);
        if shown.is_empty() {
            return shown;
        }
        shown.start.saturating_sub(OVERSCAN)..(shown.end + OVERSCAN).min(self.count)
    }

    /// The offset that shows all of `ordinal`'s cell, moving as little as
    /// possible from `offset`.
    pub fn reveal(self, offset: f32, width: f32, ordinal: usize) -> f32 {
        let left = self.slot(ordinal) as f32 * self.pitch;
        let right = left + self.pitch - GAP;
        let offset = if left < offset {
            left
        } else if right > offset + width {
            right - width
        } else {
            offset
        };
        self.clamp(offset, width)
    }

    /// The ordinal one cell from `ordinal` toward the right edge of the
    /// screen, or toward the left when `steps` is negative, kept in the book.
    pub fn step(self, ordinal: usize, steps: isize) -> usize {
        let steps = if self.reversed { -steps } else { steps };
        ordinal.saturating_add_signed(steps).min(self.count - 1)
    }
}

/// Filmstrip colours, from the theme's tokens: the page list's states.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct FilmstripColors {
    /// The bar under each page the canvas shows.
    pub mark: Hsla,
    /// Fill of the cell of the page kept in view.
    pub current: Hsla,
    /// Outline of the cell under the keyboard cursor.
    pub focus: Hsla,
    /// Fill of a cell under the pointer.
    pub hover: Hsla,
    /// Fill of a cell while the pointer presses it.
    pub pressed: Hsla,
}

impl FilmstripColors {
    pub fn new(theme: &ReaderTheme) -> Self {
        let color = |token| paint(theme.color(token));
        Self {
            mark: color(ColorToken::ListCurrentIndicator),
            current: color(ColorToken::ListCurrentBackground),
            focus: color(ColorToken::ListFocusBorder),
            hover: color(ColorToken::ListHoverBackground),
            pressed: color(ColorToken::ListPressedBackground),
        }
    }
}

pub(super) struct Filmstrip {
    /// `FilmStrip.IsEnabled`, which `cmd.ToggleVisibleFilmStrip` changes.
    pub visible: bool,
    /// `FilmStrip.IsHideFilmStrip`, which `cmd.ToggleHideFilmStrip` changes.
    pub auto_hide: bool,
    /// The pointer is over the strip or the page slider.
    pub hovered: bool,
    pub focus: FocusHandle,
    cells: Cells,
    /// Scroll offset from the strip's left end, in logical pixels.
    offset: f32,
    /// The viewport width at the last layout.
    width: f32,
    /// The ordinal kept in view: the first page of the frame on screen.
    pub(super) selected: usize,
    /// The ordinal under the keyboard cursor.
    cursor: usize,
    /// Bring this ordinal into view at the next layout.
    reveal: Option<usize>,
}

impl Filmstrip {
    pub fn new(image_width: f64, cx: &mut Context<ReaderView>) -> Self {
        Self {
            visible: false,
            auto_hide: false,
            hovered: false,
            focus: cx.focus_handle().tab_stop(true),
            cells: Cells::new(image_size(image_width)),
            offset: 0.0,
            width: 0.0,
            selected: 0,
            cursor: 0,
            reveal: Some(0),
        }
    }

    /// Follows the page the reader settled on.
    pub fn follow(&mut self, selected: usize, reordered: bool) {
        if reordered || selected != self.selected {
            self.selected = selected;
            self.cursor = selected;
            self.reveal = Some(selected);
        }
    }

    /// Brings the page on screen back into view at the next layout, after the
    /// strip has been mirrored.
    pub fn reveal_selected(&mut self) {
        self.reveal = Some(self.selected);
    }

    /// `FilmStrip.ImageWidth`, in logical pixels.
    pub fn set_image_width(&mut self, image_width: f64) {
        let cells = Cells::new(image_size(image_width));
        if cells != self.cells {
            self.cells = cells;
            self.reveal = Some(self.cursor);
        }
    }

    /// Whether the strip is on screen, given whether the slider or the strip
    /// holds the keyboard.
    pub fn shown(&self, in_use: bool) -> bool {
        self.visible && (!self.auto_hide || self.hovered || in_use)
    }

    /// The height the canvas gives up: none while the strip hides itself,
    /// since it then lies over the page.
    pub fn docked_height(&self) -> f32 {
        if self.visible && !self.auto_hide {
            self.cells.bar_height()
        } else {
            0.0
        }
    }
}

/// The thumbnail side for `FilmStrip.ImageWidth`, which the settings keep
/// between 32 and 512.
fn image_size(image_width: f64) -> f32 {
    // The setting is validated into [32, 512].
    #[allow(clippy::cast_possible_truncation)]
    let size = image_width.round() as f32;
    size
}

fn toggle(mode: ToggleMode, current: bool) -> bool {
    match mode {
        ToggleMode::Toggle => !current,
        ToggleMode::On => true,
        ToggleMode::Off => false,
    }
}

fn jump(index: usize) -> Invocation {
    CommandId::JumpPage
        .spec()
        .invocation(Some(Argument::PageNumber(index + 1)))
        .expect("page jumps use one-based positions")
}

/// What a strip about to be drawn shows: its geometry, offset and the
/// ordinals of the cells it builds, with how far each is outside the
/// viewport.
pub(super) struct Layout {
    strip: Strip,
    offset: f32,
    width: f32,
    cells: Vec<(usize, PageRequest, u8)>,
}

impl ReaderView {
    /// Shows, hides or toggles the strip, or its auto-hide, through
    /// `panel.filmstrip.toggle` and `panel.filmstrip.hide-toggle`. As in
    /// NeeView, auto-hide is available only while the strip is enabled.
    pub fn dispatch_filmstrip(
        &mut self,
        command: Invocation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(Argument::Toggle(mode)) = command.argument() else {
            return false;
        };
        let strip = &mut self.filmstrip;
        match command.id() {
            CommandId::ToggleFilmstrip => {
                let visible = toggle(mode, strip.visible);
                if visible != strip.visible {
                    strip.visible = visible;
                    strip.hovered = false;
                    strip.reveal = Some(strip.selected);
                    if !visible && strip.focus.is_focused(window) {
                        self.focus.focus(window, cx);
                    }
                    cx.notify();
                }
            }
            CommandId::ToggleHideFilmstrip if strip.visible => {
                strip.auto_hide = toggle(mode, strip.auto_hide);
                cx.notify();
            }
            _ => return false,
        }
        true
    }

    /// Whether the strip is on screen now. While the page slider lies over
    /// the page the strip lies there too, above it, and shows with it, as
    /// NeeView's `MainWindow.UpdateFilmStripLayout` has it.
    pub(super) fn filmstrip_shown(&self, window: &Window) -> bool {
        if self.slider_overlaid(window) {
            return self.page_list.listing.is_some()
                && self.filmstrip.visible
                && self.page_slider.overlay.revealed();
        }
        let in_use = self.page_slider.hovered
            || self.page_slider.dragging()
            || self.filmstrip.focus.is_focused(window)
            || self.page_slider.focus.is_focused(window);
        self.page_list.listing.is_some() && self.filmstrip.shown(in_use)
    }

    /// Lays out the strip for a bar `width` wide and lists the thumbnails it
    /// and the slider's preview need, nearest first. A reveal asked for since
    /// the last layout scrolls now that the width is known.
    pub(super) fn thumbnail_demand(&mut self, width: f32, window: &Window) -> Vec<Want> {
        let mut wanted = Vec::new();
        let listing = self.page_list.listing.clone();
        if let Some(index) = self.slider_preview(window)
            && let Some(request) = listing.as_ref().and_then(|l| l.order().request(index))
        {
            wanted.push(Want {
                page: request.handle(),
                distance: 0,
            });
        }
        self.filmstrip_layout = None;
        if self.filmstrip_shown(window)
            && let Some(listing) = listing
            && let Some(count) = NonZeroUsize::new(listing.order().len())
        {
            let reversed = self.slider_reversed();
            let strip = &mut self.filmstrip;
            let layout = Strip::new(count, strip.cells.pitch(), reversed);
            let width = (width - 2.0 * BAR_PAD).max(0.0);
            strip.width = width;
            strip.offset = match strip.reveal.take() {
                Some(ordinal) => layout.reveal(strip.offset, width, ordinal),
                None => layout.clamp(strip.offset, width),
            };
            let shown = layout.visible(strip.offset, width);
            let cells: Vec<_> = layout
                .built(strip.offset, width)
                .map(|slot| {
                    let ordinal = layout.slot(slot);
                    let request = listing
                        .order()
                        .request(ordinal)
                        .expect("a built slot is in the order");
                    let distance = u8::from(!shown.contains(&slot));
                    (ordinal, request, distance)
                })
                .collect();
            wanted.extend(cells.iter().map(|&(_, request, distance)| Want {
                page: request.handle(),
                distance,
            }));
            self.filmstrip_layout = Some(Layout {
                strip: layout,
                offset: strip.offset,
                width,
                cells,
            });
        }
        wanted
    }

    fn activate_filmstrip_cell(
        &mut self,
        index: usize,
        request: PageRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.filmstrip.cursor = index;
        self.queue_jump(jump(index), Some(request), window, cx);
        cx.notify();
    }

    fn filmstrip_scrolled(&mut self, event: &ScrollEvent, _: &mut Window, cx: &mut Context<Self>) {
        let delta = event.delta.pixel_delta(px(WHEEL_LINE));
        // A vertical wheel scrolls the strip too: down moves toward the
        // right end, as a horizontal list does.
        let along = f32::from(delta.x) + f32::from(delta.y);
        if along != 0.0 {
            self.filmstrip.offset -= along;
            cx.notify();
        }
        cx.stop_propagation();
    }

    fn filmstrip_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.modifiers.modified() {
            return;
        }
        let Some(listing) = self.page_list.listing.clone() else {
            return;
        };
        let Some(count) = NonZeroUsize::new(listing.order().len()) else {
            return;
        };
        let reversed = self.slider_reversed();
        let strip = &mut self.filmstrip;
        let layout = Strip::new(count, strip.cells.pitch(), reversed);
        let cursor = strip.cursor.min(count.get() - 1);
        // A page's worth of cells, at least one.
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let page = ((strip.width / strip.cells.pitch()).floor() as isize).max(1);
        let next = match event.keystroke.key.as_str() {
            // Left and right follow the strip on screen, so they swap with
            // the reading direction.
            "right" => layout.step(cursor, 1),
            "left" => layout.step(cursor, -1),
            "pagedown" => cursor.saturating_add_signed(page).min(count.get() - 1),
            "pageup" => cursor.saturating_add_signed(-page),
            // The ends of the book, whichever end of the strip they are at.
            "home" => 0,
            "end" => count.get() - 1,
            "enter" | "space" => {
                if !event.is_held
                    && let Some(request) = listing.order().request(cursor)
                {
                    self.activate_filmstrip_cell(cursor, request, window, cx);
                }
                cx.stop_propagation();
                return;
            }
            "escape" => {
                self.focus.focus(window, cx);
                cx.notify();
                cx.stop_propagation();
                return;
            }
            _ => return,
        };
        strip.cursor = next;
        strip.reveal = Some(next);
        cx.notify();
        cx.stop_propagation();
    }

    /// The bar above the page slider, or over the page while it hides itself.
    pub(super) fn filmstrip_bar(
        &self,
        ink: Hsla,
        surface: Hsla,
        colors: FilmstripColors,
        (right, bottom): (f32, f32),
        window: &Window,
        cx: &Context<Self>,
    ) -> Option<Stateful<Div>> {
        let layout = self.filmstrip_layout.as_ref()?;
        let listing = self.page_list.listing.as_ref()?;
        let strip = &self.filmstrip;
        let count = listing.order().len();
        let focused = strip.focus.is_focused(window);
        let shown: Vec<usize> = self
            .frame
            .map(|(frame, _)| {
                if self.strip.enabled {
                    vec![self.strip_active_page()]
                } else {
                    (frame.first()..=frame.last()).collect()
                }
            })
            .unwrap_or_default();
        let cells = layout.cells.iter().map(|&(index, request, _)| {
            let name = listing
                .label(request.handle())
                .map_or_else(String::new, |name| name.replace(char::is_control, "�"));
            let left = layout.strip.slot(index) as f32 * layout.strip.pitch - layout.offset;
            self.filmstrip_cell(
                Cell {
                    index,
                    count,
                    request,
                    name,
                    left,
                    selected: index == strip.selected,
                    shown: shown.contains(&index),
                    cursor: focused && index == strip.cursor,
                },
                ink,
                colors,
                cx,
            )
        });
        let reader = cx.entity().downgrade();
        Some(
            // The strip takes the pointer and the wheel from the page under
            // it, and is as opaque as the slider it lies over the page with.
            div()
                .id("filmstrip-bar")
                .occlude()
                .absolute()
                .left_0()
                .right(px(right))
                .bottom(px(bottom))
                .h(px(strip.cells.bar_height()))
                .bg(match self.slider_placement(window) {
                    ChromePlacement::Overlay { opacity } => surface.opacity(opacity),
                    ChromePlacement::Hidden | ChromePlacement::Docked => surface,
                })
                .border_t_1()
                .border_color(ink.opacity(alpha::RULE))
                .on_hover(move |hovered, window, cx: &mut App| {
                    let _ = reader.update(cx, |reader, cx| {
                        if reader.filmstrip.hovered != *hovered {
                            reader.filmstrip.hovered = *hovered;
                            reader.slider_edge_hover_changed(window, cx);
                            cx.notify();
                        }
                    });
                })
                .child(
                    div()
                        .id("filmstrip")
                        .role(Role::ListBox)
                        .aria_label(crate::i18n::FILMSTRIP.shared())
                        .aria_orientation(gpui_kit::Orientation::Horizontal)
                        .track_focus(&strip.focus)
                        .on_key_down(cx.listener(Self::filmstrip_key))
                        .on_scroll(cx.listener(Self::filmstrip_scrolled))
                        .absolute()
                        .top(px(BAR_PAD))
                        .bottom(px(BAR_PAD))
                        .left(px(BAR_PAD))
                        .w(px(layout.width))
                        .overflow_hidden()
                        .text_size(px(12.0))
                        .children(cells),
                ),
        )
    }

    fn filmstrip_cell(
        &self,
        cell: Cell,
        ink: Hsla,
        colors: FilmstripColors,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let Cell {
            index,
            count,
            request,
            name,
            left,
            selected,
            shown,
            cursor,
        } = cell;
        let cells = self.filmstrip.cells;
        let number = index + 1;
        let thumbnail = self.thumbnails.get(request.handle());
        let failed = matches!(thumbnail, Some(Thumbnail::Failed { .. }));
        let label = if failed {
            format!("{name}, page {number} of {count}, no thumbnail")
        } else {
            format!("{name}, page {number} of {count}")
        };
        let picture = picture(thumbnail, cells.image, number, ink);
        let reader = cx.entity().downgrade();
        let activate = move |window: &mut Window, cx: &mut App| {
            let _ = reader.update(cx, |reader, cx| {
                reader.activate_filmstrip_cell(index, request, window, cx);
                // As with the slider, a pointer leaves the keyboard on the page.
                reader.focus.focus(window, cx);
            });
        };
        let mut element = div()
            .id(ElementId::NamedInteger(
                "filmstrip-cell".into(),
                request.handle().key(),
            ))
            .role(Role::ListBoxOption)
            .aria_label(label)
            .aria_position_in_set(number)
            .aria_size_of_set(count)
            .aria_selected(selected)
            .cursor(CursorStyle::PointingHand)
            .absolute()
            .top_0()
            .left(px(left))
            .w(px(cells.width()))
            .h(px(cells.height()))
            .flex()
            .flex_col()
            .rounded_md()
            .border(px(BORDER))
            .border_color(if cursor {
                colors.focus
            } else {
                transparent_black()
            })
            .bg(if selected {
                colors.current
            } else {
                transparent_black()
            })
            .active(move |style| style.bg(colors.pressed))
            .on_click({
                let activate = activate.clone();
                move |_: &ClickEvent, window, cx| activate(window, cx)
            })
            .on_a11y_action(AccessibleAction::Click, move |_, window, cx| {
                activate(window, cx);
            })
            .child(div().p(px(PAD)).child(picture))
            .child(div().mx(px(PAD)).h(px(MARK)).rounded_full().bg(if shown {
                colors.mark
            } else {
                transparent_black()
            }));
        if cursor {
            element = element.aria_active_descendant();
        }
        if !selected {
            // Hover would hide the kept page's fill.
            element = element.hover(move |style| style.bg(colors.hover));
        }
        element
    }
}

/// One cell's content and state.
struct Cell {
    index: usize,
    count: usize,
    request: PageRequest,
    name: String,
    left: f32,
    selected: bool,
    shown: bool,
    cursor: bool,
}

#[cfg(test)]
mod tests;
