//! The reader's fixed-height, viewport-virtualized page list.

use std::sync::Arc;

use gpui_kit::{
    AccessibleAction, App, ClickEvent, Context, CursorStyle, Div, ElementId, FocusHandle,
    FontWeight, Hsla, InteractiveElement as _, KeyDownEvent, ParentElement as _, Pixels, Role,
    ScrollStrategy, StatefulInteractiveElement as _, Styled as _, Toggled, UniformListScrollHandle,
    Window, div, px, transparent_black, uniform_list,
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
pub(crate) struct RowColors {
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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum PageListTab {
    #[default]
    Pages,
    Outline,
}

pub(super) struct PageList {
    pub listing: Option<Arc<dyn PageListing>>,
    pub open: bool,
    pub tab: PageListTab,
    pub focus: FocusHandle,
    button_focus: FocusHandle,
    scroll: UniformListScrollHandle,
    outline_scroll: UniformListScrollHandle,
    selected: usize,
    cursor: usize,
    outline_cursor: usize,
    active_outline: Option<usize>,
}

fn active_outline_index(listing: &dyn PageListing, selected: usize) -> Option<usize> {
    let order = listing.order();
    let mut best: Option<(usize, usize)> = None;
    for (index, item) in listing.outline().iter().enumerate() {
        let Some(ordinal) = item.page.and_then(|handle| order.ordinal(handle)) else {
            continue;
        };
        if ordinal <= selected && best.is_none_or(|(best_ord, _)| ordinal >= best_ord) {
            best = Some((ordinal, index));
        }
    }
    best.map(|(_, index)| index)
}

impl PageList {
    pub fn new(cx: &mut Context<ReaderView>) -> Self {
        Self {
            listing: None,
            open: false,
            tab: PageListTab::Pages,
            focus: cx.focus_handle().tab_stop(true),
            button_focus: cx.focus_handle().tab_stop(true),
            scroll: UniformListScrollHandle::new(),
            outline_scroll: UniformListScrollHandle::new(),
            selected: 0,
            cursor: 0,
            outline_cursor: 0,
            active_outline: None,
        }
    }

    pub fn follow(&mut self, listing: Option<Arc<dyn PageListing>>, selected: usize) {
        let same_order = match (&self.listing, &listing) {
            (Some(old), Some(new)) => Arc::ptr_eq(old, new),
            (None, None) => true,
            _ => false,
        };
        self.listing = listing;
        let has_outline = self
            .listing
            .as_deref()
            .is_some_and(|listing| !listing.outline().is_empty());
        if !has_outline {
            self.tab = PageListTab::Pages;
        }
        if !same_order {
            self.outline_cursor = 0;
        }
        if !same_order || self.selected != selected {
            self.selected = selected;
            self.active_outline = self
                .listing
                .as_deref()
                .and_then(|listing| active_outline_index(listing, selected));
            self.reveal_page(selected);
            if let Some(active) = self.active_outline {
                self.reveal_outline(active);
            } else if !same_order && has_outline {
                self.reveal_outline(0);
            }
        }
    }

    /// The focus handle of the toolbar's page list button.
    pub fn button_focus(&self) -> &FocusHandle {
        &self.button_focus
    }

    pub fn focus(&mut self, window: &mut Window, cx: &mut Context<ReaderView>) {
        self.reveal_active();
        self.focus.focus(window, cx);
    }

    pub fn select_tab(&mut self, tab: PageListTab) {
        let has_outline = self
            .listing
            .as_deref()
            .is_some_and(|listing| !listing.outline().is_empty());
        let next = if has_outline { tab } else { PageListTab::Pages };
        if self.tab == next {
            return;
        }
        self.tab = next;
        self.reveal_active();
    }

    fn reveal_active(&mut self) {
        match self.tab {
            PageListTab::Pages => self.reveal_page(self.selected),
            PageListTab::Outline => {
                let len = self
                    .listing
                    .as_deref()
                    .map_or(0, |listing| listing.outline().len());
                if len > 0 {
                    let target = self
                        .active_outline
                        .unwrap_or(self.outline_cursor)
                        .min(len - 1);
                    self.reveal_outline(target);
                }
            }
        }
    }

    fn reveal_page(&mut self, index: usize) {
        self.cursor = index;
        self.scroll.scroll_to_item(index, ScrollStrategy::Nearest);
    }

    fn reveal_outline(&mut self, index: usize) {
        self.outline_cursor = index;
        self.outline_scroll
            .scroll_to_item(index, ScrollStrategy::Nearest);
    }

    fn viewport_height(&self) -> Pixels {
        let handle = match self.tab {
            PageListTab::Pages => &self.scroll,
            PageListTab::Outline => &self.outline_scroll,
        };
        handle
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
        let outline_count = listing.outline().len();
        let has_outline = outline_count > 0;
        let tab = if has_outline {
            self.tab
        } else {
            PageListTab::Pages
        };
        let is_focused = self.focus.is_focused(window);
        let reader = cx.entity().downgrade();
        let list_element = match tab {
            PageListTab::Pages => {
                let count = listing.order().len();
                let selected = self.selected;
                let cursor = is_focused.then_some(self.cursor);
                let list_reader = reader.clone();
                let list_listing = Arc::clone(&listing);
                uniform_list("page-rows", count, move |range, _, _| {
                    let listing = &list_listing;
                    let reader = &list_reader;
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
                                    .on_a11y_action(
                                        AccessibleAction::Click,
                                        move |_, window, cx| {
                                            activate(window, cx);
                                        },
                                    )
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
                .w_full()
            }
            PageListTab::Outline => {
                let active_outline = self.active_outline;
                let cursor = is_focused.then_some(self.outline_cursor);
                let list_reader = reader.clone();
                let list_listing = Arc::clone(&listing);
                uniform_list("outline-rows", outline_count, move |range, _, _| {
                    let outline = list_listing.outline();
                    let order = list_listing.order();
                    let rtl = crate::i18n::ui_direction().is_rtl();
                    range
                        .map(|index| {
                            let item = &outline[index];
                            let cleaned = item.title.replace(char::is_control, " ");
                            let trimmed = cleaned.trim();
                            let target = item.page.and_then(|handle| {
                                let ordinal = order.ordinal(handle)?;
                                let request = order.request(ordinal)?;
                                Some((ordinal, request))
                            });
                            let title = if trimmed.is_empty() {
                                match target {
                                    Some((ordinal, _)) => format!("Page {}", ordinal + 1),
                                    None => "Untitled".to_owned(),
                                }
                            } else {
                                trimmed.to_owned()
                            };
                            let selected = Some(index) == active_outline;
                            let focused = Some(index) == cursor;
                            let indent = f32::from(item.depth.min(8)) * 12.0;
                            let aria_label = match target {
                                Some((ordinal, _)) if !trimmed.is_empty() => {
                                    format!("{title}, page {}", ordinal + 1)
                                }
                                _ => title.clone(),
                            };
                            let aria_description = match (target.is_some(), item.depth) {
                                (false, 0) => Some("Heading".to_owned()),
                                (false, depth) => Some(format!("Heading, level {}", depth + 1)),
                                (true, 0) => None,
                                (true, depth) => Some(format!("Level {}", depth + 1)),
                            };
                            let mut label = div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .font_weight(if selected {
                                    FontWeight::MEDIUM
                                } else {
                                    FontWeight::NORMAL
                                })
                                .child(title);
                            if rtl {
                                label = label.text_right();
                            }
                            if indent > 0.0 {
                                label = if rtl {
                                    label.pr(px(indent))
                                } else {
                                    label.pl(px(indent))
                                };
                            }
                            if target.is_none() {
                                label = label.text_color(ink.opacity(alpha::MUTED_TEXT));
                            }
                            let mut base = div()
                                .id(ElementId::NamedInteger(
                                    "outline-row".into(),
                                    u64::try_from(index).unwrap_or(u64::MAX),
                                ))
                                .role(Role::ListBoxOption)
                                .aria_label(aria_label)
                                .aria_position_in_set(index + 1)
                                .aria_size_of_set(outline_count)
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
                                .child(label);
                            if let Some(description) = aria_description {
                                base = base.aria_description(description);
                            }
                            if let Some((ordinal, request)) = target {
                                let activate = {
                                    let reader = list_reader.clone();
                                    move |window: &mut Window, cx: &mut App| {
                                        let _ = reader.update(cx, |reader, cx| {
                                            reader.activate_page(ordinal, request, window, cx);
                                        });
                                    }
                                };
                                base = base
                                    .aria_selected(selected)
                                    .cursor(CursorStyle::PointingHand)
                                    .active(move |style| style.bg(colors.pressed))
                                    .on_click({
                                        let activate = activate.clone();
                                        move |_: &ClickEvent, window, cx| activate(window, cx)
                                    })
                                    .on_a11y_action(
                                        AccessibleAction::Click,
                                        move |_, window, cx| {
                                            activate(window, cx);
                                        },
                                    )
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .text_color(ink.opacity(alpha::MUTED_TEXT))
                                            .child((ordinal + 1).to_string()),
                                    );
                            }
                            let mut row = crate::i18n::mirror_row(base);
                            if focused {
                                row = row.aria_active_descendant();
                            }
                            if selected {
                                let indicator = div()
                                    .absolute()
                                    .top(px(row_height / 4.0 - ROW_BORDER))
                                    .bottom(px(row_height / 4.0 - ROW_BORDER))
                                    .w(px(3.0))
                                    .rounded_full()
                                    .bg(colors.indicator);
                                let inset = px(4.0 - ROW_BORDER);
                                row = row.child(if rtl {
                                    indicator.right(inset)
                                } else {
                                    indicator.left(inset)
                                });
                            } else if target.is_some() {
                                row = row.hover(move |style| style.bg(colors.hover));
                            }
                            row
                        })
                        .collect()
                })
                .track_scroll(&self.outline_scroll)
                .flex_1()
                .min_h_0()
                .w_full()
            }
        };
        let list_label = match tab {
            PageListTab::Pages => crate::i18n::PAGE_LIST.shared(),
            PageListTab::Outline => crate::i18n::OUTLINE.shared(),
        };
        let mut panel = div()
            .id("page-list")
            // A narrower window slides the history and Effects panels
            // over this one; each panel keeps pointer events to itself.
            .occlude()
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
            );
        if has_outline {
            let tab_button =
                |id: &'static str, label: String, choice: PageListTab, active: bool| {
                    let reader = reader.clone();
                    let switch = move |window: &mut Window, cx: &mut App| {
                        let _ = reader.update(cx, |reader, cx| {
                            reader.page_list.select_tab(choice);
                            reader.page_list.focus.focus(window, cx);
                            cx.notify();
                        });
                    };
                    let mut button = div()
                        .id(id)
                        .role(Role::Button)
                        .aria_label(label.clone())
                        .aria_toggled(if active {
                            Toggled::True
                        } else {
                            Toggled::False
                        })
                        .cursor(CursorStyle::PointingHand)
                        .flex_1()
                        .min_w_0()
                        .px_2()
                        .h(px(metrics.text_button))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded_md()
                        .border_1()
                        .border_color(ink.opacity(if active {
                            alpha::HOVER_BORDER
                        } else {
                            alpha::RULE
                        }))
                        .bg(if active {
                            colors.current
                        } else {
                            transparent_black()
                        })
                        .font_weight(if active {
                            FontWeight::MEDIUM
                        } else {
                            FontWeight::NORMAL
                        })
                        .on_click({
                            let switch = switch.clone();
                            move |_: &ClickEvent, window, cx| switch(window, cx)
                        })
                        .on_a11y_action(AccessibleAction::Click, move |_, window, cx| {
                            switch(window, cx);
                        })
                        .child(div().min_w_0().truncate().child(label));
                    if !active {
                        button = button.hover(move |style| style.bg(colors.hover));
                    }
                    button
                };
            panel = panel.child(crate::i18n::mirror_row(
                div()
                    .id("page-list-tabs")
                    .role(Role::Group)
                    .aria_label(crate::i18n::PAGE_LIST.shared())
                    .px_3()
                    .pb_2()
                    .gap_2()
                    .flex()
                    .items_center()
                    .child(tab_button(
                        "page-list-tab-pages",
                        crate::i18n::PAGES.get().into_owned(),
                        PageListTab::Pages,
                        tab == PageListTab::Pages,
                    ))
                    .child(tab_button(
                        "page-list-tab-outline",
                        format!("{} ({outline_count})", crate::i18n::OUTLINE.get()),
                        PageListTab::Outline,
                        tab == PageListTab::Outline,
                    )),
            ));
        }
        Some(
            panel.child(
                div()
                    .id("page-list-box")
                    .role(Role::ListBox)
                    .aria_label(list_label)
                    .track_focus(&self.focus)
                    .on_key_down(cx.listener(ReaderView::page_list_key))
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .px_2()
                    .pb_2()
                    .child(list_element),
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
        let Some(listing) = list.listing.clone() else {
            return;
        };
        let has_outline = !listing.outline().is_empty();
        if has_outline && matches!(event.keystroke.key.as_str(), "left" | "right") {
            let rtl = crate::i18n::ui_direction().is_rtl();
            let outline = (event.keystroke.key.as_str() == "right") ^ rtl;
            list.select_tab(if outline {
                PageListTab::Outline
            } else {
                PageListTab::Pages
            });
            cx.notify();
            cx.stop_propagation();
            return;
        }
        let tab = if has_outline {
            list.tab
        } else {
            PageListTab::Pages
        };
        let (index, count) = match tab {
            PageListTab::Pages => (list.cursor, listing.order().len()),
            PageListTab::Outline => (list.outline_cursor, listing.outline().len()),
        };
        let Some(last) = count.checked_sub(1) else {
            return;
        };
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
                    match tab {
                        PageListTab::Pages => {
                            if let Some(request) = listing.order().request(index) {
                                self.activate_page(index, request, window, cx);
                            }
                        }
                        PageListTab::Outline => {
                            if let Some(handle) =
                                listing.outline().get(index).and_then(|item| item.page)
                                && let Some(ordinal) = listing.order().ordinal(handle)
                                && let Some(request) = listing.order().request(ordinal)
                            {
                                self.activate_page(ordinal, request, window, cx);
                            }
                        }
                    }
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
        match tab {
            PageListTab::Pages => list.reveal_page(next),
            PageListTab::Outline => list.reveal_outline(next),
        }
        cx.notify();
        cx.stop_propagation();
    }
}

#[cfg(test)]
mod tests;
