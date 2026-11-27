//! Draws the Effects panel: the book's profile and its switch, the layer
//! list, and the selected layer's effect and fields.

use gpui_kit::{
    AccessibleAction, App, ClickEvent, Context, CursorStyle, Div, FontWeight, Hsla,
    InteractiveElement as _, IntoElement, ParentElement as _, Role, SharedString, Stateful,
    StatefulInteractiveElement as _, Styled as _, Toggled, Window, div, px, rgba,
    transparent_black,
};
use lt_core::effect::{Argb, EffectLayer, EffectStack, MAX_LAYERS, MAX_POINTS, MIN_POINTS};

use super::{
    Change, Control, Field, ReaderView, color, color_name, fields, format_number, kind_label,
    kinds, number, palette, points,
};
use crate::reader::{page_list::RowColors, theme::alpha};

/// The panel's width.
pub(in crate::reader) const WIDTH: f32 = 312.0;
/// Width of a keyboard focus ring. Every control reserves it.
const RING: f32 = 2.0;
/// Height of a layer row.
const ROW_HEIGHT: f32 = 34.0;

/// The colours the panel draws with.
#[derive(Clone, Copy)]
pub(in crate::reader) struct Paint {
    /// Text and control boundaries.
    pub ink: Hsla,
    /// The panel's surface.
    pub surface: Hsla,
    /// The layer list's fills and outlines.
    pub rows: RowColors,
}

impl Paint {
    fn muted(self) -> Hsla {
        self.ink.opacity(alpha::MUTED_TEXT)
    }

    fn rule(self) -> Hsla {
        self.ink.opacity(alpha::RULE)
    }

    /// Boundaries that identify a control, held to WCAG 1.4.11.
    fn boundary(self) -> Hsla {
        self.ink.opacity(alpha::HOVER_BORDER)
    }
}

fn toggled(on: bool) -> Toggled {
    if on { Toggled::True } else { Toggled::False }
}

/// The outline a focused control shows, reserved on every control so
/// focus does not move the layout.
fn ring(element: Stateful<Div>, focused: bool, ink: Hsla) -> Stateful<Div> {
    element
        .p(px(1.0))
        .rounded_lg()
        .border(px(RING))
        .border_color(if focused { ink } else { transparent_black() })
}

/// Whether a colour group shows its own outline: when no swatch is checked,
/// none can carry the keyboard's.
pub(super) fn group_ring(focused: bool, current: Option<Argb>) -> bool {
    focused && current.is_none()
}

/// Whether a swatch shows the keyboard's outline: the checked one of the
/// group that has the keyboard.
pub(super) fn swatch_ring(focused: bool, checked: bool) -> bool {
    focused && checked
}

fn heading(text: impl Into<SharedString>, paint: Paint) -> Div {
    div()
        .pt_2()
        .text_color(paint.muted())
        .font_weight(FontWeight::MEDIUM)
        .child(text.into())
}

impl ReaderView {
    /// Draws the panel, if it is open, `right` pixels from the window's edge.
    pub(in crate::reader) fn effects_panel(
        &self,
        paint: Paint,
        right: f32,
        window: &Window,
        cx: &Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        if !self.effects.open {
            return None;
        }
        let stack = &self.effects.profile().effects;
        let stack_on = stack.enabled;
        let header = div()
            .px_4()
            .py_3()
            .flex()
            .items_center()
            .justify_between()
            .border_b_1()
            .border_color(paint.rule())
            .child(div().font_weight(FontWeight::SEMIBOLD).child("Effects"))
            .child(self.effect_switch(
                Control::Enabled,
                "Effects",
                stack.enabled,
                move |reader, window, cx| reader.set_effects_enabled(!stack_on, window, cx),
                paint,
                window,
                cx,
            ));
        let editor = stack
            .layers
            .get(self.effects.layer())
            .map(|layer| self.effect_editor(layer, paint, window, cx));
        Some(
            div()
                .id("effects-panel")
                // A narrow window slides the panel over its neighbours, so
                // pointer events stop here rather than reach their rows.
                .occlude()
                .role(Role::Group)
                .aria_label("Effects")
                .on_key_down(cx.listener(Self::effects_key))
                .absolute()
                .top(px(self.appearance.metrics().toolbar))
                .right(px(right))
                .bottom_0()
                .w(px(WIDTH))
                .flex()
                .flex_col()
                .text_size(px(13.0))
                .bg(paint.surface)
                .border_l_1()
                .border_color(paint.rule())
                .child(header)
                .child(
                    div()
                        .id("effects-body")
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .px_3()
                        .pb_4()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(self.effect_profiles(paint, window, cx))
                        .child(self.effect_layers(stack, paint, window, cx))
                        .children(editor),
                ),
        )
    }

    fn control_action(
        &self,
        control: Control,
        action: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
        cx: &Context<Self>,
    ) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
        cx.listener(move |reader: &mut Self, _: &ClickEvent, window, cx| {
            reader.effects.focus(control).focus(window, cx);
            action(reader, window, cx);
        })
    }

    /// A switch with its state beside it.
    #[allow(clippy::too_many_arguments)] // A control's identity, state, action and paint.
    fn effect_switch(
        &self,
        control: Control,
        label: &'static str,
        on: bool,
        action: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
        paint: Paint,
        window: &Window,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let Paint { ink, surface, .. } = paint;
        let focus = self.effects.focus(control);
        let knob =
            div()
                .size(px(12.0))
                .rounded_full()
                .bg(if on { surface } else { paint.boundary() });
        div()
            .id(("effect-switch", control.index()))
            .track_focus(focus)
            .role(Role::Switch)
            .aria_label(label)
            .aria_toggled(toggled(on))
            .cursor(CursorStyle::PointingHand)
            .flex()
            .items_center()
            .gap_2()
            .on_click(self.control_action(control, action, cx))
            .child(
                ring(
                    div().id(("effect-track", control.index())),
                    focus.is_focused(window),
                    ink,
                )
                .rounded_full()
                .child(
                    div()
                        .w(px(36.0))
                        .h(px(20.0))
                        .px(px(2.0))
                        .flex()
                        .items_center()
                        .rounded_full()
                        .border(px(1.5))
                        .border_color(if on { ink } else { paint.boundary() })
                        .bg(if on { ink } else { transparent_black() })
                        .child(if on { div().flex_1() } else { div() })
                        .child(knob),
                ),
            )
            .child(
                div()
                    .text_color(paint.muted())
                    .child(if on { "On" } else { "Off" }),
            )
    }

    /// A text button. One that cannot act now is dimmed and says so.
    #[allow(clippy::too_many_arguments)] // A control's identity, state, action and paint.
    fn effect_button(
        &self,
        control: Control,
        label: &'static str,
        available: bool,
        action: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
        paint: Paint,
        window: &Window,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let ink = paint.ink;
        let focus = self.effects.focus(control);
        let mut button = ring(
            div()
                .id(("effect-button", control.index()))
                .track_focus(focus)
                .role(Role::Button)
                .aria_label(label),
            focus.is_focused(window),
            ink,
        )
        .on_click(self.control_action(control, action, cx))
        .child(
            div()
                .h(px(26.0))
                .px_2()
                .flex()
                .items_center()
                .rounded_md()
                .border_1()
                .border_color(if available {
                    paint.boundary()
                } else {
                    paint.rule()
                })
                .text_color(if available { ink } else { paint.muted() })
                .child(label),
        );
        if available {
            button = button.cursor(CursorStyle::PointingHand);
        } else {
            button = button.aria_description("Unavailable");
        }
        button
    }

    /// The profiles as a radio group, and the buttons that add, copy and
    /// delete one.
    fn effect_profiles(&self, paint: Paint, window: &Window, cx: &Context<Self>) -> Div {
        let effects = &self.effects;
        let focus = effects.focus(Control::Profiles);
        let focused = focus.is_focused(window);
        let selected = effects.profile().id;
        let count = effects.profiles.profiles.len();
        let mut group = div()
            .id("effect-profiles")
            .track_focus(focus)
            .role(Role::RadioGroup)
            .aria_label("Effect profile")
            .on_key_down(cx.listener(Self::effect_profiles_key))
            .flex()
            .flex_wrap()
            .gap_1();
        for (position, profile) in effects.profiles.profiles.iter().enumerate() {
            let id = profile.id;
            let checked = id == selected;
            group = group.child(
                chip(
                    ("effect-profile", position),
                    profile.display_name().to_owned(),
                    checked,
                    focused && checked,
                    paint,
                )
                .aria_position_in_set(position + 1)
                .aria_size_of_set(count)
                .on_click(self.control_action(
                    Control::Profiles,
                    move |reader, _, cx| reader.select_effect_profile(id, cx),
                    cx,
                )),
            );
        }
        let can_delete = effects.profiles.can_delete(selected);
        let can_create = effects.profiles.can_create();
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(heading("Profile", paint))
            .child(group)
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .child(self.effect_button(
                        Control::NewProfile,
                        "New",
                        can_create,
                        Self::new_effect_profile,
                        paint,
                        window,
                        cx,
                    ))
                    .child(self.effect_button(
                        Control::CopyProfile,
                        "Duplicate",
                        can_create,
                        Self::copy_effect_profile,
                        paint,
                        window,
                        cx,
                    ))
                    .child(self.effect_button(
                        Control::DeleteProfile,
                        "Delete",
                        can_delete,
                        Self::delete_effect_profile,
                        paint,
                        window,
                        cx,
                    )),
            )
    }

    /// The layers, top first, as a list box, and the buttons that add, move
    /// and remove them.
    fn effect_layers(
        &self,
        stack: &EffectStack,
        paint: Paint,
        window: &Window,
        cx: &Context<Self>,
    ) -> Div {
        let Paint { ink, rows, .. } = paint;
        let focus = self.effects.focus(Control::Layers);
        let focused = focus.is_focused(window);
        let layer = self.effects.layer();
        let count = stack.layers.len();
        let mut list = div()
            .id("effect-layers")
            .track_focus(focus)
            .role(Role::ListBox)
            .aria_label("Effect layers, top first")
            .on_key_down(cx.listener(Self::effect_layers_key))
            .flex()
            .flex_col();
        for (index, entry) in stack.layers.iter().enumerate() {
            let selected = index == layer;
            let mut row = div()
                .id(("effect-layer", index))
                .role(Role::ListBoxOption)
                .aria_label(layer_name(entry, index, count))
                .aria_position_in_set(index + 1)
                .aria_size_of_set(count)
                .aria_selected(selected)
                .cursor(CursorStyle::PointingHand)
                .h(px(ROW_HEIGHT))
                .px_2()
                .flex()
                .items_center()
                .gap_2()
                .rounded_md()
                .border(px(RING))
                .border_color(if focused && selected {
                    rows.focus
                } else {
                    transparent_black()
                })
                .bg(if selected {
                    rows.current
                } else {
                    transparent_black()
                })
                .on_click(self.control_action(
                    Control::Layers,
                    move |reader, _, cx| reader.select_effect_layer(index, cx),
                    cx,
                ))
                .child(
                    // The layer's switch, which a click flips without
                    // choosing the row; Space flips the selected row's.
                    div()
                        .id(("effect-layer-switch", index))
                        .size(px(14.0))
                        .flex_shrink_0()
                        .rounded_sm()
                        .border_1()
                        .border_color(paint.boundary())
                        .bg(if entry.enabled {
                            ink
                        } else {
                            transparent_black()
                        })
                        .on_click(cx.listener(move |reader, _: &ClickEvent, window, cx| {
                            reader.toggle_effect_layer(index, window, cx);
                            cx.stop_propagation();
                        })),
                )
                .child(
                    div()
                        .flex_1()
                        .truncate()
                        .text_color(if entry.enabled { ink } else { paint.muted() })
                        .child(kind_label(entry.kind())),
                );
            if focused && selected {
                row = row.aria_active_descendant();
            }
            if !selected {
                row = row.hover(move |style| style.bg(rows.hover));
            }
            list = list.child(row);
        }
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(heading(format!("Layers ({count} of {MAX_LAYERS})"), paint))
            .child(list)
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .child(self.effect_button(
                        Control::AddLayer,
                        "Add",
                        stack.can_add(),
                        Self::add_effect_layer,
                        paint,
                        window,
                        cx,
                    ))
                    .child(self.effect_button(
                        Control::MoveUp,
                        "Up",
                        stack.can_move_up(layer),
                        |reader, window, cx| reader.move_effect_layer(true, window, cx),
                        paint,
                        window,
                        cx,
                    ))
                    .child(self.effect_button(
                        Control::MoveDown,
                        "Down",
                        stack.can_move_down(layer),
                        |reader, window, cx| reader.move_effect_layer(false, window, cx),
                        paint,
                        window,
                        cx,
                    ))
                    .child(self.effect_button(
                        Control::RemoveLayer,
                        "Remove",
                        stack.can_remove(layer),
                        Self::remove_effect_layer,
                        paint,
                        window,
                        cx,
                    )),
            )
    }

    /// The selected layer's switch, effect and fields.
    fn effect_editor(
        &self,
        entry: &EffectLayer,
        paint: Paint,
        window: &Window,
        cx: &Context<Self>,
    ) -> Div {
        let focus = self.effects.focus(Control::Kind);
        let focused = focus.is_focused(window);
        let current = entry.kind();
        let count = kinds().count();
        let mut group = div()
            .id("effect-kind")
            .track_focus(focus)
            .role(Role::RadioGroup)
            .aria_label("Effect")
            .on_key_down(cx.listener(Self::effect_kind_key))
            .flex()
            .flex_wrap()
            .gap_1();
        for (position, kind) in kinds().enumerate() {
            let checked = kind == current;
            group = group.child(
                chip(
                    ("effect-type", position),
                    kind_label(kind),
                    checked,
                    focused && checked,
                    paint,
                )
                .aria_position_in_set(position + 1)
                .aria_size_of_set(count)
                .on_click(self.control_action(
                    Control::Kind,
                    move |reader, window, cx| reader.set_effect_kind(kind, window, cx),
                    cx,
                )),
            );
        }
        let resettable = entry
            .effect
            .as_ref()
            .is_some_and(|effect| !effect.is_default());
        let mut editor = div()
            .flex()
            .flex_col()
            .gap_1()
            .child(heading(
                format!(
                    "Layer {} · {}",
                    self.effects.layer() + 1,
                    kind_label(current)
                ),
                paint,
            ))
            .child(self.effect_switch(
                Control::LayerEnabled,
                "Layer",
                entry.enabled,
                |reader, window, cx| {
                    let layer = reader.effects.layer();
                    reader.toggle_effect_layer(layer, window, cx);
                },
                paint,
                window,
                cx,
            ))
            .child(group)
            .child(self.effect_button(
                Control::Reset,
                "Reset",
                resettable,
                Self::reset_effect_layer,
                paint,
                window,
                cx,
            ));
        if let Some(effect) = &entry.effect {
            let fields = fields(effect);
            let mut index = 0;
            while index < fields.len() {
                let field = fields[index];
                editor =
                    match field {
                        Field::AddPoint => {
                            // The two point buttons share a row.
                            index += 1;
                            let points = points(effect).len();
                            editor.child(
                                div()
                                    .flex()
                                    .child(self.effect_point_button(
                                        index - 1,
                                        Field::AddPoint,
                                        points < MAX_POINTS,
                                        paint,
                                        window,
                                        cx,
                                    ))
                                    .child(self.effect_point_button(
                                        index,
                                        Field::RemovePoint,
                                        points > MIN_POINTS,
                                        paint,
                                        window,
                                        cx,
                                    )),
                            )
                        }
                        _ if field.is_color() => editor.child(self.effect_color(
                            index,
                            field,
                            color(effect, field),
                            paint,
                            window,
                            cx,
                        )),
                        _ => editor.children(number(effect, field).map(|value| {
                            self.effect_number(index, field, value, paint, window, cx)
                        })),
                    };
                index += 1;
            }
        }
        editor
    }

    fn effect_point_button(
        &self,
        index: usize,
        field: Field,
        available: bool,
        paint: Paint,
        window: &Window,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let label = if field == Field::AddPoint {
            "Add point"
        } else {
            "Remove point"
        };
        self.effect_button(
            Control::Field(index),
            label,
            available,
            move |reader, window, cx| reader.change_effect_field(field, Change::Press, window, cx),
            paint,
            window,
            cx,
        )
    }

    /// A number as a spin button between steppers.
    fn effect_number(
        &self,
        index: usize,
        field: Field,
        value: f64,
        paint: Paint,
        window: &Window,
        cx: &Context<Self>,
    ) -> Div {
        let (min, max, step) = field.range().expect("a numeric field has a range");
        let control = Control::Field(index);
        let focus = self.effects.focus(control);
        let ink = paint.ink;
        let label = field.label();
        let shown = format_number(value, step);
        let reader = cx.entity().downgrade();
        let stepper = |sign: &'static str, name: String, steps: i32| {
            div()
                .id((
                    if steps < 0 {
                        "effect-decrease"
                    } else {
                        "effect-increase"
                    },
                    index,
                ))
                .role(Role::Button)
                .aria_label(name)
                .cursor(CursorStyle::PointingHand)
                .size(px(26.0))
                .flex()
                .items_center()
                .justify_center()
                .rounded_md()
                .border_1()
                .border_color(paint.boundary())
                .hover(move |style| style.border_color(ink))
                .on_click(self.control_action(
                    control,
                    move |reader, window, cx| {
                        reader.change_effect_field(field, Change::Step(steps), window, cx);
                    },
                    cx,
                ))
                .child(sign)
        };
        let step_by = |steps: i32| {
            let reader = reader.clone();
            move |_: Option<&_>, window: &mut Window, cx: &mut App| {
                let _ = reader.update(cx, |reader, cx| {
                    reader.change_effect_field(field, Change::Step(steps), window, cx);
                });
            }
        };
        div()
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .child(div().flex_1().truncate().child(label.clone()))
            .child(
                ring(
                    div()
                        .id(("effect-number", index))
                        .track_focus(focus)
                        .role(Role::SpinButton)
                        .aria_label(label.clone())
                        .aria_value(shown.clone())
                        .aria_numeric_value(value)
                        .aria_min_numeric_value(min)
                        .aria_max_numeric_value(max)
                        .aria_numeric_value_step(step)
                        .on_a11y_action(AccessibleAction::Increment, step_by(1))
                        .on_a11y_action(AccessibleAction::Decrement, step_by(-1))
                        .on_key_down(cx.listener(move |reader, event, window, cx| {
                            reader.effect_field_key(field, event, window, cx);
                        })),
                    focus.is_focused(window),
                    ink,
                )
                .flex()
                .items_center()
                .gap_1()
                .child(stepper("−", format!("Decrease {label}"), -1))
                .child(
                    div()
                        .min_w(px(64.0))
                        .flex()
                        .justify_center()
                        .font_weight(FontWeight::MEDIUM)
                        .child(shown),
                )
                .child(stepper("+", format!("Increase {label}"), 1)),
            )
    }

    /// A colour as a radio group of swatches. A colour no swatch shows, as
    /// an imported profile may hold, is shown checked after them.
    fn effect_color(
        &self,
        index: usize,
        field: Field,
        current: Option<Argb>,
        paint: Paint,
        window: &Window,
        cx: &Context<Self>,
    ) -> Div {
        let control = Control::Field(index);
        let focus = self.effects.focus(control);
        let focused = focus.is_focused(window);
        let label = field.label();
        let choices = palette(current);
        let count = choices.len();
        let mut group = ring(
            div()
                .id(("effect-colors", index))
                .track_focus(focus)
                .role(Role::RadioGroup)
                .aria_label(label.clone())
                .aria_value(current.map_or_else(String::new, color_name))
                .on_key_down(cx.listener(move |reader, event, window, cx| {
                    reader.effect_field_key(field, event, window, cx);
                })),
            group_ring(focused, current),
            paint.ink,
        )
        .flex()
        .flex_wrap()
        .gap_1();
        for (position, (name, swatch)) in choices.into_iter().enumerate() {
            let checked = Some(swatch) == current;
            let ringed = swatch_ring(focused, checked);
            let mut chip = div()
                .id(("effect-swatch", index * 64 + position))
                .role(Role::RadioButton)
                .aria_label(name)
                .aria_toggled(toggled(checked))
                .aria_position_in_set(position + 1)
                .aria_size_of_set(count)
                .cursor(CursorStyle::PointingHand)
                .p(px(1.0))
                .rounded_md()
                .border(px(RING))
                .border_color(if ringed {
                    paint.ink
                } else {
                    transparent_black()
                })
                .on_click(self.control_action(
                    control,
                    move |reader, window, cx| {
                        reader.change_effect_field(field, Change::Color(swatch), window, cx);
                    },
                    cx,
                ))
                .child(
                    // The checked swatch has a heavy ink edge, whether or
                    // not the keyboard is on the group; the ring around it
                    // is the keyboard's.
                    if checked {
                        div().border_2().border_color(paint.ink)
                    } else {
                        div().border_1().border_color(paint.boundary())
                    }
                    .size(px(18.0))
                    .rounded_sm()
                    .bg(rgba(u32::from_be_bytes([
                        swatch.r, swatch.g, swatch.b, swatch.a,
                    ]))),
                );
            if ringed {
                chip = chip.aria_active_descendant();
            }
            group = group.child(chip);
        }
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(div().child(label))
            .child(group)
    }
}

/// What assistive technology reads for a layer row.
fn layer_name(entry: &EffectLayer, index: usize, count: usize) -> String {
    let state = if entry.enabled { "on" } else { "off" };
    let place = if index == 0 {
        ", top".to_owned()
    } else if index + 1 == count {
        ", bottom".to_owned()
    } else {
        String::new()
    };
    format!("{}{place}, {state}", kind_label(entry.kind()))
}

/// A choice in a radio group: ink when checked, outlined otherwise.
fn chip(
    id: (&'static str, usize),
    label: impl Into<SharedString>,
    checked: bool,
    ring: bool,
    paint: Paint,
) -> Stateful<Div> {
    let Paint { ink, surface, .. } = paint;
    let label = label.into();
    let chip = div()
        .id(id)
        .role(Role::RadioButton)
        .aria_label(label.clone())
        .aria_toggled(toggled(checked))
        .cursor(CursorStyle::PointingHand)
        .p(px(1.0))
        .rounded_lg()
        .border(px(RING))
        .border_color(if ring { ink } else { transparent_black() })
        .child(
            div()
                .h(px(26.0))
                .px_2()
                .flex()
                .items_center()
                .gap_2()
                .rounded_md()
                .border_1()
                .border_color(if checked { ink } else { paint.rule() })
                .bg(if checked { ink } else { transparent_black() })
                .text_color(if checked { surface } else { ink })
                .hover(move |style| {
                    if checked {
                        style
                    } else {
                        style.border_color(ink.opacity(alpha::HOVER_BORDER))
                    }
                })
                .child(label),
        );
    if ring {
        // The focused group's checked choice is what assistive technology reads.
        chip.aria_active_descendant()
    } else {
        chip
    }
}
