//! The Tap Zones sub-tab's grid card: the editable tap-zone grid with a live
//! preview. Changes land in `[TapGrid]` of `keymap.toml`.

use gpui_kit::{
    ClickEvent, Context, CursorStyle, Div, FocusHandle, FontWeight, Hsla, InteractiveElement as _,
    KeyDownEvent, ParentElement as _, Role, SharedString, Stateful,
    StatefulInteractiveElement as _, Styled as _, Toggled, Window, black, div, px,
    transparent_black,
};
use lt_core::book_setting::ReadOrder;
use lt_input::{EditError, TapRect, TapZone, TapZoneGrid, TapZoneGridError};

use super::{Palette, RING, SettingsWindow, button, reveal::Reveal, zone_label};

/// How far a stepper moves a split or an edge.
const STEP: f64 = 0.05;

/// The preview's size, in pixels.
const PREVIEW_WIDTH: f32 = 264.0;

const PREVIEW_HEIGHT: f32 = 160.0;

/// How much ink tints the quarters of the preview, alternating so that
/// neighbours differ even where an outline is thin. Labels stay at the
/// theme's full text contrast on both.
pub(in super::super::super) const ZONE_FILL: f32 = 0.10;

pub(in super::super::super) const ZONE_ALTERNATE_FILL: f32 = 0.18;

/// The parts of the grid a stepper edits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in super::super::super) enum Edge {
    Column,
    Row,
    Left,
    Right,
    Top,
    Bottom,
}

impl Edge {
    const ALL: [Self; 6] = [
        Self::Column,
        Self::Row,
        Self::Left,
        Self::Right,
        Self::Top,
        Self::Bottom,
    ];

    const fn label(self) -> &'static str {
        match self {
            Self::Column => "Column split",
            Self::Row => "Row split",
            Self::Left => "Center left",
            Self::Right => "Center right",
            Self::Top => "Center top",
            Self::Bottom => "Center bottom",
        }
    }

    /// The lowest and highest value the stepper offers. The grid refuses
    /// the rest, such as a left edge past the right.
    fn bounds(self) -> (f64, f64) {
        match self {
            Self::Column | Self::Row => (STEP, 1.0 - STEP),
            _ => (0.0, 1.0),
        }
    }

    fn value(self, grid: &TapZoneGrid) -> Option<f64> {
        let center = grid.center();
        match self {
            Self::Column => Some(grid.column()),
            Self::Row => Some(grid.row()),
            Self::Left => center.map(|rect| rect.left),
            Self::Right => center.map(|rect| rect.right),
            Self::Top => center.map(|rect| rect.top),
            Self::Bottom => center.map(|rect| rect.bottom),
        }
    }

    /// `grid` with this part at `value`, if the grid takes it.
    fn with(self, grid: &TapZoneGrid, value: f64) -> Result<TapZoneGrid, TapZoneGridError> {
        let (mut column, mut row) = (grid.column(), grid.row());
        let mut center = grid.center();
        match self {
            Self::Column => column = value,
            Self::Row => row = value,
            Self::Left | Self::Right | Self::Top | Self::Bottom => {
                if let Some(rect) = &mut center {
                    match self {
                        Self::Left => rect.left = value,
                        Self::Right => rect.right = value,
                        Self::Top => rect.top = value,
                        _ => rect.bottom = value,
                    }
                }
            }
        }
        rebuilt(grid, column, row, center, grid.mirrors_rtl())
    }
}

/// A grid of `column`, `row`, `center` and `mirror_rtl` that faces as `from`
/// does: editing a grid that is saved mirrored does not turn it round.
fn rebuilt(
    from: &TapZoneGrid,
    column: f64,
    row: f64,
    center: Option<TapRect>,
    mirror_rtl: bool,
) -> Result<TapZoneGrid, TapZoneGridError> {
    let next = TapZoneGrid::new(column, row, center, mirror_rtl)?;
    Ok(if from.is_mirrored() {
        next.mirrored()
    } else {
        next
    })
}

/// `value` one step up or down, on the step's grid.
fn stepped(value: f64, steps: i32) -> f64 {
    let units = value / STEP;
    let next = if steps > 0 {
        (units + 1e-9).floor() + 1.0
    } else {
        (units - 1e-9).ceil() - 1.0
    };
    (next * STEP * 100.0).round() / 100.0
}

/// A fraction of the preview, as GPUI's single-precision lengths take it.
#[allow(clippy::cast_possible_truncation)] // Fractions of a few hundred pixels.
fn narrow(fraction: f64) -> f32 {
    fraction as f32
}

fn percent(value: f64) -> String {
    format!("{:.0}%", value * 100.0)
}

/// The focus handles of the grid card.
pub(in super::super::super) struct GridControls {
    pub(in super::super::super) column: FocusHandle,
    pub(in super::super::super) row: FocusHandle,
    pub(in super::super::super) left: FocusHandle,
    pub(in super::super::super) right: FocusHandle,
    pub(in super::super::super) top: FocusHandle,
    pub(in super::super::super) bottom: FocusHandle,
    pub(in super::super::super) mirror: FocusHandle,
    pub(in super::super::super) center: FocusHandle,
    pub(in super::super::super) reset: FocusHandle,
    pub(in super::super::super) ltr: FocusHandle,
    pub(in super::super::super) rtl: FocusHandle,
}

impl GridControls {
    /// Whether a control of the card has the keyboard.
    pub(in super::super::super) fn any_focused(&self, window: &Window) -> bool {
        [
            &self.column,
            &self.row,
            &self.left,
            &self.right,
            &self.top,
            &self.bottom,
            &self.mirror,
            &self.center,
            &self.reset,
            &self.ltr,
            &self.rtl,
        ]
        .into_iter()
        .any(|handle| handle.is_focused(window))
    }

    fn handle(&self, edge: Edge) -> &FocusHandle {
        match edge {
            Edge::Column => &self.column,
            Edge::Row => &self.row,
            Edge::Left => &self.left,
            Edge::Right => &self.right,
            Edge::Top => &self.top,
            Edge::Bottom => &self.bottom,
        }
    }
}

/// Where the preview draws each zone, as fractions of its width and height:
/// left, top, width and height.
#[derive(Clone, Debug, PartialEq)]
pub(in super::super::super) struct PreviewZones {
    pub(in super::super::super) quarters: [(TapZone, [f64; 4]); 4],
    pub(in super::super::super) center: Option<[f64; 4]>,
    /// Whether the grid is drawn reflected.
    pub(in super::super::super) mirrored: bool,
}

/// The zones of `grid` as a book would see them, for a left-to-right book or
/// for a right-to-left one, which mirrors a grid that asks to be.
pub(in super::super::super) fn preview_zones(grid: &TapZoneGrid, rtl: bool) -> PreviewZones {
    let shown = if rtl {
        grid.for_order(ReadOrder::RightToLeft)
    } else {
        *grid
    };
    let (column, center) = match (shown.is_mirrored(), shown.center()) {
        (true, center) => (
            1.0 - shown.column(),
            center.map(|rect| TapRect {
                left: 1.0 - rect.right,
                right: 1.0 - rect.left,
                ..rect
            }),
        ),
        (false, center) => (shown.column(), center),
    };
    let row = shown.row();
    PreviewZones {
        mirrored: shown.is_mirrored(),
        quarters: [
            (TapZone::L1, [0.0, 0.0, column, row]),
            (TapZone::L2, [0.0, row, column, 1.0 - row]),
            (TapZone::R1, [column, 0.0, 1.0 - column, row]),
            (TapZone::R2, [column, row, 1.0 - column, 1.0 - row]),
        ],
        center: center.map(|rect| {
            [
                rect.left,
                rect.top,
                rect.right - rect.left,
                rect.bottom - rect.top,
            ]
        }),
    }
}

/// What the preview shows, in words, from the geometry it draws.
pub(in super::super::super) fn preview_description(grid: &TapZoneGrid, rtl: bool) -> String {
    let zones = preview_zones(grid, rtl);
    let [_, _, column, row] = zones.quarters[0].1;
    let center = zones.center.map_or_else(
        || "no center zone".to_owned(),
        |[left, top, width, height]| {
            format!(
                "center zone from {} to {} across and {} to {} down",
                percent(left),
                percent(left + width),
                percent(top),
                percent(top + height)
            )
        },
    );
    format!(
        "{} book: split at {} across and {} down, {center}{}.",
        if rtl {
            "Right-to-left"
        } else {
            "Left-to-right"
        },
        percent(column),
        percent(row),
        if zones.mirrored { ", mirrored" } else { "" },
    )
}

/// Why the preview is mirrored or not.
pub(in super::super::super) fn preview_caption(grid: &TapZoneGrid, rtl: bool) -> &'static str {
    match (rtl, grid.mirrors_rtl(), grid.is_mirrored()) {
        (_, _, true) => "The saved grid is mirrored, so every book sees it mirrored.",
        (true, true, false) => "A right-to-left book mirrors the grid.",
        (true, false, false) => "A right-to-left book keeps the grid as it is.",
        (false, _, false) => "A left-to-right book never mirrors the grid.",
    }
}

/// The preview's fills, opaque and composited as the window shows them over
/// black, so that nothing under a zone shows through its label.
#[derive(Clone, Copy, Debug)]
pub(in super::super::super) struct PreviewFills {
    pub(in super::super::super) base: Hsla,
    pub(in super::super::super) quarter: Hsla,
    pub(in super::super::super) alternate: Hsla,
    pub(in super::super::super) center: Hsla,
}

pub(in super::super::super) fn preview_fills(palette: Palette) -> PreviewFills {
    let base = black().blend(palette.surface);
    PreviewFills {
        base,
        quarter: base.blend(palette.ink.opacity(ZONE_FILL)),
        alternate: base.blend(palette.ink.opacity(ZONE_ALTERNATE_FILL)),
        center: base.blend(palette.rows.current),
    }
}

/// A labelled on-off switch, with a ring while it has keyboard focus.
fn switch(
    reveal: &Reveal,
    id: &'static str,
    focus: &FocusHandle,
    label: &'static str,
    on: bool,
    palette: Palette,
    window: &Window,
) -> Stateful<Div> {
    let ink = palette.ink;
    let knob = div().size(px(12.0)).rounded_full().bg(if on {
        palette.surface
    } else {
        palette.boundary()
    });
    div()
        .id((id, 0_usize))
        .track_focus(focus)
        .role(Role::Switch)
        .aria_label(label)
        .aria_toggled(if on { Toggled::True } else { Toggled::False })
        .cursor(CursorStyle::PointingHand)
        .self_start()
        .flex()
        .items_center()
        .gap_2()
        .child(
            div()
                .p(px(1.0))
                .rounded_full()
                .border(px(RING))
                .border_color(if focus.is_focused(window) {
                    ink
                } else {
                    transparent_black()
                })
                .child(
                    div()
                        .w(px(36.0))
                        .h(px(20.0))
                        .px(px(2.0))
                        .flex()
                        .items_center()
                        .justify_start()
                        .rounded_full()
                        .border(px(1.5))
                        .border_color(if on { ink } else { palette.boundary() })
                        .bg(if on { ink } else { transparent_black() })
                        .child(if on { div().flex_1() } else { div() })
                        .child(knob),
                ),
        )
        .child(div().child(label))
        .child(
            div()
                .text_color(palette.muted())
                .child(if on { "On" } else { "Off" }),
        )
        .child(reveal.probe(focus, px(0.0)))
}

impl SettingsWindow {
    /// Moves a split or a centre edge one step.
    pub(in super::super::super) fn step_tap_grid(
        &mut self,
        edge: Edge,
        steps: i32,
        cx: &mut Context<Self>,
    ) {
        let grid = *self.model.read(cx).shortcuts().tap_grid();
        let Some(current) = edge.value(&grid) else {
            return;
        };
        let (low, high) = edge.bounds();
        // A saved value outside the stepper's range steps back in, or stays:
        // it never jumps the way the step points away from.
        let value = stepped(current, steps).clamp(low, high);
        if (value - current) * f64::from(steps) < 1e-9 {
            self.error = None;
            self.shortcuts.notice = Some(format!(
                "{} stays at {}: it cannot go further.",
                edge.label(),
                percent(current)
            ));
            cx.notify();
            return;
        }
        match edge.with(&grid, value) {
            Ok(next) => {
                if self.set_tap_grid(next, cx) {
                    self.shortcuts.notice =
                        Some(format!("{} is now {}.", edge.label(), percent(value)));
                }
            }
            Err(error) => {
                self.shortcuts.notice = None;
                self.error = Some(format!("{}: {error}", edge.label()));
                cx.notify();
            }
        }
    }

    /// Whether right-to-left books mirror the grid.
    pub fn set_tap_mirror(&mut self, mirror: bool, cx: &mut Context<Self>) {
        let grid = *self.model.read(cx).shortcuts().tap_grid();
        let Ok(next) = rebuilt(&grid, grid.column(), grid.row(), grid.center(), mirror) else {
            return;
        };
        if self.set_tap_grid(next, cx) {
            self.shortcuts.notice = Some(if mirror {
                "Right-to-left books mirror the grid.".into()
            } else {
                "Right-to-left books keep the grid as it is.".into()
            });
        }
    }

    /// Turns the centre zone off, or back on as NeeView has it.
    pub fn set_tap_center(&mut self, on: bool, cx: &mut Context<Self>) {
        let grid = *self.model.read(cx).shortcuts().tap_grid();
        let center = on.then(|| {
            TapZoneGrid::neeview()
                .center()
                .expect("NeeView's grid has a centre zone")
        });
        let Ok(next) = rebuilt(&grid, grid.column(), grid.row(), center, grid.mirrors_rtl()) else {
            return;
        };
        if self.set_tap_grid(next, cx) {
            self.shortcuts.notice = Some(if on {
                "The center zone is on.".into()
            } else {
                "The center zone is off.".into()
            });
        }
    }

    /// Returns the grid to NeeView's.
    pub fn reset_tap_grid(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.apply("Tap-zone grid", cx, |editor| {
            editor.reset_tap_grid().map_err(EditError::from)
        }) {
            self.shortcuts.notice = Some("The tap-zone grid is NeeView's again.".into());
            // The button leaves with the custom grid; the keyboard stays in
            // the card, on its first stepper.
            self.shortcuts
                .reveal
                .focus(&self.shortcuts.taps.grid.column, window, cx);
        }
        cx.notify();
    }

    /// Shows the preview as a left-to-right or a right-to-left book.
    pub fn set_tap_preview(&mut self, rtl: bool, cx: &mut Context<Self>) {
        self.shortcuts.taps.rtl_preview = rtl;
        cx.notify();
    }

    fn set_tap_grid(&mut self, grid: TapZoneGrid, cx: &mut Context<Self>) -> bool {
        self.apply("Tap-zone grid", cx, |editor| {
            editor.set_tap_grid(grid).map_err(EditError::from)
        })
    }

    fn grid_key(
        &mut self,
        edge: Edge,
        event: &KeyDownEvent,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if event.keystroke.modifiers.modified()
            || !self.shortcuts.taps.grid.handle(edge).is_focused(window)
        {
            return;
        }
        let steps = match event.keystroke.key.as_str() {
            "left" | "down" => -1,
            "right" | "up" => 1,
            _ => return,
        };
        self.step_tap_grid(edge, steps, cx);
        cx.stop_propagation();
    }

    /// The grid's preview and controls.
    pub(in super::super::super) fn tap_grid_card(
        &self,
        palette: Palette,
        window: &Window,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let grid = *self.model.read(cx).shortcuts().tap_grid();
        let controls = &self.shortcuts.taps.grid;
        let rtl = self.shortcuts.taps.rtl_preview;
        let mut heading = div().flex().items_start().gap_3().child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .child(
                    div()
                        .text_size(px(14.0))
                        .font_weight(FontWeight::MEDIUM)
                        .child("Tap-zone grid"),
                )
                .child(div().text_color(palette.muted()).child(
                    "Where the zones are. A tap in the center zone takes precedence over \
                     the quarter under it.",
                )),
        );
        if grid != TapZoneGrid::neeview() {
            heading = heading.child(
                button(
                    &self.shortcuts.reveal,
                    ("tap-grid-reset", 0),
                    &controls.reset,
                    "Reset grid",
                    "Reset the tap-zone grid to NeeView's",
                    palette,
                )
                .on_click(cx.listener(|view, _: &ClickEvent, window, cx| {
                    view.reset_tap_grid(window, cx);
                })),
            );
        }
        let mut edges = div().flex().flex_col().gap_2().flex_1().min_w(px(200.0));
        for edge in Edge::ALL {
            let Some(value) = edge.value(&grid) else {
                continue;
            };
            if edge == Edge::Left {
                edges = edges.child(self.mirror_switch(grid.mirrors_rtl(), palette, window, cx));
                edges = edges.child(self.center_switch(true, palette, window, cx));
            }
            edges = edges.child(self.spin(edge, value, palette, window, cx));
        }
        if grid.center().is_none() {
            edges = edges.child(self.mirror_switch(grid.mirrors_rtl(), palette, window, cx));
            edges = edges.child(self.center_switch(false, palette, window, cx));
        }
        let body = div()
            .flex()
            .flex_wrap()
            .gap_4()
            .child(self.preview_column(&grid, rtl, palette, window, cx))
            .child(edges);
        div()
            .id("tap-grid")
            .role(Role::Group)
            .aria_label("Tap-zone grid")
            .flex()
            .flex_col()
            .gap_3()
            .mx_3()
            .my_1()
            .px_3()
            .py_3()
            .rounded_md()
            .border_1()
            .border_color(palette.rule())
            .child(heading)
            .child(body)
    }

    fn preview_column(
        &self,
        grid: &TapZoneGrid,
        rtl: bool,
        palette: Palette,
        window: &Window,
        cx: &Context<Self>,
    ) -> Div {
        let zones = preview_zones(grid, rtl);
        let fills = preview_fills(palette);
        let ink = palette.ink;
        let description = preview_description(grid, rtl);
        let mut preview = div()
            .id("tap-grid-preview")
            .role(Role::Image)
            .aria_label("Tap-zone preview")
            .aria_description(description.clone())
            .relative()
            .w(px(PREVIEW_WIDTH))
            .h(px(PREVIEW_HEIGHT))
            .flex_shrink_0()
            .overflow_hidden()
            .rounded_md()
            .border_1()
            .border_color(palette.boundary())
            .bg(fills.base);
        let place = |rect: [f64; 4], fill, label: &'static str| {
            let at = |fraction: f64, extent: f32| px(extent * narrow(fraction));
            div()
                .absolute()
                .left(at(rect[0], PREVIEW_WIDTH))
                .top(at(rect[1], PREVIEW_HEIGHT))
                .w(at(rect[2], PREVIEW_WIDTH))
                .h(at(rect[3], PREVIEW_HEIGHT))
                .overflow_hidden()
                .flex()
                .items_center()
                .justify_center()
                .border_1()
                .border_color(palette.boundary())
                .bg(fill)
                .text_size(px(12.0))
                .text_color(ink)
                .child(label)
        };
        for (position, (zone, rect)) in zones.quarters.into_iter().enumerate() {
            let fill = if matches!(position, 0 | 3) {
                fills.quarter
            } else {
                fills.alternate
            };
            preview = preview.child(place(rect, fill, zone_label(zone)));
        }
        if let Some(rect) = zones.center {
            preview = preview.child(place(rect, fills.center, "Center"));
        }
        let controls = &self.shortcuts.taps.grid;
        let side =
            |label: &'static str, id: usize, focus: &FocusHandle, selected: bool, rtl: bool| {
                let ink = palette.ink;
                div()
                    .id(("tap-preview-side", id))
                    .track_focus(focus)
                    .role(Role::RadioButton)
                    .aria_label(label)
                    .aria_toggled(if selected {
                        Toggled::True
                    } else {
                        Toggled::False
                    })
                    .cursor(CursorStyle::PointingHand)
                    .h_7()
                    .px_2()
                    .flex()
                    .items_center()
                    .rounded_md()
                    .border(px(RING))
                    .border_color(if focus.is_focused(window) {
                        ink
                    } else {
                        transparent_black()
                    })
                    .bg(if selected {
                        palette.rows.current
                    } else {
                        transparent_black()
                    })
                    .font_weight(if selected {
                        FontWeight::MEDIUM
                    } else {
                        FontWeight::NORMAL
                    })
                    .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
                        view.set_tap_preview(rtl, cx);
                    }))
                    .child(label)
                    .child(self.shortcuts.reveal.probe(focus, px(RING)))
            };
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(preview)
            .child(
                div()
                    .id("tap-preview-sides")
                    .role(Role::RadioGroup)
                    .aria_label("Preview as")
                    .flex()
                    .gap_1()
                    .child(side("LTR preview", 0, &controls.ltr, !rtl, false))
                    .child(side("RTL preview", 1, &controls.rtl, rtl, true)),
            )
            .child(
                div()
                    .max_w(px(PREVIEW_WIDTH))
                    .text_color(palette.muted())
                    .child(SharedString::from(preview_caption(grid, rtl))),
            )
    }

    /// A split or an edge: a label, a stepper and its value.
    fn spin(
        &self,
        edge: Edge,
        value: f64,
        palette: Palette,
        window: &Window,
        cx: &Context<Self>,
    ) -> Div {
        let focus = self.shortcuts.taps.grid.handle(edge);
        let ink = palette.ink;
        let id = Edge::ALL
            .iter()
            .position(|candidate| *candidate == edge)
            .expect("every edge is listed");
        let (low, high) = edge.bounds();
        let step = |label: &'static str, steps: i32, name: String| {
            div()
                .id((label, id))
                .role(Role::Button)
                .aria_label(name)
                .cursor(CursorStyle::PointingHand)
                .size(px(28.0))
                .flex()
                .items_center()
                .justify_center()
                .rounded_md()
                .border_1()
                .border_color(palette.boundary())
                .hover(move |style| style.border_color(ink))
                .on_click(cx.listener(move |view, _: &ClickEvent, window, cx| {
                    view.shortcuts.taps.grid.handle(edge).focus(window, cx);
                    view.step_tap_grid(edge, steps, cx);
                }))
                .child(label)
        };
        div()
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .child(div().child(edge.label()))
            .child(
                div()
                    .id(("tap-grid-edge", id))
                    .track_focus(focus)
                    .role(Role::SpinButton)
                    .aria_label(edge.label())
                    .aria_value(percent(value))
                    .aria_numeric_value(value * 100.0)
                    .aria_min_numeric_value(low * 100.0)
                    .aria_max_numeric_value(high * 100.0)
                    .aria_numeric_value_step(STEP * 100.0)
                    .on_key_down(cx.listener(move |view, event, window, cx| {
                        view.grid_key(edge, event, window, cx);
                    }))
                    .flex()
                    .items_center()
                    .gap_1()
                    .p(px(1.0))
                    .rounded_lg()
                    .border(px(RING))
                    .border_color(if focus.is_focused(window) {
                        ink
                    } else {
                        transparent_black()
                    })
                    .child(step("−", -1, format!("Decrease {}", edge.label())))
                    .child(
                        div()
                            .min_w(px(56.0))
                            .flex()
                            .justify_center()
                            .font_weight(FontWeight::MEDIUM)
                            .child(percent(value)),
                    )
                    .child(step("+", 1, format!("Increase {}", edge.label())))
                    .child(self.shortcuts.reveal.probe(focus, px(RING))),
            )
    }

    fn mirror_switch(
        &self,
        on: bool,
        palette: Palette,
        window: &Window,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        switch(
            &self.shortcuts.reveal,
            "tap-grid-mirror",
            &self.shortcuts.taps.grid.mirror,
            "Mirror for right-to-left books",
            on,
            palette,
            window,
        )
        .on_click(cx.listener(move |view, _: &ClickEvent, window, cx| {
            view.shortcuts.taps.grid.mirror.focus(window, cx);
            view.set_tap_mirror(!on, cx);
        }))
    }

    fn center_switch(
        &self,
        on: bool,
        palette: Palette,
        window: &Window,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        switch(
            &self.shortcuts.reveal,
            "tap-grid-center",
            &self.shortcuts.taps.grid.center,
            "Center zone",
            on,
            palette,
            window,
        )
        .on_click(cx.listener(move |view, _: &ClickEvent, window, cx| {
            view.shortcuts.taps.grid.center.focus(window, cx);
            view.set_tap_center(!on, cx);
        }))
    }
}
