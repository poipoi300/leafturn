//! The approved-payload store: a private, content-addressed copy of every
//! payload the user approved, named by its SHA-256.
//!
//! Plugins load from here, never from their plugin directory, so replacing a
//! plugin's files cannot change what runs: an update waits for review while
//! the approved copy keeps serving. Every read re-hashes the bytes.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use super::PayloadHash;
use super::discovery::{DiscoveryError, MAX_PAYLOAD_BYTES, hash_file, open_regular};

/// Why the store could not admit or serve a payload.
#[derive(Clone, Debug, PartialEq, thiserror::Error)]
pub enum StoreError {
    /// No approved copy of this payload is stored.
    #[error("no approved copy of payload {0} is stored")]
    Missing(PayloadHash),
    /// The bytes no longer hash to their name or to the approval.
    #[error("payload {expected} now hashes to {actual}")]
    Changed {
        /// The approved hash.
        expected: PayloadHash,
        /// What the bytes hash to.
        actual: PayloadHash,
    },
    /// Reading the source or writing the copy failed.
    #[error("{0}")]
    Io(String),
}

impl From<DiscoveryError> for StoreError {
    fn from(error: DiscoveryError) -> Self {
        Self::Io(error.to_string())
    }
}

fn io(error: &io::Error) -> StoreError {
    StoreError::Io(error.to_string())
}

/// The approved-payload store under one private directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Store {
    dir: PathBuf,
}

impl Store {
    /// A store in `dir`, created on first admission. The directory must be
    /// private to the application.
    #[must_use]
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    /// Where the copy of `hash` lives.
    #[must_use]
    pub fn path(&self, hash: PayloadHash) -> PathBuf {
        self.dir.join(hash.to_string())
    }

    /// Whether a copy of `hash` is stored.
    #[must_use]
    pub fn contains(&self, hash: PayloadHash) -> bool {
        self.path(hash).is_file()
    }

    /// Copies `source` in under its hash after checking that it hashes to
    /// `expected`, and marks a native payload executable. Admitting a stored
    /// payload again keeps the copy. Nothing is executed.
    ///
    /// # Errors
    ///
    /// [`StoreError::Changed`] when the source no longer hashes to
    /// `expected`, otherwise the IO failure.
    pub fn admit(
        &self,
        source: &Path,
        expected: PayloadHash,
        executable: bool,
    ) -> Result<PathBuf, StoreError> {
        let target = self.path(expected);
        if self.verified_path(expected).is_ok() {
            return Ok(target);
        }
        let (handle, _) = open_regular(source, "payload", MAX_PAYLOAD_BYTES)?
            .ok_or_else(|| StoreError::Io(format!("{} is missing", source.display())))?;
        super::create_private_dir(&self.dir).map_err(|error| io(&error))?;
        let durable = super::Durable::open(&self.dir).map_err(|error| io(&error))?;
        let (partial, mut file) = super::create_partial(
            &self.dir,
            &expected.to_string(),
            if executable { 0o700 } else { 0o600 },
        )
        .map_err(|error| io(&error))?;
        let copied = io::copy(
            &mut io::Read::take(handle, MAX_PAYLOAD_BYTES + 1),
            &mut file,
        )
        .and_then(|_| file.flush())
        .and_then(|()| file.sync_all());
        drop(file);
        let copied = copied.and_then(|()| set_executable(&partial, executable));
        let result = copied.map_err(|error| io(&error)).and_then(|()| {
            // The copy, not the source, is what will run.
            let (actual, _) = hash_file(&partial, "payload", MAX_PAYLOAD_BYTES)?;
            if actual == expected {
                fs::rename(&partial, &target).map_err(|error| io(&error))
            } else {
                Err(StoreError::Changed { expected, actual })
            }
        });
        if result.is_err() {
            let _ = fs::remove_file(&partial);
        } else {
            durable.sync();
        }
        result.map(|()| target)
    }

    /// The stored payload's bytes, after checking they still hash to `hash`.
    ///
    /// # Errors
    ///
    /// [`StoreError::Missing`] or [`StoreError::Changed`].
    pub fn read(&self, hash: PayloadHash) -> Result<Vec<u8>, StoreError> {
        let path = self.path(hash);
        let Some((handle, _)) = open_regular(&path, "payload", MAX_PAYLOAD_BYTES)? else {
            return Err(StoreError::Missing(hash));
        };
        let mut bytes = Vec::new();
        io::Read::read_to_end(&mut io::Read::take(handle, MAX_PAYLOAD_BYTES), &mut bytes)
            .map_err(|error| io(&error))?;
        let actual = PayloadHash::of(&bytes);
        if actual != hash {
            return Err(StoreError::Changed {
                expected: hash,
                actual,
            });
        }
        Ok(bytes)
    }

    /// The stored payload, checked against `hash` as it is copied into a
    /// sealed in-memory file that nothing can change afterwards. A native
    /// worker starts, and restarts, from it, so it runs exactly the bytes
    /// that were checked, whatever happens to the store meanwhile.
    ///
    /// # Errors
    ///
    /// [`StoreError::Missing`] or [`StoreError::Changed`], or the failure to
    /// make the sealed copy.
    #[cfg(all(
        target_os = "linux",
        target_pointer_width = "64",
        target_endian = "little",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ))]
    pub(crate) fn sealed(&self, hash: PayloadHash) -> Result<std::os::fd::OwnedFd, StoreError> {
        use rustix::fs::{MemfdFlags, SealFlags, fcntl_add_seals, memfd_create};
        use sha2::Digest as _;

        const NAME: &str = "leafturn-plugin";
        let Some((handle, _)) = open_regular(&self.path(hash), "payload", MAX_PAYLOAD_BYTES)?
        else {
            return Err(StoreError::Missing(hash));
        };
        let flags = MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING;
        // Kernels before 6.3 do not know MFD_EXEC; every memfd runs there.
        let memfd = match memfd_create(NAME, flags | MemfdFlags::EXEC) {
            Err(rustix::io::Errno::INVAL) => memfd_create(NAME, flags),
            created => created,
        }
        .map_err(|error| io(&error.into()))?;
        let mut copy = Hashing {
            inner: fs::File::from(memfd),
            digest: sha2::Sha256::new(),
        };
        io::copy(&mut io::Read::take(handle, MAX_PAYLOAD_BYTES), &mut copy)
            .and_then(|_| copy.flush())
            .map_err(|error| io(&error))?;
        let actual = PayloadHash::from(<[u8; 32]>::from(copy.digest.finalize()));
        if actual != hash {
            return Err(StoreError::Changed {
                expected: hash,
                actual,
            });
        }
        fcntl_add_seals(
            &copy.inner,
            SealFlags::SEAL | SealFlags::SHRINK | SealFlags::GROW | SealFlags::WRITE,
        )
        .map_err(|error| io(&error.into()))?;
        // The worker host puts the connection on `WORKER_FD` in the child
        // before exec, which would replace a copy that sat on that number.
        rustix::io::fcntl_dupfd_cloexec(&copy.inner, lt_format_api::wire::WORKER_FD + 1)
            .map_err(|error| io(&error.into()))
    }

    /// The stored payload's path, after checking it still hashes to `hash`.
    fn verified_path(&self, hash: PayloadHash) -> Result<PathBuf, StoreError> {
        let path = self.path(hash);
        if !path.is_file() {
            return Err(StoreError::Missing(hash));
        }
        let (actual, _) = hash_file(&path, "payload", MAX_PAYLOAD_BYTES)?;
        if actual == hash {
            Ok(path)
        } else {
            Err(StoreError::Changed {
                expected: hash,
                actual,
            })
        }
    }

    /// Removes every stored payload outside `keep`, returning how many went.
    ///
    /// # Errors
    ///
    /// The first IO failure.
    pub fn retain(&self, keep: &[PayloadHash]) -> Result<usize, StoreError> {
        let entries = match fs::read_dir(&self.dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(0),
            Err(error) => return Err(io(&error)),
        };
        let mut removed = 0;
        for entry in entries {
            let entry = entry.map_err(|error| io(&error))?;
            let name = entry.file_name();
            let kept = name
                .to_str()
                .and_then(PayloadHash::parse)
                .is_some_and(|hash| keep.contains(&hash));
            if !kept && entry.file_type().map_err(|error| io(&error))?.is_file() {
                fs::remove_file(entry.path()).map_err(|error| io(&error))?;
                removed += 1;
            }
        }
        Ok(removed)
    }
}

/// Hashes the bytes it writes on to `inner`.
#[cfg(all(
    target_os = "linux",
    target_pointer_width = "64",
    target_endian = "little",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
struct Hashing<W> {
    inner: W,
    digest: sha2::Sha256,
}

#[cfg(all(
    target_os = "linux",
    target_pointer_width = "64",
    target_endian = "little",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
impl<W: Write> Write for Hashing<W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        use sha2::Digest as _;

        let written = self.inner.write(bytes)?;
        self.digest.update(&bytes[..written]);
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

#[cfg(unix)]
fn set_executable(path: &Path, executable: bool) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    fs::set_permissions(
        path,
        fs::Permissions::from_mode(if executable { 0o700 } else { 0o600 }),
    )
}

#[cfg(not(unix))]
fn set_executable(_: &Path, _: bool) -> io::Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn admitted_payloads_are_served_by_hash_and_rehashed_on_every_read() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("plugin.wasm");
        fs::write(&source, b"approved").unwrap();
        let store = Store::new(dir.path().join("store"));
        let hash = PayloadHash::of(b"approved");
        assert!(!store.contains(hash));
        assert_eq!(store.read(hash), Err(StoreError::Missing(hash)));
        assert_eq!(store.verified_path(hash), Err(StoreError::Missing(hash)));
        let path = store.admit(&source, hash, false).unwrap();
        assert_eq!(path, store.path(hash));
        assert!(store.contains(hash));
        // The plugin directory changing does not change the stored copy.
        fs::write(&source, b"updated").unwrap();
        assert_eq!(store.read(hash).unwrap(), b"approved");
        assert_eq!(
            store.admit(&source, hash, false).unwrap(),
            path,
            "already stored"
        );
        fs::write(&path, b"tampered").unwrap();
        let changed = StoreError::Changed {
            expected: hash,
            actual: PayloadHash::of(b"tampered"),
        };
        assert_eq!(store.read(hash), Err(changed.clone()));
        assert_eq!(store.verified_path(hash), Err(changed));
    }

    #[cfg(all(
        target_os = "linux",
        target_pointer_width = "64",
        target_endian = "little",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ))]
    #[test]
    fn a_sealed_copy_runs_the_checked_bytes_and_nothing_changes_it() {
        use std::os::fd::AsRawFd as _;
        use std::os::unix::process::CommandExt as _;

        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path().join("store"));
        // An executable that exits at once.
        let program = fs::read("/bin/true").unwrap();
        let source = dir.path().join("worker");
        fs::write(&source, &program).unwrap();
        let hash = PayloadHash::of(&program);
        assert_eq!(store.sealed(hash).err(), Some(StoreError::Missing(hash)));
        let stored = store.admit(&source, hash, true).unwrap();
        let sealed = store.sealed(hash).unwrap();
        assert!(
            sealed.as_raw_fd() > lt_format_api::wire::WORKER_FD,
            "clear of the number the worker's connection takes"
        );
        // Replacing the stored file afterwards does not reach the copy.
        fs::write(&stored, b"#!/bin/sh\nexit 1\n").unwrap();
        let path = format!("/proc/self/fd/{}", sealed.as_raw_fd());
        assert_eq!(fs::read(&path).unwrap(), program);
        // Named `true` for multi-call builds of coreutils or BusyBox.
        let status = std::process::Command::new(&path)
            .arg0("true")
            .status()
            .unwrap();
        assert!(status.success());
        let mut copy = fs::File::from(sealed);
        assert_eq!(
            copy.write_all(b"more").unwrap_err().kind(),
            io::ErrorKind::PermissionDenied,
            "sealed against writes"
        );
        assert!(matches!(
            store.sealed(hash),
            Err(StoreError::Changed { expected, .. }) if expected == hash
        ));
    }

    #[test]
    fn a_source_that_changed_since_review_is_not_admitted() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("plugin.wasm");
        fs::write(&source, b"swapped").unwrap();
        let store = Store::new(dir.path().join("store"));
        let reviewed = PayloadHash::of(b"reviewed");
        assert_eq!(
            store.admit(&source, reviewed, false),
            Err(StoreError::Changed {
                expected: reviewed,
                actual: PayloadHash::of(b"swapped")
            })
        );
        assert_eq!(
            fs::read_dir(dir.path().join("store")).unwrap().count(),
            0,
            "no partial left"
        );
        assert!(matches!(
            store.admit(&dir.path().join("absent"), reviewed, false),
            Err(StoreError::Io(message)) if message.ends_with("is missing")
        ));
    }

    #[test]
    fn many_threads_admitting_one_payload_leave_one_intact_copy() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("plugin.wasm");
        let bytes: Vec<u8> = (0..4_000_000_u32).map(|n| n.to_le_bytes()[0]).collect();
        fs::write(&source, &bytes).unwrap();
        let hash = PayloadHash::of(&bytes);
        let store = Store::new(dir.path().join("store"));
        std::thread::scope(|scope| {
            let admitting: Vec<_> = (0..8)
                .map(|_| scope.spawn(|| store.admit(&source, hash, false)))
                .collect();
            for admitted in admitting {
                assert_eq!(admitted.join().unwrap(), Ok(store.path(hash)));
            }
        });
        assert_eq!(store.read(hash), Ok(bytes));
        let names: Vec<_> = fs::read_dir(dir.path().join("store"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, [hash.to_string()], "no partial left");
    }

    #[test]
    fn a_partial_name_taken_by_a_dead_process_is_skipped_and_kept() {
        let dir = tempfile::tempdir().unwrap();
        let counter = |path: &Path| -> u64 {
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            let name = name.strip_suffix(".partial").unwrap();
            name.rsplit('.').next().unwrap().parse().unwrap()
        };
        let (first, _) = super::super::create_partial(dir.path(), "stem", 0o600).unwrap();
        let next = counter(&first) + 1;
        let stale = |n: u64| {
            dir.path()
                .join(format!(".stem.{}.{n}.partial", std::process::id()))
        };
        fs::write(stale(next), "stale").unwrap();
        fs::write(stale(next + 1), "stale").unwrap();
        let (second, _) = super::super::create_partial(dir.path(), "stem", 0o600).unwrap();
        assert!(counter(&second) > next + 1, "{second:?}");
        assert_eq!(fs::read_to_string(stale(next)).unwrap(), "stale");
        assert_eq!(fs::read_to_string(stale(next + 1)).unwrap(), "stale");
    }

    #[cfg(unix)]
    #[test]
    fn a_new_store_is_private_to_the_user() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("plugin.wasm");
        fs::write(&source, b"approved").unwrap();
        let store = Store::new(dir.path().join("data/store"));
        store
            .admit(&source, PayloadHash::of(b"approved"), false)
            .unwrap();
        for private in ["data", "data/store"] {
            assert_eq!(
                fs::metadata(dir.path().join(private))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o700,
                "{private}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn native_payloads_are_stored_executable_by_the_owner_only() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("worker");
        fs::write(&source, b"#!/bin/sh\n").unwrap();
        let store = Store::new(dir.path().join("store"));
        let hash = PayloadHash::of(b"#!/bin/sh\n");
        let path = store.admit(&source, hash, true).unwrap();
        assert_eq!(
            fs::metadata(path).unwrap().permissions().mode() & 0o777,
            0o700
        );
        let data = dir.path().join("data");
        fs::write(&data, b"data").unwrap();
        let path = store.admit(&data, PayloadHash::of(b"data"), false).unwrap();
        assert_eq!(
            fs::metadata(path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    #[test]
    fn retain_removes_payloads_no_approval_needs() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path().join("store"));
        assert_eq!(store.retain(&[]), Ok(0), "an absent store holds nothing");
        let mut hashes = Vec::new();
        for bytes in [b"one".as_slice(), b"two"] {
            let source = dir.path().join("source");
            fs::write(&source, bytes).unwrap();
            let hash = PayloadHash::of(bytes);
            store.admit(&source, hash, false).unwrap();
            hashes.push(hash);
        }
        fs::write(dir.path().join("store/stray"), b"x").unwrap();
        assert_eq!(store.retain(&hashes[..1]), Ok(2));
        assert!(store.contains(hashes[0]));
        assert!(!store.contains(hashes[1]));
        let file = dir.path().join("file");
        fs::write(&file, b"").unwrap();
        assert!(matches!(
            Store::new(&file).retain(&[]),
            Err(StoreError::Io(_))
        ));
    }
}
