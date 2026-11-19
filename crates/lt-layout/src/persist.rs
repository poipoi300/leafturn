//! The versioned TOML dump and load of a [`Layout`].
//!
//! A layout is validated before it is written and after it is read, so the
//! file on disk and the model in memory can never disagree about the
//! invariants. A file that fails is not repaired: [`load_or_preset`] returns
//! the preset together with the reason, and the caller keeps the broken file
//! as `.bak` (PLAN §8.2).

use serde::{Deserialize, Serialize};

use crate::window::{Layout, LayoutError, WindowLayout};

/// The layout file version this build reads and writes.
pub const SCHEMA: u32 = 1;

#[derive(Serialize)]
struct FileRef<'a> {
    schema: u32,
    windows: &'a [WindowLayout],
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    schema: u32,
    windows: Vec<WindowLayout>,
}

/// Why a layout could not be written.
#[derive(Debug, thiserror::Error)]
pub enum DumpError {
    /// The layout breaks an invariant, so writing it would corrupt the file.
    #[error("refusing to write an invalid layout: {0}")]
    Invalid(#[from] LayoutError),
    /// TOML serialisation failed.
    #[error("cannot serialise the layout: {0}")]
    Serialize(#[from] toml::ser::Error),
}

/// Why a layout could not be read.
#[derive(Debug, thiserror::Error)]
pub enum LoadError {
    /// The text is not valid TOML of the expected shape.
    #[error("cannot parse the layout: {0}")]
    Parse(#[from] toml::de::Error),
    /// The file was written by a different schema version.
    #[error("layout schema {found} is not supported; this build reads schema {SCHEMA}")]
    UnsupportedSchema {
        /// The version in the file.
        found: u32,
    },
    /// The file parsed but describes an impossible layout.
    #[error("the layout is invalid: {0}")]
    Invalid(#[from] LayoutError),
}

/// What [`load_or_preset`] decided.
#[derive(Debug)]
pub enum Loaded {
    /// The file was usable.
    Restored(Layout),
    /// The file was not usable; `preset` replaces it.
    Fallback {
        /// Why the file was rejected.
        reason: LoadError,
        /// The layout to use instead.
        preset: Layout,
    },
}

/// Serialise `layout` as TOML.
pub fn dump(layout: &Layout) -> Result<String, DumpError> {
    layout.validate()?;
    Ok(toml::to_string(&FileRef {
        schema: SCHEMA,
        windows: &layout.windows,
    })?)
}

/// Parse and validate a layout file.
pub fn load(text: &str) -> Result<Layout, LoadError> {
    let file: File = toml::from_str(text)?;
    if file.schema != SCHEMA {
        return Err(LoadError::UnsupportedSchema { found: file.schema });
    }
    let layout = Layout {
        windows: file.windows,
    };
    layout.validate()?;
    Ok(layout)
}

/// Read `text`, or fall back to the preset and say why.
pub fn load_or_preset(text: &str, preset: impl FnOnce() -> Layout) -> Loaded {
    match load(text) {
        Ok(layout) => Loaded::Restored(layout),
        Err(reason) => Loaded::Fallback {
            reason,
            preset: preset(),
        },
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::dock::{DockTree, PanelId};
    use crate::geometry::{Edge, Point, Rect, Size};
    use crate::monitors::{MonitorId, WindowPlacement, WindowState};
    use crate::reveal::{ConflictMode, RevealConfig, RevealMode};
    use crate::window::{
        Dock, DockSide, EdgeSetting, FloatingPanel, Home, Reader, Region, WindowContent, WindowId,
    };

    fn panel(text: &str) -> PanelId {
        PanelId::new(text).unwrap()
    }

    fn placement(x: f32) -> WindowPlacement {
        WindowPlacement {
            monitor: MonitorId::new("HEADLESS-1").unwrap(),
            bounds: Rect::new(Point::new(x, 20.0), Size::new(800.0, 600.0)),
            state: WindowState::Maximized,
        }
    }

    fn sample() -> Layout {
        let reveal = RevealConfig {
            hide_delay_secs: 0.5,
            conflict_top: ConflictMode::Deny,
            ..RevealConfig::default()
        };
        let reader = Reader {
            center: DockTree::tabs([panel("viewer")]),
            docks: BTreeMap::from([(
                DockSide::Left,
                Dock {
                    tree: DockTree::tabs([panel("bookshelf"), panel("page-list")]),
                    size: 240.0,
                    open: true,
                },
            )]),
            edges: BTreeMap::from([(
                Edge::Left,
                EdgeSetting {
                    mode: RevealMode::AutoHide,
                    reveal,
                },
            )]),
        };
        Layout {
            windows: vec![
                WindowLayout {
                    id: WindowId::new("main").unwrap(),
                    placement: placement(10.0),
                    content: WindowContent::Reader(reader),
                },
                WindowLayout {
                    id: WindowId::new("float-1").unwrap(),
                    placement: placement(900.0),
                    content: WindowContent::Panel(FloatingPanel {
                        panel: panel("info"),
                        home: Home {
                            window: WindowId::new("main").unwrap(),
                            region: Region::Bottom,
                        },
                    }),
                },
            ],
        }
    }

    #[test]
    fn dump_then_load_returns_the_same_layout() {
        let layout = sample();
        let text = dump(&layout).unwrap();
        assert!(text.starts_with("schema = 1\n"), "{text}");
        assert_eq!(load(&text).unwrap(), layout);
    }

    #[test]
    fn dump_is_deterministic() {
        assert_eq!(dump(&sample()).unwrap(), dump(&sample()).unwrap());
    }

    #[test]
    fn dump_refuses_an_invalid_layout() {
        let layout = Layout { windows: vec![] };
        let error = dump(&layout).unwrap_err();
        assert!(matches!(
            error,
            DumpError::Invalid(LayoutError::NoReaderWindow)
        ));
        assert!(error.to_string().contains("refusing"));
    }

    #[test]
    fn load_rejects_garbage_text() {
        let error = load("this is = = not toml").unwrap_err();
        assert!(matches!(error, LoadError::Parse(_)));
        assert!(error.to_string().contains("cannot parse"));
    }

    #[test]
    fn load_rejects_another_schema_version_by_number() {
        let text = dump(&sample())
            .unwrap()
            .replacen("schema = 1", "schema = 2", 1);
        let error = load(&text).unwrap_err();
        assert!(matches!(error, LoadError::UnsupportedSchema { found: 2 }));
        assert!(error.to_string().contains("schema 2"));
    }

    #[test]
    fn load_rejects_unknown_top_level_fields() {
        let text = format!("extra = 1\n{}", dump(&sample()).unwrap());
        assert!(matches!(load(&text), Err(LoadError::Parse(_))));
    }

    #[test]
    fn load_rejects_a_layout_that_parses_but_breaks_an_invariant() {
        let text = dump(&sample())
            .unwrap()
            .replace("size = 240.0", "size = -1.0");
        let error = load(&text).unwrap_err();
        assert!(matches!(
            error,
            LoadError::Invalid(LayoutError::BadDockSize(_))
        ));
    }

    #[test]
    fn load_rejects_a_bad_identifier_in_the_file() {
        let text = dump(&sample())
            .unwrap()
            .replace("\"bookshelf\"", "\"Book Shelf\"");
        assert!(matches!(load(&text), Err(LoadError::Parse(_))));
    }

    #[test]
    fn corrupt_text_falls_back_to_the_preset_and_names_the_reason() {
        let Loaded::Fallback { reason, preset } = load_or_preset("garbage {{", sample) else {
            panic!("expected a fallback");
        };
        assert!(matches!(reason, LoadError::Parse(_)));
        assert_eq!(preset, sample());
    }

    #[test]
    fn a_good_file_is_restored_without_consulting_the_preset() {
        let text = dump(&sample()).unwrap();
        let Loaded::Restored(layout) = load_or_preset(&text, || unreachable!("preset unused"))
        else {
            panic!("expected a restore");
        };
        assert_eq!(layout, sample());
    }

    #[test]
    fn a_missing_optional_table_loads_as_empty() {
        let text = "schema = 1\n\n[[windows]]\nid = \"main\"\n\n[windows.placement]\nmonitor = \"M\"\nstate = \"normal\"\n\n[windows.placement.bounds.origin]\nx = 0.0\ny = 0.0\n\n[windows.placement.bounds.size]\nwidth = 10.0\nheight = 10.0\n\n[windows.content]\nkind = \"reader\"\n\n[windows.content.center]\nkind = \"tabs\"\npanels = [\"viewer\"]\nactive = 0\n";
        let layout = load(text).unwrap();
        let WindowContent::Reader(reader) = &layout.windows[0].content else {
            panic!("expected a reader");
        };
        assert!(reader.docks.is_empty() && reader.edges.is_empty());
    }
}
