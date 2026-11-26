//! Headless reader theme loading. Prepare a whole candidate off the paint thread,
//! then publish a validated [`ReaderTheme`]. Paint needs only typed array reads.
//! Also the look around a theme: canvases, density presets, icon and look
//! packs, NeeView theme import, and where each token came from.

mod canvas;
mod color;
mod density;
mod files;
mod icons;
mod look_pack;
pub mod neeview;
mod provenance;
mod resolve;
mod schema;
mod theme_type;
mod tokens;

use std::path::Path;

use serde_json::{Map, Value};

pub use canvas::{
    BrushType, CHECK, CHECK_DARK, CHECKER_CELL, Checker, CustomBackground, LIGHT_GRAY,
};
pub use color::{contrast, hex, mix, over};
pub use density::{Density, DensityMetrics};
pub use files::unsafe_relative;
pub use icons::{Icon, IconPack, MAX_ICON_BYTES, PackIcon, validate_svg};
pub use look_pack::{FontFile, LAYOUT_VERSION, Layout, LookPack, OptIn};
pub use provenance::{Origin, OriginKind, Provenance, Segment, key_lines};
pub use schema::theme_schema;
pub use theme_type::ThemeType;
pub use tokens::{
    BackgroundMode, CanvasColors, ColorToken, DurationToken, LengthToken, ReaderTheme,
};

/// The largest theme file a look pack, or a NeeView theme's `BasedOn`, may
/// name.
pub const MAX_THEME_BYTES: u64 = 1024 * 1024;

/// A complete Kit theme set and its resolved variants in file order.
#[derive(Clone, Debug)]
pub struct ThemeSet {
    source: Value,
    variants: Vec<ReaderTheme>,
    provenance: Vec<Provenance>,
}

impl ThemeSet {
    /// Parse JSON or JSON5 and validate every variant before publishing any of them.
    /// A NeeView theme imports, if it needs no `BasedOn` file.
    pub fn load(bytes: &[u8]) -> Result<Self, String> {
        Self::load_from(bytes, |name| {
            Err(format!("{name} cannot be read beside a theme in memory"))
        })
    }

    /// Like [`Self::load`], importing a NeeView theme with `based_on` reading
    /// the theme file its `BasedOn` names.
    pub fn load_from(
        bytes: &[u8],
        based_on: impl FnMut(&str) -> Result<Vec<u8>, String>,
    ) -> Result<Self, String> {
        let (source, _) = lt_json::parse(bytes).map_err(|e| e.to_string())?;
        // The parser accepted the bytes as UTF-8 text.
        let text = std::str::from_utf8(bytes).map_err(|e| e.to_string())?;
        if neeview::is_neeview(&source) {
            let imported = neeview::import_parsed(&source, text, "NeeView theme", based_on)?;
            let mut set = Self::from_value(imported.document)?;
            for provenance in &mut set.provenance {
                provenance.relocate_palette(|name| imported.origins[name].clone());
            }
            return Ok(set);
        }
        Self::resolve(source, &key_lines(text))
    }

    /// Reads and validates the theme file at `path`. A NeeView theme whose
    /// `BasedOn` names another file reads it from the same folder, and from
    /// nowhere else.
    ///
    /// # Errors
    ///
    /// A file that cannot be read, is larger than [`MAX_THEME_BYTES`], or
    /// that is not a valid theme.
    pub fn read(path: &Path) -> Result<Self, String> {
        let bytes = files::read_limited(path, MAX_THEME_BYTES)?;
        let folder = path
            .parent()
            .filter(|folder| !folder.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        Self::load_from(&bytes, |name| files::read(folder, name, MAX_THEME_BYTES))
    }

    /// Validate a parsed theme set, such as an imported one. Its tokens have
    /// no source lines.
    pub fn from_value(source: Value) -> Result<Self, String> {
        Self::resolve(source, &resolve::Lines::new())
    }

    fn resolve(source: Value, lines: &resolve::Lines) -> Result<Self, String> {
        let root = source.as_object().ok_or("theme set must be an object")?;
        strings(root, &["name"], false)?;
        strings(root, &["author", "url"], true)?;
        let themes = root
            .get("themes")
            .and_then(Value::as_array)
            .filter(|themes| !themes.is_empty())
            .ok_or("themes must be a nonempty array")?;
        let (variants, provenance) = themes
            .iter()
            .enumerate()
            .map(|(index, item)| {
                let read = || {
                    let obj = item.as_object().ok_or("variant must be an object")?;
                    strings(obj, &["name"], false)?;
                    resolve::variant(obj, &resolve::Place { index, lines })
                };
                read().map_err(|error| format!("themes[{index}]: {error}"))
            })
            .collect::<Result<Vec<_>, _>>()?
            .into_iter()
            .unzip();
        Ok(Self {
            source,
            variants,
            provenance,
        })
    }

    /// Original data, including opaque extension properties and editable aliases.
    pub fn source(&self) -> &Value {
        &self.source
    }

    /// Variants correspond one-for-one with the source `themes` array.
    pub fn variants(&self) -> &[ReaderTheme] {
        &self.variants
    }

    /// Where each token of variant `index` came from.
    ///
    /// # Panics
    ///
    /// When there is no variant `index`.
    #[must_use]
    pub fn provenance(&self, index: usize) -> &Provenance {
        &self.provenance[index]
    }

    /// The index of the first variant in `mode`, `"light"` or `"dark"`. A
    /// variant without a mode is light, as in Kit.
    #[must_use]
    pub fn variant_for(&self, dark: bool) -> Option<usize> {
        self.variant_objects().position(|variant| {
            let mode = variant.get("mode").and_then(Value::as_str);
            (mode == Some("dark")) == dark
        })
    }

    /// The Kit `font.family` variant `index` names, if any.
    #[must_use]
    pub fn font_family(&self, index: usize) -> Option<&str> {
        self.variant_objects()
            .nth(index)?
            .get("font.family")
            .and_then(Value::as_str)
            .filter(|family| !family.trim().is_empty())
    }

    fn variant_objects(&self) -> impl Iterator<Item = &Map<String, Value>> {
        self.source["themes"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_object)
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
