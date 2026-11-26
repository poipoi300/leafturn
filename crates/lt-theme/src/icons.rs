//! SVG icon packs: a look pack's `icons/` folder.
//!
//! The reader paints an icon as a mask in the colour of a theme token, so a
//! pack's icons follow every theme. An icon is `icons/<name>.svg`, or the
//! file an optional `icons/icons.json` names, which may also choose the token
//! that tints it. Anything missing or refused falls back to the bundled icon.

use std::{path::Path, sync::Arc};

use serde_json::Value;

use crate::{ColorToken, files};

/// The largest icon file a pack may hold.
pub const MAX_ICON_BYTES: u64 = 64 * 1024;
/// The largest `icons.json` a pack may hold.
const MAX_MANIFEST_BYTES: u64 = 64 * 1024;
/// The manifest's name inside `icons/`.
pub const MANIFEST: &str = "icons.json";

/// An icon the reader paints.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Icon {
    /// The theme toggle's System choice.
    System,
    /// The theme toggle's Light choice.
    Light,
    /// The theme toggle's Dark choice.
    Dark,
    /// The theme toggle's theme-file choice.
    File,
    /// The toolbar's Settings button.
    Settings,
    /// The loading placeholder.
    Loading,
}

impl Icon {
    /// Every icon, in the order a pack lists them.
    pub const ALL: [Self; 6] = [
        Self::System,
        Self::Light,
        Self::Dark,
        Self::File,
        Self::Settings,
        Self::Loading,
    ];

    /// The file stem and manifest key.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Light => "light",
            Self::Dark => "dark",
            Self::File => "file",
            Self::Settings => "settings",
            Self::Loading => "loading",
        }
    }

    /// The icon a manifest key names.
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|icon| icon.name() == name)
    }

    /// The token that tints the icon unless a manifest chooses another: the
    /// status text, so an icon reads wherever its label would.
    #[must_use]
    pub const fn tint(self) -> ColorToken {
        ColorToken::OsdForeground
    }
}

/// Why `bytes` cannot be an icon, or `Ok` when they can.
///
/// An icon is a self-contained SVG document of at most 64 KiB: no DTD or
/// entities, no script, foreign HTML or raster images, and no references
/// other than to fragments of itself.
///
/// # Errors
///
/// The first reason the document is refused.
pub fn validate_svg(bytes: &[u8]) -> Result<(), String> {
    if bytes.len() as u64 > MAX_ICON_BYTES {
        return Err(format!("is larger than {MAX_ICON_BYTES} bytes"));
    }
    let text = std::str::from_utf8(bytes).map_err(|_| "is not UTF-8 text".to_owned())?;
    let lower = text.to_ascii_lowercase();
    if !lower.contains("<svg") {
        return Err("is not an SVG document".into());
    }
    if lower.contains("<!doctype") || lower.contains("<!entity") {
        return Err("declares a DTD or entities".into());
    }
    for element in ["<script", "<foreignobject", "<image", "<iframe"] {
        if lower.contains(element) {
            return Err(format!("embeds a {} element", &element[1..]));
        }
    }
    if lower.contains("@import") {
        return Err("imports a style sheet".into());
    }
    for (needle, start) in [("href", '='), ("url(", '(')] {
        for (at, _) in lower.match_indices(needle) {
            let rest = &text[at + needle.len()..];
            let rest = if start == '=' {
                let Some(rest) = rest.trim_start().strip_prefix('=') else {
                    continue;
                };
                rest
            } else {
                rest
            };
            let target = rest
                .trim_start()
                .trim_start_matches(['"', '\''])
                .trim_start();
            if !target.starts_with('#') {
                let shown: String = target
                    .chars()
                    .take_while(|c| !matches!(c, '"' | '\'' | ')' | ' '))
                    .take(40)
                    .collect();
                return Err(format!(
                    "refers to {shown:?}; icons may refer only to themselves"
                ));
            }
        }
    }
    Ok(())
}

/// One icon a pack supplies.
#[derive(Clone, Debug, PartialEq)]
pub struct PackIcon {
    /// The validated SVG document.
    pub svg: Arc<[u8]>,
    /// The token that tints it.
    pub tint: ColorToken,
    /// Its path inside `icons/`.
    pub file: String,
}

/// The icons a look pack supplies, and what it got wrong.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct IconPack {
    icons: [Option<PackIcon>; Icon::ALL.len()],
    diagnostics: Vec<String>,
}

impl IconPack {
    /// Reads the icons in `root/folder`. Nothing here fails the pack: a
    /// missing or refused icon falls back and is reported.
    #[must_use]
    pub fn load(root: &Path, folder: &str) -> Self {
        let mut pack = Self::default();
        let manifest = format!("{folder}/{MANIFEST}");
        let chosen: Vec<(Icon, String, ColorToken)> =
            match files::read(root, &manifest, MAX_MANIFEST_BYTES) {
                Ok(bytes) => pack.manifest(&manifest, &bytes, folder),
                // Only a manifest that is not there at all, not even as a
                // dangling link, leaves the icons to their default names.
                Err(_) if std::fs::symlink_metadata(files::display(root, &manifest)).is_err() => {
                    Icon::ALL
                        .into_iter()
                        .map(|icon| (icon, format!("{folder}/{}.svg", icon.name()), icon.tint()))
                        .filter(|(_, path, _)| {
                            std::fs::symlink_metadata(files::display(root, path)).is_ok()
                        })
                        .collect()
                }
                Err(error) => {
                    pack.diagnostics.push(error);
                    Vec::new()
                }
            };
        for (icon, path, tint) in chosen {
            let loaded = files::read(root, &path, MAX_ICON_BYTES).and_then(|bytes| {
                validate_svg(&bytes).map_err(|reason| format!("{path}: {reason}"))?;
                Ok(bytes)
            });
            match loaded {
                Ok(bytes) => {
                    pack.icons[icon as usize] = Some(PackIcon {
                        svg: Arc::from(bytes),
                        tint,
                        file: path,
                    });
                }
                Err(error) => pack.diagnostics.push(error),
            }
        }
        pack
    }

    /// The icons a manifest chooses, reporting what it cannot use.
    fn manifest(
        &mut self,
        name: &str,
        bytes: &[u8],
        folder: &str,
    ) -> Vec<(Icon, String, ColorToken)> {
        let parsed = lt_json::parse(bytes).map_err(|error| error.to_string());
        let icons = match parsed.as_ref().map(|(document, _)| document.get("icons")) {
            Ok(Some(Value::Object(icons))) => icons,
            Ok(_) => {
                self.diagnostics
                    .push(format!("{name}: icons must be an object"));
                return Vec::new();
            }
            Err(error) => {
                self.diagnostics.push(format!("{name}: {error}"));
                return Vec::new();
            }
        };
        let mut chosen = Vec::new();
        for (key, value) in icons {
            let Some(icon) = Icon::from_name(key) else {
                self.diagnostics
                    .push(format!("{name}: {key} is not an icon the reader paints"));
                continue;
            };
            let (file, tint) = match value {
                Value::String(file) => (Some(file.as_str()), None),
                Value::Object(entry) => (
                    entry.get("file").and_then(Value::as_str),
                    entry
                        .get("tint")
                        .map(|tint| tint.as_str().unwrap_or_default()),
                ),
                _ => (None, None),
            };
            let Some(file) = file else {
                self.diagnostics.push(format!("{name}: {key} needs a file"));
                continue;
            };
            if let Some(reason) = files::unsafe_relative(file) {
                self.diagnostics
                    .push(format!("{name}: {key} file {file:?} {reason}"));
                continue;
            }
            let tint = match tint {
                None => icon.tint(),
                Some(tint) => ColorToken::from_key(tint).unwrap_or_else(|| {
                    self.diagnostics.push(format!(
                        "{name}: {key} tint {tint:?} is not a colour token; using {}",
                        icon.tint().key()
                    ));
                    icon.tint()
                }),
            };
            chosen.push((icon, format!("{folder}/{file}"), tint));
        }
        chosen
    }

    /// The pack's icon, if it supplies one.
    #[must_use]
    pub fn icon(&self, icon: Icon) -> Option<&PackIcon> {
        self.icons[icon as usize].as_ref()
    }

    /// The SVG to paint for `icon`: the pack's, or `bundled`.
    #[must_use]
    pub fn svg<'a>(&'a self, icon: Icon, bundled: &'a [u8]) -> &'a [u8] {
        self.icon(icon).map_or(bundled, |icon| &icon.svg)
    }

    /// The token that tints `icon`.
    #[must_use]
    pub fn tint(&self, icon: Icon) -> ColorToken {
        self.icon(icon).map_or(icon.tint(), |icon| icon.tint)
    }

    /// Icons the pack offered and the reader refused, and why.
    #[must_use]
    pub fn diagnostics(&self) -> &[String] {
        &self.diagnostics
    }

    /// Whether the pack supplies no icon.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.icons.iter().all(Option::is_none)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GOOD: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16">
<defs><linearGradient id="g"/></defs><use href="#g"/><path fill="url(#g)" d="M0 0h16v16z"/></svg>"##;

    #[test]
    fn icons_must_be_self_contained_svg() {
        assert_eq!(validate_svg(GOOD.as_bytes()), Ok(()));
        for (bad, reason) in [
            ("<html></html>", "not an SVG"),
            ("<!DOCTYPE svg><svg/>", "DTD"),
            ("<svg><!ENTITY x 'y'></svg>", "DTD"),
            ("<svg><script>alert(1)</script></svg>", "script"),
            ("<svg><foreignObject/></svg>", "foreignobject"),
            ("<svg><image href='#a'/></svg>", "image"),
            ("<svg><style>@import url(#x);</style></svg>", "imports"),
            (
                "<svg><use href='file:///etc/passwd'/></svg>",
                "file:///etc/passwd",
            ),
            ("<svg><use xlink:href = \"http://x\"/></svg>", "http://x"),
            (
                "<svg><path fill=\"url('icons.svg#a')\"/></svg>",
                "icons.svg#a",
            ),
        ] {
            let error = validate_svg(bad.as_bytes()).unwrap_err();
            assert!(error.contains(reason), "{bad}: {error}");
        }
        assert!(validate_svg(&[0xFF, 0xFE]).unwrap_err().contains("UTF-8"));
        let large = vec![b' '; usize::try_from(MAX_ICON_BYTES).unwrap() + 1];
        assert!(validate_svg(&large).unwrap_err().contains("larger"));
        // An attribute merely named like a reference is fine.
        assert_eq!(
            validate_svg(b"<svg data-href-ish=\"1\"><a href /></svg>"),
            Ok(())
        );
    }

    #[test]
    fn every_icon_has_a_stable_name_and_tint() {
        for icon in Icon::ALL {
            assert_eq!(Icon::from_name(icon.name()), Some(icon));
            assert_eq!(icon.tint(), ColorToken::OsdForeground);
        }
        assert_eq!(Icon::from_name("spinner"), None);
        let empty = IconPack::default();
        assert!(empty.is_empty());
        assert_eq!(empty.svg(Icon::Loading, b"bundled"), b"bundled");
        assert_eq!(empty.tint(Icon::Loading), ColorToken::OsdForeground);
        assert!(empty.diagnostics().is_empty());
    }
}
