//! The Linux release: one inventory (`packaging/linux/release.toml`) for the
//! Flatpak and the signed tarball, the checks that hold the desktop entry,
//! the AppStream metadata and the Flatpak manifest to it, and the tasks that
//! build and verify a signed release.

pub mod flatpak;
pub mod gpg;
pub mod notices;
pub mod release;
pub mod tarball;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use lt_format_api::FormatProvider as _;
use lt_platform::associations::{self, AssociationKind, linux, macos};
use serde::Deserialize;

/// Where the inventory lives, relative to the workspace root.
pub const INVENTORY_PATH: &str = "packaging/linux/release.toml";

/// Every Linux artifact kind a release could offer.
const KINDS: [&str; 3] = ["flatpak", "tarball", "appimage"];

/// Every `finish-args` entry a Leafturn Flatpak may hold, written exactly as
/// the manifest writes it. The inventory grants a subset of these and gives
/// each the reason the reader needs it. Anything else is refused, whatever its
/// spelling: files and folders come through the portals, warm activation uses
/// the app's runtime directory, and nothing needs the host's network, buses,
/// devices, metadata or extensions. Flatpak has no playback-only sound socket,
/// so `--socket=pulseaudio` also lets the app record, which Leafturn never
/// does. Adding an entry widens the sandbox for every user: it is the change
/// that needs a security review.
const ALLOWED_PERMISSIONS: [&str; 5] = [
    "--share=ipc",
    "--socket=wayland",
    "--socket=fallback-x11",
    "--device=dri",
    "--socket=pulseaudio",
];

/// The Linux release inventory.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Inventory {
    /// The reverse-DNS application ID.
    pub app_id: String,
    /// The program the desktop entry runs.
    pub command: String,
    /// The artifact kinds a release offers.
    pub artifacts: Vec<String>,
    /// Why each kind not offered is left out.
    #[serde(default)]
    pub not_offered: BTreeMap<String, String>,
    /// The desktop integration files.
    pub desktop: Desktop,
    /// The signed tarball.
    pub tarball: Tarball,
    /// The Flatpak.
    pub flatpak: Flatpak,
    /// What the reader opens.
    pub formats: Vec<Format>,
}

/// The desktop integration files, relative to the workspace root.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Desktop {
    /// The `.desktop` entry.
    pub entry: String,
    /// The AppStream metadata.
    pub metainfo: String,
    /// The scalable icon.
    pub icon: String,
}

/// The signed tarball.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Tarball {
    /// The file name, with `{version}`.
    pub name: String,
    /// The directory every member sits under, with `{version}`.
    pub root: String,
    /// The checksum list's file name.
    pub checksums: String,
    /// The suffix of each detached signature.
    pub signature_suffix: String,
    /// The oldest system the tarball runs on.
    pub compatibility: String,
    /// What the tarball holds.
    pub files: Vec<TarFile>,
}

/// One file in the tarball.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TarFile {
    /// Where it sits under the tarball's root, which is an install prefix.
    pub path: String,
    /// Where it comes from: `build:<program>`, `generated:<name>`, or a path
    /// relative to the workspace root.
    pub from: String,
    /// Its permission bits.
    pub mode: u32,
    /// Whether it is a licence notice.
    #[serde(default)]
    pub notice: bool,
}

/// The Flatpak.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Flatpak {
    /// The manifest, relative to the workspace root.
    pub manifest: String,
    /// The runtime it builds against.
    pub runtime: String,
    /// The generated offline crate sources the manifest lists.
    pub cargo_sources: String,
    /// The sandbox permissions, in manifest order.
    pub permissions: Vec<Permission>,
}

/// One sandbox permission and why the reader needs it.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Permission {
    /// The `finish-args` entry.
    pub arg: String,
    /// Why it is needed.
    pub reason: String,
}

/// How the reader opens a kind of file.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum FormatKind {
    /// A folder of pages.
    Folder,
    /// A ZIP book, read in process.
    Zip,
    /// An archive read by `lt-archive-worker`.
    ArchiveWorker,
    /// A single picture, read by a still-image provider.
    Still,
}

/// A kind of file the reader opens, and its MIME types.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Format {
    /// How it opens.
    pub kind: FormatKind,
    /// Its extensions, lower case without the dot.
    pub extensions: Vec<String>,
    /// Its MIME type and aliases.
    pub mime: Vec<String>,
}

/// Why a Linux task failed.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// A file could not be read or written.
    #[error("{path}: {source}")]
    Io {
        /// The file.
        path: String,
        /// Underlying error.
        source: std::io::Error,
    },
    /// A file could not be parsed.
    #[error("{path}: {message}")]
    Parse {
        /// The file.
        path: String,
        /// What was wrong.
        message: String,
    },
    /// The release breaks the inventory.
    #[error("{} Linux release problem(s):\n{}", .0.len(), .0.join("\n"))]
    Invalid(Vec<String>),
    /// The arguments are wrong.
    #[error("{0}")]
    Usage(String),
    /// `gpg` failed.
    #[error(transparent)]
    Gpg(#[from] gpg::GpgError),
    /// The tarball could not be written or read.
    #[error(transparent)]
    Tar(#[from] tarball::TarError),
    /// The third-party notices could not be gathered.
    #[error(transparent)]
    Notices(#[from] notices::NoticeError),
    /// The Flatpak crate sources could not be generated.
    #[error(transparent)]
    Sources(#[from] flatpak::SourcesError),
}

pub(crate) fn io(path: &Path) -> impl FnOnce(std::io::Error) -> Error + '_ {
    move |source| Error::Io {
        path: path.display().to_string(),
        source,
    }
}

pub(crate) fn read(path: &Path) -> Result<String, Error> {
    fs::read_to_string(path).map_err(io(path))
}

fn parse_error(path: &str, error: impl std::fmt::Display) -> Error {
    Error::Parse {
        path: path.to_owned(),
        message: error.to_string(),
    }
}

/// The workspace's version and licence, from the root `Cargo.toml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Package {
    /// `workspace.package.version`.
    pub version: String,
    /// `workspace.package.license`.
    pub license: String,
}

impl Package {
    /// Reads the workspace package fields under `root`.
    pub fn load(root: &Path) -> Result<Self, Error> {
        let path = root.join("Cargo.toml");
        let manifest: toml::Table =
            toml::from_str(&read(&path)?).map_err(|e| parse_error("Cargo.toml", e))?;
        let field = |name: &str| {
            manifest
                .get("workspace")
                .and_then(|w| w.get("package"))
                .and_then(|p| p.get(name))
                .and_then(toml::Value::as_str)
                .map(str::to_owned)
                .ok_or_else(|| parse_error("Cargo.toml", format!("no workspace.package.{name}")))
        };
        Ok(Self {
            version: field("version")?,
            license: field("license")?,
        })
    }
}

impl Inventory {
    /// Reads the inventory under `root`.
    pub fn load(root: &Path) -> Result<Self, Error> {
        toml::from_str(&read(&root.join(INVENTORY_PATH))?)
            .map_err(|e| parse_error(INVENTORY_PATH, e))
    }

    /// Every MIME type the reader opens, in inventory order.
    pub fn mime_types(&self) -> Vec<&str> {
        self.formats
            .iter()
            .flat_map(|format| format.mime.iter().map(String::as_str))
            .collect()
    }

    fn extensions(&self, kind: FormatKind) -> BTreeSet<String> {
        self.formats
            .iter()
            .filter(|format| format.kind == kind)
            .flat_map(|format| format.extensions.iter().cloned())
            .collect()
    }

    /// The tarball's file name for `version`.
    pub fn tarball_name(&self, version: &str) -> String {
        self.tarball.name.replace("{version}", version)
    }

    /// The tarball's root directory for `version`.
    pub fn tarball_root(&self, version: &str) -> String {
        self.tarball.root.replace("{version}", version)
    }
}

/// Checks the inventory and the checked-in desktop entry, AppStream metadata,
/// icon and Flatpak manifest under `root` against the reader's formats.
/// Also checks the macOS property list against the same catalog.
pub fn check(root: &Path, inventory: &Inventory, package: &Package) -> Result<Vec<String>, Error> {
    let mut problems = Vec::new();
    check_inventory(root, inventory, &mut problems);
    check_desktop_entry(
        &read(&root.join(&inventory.desktop.entry))?,
        inventory,
        &mut problems,
    );
    check_metainfo(
        &read(&root.join(&inventory.desktop.metainfo))?,
        inventory,
        package,
        &mut problems,
    );
    check_icon(&read(&root.join(&inventory.desktop.icon))?, &mut problems);
    check_flatpak(
        &read(&root.join(&inventory.flatpak.manifest))?,
        inventory,
        &mut problems,
    );
    if !macos::info_plist_matches(&read(&root.join(macos::INFO_PLIST_PATH))?) {
        problems.push(format!(
            "{} differs from the catalog. Regenerate with lt_platform::associations::macos::info_plist_xml()",
            macos::INFO_PLIST_PATH,
        ));
    }
    Ok(problems)
}

fn check_inventory(root: &Path, inventory: &Inventory, problems: &mut Vec<String>) {
    let id = &inventory.app_id;
    if id != lt_platform::APP_ID {
        problems.push(format!(
            "app_id `{id}` is not lt_platform::APP_ID `{}`",
            lt_platform::APP_ID
        ));
    }
    for kind in KINDS {
        let offered = inventory.artifacts.iter().any(|a| a == kind);
        let excused = inventory.not_offered.contains_key(kind);
        if offered == excused {
            problems.push(format!(
                "artifact `{kind}` must be offered or given a reason in not_offered, not both"
            ));
        }
    }
    for kind in inventory
        .artifacts
        .iter()
        .chain(inventory.not_offered.keys())
    {
        if !KINDS.contains(&kind.as_str()) {
            problems.push(format!("unknown artifact kind `{kind}`"));
        }
    }
    for (path, expected) in [
        (&inventory.desktop.entry, format!("{id}.desktop")),
        (&inventory.desktop.metainfo, format!("{id}.metainfo.xml")),
        (&inventory.desktop.icon, format!("{id}.svg")),
    ] {
        if Path::new(path).file_name().and_then(|n| n.to_str()) != Some(expected.as_str()) {
            problems.push(format!("{path} must be named {expected}"));
        }
    }
    let installed: BTreeMap<&str, &TarFile> = inventory
        .tarball
        .files
        .iter()
        .map(|f| (f.path.as_str(), f))
        .collect();
    if installed.len() != inventory.tarball.files.len() {
        problems.push("tarball lists a path twice".to_owned());
    }
    let licences = format!("share/licenses/{id}");
    let wanted = [
        (
            format!("bin/{}", inventory.command),
            format!("build:{}", inventory.command),
            0o755,
        ),
        (
            "bin/lt-archive-worker".to_owned(),
            "build:lt-archive-worker".to_owned(),
            0o755,
        ),
        (
            "bin/lt-svg-worker".to_owned(),
            "build:lt-svg-worker".to_owned(),
            0o755,
        ),
        (
            "bin/lt-wasm-worker".to_owned(),
            "build:lt-wasm-worker".to_owned(),
            0o755,
        ),
        (
            format!("share/applications/{id}.desktop"),
            inventory.desktop.entry.clone(),
            0o644,
        ),
        (
            format!("share/metainfo/{id}.metainfo.xml"),
            inventory.desktop.metainfo.clone(),
            0o644,
        ),
        (
            format!("share/icons/hicolor/scalable/apps/{id}.svg"),
            inventory.desktop.icon.clone(),
            0o644,
        ),
        (format!("{licences}/NOTICE"), "NOTICE".to_owned(), 0o644),
        (
            format!("{licences}/LICENSE-MIT"),
            "LICENSE-MIT".to_owned(),
            0o644,
        ),
        (
            format!("{licences}/LICENSE-APACHE"),
            "LICENSE-APACHE".to_owned(),
            0o644,
        ),
        (
            format!("{licences}/THIRD-PARTY-NOTICES.txt"),
            "generated:third-party-notices".to_owned(),
            0o644,
        ),
    ];
    for (path, from, mode) in &wanted {
        match installed.get(path.as_str()) {
            None => problems.push(format!("tarball must install {path}")),
            Some(file) if file.from != *from || file.mode != *mode => problems.push(format!(
                "tarball {path} must come from {from} with mode {mode:o}, not {} with mode {:o}",
                file.from, file.mode
            )),
            Some(_) => {}
        }
    }
    for file in &inventory.tarball.files {
        if file.notice != file.path.starts_with(&licences) {
            problems.push(format!(
                "{}: licence files, and only they, are notices",
                file.path
            ));
        }
        if !file.from.contains(':') && !root.join(&file.from).is_file() {
            problems.push(format!(
                "{}: source {} does not exist",
                file.path, file.from
            ));
        }
        if file.mode & !0o777 != 0 || file.mode & 0o022 != 0 {
            problems.push(format!(
                "{}: mode {:o} is not a plain, owner-writable-only mode",
                file.path, file.mode
            ));
        }
    }
    check_formats(inventory, problems);
}

fn check_formats(inventory: &Inventory, problems: &mut Vec<String>) {
    let mut stills: BTreeSet<String> = lt_png::PngProvider::default()
        .info()
        .extensions
        .iter()
        .cloned()
        .collect();
    stills.extend(
        lt_image::ImageProvider::default()
            .info()
            .extensions
            .iter()
            .cloned(),
    );
    let zips: BTreeSet<String> = lt_format_host::book::ZipOptions::default()
        .extensions
        .iter()
        .map(|e| e.trim_start_matches('.').to_ascii_lowercase())
        .collect();
    let workers = ["rar", "cbr", "7z", "cb7", "tar", "cbt", "lha", "lzh"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    for (kind, expected, owner) in [
        (FormatKind::Still, &stills, "the still-image providers"),
        (FormatKind::Zip, &zips, "ZipOptions::default()"),
        (FormatKind::ArchiveWorker, &workers, "lt-archive-worker"),
    ] {
        let listed = inventory.extensions(kind);
        if listed != *expected {
            problems.push(format!(
                "{kind:?} extensions {listed:?} differ from {owner}: {expected:?}"
            ));
        }
    }
    let folder = inventory
        .formats
        .iter()
        .any(|f| f.kind == FormatKind::Folder && f.mime == ["inode/directory"]);
    if !folder {
        problems.push("folders must be listed as inode/directory".to_owned());
    }
    let mime = inventory.mime_types();
    if mime.iter().collect::<BTreeSet<_>>().len() != mime.len() {
        problems.push("a MIME type is listed twice".to_owned());
    }
    let listed = inventory.formats.iter().map(|format| {
        let kind = match format.kind {
            FormatKind::Folder => AssociationKind::Folder,
            FormatKind::Zip | FormatKind::ArchiveWorker => AssociationKind::Archive,
            FormatKind::Still => AssociationKind::Image,
        };
        (kind, format.extensions.as_slice(), format.mime.as_slice())
    });
    let catalog = associations::catalog();
    if listed.len() != catalog.len()
        || listed
            .zip(catalog)
            .any(|((kind, extensions, mime), expected)| {
                kind != expected.kind
                    || extensions != expected.extensions
                    || mime != expected.mime_types
            })
    {
        problems
            .push("release inventory formats differ from the file association catalog".to_owned());
    }
}

/// The keys of the `[Desktop Entry]` group, without localised variants.
fn desktop_keys(text: &str) -> BTreeMap<&str, &str> {
    let mut keys = BTreeMap::new();
    let mut in_entry = false;
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            in_entry = line == "[Desktop Entry]";
        } else if let Some((key, value)) = line.split_once('=')
            && in_entry
            && !line.starts_with('#')
            && !key.contains('[')
        {
            keys.insert(key.trim(), value.trim());
        }
    }
    keys
}

fn check_desktop_entry(text: &str, inventory: &Inventory, problems: &mut Vec<String>) {
    let keys = desktop_keys(text);
    let id = inventory.app_id.as_str();
    let command = inventory.command.as_str();
    let exec = format!("{command} %U");
    for (key, expected) in [
        ("Type", "Application"),
        ("Exec", exec.as_str()),
        ("TryExec", command),
        ("Icon", id),
        ("StartupWMClass", id),
        ("Terminal", "false"),
        ("Name", "Leafturn"),
    ] {
        if keys.get(key) != Some(&expected) {
            problems.push(format!(
                "desktop entry {key} must be `{expected}`, not {:?}",
                keys.get(key)
            ));
        }
    }
    match keys.get("MimeType") {
        Some(value) if value.ends_with(';') => {
            let listed: Vec<&str> = value.strip_suffix(';').unwrap().split(';').collect();
            if !linux::desktop_mime_types_match(&listed) {
                problems.push(format!(
                    "desktop entry MimeType {listed:?} differs from the catalog: {}",
                    linux::desktop_mime_type_line()
                ));
            }
        }
        other => {
            problems.push(format!(
                "desktop entry MimeType must end with `;` and match the catalog: {other:?} (expected {})",
                linux::desktop_mime_type_line()
            ));
        }
    }
}

fn check_metainfo(
    text: &str,
    inventory: &Inventory,
    package: &Package,
    problems: &mut Vec<String>,
) {
    let document = match roxmltree::Document::parse(text) {
        Ok(document) => document,
        Err(error) => return problems.push(format!("metainfo is not XML: {error}")),
    };
    let component = document.root_element();
    let children = |parent: roxmltree::Node<'_, '_>, name: &str| -> Vec<String> {
        parent
            .children()
            .filter(|n| n.has_tag_name(name))
            .map(|n| n.text().unwrap_or_default().trim().to_owned())
            .collect()
    };
    let child = |name: &str| {
        children(component, name)
            .into_iter()
            .next()
            .unwrap_or_default()
    };
    let id = &inventory.app_id;
    if !component.has_tag_name("component")
        || component.attribute("type") != Some("desktop-application")
    {
        problems.push("metainfo root must be <component type=\"desktop-application\">".to_owned());
    }
    let launchable = format!("{id}.desktop");
    for (name, expected) in [
        ("id", id.as_str()),
        ("project_license", package.license.as_str()),
        ("metadata_license", "CC0-1.0"),
        ("launchable", launchable.as_str()),
    ] {
        if child(name) != expected {
            problems.push(format!(
                "metainfo <{name}> must be `{expected}`, not `{}`",
                child(name)
            ));
        }
    }
    let provides = component.children().find(|n| n.has_tag_name("provides"));
    let binaries = provides.map(|p| children(p, "binary")).unwrap_or_default();
    if binaries != [inventory.command.clone()] {
        problems.push(format!(
            "metainfo must provide the binary {}, not {binaries:?}",
            inventory.command
        ));
    }
    let media = provides
        .map(|p| children(p, "mediatype"))
        .unwrap_or_default();
    if !media
        .iter()
        .map(String::as_str)
        .eq(associations::supported_mime_types())
    {
        problems.push(format!(
            "metainfo mediatypes {media:?} differ from the file association catalog"
        ));
    }
    let newest = component
        .descendants()
        .find(|n| n.has_tag_name("release"))
        .and_then(|n| n.attribute("version"));
    if newest != Some(package.version.as_str()) {
        problems.push(format!(
            "metainfo's newest release {newest:?} is not the workspace version {}",
            package.version
        ));
    }
}

fn check_icon(text: &str, problems: &mut Vec<String>) {
    let svg = roxmltree::Document::parse(text).map(|d| d.root_element().has_tag_name("svg"));
    if svg != Ok(true) {
        problems.push("icon must be an SVG document".to_owned());
    }
}

/// The parts of the Flatpak manifest `linux-check` holds, and the only keys it
/// may have. flatpak-builder reads more keys than these, and several reach the
/// app's metadata without a finish-arg: `metadata`, `add-extensions`, an
/// `extra-data` source, and the `build-args` that open the build sandbox to the
/// metadata file. Each object is typed, so an unknown or repeated key is
/// refused rather than ignored or collapsed to its last copy. `finish_args` is
/// refused too, since GLib reads it as `finish-args`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
struct Manifest {
    id: String,
    runtime: String,
    #[expect(dead_code, reason = "named so that the key is allowed")]
    runtime_version: String,
    #[expect(dead_code, reason = "named so that the key is allowed")]
    sdk: String,
    #[expect(dead_code, reason = "named so that the key is allowed")]
    sdk_extensions: Vec<String>,
    command: String,
    finish_args: Vec<String>,
    #[expect(dead_code, reason = "named so that the key is allowed")]
    build_options: BuildOptions,
    modules: Vec<Module>,
}

/// The build environment, without `build-args` or per-architecture options.
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
struct BuildOptions {
    #[expect(dead_code, reason = "named so that the key is allowed")]
    append_path: String,
    #[expect(dead_code, reason = "named so that the key is allowed")]
    env: BTreeMap<String, String>,
}

/// The one module: built by its commands alone, with no build options, nested
/// modules or commands outside `build-commands`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
struct Module {
    name: String,
    #[expect(dead_code, reason = "named so that the key is allowed")]
    buildsystem: String,
    build_commands: Vec<String>,
    sources: Vec<Source>,
}

/// A module source: the checkout, or the file of generated crate sources.
/// Other source types are refused, `extra-data` among them, which makes
/// every install download a file and run the app's `apply_extra` on it.
#[derive(Deserialize)]
#[serde(untagged)]
enum Source {
    Listed(String),
    Checkout(
        #[expect(dead_code, reason = "typed so only a dir checkout source is allowed")] Checkout,
    ),
}

/// The workspace checkout, a `dir` source.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Checkout {
    #[expect(dead_code, reason = "named so that the key is allowed")]
    r#type: CheckoutType,
    #[expect(dead_code, reason = "named so that the key is allowed")]
    path: String,
    #[expect(dead_code, reason = "named so that the key is allowed")]
    skip: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
enum CheckoutType {
    Dir,
}

fn check_flatpak(text: &str, inventory: &Inventory, problems: &mut Vec<String>) {
    for permission in &inventory.flatpak.permissions {
        if !ALLOWED_PERMISSIONS.contains(&permission.arg.as_str()) {
            problems.push(format!(
                "Flatpak permission `{}` is not allowed",
                permission.arg.escape_debug()
            ));
        }
        if permission.reason.trim().is_empty() {
            problems.push(format!(
                "Flatpak permission `{}` needs a reason",
                permission.arg
            ));
        }
    }
    let manifest: Manifest = match serde_json::from_str(text) {
        Ok(manifest) => manifest,
        Err(error) => return problems.push(format!("Flatpak manifest is refused: {error}")),
    };
    for (key, found, expected) in [
        ("id", &manifest.id, &inventory.app_id),
        ("command", &manifest.command, &inventory.command),
        ("runtime", &manifest.runtime, &inventory.flatpak.runtime),
    ] {
        if found != expected {
            problems.push(format!(
                "Flatpak manifest {key} must be `{expected}`, not `{found}`"
            ));
        }
    }
    let granted: Vec<&str> = inventory
        .flatpak
        .permissions
        .iter()
        .map(|p| p.arg.as_str())
        .collect();
    if manifest.finish_args != granted {
        problems.push(format!(
            "Flatpak finish-args {:?} differ from the inventory permissions {granted:?}",
            manifest.finish_args
        ));
    }
    let [module] = manifest.modules.as_slice() else {
        return problems.push(format!(
            "Flatpak manifest must build one module, not {}",
            manifest.modules.len()
        ));
    };
    if module.name != "leafturn" {
        problems.push(format!(
            "Flatpak module must be named `leafturn`, not `{}`",
            module.name
        ));
    }
    let commands = &module.build_commands;
    for file in &inventory.tarball.files {
        let destination = format!(" /app/{}", file.path);
        if !commands.iter().any(|c| c.ends_with(&destination)) {
            problems.push(format!("Flatpak build does not install /app/{}", file.path));
        }
    }
    let cargo: Vec<&String> = commands
        .iter()
        .filter(|c| c.starts_with("cargo "))
        .collect();
    if cargo.is_empty() || !cargo.iter().all(|c| c.contains("--locked")) {
        problems.push("every Flatpak cargo command must use --locked".to_owned());
    }
    let sources_name = Path::new(&inventory.flatpak.cargo_sources)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default();
    let listed: Vec<&str> = module
        .sources
        .iter()
        .filter_map(|s| match s {
            Source::Listed(name) => Some(name.as_str()),
            Source::Checkout(_) => None,
        })
        .collect();
    if listed != [sources_name] {
        problems.push(format!(
            "Flatpak module must list {sources_name} and no other source file, not {listed:?}"
        ));
    }
}

/// Runs a `linux-*` task.
pub fn run(
    task: &str,
    args: &[String],
    root: &Path,
    out: &mut dyn std::io::Write,
) -> Result<String, Error> {
    let inventory = Inventory::load(root)?;
    let package = Package::load(root)?;
    let options = Options::parse(args)?;
    let problems = check(root, &inventory, &package)?;
    if !problems.is_empty() {
        return Err(Error::Invalid(problems));
    }
    match (task, options.positional.as_slice()) {
        ("linux-check", []) => Ok(format!(
            "{INVENTORY_PATH}, the desktop entry, the AppStream metadata, the Flatpak manifest and {} agree",
            macos::INFO_PLIST_PATH
        )),
        ("linux-package", []) => {
            let bin = options.required("--bin-dir")?;
            let out_dir = options.required("--out")?;
            let mtime = options.mtime()?;
            let notices = notices::render(&notices::metadata(root)?, &release::NOTICE_PACKAGES)?;
            let written = release::package(
                root,
                &inventory,
                &package.version,
                &release::Inputs {
                    bin_dir: Path::new(bin),
                    notices: &notices,
                    mtime,
                },
                Path::new(out_dir),
                &options.gpg(),
            )?;
            Ok(format!("wrote {}", written.join(", ")))
        }
        ("linux-verify", [dir]) => {
            let fingerprint = gpg::Fingerprint::parse(options.required("--fingerprint")?)?;
            let report = release::verify(
                root,
                &inventory,
                &package.version,
                Path::new(dir),
                &options.gpg(),
                &fingerprint,
                options.value("--install").map(Path::new),
            )?;
            writeln!(out, "{report}").map_err(io(Path::new("<output>")))?;
            Ok(format!(
                "{dir} is a signed release that matches {INVENTORY_PATH}"
            ))
        }
        ("linux-notices", [path]) => {
            let text = notices::render(&notices::metadata(root)?, &release::NOTICE_PACKAGES)?;
            crate::write_file(Path::new(path), text.as_bytes()).map_err(io(Path::new(path)))?;
            Ok(format!("wrote {path}"))
        }
        ("linux-flatpak-sources", []) => {
            let sources = flatpak::sources(&read(&root.join("Cargo.lock"))?)?;
            let path = root.join(&inventory.flatpak.cargo_sources);
            let text = serde_json::to_string_pretty(&sources)
                .map_err(|e| parse_error(&inventory.flatpak.cargo_sources, e))?;
            crate::write_file(&path, format!("{text}\n").as_bytes()).map_err(io(&path))?;
            Ok(format!("wrote {}", inventory.flatpak.cargo_sources))
        }
        _ => Err(Error::Usage(format!(
            "unexpected arguments to {task}: {}",
            args.join(" ")
        ))),
    }
}

/// `--name value` options and positional arguments.
#[derive(Debug, Default)]
struct Options {
    named: BTreeMap<String, String>,
    positional: Vec<String>,
}

impl Options {
    const NAMED: [&str; 7] = [
        "--bin-dir",
        "--out",
        "--gpg-home",
        "--key",
        "--fingerprint",
        "--install",
        "--mtime",
    ];

    fn parse(args: &[String]) -> Result<Self, Error> {
        let mut options = Self::default();
        let mut rest = args.iter();
        while let Some(arg) = rest.next() {
            if Self::NAMED.contains(&arg.as_str()) {
                let value = rest
                    .next()
                    .ok_or_else(|| Error::Usage(format!("`{arg}` needs a value")))?;
                options.named.insert(arg.clone(), value.clone());
            } else if arg.starts_with("--") {
                return Err(Error::Usage(format!("unknown option `{arg}`")));
            } else {
                options.positional.push(arg.clone());
            }
        }
        Ok(options)
    }

    fn value(&self, name: &str) -> Option<&str> {
        self.named.get(name).map(String::as_str)
    }

    fn required(&self, name: &str) -> Result<&str, Error> {
        self.value(name)
            .ok_or_else(|| Error::Usage(format!("`{name}` is required")))
    }

    /// The time every tarball member records: `--mtime`, else
    /// `SOURCE_DATE_EPOCH`, else the epoch, so a rebuild is byte-identical.
    fn mtime(&self) -> Result<u64, Error> {
        let value = self
            .value("--mtime")
            .map(str::to_owned)
            .or_else(|| std::env::var("SOURCE_DATE_EPOCH").ok());
        value.map_or(Ok(0), |v| {
            v.parse()
                .map_err(|_| Error::Usage(format!("`{v}` is not a Unix time for --mtime")))
        })
    }

    fn gpg(&self) -> gpg::Gpg {
        gpg::Gpg {
            program: None,
            home: self.value("--gpg-home").map(Into::into),
            key: self.value("--key").map(str::to_owned),
        }
    }
}

#[cfg(test)]
mod tests;
