//! Shareable look packs: a folder with a theme, icons and fonts, and
//! optionally a layout and a keymap.
//!
//! ```text
//! my-look/
//!   theme.json     a Kit theme set with Leafturn tokens, or a NeeView theme
//!   icons/         SVG icons, see `IconPack`
//!   fonts/         TrueType or OpenType files the theme's `font.family` names
//!   layout.toml    optional: which panels a book opens with
//!   keymap.toml    optional: shortcut changes, as the reader saves them
//! ```
//!
//! The theme, icons and fonts are the look. A layout or a keymap changes how
//! the reader behaves, so the pack only offers them: [`LookPack::layout`] and
//! [`LookPack::keymap`] return nothing unless the reader's own settings opted
//! in to each, and there is no other way to reach them.

use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use crate::{MAX_THEME_BYTES, ThemeSet, files, icons::IconPack};

/// The pack's theme file.
pub const THEME: &str = "theme.json";
/// The pack's icon folder.
pub const ICONS: &str = "icons";
/// The pack's font folder.
pub const FONTS: &str = "fonts";
/// The pack's optional layout.
pub const LAYOUT: &str = "layout.toml";
/// The pack's optional keymap.
pub const KEYMAP: &str = "keymap.toml";

const MAX_FONT_BYTES: u64 = 32 * 1024 * 1024;
const MAX_FONTS: usize = 16;
const MAX_TOML_BYTES: u64 = 64 * 1024;

/// Which of a pack's behaviour the reader's settings allow. Both start off.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct OptIn {
    /// `Look.ApplyLayout`: open books with the pack's layout.
    pub layout: bool,
    /// `Look.ApplyKeymap`: use the pack's shortcuts.
    pub keymap: bool,
}

/// A font file a pack supplies.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FontFile {
    /// Its name inside `fonts/`.
    pub name: String,
    /// Its bytes, which the reader registers with its text system.
    pub bytes: Arc<[u8]>,
}

/// Which panels a book opens with. `None` leaves a panel as the reader's
/// settings have it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Layout {
    /// The page list.
    pub page_list: Option<bool>,
    /// The page slider.
    pub page_slider: Option<bool>,
    /// The filmstrip.
    pub filmstrip: Option<bool>,
}

/// The layout file's version.
pub const LAYOUT_VERSION: i64 = 1;

impl Layout {
    /// Reads a `layout.toml`. Unknown keys are reported and skipped, so a
    /// pack written for a later reader still opens.
    ///
    /// # Errors
    ///
    /// Text that is not TOML, a missing or unsupported `schema_version`, or a
    /// panel that is not a boolean.
    pub fn parse(text: &str) -> Result<(Self, Vec<String>), String> {
        let document: toml::Table = text
            .parse()
            .map_err(|error: toml::de::Error| error.message().to_owned())?;
        if document
            .get("schema_version")
            .and_then(toml::Value::as_integer)
            != Some(LAYOUT_VERSION)
        {
            return Err(format!("schema_version must be {LAYOUT_VERSION}"));
        }
        let mut layout = Self::default();
        let mut skipped = Vec::new();
        for (key, value) in &document {
            match (key.as_str(), value) {
                ("schema_version", _) => {}
                ("panels", toml::Value::Table(panels)) => {
                    for (panel, shown) in panels {
                        let slot = match panel.as_str() {
                            "page_list" => &mut layout.page_list,
                            "page_slider" => &mut layout.page_slider,
                            "filmstrip" => &mut layout.filmstrip,
                            _ => {
                                skipped.push(format!("panels.{panel} is not a panel"));
                                continue;
                            }
                        };
                        *slot = Some(
                            shown
                                .as_bool()
                                .ok_or_else(|| format!("panels.{panel} must be true or false"))?,
                        );
                    }
                }
                ("panels", _) => return Err("panels must be a table".into()),
                (other, _) => skipped.push(format!("{other} is not a layout key")),
            }
        }
        Ok((layout, skipped))
    }
}

/// A look pack, read and validated.
#[derive(Clone, Debug)]
pub struct LookPack {
    root: PathBuf,
    theme: ThemeSet,
    icons: IconPack,
    fonts: Vec<FontFile>,
    layout: Option<Layout>,
    keymap: Option<String>,
    diagnostics: Vec<String>,
}

impl LookPack {
    /// Reads the pack in folder `root`.
    ///
    /// # Errors
    ///
    /// A folder that is not there, or a theme that is missing, unsafe or
    /// invalid. Problems with icons, fonts, the layout or the keymap are
    /// reported in [`Self::diagnostics`] and leave that part out.
    pub fn open(root: &Path) -> Result<Self, String> {
        if !root.is_dir() {
            return Err(format!("{}: not a look pack folder", root.display()));
        }
        let fail = |error: String| format!("{}: {error}", root.display());
        let bytes = files::read(root, THEME, MAX_THEME_BYTES).map_err(fail)?;
        let theme = ThemeSet::load_from(&bytes, |name| files::read(root, name, MAX_THEME_BYTES))
            .map_err(|error| fail(format!("{THEME}: {error}")))?;
        let icons = IconPack::load(root, ICONS);
        let mut diagnostics = icons.diagnostics().to_vec();
        let fonts = fonts(root, &mut diagnostics);
        let layout =
            optional(root, LAYOUT, &mut diagnostics).and_then(|text| match Layout::parse(&text) {
                Ok((layout, skipped)) => {
                    diagnostics.extend(skipped.into_iter().map(|why| format!("{LAYOUT}: {why}")));
                    Some(layout)
                }
                Err(error) => {
                    diagnostics.push(format!("{LAYOUT}: {error}"));
                    None
                }
            });
        let keymap = optional(root, KEYMAP, &mut diagnostics).and_then(|text| {
            match text.parse::<toml::Table>() {
                Ok(_) => Some(text),
                Err(error) => {
                    diagnostics.push(format!("{KEYMAP}: {}", error.message()));
                    None
                }
            }
        });
        Ok(Self {
            root: root.to_path_buf(),
            theme,
            icons,
            fonts,
            layout,
            keymap,
            diagnostics,
        })
    }

    /// The pack's folder.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The pack's name: its theme set's, or its folder's.
    #[must_use]
    pub fn name(&self) -> String {
        self.theme
            .source()
            .get("name")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned)
            .unwrap_or_else(|| {
                self.root
                    .file_name()
                    .map_or_else(String::new, |name| name.to_string_lossy().into_owned())
            })
    }

    /// The pack's theme.
    #[must_use]
    pub fn theme(&self) -> &ThemeSet {
        &self.theme
    }

    /// Where the theme was read from, for diagnostics and the inspector.
    #[must_use]
    pub fn theme_path(&self) -> PathBuf {
        self.root.join(THEME)
    }

    /// The pack's icons.
    #[must_use]
    pub fn icons(&self) -> &IconPack {
        &self.icons
    }

    /// The pack's fonts, by name.
    #[must_use]
    pub fn fonts(&self) -> &[FontFile] {
        &self.fonts
    }

    /// Whether the pack has a valid layout to offer.
    #[must_use]
    pub fn offers_layout(&self) -> bool {
        self.layout.is_some()
    }

    /// Whether the pack has a keymap to offer.
    #[must_use]
    pub fn offers_keymap(&self) -> bool {
        self.keymap.is_some()
    }

    /// The pack's layout, only when the settings opted in to it.
    #[must_use]
    pub fn layout(&self, opt_in: OptIn) -> Option<&Layout> {
        self.layout.as_ref().filter(|_| opt_in.layout)
    }

    /// The pack's `keymap.toml` text, only when the settings opted in to it.
    #[must_use]
    pub fn keymap(&self, opt_in: OptIn) -> Option<&str> {
        self.keymap.as_deref().filter(|_| opt_in.keymap)
    }

    /// What the pack got wrong and the reader left out.
    #[must_use]
    pub fn diagnostics(&self) -> &[String] {
        &self.diagnostics
    }
}

/// An optional text file, if present and readable.
fn optional(root: &Path, name: &str, diagnostics: &mut Vec<String>) -> Option<String> {
    if std::fs::symlink_metadata(root.join(name)).is_err() {
        return None;
    }
    match files::read(root, name, MAX_TOML_BYTES).and_then(|bytes| {
        String::from_utf8(bytes).map_err(|_| format!("{name}: is not UTF-8 text"))
    }) {
        Ok(text) => Some(text),
        Err(error) => {
            diagnostics.push(error);
            None
        }
    }
}

/// Whether `bytes` start like a font file the text system can register.
fn font_magic(bytes: &[u8]) -> bool {
    matches!(
        bytes.get(..4),
        Some([0, 1, 0, 0] | b"OTTO" | b"true" | b"ttcf")
    )
}

fn fonts(root: &Path, diagnostics: &mut Vec<String>) -> Vec<FontFile> {
    let (names, skipped) = files::list(root, FONTS);
    diagnostics.extend(skipped);
    let mut fonts = Vec::new();
    for name in names {
        let path = format!("{FONTS}/{name}");
        let extension = Path::new(&name)
            .extension()
            .map(|extension| extension.to_string_lossy().to_ascii_lowercase());
        if !matches!(extension.as_deref(), Some("ttf" | "otf" | "ttc")) {
            diagnostics.push(format!("{path}: not a .ttf, .otf or .ttc font"));
            continue;
        }
        if fonts.len() == MAX_FONTS {
            diagnostics.push(format!(
                "{path}: a look pack holds at most {MAX_FONTS} fonts"
            ));
            continue;
        }
        match files::read(root, &path, MAX_FONT_BYTES) {
            Ok(bytes) if font_magic(&bytes) => fonts.push(FontFile {
                name,
                bytes: Arc::from(bytes),
            }),
            Ok(_) => diagnostics.push(format!("{path}: not a TrueType or OpenType font")),
            Err(error) => diagnostics.push(error),
        }
    }
    fonts
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layouts_read_known_panels_and_skip_unknown_keys() {
        let (layout, skipped) = Layout::parse(
            "schema_version = 1\nfuture = 2\n[panels]\npage_list = true\nfilmstrip = false\ndock = true\n",
        )
        .unwrap();
        assert_eq!(
            layout,
            Layout {
                page_list: Some(true),
                page_slider: None,
                filmstrip: Some(false),
            }
        );
        assert_eq!(
            skipped,
            ["future is not a layout key", "panels.dock is not a panel"]
        );
        let (slider, _) =
            Layout::parse("schema_version = 1\n[panels]\npage_slider = false").unwrap();
        assert_eq!(slider.page_slider, Some(false));
        for (bad, reason) in [
            ("schema_version = 2", "schema_version"),
            ("[panels]\npage_list = true", "schema_version"),
            ("schema_version = 1\npanels = 3", "panels must be a table"),
            (
                "schema_version = 1\n[panels]\npage_list = 'yes'",
                "true or false",
            ),
            ("schema_version = = 1", ""),
        ] {
            let error = Layout::parse(bad).unwrap_err();
            assert!(error.contains(reason), "{bad}: {error}");
        }
    }

    #[test]
    fn fonts_are_recognised_by_their_magic() {
        assert!(font_magic(&[0, 1, 0, 0, 9]));
        assert!(font_magic(b"OTTO...."));
        assert!(font_magic(b"true"));
        assert!(font_magic(b"ttcf"));
        assert!(!font_magic(b"wOFF"));
        assert!(!font_magic(b"ab"));
    }
}
