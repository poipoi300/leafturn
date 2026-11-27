//! Flat plugin settings (PLAN §6.6): typed keys a manifest declares and the
//! host renders, checks and stores. Providers never draw settings UI.

use std::collections::BTreeMap;

use serde::Deserialize;

/// The most settings one plugin may declare.
pub const MAX_SETTINGS: usize = 64;
const MAX_KEY: usize = 64;
const MAX_LABEL: usize = 64;
const MAX_HELP: usize = 256;
const MAX_CHOICES: usize = 32;
const MAX_CHOICE: usize = 64;
/// A text setting's length bound when the manifest names none, and the
/// largest bound it may name.
const DEFAULT_TEXT: usize = 256;
const MAX_TEXT: usize = 4096;

/// What a setting holds and the bounds it must respect.
#[derive(Clone, Debug, PartialEq)]
pub enum SettingKind {
    /// On or off.
    Bool,
    /// A whole number in `min..=max`.
    Int {
        /// Smallest value.
        min: i64,
        /// Largest value.
        max: i64,
    },
    /// A finite number in `min..=max`.
    Float {
        /// Smallest value.
        min: f64,
        /// Largest value.
        max: f64,
    },
    /// One line of text, at most `max_length` characters.
    Text {
        /// The longest value in characters.
        max_length: usize,
    },
    /// One of a fixed list of spellings (`enum` in the manifest).
    Choice(Vec<String>),
}

impl SettingKind {
    /// The manifest's `type`.
    #[must_use]
    pub const fn name(&self) -> &'static str {
        match self {
            Self::Bool => "bool",
            Self::Int { .. } => "int",
            Self::Float { .. } => "float",
            Self::Text { .. } => "string",
            Self::Choice(_) => "enum",
        }
    }
}

/// A setting's value. A choice holds its spelling as [`Self::Text`].
#[derive(Clone, Debug, PartialEq)]
pub enum SettingValue {
    /// A toggle.
    Bool(bool),
    /// A whole number.
    Int(i64),
    /// A number.
    Float(f64),
    /// Text or a choice's spelling.
    Text(String),
}

impl SettingValue {
    /// Reads a TOML scalar; tables, arrays and dates hold no setting.
    #[must_use]
    pub fn from_toml(value: &toml::Value) -> Option<Self> {
        match value {
            toml::Value::Boolean(on) => Some(Self::Bool(*on)),
            toml::Value::Integer(number) => Some(Self::Int(*number)),
            toml::Value::Float(number) => Some(Self::Float(*number)),
            toml::Value::String(text) => Some(Self::Text(text.clone())),
            _ => None,
        }
    }

    /// The TOML scalar a settings file stores.
    #[must_use]
    pub fn to_toml(&self) -> toml::Value {
        match self {
            Self::Bool(on) => toml::Value::Boolean(*on),
            Self::Int(number) => toml::Value::Integer(*number),
            Self::Float(number) => toml::Value::Float(*number),
            Self::Text(text) => toml::Value::String(text.clone()),
        }
    }
}

impl std::fmt::Display for SettingValue {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Bool(on) => write!(formatter, "{}", if *on { "on" } else { "off" }),
            Self::Int(number) => write!(formatter, "{number}"),
            Self::Float(number) => write!(formatter, "{number}"),
            Self::Text(text) => formatter.write_str(text),
        }
    }
}

/// A value a setting does not accept.
#[derive(Clone, Debug, PartialEq, thiserror::Error)]
pub enum ValueError {
    /// A value of another type.
    #[error("expected {expected}, got {got:?}")]
    WrongType {
        /// The setting's type.
        expected: &'static str,
        /// What was given.
        got: SettingValue,
    },
    /// A number outside the bounds.
    #[error("{value} is outside {min}..={max}")]
    OutOfRange {
        /// The value.
        value: String,
        /// The lower bound.
        min: String,
        /// The upper bound.
        max: String,
    },
    /// A float that is NaN or infinite.
    #[error("{0} is not a finite number")]
    NotFinite(f64),
    /// Text longer than the bound.
    #[error("{length} characters is longer than {max}")]
    TooLong {
        /// The text's length.
        length: usize,
        /// The bound.
        max: usize,
    },
    /// Text with a line break or other control character.
    #[error("text must be one line without control characters")]
    ControlCharacter,
    /// A spelling outside the choices.
    #[error("`{0}` is not one of the choices")]
    NotAChoice(String),
    /// A key the schema does not declare.
    #[error("no setting `{0}`")]
    UnknownKey(String),
}

/// One declared setting.
#[derive(Clone, Debug, PartialEq)]
pub struct SettingSpec {
    /// The key settings files store it under.
    pub key: String,
    /// What the settings page calls it.
    pub label: String,
    /// A longer explanation, if any.
    pub help: Option<String>,
    /// Its type and bounds.
    pub kind: SettingKind,
    /// The value it has until the user changes it.
    pub default: SettingValue,
}

impl SettingSpec {
    /// Checks `value` against the type and bounds, returning it as stored:
    /// a whole number given for a float setting becomes a float.
    ///
    /// # Errors
    ///
    /// Why the value is refused.
    pub fn check(&self, value: SettingValue) -> Result<SettingValue, ValueError> {
        let wrong = |got| ValueError::WrongType {
            expected: self.kind.name(),
            got,
        };
        match (&self.kind, value) {
            (SettingKind::Bool, value @ SettingValue::Bool(_)) => Ok(value),
            (SettingKind::Int { min, max }, SettingValue::Int(number)) => {
                within(number, *min, *max).map(|()| SettingValue::Int(number))
            }
            (SettingKind::Float { min, max }, SettingValue::Int(number)) => {
                float_within(number as f64, *min, *max)
            }
            (SettingKind::Float { min, max }, SettingValue::Float(number)) => {
                float_within(number, *min, *max)
            }
            (SettingKind::Text { max_length }, SettingValue::Text(text)) => {
                one_line(&text, *max_length).map(|()| SettingValue::Text(text))
            }
            (SettingKind::Choice(choices), SettingValue::Text(text)) => {
                if choices.contains(&text) {
                    Ok(SettingValue::Text(text))
                } else {
                    Err(ValueError::NotAChoice(text))
                }
            }
            (_, value) => Err(wrong(value)),
        }
    }
}

fn within(number: i64, min: i64, max: i64) -> Result<(), ValueError> {
    if (min..=max).contains(&number) {
        Ok(())
    } else {
        Err(ValueError::OutOfRange {
            value: number.to_string(),
            min: min.to_string(),
            max: max.to_string(),
        })
    }
}

fn float_within(number: f64, min: f64, max: f64) -> Result<SettingValue, ValueError> {
    if !number.is_finite() {
        return Err(ValueError::NotFinite(number));
    }
    if (min..=max).contains(&number) {
        Ok(SettingValue::Float(number))
    } else {
        Err(ValueError::OutOfRange {
            value: number.to_string(),
            min: min.to_string(),
            max: max.to_string(),
        })
    }
}

fn one_line(text: &str, max_length: usize) -> Result<(), ValueError> {
    if text.chars().any(char::is_control) {
        return Err(ValueError::ControlCharacter);
    }
    let length = text.chars().count();
    if length > max_length {
        return Err(ValueError::TooLong {
            length,
            max: max_length,
        });
    }
    Ok(())
}

/// A manifest's `[[settings]]` that break the schema rules.
#[derive(Clone, Debug, PartialEq, thiserror::Error)]
pub enum SettingsError {
    /// More than [`MAX_SETTINGS`] entries.
    #[error("{0} settings is more than {MAX_SETTINGS}")]
    TooMany(usize),
    /// A key that is not 1–64 lower-case letters, digits and hyphens.
    #[error("setting key `{0}` must be 1-{MAX_KEY} lower-case letters, digits and hyphens")]
    Key(String),
    /// Two settings with one key.
    #[error("setting `{0}` is declared twice")]
    Duplicate(String),
    /// A label or help text that is empty, too long or not one line.
    #[error("setting `{key}`: {field} must be 1-{max} characters on one line")]
    Text {
        /// The setting.
        key: String,
        /// `label` or `help`.
        field: &'static str,
        /// The bound.
        max: usize,
    },
    /// A field that the setting's type does not take, or a missing one.
    #[error("setting `{key}`: {problem}")]
    Shape {
        /// The setting.
        key: String,
        /// What is wrong.
        problem: String,
    },
    /// A default the setting itself refuses.
    #[error("setting `{key}`: default {problem}")]
    Default {
        /// The setting.
        key: String,
        /// Why it is refused.
        problem: ValueError,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum RawKind {
    Bool,
    Int,
    Float,
    String,
    Enum,
}

/// One `[[settings]]` table as the manifest spells it.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub(crate) struct RawSetting {
    key: String,
    label: String,
    help: Option<String>,
    #[serde(rename = "type")]
    kind: RawKind,
    default: toml::Value,
    min: Option<toml::Value>,
    max: Option<toml::Value>,
    max_length: Option<usize>,
    choices: Option<Vec<String>>,
}

impl RawSetting {
    fn shape(&self, problem: impl Into<String>) -> SettingsError {
        SettingsError::Shape {
            key: self.key.clone(),
            problem: problem.into(),
        }
    }

    /// Refuses the fields `kind` does not take.
    fn only(&self, allowed: &[&str]) -> Result<(), SettingsError> {
        let present = [
            ("min", self.min.is_some()),
            ("max", self.max.is_some()),
            ("max-length", self.max_length.is_some()),
            ("choices", self.choices.is_some()),
        ];
        match present
            .into_iter()
            .find(|(field, set)| *set && !allowed.contains(field))
        {
            Some((field, _)) => Err(self.shape(format!(
                "`{field}` does not apply to {} settings",
                self.kind_name()
            ))),
            None => Ok(()),
        }
    }

    const fn kind_name(&self) -> &'static str {
        match self.kind {
            RawKind::Bool => "bool",
            RawKind::Int => "int",
            RawKind::Float => "float",
            RawKind::String => "string",
            RawKind::Enum => "enum",
        }
    }

    fn bound(
        &self,
        field: &str,
        value: Option<&toml::Value>,
    ) -> Result<SettingValue, SettingsError> {
        let value = value.ok_or_else(|| {
            self.shape(format!(
                "`{field}` is required for {} settings",
                self.kind_name()
            ))
        })?;
        SettingValue::from_toml(value)
            .ok_or_else(|| self.shape(format!("`{field}` must be a number")))
    }

    fn kind(&self) -> Result<SettingKind, SettingsError> {
        match self.kind {
            RawKind::Bool => {
                self.only(&[])?;
                Ok(SettingKind::Bool)
            }
            RawKind::Int => {
                self.only(&["min", "max"])?;
                let int = |field, value| match self.bound(field, value)? {
                    SettingValue::Int(number) => Ok(number),
                    _ => Err(self.shape(format!("`{field}` must be a whole number"))),
                };
                let (min, max) = (
                    int("min", self.min.as_ref())?,
                    int("max", self.max.as_ref())?,
                );
                if min > max {
                    return Err(self.shape("`min` is greater than `max`"));
                }
                Ok(SettingKind::Int { min, max })
            }
            RawKind::Float => {
                self.only(&["min", "max"])?;
                let float = |field, value| match self.bound(field, value)? {
                    SettingValue::Int(number) => Ok(number as f64),
                    SettingValue::Float(number) if number.is_finite() => Ok(number),
                    _ => Err(self.shape(format!("`{field}` must be a finite number"))),
                };
                let (min, max) = (
                    float("min", self.min.as_ref())?,
                    float("max", self.max.as_ref())?,
                );
                if min > max {
                    return Err(self.shape("`min` is greater than `max`"));
                }
                Ok(SettingKind::Float { min, max })
            }
            RawKind::String => {
                self.only(&["max-length"])?;
                let max_length = self.max_length.unwrap_or(DEFAULT_TEXT);
                if !(1..=MAX_TEXT).contains(&max_length) {
                    return Err(self.shape(format!("`max-length` must be 1-{MAX_TEXT}")));
                }
                Ok(SettingKind::Text { max_length })
            }
            RawKind::Enum => {
                self.only(&["choices"])?;
                let choices = self.choices.clone().unwrap_or_default();
                if !(1..=MAX_CHOICES).contains(&choices.len()) {
                    return Err(
                        self.shape(format!("`choices` must list 1-{MAX_CHOICES} spellings"))
                    );
                }
                for (index, choice) in choices.iter().enumerate() {
                    if one_line(choice, MAX_CHOICE).is_err() || choice.is_empty() {
                        return Err(self.shape(format!(
                            "choice `{choice}` must be 1-{MAX_CHOICE} characters on one line"
                        )));
                    }
                    if choices[..index].contains(choice) {
                        return Err(self.shape(format!("choice `{choice}` is listed twice")));
                    }
                }
                Ok(SettingKind::Choice(choices))
            }
        }
    }

    fn spec(&self) -> Result<SettingSpec, SettingsError> {
        let key_ok = (1..=MAX_KEY).contains(&self.key.len())
            && self
                .key
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-');
        if !key_ok {
            return Err(SettingsError::Key(self.key.clone()));
        }
        let text = |field, value: &str, max| {
            if value.is_empty() || one_line(value, max).is_err() {
                Err(SettingsError::Text {
                    key: self.key.clone(),
                    field,
                    max,
                })
            } else {
                Ok(value.to_owned())
            }
        };
        let label = text("label", &self.label, MAX_LABEL)?;
        let help = self
            .help
            .as_deref()
            .map(|help| text("help", help, MAX_HELP))
            .transpose()?;
        let kind = self.kind()?;
        let mut spec = SettingSpec {
            key: self.key.clone(),
            label,
            help,
            kind,
            default: SettingValue::Bool(false),
        };
        let default = SettingValue::from_toml(&self.default)
            .ok_or_else(|| self.shape("`default` must be a boolean, number or string"))?;
        spec.default = spec
            .check(default)
            .map_err(|problem| SettingsError::Default {
                key: self.key.clone(),
                problem,
            })?;
        Ok(spec)
    }
}

/// A plugin's declared settings, in manifest order.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SettingsSchema(Vec<SettingSpec>);

/// A stored value the schema does not accept; it is ignored and the
/// default applies.
#[derive(Clone, Debug, PartialEq)]
pub struct SettingIssue {
    /// The stored key.
    pub key: String,
    /// Why it was ignored.
    pub problem: ValueError,
}

impl SettingsSchema {
    pub(crate) fn parse(raw: &[RawSetting]) -> Result<Self, SettingsError> {
        if raw.len() > MAX_SETTINGS {
            return Err(SettingsError::TooMany(raw.len()));
        }
        let mut specs: Vec<SettingSpec> = Vec::with_capacity(raw.len());
        for setting in raw {
            let spec = setting.spec()?;
            if specs.iter().any(|known| known.key == spec.key) {
                return Err(SettingsError::Duplicate(spec.key));
            }
            specs.push(spec);
        }
        Ok(Self(specs))
    }

    /// The settings in manifest order.
    #[must_use]
    pub fn specs(&self) -> &[SettingSpec] {
        &self.0
    }

    /// Whether the plugin declares no settings.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The setting stored under `key`.
    #[must_use]
    pub fn get(&self, key: &str) -> Option<&SettingSpec> {
        self.0.iter().find(|spec| spec.key == key)
    }

    /// Checks `value` for the setting `key`.
    ///
    /// # Errors
    ///
    /// [`ValueError::UnknownKey`], or why the setting refuses the value.
    pub fn check(&self, key: &str, value: SettingValue) -> Result<SettingValue, ValueError> {
        self.get(key)
            .ok_or_else(|| ValueError::UnknownKey(key.into()))?
            .check(value)
    }

    /// Every setting's effective value, in manifest order: the stored value
    /// when the schema accepts it, otherwise the default, with an issue for
    /// each stored value that was ignored.
    #[must_use]
    pub fn resolve(&self, stored: &BTreeMap<String, SettingValue>) -> Resolved {
        let mut issues: Vec<_> = stored
            .keys()
            .filter(|key| self.get(key).is_none())
            .map(|key| SettingIssue {
                key: key.clone(),
                problem: ValueError::UnknownKey(key.clone()),
            })
            .collect();
        let values = self
            .0
            .iter()
            .map(|spec| {
                let value = match stored
                    .get(&spec.key)
                    .cloned()
                    .map(|value| spec.check(value))
                {
                    Some(Ok(value)) => value,
                    Some(Err(problem)) => {
                        issues.push(SettingIssue {
                            key: spec.key.clone(),
                            problem,
                        });
                        spec.default.clone()
                    }
                    None => spec.default.clone(),
                };
                (spec.key.clone(), value)
            })
            .collect();
        Resolved { values, issues }
    }
}

/// Every setting's effective value, and the stored values that were ignored.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Resolved {
    /// Each setting's key and value, in manifest order.
    pub values: Vec<(String, SettingValue)>,
    /// Stored values the schema refused.
    pub issues: Vec<SettingIssue>,
}

impl Resolved {
    /// The value of the setting `key`.
    #[must_use]
    pub fn get(&self, key: &str) -> Option<&SettingValue> {
        self.values
            .iter()
            .find_map(|(known, value)| (known == key).then_some(value))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Deserialize)]
    struct Wrapper {
        settings: Vec<RawSetting>,
    }

    fn parse(toml: &str) -> Result<SettingsSchema, SettingsError> {
        let wrapper: Wrapper = toml::from_str(toml).unwrap();
        SettingsSchema::parse(&wrapper.settings)
    }

    const SCHEMA: &str = r#"
        [[settings]]
        key = "gamma"
        label = "Gamma"
        help = "Brightness curve applied after decoding."
        type = "float"
        default = 1
        min = 0.1
        max = 4

        [[settings]]
        key = "max-pages"
        label = "Pages to list"
        type = "int"
        default = 100
        min = 1
        max = 10000

        [[settings]]
        key = "strip"
        label = "Strip metadata"
        type = "bool"
        default = false

        [[settings]]
        key = "mode"
        label = "Mode"
        type = "enum"
        choices = ["fast", "accurate"]
        default = "fast"

        [[settings]]
        key = "hint"
        label = "Password hint"
        type = "string"
        default = ""
        max-length = 8
    "#;

    #[test]
    fn a_schema_declares_typed_bounded_settings_in_order() {
        let schema = parse(SCHEMA).unwrap();
        let keys: Vec<_> = schema
            .specs()
            .iter()
            .map(|spec| spec.key.as_str())
            .collect();
        assert_eq!(keys, ["gamma", "max-pages", "strip", "mode", "hint"]);
        let gamma = schema.get("gamma").unwrap();
        assert_eq!(gamma.kind, SettingKind::Float { min: 0.1, max: 4.0 });
        assert_eq!(gamma.default, SettingValue::Float(1.0), "1 reads as 1.0");
        assert_eq!(
            gamma.help.as_deref(),
            Some("Brightness curve applied after decoding.")
        );
        assert_eq!(
            schema.get("mode").unwrap().kind,
            SettingKind::Choice(vec!["fast".into(), "accurate".into()])
        );
        assert_eq!(
            schema.get("hint").unwrap().kind,
            SettingKind::Text { max_length: 8 }
        );
        let names: Vec<_> = schema.specs().iter().map(|spec| spec.kind.name()).collect();
        assert_eq!(names, ["float", "int", "bool", "enum", "string"]);
        assert!(!schema.is_empty());
        assert!(SettingsSchema::default().is_empty());
    }

    #[test]
    fn values_are_checked_against_type_and_bounds() {
        let schema = parse(SCHEMA).unwrap();
        assert_eq!(
            schema.check("gamma", SettingValue::Int(2)),
            Ok(SettingValue::Float(2.0))
        );
        assert_eq!(
            schema.check("max-pages", SettingValue::Int(0)),
            Err(ValueError::OutOfRange {
                value: "0".into(),
                min: "1".into(),
                max: "10000".into()
            })
        );
        assert!(matches!(
            schema.check("gamma", SettingValue::Float(9.0)),
            Err(ValueError::OutOfRange { .. })
        ));
        assert_eq!(
            schema
                .check("gamma", SettingValue::Float(f64::NAN))
                .unwrap_err()
                .to_string(),
            "NaN is not a finite number"
        );
        assert_eq!(
            schema.check("max-pages", SettingValue::Float(2.0)),
            Err(ValueError::WrongType {
                expected: "int",
                got: SettingValue::Float(2.0)
            })
        );
        assert_eq!(
            schema.check("strip", SettingValue::Bool(true)),
            Ok(SettingValue::Bool(true))
        );
        assert_eq!(
            schema.check("mode", SettingValue::Text("slow".into())),
            Err(ValueError::NotAChoice("slow".into()))
        );
        assert_eq!(
            schema.check("mode", SettingValue::Text("accurate".into())),
            Ok(SettingValue::Text("accurate".into()))
        );
        assert_eq!(
            schema.check("hint", SettingValue::Text("123456789".into())),
            Err(ValueError::TooLong { length: 9, max: 8 })
        );
        assert_eq!(
            schema.check("hint", SettingValue::Text("a\nb".into())),
            Err(ValueError::ControlCharacter)
        );
        assert_eq!(
            schema.check("absent", SettingValue::Bool(true)),
            Err(ValueError::UnknownKey("absent".into()))
        );
    }

    #[test]
    fn stored_values_resolve_over_defaults_and_bad_ones_are_reported() {
        let schema = parse(SCHEMA).unwrap();
        let stored = BTreeMap::from([
            ("gamma".to_owned(), SettingValue::Float(2.5)),
            ("max-pages".to_owned(), SettingValue::Text("many".into())),
            ("retired".to_owned(), SettingValue::Bool(true)),
        ]);
        let Resolved { values, issues } = schema.resolve(&stored);
        assert_eq!(
            values,
            [
                ("gamma".to_owned(), SettingValue::Float(2.5)),
                ("max-pages".to_owned(), SettingValue::Int(100)),
                ("strip".to_owned(), SettingValue::Bool(false)),
                ("mode".to_owned(), SettingValue::Text("fast".into())),
                ("hint".to_owned(), SettingValue::Text(String::new())),
            ]
        );
        let keys: Vec<_> = issues.iter().map(|issue| issue.key.as_str()).collect();
        assert_eq!(keys, ["retired", "max-pages"]);
        let resolved = schema.resolve(&stored);
        assert_eq!(resolved.get("gamma"), Some(&SettingValue::Float(2.5)));
        assert_eq!(resolved.get("retired"), None);
    }

    #[test]
    fn values_cross_toml_and_print_for_the_settings_page() {
        for value in [
            SettingValue::Bool(true),
            SettingValue::Int(-3),
            SettingValue::Float(0.5),
            SettingValue::Text("x".into()),
        ] {
            assert_eq!(SettingValue::from_toml(&value.to_toml()), Some(value));
        }
        assert_eq!(
            SettingValue::from_toml(&toml::Value::Array(Vec::new())),
            None
        );
        let printed: Vec<_> = [
            SettingValue::Bool(true),
            SettingValue::Bool(false),
            SettingValue::Int(7),
            SettingValue::Float(1.5),
            SettingValue::Text("fast".into()),
        ]
        .iter()
        .map(ToString::to_string)
        .collect();
        assert_eq!(printed, ["on", "off", "7", "1.5", "fast"]);
    }

    #[test]
    fn malformed_schemas_are_refused_with_the_setting_named() {
        let setting = |body: &str| format!("[[settings]]\nkey = \"k\"\nlabel = \"K\"\n{body}\n");
        let cases = [
            (
                setting("type = \"bool\"\ndefault = 1"),
                "default expected bool",
            ),
            (
                setting("type = \"bool\"\ndefault = true\nmin = 1"),
                "`min` does not apply to bool settings",
            ),
            (
                setting("type = \"int\"\ndefault = 1\nmin = 0"),
                "`max` is required for int settings",
            ),
            (
                setting("type = \"int\"\ndefault = 1\nmin = 0.5\nmax = 2"),
                "`min` must be a whole number",
            ),
            (
                setting("type = \"int\"\ndefault = 1\nmin = \"a\"\nmax = 2"),
                "`min` must be a whole number",
            ),
            (
                setting("type = \"int\"\ndefault = 1\nmin = 3\nmax = 2"),
                "`min` is greater than `max`",
            ),
            (
                setting("type = \"int\"\ndefault = 5\nmin = 1\nmax = 2"),
                "default 5 is outside 1..=2",
            ),
            (
                setting("type = \"float\"\ndefault = 1\nmin = nan\nmax = 2"),
                "`min` must be a finite number",
            ),
            (
                setting("type = \"float\"\ndefault = 1\nmin = 3\nmax = 2"),
                "`min` is greater than `max`",
            ),
            (
                setting("type = \"float\"\ndefault = 1\nmin = [1]\nmax = 2"),
                "`min` must be a number",
            ),
            (
                setting("type = \"string\"\ndefault = \"\"\nmax-length = 0"),
                "`max-length` must be 1-4096",
            ),
            (
                setting("type = \"string\"\ndefault = \"long\"\nmax-length = 2"),
                "default 4 characters is longer than 2",
            ),
            (
                setting("type = \"enum\"\ndefault = \"a\""),
                "`choices` must list 1-32 spellings",
            ),
            (
                setting("type = \"enum\"\ndefault = \"a\"\nchoices = [\"a\", \"a\"]"),
                "choice `a` is listed twice",
            ),
            (
                setting("type = \"enum\"\ndefault = \"a\"\nchoices = [\"\"]"),
                "choice `` must be 1-64 characters",
            ),
            (
                setting("type = \"enum\"\ndefault = \"b\"\nchoices = [\"a\"]"),
                "default `b` is not one of the choices",
            ),
            (
                setting("type = \"bool\"\ndefault = 2024-01-01"),
                "`default` must be a boolean, number or string",
            ),
        ];
        for (toml, expected) in cases {
            let error = parse(&toml).unwrap_err().to_string();
            assert!(error.contains(expected), "{toml}: {error}");
            assert!(error.starts_with("setting `k`"), "{error}");
        }
        let named = |key: &str, label: &str| {
            format!(
                "[[settings]]\nkey = \"{key}\"\nlabel = \"{label}\"\ntype = \"bool\"\ndefault = true\n"
            )
        };
        assert_eq!(
            parse(&named("Upper", "x")),
            Err(SettingsError::Key("Upper".into()))
        );
        assert!(matches!(
            parse(&named("k", "")),
            Err(SettingsError::Text { field: "label", .. })
        ));
        let help = format!("{}help = \"a\\tb\"\n", named("k", "K"));
        assert!(matches!(
            parse(&help),
            Err(SettingsError::Text { field: "help", .. })
        ));
        let twice = format!("{}{}", named("k", "K"), named("k", "Again"));
        assert_eq!(parse(&twice), Err(SettingsError::Duplicate("k".into())));
        let many: String = (0..=MAX_SETTINGS)
            .map(|index| named(&format!("k{index}"), "K"))
            .collect();
        assert_eq!(parse(&many), Err(SettingsError::TooMany(MAX_SETTINGS + 1)));
    }
}
