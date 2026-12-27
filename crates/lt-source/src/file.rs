use std::{fs::File, io, path::Path};

use cap_fs_ext::MetadataExt as _;
use cap_std::fs::Metadata;
use lt_core::locator::{FileId, FileStamp};

use crate::byte_source::{ByteSource, MAX_READ_AT, SeekClass};

#[cfg(not(any(unix, windows)))]
compile_error!("FileSource needs positional reads, which this platform does not provide");

/// A local file read through positional IO.
///
/// The length is the one seen at open time. Reads never touch a shared cursor,
/// so any number of threads may read one `FileSource` at once.
#[derive(Debug)]
pub struct FileSource {
    file: File,
    stamp: FileStamp,
    seek: SeekClass,
}

impl FileSource {
    /// Opens `path` for reading.
    ///
    /// # Errors
    ///
    /// Returns the error from opening the file or reading its metadata.
    pub fn open(path: impl AsRef<Path>) -> io::Result<Self> {
        Self::from_file(File::open(path)?)
    }

    /// Borrows the read-only native file for a supervised provider.
    #[cfg(unix)]
    pub fn descriptor(&self) -> std::os::fd::BorrowedFd<'_> {
        std::os::fd::AsFd::as_fd(&self.file)
    }

    /// Borrows the native file for a supervised provider.
    #[cfg(windows)]
    pub fn handle(&self) -> std::os::windows::io::BorrowedHandle<'_> {
        std::os::windows::io::AsHandle::as_handle(&self.file)
    }

    /// Metadata evidence from the open file when it was first observed.
    #[must_use]
    pub const fn stamp(&self) -> FileStamp {
        self.stamp
    }

    /// Reads the current evidence using the same open file handle.
    ///
    /// # Errors
    ///
    /// Returns the filesystem metadata error.
    pub fn current_stamp(&self) -> io::Result<FileStamp> {
        Ok(metadata_stamp(&Metadata::from_file(&self.file)?))
    }

    /// Samples the object currently named by a local file path, including its ID.
    ///
    /// # Errors
    ///
    /// Returns the error from accessing the path or its metadata.
    pub fn path_stamp(path: &Path) -> io::Result<FileStamp> {
        use cap_std::{ambient_authority, fs::Dir};

        let name = path.file_name().ok_or(io::ErrorKind::InvalidInput)?;
        let parent = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty());
        let opened = Dir::open_ambient_dir(parent.unwrap_or(Path::new(".")), ambient_authority());
        #[cfg(target_os = "macos")]
        if let Err(error) = &opened
            && error.kind() == io::ErrorKind::PermissionDenied
        {
            // macOS requires read permission to open a directory. Its search
            // permission still permits stat, without following the final link.
            // Joining drops a trailing slash, which would follow that link.
            let meta = std::fs::symlink_metadata(parent.unwrap_or(Path::new(".")).join(name))?;
            if !meta.file_type().is_symlink() {
                return Ok(metadata_stamp(&Metadata::from_just_metadata(meta)));
            }
        }
        Ok(metadata_stamp(&opened?.metadata(name)?))
    }

    /// Wraps an already open file.
    ///
    /// # Errors
    ///
    /// Returns the error from reading the file's metadata.
    pub fn from_file(file: File) -> io::Result<Self> {
        let stamp = metadata_stamp(&Metadata::from_file(&file)?);
        let seek = crate::mount::seek_class_of(&file);
        Ok(Self { file, stamp, seek })
    }
}

impl ByteSource for FileSource {
    fn len(&self) -> Option<u64> {
        Some(self.stamp.size)
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        let bounded = buf.len().min(MAX_READ_AT);
        positional_read(&self.file, offset, &mut buf[..bounded])
    }

    /// [`SeekClass::Sequential`] when the file is on a network mount.
    fn seek_class(&self) -> SeekClass {
        self.seek
    }
}

pub(crate) fn metadata_stamp(metadata: &Metadata) -> FileStamp {
    #[cfg(unix)]
    let changed = {
        use cap_std::fs::MetadataExt as _;
        Some((metadata.ctime(), metadata.ctime_nsec()))
    };
    #[cfg(windows)]
    let changed = None;

    FileStamp {
        id: Some(FileId {
            volume: metadata.dev(),
            file: metadata.ino(),
        }),
        links: Some(metadata.nlink()),
        changed,
        size: metadata.len(),
        modified: metadata
            .modified()
            .ok()
            .map(cap_std::time::SystemTime::into_std),
    }
}

#[cfg(unix)]
fn positional_read(file: &File, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
    std::os::unix::fs::FileExt::read_at(file, buf, offset)
}

#[cfg(windows)]
fn positional_read(file: &File, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
    std::os::windows::fs::FileExt::seek_read(file, buf, offset)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn scratch_file(contents: &[u8]) -> (tempfile_guard::Guard, FileSource) {
        let guard = tempfile_guard::Guard::new();
        let mut file = File::create(guard.path()).unwrap();
        file.write_all(contents).unwrap();
        drop(file);
        let source = FileSource::open(guard.path()).unwrap();
        (guard, source)
    }

    /// A per-test file under the system temp directory, removed on drop.
    mod tempfile_guard {
        use std::path::{Path, PathBuf};
        use std::sync::atomic::{AtomicU64, Ordering};

        static NEXT: AtomicU64 = AtomicU64::new(0);

        pub struct Guard(PathBuf);

        impl Guard {
            pub fn new() -> Self {
                let unique = NEXT.fetch_add(1, Ordering::SeqCst);
                let name = format!("lt-source-test-{}-{unique}", std::process::id());
                Self(std::env::temp_dir().join(name))
            }

            pub fn path(&self) -> &Path {
                &self.0
            }
        }

        impl Drop for Guard {
            fn drop(&mut self) {
                let _ = std::fs::remove_file(&self.0);
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_trailing_slash_names_the_same_file_in_a_folder_that_cannot_be_listed() {
        use std::os::unix::fs::PermissionsExt as _;

        let directory = tempfile::tempdir().unwrap();
        let folder = directory.path().join("locked");
        std::fs::create_dir(&folder).unwrap();
        let book = folder.join("book.cbz");
        std::fs::write(&book, b"x").unwrap();
        let searchable = std::fs::Permissions::from_mode(0o111);
        std::fs::set_permissions(&folder, searchable).unwrap();

        let plain = FileSource::path_stamp(&book);
        let slashed = FileSource::path_stamp(&folder.join("book.cbz/"));
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(slashed.unwrap(), plain.unwrap());
    }

    #[test]
    fn file_source_reports_length_and_reads_at_offsets() {
        let (_guard, source) = scratch_file(b"0123456789");
        assert_eq!(source.len(), Some(10));
        let mut buf = [0_u8; 4];
        assert_eq!(source.read_at(6, &mut buf).unwrap(), 4);
        assert_eq!(&buf, b"6789");
        assert_eq!(source.read_at(10, &mut buf).unwrap(), 0);
        // Local unless the temp directory is itself a network mount.
        let probe = File::open(_guard.path()).unwrap();
        assert_eq!(source.seek_class(), crate::mount::seek_class_of(&probe));
    }

    #[test]
    fn file_source_reads_do_not_depend_on_call_order() {
        let (_guard, source) = scratch_file(b"abcdefghij");
        let mut late = [0_u8; 2];
        let mut early = [0_u8; 2];
        source.read_at(8, &mut late).unwrap();
        source.read_at(0, &mut early).unwrap();
        assert_eq!((&late, &early), (b"ij", b"ab"));
    }

    #[test]
    fn file_source_bounds_one_call_to_the_read_limit() {
        let (_guard, source) = scratch_file(&vec![5_u8; MAX_READ_AT + 100]);
        let mut buf = vec![0_u8; MAX_READ_AT + 100];
        assert_eq!(source.read_at(0, &mut buf).unwrap(), MAX_READ_AT);
    }

    #[test]
    fn opening_a_missing_file_fails() {
        let error = FileSource::open("/nonexistent/lt-source-missing").unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
    }
}
