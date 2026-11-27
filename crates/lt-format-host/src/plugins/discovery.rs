//! Plugin discovery (PLAN §6.7): the directories searched, their order, and
//! what one plugin directory must hold.
//!
//! Discovery opens regular files and reads them; it never compiles, maps as
//! code or starts anything. Symlinked, special or oversized files are
//! refused before they are read.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

#[cfg(unix)]
use cap_fs_ext::OpenOptionsSyncExt as _;
use cap_fs_ext::{FollowSymlinks, OpenOptionsFollowExt as _};
use cap_std::ambient_authority;
use cap_std::fs::{Dir, OpenOptions};
use sha2::{Digest as _, Sha256};

use super::PayloadHash;
use super::manifest::{LICENSE_FILE, MANIFEST_FILE, Manifest, ManifestError, SIGNATURE_FILE};

/// The largest manifest read.
pub const MAX_MANIFEST_BYTES: u64 = 64 << 10;
/// The largest payload hashed or copied.
pub const MAX_PAYLOAD_BYTES: u64 = 512 << 20;
/// The largest license read.
pub const MAX_LICENSE_BYTES: u64 = 1 << 20;
/// The largest signature read.
pub const MAX_SIGNATURE_BYTES: u64 = 4 << 10;

/// Where a plugin directory was found, in precedence order: an earlier kind
/// wins over a later one for the same provider ID.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum RootKind {
    /// A `--plugin-dir` given on the command line.
    CommandLine,
    /// `plugins/` beside the program, in portable mode.
    Portable,
    /// The user's data directory.
    User,
    /// The read-only system directory.
    System,
}

impl RootKind {
    /// What the plugin manager calls it.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::CommandLine => "Command line",
            Self::Portable => "Portable",
            Self::User => "User",
            Self::System => "System",
        }
    }
}

/// One directory searched for plugins.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Root {
    /// Its place in the order.
    pub kind: RootKind,
    /// The directory.
    pub path: PathBuf,
}

/// The directories searched, in PLAN §6.7 order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Roots(Vec<Root>);

impl Roots {
    /// `--plugin-dir` values in the order given, then the portable, user and
    /// system directories that exist for this launch.
    #[must_use]
    pub fn new(
        command_line: impl IntoIterator<Item = PathBuf>,
        portable: Option<PathBuf>,
        user: Option<PathBuf>,
        system: Option<PathBuf>,
    ) -> Self {
        let root = |kind| move |path| Root { kind, path };
        Self(
            command_line
                .into_iter()
                .map(root(RootKind::CommandLine))
                .chain(portable.map(root(RootKind::Portable)))
                .chain(user.map(root(RootKind::User)))
                .chain(system.map(root(RootKind::System)))
                .collect(),
        )
    }

    /// The directories in search order.
    pub fn iter(&self) -> impl Iterator<Item = &Root> {
        self.0.iter()
    }

    /// Where installs go: the portable directory in portable mode, otherwise
    /// the user's. Command-line and system directories are never written.
    #[must_use]
    pub fn install_root(&self) -> Option<&Root> {
        self.0
            .iter()
            .find(|root| root.kind == RootKind::Portable)
            .or_else(|| self.0.iter().find(|root| root.kind == RootKind::User))
    }
}

/// The platform's read-only system plugin directory.
#[must_use]
pub fn system_root() -> Option<PathBuf> {
    if cfg!(target_os = "windows") {
        std::env::var_os("ProgramData").map(|data| PathBuf::from(data).join("Leafturn\\Plugins"))
    } else if cfg!(target_os = "macos") {
        Some(PathBuf::from(
            "/Library/Application Support/Leafturn/Plugins",
        ))
    } else {
        Some(PathBuf::from("/usr/lib/leafturn/plugins"))
    }
}

/// A plugin directory whose files were read and checked.
#[derive(Clone, Debug, PartialEq)]
pub struct Discovered {
    /// The plugin directory.
    pub dir: PathBuf,
    /// The kind of root it was found in.
    pub root: RootKind,
    /// The parsed manifest.
    pub manifest: Manifest,
    /// The manifest exactly as read, which a signature covers.
    pub manifest_bytes: Vec<u8>,
    /// The payload's SHA-256.
    pub hash: PayloadHash,
    /// The payload's size.
    pub payload_bytes: u64,
    /// The manifest's minisign signature, if the directory has one.
    pub signature: Option<String>,
}

impl Discovered {
    /// Where the payload is.
    #[must_use]
    pub fn payload_path(&self) -> PathBuf {
        self.dir.join(&self.manifest.payload)
    }
}

/// Why a directory is not a usable plugin.
#[derive(Clone, Debug, PartialEq, thiserror::Error)]
pub enum DiscoveryError {
    /// A required file is absent.
    #[error("{0} is missing")]
    Missing(String),
    /// A file that is a symlink, directory or device rather than a regular
    /// file.
    #[error("{0} is not a regular file")]
    NotAFile(String),
    /// A file above its size limit.
    #[error("{file} is larger than {limit} bytes")]
    TooLarge {
        /// The file.
        file: String,
        /// The limit.
        limit: u64,
    },
    /// A read failed.
    #[error("{file} could not be read: {message}")]
    Io {
        /// The file or directory.
        file: String,
        /// The system's message.
        message: String,
    },
    /// A text file that is not UTF-8.
    #[error("{0} is not UTF-8")]
    NotUtf8(&'static str),
    /// A license file without text.
    #[error("{LICENSE_FILE} is empty")]
    EmptyLicense,
    /// The manifest breaks RFC 176.
    #[error("{MANIFEST_FILE}: {0}")]
    Manifest(ManifestError),
    /// The payload differs from the hash the manifest pins.
    #[error("the payload's SHA-256 is {actual}, but the manifest pins {declared}")]
    HashMismatch {
        /// What the manifest pins.
        declared: PayloadHash,
        /// What the payload hashes to.
        actual: PayloadHash,
    },
}

fn io_error(file: &str, error: &io::Error) -> DiscoveryError {
    DiscoveryError::Io {
        file: file.to_owned(),
        message: error.to_string(),
    }
}

/// Opens the folder `path`, whose own path may go through links, as a handle
/// that its files are opened relative to. Renaming or replacing the folder
/// afterwards changes nothing that is read through the handle.
pub(crate) fn open_folder(path: &Path) -> io::Result<Dir> {
    let path = if path.as_os_str().is_empty() {
        Path::new(".")
    } else {
        path
    };
    Dir::open_ambient_dir(path, ambient_authority())
}

/// Opens `path` if it is a regular file within `limit` bytes; `None` when
/// nothing is there. Several files of one folder are better opened through
/// [`open_folder`] and [`open_regular_in`], so they all come from the same
/// folder.
pub(crate) fn open_regular(
    path: &Path,
    file: &str,
    limit: u64,
) -> Result<Option<(File, u64)>, DiscoveryError> {
    let Some(name) = path.file_name() else {
        return Err(DiscoveryError::NotAFile(file.to_owned()));
    };
    let folder = match open_folder(path.parent().unwrap_or(Path::new("."))) {
        Ok(folder) => folder,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(io_error(file, &error)),
    };
    open_regular_in(&folder, name, file, limit)
}

/// Opens `name` in `folder` if it is a regular file within `limit` bytes;
/// `None` when nothing is there. A link in its place is refused and a FIFO
/// is not waited for, and what was checked may have been replaced since, so
/// what was opened is judged. On Windows a cloud or deduplicated file, which
/// is a reparse point that is still this file, is reopened to be read.
pub(crate) fn open_regular_in(
    folder: &Dir,
    name: impl AsRef<Path>,
    file: &str,
    limit: u64,
) -> Result<Option<(File, u64)>, DiscoveryError> {
    let name = name.as_ref();
    let metadata = match folder.symlink_metadata(name) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(io_error(file, &error)),
    };
    if !metadata.is_file() {
        return Err(DiscoveryError::NotAFile(file.to_owned()));
    }
    if metadata.len() > limit {
        return Err(DiscoveryError::TooLarge {
            file: file.to_owned(),
            limit,
        });
    }
    let handle = open_nofollow(folder, name).map_err(|error| io_error(file, &error))?;
    let opened = handle.metadata().map_err(|error| io_error(file, &error))?;
    if !opened.is_file() {
        return Err(DiscoveryError::NotAFile(file.to_owned()));
    }
    if opened.len() > limit {
        return Err(DiscoveryError::TooLarge {
            file: file.to_owned(),
            limit,
        });
    }
    #[cfg(windows)]
    if is_reparse_point(&opened) {
        use cap_fs_ext::Reopen as _;
        // The open handle already showed this is no redirect: let the cloud
        // provider hydrate this same object when its data is read.
        let mut options = OpenOptions::new();
        options.read(true).follow(FollowSymlinks::Yes);
        let reopened = handle
            .reopen(&options)
            .map_err(|error| io_error(file, &error))?;
        let len = reopened
            .metadata()
            .map_err(|error| io_error(file, &error))?
            .len();
        if len > limit {
            return Err(DiscoveryError::TooLarge {
                file: file.to_owned(),
                limit,
            });
        }
        return Ok(Some((reopened, len)));
    }
    Ok(Some((handle, opened.len())))
}

/// Opens `name` in `folder` for reading without following a link in its
/// place or waiting for a FIFO's writer.
fn open_nofollow(folder: &Dir, name: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true).follow(FollowSymlinks::No);
    #[cfg(unix)]
    options.nonblock(true);
    folder
        .open_with(name, &options)
        .map(cap_std::fs::File::into_std)
}

#[cfg(windows)]
fn is_reparse_point(metadata: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt as _;
    /// `FILE_ATTRIBUTE_REPARSE_POINT`.
    const REPARSE_POINT: u32 = 0x0400;
    metadata.file_attributes() & REPARSE_POINT != 0
}

/// Reads at most `limit` bytes of a regular file; `None` when it is absent.
pub(crate) fn read_optional(
    path: &Path,
    file: &str,
    limit: u64,
) -> Result<Option<Vec<u8>>, DiscoveryError> {
    open_regular(path, file, limit)?
        .map(|(handle, _)| read_handle(handle, file, limit))
        .transpose()
}

fn read_optional_in(
    folder: &Dir,
    name: &str,
    limit: u64,
) -> Result<Option<Vec<u8>>, DiscoveryError> {
    open_regular_in(folder, name, name, limit)?
        .map(|(handle, _)| read_handle(handle, name, limit))
        .transpose()
}

fn read_required_in(folder: &Dir, name: &str, limit: u64) -> Result<Vec<u8>, DiscoveryError> {
    read_optional_in(folder, name, limit)?.ok_or_else(|| DiscoveryError::Missing(name.to_owned()))
}

fn read_handle(handle: File, file: &str, limit: u64) -> Result<Vec<u8>, DiscoveryError> {
    let mut bytes = Vec::new();
    handle
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| io_error(file, &error))?;
    if bytes.len() as u64 > limit {
        return Err(DiscoveryError::TooLarge {
            file: file.to_owned(),
            limit,
        });
    }
    Ok(bytes)
}

/// Streams a regular file of at most `limit` bytes through SHA-256.
pub(crate) fn hash_file(
    path: &Path,
    file: &str,
    limit: u64,
) -> Result<(PayloadHash, u64), DiscoveryError> {
    let (handle, _) =
        open_regular(path, file, limit)?.ok_or_else(|| DiscoveryError::Missing(file.to_owned()))?;
    hash_handle(handle, file, limit)
}

fn hash_file_in(
    folder: &Dir,
    name: &str,
    limit: u64,
) -> Result<(PayloadHash, u64), DiscoveryError> {
    let (handle, _) = open_regular_in(folder, name, name, limit)?
        .ok_or_else(|| DiscoveryError::Missing(name.to_owned()))?;
    hash_handle(handle, name, limit)
}

fn hash_handle(handle: File, file: &str, limit: u64) -> Result<(PayloadHash, u64), DiscoveryError> {
    let mut hasher = Sha256::new();
    let mut reader = handle.take(limit + 1);
    let mut buffer = vec![0; 64 << 10];
    let mut total = 0_u64;
    loop {
        let read = reader
            .read(&mut buffer)
            .map_err(|error| io_error(file, &error))?;
        if read == 0 {
            break;
        }
        total += read as u64;
        hasher.update(&buffer[..read]);
    }
    if total > limit {
        return Err(DiscoveryError::TooLarge {
            file: file.to_owned(),
            limit,
        });
    }
    Ok((
        PayloadHash::from(<[u8; 32]>::from(hasher.finalize())),
        total,
    ))
}

/// Reads and checks one plugin directory: its manifest, its license and its
/// payload's hash, and its signature if it has one. The directory is opened
/// once and every file is read from that handle, so replacing the directory
/// meanwhile cannot mix two plugins.
///
/// # Errors
///
/// The first file that is missing, unreadable or broken.
pub fn inspect(dir: &Path, root: RootKind) -> Result<Discovered, DiscoveryError> {
    let folder = open_folder(dir).map_err(|error| match error.kind() {
        io::ErrorKind::NotFound => DiscoveryError::Missing(MANIFEST_FILE.to_owned()),
        _ => io_error(MANIFEST_FILE, &error),
    })?;
    let manifest_bytes = read_required_in(&folder, MANIFEST_FILE, MAX_MANIFEST_BYTES)?;
    let text =
        std::str::from_utf8(&manifest_bytes).map_err(|_| DiscoveryError::NotUtf8(MANIFEST_FILE))?;
    let manifest = Manifest::parse(text).map_err(DiscoveryError::Manifest)?;
    let license = read_required_in(&folder, LICENSE_FILE, MAX_LICENSE_BYTES)?;
    if license.iter().all(u8::is_ascii_whitespace) {
        return Err(DiscoveryError::EmptyLicense);
    }
    let (hash, payload_bytes) = hash_file_in(&folder, &manifest.payload, MAX_PAYLOAD_BYTES)?;
    if let Some(declared) = manifest.sha256
        && declared != hash
    {
        return Err(DiscoveryError::HashMismatch {
            declared,
            actual: hash,
        });
    }
    let signature = read_optional_in(&folder, SIGNATURE_FILE, MAX_SIGNATURE_BYTES)?
        .map(|bytes| String::from_utf8(bytes).map_err(|_| DiscoveryError::NotUtf8(SIGNATURE_FILE)))
        .transpose()?;
    Ok(Discovered {
        dir: dir.to_owned(),
        root,
        manifest,
        manifest_bytes,
        hash,
        payload_bytes,
        signature,
    })
}

/// A plugin a higher-precedence directory overrides.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shadowed {
    /// The provider ID.
    pub id: String,
    /// The overridden directory.
    pub dir: PathBuf,
    /// Its root.
    pub root: RootKind,
    /// The directory that wins.
    pub by: PathBuf,
}

/// Directories in one root that claim one provider ID. Neither is chosen
/// silently, and lower roots do not stand in for them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Conflict {
    /// The provider ID.
    pub id: String,
    /// The root they share.
    pub root: RootKind,
    /// The directories, in name order.
    pub dirs: Vec<PathBuf>,
}

/// A directory that is not a usable plugin.
#[derive(Clone, Debug, PartialEq)]
pub struct Invalid {
    /// The directory.
    pub dir: PathBuf,
    /// Its root.
    pub root: RootKind,
    /// Why it is unusable.
    pub error: DiscoveryError,
}

/// Everything one pass over the roots found.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Scan {
    /// One plugin per provider ID, in ID order.
    pub plugins: Vec<Discovered>,
    /// Plugins overridden by a higher-precedence directory.
    pub shadowed: Vec<Shadowed>,
    /// Provider IDs claimed twice within one root.
    pub conflicts: Vec<Conflict>,
    /// Directories that are not usable plugins.
    pub invalid: Vec<Invalid>,
}

/// The plugin directories under `root`, in name order. A command-line root
/// may also be one plugin directory itself.
fn plugin_dirs(root: &Root, invalid: &mut Vec<Invalid>) -> Vec<PathBuf> {
    if root.kind == RootKind::CommandLine && root.path.join(MANIFEST_FILE).exists() {
        return vec![root.path.clone()];
    }
    let entries = match fs::read_dir(&root.path) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Vec::new(),
        Err(error) => {
            invalid.push(Invalid {
                dir: root.path.clone(),
                root: root.kind,
                error: io_error(&root.path.display().to_string(), &error),
            });
            return Vec::new();
        }
    };
    let mut dirs: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .filter(|entry| !entry.file_name().to_string_lossy().starts_with('.'))
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .collect();
    dirs.sort();
    dirs
}

/// Searches `roots` in order. A provider ID found in an earlier root
/// shadows later ones; two directories with one ID in the same root
/// conflict and neither is used.
#[must_use]
pub fn scan(roots: &Roots) -> Scan {
    let mut scan = Scan::default();
    // Each claimed ID and the directory that claimed it.
    let mut claimed: BTreeMap<String, PathBuf> = BTreeMap::new();
    for root in roots.iter() {
        let mut here: BTreeMap<String, Vec<Discovered>> = BTreeMap::new();
        for dir in plugin_dirs(root, &mut scan.invalid) {
            match inspect(&dir, root.kind) {
                Ok(plugin) => here
                    .entry(plugin.manifest.id.clone())
                    .or_default()
                    .push(plugin),
                Err(error) => scan.invalid.push(Invalid {
                    dir,
                    root: root.kind,
                    error,
                }),
            }
        }
        for (id, mut found) in here {
            if let Some(by) = claimed.get(&id) {
                scan.shadowed
                    .extend(found.into_iter().map(|plugin| Shadowed {
                        id: id.clone(),
                        dir: plugin.dir,
                        root: root.kind,
                        by: by.clone(),
                    }));
                continue;
            }
            claimed.insert(id.clone(), found[0].dir.clone());
            if found.len() > 1 {
                scan.conflicts.push(Conflict {
                    id,
                    root: root.kind,
                    dirs: found.into_iter().map(|plugin| plugin.dir).collect(),
                });
                continue;
            }
            scan.plugins.extend(found.pop());
        }
    }
    scan.plugins
        .sort_by(|left, right| left.manifest.id.cmp(&right.manifest.id));
    scan
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::plugins::manifest::tests::wasm_manifest;

    /// Writes a plugin directory with `manifest`, a license and `payload`.
    pub(crate) fn plugin(dir: &Path, manifest: &str, payload_name: &str, payload: &[u8]) {
        fs::create_dir_all(dir).unwrap();
        fs::write(dir.join(MANIFEST_FILE), manifest).unwrap();
        fs::write(dir.join(LICENSE_FILE), "MIT License\n").unwrap();
        fs::write(dir.join(payload_name), payload).unwrap();
    }

    pub(crate) fn wasm_plugin(dir: &Path, id: &str, payload: &[u8]) {
        plugin(
            dir,
            &wasm_manifest(id, "plugin.wasm"),
            "plugin.wasm",
            payload,
        );
    }

    #[test]
    fn roots_follow_the_plan_order_and_installs_prefer_portable() {
        let roots = Roots::new(
            [PathBuf::from("/a"), PathBuf::from("/b")],
            Some("/portable".into()),
            Some("/user".into()),
            Some("/system".into()),
        );
        let kinds: Vec<_> = roots.iter().map(|root| root.kind).collect();
        assert_eq!(
            kinds,
            [
                RootKind::CommandLine,
                RootKind::CommandLine,
                RootKind::Portable,
                RootKind::User,
                RootKind::System
            ]
        );
        assert_eq!(roots.install_root().unwrap().path, Path::new("/portable"));
        let user = Roots::new([], None, Some("/user".into()), Some("/system".into()));
        assert_eq!(user.install_root().unwrap().kind, RootKind::User);
        assert_eq!(
            Roots::new([], None, None, Some("/system".into())).install_root(),
            None
        );
        let labels: Vec<_> = kinds.iter().map(|kind| kind.label()).collect();
        assert_eq!(labels[1..], ["Command line", "Portable", "User", "System"]);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_system_plugins_live_beside_other_architecture_dependent_files() {
        assert_eq!(
            system_root(),
            Some(PathBuf::from("/usr/lib/leafturn/plugins"))
        );
    }

    #[test]
    fn a_plugin_directory_is_read_and_its_payload_hashed() {
        let dir = tempfile::tempdir().unwrap();
        wasm_plugin(dir.path(), "org.example.a", b"payload");
        let found = inspect(dir.path(), RootKind::User).unwrap();
        assert_eq!(found.manifest.id, "org.example.a");
        assert_eq!(found.hash, PayloadHash::of(b"payload"));
        assert_eq!(found.payload_bytes, 7);
        assert_eq!(found.signature, None);
        assert_eq!(found.payload_path(), dir.path().join("plugin.wasm"));
        assert_eq!(
            found.manifest_bytes,
            fs::read(dir.path().join(MANIFEST_FILE)).unwrap()
        );
        fs::write(dir.path().join(SIGNATURE_FILE), "signature").unwrap();
        assert_eq!(
            inspect(dir.path(), RootKind::User)
                .unwrap()
                .signature
                .as_deref(),
            Some("signature")
        );
    }

    #[test]
    fn broken_plugin_directories_say_what_is_wrong() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path();
        let error = |path: &Path| inspect(path, RootKind::User).unwrap_err().to_string();
        assert_eq!(error(path), "leafturn-plugin.toml is missing");
        wasm_plugin(path, "org.example.a", b"payload");

        fs::write(path.join(LICENSE_FILE), " \n").unwrap();
        assert_eq!(error(path), "LICENSE is empty");
        fs::remove_file(path.join(LICENSE_FILE)).unwrap();
        assert_eq!(error(path), "LICENSE is missing");
        fs::create_dir(path.join(LICENSE_FILE)).unwrap();
        assert_eq!(error(path), "LICENSE is not a regular file");
        fs::remove_dir(path.join(LICENSE_FILE)).unwrap();
        fs::write(path.join(LICENSE_FILE), "MIT\n").unwrap();

        fs::remove_file(path.join("plugin.wasm")).unwrap();
        assert_eq!(error(path), "plugin.wasm is missing");
        fs::write(path.join("plugin.wasm"), b"payload").unwrap();

        let pinned = wasm_manifest("org.example.a", "plugin.wasm").replace(
            "license = \"MIT\"",
            &format!(
                "license = \"MIT\"\nsha256 = \"{}\"",
                PayloadHash::of(b"other")
            ),
        );
        fs::write(path.join(MANIFEST_FILE), &pinned).unwrap();
        assert!(
            error(path).starts_with("the payload's SHA-256 is "),
            "{}",
            error(path)
        );

        fs::write(path.join(MANIFEST_FILE), b"\xff\xfe").unwrap();
        assert_eq!(error(path), "leafturn-plugin.toml is not UTF-8");
        fs::write(path.join(MANIFEST_FILE), "schema = 1").unwrap();
        assert!(
            error(path).starts_with("leafturn-plugin.toml: "),
            "{}",
            error(path)
        );
        fs::write(
            path.join(MANIFEST_FILE),
            " ".repeat(usize::try_from(MAX_MANIFEST_BYTES).unwrap() + 1),
        )
        .unwrap();
        assert_eq!(
            error(path),
            "leafturn-plugin.toml is larger than 65536 bytes"
        );

        fs::write(
            path.join(MANIFEST_FILE),
            wasm_manifest("org.example.a", "plugin.wasm"),
        )
        .unwrap();
        fs::write(path.join(SIGNATURE_FILE), b"\xff").unwrap();
        assert_eq!(error(path), "leafturn-plugin.toml.minisig is not UTF-8");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn symlinked_and_special_files_are_refused_unread() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let outside = dir.path().join("outside.wasm");
        fs::write(&outside, b"secret").unwrap();
        let plugin_dir = dir.path().join("plugin");
        wasm_plugin(&plugin_dir, "org.example.a", b"payload");
        fs::remove_file(plugin_dir.join("plugin.wasm")).unwrap();
        symlink(&outside, plugin_dir.join("plugin.wasm")).unwrap();
        assert_eq!(
            inspect(&plugin_dir, RootKind::User).unwrap_err(),
            DiscoveryError::NotAFile("plugin.wasm".into())
        );
        fs::remove_file(plugin_dir.join("plugin.wasm")).unwrap();
        rustix::fs::mknodat(
            rustix::fs::CWD,
            plugin_dir.join("plugin.wasm"),
            rustix::fs::FileType::Fifo,
            rustix::fs::Mode::RUSR | rustix::fs::Mode::WUSR,
            0,
        )
        .unwrap();
        assert_eq!(
            inspect(&plugin_dir, RootKind::User).unwrap_err(),
            DiscoveryError::NotAFile("plugin.wasm".into()),
            "a FIFO would block a read"
        );
        // Swapped in after the check, a FIFO opens at once and a symlink not
        // at all, so neither is read.
        let folder = open_folder(&plugin_dir).unwrap();
        let fifo = open_nofollow(&folder, Path::new("plugin.wasm")).unwrap();
        assert!(!fifo.metadata().unwrap().is_file());
        fs::remove_file(plugin_dir.join("plugin.wasm")).unwrap();
        symlink(&outside, plugin_dir.join("plugin.wasm")).unwrap();
        assert!(open_nofollow(&folder, Path::new("plugin.wasm")).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn every_file_comes_from_the_folder_that_was_opened() {
        let dir = tempfile::tempdir().unwrap();
        let plugin_dir = dir.path().join("plugin");
        wasm_plugin(&plugin_dir, "org.example.a", b"first");
        let folder = open_folder(&plugin_dir).unwrap();
        // The folder is replaced by another plugin after it was opened.
        fs::rename(&plugin_dir, dir.path().join("moved")).unwrap();
        wasm_plugin(&plugin_dir, "org.example.b", b"second");
        let manifest = read_required_in(&folder, MANIFEST_FILE, MAX_MANIFEST_BYTES).unwrap();
        assert!(
            String::from_utf8(manifest)
                .unwrap()
                .contains("org.example.a")
        );
        let (hash, _) = hash_file_in(&folder, "plugin.wasm", MAX_PAYLOAD_BYTES).unwrap();
        assert_eq!(hash, PayloadHash::of(b"first"));
        assert_eq!(
            inspect(&plugin_dir, RootKind::User).unwrap().hash,
            PayloadHash::of(b"second")
        );
    }

    #[test]
    fn a_name_that_leaves_the_folder_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let plugin_dir = dir.path().join("plugin");
        wasm_plugin(&plugin_dir, "org.example.a", b"payload");
        fs::write(dir.path().join("outside.wasm"), b"secret").unwrap();
        let folder = open_folder(&plugin_dir).unwrap();
        for name in ["../outside.wasm", "/etc/passwd", "sub/../../outside.wasm"] {
            assert!(
                matches!(
                    open_regular_in(&folder, name, "payload", 100),
                    Err(DiscoveryError::Io { .. } | DiscoveryError::NotAFile(_)) | Ok(None)
                ),
                "{name}"
            );
        }
        assert_eq!(
            open_regular_in(&folder, "../outside.wasm", "payload", 100)
                .map(|opened| opened.is_some()),
            Err(DiscoveryError::Io {
                file: "payload".into(),
                message: "a path led outside of the filesystem".into()
            })
        );
    }

    #[test]
    fn a_missing_folder_is_a_missing_manifest_and_a_file_is_not_a_folder() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            inspect(&dir.path().join("absent"), RootKind::User).unwrap_err(),
            DiscoveryError::Missing(MANIFEST_FILE.into())
        );
        assert!(
            open_regular(&dir.path().join("absent/file"), "f", 1)
                .unwrap()
                .is_none()
        );
        fs::write(dir.path().join("file"), "x").unwrap();
        assert!(matches!(
            inspect(&dir.path().join("file"), RootKind::User).unwrap_err(),
            DiscoveryError::Io { .. }
        ));
        assert_eq!(
            open_regular(Path::new("/"), "root", 1).unwrap_err(),
            DiscoveryError::NotAFile("root".into())
        );
    }

    #[test]
    fn hashing_stops_at_the_payload_limit() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("big");
        fs::write(&path, [0_u8; 32]).unwrap();
        assert_eq!(
            hash_file(&path, "big", 16).unwrap_err(),
            DiscoveryError::TooLarge {
                file: "big".into(),
                limit: 16
            }
        );
        assert_eq!(hash_file(&path, "big", 32).unwrap().1, 32);
    }

    #[test]
    fn earlier_roots_shadow_later_ones_and_same_root_duplicates_conflict() {
        let base = tempfile::tempdir().unwrap();
        let (cli, user, system) = (
            base.path().join("cli"),
            base.path().join("user"),
            base.path().join("system"),
        );
        wasm_plugin(&cli.join("a-dev"), "org.example.a", b"dev");
        wasm_plugin(&user.join("a"), "org.example.a", b"user");
        wasm_plugin(&user.join("b1"), "org.example.b", b"one");
        wasm_plugin(&user.join("b2"), "org.example.b", b"two");
        wasm_plugin(&system.join("b"), "org.example.b", b"system");
        wasm_plugin(&system.join("c"), "org.example.c", b"system");
        fs::create_dir_all(user.join("stray")).unwrap();
        fs::create_dir_all(user.join(".hidden")).unwrap();
        fs::write(user.join("notes.txt"), "not a plugin").unwrap();
        let roots = Roots::new(
            [cli.clone()],
            None,
            Some(user.clone()),
            Some(system.clone()),
        );
        let scan = scan(&roots);
        let found: Vec<_> = scan
            .plugins
            .iter()
            .map(|plugin| (plugin.manifest.id.as_str(), plugin.dir.clone()))
            .collect();
        assert_eq!(
            found,
            [
                ("org.example.a", cli.join("a-dev")),
                ("org.example.c", system.join("c"))
            ]
        );
        assert_eq!(
            scan.shadowed,
            [
                Shadowed {
                    id: "org.example.a".into(),
                    dir: user.join("a"),
                    root: RootKind::User,
                    by: cli.join("a-dev"),
                },
                Shadowed {
                    id: "org.example.b".into(),
                    dir: system.join("b"),
                    root: RootKind::System,
                    by: user.join("b1"),
                },
            ]
        );
        assert_eq!(
            scan.conflicts,
            [Conflict {
                id: "org.example.b".into(),
                root: RootKind::User,
                dirs: vec![user.join("b1"), user.join("b2")],
            }]
        );
        assert_eq!(scan.invalid.len(), 1);
        assert_eq!(scan.invalid[0].dir, user.join("stray"));
        assert_eq!(
            scan.invalid[0].error,
            DiscoveryError::Missing(MANIFEST_FILE.into())
        );
    }

    #[test]
    fn a_command_line_root_may_be_one_plugin_and_missing_roots_are_empty() {
        let base = tempfile::tempdir().unwrap();
        wasm_plugin(base.path(), "org.example.solo", b"solo");
        let roots = Roots::new(
            [base.path().to_owned()],
            None,
            Some(base.path().join("absent")),
            None,
        );
        let scan = scan(&roots);
        assert_eq!(scan.plugins.len(), 1);
        assert_eq!(scan.plugins[0].root, RootKind::CommandLine);
        assert!(scan.invalid.is_empty());
    }

    #[test]
    fn an_unreadable_root_is_reported() {
        let base = tempfile::tempdir().unwrap();
        let file = base.path().join("file");
        fs::write(&file, "").unwrap();
        let scan = scan(&Roots::new([], None, Some(file.clone()), None));
        assert_eq!(scan.invalid.len(), 1);
        assert_eq!(scan.invalid[0].dir, file);
        assert!(matches!(scan.invalid[0].error, DiscoveryError::Io { .. }));
    }
}
