//! `leafturn-plugin.toml`: who a plugin is, what it runs and what it asks
//! for. Parsing is pure; it reads no other file.

use std::path::{Component, Path};

use lt_format_api::{API_VERSION, ApiVersion};
use serde::{Deserialize, Serialize};

use super::PayloadHash;
use super::capability::{CapabilityError, Grant, parse_request};
use super::settings::{RawSetting, SettingsError, SettingsSchema};

/// The manifest's file name inside a plugin directory.
pub const MANIFEST_FILE: &str = "leafturn-plugin.toml";
/// The license every plugin ships beside its manifest.
pub const LICENSE_FILE: &str = "LICENSE";
/// A minisign signature of the manifest's exact bytes.
pub const SIGNATURE_FILE: &str = "leafturn-plugin.toml.minisig";
/// The manifest schema this host reads.
pub const MANIFEST_SCHEMA: u32 = 1;

const MAX_ID: usize = 128;
const MAX_NAME: usize = 64;
const MAX_VERSION: usize = 32;
const MAX_LICENSE: usize = 128;
const MAX_DESCRIPTION: usize = 1024;
const MAX_AUTHORS: usize = 16;
const MAX_AUTHOR: usize = 128;
const MAX_HOMEPAGE: usize = 256;
const MAX_EXTENSIONS: usize = 64;
const MAX_EXTENSION: usize = 16;
const MAX_PAYLOAD_NAME: usize = 255;

/// How a plugin's payload executes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum PluginKind {
    /// An `lt:format` Wasm component, run by the host's Wasmtime.
    Wasm,
    /// A native worker executable speaking the `lt:format` wire protocol.
    Native,
}

impl PluginKind {
    /// The manifest spelling.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Wasm => "wasm",
            Self::Native => "native",
        }
    }
}

/// A parsed, checked manifest.
#[derive(Clone, Debug, PartialEq)]
pub struct Manifest {
    /// Reverse-DNS provider ID, which the loaded provider must report.
    pub id: String,
    /// What the plugin manager calls it.
    pub name: String,
    /// The plugin's own version label.
    pub version: String,
    /// The `lt:format` version the payload was built against.
    pub api: ApiVersion,
    /// How the payload executes.
    pub kind: PluginKind,
    /// The payload's file name inside the plugin directory.
    pub payload: String,
    /// The payload hash the author pinned; a signed manifest must pin it.
    pub sha256: Option<PayloadHash>,
    /// The SPDX license expression shown beside the `LICENSE` file.
    pub license: String,
    /// A longer description; empty when absent.
    pub description: String,
    /// Who wrote it.
    pub authors: Vec<String>,
    /// Where it comes from, shown as text.
    pub homepage: Option<String>,
    /// Lower-case extensions without the dot: which files in folders and
    /// archives become pages. They never decide which provider opens a file.
    pub extensions: Vec<String>,
    /// The media classes, capabilities and memory it asks for.
    pub requested: Grant,
    /// Its flat settings.
    pub settings: SettingsSchema,
}

/// A manifest that does not follow RFC 176.
#[derive(Clone, Debug, PartialEq, thiserror::Error)]
pub enum ManifestError {
    /// Not TOML, or not the manifest's tables and fields.
    #[error("{0}")]
    Syntax(String),
    /// A schema this host does not read.
    #[error("schema {0} is not supported; this host reads schema {MANIFEST_SCHEMA}")]
    Schema(u32),
    /// A field whose value breaks its rule.
    #[error("{field}: {problem}")]
    Field {
        /// The field, as `table.key`.
        field: &'static str,
        /// What is wrong.
        problem: String,
    },
    /// A payload built against an API this host cannot load.
    #[error("plugin.api {major}.{minor} does not load on host API {}.{}", API_VERSION.major, API_VERSION.minor)]
    IncompatibleApi {
        /// The manifest's major.
        major: u32,
        /// The manifest's minor.
        minor: u32,
    },
    /// The capability request breaks the rules.
    #[error(transparent)]
    Capability(#[from] CapabilityError),
    /// The settings schema breaks the rules.
    #[error(transparent)]
    Settings(#[from] SettingsError),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawManifest {
    schema: u32,
    plugin: RawPlugin,
    provides: RawProvides,
    #[serde(default)]
    capabilities: RawCapabilities,
    #[serde(default)]
    settings: Vec<RawSetting>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawPlugin {
    id: String,
    name: String,
    version: String,
    api: String,
    kind: PluginKind,
    payload: String,
    sha256: Option<String>,
    license: String,
    description: Option<String>,
    #[serde(default)]
    authors: Vec<String>,
    homepage: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawProvides {
    media: Vec<String>,
    #[serde(default)]
    extensions: Vec<String>,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
struct RawCapabilities {
    #[serde(default)]
    request: Vec<String>,
    memory_mib: Option<u32>,
}

fn field(field: &'static str, problem: impl Into<String>) -> ManifestError {
    ManifestError::Field {
        field,
        problem: problem.into(),
    }
}

/// Checks text shown to the user: one non-blank line of at most `max`
/// characters.
pub(crate) fn text(name: &'static str, value: &str, max: usize) -> Result<String, ManifestError> {
    let length = value.chars().count();
    if value.trim().is_empty() || length > max || value.chars().any(char::is_control) {
        return Err(field(
            name,
            format!("must be 1-{max} characters on one line"),
        ));
    }
    Ok(value.to_owned())
}

/// Whether `id` is a reverse-DNS name: two or more dot-separated labels of
/// lower-case letters, digits and inner hyphens.
pub(crate) fn valid_id(id: &str) -> bool {
    let label = |label: &str| {
        !label.is_empty()
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
    };
    id.len() <= MAX_ID && id.split('.').count() >= 2 && id.split('.').all(label)
}

/// Whether `version` is a version label: letters, digits, dots, pluses and
/// hyphens.
pub(crate) fn valid_version(version: &str) -> bool {
    (1..=MAX_VERSION).contains(&version.len())
        && version
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b".+-".contains(&byte))
}

/// Whether `extension` is a lower-case extension without its dot.
pub(crate) fn valid_extension(extension: &str) -> bool {
    (1..=MAX_EXTENSION).contains(&extension.len())
        && extension
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
}

/// Whether `name` is one plain file name that stays inside the plugin
/// directory on every platform.
pub(crate) fn valid_payload_name(name: &str) -> bool {
    let mut components = Path::new(name).components();
    let single = matches!(
        (components.next(), components.next()),
        (Some(Component::Normal(_)), None)
    );
    single
        && name.len() <= MAX_PAYLOAD_NAME
        && !name.contains(['/', '\\', ':'])
        && !name.chars().any(char::is_control)
        && ![MANIFEST_FILE, LICENSE_FILE, SIGNATURE_FILE].contains(&name)
}

pub(crate) fn parse_api(api: &str) -> Option<ApiVersion> {
    let (major, minor) = api.split_once('.')?;
    let number = |part: &str| {
        (!part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
            .then(|| part.parse().ok())
            .flatten()
    };
    Some(ApiVersion {
        major: number(major)?,
        minor: number(minor)?,
    })
}

impl Manifest {
    /// Parses and checks a manifest's text.
    ///
    /// # Errors
    ///
    /// The first rule the manifest breaks.
    pub fn parse(source: &str) -> Result<Self, ManifestError> {
        let raw: RawManifest =
            toml::from_str(source).map_err(|error| ManifestError::Syntax(error.to_string()))?;
        if raw.schema != MANIFEST_SCHEMA {
            return Err(ManifestError::Schema(raw.schema));
        }
        let plugin = raw.plugin;
        if !valid_id(&plugin.id) {
            return Err(field(
                "plugin.id",
                format!(
                    "`{}` is not a reverse-DNS ID of lower-case letters, digits and hyphens",
                    plugin.id
                ),
            ));
        }
        if !valid_version(&plugin.version) {
            return Err(field(
                "plugin.version",
                format!("must be 1-{MAX_VERSION} letters, digits, dots, pluses and hyphens"),
            ));
        }
        let api = parse_api(&plugin.api)
            .ok_or_else(|| field("plugin.api", "must be `major.minor`, such as `1.0`"))?;
        if !api.loads_on(API_VERSION) {
            return Err(ManifestError::IncompatibleApi {
                major: api.major,
                minor: api.minor,
            });
        }
        if !valid_payload_name(&plugin.payload) {
            return Err(field(
                "plugin.payload",
                format!(
                    "`{}` must be one file name inside the plugin folder",
                    plugin.payload
                ),
            ));
        }
        let sha256 = plugin
            .sha256
            .as_deref()
            .map(|hex| {
                PayloadHash::parse(hex)
                    .ok_or_else(|| field("plugin.sha256", "must be 64 hexadecimal digits"))
            })
            .transpose()?;
        if plugin.authors.len() > MAX_AUTHORS {
            return Err(field(
                "plugin.authors",
                format!("lists more than {MAX_AUTHORS} authors"),
            ));
        }
        let authors = plugin
            .authors
            .iter()
            .map(|author| text("plugin.authors", author, MAX_AUTHOR))
            .collect::<Result<_, _>>()?;
        let extensions = raw.provides.extensions;
        if extensions.len() > MAX_EXTENSIONS {
            return Err(field(
                "provides.extensions",
                format!("lists more than {MAX_EXTENSIONS} extensions"),
            ));
        }
        for (index, extension) in extensions.iter().enumerate() {
            if !valid_extension(extension) {
                return Err(field(
                    "provides.extensions",
                    format!(
                        "`{extension}` must be 1-{MAX_EXTENSION} lower-case letters or digits, without the dot"
                    ),
                ));
            }
            if extensions[..index].contains(extension) {
                return Err(field(
                    "provides.extensions",
                    format!("`{extension}` is listed twice"),
                ));
            }
        }
        let requested = parse_request(
            plugin.kind,
            &raw.provides.media,
            &raw.capabilities.request,
            raw.capabilities.memory_mib,
        )?;
        Ok(Self {
            name: text("plugin.name", &plugin.name, MAX_NAME)?,
            version: plugin.version,
            api,
            kind: plugin.kind,
            payload: plugin.payload,
            sha256,
            license: text("plugin.license", &plugin.license, MAX_LICENSE)?,
            description: match plugin.description {
                Some(description) => {
                    text_block("plugin.description", &description, MAX_DESCRIPTION)?
                }
                None => String::new(),
            },
            authors,
            homepage: plugin
                .homepage
                .map(|homepage| text("plugin.homepage", &homepage, MAX_HOMEPAGE))
                .transpose()?,
            extensions,
            requested,
            settings: SettingsSchema::parse(&raw.settings)?,
            id: plugin.id,
        })
    }
}

/// Checks a description, which may span lines but holds no other control
/// characters.
fn text_block(name: &'static str, value: &str, max: usize) -> Result<String, ManifestError> {
    let length = value.chars().count();
    let controls = value
        .chars()
        .any(|character| character.is_control() && character != '\n');
    if value.trim().is_empty() || length > max || controls {
        return Err(field(name, format!("must be 1-{max} characters")));
    }
    Ok(value.to_owned())
}

#[cfg(test)]
pub(crate) mod tests {
    use lt_format_api::MediaClass;

    use super::*;
    use crate::plugins::capability::Capability;

    /// A complete Wasm manifest for `id`.
    pub(crate) fn wasm_manifest(id: &str, payload: &str) -> String {
        format!(
            r#"schema = 1

[plugin]
id = "{id}"
name = "Test plugin"
version = "1.2.0"
api = "1.0"
kind = "wasm"
payload = "{payload}"
license = "MIT"

[provides]
media = ["still"]
extensions = ["tst"]
"#
        )
    }

    const FULL: &str = r#"schema = 1

[plugin]
id = "org.example.netpbm"
name = "Netpbm images"
version = "0.3.1-beta+1"
api = "1.0"
kind = "native"
payload = "netpbm-worker"
sha256 = "BA7816BF8F01CFEA414140DE5DAE2223B00361A396177A9CB410FF61F20015AD"
license = "MIT OR Apache-2.0"
description = "Reads PGM and PPM.\nBinary forms only."
authors = ["A. Author <a@example.org>"]
homepage = "https://example.org/netpbm"

[provides]
media = ["still", "document"]
extensions = ["pgm", "ppm"]

[capabilities]
request = ["fd"]
memory-mib = 2048

[[settings]]
key = "gamma"
label = "Gamma"
type = "float"
default = 1.0
min = 0.5
max = 2.0
"#;

    #[test]
    fn a_full_manifest_parses_every_field() {
        let manifest = Manifest::parse(FULL).unwrap();
        assert_eq!(manifest.id, "org.example.netpbm");
        assert_eq!(manifest.name, "Netpbm images");
        assert_eq!(manifest.version, "0.3.1-beta+1");
        assert_eq!(manifest.api, ApiVersion { major: 1, minor: 0 });
        assert_eq!(manifest.kind, PluginKind::Native);
        assert_eq!(manifest.payload, "netpbm-worker");
        assert_eq!(
            manifest.sha256,
            PayloadHash::parse("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad")
        );
        assert_eq!(manifest.license, "MIT OR Apache-2.0");
        assert_eq!(
            manifest.description,
            "Reads PGM and PPM.\nBinary forms only."
        );
        assert_eq!(manifest.authors, ["A. Author <a@example.org>"]);
        assert_eq!(
            manifest.homepage.as_deref(),
            Some("https://example.org/netpbm")
        );
        assert_eq!(manifest.extensions, ["pgm", "ppm"]);
        assert_eq!(
            manifest.requested,
            Grant::new(
                [MediaClass::Still, MediaClass::Document],
                [Capability::Fd],
                2048
            )
        );
        assert_eq!(manifest.settings.specs().len(), 1);
        assert_eq!(PluginKind::Native.name(), "native");
    }

    #[test]
    fn a_minimal_manifest_takes_the_defaults() {
        let manifest = Manifest::parse(&wasm_manifest("org.example.min", "min.wasm")).unwrap();
        assert_eq!(manifest.kind, PluginKind::Wasm);
        assert_eq!(manifest.sha256, None);
        assert_eq!(manifest.description, "");
        assert!(manifest.authors.is_empty());
        assert_eq!(manifest.homepage, None);
        assert_eq!(manifest.requested.memory_mib(), 256);
        assert!(manifest.requested.capabilities().is_empty());
        assert!(manifest.settings.is_empty());
    }

    fn error(manifest: &str) -> String {
        Manifest::parse(manifest).unwrap_err().to_string()
    }

    #[test]
    fn broken_manifests_name_the_rule_they_break() {
        let base = wasm_manifest("org.example.x", "x.wasm");
        let swap = |from: &str, to: &str| {
            assert!(base.contains(from), "{from}");
            base.replace(from, to)
        };
        let cases = [
            (
                swap("schema = 1", "schema = 2"),
                "schema 2 is not supported; this host reads schema 1",
            ),
            (
                swap("id = \"org.example.x\"", "id = \"Example\""),
                "plugin.id: `Example` is not a reverse-DNS ID",
            ),
            (
                swap("id = \"org.example.x\"", "id = \"org.-x\""),
                "plugin.id: `org.-x`",
            ),
            (
                swap("id = \"org.example.x\"", "id = \"single\""),
                "plugin.id: `single`",
            ),
            (
                swap("version = \"1.2.0\"", "version = \"1 2\""),
                "plugin.version: must be 1-32",
            ),
            (
                swap("api = \"1.0\"", "api = \"1\""),
                "plugin.api: must be `major.minor`",
            ),
            (
                swap("api = \"1.0\"", "api = \"1.x\""),
                "plugin.api: must be `major.minor`",
            ),
            (
                swap("api = \"1.0\"", "api = \"1.+1\""),
                "plugin.api: must be `major.minor`",
            ),
            (
                swap("api = \"1.0\"", "api = \"2.0\""),
                "plugin.api 2.0 does not load on host API 1.0",
            ),
            (
                swap("api = \"1.0\"", "api = \"1.9\""),
                "plugin.api 1.9 does not load on host API 1.0",
            ),
            (
                swap("payload = \"x.wasm\"", "payload = \"../x.wasm\""),
                "plugin.payload: `../x.wasm` must be one file name",
            ),
            (
                swap("payload = \"x.wasm\"", "payload = \"sub/x.wasm\""),
                "plugin.payload",
            ),
            (
                swap("payload = \"x.wasm\"", "payload = \"sub\\\\x.wasm\""),
                "plugin.payload",
            ),
            (
                swap("payload = \"x.wasm\"", "payload = \"C:x.wasm\""),
                "plugin.payload",
            ),
            (
                swap("payload = \"x.wasm\"", "payload = \"LICENSE\""),
                "plugin.payload",
            ),
            (
                swap("payload = \"x.wasm\"", "payload = \".\""),
                "plugin.payload",
            ),
            (
                swap("payload = \"x.wasm\"", "payload = \"/abs.wasm\""),
                "plugin.payload",
            ),
            (
                swap("license = \"MIT\"", "license = \"MIT\\nGPL\""),
                "plugin.license: must be 1-128 characters on one line",
            ),
            (
                swap("name = \"Test plugin\"", "name = \" \""),
                "plugin.name",
            ),
            (
                swap("license = \"MIT\"", "license = \"MIT\"\nsha256 = \"abc\""),
                "plugin.sha256: must be 64 hexadecimal digits",
            ),
            (
                swap("license = \"MIT\"", "license = \"MIT\"\ndescription = \"\""),
                "plugin.description: must be 1-1024 characters",
            ),
            (
                swap(
                    "license = \"MIT\"",
                    "license = \"MIT\"\ndescription = \"a\\tb\"",
                ),
                "plugin.description",
            ),
            (
                swap("license = \"MIT\"", "license = \"MIT\"\nhomepage = \"\""),
                "plugin.homepage",
            ),
            (
                swap("license = \"MIT\"", "license = \"MIT\"\nauthors = [\"\"]"),
                "plugin.authors: must be 1-128",
            ),
            (
                swap("extensions = [\"tst\"]", "extensions = [\".tst\"]"),
                "provides.extensions: `.tst` must be",
            ),
            (
                swap("extensions = [\"tst\"]", "extensions = [\"TST\"]"),
                "provides.extensions: `TST`",
            ),
            (
                swap("extensions = [\"tst\"]", "extensions = [\"tst\", \"tst\"]"),
                "provides.extensions: `tst` is listed twice",
            ),
            (
                swap("media = [\"still\"]", "media = [\"picture\"]"),
                "unknown media class `picture`",
            ),
            (
                swap("kind = \"wasm\"", "kind = \"script\""),
                "unknown variant `script`",
            ),
            (
                format!("{base}\n[capabilities]\nrequest = [\"net\"]\n"),
                "capability `net` is reserved",
            ),
            (
                format!("{base}\n[capabilities]\nmemory-mib = 4096\n"),
                "memory-mib 4096 is outside 1..=1024",
            ),
            (
                format!("{base}\n[capabilities]\nrequest = []\nshell = true\n"),
                "unknown field `shell`",
            ),
            (format!("{base}\nextra = 1\n"), "unknown field `extra`"),
            (
                format!(
                    "{base}\n[[settings]]\nkey = \"X\"\nlabel = \"x\"\ntype = \"bool\"\ndefault = true\n"
                ),
                "setting key `X`",
            ),
            ("not toml".to_owned(), "expected"),
        ];
        for (manifest, expected) in cases {
            let error = error(&manifest);
            assert!(
                error.contains(expected),
                "expected {expected:?} in {error:?}"
            );
        }
        let authors = base.replace(
            "license = \"MIT\"",
            &format!(
                "license = \"MIT\"\nauthors = [{}]",
                vec!["\"a\""; MAX_AUTHORS + 1].join(", ")
            ),
        );
        assert_eq!(
            error(&authors),
            "plugin.authors: lists more than 16 authors"
        );
        let extensions = base.replace(
            "extensions = [\"tst\"]",
            &format!(
                "extensions = [{}]",
                (0..=MAX_EXTENSIONS)
                    .map(|index| format!("\"e{index}\""))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        );
        assert_eq!(
            error(&extensions),
            "provides.extensions: lists more than 64 extensions"
        );
    }

    #[test]
    fn ids_are_reverse_dns_names() {
        for good in [
            "org.leafturn.png",
            "org.leafturn.test.fault",
            "io.example.my-plugin2",
        ] {
            assert!(valid_id(good), "{good}");
        }
        let long = format!("org.{}", "a".repeat(MAX_ID));
        for bad in [
            "",
            "png",
            "org..png",
            "org.png-",
            "Org.png",
            "org.p_ng",
            long.as_str(),
        ] {
            assert!(!valid_id(bad), "{bad}");
        }
        assert!(valid_extension("cbz"));
        assert!(!valid_extension(""));
        assert!(!valid_extension("a.b"));
        assert_eq!(
            parse_api("10.20"),
            Some(ApiVersion {
                major: 10,
                minor: 20
            })
        );
        assert_eq!(parse_api(".1"), None);
    }
}
