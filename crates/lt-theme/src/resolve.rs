//! Resolve dependencies once per token class. The paint arrays cannot contain references.

use std::{
    collections::{BTreeMap, HashMap},
    time::Duration,
};

use serde_json::{Map, Value, json};

use crate::{
    ColorToken, DurationToken, LengthToken, ReaderTheme,
    canvas::{CHECK, CHECK_DARK},
    color,
    provenance::{Origin, OriginKind, Provenance, Segment},
};

type Object = Map<String, Value>;
pub(crate) type Lines = HashMap<Vec<Segment>, usize>;

/// The prefix that names a palette entry in a reference.
pub(crate) const PALETTE: &str = "palette.";

/// A reference's target and its alpha modifier, for text starting with `$`.
fn reference(text: &str) -> Option<(&str, Option<&str>)> {
    let reference = text.strip_prefix('$')?;
    Some(match reference.split_once('/') {
        Some((target, alpha)) => (target.trim(), Some(alpha.trim())),
        None => (reference.trim(), None),
    })
}

/// A unit fraction for an alpha modifier, or `None` when it is not one.
fn fraction(text: &str) -> Option<f32> {
    text.parse::<f32>()
        .ok()
        .filter(|fraction| (0.0..=1.0).contains(fraction))
}

/// Whether `name` can name a palette entry: dot-separated words of ASCII
/// letters, digits, `_` and `-`, as NeeView's theme keys are.
pub(crate) fn palette_name(name: &str) -> bool {
    name.split('.').all(|word| {
        !word.is_empty()
            && word
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
    })
}

/// A variant's primitive colours, resolved, which colour tokens refer to as
/// `$palette.<name>`. Entries refer only to other entries.
struct Palette<'a> {
    raw: &'a Object,
    resolved: BTreeMap<String, [u8; 4]>,
    visiting: Vec<&'a str>,
}

impl<'a> Palette<'a> {
    fn resolve(raw: &'a Object) -> Result<BTreeMap<String, [u8; 4]>, String> {
        let mut palette = Self {
            raw,
            resolved: BTreeMap::new(),
            visiting: Vec::new(),
        };
        for name in raw.keys() {
            if !palette_name(name) {
                return Err(format!("{PALETTE}{name}: invalid palette name"));
            }
            palette.visit(name)?;
        }
        Ok(palette.resolved)
    }

    fn visit(&mut self, name: &'a str) -> Result<[u8; 4], String> {
        if let Some(&color) = self.resolved.get(name) {
            return Ok(color);
        }
        let label = format!("{PALETTE}{name}");
        if let Some(start) = self.visiting.iter().position(|&seen| seen == name) {
            let cycle: Vec<_> = self.visiting[start..]
                .iter()
                .map(|seen| format!("{PALETTE}{seen}"))
                .collect();
            return Err(format!("cycle: {} -> {label}", cycle.join(" -> ")));
        }
        let (stored, raw) = self
            .raw
            .get_key_value(name)
            .expect("callers visit existing entries");
        let text = raw
            .as_str()
            .ok_or_else(|| format!("{label}: invalid value {raw}"))?;
        self.visiting.push(stored);
        let color = if let Some((target, alpha)) = reference(text) {
            let entry = target
                .strip_prefix(PALETTE)
                .and_then(|entry| self.raw.get_key_value(entry))
                .map(|(entry, _)| entry.as_str())
                .ok_or_else(|| format!("{label}: reference ${target} requires a palette colour"))?;
            let color = self.visit(entry)?;
            match alpha {
                Some(alpha) => color::opacity(
                    color,
                    fraction(alpha).ok_or_else(|| format!("{label}: invalid alpha modifier"))?,
                ),
                None => color,
            }
        } else {
            color::parse(text).ok_or_else(|| format!("{label}: invalid value {raw}"))?
        };
        self.visiting.pop();
        self.resolved.insert(name.to_owned(), color);
        Ok(color)
    }
}

struct Table<'a, T, const N: usize> {
    keys: &'static [&'static str],
    values: [&'a Value; N],
    resolved: [Option<T>; N],
    visiting: Vec<usize>,
    finish: &'a dyn Fn(usize, T) -> T,
    /// The variant's palette, for the one token class that may use it.
    palette: Option<&'a BTreeMap<String, T>>,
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
        let value = if let Some((target, fraction)) = raw.as_str().and_then(reference) {
            let value = if let Some(entry) = target.strip_prefix(PALETTE)
                && let Some(palette) = self.palette
            {
                *palette.get(entry).ok_or_else(|| {
                    format!("{key}: reference ${target} requires a palette colour")
                })?
            } else {
                let dependency = self.keys.iter().position(|&k| k == target).ok_or_else(|| {
                    format!("{key}: reference ${target} requires a known token of the same type")
                })?;
                self.visit(dependency, literal, alpha)?
            };
            if let Some(text) = fraction {
                let (apply, fraction) = alpha
                    .zip(self::fraction(text))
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

struct Class<'a, T, const N: usize> {
    keys: &'static [&'static str],
    properties: &'a Object,
    defaults: [Value; N],
    palette: Option<&'a BTreeMap<String, T>>,
}

fn table<T: Copy, const N: usize>(
    class: &Class<'_, T, N>,
    literal: impl Fn(&Value) -> Option<T>,
    alpha: Option<fn(T, f32) -> T>,
    finish: impl Fn(usize, T) -> T,
) -> Result<[T; N], String> {
    let keys = class.keys;
    let mut table = Table {
        keys,
        values: std::array::from_fn(|i| {
            class.properties.get(keys[i]).unwrap_or(&class.defaults[i])
        }),
        resolved: [None; N],
        visiting: Vec::new(),
        finish: &finish,
        palette: class.palette,
    };
    for i in 0..N {
        table.visit(i, &literal, alpha)?;
    }
    Ok(table.resolved.map(|v| v.expect("every token visited")))
}

/// What one variant needs to find its own lines in the theme file.
pub(crate) struct Place<'a> {
    pub index: usize,
    pub lines: &'a Lines,
}

impl Place<'_> {
    fn line(&self, object: &str, key: &str) -> Option<usize> {
        let path = [
            Segment::key("themes"),
            Segment::Index(self.index),
            Segment::key(object),
            Segment::key(key),
        ];
        self.lines.get(path.as_slice()).copied()
    }
}

fn text(value: &Value) -> String {
    value
        .as_str()
        .map_or_else(|| value.to_string(), str::to_owned)
}

pub(crate) fn variant(
    variant: &Object,
    place: &Place<'_>,
) -> Result<(ReaderTheme, Provenance), String> {
    let empty = Object::new();
    let object = |key| match variant.get(key) {
        Some(value) => value
            .as_object()
            .ok_or_else(|| format!("{key} must be an object")),
        None => Ok(&empty),
    };
    let kit = object("colors")?;
    let extension = object("leafturn")?;
    let palette_source = object("palette")?;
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
    let palette = Palette::resolve(palette_source)?;
    let color_defaults = [
        kit_color("background", bg)?,
        json!("$viewer.background"),
        kit_color("foreground", fg)?,
        json!("$osd.foreground / 0.12"),
        json!("$osd.foreground"),
        json!("$osd.foreground"),
        json!("$osd.foreground / 0.08"),
        json!("$osd.foreground / 0.14"),
    ];
    let colors = table(
        &Class {
            keys: ColorToken::KEYS,
            properties: extension,
            defaults: color_defaults.clone(),
            palette: Some(&palette),
        },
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
    let length_defaults = [json!(8)];
    let lengths = table(
        &Class {
            keys: LengthToken::KEYS,
            properties: extension,
            defaults: length_defaults.clone(),
            palette: None,
        },
        |v| {
            let value = v.as_f64()?;
            (0.0..=f64::from(f32::MAX))
                .contains(&value)
                .then_some(value)
        },
        None,
        |_, value| value,
    )?;
    let duration_defaults = [json!(120), json!(0)];
    let durations = table(
        &Class {
            keys: DurationToken::KEYS,
            properties: extension,
            defaults: duration_defaults.clone(),
            palette: None,
        },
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
    lint(&theme)?;

    let mut provenance = Provenance::default();
    let defaults = ColorToken::KEYS
        .iter()
        .zip(&color_defaults)
        .chain(LengthToken::KEYS.iter().zip(&length_defaults))
        .chain(DurationToken::KEYS.iter().zip(&duration_defaults));
    for (&key, default) in defaults {
        let kit_key = match key {
            "viewer.background" => Some("background"),
            "osd.foreground" => Some("foreground"),
            _ => None,
        };
        let origin = if let Some(value) = extension.get(key) {
            Origin {
                expression: text(value),
                kind: OriginKind::Token,
                line: place.line("leafturn", key),
                file: None,
            }
        } else if let Some(kit_key) = kit_key
            && kit.get(kit_key).is_some_and(|value| !value.is_null())
        {
            Origin {
                expression: text(default),
                kind: OriginKind::Kit(if kit_key == "background" {
                    "colors.background"
                } else {
                    "colors.foreground"
                }),
                line: place.line("colors", kit_key),
                file: None,
            }
        } else {
            Origin {
                expression: text(default),
                kind: OriginKind::Default,
                line: None,
                file: None,
            }
        };
        provenance.tokens.insert(key, origin);
    }
    for (name, value) in palette_source {
        provenance.palette.insert(
            name.clone(),
            Origin {
                expression: text(value),
                kind: OriginKind::Palette,
                line: place.line("palette", name),
                file: None,
            },
        );
    }
    Ok((theme, provenance))
}

/// WCAG 1.4.3 for text, and 1.4.11 for the marks that identify the current
/// and keyboard-focused list rows, on the status surface over every canvas
/// whose colours are fixed: the theme's own, black, white and both squares of
/// each checkerboard. The defaults reuse the text colour, so they pass
/// whenever the text does.
fn lint(theme: &ReaderTheme) -> Result<(), String> {
    let lints = [
        (ColorToken::OsdForeground, 4.5),
        (ColorToken::ListCurrentIndicator, 3.0),
        (ColorToken::ListFocusBorder, 3.0),
    ];
    let canvases = [
        ("Themed", theme.color(ColorToken::ViewerBackground)),
        ("Black", color::BLACK),
        ("White", color::WHITE),
        ("Check", CHECK.even),
        ("Check", CHECK.odd),
        ("CheckDark", CHECK_DARK.even),
        ("CheckDark", CHECK_DARK.odd),
    ];
    for (mode, canvas) in canvases {
        let background = theme.osd_over(canvas);
        for (token, minimum) in lints {
            let foreground = color::over(theme.color(token), background);
            let ratio = color::contrast(foreground, background);
            if ratio < minimum {
                return Err(format!(
                    "{} / osd.background contrast on {mode} is {ratio:.2}:1 (requires {minimum}:1)",
                    token.key()
                ));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn palette_names_are_dotted_words() {
        for name in [
            "Window.Background",
            "accent",
            "a-b_c.d2",
            "BottomBar.Slider.Thumb.MouseOver",
        ] {
            assert!(palette_name(name), "{name}");
        }
        for name in ["", ".a", "a.", "a..b", "a b", "a/b", "ä"] {
            assert!(!palette_name(name), "{name}");
        }
        assert_eq!(reference("$a / 0.5"), Some(("a", Some("0.5"))));
        assert_eq!(reference("#fff"), None);
        assert_eq!(fraction("1.5"), None);
    }
}
