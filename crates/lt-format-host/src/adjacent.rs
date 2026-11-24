//! The books next to an open book, for the previous, next and parent commands.
//!
//! # The Reading MVP collection
//!
//! NeeView's `PrevBook` and `NextBook` step through the bookshelf's current
//! folder list, and `MoveToParentBook` opens the folder that holds the book.
//! The bookshelf panel arrives in Phase 2, so the Reading MVP uses the
//! collection the panel would show for the open book's place: **the supported
//! folders and archive books in the open book's parent directory**, in the
//! bookshelf's default order.
//!
//! * **Members.** Directories, and files the caller recognises as archive books
//!   (`is_archive`). Names matching the exclusion set (the folder-book
//!   `ExcludeRegexes` default, `^__MACOSX$` and `^\.DS_Store$`), hidden
//!   entries, other files and broken symbolic links are not members. A
//!   symbolic link counts as what it points to, because opening it through the
//!   picker would open that.
//! * **Order.** Upstream's default `FolderSortOrder.First` with
//!   `FolderOrder.FileName`: folders before archives, then the natural name
//!   order of [`lt_core::natural::compare_natural`] on the whole file name.
//!   Names that tie are ordered by their bytes, so the order is total and never
//!   depends on the order the filesystem listed them in.
//! * **Neighbours.** The member before and the member after the open book. The
//!   ends are boundaries and do not wrap, as upstream's non-random orders.
//!   When the open book is no longer a member (it was deleted or renamed, or
//!   it is a single image), it takes the place its name would have, so the
//!   previous and next books are still the ones around that place.
//! * **Parent.** The parent directory opened as a folder book, which needs at
//!   least one supported page directly in it. A parent of only subfolders or
//!   archives would open as an empty book, or (with one subfolder and no pages)
//!   as the book already open, and upstream's `SkipSamePlace` refuses the same
//!   place, so it is not offered. Symbolic links are not pages, as in a folder
//!   book.
//! * **Bounds.** One pass over the directory looks at no more than
//!   [`AdjacentLimits::entries`] entries and [`AdjacentLimits::name_bytes`] of
//!   names. A larger directory is refused instead of cut short, because a
//!   partial listing has no deterministic neighbour.
//!
//! Phase 2's bookshelf replaces this with the panel's own collection, its sort
//! orders and its recursion into places that are not directories.

use std::{
    cmp::Ordering,
    ffi::{OsStr, OsString},
    fs, io,
    path::{Component, Path, PathBuf},
};

use lt_core::natural::compare_natural;
use regex::RegexSet;

/// What a sibling opens as. Folders sort before archives.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum BookKind {
    /// A directory of pages.
    Folder,
    /// A file the caller reads as an archive book.
    Archive,
}

/// One folder or archive book beside the open book.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SiblingBook {
    name: OsString,
    kind: BookKind,
}

impl SiblingBook {
    /// The file name in the parent directory.
    #[must_use]
    pub fn name(&self) -> &OsStr {
        &self.name
    }

    /// Whether this is a folder or an archive.
    #[must_use]
    pub const fn kind(&self) -> BookKind {
        self.kind
    }
}

/// How much of a directory one scan may examine.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AdjacentLimits {
    /// Most entries examined, whether or not they are members.
    pub entries: usize,
    /// Most bytes of native names examined.
    pub name_bytes: usize,
}

impl Default for AdjacentLimits {
    fn default() -> Self {
        Self {
            entries: 100_000,
            name_bytes: 16 << 20,
        }
    }
}

/// Why the neighbours of a book are not known.
#[derive(Debug, thiserror::Error)]
pub enum AdjacentError {
    /// The path has no parent directory to list: it is a filesystem root, or
    /// it ends in `..`.
    #[error("the book has no parent directory")]
    NoParent,
    /// The parent directory could not be read.
    #[error("could not read the parent directory — {0}")]
    Unreadable(#[source] io::Error),
    /// The parent directory is larger than the limits allow.
    #[error("the parent directory is larger than {0} entries or its names are too long")]
    TooLarge(usize),
}

impl AdjacentError {
    /// Whether the system refused access to the parent directory, as a
    /// missing folder grant does.
    #[must_use]
    pub fn is_access_denied(&self) -> bool {
        matches!(self, Self::Unreadable(error) if error.kind() == io::ErrorKind::PermissionDenied)
    }
}

/// The ordered books in an open book's parent directory, and where it stands.
#[derive(Clone, Debug)]
pub struct AdjacentBooks {
    directory: PathBuf,
    books: Vec<SiblingBook>,
    /// Index of the open book, or of the first member after its place.
    position: usize,
    listed: bool,
    has_pages: bool,
}

impl AdjacentBooks {
    /// Lists the parent directory of `active` once.
    ///
    /// `is_archive` says which files open as archive books and `is_page` which
    /// files are pages of a folder book. Both see a path inside the parent
    /// directory whose name `exclusions` did not match.
    ///
    /// # Errors
    ///
    /// Returns [`AdjacentError`] when `active` has no parent, the parent cannot
    /// be read, or it exceeds `limits`.
    pub fn scan(
        active: &Path,
        exclusions: &RegexSet,
        limits: AdjacentLimits,
        is_archive: impl Fn(&Path) -> bool,
        is_page: impl Fn(&Path) -> bool,
    ) -> Result<Self, AdjacentError> {
        // Windows resolves a trailing `..` lexically, so refuse it first.
        if active.components().next_back() == Some(Component::ParentDir) {
            return Err(AdjacentError::NoParent);
        }
        let active = std::path::absolute(active).map_err(AdjacentError::Unreadable)?;
        let (Some(directory), Some(name)) = (active.parent(), active.file_name()) else {
            return Err(AdjacentError::NoParent);
        };
        let mut books = Vec::new();
        let mut has_pages = false;
        let (mut entries, mut name_bytes) = (0, 0);
        for entry in fs::read_dir(directory).map_err(AdjacentError::Unreadable)? {
            let entry = entry.map_err(AdjacentError::Unreadable)?;
            let entry_name = entry.file_name();
            entries += 1;
            name_bytes += entry_name.len();
            if entries > limits.entries || name_bytes > limits.name_bytes {
                return Err(AdjacentError::TooLarge(limits.entries));
            }
            if exclusions.is_match(&entry_name.to_string_lossy()) {
                continue;
            }
            let path = entry.path();
            // An entry that vanished since it was listed is simply not there.
            let Some((metadata, linked)) = resolved_metadata(&entry, &path) else {
                continue;
            };
            if hidden(&entry_name, &metadata) {
                continue;
            }
            if metadata.is_dir() {
                books.push(SiblingBook {
                    name: entry_name,
                    kind: BookKind::Folder,
                });
            } else if metadata.is_file() {
                if is_archive(&path) {
                    books.push(SiblingBook {
                        name: entry_name,
                        kind: BookKind::Archive,
                    });
                } else {
                    // A folder book skips symbolic links, so they are no pages.
                    has_pages = has_pages || (!linked && is_page(&path));
                }
            }
        }
        books.sort_unstable_by(|a, b| compare(&a.name, a.kind, &b.name, b.kind));
        let listed = books
            .iter()
            .position(|book| book.name == name)
            .or_else(|| spelled_on_disk(&directory.join(name), directory, &books));
        let position = listed.unwrap_or_else(|| {
            // Where a missing book would stand. Its kind is guessed from its
            // name, because there is nothing left to ask.
            let kind = if is_archive(&active) {
                BookKind::Archive
            } else {
                BookKind::Folder
            };
            books.partition_point(|book| compare(&book.name, book.kind, name, kind).is_lt())
        });
        Ok(Self {
            directory: directory.to_owned(),
            books,
            position,
            listed: listed.is_some(),
            has_pages,
        })
    }

    /// The parent directory the books are in.
    #[must_use]
    pub fn directory(&self) -> &Path {
        &self.directory
    }

    /// Every member in order.
    #[must_use]
    pub fn books(&self) -> &[SiblingBook] {
        &self.books
    }

    /// Whether the open book is itself a member of the collection.
    #[must_use]
    pub const fn contains_active(&self) -> bool {
        self.listed
    }

    /// The member before the open book, or `None` at the first one.
    #[must_use]
    pub fn previous(&self) -> Option<PathBuf> {
        let index = self.position.checked_sub(1)?;
        Some(self.path(index))
    }

    /// The member after the open book, or `None` at the last one.
    #[must_use]
    pub fn next(&self) -> Option<PathBuf> {
        let index = self.position + usize::from(self.listed);
        (index < self.books.len()).then(|| self.path(index))
    }

    /// The parent directory, when it opens as a folder book of its own pages.
    #[must_use]
    pub fn parent(&self) -> Option<&Path> {
        self.has_pages.then_some(self.directory.as_path())
    }

    fn path(&self, index: usize) -> PathBuf {
        self.directory.join(&self.books[index].name)
    }
}

/// The order of the bookshelf: folders first, natural by name, and the name's
/// bytes when natural order ties, so no two different names are ever equal.
fn compare(a: &OsStr, a_kind: BookKind, b: &OsStr, b_kind: BookKind) -> Ordering {
    a_kind
        .cmp(&b_kind)
        .then_with(|| compare_natural(&a.to_string_lossy(), &b.to_string_lossy()))
        .then_with(|| a.as_encoded_bytes().cmp(b.as_encoded_bytes()))
}

/// The metadata of what the entry is, following a symbolic link once, and
/// whether it is a link.
fn resolved_metadata(entry: &fs::DirEntry, path: &Path) -> Option<(fs::Metadata, bool)> {
    let linked = entry.file_type().ok()?.is_symlink();
    let metadata = if linked {
        fs::metadata(path).ok()?
    } else {
        entry.metadata().ok()?
    };
    Some((metadata, linked))
}

/// The member that `active` is, when it was spelled differently from the
/// directory entry (a filesystem that ignores case lets either open it).
fn spelled_on_disk(active: &Path, directory: &Path, books: &[SiblingBook]) -> Option<usize> {
    // A link is its own entry, never the book it points to.
    if fs::symlink_metadata(active).ok()?.is_symlink() {
        return None;
    }
    let real = fs::canonicalize(active).ok()?;
    if real.parent()? != fs::canonicalize(directory).ok()? {
        return None;
    }
    let name = real.file_name()?;
    books.iter().position(|book| book.name == name)
}

#[cfg(unix)]
fn hidden(name: &OsStr, _metadata: &fs::Metadata) -> bool {
    name.as_encoded_bytes().first() == Some(&b'.')
}

#[cfg(windows)]
fn hidden(_name: &OsStr, metadata: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt as _;
    const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
    metadata.file_attributes() & FILE_ATTRIBUTE_HIDDEN != 0
}
