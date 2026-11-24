//! Headless reader theme loading. Prepare a whole candidate off the paint thread,
//! then publish a validated [`ReaderTheme`]. Paint needs only typed array reads.

mod color;
mod resolve;
mod schema;
mod theme_type;
mod tokens;

use serde_json::{Map, Value};

pub use color::mix;
pub use schema::theme_schema;
pub use theme_type::ThemeType;
pub use tokens::{
    BackgroundMode, CanvasColors, ColorToken, DurationToken, LengthToken, ReaderTheme,
};

/// A complete Kit theme set and its resolved variants in file order.
#[derive(Clone, Debug)]
pub struct ThemeSet {
    source: Value,
    variants: Vec<ReaderTheme>,
}

impl ThemeSet {
    /// Parse JSON or JSON5 and validate every variant before publishing any of them.
    pub fn load(bytes: &[u8]) -> Result<Self, String> {
        let (source, _) = lt_json::parse(bytes).map_err(|e| e.to_string())?;
        let root = source.as_object().ok_or("theme set must be an object")?;
        strings(root, &["name"], false)?;
        strings(root, &["author", "url"], true)?;
        let themes = root
            .get("themes")
            .and_then(Value::as_array)
            .filter(|themes| !themes.is_empty())
            .ok_or("themes must be a nonempty array")?;
        let variants = themes
            .iter()
            .enumerate()
            .map(|(i, item)| {
                let read = || {
                    let obj = item.as_object().ok_or("variant must be an object")?;
                    strings(obj, &["name"], false)?;
                    resolve::variant(obj)
                };
                read().map_err(|error| format!("themes[{i}]: {error}"))
            })
            .collect::<Result<_, _>>()?;
        Ok(Self { source, variants })
    }

    /// Original data, including opaque extension properties and editable aliases.
    pub fn source(&self) -> &Value {
        &self.source
    }

    /// Variants correspond one-for-one with the source `themes` array.
    pub fn variants(&self) -> &[ReaderTheme] {
        &self.variants
    }
}

fn strings(obj: &Map<String, Value>, keys: &[&str], nullable: bool) -> Result<(), String> {
    for &key in keys {
        if let Some(v) = obj.get(key)
            && !(v.is_string() || nullable && v.is_null())
        {
            return Err(format!("{key} must be a string"));
        }
    }
    Ok(())
}
