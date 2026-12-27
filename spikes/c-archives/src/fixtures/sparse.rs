//! Sparse-file helpers and volume probing for multi-gigabyte ZIP64 fixtures.
//!
//! Seeking past the end of a file leaves an unallocated hole on ext4, tmpfs,
//! XFS, btrfs and APFS, and on Windows NTFS once `FSCTL_SET_SPARSE` is set on
//! the handle. Volumes without sparse-file support (such as Linux `ntfs3`,
//! FAT32 or exFAT) materialise every zero byte instead. [`supports_sparse_files`]
//! probes a directory with a bounded hole so generators can refuse to materialise
//! gigabytes of zeros on such volumes.

use super::hostname;
use std::fs::File;
use std::io::{self, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Length of the hole written by [`supports_sparse_files`] to test a volume.
///
/// APFS may allocate a 4 MiB gap densely while keeping a larger hole sparse.
/// The probe stays well above allocation units such as NTFS's 64 KiB sparse
/// units or ZFS's 1 MiB records.
pub const PROBE_HOLE_LEN: u64 = if cfg!(target_os = "macos") {
    32 << 20
} else {
    4 << 20
};

/// Upper bound on disk bytes a sparse multi-GiB fixture may allocate on a
/// sparse-capable volume. Real member data plus ZIP headers are ~65 KiB; 4 MiB
/// leaves room for large filesystem allocation units (NTFS 64 KiB sparse units
/// or ZFS 1 MiB records) while still being >1000x smaller than a materialised
/// 4 GiB hole.
pub const MAX_SPARSE_ALLOCATED_BYTES: u64 = 4 << 20;

/// Whether a file with a `hole_len`-byte hole kept it sparse on disk.
///
/// A sparse-capable filesystem allocates at most a few blocks for a single
/// trailing byte after a large hole, whereas a non-sparse volume materialises
/// at least `hole_len` bytes.
pub fn is_sparse_allocation(allocated: u64, hole_len: u64) -> bool {
    hole_len > 0 && allocated < hole_len / 2
}

/// Marks `file` as sparse on Windows (`FSCTL_SET_SPARSE`); a no-op elsewhere.
///
/// # Errors
///
/// [`io::ErrorKind::Unsupported`] when the underlying volume refuses
/// `FSCTL_SET_SPARSE` (`ERROR_INVALID_FUNCTION` or `ERROR_NOT_SUPPORTED`), or
/// any other Win32 error from `DeviceIoControl`.
#[cfg(windows)]
pub fn mark_sparse(file: &File) -> io::Result<()> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::{ERROR_INVALID_FUNCTION, ERROR_NOT_SUPPORTED};
    use windows_sys::Win32::System::IO::DeviceIoControl;
    use windows_sys::Win32::System::Ioctl::FSCTL_SET_SPARSE;

    let mut bytes_returned = 0_u32;
    // SAFETY: `file` owns the handle for this synchronous call; a NULL input
    // buffer sets the sparse flag to TRUE per Win32 docs, and `bytes_returned`
    // is valid writable storage.
    let ok = unsafe {
        DeviceIoControl(
            file.as_raw_handle(),
            FSCTL_SET_SPARSE,
            std::ptr::null(),
            0,
            std::ptr::null_mut(),
            0,
            &raw mut bytes_returned,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        let error = io::Error::last_os_error();
        let raw = error
            .raw_os_error()
            .and_then(|code| u32::try_from(code).ok());
        if matches!(raw, Some(ERROR_INVALID_FUNCTION | ERROR_NOT_SUPPORTED)) {
            return Err(io::Error::new(io::ErrorKind::Unsupported, error));
        }
        return Err(error);
    }
    Ok(())
}

/// Marks `file` as sparse on Windows (`FSCTL_SET_SPARSE`); a no-op elsewhere.
///
/// # Errors
///
/// Never fails off Windows.
#[cfg(not(windows))]
pub fn mark_sparse(_file: &File) -> io::Result<()> {
    Ok(())
}

/// Actual bytes allocated on disk for `path` (not its apparent length).
///
/// # Errors
///
/// Any IO error from querying the file's metadata.
#[cfg(unix)]
pub fn allocated_bytes(path: &Path) -> io::Result<u64> {
    use std::os::unix::fs::MetadataExt;
    Ok(std::fs::metadata(path)?.blocks().saturating_mul(512))
}

/// Actual bytes allocated on disk for `path` (not its apparent length).
///
/// # Errors
///
/// Any Win32 error from `GetCompressedFileSizeW`.
#[cfg(windows)]
pub fn allocated_bytes(path: &Path) -> io::Result<u64> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{NO_ERROR, SetLastError};
    use windows_sys::Win32::Storage::FileSystem::{GetCompressedFileSizeW, INVALID_FILE_SIZE};

    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let mut high = 0_u32;
    // SAFETY: `wide` is NUL-terminated for the call and `high` is writable.
    let low = unsafe {
        SetLastError(NO_ERROR);
        GetCompressedFileSizeW(wide.as_ptr(), &raw mut high)
    };
    if low == INVALID_FILE_SIZE {
        let error = io::Error::last_os_error();
        if error.raw_os_error() != Some(0) {
            return Err(error);
        }
    }
    Ok((u64::from(high) << 32) | u64::from(low))
}

/// The directory holding `path`, falling back to `.` for a bare file name.
pub fn parent_dir(path: &Path) -> &Path {
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    }
}

struct RemoveOnDrop<'a>(&'a Path);

impl Drop for RemoveOnDrop<'_> {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(self.0);
    }
}

fn unique_probe_path(dir: &Path, label: &str) -> io::Result<PathBuf> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let unique = NEXT.fetch_add(1, Ordering::Relaxed);
    hostname::join(
        dir,
        &format!("lt-spike-c-{label}-{}-{unique}.tmp", std::process::id()),
    )
}

fn probe_sparse_in(dir: &Path, mark: impl FnOnce(&File) -> io::Result<()>) -> io::Result<bool> {
    let probe = unique_probe_path(dir, "sparse-probe")?;
    let _cleanup = RemoveOnDrop(&probe);
    let mut file = File::create(&probe)?;
    match mark(&file) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::Unsupported => return Ok(false),
        Err(error) => return Err(error),
    }
    file.seek(SeekFrom::Start(PROBE_HOLE_LEN))?;
    file.write_all(&[1])?;
    file.sync_all()?;
    drop(file);
    let allocated = allocated_bytes(&probe)?;
    Ok(is_sparse_allocation(allocated, PROBE_HOLE_LEN))
}

/// Probes whether a file created in `dir` keeps a [`PROBE_HOLE_LEN`] hole sparse.
///
/// Creates and removes a temporary probe file inside `dir`.
///
/// # Errors
///
/// Any IO error from creating, marking, seeking, writing or statting the probe
/// file (except `Unsupported` from [`mark_sparse`], which reports `Ok(false)`).
pub fn supports_sparse_files(dir: &Path) -> io::Result<bool> {
    probe_sparse_in(dir, mark_sparse)
}

#[cfg(test)]
fn is_known_sparse_linux_fs(fs: &str) -> bool {
    matches!(
        fs,
        "ext4" | "ext3" | "ext2" | "tmpfs" | "xfs" | "btrfs" | "f2fs" | "zfs"
    )
}

#[cfg(all(test, target_os = "linux"))]
fn volume_expects_sparse(dir: &Path) -> bool {
    let resolved = dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf());
    std::fs::read_to_string("/proc/mounts")
        .ok()
        .and_then(|mounts| crate::environment::mount_of(&mounts, &resolved))
        .is_some_and(|(_, fs, _)| is_known_sparse_linux_fs(&fs))
}

#[cfg(all(test, windows))]
fn volume_expects_sparse(dir: &Path) -> bool {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::GetVolumeInformationByHandleW;

    const FILE_SUPPORTS_SPARSE_FILES: u32 = 0x0000_0040;
    let Ok(probe) = unique_probe_path(dir, "vol-flags") else {
        return false;
    };
    let _cleanup = RemoveOnDrop(&probe);
    let Ok(file) = File::create(&probe) else {
        return false;
    };
    let mut flags = 0_u32;
    // SAFETY: `file` owns the handle; NULL buffers with zero lengths ask Win32
    // to fill only `flags`.
    let ok = unsafe {
        GetVolumeInformationByHandleW(
            file.as_raw_handle(),
            std::ptr::null_mut(),
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &raw mut flags,
            std::ptr::null_mut(),
            0,
        )
    };
    ok != 0 && (flags & FILE_SUPPORTS_SPARSE_FILES) != 0
}

#[cfg(all(test, not(any(target_os = "linux", windows))))]
fn volume_expects_sparse(_dir: &Path) -> bool {
    std::env::var_os("CI").is_some()
}

/// Probes `dir` for sparse-file support in tests, failing loudly when a volume
/// known to support sparse files (ext4/tmpfs/xfs/btrfs/f2fs/zfs on Linux,
/// NTFS/ReFS with `FILE_SUPPORTS_SPARSE_FILES` on Windows, macOS CI, or
/// `LT_REQUIRE_SPARSE`) reports false so a broken probe or `FSCTL_SET_SPARSE`
/// cannot silently skip the regression tests.
#[cfg(test)]
pub(crate) fn sparse_supported_for_test(dir: &Path) -> bool {
    let supported = supports_sparse_files(dir).unwrap();
    let required = std::env::var_os("LT_REQUIRE_SPARSE").is_some() || volume_expects_sparse(dir);
    assert!(
        supported || !required,
        "sparse probe returned false on a sparse-capable volume: {}",
        dir.display()
    );
    supported
}

#[cfg(test)]
mod tests {
    use super::super::content::member_bytes;
    use super::super::manifest::testing::ScratchDir;
    use super::*;

    #[test]
    fn sparse_allocation_threshold_separates_holes_from_materialised_writes() {
        assert!(is_sparse_allocation(0, PROBE_HOLE_LEN));
        assert!(is_sparse_allocation(4096, PROBE_HOLE_LEN));
        assert!(is_sparse_allocation(65_536, PROBE_HOLE_LEN));
        assert!(is_sparse_allocation(1 << 20, PROBE_HOLE_LEN));
        assert!(!is_sparse_allocation(PROBE_HOLE_LEN / 2, PROBE_HOLE_LEN));
        assert!(!is_sparse_allocation(PROBE_HOLE_LEN, PROBE_HOLE_LEN));
        assert!(!is_sparse_allocation(0, 0));
    }

    #[test]
    fn known_sparse_linux_filesystems_exclude_non_sparse_mounts() {
        for fs in ["ext4", "tmpfs", "xfs", "btrfs", "zfs"] {
            assert!(is_known_sparse_linux_fs(fs), "{fs}");
        }
        for fs in ["ntfs3", "vfat", "exfat", "msdos"] {
            assert!(!is_known_sparse_linux_fs(fs), "{fs}");
        }
    }

    #[test]
    fn parent_dir_falls_back_to_current_directory_for_bare_names() {
        assert_eq!(parent_dir(Path::new("sparse.zip")), Path::new("."));
        assert_eq!(
            parent_dir(Path::new("fixtures/sparse.zip")),
            Path::new("fixtures")
        );
    }

    #[test]
    fn probe_distinguishes_unsupported_from_other_marker_errors_and_cleans_up() {
        let dir = ScratchDir::new("sparse-marker");
        let unsupported = probe_sparse_in(dir.path(), |_| {
            Err(io::Error::new(io::ErrorKind::Unsupported, "no sparse"))
        })
        .unwrap();
        assert!(!unsupported);
        let denied = probe_sparse_in(dir.path(), |_| {
            Err(io::Error::new(io::ErrorKind::PermissionDenied, "denied"))
        })
        .unwrap_err();
        assert_eq!(denied.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn allocated_bytes_measures_dense_writes_and_probe_leaves_no_temp_file() {
        let dir = ScratchDir::new("sparse-probe");
        let dense = dir.path().join("dense.bin");
        let payload = member_bytes(0x5A_25, 0, 128 << 10, 256);
        let mut file = File::create(&dense).unwrap();
        file.write_all(&payload).unwrap();
        file.sync_all().unwrap();
        drop(file);

        let allocated = allocated_bytes(&dense).unwrap();
        assert!(allocated >= 128 << 10, "allocated {allocated} bytes");
        assert_eq!(
            allocated_bytes(&dir.path().join("missing.bin"))
                .unwrap_err()
                .kind(),
            io::ErrorKind::NotFound
        );

        let _supported = sparse_supported_for_test(dir.path());
        let remaining: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(remaining, vec![std::ffi::OsString::from("dense.bin")]);
    }
}
