//! Bounded filesystem listings. The caller supplies page and exclusion policies.

use std::{
    ffi::OsStr,
    fs, io,
    path::{Path, PathBuf},
};

#[cfg(unix)]
use cap_fs_ext::OpenOptionsSyncExt as _;
use cap_fs_ext::{DirExt as _, FollowSymlinks, OpenOptionsFollowExt as _};
use cap_std::{
    ambient_authority,
    fs::{Dir, OpenOptions},
};
use lt_core::locator::{FileStamp, RootLocator};

use crate::{FileSource, file::metadata_stamp};

/// Recursion for a folder book. An explicit choice takes precedence over auto-recursion.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum FolderRecursion {
    /// Open the immediate directory, except for a fresh wrapper with one subfolder and no pages.
    #[default]
    Unremembered,
    /// Scan only the immediate directory.
    Off,
    /// Include descendant folders.
    On,
}

/// Limits for a single snapshot, shared by all directories in the scan.
#[derive(Clone, Copy, Debug)]
pub struct FolderLimits {
    /// Maximum entries examined, including excluded entries and directories.
    pub entries: usize,
    /// Maximum number of directory levels below the root.
    pub depth: usize,
    /// Maximum cumulative native path bytes examined.
    pub path_bytes: usize,
}

impl Default for FolderLimits {
    fn default() -> Self {
        Self {
            entries: 100_000,
            depth: 8,
            path_bytes: 16 << 20,
        }
    }
}

/// Marker payload attached to `io::Error` when a snapshotted folder root or
/// file changed on disk since listing.
#[derive(Debug)]
struct FolderChanged(&'static str);

impl std::fmt::Display for FolderChanged {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for FolderChanged {}

/// Whether an `io::Error` from [`FolderSnapshot::open`] reports a changed
/// folder root or file revision rather than a general IO error.
#[must_use]
pub fn is_folder_changed(error: &io::Error) -> bool {
    error
        .get_ref()
        .is_some_and(|inner| inner.is::<FolderChanged>())
}

/// Folder scan failure.
#[derive(Debug, thiserror::Error)]
pub enum SnapshotError {
    /// The filesystem could not be read.
    #[error(transparent)]
    Io(#[from] io::Error),
    /// Too many entries were examined.
    #[error("folder entry limit exceeded")]
    Entries,
    /// The scan would descend past its allowed depth.
    #[error("folder depth limit exceeded")]
    Depth,
    /// The path metadata would exceed its allowed size.
    #[error("folder path byte limit exceeded")]
    PathBytes,
}

/// A regular file seen during a folder scan.
#[derive(Debug)]
pub struct FolderFile {
    relative: PathBuf,
    stamp: FileStamp,
}

impl FolderFile {
    /// Native path relative to the snapshot's root.
    #[must_use]
    pub fn relative(&self) -> &Path {
        &self.relative
    }

    /// Metadata evidence observed while scanning.
    #[must_use]
    pub const fn stamp(&self) -> FileStamp {
        self.stamp
    }
}

/// A deterministic listing of regular files below a local directory.
#[derive(Debug)]
pub struct FolderSnapshot {
    root: RootLocator,
    files: Vec<FolderFile>,
    recursive: bool,
    examined_entries: u64,
}

impl FolderSnapshot {
    /// Scans one root. Symbolic links and junctions inside it are skipped.
    /// Exclusion is tested on each native name before descending into it.
    ///
    /// # Errors
    ///
    /// Returns the first IO failure or exhausted limit.
    pub fn scan(
        path: &Path,
        recursion: FolderRecursion,
        limits: FolderLimits,
        excluded: impl Fn(&OsStr) -> bool,
        is_page: impl Fn(&Path) -> bool,
    ) -> Result<Self, SnapshotError> {
        let path = path.canonicalize()?;
        let directory = Dir::open_ambient_dir(&path, ambient_authority())?;
        let root = RootLocator {
            stamp: metadata_stamp(&directory.dir_metadata()?),
            path,
        };
        let mut scan = Scan {
            limits,
            entries: 0,
            path_bytes: 0,
            excluded,
            files: Vec::new(),
        };
        let first = scan.directory(&directory, Path::new(""))?;
        let recursive = match recursion {
            FolderRecursion::On => true,
            FolderRecursion::Off => false,
            FolderRecursion::Unremembered => {
                first.len() == 1 && !scan.files.iter().any(|file| is_page(file.relative()))
            }
        };
        if recursive {
            let mut pending: Vec<_> = first.into_iter().map(|dir| (dir, 1)).collect();
            while let Some((relative, depth)) = pending.pop() {
                if depth > limits.depth {
                    return Err(SnapshotError::Depth);
                }
                let ancestors = open_chain(&directory, &relative)?;
                let child = ancestors
                    .last()
                    .expect("a descendant has a directory handle");
                let children = scan.directory(child, &relative)?;
                pending.extend(children.into_iter().map(|child| (child, depth + 1)));
            }
        }
        scan.files
            .sort_unstable_by(|a, b| a.relative.cmp(&b.relative));
        Ok(Self {
            root,
            files: scan.files,
            recursive,
            examined_entries: scan.entries as u64,
        })
    }

    /// Identity and revision evidence for the source directory.
    #[must_use]
    pub const fn root(&self) -> &RootLocator {
        &self.root
    }

    /// Regular files in native relative-path order.
    #[must_use]
    pub fn files(&self) -> &[FolderFile] {
        &self.files
    }

    /// Effective recursion after resolving the open policy.
    #[must_use]
    pub const fn is_recursive(&self) -> bool {
        self.recursive
    }

    /// Total directory entries examined during the scan, including excluded entries and subdirectories.
    #[must_use]
    pub const fn examined_entries(&self) -> u64 {
        self.examined_entries
    }

    /// Opens a snapshotted regular file and checks that it still matches the observed evidence.
    ///
    /// # Errors
    ///
    /// Returns an IO error for a removed, replaced or modified file.
    pub fn open(&self, slot: usize) -> io::Result<FileSource> {
        let file = self
            .files
            .get(slot)
            .ok_or_else(|| io::Error::other("file outside folder snapshot"))?;
        let source = FileSource::from_file(open_member(&self.root, &file.relative)?)?;
        if source.stamp() != file.stamp {
            return Err(io::Error::other(FolderChanged(
                "folder page changed since listing",
            )));
        }
        Ok(source)
    }
}

struct Scan<F> {
    limits: FolderLimits,
    entries: usize,
    path_bytes: usize,
    excluded: F,
    files: Vec<FolderFile>,
}

impl<F: Fn(&OsStr) -> bool> Scan<F> {
    fn directory(
        &mut self,
        directory: &Dir,
        relative: &Path,
    ) -> Result<Vec<PathBuf>, SnapshotError> {
        let mut directories = Vec::new();
        for entry in directory.entries()? {
            let entry = entry?;
            if self.entries == self.limits.entries {
                return Err(SnapshotError::Entries);
            }
            self.entries += 1;
            let name = entry.file_name();
            let path = relative.join(&name);
            let bytes = path.as_os_str().as_encoded_bytes().len();
            if bytes > self.limits.path_bytes - self.path_bytes {
                return Err(SnapshotError::PathBytes);
            }
            self.path_bytes += bytes;
            if (self.excluded)(&name) {
                continue;
            }
            let metadata = directory.symlink_metadata(&name)?;
            if metadata.is_dir() {
                directories.push(path);
            } else if metadata.is_file() {
                self.files.push(FolderFile {
                    relative: path,
                    stamp: metadata_stamp(&metadata),
                });
            }
        }
        Ok(directories)
    }
}

// Keeping each ancestor open also prevents it from being renamed underneath
// Windows directory enumeration, which uses the path of the open handle.
fn open_chain(root: &Dir, relative: &Path) -> io::Result<Vec<Dir>> {
    let mut ancestors = Vec::new();
    for component in relative {
        let parent = ancestors.last().unwrap_or(root);
        ancestors.push(parent.open_dir_nofollow(component)?);
    }
    Ok(ancestors)
}

fn open_member(root: &RootLocator, relative: &Path) -> io::Result<fs::File> {
    let directory = Dir::open_ambient_dir(&root.path, ambient_authority())?;
    if metadata_stamp(&directory.dir_metadata()?).id != root.stamp.id {
        return Err(io::Error::other(FolderChanged(
            "folder root changed since listing",
        )));
    }
    let parent = relative.parent().expect("a scanned file has a parent");
    let ancestors = open_chain(&directory, parent)?;
    let parent = ancestors.last().unwrap_or(&directory);
    let name = relative.file_name().expect("a scanned file has a name");
    let mut options = OpenOptions::new();
    options.read(true).follow(FollowSymlinks::No);
    #[cfg(unix)]
    options.nonblock(true);
    let file = parent.open_with(name, &options)?.into_std();
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(io::Error::other("folder page is no longer a regular file"));
    }
    #[cfg(windows)]
    if windows_placeholder(&metadata) {
        use cap_fs_ext::Reopen as _;
        // The open handle already verified that this is not a redirect. Let
        // the cloud provider hydrate this same object when its data is read.
        return file.reopen(options.follow(FollowSymlinks::Yes));
    }
    Ok(file)
}

#[cfg(windows)]
fn windows_placeholder(metadata: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt as _;
    use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
    metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scan(
        root: &Path,
        recursion: FolderRecursion,
        limits: FolderLimits,
    ) -> Result<FolderSnapshot, SnapshotError> {
        FolderSnapshot::scan(
            root,
            recursion,
            limits,
            |name| name == "__MACOSX",
            |path| path.extension().is_some_and(|ext| ext == "png"),
        )
    }

    #[test]
    fn folder_recursion_is_explicit_bounded_and_cycle_safe() {
        use FolderRecursion::{Off, On, Unremembered};

        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let chapter = root.join("chapter");
        fs::create_dir(&chapter).unwrap();
        fs::create_dir(root.join("__MACOSX")).unwrap();
        fs::write(chapter.join("page.png"), b"page").unwrap();
        fs::write(root.join("notes.txt"), b"notes").unwrap();
        fs::write(root.join("__MACOSX/ignored.png"), b"junk").unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(root, chapter.join("loop")).unwrap();
            std::os::unix::fs::symlink(chapter.join("page.png"), root.join("alias.png")).unwrap();
        }
        let limits = FolderLimits::default();
        let remembered = scan(root, Off, limits).unwrap();
        assert!(!remembered.is_recursive());
        assert_eq!(remembered.files().len(), 1);
        let fresh = scan(root, Unremembered, limits).unwrap();
        assert!(fresh.is_recursive());
        assert_eq!(fresh.files().len(), 2);
        assert_eq!(fresh.files()[0].relative(), Path::new("chapter/page.png"));
        fs::write(root.join("page.png"), b"outside chapter").unwrap();
        assert!(!scan(root, Unremembered, limits).unwrap().is_recursive());
        assert_eq!(scan(root, On, limits).unwrap().files().len(), 3);
        for (limits, matches) in [
            (
                FolderLimits { depth: 0, ..limits },
                "folder depth limit exceeded",
            ),
            (
                FolderLimits {
                    entries: 1,
                    ..limits
                },
                "folder entry limit exceeded",
            ),
            (
                FolderLimits {
                    path_bytes: 1,
                    ..limits
                },
                "folder path byte limit exceeded",
            ),
        ] {
            assert_eq!(scan(root, On, limits).unwrap_err().to_string(), matches);
        }
        assert!(matches!(
            scan(&root.join("missing"), On, limits),
            Err(SnapshotError::Io(_))
        ));
    }

    #[cfg(unix)]
    #[test]
    fn a_directory_replaced_by_a_symlink_is_never_scanned() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("book");
        let child = root.join("chapter");
        let outside = temp.path().join("outside");
        fs::create_dir_all(&child).unwrap();
        fs::create_dir(&outside).unwrap();
        fs::write(root.join("notes.txt"), b"notes").unwrap();
        fs::write(outside.join("page.png"), b"external").unwrap();
        let result = FolderSnapshot::scan(
            &root,
            FolderRecursion::Unremembered,
            FolderLimits::default(),
            |_| false,
            |_| {
                fs::remove_dir(&child).unwrap();
                std::os::unix::fs::symlink(&outside, &child).unwrap();
                false
            },
        );
        assert!(result.is_err());
    }

    #[test]
    fn a_snapshot_opens_only_the_observed_file() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("book");
        fs::create_dir(&root).unwrap();
        let file = root.join("page.png");
        fs::write(&file, b"page").unwrap();
        let listing = scan(&root, FolderRecursion::Off, FolderLimits::default()).unwrap();
        assert_eq!(listing.open(0).unwrap().stamp().size, 4);
        assert!(listing.open(1).is_err());
        fs::write(&file, b"edited page").unwrap();
        assert!(listing.open(0).is_err());
        fs::remove_file(&file).unwrap();
        assert_eq!(listing.open(0).unwrap_err().kind(), io::ErrorKind::NotFound);
        fs::create_dir(&file).unwrap();
        assert!(listing.open(0).is_err());
        #[cfg(unix)]
        {
            fs::remove_dir(&file).unwrap();
            let outside = temp.path().join("outside.png");
            fs::write(&outside, b"page").unwrap();
            std::os::unix::fs::symlink(&outside, &file).unwrap();
            assert!(listing.open(0).is_err());
            fs::rename(&root, temp.path().join("old")).unwrap();
            fs::create_dir(&root).unwrap();
            assert!(
                listing
                    .open(0)
                    .unwrap_err()
                    .to_string()
                    .contains("root changed")
            );
        }
    }
}
