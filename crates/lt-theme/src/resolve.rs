//! Resolve dependencies once per token class. The paint arrays cannot contain references.

use std::time::Duration;

use serde_json::{Map, Value, json};

use crate::{BackgroundMode, ColorToken, DurationToken, LengthToken, ReaderTheme, color};

type Object = Map<String, Value>;

struct Table<'a, T, const N: usize> {
    keys: &'static [&'static str],
    values: [&'a Value; N],
    resolved: [Option<T>; N],
    visiting: Vec<usize>,
    finish: &'a dyn Fn(usize, T) -> T,
}

impl<T: Copy, const N: usize> Table<'_, T, N> {
    fn visit(
        &mut self,
        index: usize,
        literal: &impl Fn(&Value) -> Option<T>,
        alpha: Option<fn(T, f32) -> T>,
    ) -> Result<T, String> {
        if let Some(value) = self.resolved[index] {
            return Ok(value);
        }
        let key = self.keys[index];
        if let Some(start) = self.visiting.iter().position(|&i| i == index) {
            let cycle: Vec<_> = self.visiting[start..]
                .iter()
                .map(|&i| self.keys[i])
                .collect();
            return Err(format!("cycle: {} -> {key}", cycle.join(" -> ")));
        }
        self.visiting.push(index);
        let raw = self.values[index];
        let value = if let Some(reference) = raw.as_str().and_then(|s| s.strip_prefix('$')) {
            let (target, fraction) = match reference.split_once('/') {
                Some((target, alpha)) => (target.trim(), Some(alpha.trim())),
                None => (reference.trim(), None),
            };
            let dependency = self.keys.iter().position(|&k| k == target).ok_or_else(|| {
                format!("{key}: reference ${target} requires a known token of the same type")
            })?;
            let value = self.visit(dependency, literal, alpha)?;
            if let Some(fraction) = fraction {
                let fraction = fraction
                    .parse::<f32>()
                    .ok()
                    .filter(|f| (0.0..=1.0).contains(f));
                let (apply, fraction) = alpha
                    .zip(fraction)
                    .ok_or_else(|| format!("{key}: invalid alpha modifier"))?;
                apply(value, fraction)
            } else {
                value
            }
        } else {
            literal(raw).ok_or_else(|| format!("{key}: invalid value {raw}"))?
        };
        let value = (self.finish)(index, value);
        self.visiting.pop();
        self.resolved[index] = Some(value);
        Ok(value)
    }
}

fn table<T: Copy, const N: usize>(
    keys: &'static [&'static str],
    properties: &Object,
    defaults: [Value; N],
    literal: impl Fn(&Value) -> Option<T>,
    alpha: Option<fn(T, f32) -> T>,
    finish: impl Fn(usize, T) -> T,
) -> Result<[T; N], String> {
    let mut table = Table {
        keys,
        values: std::array::from_fn(|i| properties.get(keys[i]).unwrap_or(&defaults[i])),
        resolved: [None; N],
        visiting: Vec::new(),
        finish: &finish,
    };
    for i in 0..N {
        table.visit(i, &literal, alpha)?;
    }
    Ok(table.resolved.map(|v| v.expect("every token visited")))
}

pub(crate) fn variant(variant: &Object) -> Result<ReaderTheme, String> {
    let empty = Object::new();
    let object = |key| match variant.get(key) {
        Some(value) => value
            .as_object()
            .ok_or_else(|| format!("{key} must be an object")),
        None => Ok(&empty),
    };
    let kit = object("colors")?;
    let extension = object("leafturn")?;
    let dark = match variant.get("mode") {
        None => false,
        Some(mode) if mode == "dark" => true,
        Some(mode) if mode == "light" => false,
        _ => return Err("mode must be light or dark".into()),
    };
    let (bg, fg) = if dark {
        ("neutral-950", "neutral-50")
    } else {
        ("white", "neutral-950")
    };
    let kit_color = |key, default| match kit.get(key) {
        None | Some(Value::Null) => Ok(json!(default)),
        Some(Value::String(s)) if color::parse(s).is_some() => Ok(json!(s)),
        _ => Err(format!("colors.{key}: invalid Kit colour")),
    };
    let colors = table(
        ColorToken::KEYS,
        extension,
        [
            kit_color("background", bg)?,
            json!("$viewer.background"),
            kit_color("foreground", fg)?,
            json!("$osd.foreground / 0.12"),
            json!("$osd.foreground"),
            json!("$osd.foreground"),
            json!("$osd.foreground / 0.08"),
            json!("$osd.foreground / 0.14"),
        ],
        |v| color::parse(v.as_str()?),
        Some(color::opacity),
        |index, value| {
            if index == ColorToken::ViewerBackground as usize {
                color::over(value, if dark { color::BLACK } else { color::WHITE })
            } else {
                value
            }
        },
    )?;
    let lengths = table(
        LengthToken::KEYS,
        extension,
        [json!(8)],
        |v| {
            let value = v.as_f64()?;
            (0.0..=f64::from(f32::MAX))
                .contains(&value)
                .then_some(value)
        },
        None,
        |_, value| value,
    )?;
    let durations = table(
        DurationToken::KEYS,
        extension,
        [json!(120), json!(0)],
        |v| {
            let millis = v.as_f64()?;
            (millis.fract() == 0.0 && (0.0..=f64::from(u32::MAX)).contains(&millis))
                .then(|| Duration::from_secs_f64(millis / 1000.0))
        },
        None,
        |_, value| value,
    )?;
    if durations[DurationToken::Reduced as usize] != Duration::ZERO {
        return Err("motion.reduced must resolve to zero milliseconds".into());
    }
    let theme = ReaderTheme {
        colors,
        lengths,
        durations,
    };
    // WCAG 1.4.3 for text, and 1.4.11 for the marks that identify the current
    // and keyboard-focused list rows. The defaults reuse the text colour, so
    // they pass whenever the text does.
    let lints = [
        (ColorToken::OsdForeground, 4.5),
        (ColorToken::ListCurrentIndicator, 3.0),
        (ColorToken::ListFocusBorder, 3.0),
    ];
    for mode in [
        BackgroundMode::Themed,
        BackgroundMode::Black,
        BackgroundMode::White,
    ] {
        let background = theme.osd_background(mode);
        for (token, minimum) in lints {
            let foreground = color::over(theme.color(token), background);
            let ratio = color::contrast(foreground, background);
            if ratio < minimum {
                return Err(format!(
                    "{} / osd.background contrast on {mode:?} is {ratio:.2}:1 (requires {minimum}:1)",
                    ColorToken::KEYS[token as usize]
                ));
            }
        }
    }
    Ok(theme)
}
