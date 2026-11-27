//! The Effects panel (`panel.effects.toggle`, NeeView's `ImageEffectPanel`)
//! and the effect commands (`effect.*`): the effect profile the book uses,
//! the profile's master switch, its layers, and each layer's effect and
//! parameters.
//!
//! Profiles are shared settings. The reader edits them through the
//! [`SettingsModel`], so an edit shows in every reader that uses the profile
//! and is saved with the other settings. Each reader keeps which profile its
//! book uses as `BookSetting.effect_profile_id` and tells its loader, so the
//! book remembers the profile with its page.

mod panel;

use std::mem;

use gpui_kit::{Context, Entity, FocusHandle, KeyDownEvent, Window};
use lt_command::{Argument, CommandId, Invocation, ToggleMode};
use lt_core::{
    effect::{
        Argb, ColorizePoint, Effect, EffectCache, EffectChain, EffectProfile, EffectProfiles,
        EffectStack, EffectType, MAX_POINTS, MAX_STRENGTH, MIN_POINTS, ParamKind, ParamValue,
    },
    geom::Point,
};
use lt_settings::native::NativeSettings;

use super::{Command, Navigation, ReaderView, settings::SettingsModel};

pub(super) use panel::{Paint, WIDTH};

/// How far one step moves a point's coordinate, in image fractions.
const COORDINATE_STEP: f64 = 0.01;
/// How far one step moves a Colorize control point's strength.
const STRENGTH_STEP: f64 = 0.1;
/// The steps Page Up and Page Down move a number.
const PAGE_STEPS: i32 = 10;

/// The colours a colour parameter offers: the colours upstream's effects
/// start from, then a spread of hues.
pub(super) const SWATCHES: [(&str, Argb); 16] = [
    ("White", Argb::new(0xFF, 0xFF, 0xFF, 0xFF)),
    ("Gray", Argb::new(0xFF, 0x80, 0x80, 0x80)),
    ("Black", Argb::new(0xFF, 0x00, 0x00, 0x00)),
    ("Moss", Argb::new(0xFF, 0x33, 0x80, 0x00)),
    ("Cream", Argb::new(0xFF, 0xFF, 0xE5, 0x80)),
    ("Indigo", Argb::new(0xFF, 0x4B, 0x00, 0x82)),
    ("Indian red", Argb::new(0xFF, 0xCD, 0x5C, 0x5C)),
    ("Wheat", Argb::new(0xFF, 0xF5, 0xDE, 0xB3)),
    ("Alice blue", Argb::new(0xFF, 0xF0, 0xF8, 0xFF)),
    ("Sepia", Argb::new(0xFF, 0x70, 0x42, 0x14)),
    ("Red", Argb::new(0xFF, 0xFF, 0x00, 0x00)),
    ("Orange", Argb::new(0xFF, 0xFF, 0xA5, 0x00)),
    ("Yellow", Argb::new(0xFF, 0xFF, 0xFF, 0x00)),
    ("Green", Argb::new(0xFF, 0x00, 0x80, 0x00)),
    ("Blue", Argb::new(0xFF, 0x00, 0x00, 0xFF)),
    ("Magenta", Argb::new(0xFF, 0xFF, 0x00, 0xFF)),
];

/// The panel's focusable controls, in tab order. The selected layer's
/// fields come last.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Control {
    /// The profile's master switch.
    Enabled,
    /// The profile list.
    Profiles,
    /// Adds a profile.
    NewProfile,
    /// Copies the book's profile.
    CopyProfile,
    /// Deletes the book's profile.
    DeleteProfile,
    /// The layer list.
    Layers,
    /// Adds a layer on top.
    AddLayer,
    /// Moves the selected layer up.
    MoveUp,
    /// Moves the selected layer down.
    MoveDown,
    /// Removes the selected layer.
    RemoveLayer,
    /// The selected layer's switch.
    LayerEnabled,
    /// The selected layer's effect.
    Kind,
    /// Restores the defaults of the selected layer's effect.
    Reset,
    /// The selected layer's field at this position.
    Field(usize),
}

/// The controls before the fields.
const FIXED_CONTROLS: usize = 13;
/// The most fields a layer shows: Colorize's colour and strength for each of
/// its points, the buttons that add and remove one, and its weight.
const MAX_FIELDS: usize = 2 * MAX_POINTS + 3;

impl Control {
    const fn index(self) -> usize {
        match self {
            Self::Enabled => 0,
            Self::Profiles => 1,
            Self::NewProfile => 2,
            Self::CopyProfile => 3,
            Self::DeleteProfile => 4,
            Self::Layers => 5,
            Self::AddLayer => 6,
            Self::MoveUp => 7,
            Self::MoveDown => 8,
            Self::RemoveLayer => 9,
            Self::LayerEnabled => 10,
            Self::Kind => 11,
            Self::Reset => 12,
            Self::Field(index) => FIXED_CONTROLS + index,
        }
    }
}

/// One editable part of a layer's effect.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Field {
    /// A number parameter, edited in steps within its bounds.
    Number {
        /// Upstream's property name.
        key: &'static str,
        /// What the panel calls it.
        label: &'static str,
        /// Lowest value.
        min: f64,
        /// Highest value.
        max: f64,
        /// One step.
        step: f64,
    },
    /// A colour parameter.
    Color {
        /// Upstream's property name.
        key: &'static str,
        /// What the panel calls it.
        label: &'static str,
    },
    /// One coordinate of a point parameter, in image fractions.
    Coordinate {
        /// Upstream's property name.
        key: &'static str,
        /// What the panel calls the point.
        label: &'static str,
        /// The vertical coordinate rather than the horizontal one.
        vertical: bool,
    },
    /// The colour of Colorize's control point at this position.
    PointColor(usize),
    /// The strength of Colorize's control point at this position.
    PointStrength(usize),
    /// Adds a control point after the last.
    AddPoint,
    /// Removes the last control point.
    RemovePoint,
}

/// What a field's control asks for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Change {
    /// Moves a number by whole steps.
    Step(i32),
    /// Sets a number to its lowest value.
    Lowest,
    /// Sets a number to its highest value.
    Highest,
    /// Sets a colour.
    Color(Argb),
    /// Runs a button.
    Press,
}

impl Field {
    /// What the field's control is called.
    pub fn label(self) -> String {
        match self {
            Self::Number { label, .. } | Self::Color { label, .. } => label.to_owned(),
            Self::Coordinate {
                label, vertical, ..
            } => format!("{label} {}", if vertical { "Y" } else { "X" }),
            Self::PointColor(index) => format!("Point {} color", index + 1),
            Self::PointStrength(index) => format!("Point {} strength", index + 1),
            Self::AddPoint => "Add point".to_owned(),
            Self::RemovePoint => "Remove point".to_owned(),
        }
    }

    /// The lowest and highest value of a numeric field, and its step.
    pub fn range(self) -> Option<(f64, f64, f64)> {
        match self {
            Self::Number { min, max, step, .. } => Some((min, max, step)),
            Self::Coordinate { .. } => Some((0.0, 1.0, COORDINATE_STEP)),
            Self::PointStrength(_) => Some((0.0, MAX_STRENGTH, STRENGTH_STEP)),
            Self::Color { .. } | Self::PointColor(_) | Self::AddPoint | Self::RemovePoint => None,
        }
    }

    /// Whether the field's control picks a colour.
    pub const fn is_color(self) -> bool {
        matches!(self, Self::Color { .. } | Self::PointColor(_))
    }
}

/// The fields `effect` shows, in upstream's property order.
pub(super) fn fields(effect: &Effect) -> Vec<Field> {
    let mut fields = Vec::new();
    for spec in effect.kind().params() {
        let (key, label) = (spec.key, spec.label);
        match spec.kind {
            ParamKind::Number { min, max, step } => fields.push(Field::Number {
                key,
                label,
                min,
                max,
                step,
            }),
            ParamKind::Color => fields.push(Field::Color { key, label }),
            ParamKind::Point => {
                for vertical in [false, true] {
                    fields.push(Field::Coordinate {
                        key,
                        label,
                        vertical,
                    });
                }
            }
            ParamKind::Points => {
                for index in 0..points(effect).len() {
                    fields.push(Field::PointColor(index));
                    fields.push(Field::PointStrength(index));
                }
                fields.extend([Field::AddPoint, Field::RemovePoint]);
            }
        }
    }
    fields
}

/// Colorize's control points, or none for another effect.
fn points(effect: &Effect) -> Vec<ColorizePoint> {
    match effect.get("Points") {
        Some(ParamValue::Points(points)) => points,
        _ => Vec::new(),
    }
}

/// The number a numeric field of `effect` holds.
pub(super) fn number(effect: &Effect, field: Field) -> Option<f64> {
    match (field, field_value(effect, field)?) {
        (_, ParamValue::Number(number)) => Some(number),
        (Field::Coordinate { vertical, .. }, ParamValue::Point(point)) => {
            Some(if vertical { point.y } else { point.x })
        }
        (Field::PointStrength(index), ParamValue::Points(points)) => {
            points.get(index).map(|point| point.strength)
        }
        _ => None,
    }
}

/// The colour a colour field of `effect` holds.
pub(super) fn color(effect: &Effect, field: Field) -> Option<Argb> {
    match (field, field_value(effect, field)?) {
        (_, ParamValue::Color(color)) => Some(color),
        (Field::PointColor(index), ParamValue::Points(points)) => {
            points.get(index).map(|point| point.color)
        }
        _ => None,
    }
}

/// The parameter a field edits.
fn field_value(effect: &Effect, field: Field) -> Option<ParamValue> {
    match field {
        Field::Number { key, .. } | Field::Color { key, .. } | Field::Coordinate { key, .. } => {
            effect.get(key)
        }
        Field::PointColor(_) | Field::PointStrength(_) | Field::AddPoint | Field::RemovePoint => {
            effect.get("Points")
        }
    }
}

/// `value` moved `steps` steps of `step` from the step nearest it.
pub(super) fn stepped(value: f64, step: f64, steps: i32) -> f64 {
    ((value / step).round() + f64::from(steps)) * step
}

/// Applies `change` to `field` of `effect` as upstream's editors do: numbers
/// stay within their bounds, rounded to five places, and Colorize keeps two
/// to ten control points. Returns whether the effect changed.
pub(super) fn change_field(effect: &mut Effect, field: Field, change: Change) -> bool {
    if let Some((min, max, step)) = field.range() {
        let Some(value) = number(effect, field) else {
            return false;
        };
        let next = match change {
            Change::Step(steps) => stepped(value, step, steps),
            Change::Lowest => min,
            Change::Highest => max,
            Change::Color(_) | Change::Press => return false,
        };
        return set_number(effect, field, next);
    }
    match (field, change) {
        (Field::Color { key, .. }, Change::Color(color)) => {
            effect.edit(key, ParamValue::Color(color))
        }
        (Field::PointColor(index), Change::Color(color)) => edit_points(effect, |points| {
            points
                .get_mut(index)
                .map(|point| point.color = color)
                .is_some()
        }),
        (Field::AddPoint, Change::Press) => edit_points(effect, |points| {
            let Some(&last) = points.last().filter(|_| points.len() < MAX_POINTS) else {
                return false;
            };
            points.push(ColorizePoint::new(last.color, 1.0));
            true
        }),
        (Field::RemovePoint, Change::Press) => edit_points(effect, |points| {
            points.len() > MIN_POINTS && points.pop().is_some()
        }),
        _ => false,
    }
}

fn set_number(effect: &mut Effect, field: Field, value: f64) -> bool {
    match field {
        Field::Number { key, .. } => effect.edit(key, ParamValue::Number(value)),
        Field::Coordinate { key, vertical, .. } => {
            let Some(ParamValue::Point(point)) = effect.get(key) else {
                return false;
            };
            let point = if vertical {
                Point::new(point.x, value)
            } else {
                Point::new(value, point.y)
            };
            effect.edit(key, ParamValue::Point(point))
        }
        Field::PointStrength(index) => edit_points(effect, |points| {
            points
                .get_mut(index)
                .map(|point| point.strength = value)
                .is_some()
        }),
        Field::Color { .. } | Field::PointColor(_) | Field::AddPoint | Field::RemovePoint => false,
    }
}

/// Edits Colorize's control points through `change`, which says whether to
/// keep what it did.
fn edit_points(effect: &mut Effect, change: impl FnOnce(&mut Vec<ColorizePoint>) -> bool) -> bool {
    let mut points = points(effect);
    change(&mut points) && effect.edit("Points", ParamValue::Points(points))
}

/// `value` as a field shows it: with as many decimals as its step has, or
/// with up to five when it lies between steps, as an imported value may.
pub(super) fn format_number(value: f64, step: f64) -> String {
    // Negative zero shows as zero.
    let value = value + 0.0;
    let decimals = (0_u8..5)
        .find(|&decimals| {
            let scaled = step * 10_f64.powi(i32::from(decimals));
            (scaled - scaled.round()).abs() < 1e-9
        })
        .map_or(5, usize::from);
    let text = format!("{value:.decimals$}");
    if text
        .parse::<f64>()
        .is_ok_and(|shown| (shown - value).abs() < 1e-9)
    {
        text
    } else {
        format!("{value:.5}").trim_end_matches('0').to_owned()
    }
}

/// What a colour is called: its swatch's name, or its `#AARRGGBB` code.
pub(super) fn color_name(color: Argb) -> String {
    SWATCHES
        .iter()
        .find(|(_, swatch)| *swatch == color)
        .map_or_else(|| color.to_hex(), |(name, _)| (*name).to_owned())
}

/// What a layer's effect is called.
pub(super) fn kind_label(kind: Option<EffectType>) -> &'static str {
    kind.map_or("None", EffectType::label)
}

/// The choices of a colour field's radio group: the 16 swatches, then the
/// field's own colour when no swatch shows it.
pub(super) fn palette(current: Option<Argb>) -> Vec<(String, Argb)> {
    let custom = current.filter(|color| SWATCHES.iter().all(|(_, swatch)| swatch != color));
    SWATCHES
        .iter()
        .map(|&(name, swatch)| (name.to_owned(), swatch))
        .chain(custom.map(|color| (format!("Custom {}", color.to_hex()), color)))
        .collect()
}

/// The effect types a layer offers, `None` first.
pub(super) fn kinds() -> impl Iterator<Item = Option<EffectType>> {
    std::iter::once(None).chain(EffectType::ALL.map(Some))
}

/// The position `key` moves to from `current` in a list of `len` choices
/// that wraps at either end. With no current choice the first or last is
/// next.
fn cycle(key: &str, current: Option<usize>, len: usize) -> Option<usize> {
    let last = len.checked_sub(1)?;
    Some(match (key, current) {
        ("left" | "up", Some(0)) | ("left" | "up", None) | ("end", _) => last,
        ("left" | "up", Some(index)) => index - 1,
        ("right" | "down", Some(index)) if index < last => index + 1,
        ("right" | "down", _) | ("home", _) => 0,
        _ => return None,
    })
}

/// The change a key asks of a numeric field.
fn number_change(key: &str) -> Option<Change> {
    Some(match key {
        "left" | "down" => Change::Step(-1),
        "right" | "up" => Change::Step(1),
        "pagedown" => Change::Step(-PAGE_STEPS),
        "pageup" => Change::Step(PAGE_STEPS),
        "home" => Change::Lowest,
        "end" => Change::Highest,
        _ => return None,
    })
}

fn toggled(mode: ToggleMode, value: bool) -> bool {
    match mode {
        ToggleMode::Toggle => !value,
        ToggleMode::On => true,
        ToggleMode::Off => false,
    }
}

/// What the reader knows about effects: the shared profiles as the settings
/// last had them, the profile its book uses, and the panel.
pub(super) struct Effects {
    profiles: EffectProfiles,
    /// The profile the book uses. Until the reader follows the settings it
    /// is the book's own choice, which may name a profile they lack.
    profile_id: i32,
    /// The user chose or edited a profile before the book opened.
    chosen_while_opening: bool,
    /// Whether the panel is shown.
    pub open: bool,
    /// The layer the panel edits, top first.
    layer: usize,
    /// The parameters each effect type last had in this reader's layers
    /// (`EffectUnitCache`).
    cache: EffectCache,
    /// One focus handle per control, in [`Control`] order.
    controls: Vec<FocusHandle>,
}

impl Effects {
    /// No panel, and the profile the book chose.
    pub fn new(profile_id: i32, cx: &mut Context<ReaderView>) -> Self {
        Self {
            profiles: EffectProfiles::default(),
            profile_id,
            chosen_while_opening: false,
            open: false,
            layer: 0,
            cache: EffectCache::default(),
            controls: (0..FIXED_CONTROLS + MAX_FIELDS)
                .map(|_| cx.focus_handle().tab_stop(true))
                .collect(),
        }
    }

    /// The width the panel takes from the canvas.
    pub fn width(&self) -> f32 {
        if self.open { WIDTH } else { 0.0 }
    }

    /// The profile the book uses: its own, or the first when it names none
    /// that exists, as upstream's `ResolveSelectedProfile` picks.
    pub fn profile(&self) -> &EffectProfile {
        self.profiles
            .get(self.profile_id)
            .or_else(|| self.profiles.profiles.first())
            .expect("the settings keep at least one effect profile")
    }

    /// The id the book records for its profile.
    pub const fn profile_id(&self) -> i32 {
        self.profile_id
    }

    /// The passes the book's profile runs: none while it is off.
    pub fn chain(&self) -> EffectChain {
        self.profile().effects.chain()
    }

    /// Whether the book's profile's effects are on.
    pub fn enabled(&self) -> bool {
        self.profile().effects.enabled
    }

    /// The layer the panel edits, top first.
    pub const fn layer(&self) -> usize {
        self.layer
    }

    /// The focus handle of `control`.
    pub fn focus(&self, control: Control) -> &FocusHandle {
        &self.controls[control.index()]
    }

    /// Whether `handle` is one of the panel's controls, drawn or not.
    pub fn owns(&self, handle: &FocusHandle) -> bool {
        self.controls.contains(handle)
    }

    /// The controls the panel draws: its fixed ones and the selected layer's
    /// fields, or none while it is closed.
    pub fn active_controls(&self) -> &[FocusHandle] {
        if !self.open {
            return &[];
        }
        let shown = self
            .profile()
            .effects
            .layers
            .get(self.layer)
            .and_then(|layer| layer.effect.as_ref())
            .map_or(0, |effect| fields(effect).len());
        &self.controls[..FIXED_CONTROLS + shown]
    }

    /// Takes the profiles as they are now, and returns the profile the book
    /// uses with them.
    fn follow(&mut self, profiles: EffectProfiles) -> i32 {
        self.profiles = profiles;
        self.profile_id = self.profile().id;
        self.clamp_layer();
        self.profile_id
    }

    fn clamp_layer(&mut self) {
        let last = self.profile().effects.layers.len().saturating_sub(1);
        self.layer = self.layer.min(last);
    }
}

impl ReaderView {
    /// Runs an effect command: the panel's toggle, the master switch of the
    /// book's profile, or a choice of profile. Each but the panel's toggle
    /// says what it did, as NeeView's messages do. Choosing a profile that
    /// does not exist does nothing.
    pub fn dispatch_effects(
        &mut self,
        command: Invocation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        match (command.id(), command.argument()) {
            (CommandId::ToggleEffectsPanel, Some(Argument::Toggle(mode))) => {
                let open = toggled(mode, self.effects.open);
                self.show_effects_panel(open, window, cx);
            }
            (CommandId::ToggleEffects, Some(Argument::Toggle(mode))) => {
                let on = toggled(mode, self.effects.enabled());
                self.set_effects_enabled(on, window, cx);
                self.post_notice(if on { "Effects on" } else { "Effects off" }, cx);
            }
            (CommandId::NextEffectProfile | CommandId::PreviousEffectProfile, _) => {
                let offset = if command.id() == CommandId::NextEffectProfile {
                    1
                } else {
                    -1
                };
                let Some(id) = self.effects.profiles.step(self.effects.profile_id, offset) else {
                    return false;
                };
                self.select_effect_profile(id, cx);
                self.announce_effect_profile(cx);
            }
            (CommandId::SetEffectProfile, Some(Argument::EffectProfile(id))) => {
                if self.effects.profiles.get(id).is_none() {
                    return false;
                }
                self.select_effect_profile(id, cx);
                self.announce_effect_profile(cx);
            }
            _ => return false,
        }
        true
    }

    /// The ids of the effect profiles, in list order, for the registry.
    pub(super) fn effect_profile_ids(&self) -> Vec<i32> {
        self.effects
            .profiles
            .profiles
            .iter()
            .map(|profile| profile.id)
            .collect()
    }

    /// Takes the shared profiles as they are now. A book whose profile is
    /// gone uses the first.
    pub(super) fn follow_effects(&mut self, profiles: EffectProfiles) {
        let before = self.effects.profile_id;
        let id = self.effects.follow(profiles);
        self.transforms.book.effect_profile_id = id;
        // The opener may still recall a different profile. Resolve the
        // provisional choice locally until the book or the user chooses it.
        if id != before && (self.frame.is_some() || self.effects.chosen_while_opening) {
            self.record_effect_profile(id);
        }
    }

    pub(super) fn follow_opened_effect_profile(&mut self, id: i32) {
        if self.effects.chosen_while_opening {
            return;
        }
        self.effects.profile_id = id;
        if self.settings.is_some() {
            self.effects.profile_id = self.effects.profile().id;
        }
        self.effects.clamp_layer();
        if self.effects.profile_id != id {
            self.record_effect_profile(self.effects.profile_id);
        }
    }

    /// The setting answers no command, so it takes no intent of its own.
    fn record_effect_profile(&self, id: i32) {
        // Sending fails only once the loader has stopped.
        let _ = self.commands.try_send(Navigation {
            intent: self.intent,
            command: Command::Profile(id),
        });
    }

    /// Shows the profile with `id`, which exists.
    pub(super) fn select_effect_profile(&mut self, id: i32, cx: &mut Context<Self>) {
        let first_choice =
            self.frame.is_none() && !mem::replace(&mut self.effects.chosen_while_opening, true);
        if first_choice || id != self.effects.profile_id {
            self.effects.profile_id = id;
            self.effects.clamp_layer();
            self.transforms.book.effect_profile_id = id;
            self.record_effect_profile(id);
        }
        cx.notify();
    }

    fn announce_effect_profile(&mut self, cx: &mut Context<Self>) {
        let name = self.effects.profile().display_name();
        self.post_notice(format!("Effect profile: {name}"), cx);
    }

    /// Shows or hides the panel. Opening it gives the keyboard to its master
    /// switch; closing it gives the keyboard back to the page.
    pub(super) fn show_effects_panel(
        &mut self,
        open: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if open == self.effects.open {
            return;
        }
        self.effects.open = open;
        if open {
            self.focus_effects(window, cx);
        } else {
            self.focus.focus(window, cx);
        }
        cx.notify();
    }

    /// Gives the keyboard to the open panel's master switch, its first
    /// control.
    pub(super) fn focus_effects(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.effects.focus(Control::Enabled).focus(window, cx);
    }

    /// The settings model effect edits go to. A host without settings gets
    /// one for this session, as the settings window does.
    fn effects_model(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<SettingsModel> {
        let model = SettingsModel::global(cx)
            .unwrap_or_else(|| SettingsModel::install(NativeSettings::default(), None, cx));
        if self.settings.is_none() {
            self.follow_settings(&model, window, cx);
        }
        model
    }

    /// Applies `change` to the shared profiles, for every reader, with this
    /// reader's effect cache and the id of the book's profile. Returns what
    /// `change` returned when it changed something.
    fn edit_profiles<T>(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        change: impl FnOnce(&mut EffectProfiles, &mut EffectCache, i32) -> Option<T>,
    ) -> Option<T> {
        let model = self.effects_model(window, cx);
        let id = self.effects.profile_id;
        let mut cache = mem::take(&mut self.effects.cache);
        let mut result = None;
        model.update(cx, |model, cx| {
            model.edit_effects(
                |profiles| {
                    result = change(profiles, &mut cache, id);
                    result.is_some()
                },
                cx,
            )
        });
        self.effects.cache = cache;
        if result.is_some() {
            // The model's event repeats this for every reader, this one too.
            let profiles = model.read(cx).settings().effect_profiles.clone();
            self.follow_effects(profiles);
            cx.notify();
        }
        result
    }

    /// Applies `change` to the stack of the book's profile, with the layer
    /// the panel edits. Returns whether anything changed.
    fn edit_effect_stack(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        change: impl FnOnce(&mut EffectStack, &mut EffectCache, usize) -> bool,
    ) -> bool {
        let layer = self.effects.layer;
        let changed = self
            .edit_profiles(window, cx, |profiles, cache, id| {
                change(&mut profiles.resolve(id).effects, cache, layer).then_some(())
            })
            .is_some();
        if changed && self.frame.is_none() {
            self.select_effect_profile(self.effects.profile_id, cx);
        }
        changed
    }

    /// Turns the book's profile's effects on or off.
    pub(super) fn set_effects_enabled(
        &mut self,
        on: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.edit_effect_stack(window, cx, |stack, _, _| {
            mem::replace(&mut stack.enabled, on) != on
        });
    }

    /// Adds a profile with default effects and shows it, unless the list is
    /// full.
    pub(super) fn new_effect_profile(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(id) = self.edit_profiles(window, cx, |profiles, _, _| profiles.create()) {
            self.select_effect_profile(id, cx);
        }
    }

    /// Adds a copy of the book's profile and shows it, unless the list is
    /// full.
    pub(super) fn copy_effect_profile(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(id) = self.edit_profiles(window, cx, |profiles, _, id| profiles.duplicate(id)) {
            self.select_effect_profile(id, cx);
        }
    }

    /// Deletes the book's profile, unless it is the default one, and shows
    /// its neighbour.
    pub(super) fn delete_effect_profile(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(id) = self.edit_profiles(window, cx, |profiles, _, id| profiles.delete(id, id))
        {
            self.select_effect_profile(id, cx);
        }
    }

    /// Makes layer `index` the one the panel edits.
    pub(super) fn select_effect_layer(&mut self, index: usize, cx: &mut Context<Self>) {
        self.effects.layer = index;
        self.effects.clamp_layer();
        cx.notify();
    }

    /// Adds an empty layer on top and selects it.
    pub(super) fn add_effect_layer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.edit_effect_stack(window, cx, |stack, _, _| stack.add()) {
            self.select_effect_layer(0, cx);
        }
    }

    /// Moves the selected layer up or down, keeping it selected.
    pub(super) fn move_effect_layer(
        &mut self,
        up: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let moved = self.edit_effect_stack(window, cx, |stack, _, layer| {
            if up {
                stack.move_up(layer)
            } else {
                stack.move_down(layer)
            }
        });
        if moved {
            let layer = self.effects.layer;
            self.select_effect_layer(if up { layer - 1 } else { layer + 1 }, cx);
        }
    }

    /// Removes the selected layer, unless it is the last one.
    pub(super) fn remove_effect_layer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.edit_effect_stack(window, cx, |stack, cache, layer| stack.remove(layer, cache));
    }

    /// Switches layer `index` on or off.
    pub(super) fn toggle_effect_layer(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.edit_effect_stack(window, cx, |stack, _, _| {
            stack.layers.get_mut(index).is_some_and(|layer| {
                layer.enabled = !layer.enabled;
                true
            })
        });
    }

    /// Gives the selected layer the effect `kind`, or none.
    pub(super) fn set_effect_kind(
        &mut self,
        kind: Option<EffectType>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.edit_effect_stack(window, cx, |stack, cache, layer| {
            stack.set_kind(layer, kind, cache)
        });
    }

    /// Restores the defaults of the selected layer's effect.
    pub(super) fn reset_effect_layer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.edit_effect_stack(window, cx, |stack, _, layer| stack.reset(layer));
    }

    /// Applies `change` to `field` of the selected layer's effect.
    pub(super) fn change_effect_field(
        &mut self,
        field: Field,
        change: Change,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.edit_effect_stack(window, cx, |stack, _, layer| {
            stack
                .layers
                .get_mut(layer)
                .and_then(|layer| layer.effect.as_mut())
                .is_some_and(|effect| change_field(effect, field, change))
        });
    }

    /// Keys the panel's controls share. Escape closes the panel, and Enter
    /// and Space, which activate the focused control, never reach the
    /// viewer's bindings. Other keys, such as the panel's toggle, still run
    /// their commands.
    fn effects_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.modifiers.modified() {
            return;
        }
        match event.keystroke.key.as_str() {
            "escape" => self.show_effects_panel(false, window, cx),
            "enter" | "space" => {}
            _ => return,
        }
        cx.stop_propagation();
    }

    /// The profile list's keys: the arrows, Home and End choose a profile.
    fn effect_profiles_key(
        &mut self,
        event: &KeyDownEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.keystroke.modifiers.modified() {
            return;
        }
        let profiles = &self.effects.profiles.profiles;
        let current = profiles
            .iter()
            .position(|profile| profile.id == self.effects.profile_id);
        let Some(next) = cycle(&event.keystroke.key, current, profiles.len()) else {
            return;
        };
        let id = profiles[next].id;
        self.select_effect_profile(id, cx);
        cx.stop_propagation();
    }

    /// The layer list's keys: Up, Down, Home and End choose a layer, and
    /// Space switches it on or off.
    fn effect_layers_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.keystroke.modifiers.modified() {
            return;
        }
        let last = self.effects.profile().effects.layers.len() - 1;
        let layer = self.effects.layer;
        match event.keystroke.key.as_str() {
            "up" => self.select_effect_layer(layer.saturating_sub(1), cx),
            "down" => self.select_effect_layer((layer + 1).min(last), cx),
            "home" => self.select_effect_layer(0, cx),
            "end" => self.select_effect_layer(last, cx),
            "space" => {
                if !event.is_held {
                    self.toggle_effect_layer(layer, window, cx);
                }
            }
            _ => return,
        }
        cx.stop_propagation();
    }

    /// The effect list's keys: the arrows, Home and End choose an effect.
    fn effect_kind_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.keystroke.modifiers.modified() {
            return;
        }
        let current = self
            .effects
            .profile()
            .effects
            .layers
            .get(self.effects.layer)
            .map(lt_core::effect::EffectLayer::kind);
        let current = kinds().position(|kind| Some(kind) == current);
        let Some(next) = cycle(&event.keystroke.key, current, EffectType::ALL.len() + 1) else {
            return;
        };
        let kind = kinds().nth(next).expect("the position is within the list");
        self.set_effect_kind(kind, window, cx);
        cx.stop_propagation();
    }

    /// A field's keys: the arrows, Page Up, Page Down, Home and End step a
    /// number, and the arrows, Home and End choose a colour.
    fn effect_field_key(
        &mut self,
        field: Field,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.keystroke.modifiers.modified() {
            return;
        }
        let key = event.keystroke.key.as_str();
        let change = if field.is_color() {
            let current = self
                .effects
                .profile()
                .effects
                .layers
                .get(self.effects.layer)
                .and_then(|layer| layer.effect.as_ref())
                .and_then(|effect| color(effect, field));
            // The group offers what the panel draws, a custom colour included.
            let choices = palette(current);
            let at =
                current.and_then(|color| choices.iter().position(|(_, choice)| *choice == color));
            cycle(key, at, choices.len()).map(|next| Change::Color(choices[next].1))
        } else if field.range().is_some() {
            number_change(key)
        } else {
            None
        };
        let Some(change) = change else {
            return;
        };
        self.change_effect_field(field, change, window, cx);
        cx.stop_propagation();
    }
}

#[cfg(test)]
mod tests;
