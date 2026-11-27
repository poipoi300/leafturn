//! Translate NeeView's serialized brushes and polymorphic effect layers into
//! the native reader settings.

use std::path::Path;

use lt_core::effect::{
    Argb, EffectProfiles, EffectType, MAX_LAYERS, MAX_POINTS, MAX_PROFILES, ParamKind,
};
use lt_theme::{BrushType, CanvasColors, CustomBackground};
use serde_json::{Map, Value};
use toml::{Table, Value as Toml};

use crate::native::effects;

use super::report::{DeclineCategory, Report};
use super::settings::StagedSettings;
use super::source::USER_SETTING;

pub(super) const BACKGROUND_IMAGE: &str = "Background.CustomBackground.ImageFileName";

pub(super) fn canvas(
    staged: &StagedSettings,
    base: &CanvasColors,
    report: &mut Report,
) -> CanvasColors {
    let mut custom = CustomBackground::default();
    let field = |key| staged.values.get(key).and_then(Value::as_str);
    custom.brush = match field("Background.CustomBackground.Type") {
        Some("ImageTile") => BrushType::ImageTile,
        Some("ImageFill") => BrushType::ImageFill,
        Some("ImageUniform") => BrushType::ImageUniform,
        Some("ImageUniformToFill") => BrushType::ImageUniformToFill,
        _ => BrushType::SolidColor,
    };
    let color_key = "Background.CustomBackground.Color";
    if let Some(color) = staged.values.get(color_key) {
        match color.as_str().and_then(Argb::parse) {
            Some(Argb { a: 255, r, g, b }) => custom.color = [r, g, b, 255],
            _ => decline(
                report,
                color_key,
                "Leafturn requires an opaque sRGB colour for the custom canvas",
            ),
        }
    }
    if let Some(image) = field(BACKGROUND_IMAGE).filter(|image| !image.is_empty()) {
        if Path::new(image).is_absolute() {
            custom.image = Some(image.into());
        } else {
            decline(
                report,
                BACKGROUND_IMAGE,
                "Map the NeeView image location to a native absolute path to import it",
            );
        }
    }
    CanvasColors {
        custom,
        ..base.clone()
    }
}

pub(super) fn profiles(
    staged: &StagedSettings,
    base: &EffectProfiles,
    report: &mut Report,
) -> EffectProfiles {
    let Some(raw) = staged.values.get("EffectProfiles") else {
        return EffectProfiles::default();
    };
    let result = profile_table(raw, report)
        .and_then(|table| effects::parse(&table).map_err(|issue| issue.to_string()));
    match result {
        Ok(profiles) => profiles,
        Err(reason) => {
            decline(report, "EffectProfiles", reason);
            base.clone()
        }
    }
}

fn decline(report: &mut Report, key: &str, reason: impl Into<String>) {
    report.decline(
        USER_SETTING,
        format!("Config.{key}"),
        DeclineCategory::UnsupportedFeature,
        reason,
    );
}

fn profile_table(raw: &Value, report: &mut Report) -> Result<Table, String> {
    let object = raw
        .as_object()
        .ok_or("expected an effect profile collection")?;
    let mut table = effects::full(&EffectProfiles::default());
    for (key, value) in object {
        match key.as_str() {
            "IdCounter" => {
                table.insert(key.clone(), integer(value, key)?);
            }
            "Profiles" => {
                let profiles = list(value, MAX_PROFILES, "Profiles")?;
                let profiles = profiles
                    .iter()
                    .enumerate()
                    .map(|(index, profile)| {
                        let at = format!("EffectProfiles.Profiles[{index}]");
                        profile_value(profile, &at, report)
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                table.insert(key.clone(), Toml::Array(profiles));
            }
            _ => decline(
                report,
                &format!("EffectProfiles.{key}"),
                "No native effect collection field",
            ),
        }
    }
    Ok(table)
}

fn profile_value(raw: &Value, at: &str, report: &mut Report) -> Result<Toml, String> {
    let object = raw
        .as_object()
        .ok_or_else(|| format!("{at} must be an object"))?;
    for key in object
        .keys()
        .filter(|key| !matches!(key.as_str(), "Id" | "Name" | "ImageEffect"))
    {
        decline(
            report,
            &format!("{at}.{key}"),
            "This setting has no native effect profile field",
        );
    }
    let id = object
        .get("Id")
        .map(|value| integer(value, "Id"))
        .transpose()?
        .unwrap_or(Toml::Integer(0));
    let name = match object.get("Name") {
        Some(Value::String(name)) => name.clone(),
        None => String::new(),
        _ => return Err(format!("{at}.Name must be a string")),
    };
    let stack = match object.get("ImageEffect") {
        Some(Value::Object(stack)) => Some(stack),
        None => None,
        _ => return Err(format!("{at}.ImageEffect must be an object")),
    };
    for key in stack
        .into_iter()
        .flat_map(Map::keys)
        .filter(|key| !matches!(key.as_str(), "IsEnabled" | "Layers"))
    {
        decline(
            report,
            &format!("{at}.ImageEffect.{key}"),
            "This setting has no native effect stack field",
        );
    }
    let enabled = flag(stack, "IsEnabled", false)?;
    let layers = match stack.and_then(|stack| stack.get("Layers")) {
        Some(layers) => list(layers, MAX_LAYERS, "Layers")?
            .iter()
            .map(layer)
            .collect::<Result<Vec<_>, _>>()?,
        None => vec![empty_layer(true)],
    };
    Ok(Toml::Table(Table::from_iter([
        ("Id".into(), id),
        ("Name".into(), Toml::String(name)),
        (
            "ImageEffect".into(),
            Toml::Table(Table::from_iter([
                ("IsEnabled".into(), Toml::Boolean(enabled)),
                ("Layers".into(), Toml::Array(layers)),
            ])),
        ),
    ])))
}

fn empty_layer(enabled: bool) -> Toml {
    Toml::Table(Table::from_iter([
        ("IsEnabled".into(), Toml::Boolean(enabled)),
        ("EffectType".into(), Toml::String("None".into())),
    ]))
}

fn layer(raw: &Value) -> Result<Toml, String> {
    let object = raw.as_object().ok_or("effect layer must be an object")?;
    if let Some(key) = object
        .keys()
        .find(|key| !matches!(key.as_str(), "IsEnabled" | "Effect"))
    {
        return Err(format!("unsupported effect layer field {key}"));
    }
    let enabled = flag(Some(object), "IsEnabled", true)?;
    let effect = match object.get("Effect") {
        None | Some(Value::Null) => return Ok(empty_layer(enabled)),
        Some(Value::Object(effect)) => effect,
        _ => return Err("layer Effect must be an object".into()),
    };
    let name = effect
        .get("$type")
        .and_then(Value::as_str)
        .ok_or("effect has no $type")?;
    let kind =
        EffectType::from_name(name).ok_or_else(|| format!("unsupported effect type {name}"))?;
    let mut parameters = Table::new();
    for (key, value) in effect.iter().filter(|(key, _)| key.as_str() != "$type") {
        let spec = kind
            .params()
            .iter()
            .find(|spec| spec.key == key)
            .ok_or_else(|| format!("{name} has no native parameter {key}"))?;
        let value =
            parameter(spec.kind, value).ok_or_else(|| format!("invalid value for {name}.{key}"))?;
        parameters.insert(key.clone(), value);
    }
    Ok(Toml::Table(Table::from_iter([
        ("IsEnabled".into(), Toml::Boolean(enabled)),
        ("EffectType".into(), Toml::String(name.into())),
        ("Effect".into(), Toml::Table(parameters)),
    ])))
}

fn parameter(kind: ParamKind, value: &Value) -> Option<Toml> {
    match kind {
        ParamKind::Number { .. } => value.as_f64().map(Toml::Float),
        ParamKind::Color => Some(Toml::String(Argb::parse(value.as_str()?)?.to_hex())),
        ParamKind::Point => {
            let (x, y) = value.as_str()?.split_once(',')?;
            Some(Toml::Table(Table::from_iter([
                ("X".into(), Toml::Float(x.trim().parse().ok()?)),
                ("Y".into(), Toml::Float(y.trim().parse().ok()?)),
            ])))
        }
        ParamKind::Points => list(value, MAX_POINTS, "Points")
            .ok()?
            .iter()
            .map(|point| {
                let (color, strength) = point.as_str()?.split_once(',')?;
                Some(Toml::Table(Table::from_iter([
                    (
                        "Color".into(),
                        Toml::String(Argb::parse(color.trim())?.to_hex()),
                    ),
                    (
                        "Strength".into(),
                        Toml::Float(strength.trim().parse().ok()?),
                    ),
                ])))
            })
            .collect::<Option<Vec<_>>>()
            .map(Toml::Array),
    }
}

fn integer(value: &Value, key: &str) -> Result<Toml, String> {
    value
        .as_i64()
        .map(Toml::Integer)
        .ok_or_else(|| format!("{key} must be an integer"))
}

fn flag(object: Option<&Map<String, Value>>, key: &str, default: bool) -> Result<bool, String> {
    object
        .and_then(|object| object.get(key))
        .map_or(Ok(default), |value| {
            value
                .as_bool()
                .ok_or_else(|| format!("{key} must be a boolean"))
        })
}

fn list<'a>(value: &'a Value, limit: usize, at: &str) -> Result<&'a [Value], String> {
    let values = value
        .as_array()
        .ok_or_else(|| format!("{at} must be an array"))?;
    if values.len() > limit {
        return Err(format!(
            "{at} has {} entries, with a limit of {limit}",
            values.len()
        ));
    }
    Ok(values)
}
