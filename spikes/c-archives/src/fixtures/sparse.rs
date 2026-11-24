//! Sparse-file helpers and volume probing for multi-gigabyte ZIP64 fixtures.
//!
//! Seeking past the end of a file leaves an unallocated hole on ext4, tmpfs,
//! XFS, btrfs and APFS, and on Windows NTFS once `FSCTL_SET_SPARSE` is set on
//! the handle. Volumes without sparse-file support (such as Linux `ntfs3`,
//! FAT32 or exFAT) materialise every zero byte instead. [`supports_sparse_files`]
//! probes a directory with a small hole so generators can refuse to materialise
//! gigabytes of zeros on such volumes.

use super::hostname;
use std::fs::File;
use std::io::{self, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

/// Length of the hole written by [`supports_sparse_files`] to test a volume.
pub const PROBE_HOLE_LEN: u64 = 1 << 20;

/// Upper bound on disk bytes a sparse multi-GiB fixture may allocate on a
/// sparse-capable volume. Real member data plus ZIP headers are ~65 KiB; 4 MiB
/// leaves room for large filesystem allocation units (NTFS 64 KiB sparse units
/// or ZFS 1 MiB records) while still being >1000x smaller than a materialised
/// 4 GiB hole.
pub const MAX_SPARSE_ALLOCATED_BYTES: u64 = 4 << 20;

/// Whether a file with a `hole_len`-byte hole kept it sparse on disk.
///
/// A sparse-capable filesystem allocates at most a few blocks for a single
/// trailing byte after a 1 MiB hole, whereas a non-sparse volume materialises
/// at least `hole_len` bytes.
pub fn is_sparse_allocation(allocated: u64, hole_len: u64) -> bool {
    hole_len > 0 && allocated < hole_len / 2
}

/// Marks `file` as sparse on Windows (`FSCTL_SET_SPARSE`); a no-op elsewhere.
///
/// # Errors
///
/// The Win32 error when the underlying volume refuses `FSCTL_SET_SPARSE`.
#[cfg(windows)]
pub fn mark_sparse(file: &File) -> io::Result<()> {
    use std::os::windows::io::AsRawHandle;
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
        return Err(io::Error::last_os_error());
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

/// Probes whether a file created in `dir` keeps a [`PROBE_HOLE_LEN`] hole sparse.
///
/// Creates and removes a temporary probe file inside `dir`.
///
/// # Errors
///
/// Any IO error from creating, seeking, writing or statting the probe file.
pub fn supports_sparse_files(dir: &Path) -> io::Result<bool> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let unique = NEXT.fetch_add(1, Ordering::Relaxed);
    let probe = hostname::join(
        dir,
        &format!(
            "lt-spike-c-sparse-probe-{}-{unique}.tmp",
            std::process::id()
        ),
    )?;
    let _cleanup = RemoveOnDrop(&probe);
    let mut file = File::create(&probe)?;
    if mark_sparse(&file).is_err() {
        return Ok(false);
    }
    file.seek(SeekFrom::Start(PROBE_HOLE_LEN))?;
    file.write_all(&[1])?;
    file.sync_all()?;
    drop(file);
    let allocated = allocated_bytes(&probe)?;
    Ok(is_sparse_allocation(allocated, PROBE_HOLE_LEN))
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
        assert!(!is_sparse_allocation(PROBE_HOLE_LEN / 2, PROBE_HOLE_LEN));
        assert!(!is_sparse_allocation(PROBE_HOLE_LEN, PROBE_HOLE_LEN));
        assert!(!is_sparse_allocation(0, 0));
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

        let _supported = supports_sparse_files(dir.path()).unwrap();
        let remaining: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(remaining, vec![std::ffi::OsString::from("dense.bin")]);
    }
}
