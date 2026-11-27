//! `plugins.toml`, the plugin manager's own file: approvals, disabled
//! built-ins, pinned keys, the index fetch policy, "Open with" choices and
//! plugin setting values.
//!
//! The application writes it; a file that does not read is never
//! overwritten, and nothing it says is trusted beyond what it records about
//! the user's own choices.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::PayloadHash;
use super::capability::{Grant, media_name, parse_request};
use super::index::FetchPolicy;
use super::manifest::{PluginKind, valid_extension, valid_id};
use super::settings::SettingValue;
use super::trust::TrustLevel;

/// The state schema this host reads and writes.
pub const STATE_SCHEMA: u32 = 1;

/// The exact payload and grant the user accepted for one provider ID.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Approval {
    /// How the payload executes.
    pub kind: PluginKind,
    /// The approved payload's SHA-256.
    pub hash: PayloadHash,
    /// What it may do.
    pub grant: Grant,
    /// Its trust level when approved.
    pub trust: TrustLevel,
    /// Whether it runs; a disabled approval is kept so that re-enabling the
    /// same payload needs no second review.
    pub enabled: bool,
}

/// The user's "Open with" choices, by provider ID.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OpenWith {
    /// Extension (lower case, no dot) to provider.
    pub extensions: BTreeMap<String, String>,
    /// Book key, as the application names books, to provider.
    pub books: BTreeMap<String, String>,
}

/// Everything `plugins.toml` records.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PluginState {
    /// Approvals by provider ID.
    pub approvals: BTreeMap<String, Approval>,
    /// Built-in providers the user turned off.
    pub disabled_builtins: BTreeSet<String>,
    /// Keys the user pinned, as (name, base64 line).
    pub pinned_keys: Vec<(String, String)>,
    /// When the index is fetched.
    pub fetch: FetchPolicy,
    /// The serial of the newest index accepted, against rollback.
    pub last_serial: Option<u64>,
    /// When the index was last fetched, in seconds since the Unix epoch.
    pub last_fetch: Option<u64>,
    /// "Open with" choices.
    pub open_with: OpenWith,
    /// Setting values by provider ID, then key.
    pub settings: BTreeMap<String, BTreeMap<String, SettingValue>>,
}

/// Why the state file could not be read or written.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum StateError {
    /// Reading failed.
    #[error("{path}: {message}")]
    Read {
        /// The file.
        path: PathBuf,
        /// What failed.
        message: String,
    },
    /// The file does not follow the schema.
    #[error("{path}: {message}")]
    Invalid {
        /// The file.
        path: PathBuf,
        /// What is wrong.
        message: String,
    },
    /// Writing failed; the previous file is unchanged.
    #[error("{path}: could not save: {message}")]
    Write {
        /// The file.
        path: PathBuf,
        /// What failed.
        message: String,
    },
}

#[derive(Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
struct RawState {
    schema: u32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    disabled_builtins: Vec<String>,
    #[serde(default, skip_serializing_if = "RawIndexState::is_empty")]
    index: RawIndexState,
    #[serde(default, skip_serializing_if = "RawOpenWith::is_empty")]
    open_with: RawOpenWith,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    approval: Vec<RawApproval>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    trusted_key: Vec<RawKey>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    settings: BTreeMap<String, toml::Table>,
}

#[derive(Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
struct RawIndexState {
    #[serde(skip_serializing_if = "Option::is_none")]
    interval_days: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    last_serial: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    last_fetch: Option<u64>,
}

impl RawIndexState {
    const fn is_empty(&self) -> bool {
        self.interval_days.is_none() && self.last_serial.is_none() && self.last_fetch.is_none()
    }
}

#[derive(Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct RawOpenWith {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    extensions: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    books: BTreeMap<String, String>,
}

impl RawOpenWith {
    fn is_empty(&self) -> bool {
        self.extensions.is_empty() && self.books.is_empty()
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
struct RawApproval {
    id: String,
    kind: PluginKind,
    trust: String,
    sha256: String,
    enabled: bool,
    media: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    capabilities: Vec<String>,
    memory_mib: u32,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct RawKey {
    name: String,
    key: String,
}

impl PluginState {
    /// Reads `path`; a missing file is the empty state.
    ///
    /// # Errors
    ///
    /// [`StateError::Read`] or [`StateError::Invalid`].
    pub fn load(path: &Path) -> Result<Self, StateError> {
        let text = match fs::read_to_string(path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Self::default());
            }
            Err(error) => {
                return Err(StateError::Read {
                    path: path.to_owned(),
                    message: error.to_string(),
                });
            }
        };
        Self::parse(&text).map_err(|message| StateError::Invalid {
            path: path.to_owned(),
            message,
        })
    }

    fn parse(text: &str) -> Result<Self, String> {
        let raw: RawState = toml::from_str(text).map_err(|error| error.to_string())?;
        if raw.schema != STATE_SCHEMA {
            return Err(format!(
                "schema {} is not supported; this host reads schema {STATE_SCHEMA}",
                raw.schema
            ));
        }
        let mut state = Self {
            fetch: match raw.index.interval_days {
                Some(days) => FetchPolicy::interval(days)
                    .ok_or_else(|| format!("index.interval-days {days} is outside 1..=90"))?,
                None => FetchPolicy::Manual,
            },
            last_serial: raw.index.last_serial,
            last_fetch: raw.index.last_fetch,
            ..Self::default()
        };
        for id in raw.disabled_builtins {
            check_id(&id)?;
            state.disabled_builtins.insert(id);
        }
        for approval in raw.approval {
            check_id(&approval.id)?;
            let problem = |what: &str| format!("approval {}: {what}", approval.id);
            let trust = TrustLevel::parse(&approval.trust)
                .filter(|trust| *trust != TrustLevel::Builtin)
                .ok_or_else(|| problem("trust must be signed, user-wasm or user-native"))?;
            if trust != TrustLevel::Signed && trust != TrustLevel::unsigned(approval.kind) {
                return Err(problem(&format!(
                    "trust {} does not fit a {} plugin",
                    trust.name(),
                    approval.kind.name()
                )));
            }
            let hash = PayloadHash::parse(&approval.sha256)
                .ok_or_else(|| problem("sha256 must be 64 hexadecimal digits"))?;
            let grant = parse_request(
                approval.kind,
                &approval.media,
                &approval.capabilities,
                Some(approval.memory_mib),
            )
            .map_err(|error| problem(&error.to_string()))?;
            let entry = Approval {
                kind: approval.kind,
                hash,
                grant,
                trust,
                enabled: approval.enabled,
            };
            if state.approvals.insert(approval.id.clone(), entry).is_some() {
                return Err(problem("is recorded twice"));
            }
        }
        state.pinned_keys = raw
            .trusted_key
            .into_iter()
            .map(|key| (key.name, key.key))
            .collect();
        for (extension, id) in &raw.open_with.extensions {
            if !valid_extension(extension) {
                return Err(format!(
                    "open-with.extensions: `{extension}` is not a lower-case extension"
                ));
            }
            check_id(id)?;
        }
        for (book, id) in &raw.open_with.books {
            if book.is_empty() {
                return Err("open-with.books: a book key is empty".into());
            }
            check_id(id)?;
        }
        state.open_with = OpenWith {
            extensions: raw.open_with.extensions,
            books: raw.open_with.books,
        };
        for (id, table) in raw.settings {
            check_id(&id)?;
            let values = table
                .iter()
                .map(|(key, value)| {
                    SettingValue::from_toml(value)
                        .map(|value| (key.clone(), value))
                        .ok_or_else(|| format!("settings.\"{id}\".{key} is not a setting value"))
                })
                .collect::<Result<_, _>>()?;
            state.settings.insert(id, values);
        }
        Ok(state)
    }

    fn render(&self) -> String {
        let raw = RawState {
            schema: STATE_SCHEMA,
            disabled_builtins: self.disabled_builtins.iter().cloned().collect(),
            index: RawIndexState {
                interval_days: match self.fetch {
                    FetchPolicy::Manual => None,
                    FetchPolicy::Interval { days } => Some(days),
                },
                last_serial: self.last_serial,
                last_fetch: self.last_fetch,
            },
            open_with: RawOpenWith {
                extensions: self.open_with.extensions.clone(),
                books: self.open_with.books.clone(),
            },
            approval: self
                .approvals
                .iter()
                .map(|(id, approval)| RawApproval {
                    id: id.clone(),
                    kind: approval.kind,
                    trust: approval.trust.name().to_owned(),
                    sha256: approval.hash.to_string(),
                    enabled: approval.enabled,
                    media: approval
                        .grant
                        .media()
                        .iter()
                        .map(|class| media_name(*class).to_owned())
                        .collect(),
                    capabilities: approval
                        .grant
                        .capabilities()
                        .iter()
                        .map(|capability| capability.name().to_owned())
                        .collect(),
                    memory_mib: approval.grant.memory_mib(),
                })
                .collect(),
            trusted_key: self
                .pinned_keys
                .iter()
                .map(|(name, key)| RawKey {
                    name: name.clone(),
                    key: key.clone(),
                })
                .collect(),
            settings: self
                .settings
                .iter()
                .filter(|(_, values)| !values.is_empty())
                .map(|(id, values)| {
                    let table = values
                        .iter()
                        .map(|(key, value)| (key.clone(), value.to_toml()))
                        .collect();
                    (id.clone(), table)
                })
                .collect(),
        };
        toml::to_string(&raw).expect("the state holds only TOML-representable values")
    }

    /// Writes the state to `path` whole: a sibling file is written, synced
    /// and renamed over the old one.
    ///
    /// # Errors
    ///
    /// [`StateError::Write`]; the previous file is left as it was.
    pub fn save(&self, path: &Path) -> Result<(), StateError> {
        let failed = |error: std::io::Error| StateError::Write {
            path: path.to_owned(),
            message: error.to_string(),
        };
        let parent = path.parent().unwrap_or(Path::new("."));
        fs::create_dir_all(parent).map_err(failed)?;
        let durable = super::Durable::open(parent).map_err(failed)?;
        let name = path
            .file_name()
            .map_or_else(|| "plugins.toml".into(), |name| name.to_string_lossy());
        let (partial, mut file) = super::create_partial(parent, &name, 0o600).map_err(failed)?;
        let written = (|| {
            file.write_all(self.render().as_bytes())?;
            file.sync_all()?;
            fs::rename(&partial, path)
        })();
        if written.is_err() {
            let _ = fs::remove_file(&partial);
        } else {
            durable.sync();
        }
        written.map_err(failed)
    }
}

fn check_id(id: &str) -> Result<(), String> {
    if valid_id(id) {
        Ok(())
    } else {
        Err(format!("`{id}` is not a provider ID"))
    }
}

#[cfg(test)]
mod tests {
    use lt_format_api::MediaClass;

    use super::*;
    use crate::plugins::capability::Capability;

    fn sample() -> PluginState {
        let mut state = PluginState {
            fetch: FetchPolicy::Interval { days: 7 },
            last_serial: Some(12),
            last_fetch: Some(1_764_115_200),
            ..PluginState::default()
        };
        state.approvals.insert(
            "org.example.netpbm".into(),
            Approval {
                kind: PluginKind::Wasm,
                hash: PayloadHash::of(b"netpbm"),
                grant: Grant::new([MediaClass::Still], [Capability::Clock], 512),
                trust: TrustLevel::UserWasm,
                enabled: true,
            },
        );
        state.approvals.insert(
            "org.example.worker".into(),
            Approval {
                kind: PluginKind::Native,
                hash: PayloadHash::of(b"worker"),
                grant: Grant::new([MediaClass::Document], [Capability::Fd], 1024),
                trust: TrustLevel::Signed,
                enabled: false,
            },
        );
        state.disabled_builtins.insert("org.leafturn.png".into());
        state.pinned_keys.push((
            "Example Co".into(),
            "RWQf6LRCGA9i53mlYecO4IzT51TGPpvWucNSCh1CBM0QTaLn73Y7GFO3".into(),
        ));
        state
            .open_with
            .extensions
            .insert("ppm".into(), "org.example.netpbm".into());
        state
            .open_with
            .books
            .insert("/books/scan.cbz".into(), "org.example.netpbm".into());
        state.settings.insert(
            "org.example.netpbm".into(),
            BTreeMap::from([
                ("gamma".to_owned(), SettingValue::Float(1.5)),
                ("mode".to_owned(), SettingValue::Text("fast".into())),
            ]),
        );
        state
            .settings
            .insert("org.example.worker".into(), BTreeMap::new());
        state
    }

    #[test]
    fn the_state_survives_a_save_and_load() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config/plugins.toml");
        assert_eq!(PluginState::load(&path), Ok(PluginState::default()));
        let mut state = sample();
        state.save(&path).unwrap();
        let loaded = PluginState::load(&path).unwrap();
        state.settings.remove("org.example.worker");
        assert_eq!(loaded, state, "{}", fs::read_to_string(&path).unwrap());
        assert_eq!(fs::read_dir(dir.path().join("config")).unwrap().count(), 1);
    }

    #[test]
    fn the_empty_state_is_one_line() {
        assert_eq!(PluginState::default().render(), "schema = 1\n");
    }

    #[test]
    fn a_file_that_breaks_the_schema_is_refused_with_its_path() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("plugins.toml");
        let valid = sample().render();
        let approval = "sha256 = \"";
        let cases = [
            ("schema = 2\n".to_owned(), "schema 2 is not supported"),
            (
                "schema = 1\nextra = 1\n".to_owned(),
                "unknown field `extra`",
            ),
            (
                valid.replace("interval-days = 7", "interval-days = 0"),
                "index.interval-days 0",
            ),
            (
                valid.replace("trust = \"user-wasm\"", "trust = \"builtin\""),
                "approval org.example.netpbm: trust must be",
            ),
            (
                valid.replace("trust = \"user-wasm\"", "trust = \"user-native\""),
                "trust user-native does not fit a wasm plugin",
            ),
            (
                "schema = 1\n[open-with.books]\n\"\" = \"org.example.a\"\n".to_owned(),
                "open-with.books: a book key is empty",
            ),
            (
                valid.replacen(approval, "sha256 = \"x", 1),
                "sha256 must be 64 hexadecimal digits",
            ),
            (
                valid.replace("capabilities = [\"clock\"]", "capabilities = [\"net\"]"),
                "capability `net` is reserved",
            ),
            (
                format!(
                    "{valid}\n[[approval]]\nid = \"org.example.netpbm\"\nkind = \"wasm\"\ntrust = \"signed\"\nsha256 = \"{}\"\nenabled = true\nmedia = [\"still\"]\nmemory-mib = 1\n",
                    PayloadHash::of(b"x")
                ),
                "is recorded twice",
            ),
            (
                "schema = 1\ndisabled-builtins = [\"PNG\"]\n".to_owned(),
                "`PNG` is not a provider ID",
            ),
            (
                "schema = 1\n[open-with.extensions]\n\".png\" = \"org.example.a\"\n".to_owned(),
                "`.png` is not a lower-case extension",
            ),
            (
                "schema = 1\n[open-with.extensions]\npng = \"nope\"\n".to_owned(),
                "`nope` is not a provider ID",
            ),
            (
                "schema = 1\n[open-with.books]\n\"/b.cbz\" = \"nope\"\n".to_owned(),
                "`nope` is not a provider ID",
            ),
            (
                "schema = 1\n[settings.\"org.example.a\"]\nlist = [1]\n".to_owned(),
                "settings.\"org.example.a\".list is not a setting value",
            ),
            (
                "schema = 1\n[settings.\"bad id\"]\nx = 1\n".to_owned(),
                "`bad id` is not a provider ID",
            ),
        ];
        for (text, expected) in cases {
            fs::write(&path, &text).unwrap();
            let error = PluginState::load(&path).unwrap_err();
            let StateError::Invalid {
                path: reported,
                message,
            } = &error
            else {
                panic!("{error:?}");
            };
            assert_eq!(reported, &path);
            assert!(
                message.contains(expected),
                "{expected:?} not in {message:?}"
            );
            assert!(error.to_string().starts_with(&path.display().to_string()));
        }
        assert!(matches!(
            PluginState::load(dir.path()),
            Err(StateError::Read { .. })
        ));
    }

    #[cfg(unix)]
    #[test]
    fn the_state_file_is_private_to_the_user() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("plugins.toml");
        sample().save(&path).unwrap();
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    #[test]
    fn a_failed_save_leaves_the_old_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("plugins.toml");
        PluginState::default().save(&path).unwrap();
        fs::create_dir(dir.path().join("blocked.toml")).unwrap();
        fs::write(dir.path().join("blocked.toml/x"), "").unwrap();
        let error = sample().save(&dir.path().join("blocked.toml")).unwrap_err();
        assert!(matches!(error, StateError::Write { .. }), "{error:?}");
        assert!(error.to_string().contains("could not save"));
        assert_eq!(
            fs::read_dir(dir.path()).unwrap().count(),
            2,
            "no partial left"
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), "schema = 1\n");
    }
}
