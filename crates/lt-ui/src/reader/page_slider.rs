//! The reader's page-position slider, NeeView's `PageSlider`.
//!
//! The slider stands for the current order's ordinals, from the first page to
//! the last. `Slider.SliderDirection` says which end is the first page: by
//! default (`SyncBookReadDirection`) a right-to-left book reverses it, so its
//! start is at the right edge. A press, a drag and the keyboard each ask for
//! a page with the registered `page.jump`, `page.first` and `page.last`
//! commands. The thumb shows the page last asked for until the reader
//! publishes it, while the canvas keeps the last frame it drew.
//!
//! The other `Slider` settings shape the bar. `Thickness` sizes it,
//! `SliderIndexLayout` places the page number and `MouseWheelAction` decides
//! what the wheel does over it. `IsSyncPageMode` makes a drag move in whole
//! spreads while two pages show, and `IsSliderLinkedFilmStrip` holds the page
//! back during a drag, while the filmstrip is shown, until the pointer is let
//! go. `IsEnabled` is what `panel.page-slider.toggle` changes and saves.
//!
//! Over the track, or while the track has the keyboard, a popover shows the
//! thumbnail of the page under the pointer or the thumb, from the same entry
//! the filmstrip draws. Looking never moves the reader: only a press, a drag
//! or a key does.

use std::{cell::Cell, num::NonZeroUsize, rc::Rc};

use gpui_kit::{
    AccessibleAction, Bounds, Context, CursorStyle, Div, FocusHandle, Hsla,
    InteractiveElement as _, KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, Orientation, ParentElement as _, Pixels, Role, ScrollEvent, Stateful,
    StatefulInteractiveElement as _, Styled as _, Window, canvas, div, px, relative,
    transparent_black,
};
use lt_command::{Argument, CommandId, Invocation, ToggleMode};
use lt_core::{
    book_setting::PageMode,
    pan_zoom::WheelNotches,
    slider::{SliderIndexLayout, SliderMouseWheelAction, follow_page_mode},
};
use lt_settings::native::SliderSettings;
use lt_theme::{ColorToken, ReaderTheme};

use super::{
    ReaderView,
    theme::{alpha, paint},
};

/// The bar's height at NeeView's default `Slider.Thickness`.
#[cfg(test)]
pub(super) const HEIGHT: f32 = 36.0;
/// NeeView's default `Slider.Thickness`, at which the bar and the thumb have
/// the sizes below.
const DEFAULT_THICKNESS: f32 = 25.0;
/// The pointer target at the default thickness.
const TRACK_HEIGHT: f32 = DEFAULT_THICKNESS + 1.0;
/// What the bar adds above and below its track, whatever the thickness.
const BAR_PAD: f32 = 10.0;
/// The thumb's diameter at the default thickness. It scales with the
/// thickness.
const THUMB: f32 = 14.0;
const RAIL: f32 = 4.0;
/// Width of the keyboard focus outline. The track always reserves it.
const BORDER: f32 = 2.0;
/// The side of the square the preview fits its thumbnail in.
const PREVIEW: f32 = 160.0;
/// The preview's padding, and its gap above the track.
const PREVIEW_PAD: f32 = 8.0;
/// The preview's label line.
const PREVIEW_LABEL: f32 = 24.0;

/// The bar's sizes for one `Slider.Thickness`.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Metrics {
    /// The bar's height, below the canvas.
    bar: f32,
    /// The pointer target inside the bar.
    track: f32,
    /// The thumb's diameter.
    thumb: f32,
}

impl Metrics {
    fn new(thickness: f64) -> Self {
        // The setting is validated into [15, 50].
        #[allow(clippy::cast_possible_truncation)]
        let thickness = thickness as f32;
        let track = thickness + (TRACK_HEIGHT - DEFAULT_THICKNESS);
        Self {
            bar: track + BAR_PAD,
            track,
            thumb: thickness * THUMB / DEFAULT_THICKNESS,
        }
    }

    /// The same bar with a pointer target at least `target` tall, as the
    /// touch density asks. The thumb keeps its size.
    fn at_least(self, target: f32) -> Self {
        let track = self.track.max(target);
        Self {
            bar: track + BAR_PAD,
            track,
            ..self
        }
    }
}

/// How a book's ordinals sit along the track.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Scale {
    /// The last ordinal, at the end of the book.
    last: usize,
    /// The book starts at the right edge.
    reversed: bool,
}

impl Scale {
    pub fn new(count: NonZeroUsize, reversed: bool) -> Self {
        Self {
            last: count.get() - 1,
            reversed,
        }
    }

    /// The number of pages.
    pub fn count(self) -> usize {
        self.last + 1
    }

    /// Where `index` stands, as a fraction of the track from its left end. A
    /// one-page book keeps its page at the start.
    pub fn position(self, index: usize) -> f32 {
        let along = if self.last == 0 {
            0.0
        } else {
            index.min(self.last) as f32 / self.last as f32
        };
        if self.reversed { 1.0 - along } else { along }
    }

    /// The page nearest the point `fraction` of the way along the track from
    /// its left end. Points beyond the ends take the end page.
    pub fn index_at(self, fraction: f32) -> usize {
        let fraction = if fraction.is_nan() {
            0.0
        } else {
            fraction.clamp(0.0, 1.0)
        };
        let along = if self.reversed {
            1.0 - fraction
        } else {
            fraction
        };
        // The product is in [0, last] before rounding.
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let index = (f64::from(along) * self.last as f64).round() as usize;
        index.min(self.last)
    }

    /// The ordinal `pages` from `index` toward the end of the book, or back
    /// toward its start when negative, kept in the book.
    pub fn offset(self, index: usize, pages: isize) -> usize {
        index.saturating_add_signed(pages).min(self.last)
    }

    /// The signed step one notch toward the right edge of the screen.
    pub fn rightward(self) -> isize {
        if self.reversed { -1 } else { 1 }
    }

    /// The step for Page Up and Page Down: a tenth of the book.
    pub fn large_step(self) -> isize {
        isize::try_from((self.count() / 10).max(1)).unwrap_or(isize::MAX)
    }
}

/// A page the slider asked for, and the command intent that carries it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Pending {
    index: usize,
    intent: u64,
}

/// Slider colours, from the theme's tokens.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct SliderColors {
    /// The thumb and the part of the track already read.
    pub mark: Hsla,
    /// Outline of the focused track.
    pub focus: Hsla,
    /// Fill of the track under the pointer.
    pub hover: Hsla,
    /// Fill of the track while the pointer drags it.
    pub pressed: Hsla,
}

impl SliderColors {
    /// The slider marks the current page as the page list does, with
    /// `list.current.indicator`, and shares the list's state tokens.
    pub fn new(theme: &ReaderTheme) -> Self {
        let color = |token| paint(theme.color(token));
        Self {
            mark: color(ColorToken::ListCurrentIndicator),
            focus: color(ColorToken::ListFocusBorder),
            hover: color(ColorToken::ListHoverBackground),
            pressed: color(ColorToken::ListPressedBackground),
        }
    }
}

pub(super) struct PageSlider {
    /// `Slider.IsEnabled`, which `cmd.ToggleVisiblePageSlider` changes.
    /// NeeView shows the slider by default.
    pub visible: bool,
    /// The other `Slider` settings.
    pub config: SliderSettings,
    /// The wheel's rotation over the bar, for `MovePage`.
    wheel: WheelNotches,
    /// The page a drag has reached while the filmstrip is linked: the page
    /// changes when the pointer is let go.
    held: Option<usize>,
    pub focus: FocusHandle,
    /// Where the track was last laid out, for pointer positions.
    pub(super) track: Rc<Cell<Option<Bounds<Pixels>>>>,
    dragging: bool,
    pending: Option<Pending>,
    /// The pointer is over the bar.
    pub hovered: bool,
    /// The page under the pointer over the track.
    hover: Option<usize>,
    /// The least height of the pointer target, from the density.
    pub min_target: f32,
}

impl PageSlider {
    pub fn new(config: SliderSettings, cx: &mut Context<ReaderView>) -> Self {
        Self {
            visible: config.is_enabled,
            config,
            wheel: WheelNotches::default(),
            held: None,
            focus: cx.focus_handle().tab_stop(true),
            track: Rc::default(),
            dragging: false,
            pending: None,
            hovered: false,
            hover: None,
            min_target: 0.0,
        }
    }

    /// Whether a pointer is dragging the thumb.
    pub fn dragging(&self) -> bool {
        self.dragging
    }

    /// The bar's sizes under `Slider.Thickness`.
    fn metrics(&self) -> Metrics {
        Metrics::new(self.config.thickness).at_least(self.min_target)
    }

    /// The bar's height when it is shown.
    pub fn height(&self) -> f32 {
        if self.visible {
            self.metrics().bar
        } else {
            0.0
        }
    }

    /// Forgets the page asked for: the reader reported an error instead of a
    /// frame.
    pub fn abandon(&mut self) {
        self.pending = None;
    }
}

fn jump(index: usize) -> Invocation {
    CommandId::JumpPage
        .spec()
        .invocation(Some(Argument::PageNumber(index + 1)))
        .expect("page jumps use one-based positions")
}

impl ReaderView {
    /// Shows, hides or toggles the page slider through its registered command.
    pub fn dispatch_page_slider(
        &mut self,
        command: Invocation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let (CommandId::TogglePageSlider, Some(Argument::Toggle(mode))) =
            (command.id(), command.argument())
        else {
            return false;
        };
        let slider = &self.page_slider;
        let visible = match mode {
            ToggleMode::Toggle => !slider.visible,
            ToggleMode::On => true,
            ToggleMode::Off => false,
        };
        if visible != slider.visible {
            self.set_slider_visible(visible, window, cx);
            // As in NeeView, the toggle changes the saved setting, so the
            // next window starts as this one is.
            super::settings::remember(
                "Slider.IsEnabled",
                |settings| settings.slider.is_enabled = visible,
                cx,
            );
        }
        true
    }

    /// Shows or hides the bar, handing the keyboard back to the page when the
    /// track has it.
    pub(super) fn set_slider_visible(
        &mut self,
        visible: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if visible == self.page_slider.visible {
            return;
        }
        self.end_drag(window, cx);
        let slider = &mut self.page_slider;
        slider.visible = visible;
        slider.config.is_enabled = visible;
        slider.hovered = false;
        slider.hover = None;
        if !visible && slider.focus.is_focused(window) {
            self.focus.focus(window, cx);
        }
        cx.notify();
    }

    /// Follows an edit of the `Slider` settings: the bar shows, hides and
    /// reshapes itself in every window.
    pub(super) fn apply_slider_settings(
        &mut self,
        settings: SliderSettings,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let reversed = self.slider_reversed();
        self.page_slider.config = settings;
        if self.slider_reversed() != reversed {
            // The strip is mirrored with the slider, so its offset from the
            // left end no longer shows the page.
            self.filmstrip.reveal_selected();
        }
        self.set_slider_visible(settings.is_enabled, window, cx);
        cx.notify();
    }

    /// Whether the slider is reversed: the book's first page is at its right
    /// end. `Slider.SliderDirection` decides, and the filmstrip follows it.
    pub(super) fn slider_reversed(&self) -> bool {
        self.page_slider
            .config
            .direction
            .is_reversed(self.transforms.book.read_order)
    }

    /// The slider's scale and the page its thumb stands on: the page a scrub
    /// asked for while the reader works on it, else the first page of the
    /// published frame. None until the book has a frame.
    pub(super) fn slider_position(&self) -> Option<(Scale, usize)> {
        let (frame, count) = self.frame?;
        let scale = Scale::new(count, self.slider_reversed());
        let slider = &self.page_slider;
        let index = match (slider.held, slider.pending) {
            // A drag that waits for the pointer to be let go stands where it
            // has reached.
            (Some(held), _) => held,
            // A later command, from the slider or not, decides the page.
            (None, Some(pending))
                if pending.intent == self.intent && pending.intent > self.completed_intent =>
            {
                pending.index
            }
            _ => frame.first(),
        };
        Some((scale, index.min(scale.last)))
    }

    /// Whether asking for `index` changes where the reader lands: the book
    /// has a frame, and `index` is not where the last command goes. While
    /// another command is in flight, the page on screen is not that place.
    fn slider_moves_to(&self, index: usize) -> bool {
        let Some((_, current)) = self.slider_position() else {
            return false;
        };
        let settled = self.completed_intent >= self.intent
            || self
                .page_slider
                .pending
                .is_some_and(|pending| pending.intent == self.intent);
        index != current || !settled
    }

    /// Asks for page `index` through `page.jump`, unless the reader is
    /// already going there.
    pub(super) fn scrub_to(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if !self.slider_moves_to(index) {
            return;
        }
        // The occurrence keeps a jump queued behind a sort on the page the
        // user chose, not on whatever takes its ordinal.
        let occurrence = self
            .page_list
            .listing
            .as_ref()
            .and_then(|listing| listing.order().request(index));
        if self.queue_jump(jump(index), occurrence, window, cx) {
            self.page_slider.pending = Some(Pending {
                index,
                intent: self.intent,
            });
            cx.notify();
        }
    }

    /// Runs `page.first` or `page.last`, whose page the thumb shows at once.
    fn scrub_to_end(&mut self, command: CommandId, window: &mut Window, cx: &mut Context<Self>) {
        let Some((scale, _)) = self.slider_position() else {
            return;
        };
        let index = if command == CommandId::FirstPage {
            0
        } else {
            scale.last
        };
        if !self.slider_moves_to(index) {
            return;
        }
        let invocation = command
            .spec()
            .invocation(None)
            .expect("the ends of the book take no argument");
        let before = self.intent;
        if self.dispatch_registered(invocation, window, cx) && self.intent != before {
            self.page_slider.pending = Some(Pending {
                index,
                intent: self.intent,
            });
            cx.notify();
        }
    }

    fn scrub_by(&mut self, pages: isize, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((scale, current)) = self.slider_position() {
            self.scrub_to(scale.offset(current, pages), window, cx);
        }
    }

    /// The page under a pointer at `x` over the track.
    fn index_at(&self, x: Pixels) -> Option<usize> {
        let (scale, _) = self.slider_position()?;
        let track = self.page_slider.track.get()?;
        let width = f32::from(track.size.width);
        let fraction = if width > 0.0 {
            f32::from(x - track.left()) / width
        } else {
            0.0
        };
        Some(scale.index_at(fraction))
    }

    /// Follows a pointer at `x` over the track.
    fn scrub_at(&mut self, x: Pixels, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(index) = self.index_at(x) {
            self.drag_to(index, window, cx);
        }
    }

    /// Whether a drag moves only the filmstrip: `Slider.IsSliderLinkedFilmStrip`
    /// while the strip is enabled, as `PageSlider.IsThumbnailLinked` decides.
    fn slider_linked(&self) -> bool {
        self.filmstrip.visible && self.page_slider.config.is_linked_film_strip
    }

    /// A drag reached page `index`. Linked to the filmstrip it only moves
    /// the thumb and the strip, and the page follows when the pointer is let
    /// go. Otherwise the reader goes there at once.
    fn drag_to(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let index = self.page_mode_index(index);
        if self.slider_linked() {
            if self.page_slider.held != Some(index) {
                self.page_slider.held = Some(index);
                self.filmstrip.follow(index, false);
                cx.notify();
            }
        } else {
            // Unlinked mid-drag (the strip was hidden or the key turned
            // off): the page goes at once and nothing is held back.
            self.page_slider.held = None;
            self.scrub_to(index, window, cx);
        }
    }

    /// What a drag asks for under `Slider.IsSyncPageMode`: in whole spreads
    /// from where the slider stands, while two pages show.
    fn page_mode_index(&self, requested: usize) -> usize {
        let Some(((scale, current), (frame, _))) = self.slider_position().zip(self.frame) else {
            return requested;
        };
        let book = &self.transforms.book;
        follow_page_mode(
            requested,
            current,
            scale.last,
            frame.last() - frame.first() + 1,
            book.page_mode == PageMode::WidePage,
            book.single_last_page,
            self.page_slider.config.is_sync_page_mode,
        )
    }

    /// The wheel over the bar, as `Slider.MouseWheelAction` has it. Either
    /// way the bar takes the wheel, as NeeView's does.
    fn slider_scrolled(
        &mut self,
        event: &ScrollEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match self.page_slider.config.mouse_wheel_action {
            SliderMouseWheelAction::CommandDependent => self.scroll_wheel(event, window, cx),
            SliderMouseWheelAction::MovePage => {
                let units =
                    super::input::wheel_units(event.delta, lt_platform::wheel_scroll_lines());
                let now = self.transforms.now();
                let notches = self.page_slider.wheel.count_scaled(units, now);
                // A wheel turned toward the user (negative) goes on.
                let id = if notches < 0 {
                    CommandId::NextPage
                } else {
                    CommandId::PreviousPage
                };
                let turn = id
                    .spec()
                    .invocation(None)
                    .expect("page turns take no argument");
                for _ in 0..notches.unsigned_abs() {
                    self.dispatch_turn(turn, window, cx);
                }
            }
        }
        cx.stop_propagation();
    }

    /// Follows the pointer over the track for the preview. Nothing is asked
    /// of the reader.
    fn slider_hovered(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        let hover = self.index_at(event.position.x);
        if hover != self.page_slider.hover {
            self.page_slider.hover = hover;
            cx.notify();
        }
    }

    /// The page the preview shows: the one under the pointer over the track,
    /// else, while the track has the keyboard, the one under the thumb.
    pub(super) fn slider_preview(&self, window: &Window) -> Option<usize> {
        if !self.page_slider.visible {
            return None;
        }
        let (scale, current) = self.slider_position()?;
        self.page_slider
            .hover
            .or_else(|| self.page_slider.focus.is_focused(window).then_some(current))
            .map(|index| index.min(scale.last))
    }

    /// The preview above the track: the page's thumbnail and number, labelled
    /// for assistive technology.
    pub(super) fn slider_preview_popover(
        &self,
        ink: Hsla,
        surface: Hsla,
        panel: f32,
        window: &Window,
    ) -> Option<Stateful<Div>> {
        let index = self.slider_preview(window)?;
        let (scale, _) = self.slider_position()?;
        let track = self.page_slider.track.get()?;
        let listing = self.page_list.listing.as_ref();
        let request = listing.and_then(|listing| listing.order().request(index));
        let name = listing
            .zip(request)
            .and_then(|(listing, request)| listing.label(request.handle()))
            .map(|name| name.replace(char::is_control, "�"));
        let number = index + 1;
        let count = scale.count();
        let thumbnail = request.and_then(|request| self.thumbnails.get(request.handle()));
        let mut label = match &name {
            Some(name) => format!("Page {number} of {count}, {name}"),
            None => format!("Page {number} of {count}"),
        };
        if matches!(thumbnail, Some(super::thumbnails::Thumbnail::Failed { .. })) {
            label.push_str(", no thumbnail");
        }
        let picture = super::thumbnails::picture(thumbnail, PREVIEW, number, ink);
        let width = PREVIEW + 2.0 * PREVIEW_PAD;
        let height = PREVIEW + PREVIEW_LABEL + 2.0 * PREVIEW_PAD;
        let along = f32::from(track.left()) + scale.position(index) * f32::from(track.size.width);
        // Clear of the page list on the right and the toolbar above.
        let right = f32::from(window.viewport_size().width) - panel - width - PREVIEW_PAD;
        let left = (along - width / 2.0).min(right).max(PREVIEW_PAD);
        let top = (f32::from(track.top()) - height - PREVIEW_PAD)
            .max(self.appearance.metrics().toolbar + PREVIEW_PAD);
        Some(
            div()
                .id("page-slider-preview")
                .role(Role::Tooltip)
                .aria_label(label)
                .absolute()
                .left(px(left))
                .top(px(top))
                .w(px(width))
                .h(px(height))
                .p(px(PREVIEW_PAD))
                .flex()
                .flex_col()
                .rounded_md()
                .bg(surface)
                .border_1()
                .border_color(ink.opacity(alpha::RULE))
                .text_size(px(12.0))
                .child(picture)
                .child(
                    div()
                        .h(px(PREVIEW_LABEL))
                        .pt_1()
                        .truncate()
                        .text_color(ink.opacity(alpha::MUTED_TEXT))
                        .child(match name {
                            Some(name) => format!("{number} / {count} · {name}"),
                            None => format!("{number} / {count}"),
                        }),
                ),
        )
    }

    fn slider_pressed(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // As in NeeView, using the slider leaves the keyboard on the page.
        window.prevent_default();
        self.focus.focus(window, cx);
        self.page_slider.dragging = true;
        cx.notify();
        self.scrub_at(event.position.x, window, cx);
        cx.stop_propagation();
    }

    /// Follows a drag anywhere in the window. A move without the button down
    /// ends a drag whose release happened elsewhere.
    pub(super) fn slider_dragged(
        &mut self,
        event: &MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.page_slider.dragging {
            return;
        }
        if event.pressed_button != Some(MouseButton::Left) {
            self.end_drag(window, cx);
            return;
        }
        self.scrub_at(event.position.x, window, cx);
    }

    pub(super) fn slider_released(
        &mut self,
        _: &MouseUpEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.end_drag(window, cx);
    }

    /// Ends a drag, also one whose release this window will not see. A drag
    /// that held the page back for the filmstrip goes there now.
    pub(super) fn end_drag(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if std::mem::take(&mut self.page_slider.dragging) {
            if let Some(index) = self.page_slider.held.take() {
                self.scrub_to(index, window, cx);
            }
            // The drag announces where it ended, once that page is up. A
            // page still on its way announces itself when it arrives.
            if self.settled() {
                self.announcer.settle();
            }
            cx.notify();
        }
    }

    fn page_slider_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.keystroke.modifiers.modified() {
            return;
        }
        let Some((scale, _)) = self.slider_position() else {
            return;
        };
        let pages = match event.keystroke.key.as_str() {
            // Left and right follow the track on screen, so they swap with
            // the reading direction. The rest follow the value, as WAI-ARIA's
            // slider pattern asks. NeeView's SmartSlider also reverses them,
            // but its page slider never takes the keyboard focus.
            "right" => scale.rightward(),
            "left" => -scale.rightward(),
            "up" => 1,
            "down" => -1,
            "pageup" => scale.large_step(),
            "pagedown" => -scale.large_step(),
            "home" | "end" => {
                if !event.is_held {
                    let command = if event.keystroke.key == "home" {
                        CommandId::FirstPage
                    } else {
                        CommandId::LastPage
                    };
                    self.scrub_to_end(command, window, cx);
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
        self.scrub_by(pages, window, cx);
        cx.stop_propagation();
    }

    /// The bar along the bottom of the reader. It keeps its place while the
    /// book has no frame, so the canvas does not move when one arrives.
    pub(super) fn page_slider_bar(
        &self,
        ink: Hsla,
        surface: Hsla,
        colors: SliderColors,
        right: f32,
        cx: &Context<Self>,
    ) -> Option<Stateful<Div>> {
        if !self.page_slider.visible {
            return None;
        }
        let metrics = self.page_slider.metrics();
        let bar = div()
            .id("page-slider-bar")
            .on_scroll(cx.listener(Self::slider_scrolled))
            .on_hover(cx.listener(|reader, hovered: &bool, _, cx| {
                if reader.page_slider.hovered != *hovered {
                    reader.page_slider.hovered = *hovered;
                    cx.notify();
                }
            }))
            .absolute()
            .left_0()
            .bottom_0()
            .right(px(right))
            .h(px(metrics.bar))
            .bg(surface)
            .border_t_1()
            .border_color(ink.opacity(alpha::RULE))
            .flex()
            .items_center()
            .gap_3()
            .px_3()
            .text_size(px(13.0));
        let Some((scale, index)) = self.slider_position() else {
            return Some(bar);
        };
        let number = index + 1;
        let layout = self.page_slider.config.index_layout;
        let label = || {
            div()
                .flex_shrink_0()
                .text_color(ink.opacity(alpha::MUTED_TEXT))
                .child(format!("{number} / {}", scale.count()))
        };
        Some(
            bar.children((layout == SliderIndexLayout::Left).then(label))
                .child(self.page_slider_track(scale, index, ink, surface, colors, cx))
                .children((layout == SliderIndexLayout::Right).then(label)),
        )
    }

    /// The focusable track, which is what assistive technology reads as the
    /// slider.
    fn page_slider_track(
        &self,
        scale: Scale,
        index: usize,
        ink: Hsla,
        surface: Hsla,
        colors: SliderColors,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let count = scale.count();
        let number = index + 1;
        let position = scale.position(index);
        let Metrics {
            track: track_height,
            thumb,
            ..
        } = self.page_slider.metrics();
        let reader = cx.entity().downgrade();
        let step = |pages: isize| {
            let reader = reader.clone();
            move |window: &mut Window, cx: &mut gpui_kit::App| {
                let _ = reader.update(cx, |reader, cx| reader.scrub_by(pages, window, cx));
            }
        };
        let (increment, decrement) = (step(1), step(-1));
        let bounds = Rc::clone(&self.page_slider.track);
        let read = if scale.reversed {
            div().right_0().w(relative(1.0 - position))
        } else {
            div().left_0().w(relative(position))
        };
        let inner = div()
            .relative()
            .size_full()
            .child(
                canvas(move |area, _, _| bounds.set(Some(area)), |_, (), _, _| {})
                    .absolute()
                    .size_full(),
            )
            .child(
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .top(px((track_height - 2.0 * BORDER - RAIL) / 2.0))
                    .h(px(RAIL))
                    .rounded_full()
                    .bg(ink.opacity(alpha::RULE)),
            )
            .child(
                read.absolute()
                    .top(px((track_height - 2.0 * BORDER - RAIL) / 2.0))
                    .h(px(RAIL))
                    .rounded_full()
                    .bg(colors.mark),
            )
            .child(
                div()
                    .absolute()
                    .left(relative(position))
                    .ml(px(-thumb / 2.0))
                    .top(px((track_height - 2.0 * BORDER - thumb) / 2.0))
                    .size(px(thumb))
                    .rounded_full()
                    .border_2()
                    .border_color(surface)
                    .bg(colors.mark),
            );
        let pressed = self.page_slider.dragging;
        let (value, maximum) = (number as f64, count as f64);
        div()
            .id("page-slider")
            .track_focus(&self.page_slider.focus)
            .role(Role::Slider)
            .aria_label(crate::i18n::PAGE.shared())
            .aria_orientation(Orientation::Horizontal)
            .aria_min_numeric_value(1.0)
            .aria_max_numeric_value(maximum)
            .aria_numeric_value(value)
            .aria_numeric_value_step(1.0)
            .aria_value(format!("Page {number} of {count}"))
            .on_a11y_action(AccessibleAction::Increment, move |_, window, cx| {
                increment(window, cx);
            })
            .on_a11y_action(AccessibleAction::Decrement, move |_, window, cx| {
                decrement(window, cx);
            })
            .cursor(CursorStyle::PointingHand)
            .flex_1()
            .min_w_0()
            .h(px(track_height))
            .px(px(thumb / 2.0))
            .rounded_md()
            .border(px(BORDER))
            .border_color(transparent_black())
            .bg(if pressed {
                colors.pressed
            } else {
                transparent_black()
            })
            .hover(move |style| {
                style.bg(if pressed {
                    colors.pressed
                } else {
                    colors.hover
                })
            })
            .focus_visible(move |style| style.border_color(colors.focus))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::slider_pressed))
            .on_mouse_move(cx.listener(Self::slider_hovered))
            .on_hover(cx.listener(|reader, hovered: &bool, _, cx| {
                if !*hovered && reader.page_slider.hover.take().is_some() {
                    cx.notify();
                }
            }))
            .on_key_down(cx.listener(Self::page_slider_key))
            .child(inner)
    }
}

#[cfg(test)]
mod tests;
