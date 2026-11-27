//! The `EffectProfiles` table: every effect profile and its effect stack,
//! in NeeView 46.3's property names (RFC 0178).
//!
//! Upstream also keeps a live `ImageEffect` copy of the selected profile and
//! stores it back on every switch and save. Leafturn edits the selected
//! profile itself, so the profiles are the only copy:
//!
//! ```toml
//! [EffectProfiles]
//! default_source = "neeview-46.3-effect-profile-collection-config"
//! IdCounter = 1
//!
//! [[EffectProfiles.Profiles]]
//! Id = 1
//! Name = "Profile 1"
//!
//! [EffectProfiles.Profiles.ImageEffect]
//! IsEnabled = true
//!
//! [[EffectProfiles.Profiles.ImageEffect.Layers]]
//! IsEnabled = true
//! EffectType = "Swirl"
//! Effect = { Center = { X = 0.5, Y = 0.5 }, TwistAmount = 10.0 }
//! ```
//!
//! A layer without an effect has `EffectType = "None"` and no `Effect`.
//! Numbers are floats, colours `#AARRGGBB` strings, points `{ X, Y }` and
//! Colorize's control points `{ Color, Strength }` tables. Values are
//! checked as the panel checks them: a key the effect lacks, a value of the
//! wrong kind or out of range fails the load.

use lt_core::effect::{
    Argb, ColorizePoint, Effect, EffectLayer, EffectProfile, EffectProfiles, EffectStack,
    EffectType, MAX_PROFILES, ParamKind, ParamValue,
};
use lt_core::geom::Point;
use toml::{Table, Value};

use super::SettingIssue;
use super::schema::{SOURCE_KEY, report_unknown};

/// The table's name in `settings.toml` and NeeView's config.
pub(super) const TABLE: &str = "EffectProfiles";
/// The only baseline this schema version reads.
pub(super) const SOURCE: &str = "neeview-46.3-effect-profile-collection-config";
const ID_COUNTER: &str = "IdCounter";
const PROFILES: &str = "Profiles";
const ID: &str = "Id";
const NAME: &str = "Name";
const IMAGE_EFFECT: &str = "ImageEffect";
const IS_ENABLED: &str = "IsEnabled";
const LAYERS: &str = "Layers";
const EFFECT_TYPE: &str = "EffectType";
const EFFECT: &str = "Effect";
/// `EffectType.None`, an empty layer.
const NONE: &str = "None";

/// Every value of the table, defaults included.
pub(crate) fn full(profiles: &EffectProfiles) -> Table {
    Table::from_iter([
        (
            ID_COUNTER.into(),
            Value::Integer(i64::from(profiles.id_counter)),
        ),
        (
            PROFILES.into(),
            Value::Array(profiles.profiles.iter().map(profile_value).collect()),
        ),
    ])
}

/// The table as the file stores it: the values unlike the defaults, and
/// the baseline they apply to.
pub(super) fn sparse(profiles: &EffectProfiles) -> Table {
    let defaults = full(&EffectProfiles::default());
    let mut table = full(profiles);
    table.retain(|key, value| defaults.get(key) != Some(value));
    table.insert(SOURCE_KEY.into(), Value::String(SOURCE.into()));
    table
}

/// Reads the table from a file, the defaults where it is absent, and
/// records every problem in `issues`.
pub(super) fn read(value: Option<Value>, issues: &mut Vec<SettingIssue>) -> EffectProfiles {
    let Some(value) = value else {
        return EffectProfiles::default();
    };
    let Value::Table(mut table) = value else {
        issues.push(invalid("expected a table"));
        return EffectProfiles::default();
    };
    if table.remove(SOURCE_KEY).as_ref().and_then(Value::as_str) != Some(SOURCE) {
        issues.push(SettingIssue::DefaultSource {
            table: TABLE,
            expected: SOURCE,
        });
    }
    let mut resolved = full(&EffectProfiles::default());
    for (key, value) in table {
        if let Some(field) = resolved.get_mut(&key) {
            *field = value;
        } else {
            report_unknown(format!("{TABLE}.{key}"), value, issues);
        }
    }
    parse(&resolved).unwrap_or_else(|issue| {
        issues.push(issue);
        EffectProfiles::default()
    })
}

/// Reads a complete table, as [`full`] writes it.
pub(crate) fn parse(table: &Table) -> Result<EffectProfiles, SettingIssue> {
    let mut keys = Keys::new(table, TABLE);
    let id_counter = id(keys.take(ID_COUNTER)?, ID_COUNTER)?;
    let entries = array(keys.take(PROFILES)?, PROFILES)?;
    // A file is untrusted, so the count is checked before any entry is read.
    if entries.len() > MAX_PROFILES {
        return Err(invalid(&format!(
            "{PROFILES} has {} profiles, and at most {MAX_PROFILES} are kept",
            entries.len()
        )));
    }
    let profiles = entries
        .iter()
        .enumerate()
        .map(|(index, value)| profile(value, index))
        .collect::<Result<Vec<_>, _>>()?;
    keys.finish()?;
    let profiles = EffectProfiles {
        id_counter,
        profiles,
    };
    profiles
        .validate()
        .map_err(|error| invalid(&error.to_string()))?;
    Ok(profiles)
}

fn profile_value(profile: &EffectProfile) -> Value {
    let stack = &profile.effects;
    let layers = stack.layers.iter().map(layer_value).collect();
    Value::Table(Table::from_iter([
        (ID.into(), Value::Integer(i64::from(profile.id))),
        (NAME.into(), Value::String(profile.name.clone())),
        (
            IMAGE_EFFECT.into(),
            Value::Table(Table::from_iter([
                (IS_ENABLED.into(), Value::Boolean(stack.enabled)),
                (LAYERS.into(), Value::Array(layers)),
            ])),
        ),
    ]))
}

fn layer_value(layer: &EffectLayer) -> Value {
    let mut table = Table::from_iter([
        (IS_ENABLED.into(), Value::Boolean(layer.enabled)),
        (
            EFFECT_TYPE.into(),
            Value::String(layer.kind().map_or(NONE, EffectType::name).into()),
        ),
    ]);
    if let Some(effect) = &layer.effect {
        let parameters = effect
            .kind()
            .params()
            .iter()
            .map(|spec| {
                let value = effect
                    .get(spec.key)
                    .expect("an effect has its own parameters");
                (spec.key.to_owned(), param_value(&value))
            })
            .collect();
        table.insert(EFFECT.into(), Value::Table(parameters));
    }
    Value::Table(table)
}

fn param_value(value: &ParamValue) -> Value {
    match value {
        ParamValue::Number(number) => Value::Float(*number),
        ParamValue::Color(color) => Value::String(color.to_hex()),
        ParamValue::Point(point) => point_value(*point),
        ParamValue::Points(points) => Value::Array(
            points
                .iter()
                .map(|point| {
                    Value::Table(Table::from_iter([
                        ("Color".into(), Value::String(point.color.to_hex())),
                        ("Strength".into(), Value::Float(point.strength)),
                    ]))
                })
                .collect(),
        ),
    }
}

fn point_value(point: Point) -> Value {
    Value::Table(Table::from_iter([
        ("X".into(), Value::Float(point.x)),
        ("Y".into(), Value::Float(point.y)),
    ]))
}

fn profile(value: &Value, index: usize) -> Result<EffectProfile, SettingIssue> {
    let at = format!("{PROFILES}[{index}]");
    let mut keys = Keys::new(table(value, &at)?, &at);
    let id = id(keys.take(ID)?, &format!("{at}.{ID}"))?;
    let name = match keys.take(NAME)? {
        Value::String(name) => name.clone(),
        _ => return Err(invalid(&format!("{at}.{NAME} must be a string"))),
    };
    let effect_at = format!("{at}.{IMAGE_EFFECT}");
    let mut effect = Keys::new(table(keys.take(IMAGE_EFFECT)?, &effect_at)?, &effect_at);
    let enabled = boolean(
        effect.take(IS_ENABLED)?,
        &format!("{effect_at}.{IS_ENABLED}"),
    )?;
    let layers_at = format!("{effect_at}.{LAYERS}");
    let layers = array(effect.take(LAYERS)?, &layers_at)?
        .iter()
        .enumerate()
        .map(|(index, value)| layer(value, &format!("{layers_at}[{index}]")))
        .collect::<Result<Vec<_>, _>>()?;
    effect.finish()?;
    keys.finish()?;
    Ok(EffectProfile {
        id,
        name,
        effects: EffectStack { enabled, layers },
    })
}

fn layer(value: &Value, at: &str) -> Result<EffectLayer, SettingIssue> {
    let mut keys = Keys::new(table(value, at)?, at);
    let enabled = boolean(keys.take(IS_ENABLED)?, &format!("{at}.{IS_ENABLED}"))?;
    let kind =
        match keys.take(EFFECT_TYPE)? {
            Value::String(name) if name == NONE => None,
            Value::String(name) => Some(EffectType::from_name(name).ok_or_else(|| {
                invalid(&format!("{at}.{EFFECT_TYPE} has no effect named {name:?}"))
            })?),
            _ => return Err(invalid(&format!("{at}.{EFFECT_TYPE} must be a string"))),
        };
    let effect = match kind {
        None => None,
        Some(kind) => {
            let effect_at = format!("{at}.{EFFECT}");
            let parameters = keys
                .optional(EFFECT)
                .map(|value| table(value, &effect_at))
                .transpose()?;
            Some(effect(kind, parameters, &effect_at)?)
        }
    };
    keys.finish()?;
    Ok(EffectLayer { enabled, effect })
}

/// An effect from its parameter table; parameters it leaves out keep their
/// defaults.
fn effect(kind: EffectType, parameters: Option<&Table>, at: &str) -> Result<Effect, SettingIssue> {
    let mut effect = kind.default_effect();
    for (key, value) in parameters.into_iter().flatten() {
        let spec = kind
            .params()
            .iter()
            .find(|spec| spec.key == key)
            .ok_or_else(|| invalid(&format!("{at}: {} has no parameter {key}", kind.name())))?;
        let value = param(spec.kind, value, &format!("{at}.{key}"))?;
        effect
            .set(key, value)
            .map_err(|error| invalid(&format!("{at}: {error}")))?;
    }
    Ok(effect)
}

fn param(kind: ParamKind, value: &Value, at: &str) -> Result<ParamValue, SettingIssue> {
    let wrong = |expected: &str| invalid(&format!("{at} must be {expected}"));
    match kind {
        ParamKind::Number { .. } => number(value)
            .map(ParamValue::Number)
            .ok_or_else(|| wrong("a number")),
        ParamKind::Color => color(value)
            .map(ParamValue::Color)
            .ok_or_else(|| wrong("an #AARRGGBB colour")),
        ParamKind::Point => point(value)
            .map(ParamValue::Point)
            .ok_or_else(|| wrong("an { X, Y } point")),
        ParamKind::Points => {
            let Value::Array(points) = value else {
                return Err(wrong("an array of { Color, Strength } points"));
            };
            points
                .iter()
                .map(|point| {
                    control_point(point)
                        .ok_or_else(|| wrong("an array of { Color, Strength } points"))
                })
                .collect::<Result<Vec<_>, _>>()
                .map(ParamValue::Points)
        }
    }
}

/// A float, or an integer as the float it names.
fn number(value: &Value) -> Option<f64> {
    match value {
        Value::Float(number) => Some(*number),
        // Hand-written files may leave the decimal point out; every i64
        // within the parameter ranges converts exactly.
        #[allow(clippy::cast_precision_loss)]
        Value::Integer(number) => Some(*number as f64),
        _ => None,
    }
}

fn color(value: &Value) -> Option<Argb> {
    value.as_str().and_then(Argb::parse)
}

fn point(value: &Value) -> Option<Point> {
    let table = value.as_table()?;
    if table.len() != 2 {
        return None;
    }
    Some(Point::new(
        number(table.get("X")?)?,
        number(table.get("Y")?)?,
    ))
}

fn control_point(value: &Value) -> Option<ColorizePoint> {
    let table = value.as_table()?;
    if table.len() != 2 {
        return None;
    }
    Some(ColorizePoint::new(
        color(table.get("Color")?)?,
        number(table.get("Strength")?)?,
    ))
}

fn id(value: &Value, at: &str) -> Result<i32, SettingIssue> {
    value
        .as_integer()
        .and_then(|id| i32::try_from(id).ok())
        .ok_or_else(|| invalid(&format!("{at} must be a 32-bit integer")))
}

fn boolean(value: &Value, at: &str) -> Result<bool, SettingIssue> {
    value
        .as_bool()
        .ok_or_else(|| invalid(&format!("{at} must be true or false")))
}

fn array<'a>(value: &'a Value, at: &str) -> Result<&'a [Value], SettingIssue> {
    value
        .as_array()
        .map(Vec::as_slice)
        .ok_or_else(|| invalid(&format!("{at} must be an array")))
}

fn table<'a>(value: &'a Value, at: &str) -> Result<&'a Table, SettingIssue> {
    value
        .as_table()
        .ok_or_else(|| invalid(&format!("{at} must be a table")))
}

fn invalid(reason: &str) -> SettingIssue {
    SettingIssue::InvalidValue {
        table: TABLE,
        reason: reason.to_owned(),
    }
}

/// The keys of one table, taken one by one, so a key nothing reads is an
/// error rather than ignored.
struct Keys<'a> {
    table: &'a Table,
    at: String,
    taken: Vec<&'static str>,
}

impl<'a> Keys<'a> {
    fn new(table: &'a Table, at: &str) -> Self {
        Self {
            table,
            at: at.to_owned(),
            taken: Vec::new(),
        }
    }

    /// A required value.
    fn take(&mut self, key: &'static str) -> Result<&'a Value, SettingIssue> {
        self.optional(key)
            .ok_or_else(|| invalid(&format!("{}.{key} is missing", self.at)))
    }

    fn optional(&mut self, key: &'static str) -> Option<&'a Value> {
        self.taken.push(key);
        self.table.get(key)
    }

    /// Fails for the first key nothing took.
    fn finish(self) -> Result<(), SettingIssue> {
        match self
            .table
            .keys()
            .find(|key| !self.taken.contains(&key.as_str()))
        {
            Some(key) => Err(invalid(&format!("{}.{key} is not a setting", self.at))),
            None => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use lt_core::effect::{Blur, Colorize, Swirl};

    use super::*;

    fn sample() -> EffectProfiles {
        let mut profiles = EffectProfiles::default();
        let id = profiles.create().expect("room for a profile");
        let stack = &mut profiles.get_mut(id).expect("created").effects;
        stack.enabled = true;
        stack.layers[0].effect = Some(Effect::Swirl(Swirl {
            twist_amount: -12.0,
            ..Swirl::default()
        }));
        assert!(stack.add());
        stack.layers[0] = EffectLayer {
            enabled: false,
            effect: Some(Effect::Colorize(Colorize {
                luminance_weight: 0.25,
                ..Colorize::default()
            })),
        };
        assert!(stack.add());
        profiles
    }

    #[test]
    fn profiles_round_trip_through_their_table() {
        let profiles = sample();
        assert_eq!(parse(&full(&profiles)).ok(), Some(profiles.clone()));
        let mut issues = Vec::new();
        let read_back = read(Some(Value::Table(sparse(&profiles))), &mut issues);
        assert!(issues.is_empty(), "{issues:?}");
        assert_eq!(read_back, profiles);
    }

    #[test]
    fn defaults_write_only_the_baseline() {
        let table = sparse(&EffectProfiles::default());
        assert_eq!(
            table,
            Table::from_iter([(SOURCE_KEY.into(), Value::String(SOURCE.into()))])
        );
        let mut issues = Vec::new();
        assert_eq!(read(None, &mut issues), EffectProfiles::default());
        assert_eq!(
            read(Some(Value::Table(table)), &mut issues),
            EffectProfiles::default()
        );
        assert!(issues.is_empty());
    }

    #[test]
    fn hand_written_layers_read_with_defaults_and_integers() {
        let text = r##"
            default_source = "neeview-46.3-effect-profile-collection-config"
            IdCounter = 0
            [[Profiles]]
            Id = 0
            Name = ""
            [Profiles.ImageEffect]
            IsEnabled = true
            [[Profiles.ImageEffect.Layers]]
            IsEnabled = true
            EffectType = "Blur"
            Effect = { Radius = 12 }
            [[Profiles.ImageEffect.Layers]]
            IsEnabled = true
            EffectType = "Monochrome"
            [[Profiles.ImageEffect.Layers]]
            IsEnabled = false
            EffectType = "None"
        "##;
        let mut issues = Vec::new();
        let profiles = read(
            Some(Value::Table(toml::from_str(text).expect("TOML"))),
            &mut issues,
        );
        assert!(issues.is_empty(), "{issues:?}");
        let layers = &profiles.profiles[0].effects.layers;
        assert_eq!(layers[0].effect, Some(Effect::Blur(Blur { radius: 12.0 })));
        assert_eq!(
            layers[1].effect,
            Some(EffectType::Monochrome.default_effect())
        );
        assert_eq!(
            layers[2],
            EffectLayer {
                enabled: false,
                effect: None
            }
        );
    }

    fn reading(text: &str) -> Vec<String> {
        let mut issues = Vec::new();
        let value = toml::from_str::<Table>(text).expect("TOML");
        read(Some(Value::Table(value)), &mut issues);
        issues.iter().map(ToString::to_string).collect()
    }

    const HEAD: &str = r#"
        default_source = "neeview-46.3-effect-profile-collection-config"
        [[Profiles]]
        Id = 0
        Name = ""
        [Profiles.ImageEffect]
        IsEnabled = true
        [[Profiles.ImageEffect.Layers]]
        IsEnabled = true
    "#;

    #[test]
    fn invalid_values_fail_the_load_with_their_path() {
        let cases = [
            (
                "EffectType = \"Glow\"",
                "EffectProfiles: Profiles[0].ImageEffect.Layers[0].EffectType has no effect named \"Glow\"",
            ),
            (
                "EffectType = 3",
                "EffectProfiles: Profiles[0].ImageEffect.Layers[0].EffectType must be a string",
            ),
            (
                "EffectType = \"Blur\"\nEffect = { Radius = 101.0 }",
                "EffectProfiles: Profiles[0].ImageEffect.Layers[0].Effect: Radius must be a number from 0 to 100",
            ),
            (
                "EffectType = \"Blur\"\nEffect = { Sigma = 1.0 }",
                "EffectProfiles: Profiles[0].ImageEffect.Layers[0].Effect: Blur has no parameter Sigma",
            ),
            (
                "EffectType = \"Monochrome\"\nEffect = { Color = \"white\" }",
                "EffectProfiles: Profiles[0].ImageEffect.Layers[0].Effect.Color must be an #AARRGGBB colour",
            ),
            (
                "EffectType = \"Swirl\"\nEffect = { Center = { X = 0.5 } }",
                "EffectProfiles: Profiles[0].ImageEffect.Layers[0].Effect.Center must be an { X, Y } point",
            ),
            (
                "EffectType = \"Colorize\"\nEffect = { Points = [{ Color = \"#FF000000\" }] }",
                "EffectProfiles: Profiles[0].ImageEffect.Layers[0].Effect.Points must be an array of { Color, Strength } points",
            ),
            (
                "EffectType = \"Colorize\"\nEffect = { Points = 1 }",
                "EffectProfiles: Profiles[0].ImageEffect.Layers[0].Effect.Points must be an array of { Color, Strength } points",
            ),
            (
                "EffectType = \"None\"\nGlow = true",
                "EffectProfiles: Profiles[0].ImageEffect.Layers[0].Glow is not a setting",
            ),
            (
                "EffectType = \"Hsv\"\nEffect = { Hue = true }",
                "EffectProfiles: Profiles[0].ImageEffect.Layers[0].Effect.Hue must be a number",
            ),
            (
                "EffectType = \"Hsv\"\nEffect = 1",
                "EffectProfiles: Profiles[0].ImageEffect.Layers[0].Effect must be a table",
            ),
        ];
        for (layer, expected) in cases {
            assert_eq!(reading(&format!("{HEAD}{layer}")), [expected], "{layer}");
        }
    }

    #[test]
    fn malformed_collections_fail_the_load() {
        let issues = |text: &str| reading(text);
        let source = "default_source = \"neeview-46.3-effect-profile-collection-config\"\n";
        assert_eq!(
            issues(&format!("{source}Profiles = []")),
            ["EffectProfiles: there must be at least one effect profile"]
        );
        assert_eq!(
            issues(&format!("{source}IdCounter = 1.5")),
            ["EffectProfiles: IdCounter must be a 32-bit integer"]
        );
        assert_eq!(
            issues(&format!("{source}IdCounter = 4294967296")),
            ["EffectProfiles: IdCounter must be a 32-bit integer"]
        );
        assert_eq!(
            issues(&format!("{source}Profiles = 1")),
            ["EffectProfiles: Profiles must be an array"]
        );
        assert_eq!(
            issues(&format!("{source}Profiles = [1]")),
            ["EffectProfiles: Profiles[0] must be a table"]
        );
        assert_eq!(
            issues(&format!("{source}Profiles = [{{ Id = 0 }}]")),
            ["EffectProfiles: Profiles[0].Name is missing"]
        );
        assert_eq!(
            issues(&format!(
                "{source}Profiles = [{{ Id = 0, Name = 1, ImageEffect = {{}} }}]"
            )),
            ["EffectProfiles: Profiles[0].Name must be a string"]
        );
        assert_eq!(
            issues(&format!(
                "{source}Profiles = [{{ Id = 0, Name = \"\", ImageEffect = {{ IsEnabled = 1, Layers = [] }} }}]"
            )),
            ["EffectProfiles: Profiles[0].ImageEffect.IsEnabled must be true or false"]
        );
        assert_eq!(
            issues(&format!(
                "{source}Profiles = [{{ Id = 0, Name = \"\", ImageEffect = {{ IsEnabled = true, Layers = [] }} }}]"
            )),
            ["EffectProfiles: effect profile 0: an effect stack has 1 to 10 layers, not 0"]
        );
        assert_eq!(issues("Profiles = []").len(), 2, "no baseline, no profiles");
        assert_eq!(
            issues("Extra = 1\ndefault_source = \"neeview-46.3-effect-profile-collection-config\""),
            ["unknown setting EffectProfiles.Extra"]
        );
        let mut found = Vec::new();
        read(Some(Value::Integer(1)), &mut found);
        assert_eq!(found.len(), 1);
    }

    /// `count` profiles with ids from 1, each with one empty layer.
    fn many(count: usize) -> String {
        let entries: Vec<String> = (1..=count)
            .map(|id| {
                format!(
                    "{{ Id = {id}, Name = \"P{id}\", ImageEffect = {{ IsEnabled = true, \
                     Layers = [{{ IsEnabled = true, EffectType = \"None\" }}] }} }}"
                )
            })
            .collect();
        format!(
            "default_source = \"neeview-46.3-effect-profile-collection-config\"\n\
             Profiles = [{}]",
            entries.join(", ")
        )
    }

    #[test]
    fn a_file_with_too_many_profiles_is_rejected_before_its_entries_are_read() {
        assert!(reading(&many(MAX_PROFILES)).is_empty());
        assert_eq!(
            reading(&many(MAX_PROFILES + 1)),
            ["EffectProfiles: Profiles has 65 profiles, and at most 64 are kept"]
        );
        // Malformed entries past the limit are never looked at.
        let source = "default_source = \"neeview-46.3-effect-profile-collection-config\"\n";
        let junk = vec!["1"; 5000].join(", ");
        assert_eq!(
            reading(&format!("{source}Profiles = [{junk}]")),
            ["EffectProfiles: Profiles has 5000 profiles, and at most 64 are kept"]
        );
        // The panel and the settings model take the same limit.
        let mut issues = Vec::new();
        let table = toml::from_str::<Table>(&many(MAX_PROFILES + 1)).expect("TOML");
        let read = read(Some(Value::Table(table)), &mut issues);
        assert_eq!(read, EffectProfiles::default());
        assert_eq!(issues.len(), 1);
    }

    #[test]
    fn the_default_profile_must_be_unnamed_and_a_bad_counter_cannot_reach_it() {
        let source = "default_source = \"neeview-46.3-effect-profile-collection-config\"\n";
        let layers = "ImageEffect = { IsEnabled = true, Layers = [{ IsEnabled = true, EffectType = \"None\" }] }";
        assert_eq!(
            reading(&format!(
                "{source}Profiles = [{{ Id = 0, Name = \"Mine\", {layers} }}]"
            )),
            ["EffectProfiles: the default effect profile (id 0) has no name"]
        );
        // A negative counter loads, and a new profile still gets a real id.
        let text =
            format!("{source}IdCounter = -1\nProfiles = [{{ Id = 1, Name = \"Mine\", {layers} }}]");
        assert!(reading(&text).is_empty());
        let mut issues = Vec::new();
        let table = toml::from_str::<Table>(&text).expect("TOML");
        let mut profiles = read(Some(Value::Table(table)), &mut issues);
        assert!(issues.is_empty());
        let id = profiles.create().expect("room");
        assert_eq!(id, 2);
        assert!(profiles.can_rename(id));
        assert!(profiles.can_delete(id));
    }
}
