//! The reader's fixed-height, viewport-virtualized page list.

use std::sync::Arc;

use gpui_kit::{
    AccessibleAction, App, ClickEvent, Context, CursorStyle, Div, ElementId, FocusHandle,
    FontWeight, Hsla, InteractiveElement as _, KeyDownEvent, ParentElement as _, Pixels, Role,
    ScrollStrategy, StatefulInteractiveElement as _, Styled as _, UniformListScrollHandle, Window,
    div, px, transparent_black, uniform_list,
};
use lt_command::{Argument, CommandId, Invocation, ToggleMode};
use lt_core::page_order::{PageListing, PageRequest};
use lt_theme::{ColorToken, DensityMetrics, ReaderTheme};

use super::{
    ReaderView,
    theme::{alpha, paint},
};

pub(super) const WIDTH: f32 = 296.0;
/// A row at the default density, as the tests lay rows out.
#[cfg(test)]
const ROW_HEIGHT: f32 = lt_theme::Density::Comfortable.metrics().list_row;
/// Width of the keyboard focus outline. Every row reserves it.
const ROW_BORDER: f32 = 2.0;

/// Row state colours, painted over the list surface from the theme's tokens.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct RowColors {
    /// Fill of the current page's row.
    pub current: Hsla,
    /// Bar beside the current page's name.
    pub indicator: Hsla,
    /// Outline of the row under the keyboard cursor.
    pub focus: Hsla,
    /// Fill of a row under the pointer.
    pub hover: Hsla,
    /// Fill of a row while the pointer presses it.
    pub pressed: Hsla,
}

impl RowColors {
    pub fn new(theme: &ReaderTheme) -> Self {
        let color = |token| paint(theme.color(token));
        Self {
            current: color(ColorToken::ListCurrentBackground),
            indicator: color(ColorToken::ListCurrentIndicator),
            focus: color(ColorToken::ListFocusBorder),
            hover: color(ColorToken::ListHoverBackground),
            pressed: color(ColorToken::ListPressedBackground),
        }
    }
}

pub(super) struct PageList {
    pub listing: Option<Arc<dyn PageListing>>,
    pub open: bool,
    pub focus: FocusHandle,
    button_focus: FocusHandle,
    scroll: UniformListScrollHandle,
    selected: usize,
    cursor: usize,
}

impl PageList {
    pub fn new(cx: &mut Context<ReaderView>) -> Self {
        Self {
            listing: None,
            open: false,
            focus: cx.focus_handle().tab_stop(true),
            button_focus: cx.focus_handle().tab_stop(true),
            scroll: UniformListScrollHandle::new(),
            selected: 0,
            cursor: 0,
        }
    }

    pub fn follow(&mut self, listing: Option<Arc<dyn PageListing>>, selected: usize) {
        let same_order = match (&self.listing, &listing) {
            (Some(old), Some(new)) => Arc::ptr_eq(old, new),
            (None, None) => true,
            _ => false,
        };
        self.listing = listing;
        if !same_order || self.selected != selected {
            self.selected = selected;
            self.reveal(selected);
        }
    }

    /// The focus handle of the toolbar's page list button.
    pub fn button_focus(&self) -> &FocusHandle {
        &self.button_focus
    }

    pub fn focus(&mut self, window: &mut Window, cx: &mut Context<ReaderView>) {
        self.reveal(self.selected);
        self.focus.focus(window, cx);
    }

    fn reveal(&mut self, index: usize) {
        self.cursor = index;
        self.scroll.scroll_to_item(index, ScrollStrategy::Nearest);
    }

    fn viewport_height(&self) -> Pixels {
        self.scroll
            .0
            .borrow()
            .last_item_size
            .map_or(px(0.0), |size| size.item.height)
    }

    pub fn render(
        &self,
        ink: Hsla,
        surface: Hsla,
        colors: RowColors,
        metrics: DensityMetrics,
        window: &Window,
        cx: &Context<ReaderView>,
    ) -> Option<gpui_kit::Stateful<Div>> {
        if !self.open {
            return None;
        }
        let row_height = metrics.list_row;
        let listing = Arc::clone(self.listing.as_ref()?);
        let count = listing.order().len();
        let selected = self.selected;
        let cursor = self.focus.is_focused(window).then_some(self.cursor);
        let reader = cx.entity().downgrade();
        let list = uniform_list("page-rows", count, move |range, _, _| {
            range
                .map(|index| {
                    let request = listing
                        .order()
                        .request(index)
                        .expect("visible ordinal is in the order");
                    let name = listing
                        .label(request.handle())
                        .expect("an ordered occurrence has a label");
                    let name = name.replace(char::is_control, "�");
                    let selected = index == selected;
                    let focused = Some(index) == cursor;
                    let activate = {
                        let reader = reader.clone();
                        move |window: &mut Window, cx: &mut App| {
                            let _ = reader.update(cx, |reader, cx| {
                                reader.activate_page(index, request, window, cx);
                            });
                        }
                    };
                    // The page number trails the name, on the left in a
                    // right-to-left interface.
                    let mut row = crate::i18n::mirror_row(
                        div()
                            .id(ElementId::NamedInteger(
                                "page-row".into(),
                                request.handle().key(),
                            ))
                            .role(Role::ListBoxOption)
                            .aria_label(format!("{name}, page {} of {count}", index + 1))
                            .aria_position_in_set(index + 1)
                            .aria_size_of_set(count)
                            .aria_selected(selected)
                            .cursor(CursorStyle::PointingHand)
                            .relative()
                            .h(px(row_height))
                            .w_full()
                            .px_3()
                            .gap_3()
                            .flex()
                            .items_center()
                            .rounded_md()
                            .border(px(ROW_BORDER))
                            .border_color(if focused {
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
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .font_weight(if selected {
                                        FontWeight::MEDIUM
                                    } else {
                                        FontWeight::NORMAL
                                    })
                                    .child(name),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_color(ink.opacity(alpha::MUTED_TEXT))
                                    .child((index + 1).to_string()),
                            ),
                    );
                    if focused {
                        row = row.aria_active_descendant();
                    }
                    if selected {
                        // The fill alone is too faint to mark the current page.
                        // Offsets start inside the reserved focus outline.
                        // It sits on the leading edge.
                        let indicator = div()
                            .absolute()
                            .top(px(row_height / 4.0 - ROW_BORDER))
                            .bottom(px(row_height / 4.0 - ROW_BORDER))
                            .w(px(3.0))
                            .rounded_full()
                            .bg(colors.indicator);
                        let inset = px(4.0 - ROW_BORDER);
                        row = row.child(if crate::i18n::ui_direction().is_rtl() {
                            indicator.right(inset)
                        } else {
                            indicator.left(inset)
                        });
                    } else {
                        // Hover would hide the current page's fill.
                        row = row.hover(move |style| style.bg(colors.hover));
                    }
                    row
                })
                .collect()
        })
        .track_scroll(&self.scroll)
        .flex_1()
        .min_h_0()
        .w_full();
        Some(
            div()
                .id("page-list")
                // A narrower window slides the history and Effects panels
                // over this one; each panel keeps pointer events to itself.
                .occlude()
                .role(Role::ListBox)
                .aria_label(crate::i18n::PAGE_LIST.shared())
                .track_focus(&self.focus)
                .on_key_down(cx.listener(ReaderView::page_list_key))
                .absolute()
                .top(px(metrics.toolbar))
                .right_0()
                .bottom_0()
                .w(px(WIDTH))
                .flex()
                .flex_col()
                .text_size(px(13.0))
                .bg(surface)
                .border_l_1()
                .border_color(ink.opacity(alpha::RULE))
                .child(
                    div()
                        .px_4()
                        .py_3()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(crate::i18n::PAGE_LIST.shared()),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_h_0()
                        .px_2()
                        .pb_2()
                        .child(list),
                ),
        )
    }

    pub fn button(
        &self,
        ink: Hsla,
        compact: bool,
        metrics: DensityMetrics,
        cx: &Context<ReaderView>,
    ) -> Option<gpui_kit::Stateful<Div>> {
        self.listing.as_ref()?;
        let open = self.open;
        Some(
            div()
                .id("toggle-page-list")
                .track_focus(&self.button_focus)
                .role(Role::Button)
                .aria_label(crate::i18n::PAGE_LIST.shared())
                .aria_expanded(open)
                .aria_keyshortcuts("P")
                .cursor(CursorStyle::PointingHand)
                .flex_shrink_0()
                .px(super::theme::button_padding(compact))
                .h(px(metrics.text_button))
                .min_w(px(metrics.min_target))
                .flex()
                .items_center()
                .justify_center()
                .rounded_md()
                .border_2()
                .border_color(ink.opacity(alpha::RULE))
                .bg(ink.opacity(if open { alpha::SELECTED_FILL } else { 0.0 }))
                .hover(move |style| style.border_color(ink.opacity(alpha::HOVER_BORDER)))
                .focus_visible(move |style| style.border_color(ink))
                .on_click(cx.listener(|reader, _: &ClickEvent, window, cx| {
                    reader.dispatch_page_list(toggle(ToggleMode::Toggle), window, cx);
                }))
                .child(
                    // Underlined, since the faint fill alone cannot mark the state.
                    div()
                        .border_b_1()
                        .border_color(ink.opacity(if open { 1.0 } else { 0.0 }))
                        .child(crate::i18n::PAGES.shared()),
                ),
        )
    }
}

pub(super) fn toggle(mode: ToggleMode) -> Invocation {
    CommandId::TogglePageList
        .spec()
        .invocation(Some(Argument::Toggle(mode)))
        .expect("page list accepts a toggle")
}

impl ReaderView {
    /// Shows, hides or toggles the page list through the registered panel command.
    pub fn dispatch_page_list(
        &mut self,
        command: Invocation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let (CommandId::TogglePageList, Some(Argument::Toggle(mode))) =
            (command.id(), command.argument())
        else {
            return false;
        };
        if self.page_list.listing.is_none() {
            return false;
        }
        let open = match mode {
            ToggleMode::Toggle => !self.page_list.open,
            ToggleMode::On => true,
            ToggleMode::Off => false,
        };
        if open != self.page_list.open {
            self.page_list.open = open;
            if open {
                self.page_list.focus(window, cx);
            } else {
                self.focus.focus(window, cx);
            }
            cx.notify();
        }
        true
    }

    fn activate_page(
        &mut self,
        index: usize,
        request: PageRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let jump = CommandId::JumpPage
            .spec()
            .invocation(Some(Argument::PageNumber(index + 1)))
            .expect("page jumps use one-based positions");
        if self.queue_jump(jump, Some(request), window, cx) {
            self.focus.focus(window, cx);
        }
    }

    fn page_list_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.modifiers.modified() {
            return;
        }
        let list = &mut self.page_list;
        let Some(listing) = &list.listing else { return };
        let index = list.cursor;
        let last = listing.order().len() - 1;
        let next = match event.keystroke.key.as_str() {
            "up" => index.saturating_sub(1),
            "down" => (index + 1).min(last),
            "home" => 0,
            "end" => last,
            "pageup" | "pagedown" => {
                let rows =
                    (list.viewport_height() / px(self.appearance.metrics().list_row)).floor();
                // The list's height is bounded by the window and the row height is positive.
                #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                let step = (rows as usize).max(1);
                if event.keystroke.key.as_str() == "pageup" {
                    index.saturating_sub(step)
                } else {
                    (index + step).min(last)
                }
            }
            "enter" | "space" => {
                if !event.is_held {
                    let request = listing
                        .order()
                        .request(index)
                        .expect("cursor is in the order");
                    self.activate_page(index, request, window, cx);
                }
                cx.stop_propagation();
                return;
            }
            "escape" => {
                self.dispatch_page_list(toggle(ToggleMode::Off), window, cx);
                cx.stop_propagation();
                return;
            }
            _ => return,
        };
        list.reveal(next);
        cx.notify();
        cx.stop_propagation();
    }
}

#[cfg(test)]
mod tests;
