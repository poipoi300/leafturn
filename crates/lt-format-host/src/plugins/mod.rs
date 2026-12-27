//! Plugin distribution (PLAN §§6.3, 6.7; RFC 176): discovery, manifests,
//! trust levels, capability review and loading of third-party providers.
//!
//! A plugin is a directory holding [`MANIFEST_FILE`], the payload the
//! manifest names and a [`LICENSE_FILE`], with an optional minisign
//! signature of the manifest in [`SIGNATURE_FILE`]. Discovering or
//! installing one only reads and copies files: nothing is compiled, loaded
//! or started until the user has approved the exact payload hash and the
//! grant it asks for, and a loaded plugin runs inside that grant.
//!
//! An approved payload is copied into a private, content-addressed store, so
//! an update that changes the payload or asks for more waits for review
//! while the approved copy keeps serving.

mod capability;
mod discovery;
mod index;
mod load;
mod manager;
mod manifest;
mod present;
mod settings;
mod stage;
mod state;
mod store;
mod trust;
#[cfg(feature = "wasm")]
mod validate;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use sha2::{Digest as _, Sha256};

pub use capability::{Capability, CapabilityError, Grant, GrantDiff, media_name, parse_media};
pub use discovery::{
    Conflict, Discovered, DiscoveryError, Invalid, MAX_LICENSE_BYTES, MAX_MANIFEST_BYTES,
    MAX_PAYLOAD_BYTES, MAX_SIGNATURE_BYTES, Root, RootKind, Roots, Scan, Shadowed, inspect, scan,
    system_root,
};
pub use index::{
    FetchPolicy, FileSource, INDEX_SCHEMA, Index, IndexEntry, IndexError, IndexSource,
    MAX_INDEX_BYTES, PackageSource, plain_https_url, verify_index,
};
pub use load::{
    Granted, Isolation, Loader, PluginError, RunningPlugins, StartedPlugin, WorkerBound,
    WorkerProbeError,
};
pub use manager::{
    Activation, ManagerConfig, ManagerError, OpenWithChoice, PendingReview, PluginDetail,
    PluginManager, PluginStatus, Problem, Review,
};
pub use manifest::{
    LICENSE_FILE, MANIFEST_FILE, MANIFEST_SCHEMA, Manifest, ManifestError, PluginKind,
    SIGNATURE_FILE,
};
pub use present::{banner, printable};
pub use settings::{
    MAX_SETTINGS, Resolved, SettingIssue, SettingKind, SettingSpec, SettingValue, SettingsError,
    SettingsSchema, ValueError,
};
pub use state::{Approval, OpenWith, PluginState, STATE_SCHEMA, StateError};
pub use store::{Store, StoreError};
pub use trust::{KeyOrigin, TrustError, TrustLevel, TrustStore, TrustedKey, Verdict};
#[cfg(feature = "wasm")]
pub use validate::{ConformanceReport, Fixture, Outcome, ValidationReport, conform, validate};

/// Creates a file beside the one it will be renamed to. Its name holds the
/// process ID and a counter, so no other call in this process or another
/// writes it, and it is created new, with `mode` on Unix, so it is never an
/// older file. A name already taken, by a dead process whose ID this one
/// reuses, is left alone and the next one tried.
fn create_partial(dir: &Path, stem: &str, mode: u32) -> std::io::Result<(PathBuf, std::fs::File)> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, mode);
    #[cfg(not(unix))]
    let _ = mode;
    let mut taken = None;
    for _ in 0..16 {
        let name = format!(
            ".{stem}.{}.{}.partial",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        let path = dir.join(name);
        match options.open(&path) {
            Ok(file) => return Ok((path, file)),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => taken = Some(error),
            Err(error) => return Err(error),
        }
    }
    Err(taken.expect("the loop ran"))
}

/// Creates `dir` and any missing parents, private to the user on Unix.
fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(dir)
}

/// The directory a file is renamed into, opened before the rename. On Unix
/// a rename survives a power loss only once its directory is synced; Windows
/// has no equivalent through `std`, and NTFS journals the rename.
struct Durable {
    #[cfg(unix)]
    dir: std::fs::File,
}

impl Durable {
    /// Opens `dir`, the current directory when it is empty, as the parent
    /// of a bare file name is. A directory that cannot be opened fails
    /// here, before anything has changed.
    fn open(dir: &Path) -> std::io::Result<Self> {
        let dir = if dir.as_os_str().is_empty() {
            Path::new(".")
        } else {
            dir
        };
        #[cfg(not(unix))]
        if !std::fs::metadata(dir)?.is_dir() {
            return Err(std::io::ErrorKind::NotADirectory.into());
        }
        Ok(Self {
            #[cfg(unix)]
            dir: std::fs::File::open(dir)?,
        })
    }

    /// Syncs the directory after the rename. The rename is the commit
    /// point: the new file is in effect from then on, so reporting a failed
    /// sync as a failed write would make callers roll back what the disk
    /// already holds. A failure here only risks the rename across a power
    /// loss.
    fn sync(self) {
        #[cfg(unix)]
        let _ = self.dir.sync_all();
    }
}

/// The SHA-256 of a payload: what an approval, a signed manifest and an
/// index entry pin.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PayloadHash([u8; 32]);

impl PayloadHash {
    /// Hashes `bytes`.
    #[must_use]
    pub fn of(bytes: &[u8]) -> Self {
        Self(Sha256::digest(bytes).into())
    }

    /// Reads 64 hexadecimal digits, in either case.
    #[must_use]
    pub fn parse(hex: &str) -> Option<Self> {
        let (pairs, []) = hex.as_bytes().as_chunks::<2>() else {
            return None;
        };
        if pairs.len() != 32 {
            return None;
        }
        let mut out = [0; 32];
        for (byte, [high, low]) in out.iter_mut().zip(pairs) {
            let digit = |ascii: u8| char::from(ascii).to_digit(16);
            *byte = u8::try_from((digit(*high)? << 4) | digit(*low)?).ok()?;
        }
        Some(Self(out))
    }

    /// The raw digest.
    #[must_use]
    pub const fn bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

impl From<[u8; 32]> for PayloadHash {
    fn from(digest: [u8; 32]) -> Self {
        Self(digest)
    }
}

impl std::fmt::Display for PayloadHash {
    /// Lower-case hexadecimal, as `sha256sum` prints it.
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0
            .iter()
            .try_for_each(|byte| write!(formatter, "{byte:02x}"))
    }
}

impl std::fmt::Debug for PayloadHash {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "PayloadHash({self})")
    }
}

#[cfg(any(test, feature = "testing"))]
pub mod testing;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bare_file_name_saves_into_the_current_directory() {
        // `Path::new("plugins.toml").parent()` is the empty path.
        let parent = Path::new("plugins.toml").parent().unwrap();
        assert!(Durable::open(parent).is_ok());
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("file");
        std::fs::write(&file, "").unwrap();
        assert!(Durable::open(&file.join("leafturn")).is_err());
    }

    #[test]
    fn payload_hashes_print_and_parse_as_sha256sum_hex() {
        let hash = PayloadHash::of(b"abc");
        let hex = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        assert_eq!(hash.to_string(), hex);
        assert_eq!(PayloadHash::parse(hex), Some(hash));
        assert_eq!(PayloadHash::parse(&hex.to_uppercase()), Some(hash));
        assert_eq!(format!("{hash:?}"), format!("PayloadHash({hex})"));
        assert_eq!(PayloadHash::from(*hash.bytes()), hash);
        for bad in [
            "",
            &hex[1..],
            &format!("{hex}0"),
            &hex.replacen('b', "g", 1),
        ] {
            assert_eq!(PayloadHash::parse(bad), None, "{bad}");
        }
    }
}
