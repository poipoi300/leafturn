//! In-memory library state and the merge that makes an import idempotent.
//!
//! Every record has an identity that does not depend on where it sat in the
//! source file, so merging the same batch twice changes nothing. The storage
//! engine is not part of this module.

use std::collections::{BTreeMap, BTreeSet};

use lt_core::book_setting::BookSetting;

/// An instant in 100 ns units since the Unix epoch, the resolution of .NET `DateTime`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Timestamp(pub i64);

/// Identity of a book, page or folder: the location as its origin spelled it.
///
/// For records imported from NeeView this is the Windows path or query string
/// after upstream's own normalisation. It stays the identity when the location
/// is later remapped or relinked, so remapping never duplicates a record.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct LocatorKey(pub String);

/// Where a [`LocatorKey`] points on this machine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Resolution {
    /// No mapping rule covers the location; the record waits for relinking.
    Unresolved,
    /// A mapping rule produced this native path. Existence is not implied.
    Mapped(String),
    /// The location is a virtual scheme with no file-system path.
    Virtual,
}

/// A location as it was written, and where it points now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Located {
    /// The location exactly as its origin spelled it, kept for relinking.
    pub original: String,
    /// Where it points on this machine.
    pub resolution: Resolution,
}

/// What is remembered about one book.
#[derive(Clone, Debug, PartialEq)]
pub struct BookRecord {
    /// Reading settings, including the page to resume on.
    pub setting: BookSetting,
    /// Seed of the random page order, 0 when unset.
    pub sort_seed: i32,
    /// When the book was last read. `None` for a book known only through a bookmark.
    pub last_access: Option<Timestamp>,
}

/// Names of the folders from the tree root down to a node's parent.
pub type FolderPath = Vec<String>;

/// Identity of a leaf in a user-arranged tree.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct TreeLeafId {
    /// Folder holding the leaf.
    pub folder: FolderPath,
    /// What the leaf points at.
    pub target: LocatorKey,
    /// Distinguishes repeated targets within one folder, in file order.
    pub occurrence: usize,
}

/// A bookmark folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BookmarkFolder {
    /// Position among its siblings.
    pub position: usize,
    /// Label colour as upstream wrote it.
    pub color: Option<String>,
    /// When the folder was last added to.
    pub entry_time: Option<Timestamp>,
}

/// A bookmarked book.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bookmark {
    /// Position among its siblings.
    pub position: usize,
    /// User-given name; `None` shows the book's own name.
    pub name: Option<String>,
    /// When the bookmark was added.
    pub entry_time: Option<Timestamp>,
    /// Upstream had marked the target as missing.
    pub unlinked: bool,
}

/// A quick-access entry: a folder or a saved query.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QuickAccess {
    /// Position among its siblings.
    pub position: usize,
    /// User-given name.
    pub name: Option<String>,
    /// Search words stored with the entry.
    pub search: Option<String>,
}

/// Remembered state of one bookshelf folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FolderState {
    /// Upstream `FolderOrder` name; `None` follows the configured default.
    pub order: Option<String>,
    /// Explicit recursion choice; `None` inherits from the parent folder.
    pub recursive: Option<bool>,
    /// Seed of the random shelf order, 0 when unset.
    pub seed: i32,
    /// Book name to thumbnail target, as upstream stored them.
    pub thumbnails: BTreeMap<String, String>,
}

/// One playlist entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlaylistItem {
    /// The page or book the entry shows.
    pub target: LocatorKey,
    /// User-given name.
    pub name: Option<String>,
    /// Upstream had marked the target as missing.
    pub unlinked: bool,
}

/// Records of one kind, keyed by identity.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Records {
    /// Original spelling and native location of every key used below.
    pub locations: BTreeMap<LocatorKey, Located>,
    /// Per-book memory, shared by history and bookmarks.
    pub books: BTreeMap<LocatorKey, BookRecord>,
    /// Bookmark folders by their full path.
    pub bookmark_folders: BTreeMap<FolderPath, BookmarkFolder>,
    /// Bookmarks.
    pub bookmarks: BTreeMap<TreeLeafId, Bookmark>,
    /// Quick-access folders by their full path, with their position.
    pub quick_access_folders: BTreeMap<FolderPath, usize>,
    /// Quick-access entries.
    pub quick_access: BTreeMap<TreeLeafId, QuickAccess>,
    /// Bookshelf folder state.
    pub folders: BTreeMap<LocatorKey, FolderState>,
    /// Playlists by file name.
    pub playlists: BTreeMap<String, Vec<PlaylistItem>>,
}

/// SHA-256 of an import source's files, in hexadecimal.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct SourceFingerprint(pub String);

/// The kinds of record a merge reports on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum RecordKind {
    /// [`Records::locations`].
    Location,
    /// [`Records::books`].
    Book,
    /// [`Records::bookmark_folders`].
    BookmarkFolder,
    /// [`Records::bookmarks`].
    Bookmark,
    /// [`Records::quick_access_folders`].
    QuickAccessFolder,
    /// [`Records::quick_access`].
    QuickAccess,
    /// [`Records::folders`].
    Folder,
    /// Entries of [`Records::playlists`].
    PlaylistItem,
}

/// What a merge did to one kind of record.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Tally {
    /// Records that did not exist before.
    pub inserted: usize,
    /// Existing records replaced by newer incoming ones.
    pub updated: usize,
    /// Incoming records equal to what was already there.
    pub unchanged: usize,
    /// Incoming records older than the existing one, left out.
    pub stale: usize,
    /// Incoming records that differ with no rule to pick a winner; the existing one is kept.
    pub conflicts: usize,
}

/// An incoming record that lost to a different existing one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MergeConflict {
    /// Kind of the record.
    pub kind: RecordKind,
    /// Its identity, rendered for a report.
    pub identity: String,
}

/// Result of [`Library::merge`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MergeReport {
    /// Counts per record kind.
    pub tallies: BTreeMap<RecordKind, Tally>,
    /// Every record counted under [`Tally::conflicts`].
    pub conflicts: Vec<MergeConflict>,
    /// The source had been merged before.
    pub source_seen: bool,
}

impl MergeReport {
    /// Whether the merge left the library exactly as it was.
    #[must_use]
    pub fn is_noop(&self) -> bool {
        self.tallies
            .values()
            .all(|tally| tally.inserted == 0 && tally.updated == 0)
    }
}

/// How an incoming record that differs from the existing one is merged.
pub(crate) enum Verdict {
    /// The incoming record replaces the existing one.
    Replace,
    /// The incoming record is older and is left out.
    Stale,
    /// Nothing picks a winner; the existing record is kept.
    Conflict,
}

/// A location: an unresolved incoming location never clears a resolution,
/// and a new mapping or virtual scheme replaces the old one.
pub(crate) fn location_verdict(new: &Located) -> Verdict {
    match new.resolution {
        Resolution::Unresolved => Verdict::Stale,
        Resolution::Mapped(_) | Resolution::Virtual => Verdict::Replace,
    }
}

/// A book: the more recent reading wins; history outranks memory known only
/// through a bookmark; the same instant with different contents conflicts.
pub(crate) fn book_verdict(old: &BookRecord, new: &BookRecord) -> Verdict {
    match (old.last_access, new.last_access) {
        (Some(old), Some(new)) if new > old => Verdict::Replace,
        (Some(old), Some(new)) if new < old => Verdict::Stale,
        (None, Some(_)) => Verdict::Replace,
        (Some(_), None) => Verdict::Stale,
        (Some(_), Some(_)) | (None, None) => Verdict::Conflict,
    }
}

/// Library state: the records plus the sources already merged into them.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Library {
    /// The records.
    pub records: Records,
    /// Fingerprints of merged import sources.
    pub sources: BTreeSet<SourceFingerprint>,
}

impl Library {
    /// Merges a staged batch. Either every record is considered or, on a
    /// panic, `self` keeps its previous value: the merge runs on a copy.
    ///
    /// Rules, per kind:
    /// - a book read more recently replaces an older memory; an older one is
    ///   stale; the same instant with different contents is a conflict;
    /// - a location replaces an unresolved one, and a new mapping replaces an
    ///   old mapping; an unresolved incoming location never clears a mapping,
    ///   and a second spelling of a known location does not replace the first;
    /// - playlist entries are matched by target and occurrence, new ones are
    ///   appended in order;
    /// - everything else is inserted when absent and conflicts when different.
    pub fn merge(&mut self, source: SourceFingerprint, incoming: Records) -> MergeReport {
        let mut next = self.clone();
        let mut report = MergeReport {
            source_seen: self.sources.contains(&source),
            ..MergeReport::default()
        };
        let records = &mut next.records;

        // The spelling first recorded stays; only the resolution is merged.
        let mut locations = incoming.locations;
        for (key, located) in &mut locations {
            if let Some(known) = records.locations.get(key) {
                located.original.clone_from(&known.original);
            }
        }
        merge_table(
            RecordKind::Location,
            &mut records.locations,
            locations,
            &mut report,
            |_, new| location_verdict(new),
        );
        merge_table(
            RecordKind::Book,
            &mut records.books,
            incoming.books,
            &mut report,
            book_verdict,
        );
        merge_table(
            RecordKind::BookmarkFolder,
            &mut records.bookmark_folders,
            incoming.bookmark_folders,
            &mut report,
            |_, _| Verdict::Conflict,
        );
        merge_table(
            RecordKind::Bookmark,
            &mut records.bookmarks,
            incoming.bookmarks,
            &mut report,
            |_, _| Verdict::Conflict,
        );
        merge_table(
            RecordKind::QuickAccessFolder,
            &mut records.quick_access_folders,
            incoming.quick_access_folders,
            &mut report,
            |_, _| Verdict::Conflict,
        );
        merge_table(
            RecordKind::QuickAccess,
            &mut records.quick_access,
            incoming.quick_access,
            &mut report,
            |_, _| Verdict::Conflict,
        );
        merge_table(
            RecordKind::Folder,
            &mut records.folders,
            incoming.folders,
            &mut report,
            |_, _| Verdict::Conflict,
        );
        for (name, items) in incoming.playlists {
            merge_playlist(
                &name,
                records.playlists.entry(name.clone()).or_default(),
                items,
                &mut report,
            );
        }

        next.sources.insert(source);
        *self = next;
        report
    }
}

fn merge_table<K: Ord + std::fmt::Debug, V: PartialEq>(
    kind: RecordKind,
    table: &mut BTreeMap<K, V>,
    incoming: BTreeMap<K, V>,
    report: &mut MergeReport,
    decide: impl Fn(&V, &V) -> Verdict,
) {
    let tally = report.tallies.entry(kind).or_default();
    for (key, value) in incoming {
        let Some(existing) = table.get(&key) else {
            table.insert(key, value);
            tally.inserted += 1;
            continue;
        };
        if *existing == value {
            tally.unchanged += 1;
            continue;
        }
        match decide(existing, &value) {
            Verdict::Replace => {
                table.insert(key, value);
                tally.updated += 1;
            }
            Verdict::Stale => tally.stale += 1,
            Verdict::Conflict => {
                tally.conflicts += 1;
                report.conflicts.push(MergeConflict {
                    kind,
                    identity: format!("{key:?}"),
                });
            }
        }
    }
}

fn merge_playlist(
    name: &str,
    existing: &mut Vec<PlaylistItem>,
    incoming: Vec<PlaylistItem>,
    report: &mut MergeReport,
) {
    let tally = report.tallies.entry(RecordKind::PlaylistItem).or_default();
    // Positions of each target among the entries present before this merge,
    // so matching the n-th occurrence does not rescan the playlist.
    let mut positions: BTreeMap<LocatorKey, Vec<usize>> = BTreeMap::new();
    for (index, entry) in existing.iter().enumerate() {
        positions
            .entry(entry.target.clone())
            .or_default()
            .push(index);
    }
    let mut seen: BTreeMap<LocatorKey, usize> = BTreeMap::new();
    for item in incoming {
        let occurrence = seen.entry(item.target.clone()).or_default();
        let matched = positions
            .get(&item.target)
            .and_then(|indexes| indexes.get(*occurrence))
            .map(|&index| &existing[index]);
        *occurrence += 1;
        match matched {
            None => {
                existing.push(item);
                tally.inserted += 1;
            }
            Some(found) if *found == item => tally.unchanged += 1,
            Some(_) => {
                tally.conflicts += 1;
                report.conflicts.push(MergeConflict {
                    kind: RecordKind::PlaylistItem,
                    identity: format!("{name}: {}", item.target.0),
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(path: &str) -> LocatorKey {
        LocatorKey(path.to_owned())
    }

    fn book(page: &str, last_access: Option<i64>) -> BookRecord {
        BookRecord {
            setting: BookSetting {
                page: page.to_owned(),
                ..BookSetting::default()
            },
            sort_seed: 0,
            last_access: last_access.map(Timestamp),
        }
    }

    fn item(path: &str, name: Option<&str>) -> PlaylistItem {
        PlaylistItem {
            target: key(path),
            name: name.map(str::to_owned),
            unlinked: false,
        }
    }

    fn located(original: &str, resolution: Resolution) -> Located {
        Located {
            original: original.to_owned(),
            resolution,
        }
    }

    fn fingerprint(text: &str) -> SourceFingerprint {
        SourceFingerprint(text.to_owned())
    }

    fn batch() -> Records {
        let mut records = Records::default();
        records.locations.insert(
            key(r"D:\a.zip"),
            located(r"d:\a.zip", Resolution::Mapped("/mnt/d/a.zip".into())),
        );
        records
            .books
            .insert(key(r"D:\a.zip"), book("003.jpg", Some(10)));
        records.bookmark_folders.insert(
            vec!["Manga".into()],
            BookmarkFolder {
                position: 0,
                color: None,
                entry_time: None,
            },
        );
        records.bookmarks.insert(
            TreeLeafId {
                folder: vec!["Manga".into()],
                target: key(r"D:\a.zip"),
                occurrence: 0,
            },
            Bookmark {
                position: 0,
                name: None,
                entry_time: Some(Timestamp(5)),
                unlinked: false,
            },
        );
        records
            .quick_access_folders
            .insert(vec!["Pinned".into()], 0);
        records.quick_access.insert(
            TreeLeafId {
                folder: vec![],
                target: key(r"D:\"),
                occurrence: 0,
            },
            QuickAccess {
                position: 1,
                name: None,
                search: None,
            },
        );
        records.folders.insert(
            key(r"D:\"),
            FolderState {
                order: Some("TimeStamp".into()),
                recursive: None,
                seed: 0,
                thumbnails: BTreeMap::new(),
            },
        );
        records.playlists.insert(
            "Default.nvpls".into(),
            vec![
                item(r"D:\a.zip\001.jpg", None),
                item(r"D:\a.zip\001.jpg", Some("again")),
            ],
        );
        records
    }

    #[test]
    fn merging_the_same_batch_twice_changes_nothing() {
        let mut library = Library::default();
        let first = library.merge(fingerprint("s1"), batch());
        assert!(!first.source_seen);
        assert_eq!(first.tallies[&RecordKind::PlaylistItem].inserted, 2);
        let snapshot = library.clone();

        let second = library.merge(fingerprint("s1"), batch());
        assert!(second.source_seen);
        assert!(second.is_noop());
        assert!(second.conflicts.is_empty());
        assert_eq!(library, snapshot);
    }

    #[test]
    fn newer_reading_replaces_older_and_older_is_stale() {
        let mut library = Library::default();
        let mut first = Records::default();
        first.books.insert(key("a"), book("001.jpg", Some(10)));
        library.merge(fingerprint("s1"), first);

        let mut newer = Records::default();
        newer.books.insert(key("a"), book("009.jpg", Some(20)));
        let report = library.merge(fingerprint("s2"), newer);
        assert_eq!(report.tallies[&RecordKind::Book].updated, 1);
        assert_eq!(library.records.books[&key("a")].setting.page, "009.jpg");

        let mut older = Records::default();
        older.books.insert(key("a"), book("002.jpg", Some(15)));
        let report = library.merge(fingerprint("s3"), older);
        assert_eq!(report.tallies[&RecordKind::Book].stale, 1);
        assert!(report.is_noop());
        assert_eq!(library.records.books[&key("a")].setting.page, "009.jpg");
    }

    #[test]
    fn history_outranks_bookmark_only_memory_and_ties_conflict() {
        let mut library = Library::default();
        let mut bookmarked = Records::default();
        bookmarked.books.insert(key("a"), book("001.jpg", None));
        bookmarked.books.insert(key("b"), book("001.jpg", Some(10)));
        bookmarked.books.insert(key("c"), book("001.jpg", None));
        library.merge(fingerprint("s1"), bookmarked);

        let mut incoming = Records::default();
        incoming.books.insert(key("a"), book("004.jpg", Some(10)));
        incoming.books.insert(key("b"), book("004.jpg", Some(10)));
        incoming.books.insert(key("c"), book("004.jpg", None));
        let report = library.merge(fingerprint("s2"), incoming);
        let tally = report.tallies[&RecordKind::Book];
        assert_eq!((tally.updated, tally.conflicts), (1, 2));
        assert_eq!(library.records.books[&key("a")].setting.page, "004.jpg");
        assert_eq!(library.records.books[&key("b")].setting.page, "001.jpg");

        let mut reverse = Records::default();
        reverse.books.insert(key("a"), book("001.jpg", None));
        let report = library.merge(fingerprint("s3"), reverse);
        assert_eq!(report.tallies[&RecordKind::Book].stale, 1);
    }

    #[test]
    fn a_mapping_replaces_unresolved_but_is_never_cleared() {
        let mut library = Library::default();
        let mut unresolved = Records::default();
        unresolved
            .locations
            .insert(key("a"), located("A", Resolution::Unresolved));
        library.merge(fingerprint("s1"), unresolved.clone());

        let mut mapped = Records::default();
        mapped
            .locations
            .insert(key("a"), located("a", Resolution::Mapped("/mnt/a".into())));
        let report = library.merge(fingerprint("s1"), mapped.clone());
        assert_eq!(report.tallies[&RecordKind::Location].updated, 1);
        assert_eq!(
            library.records.locations[&key("a")],
            located("A", Resolution::Mapped("/mnt/a".into())),
            "the first spelling is kept for relinking"
        );

        let report = library.merge(fingerprint("s1"), unresolved);
        assert_eq!(report.tallies[&RecordKind::Location].stale, 1);
        let report = library.merge(fingerprint("s1"), mapped);
        assert_eq!(report.tallies[&RecordKind::Location].unchanged, 1);
        assert_eq!(
            library.records.locations[&key("a")].resolution,
            Resolution::Mapped("/mnt/a".into())
        );
    }

    #[test]
    fn rearranged_tree_records_conflict_and_keep_the_existing_arrangement() {
        let mut library = Library::default();
        library.merge(fingerprint("s1"), batch());

        let mut moved = batch();
        for bookmark in moved.bookmarks.values_mut() {
            bookmark.position = 4;
        }
        for folder in moved.folders.values_mut() {
            folder.order = Some("Size".into());
        }
        let report = library.merge(fingerprint("s2"), moved);
        assert_eq!(report.tallies[&RecordKind::Bookmark].conflicts, 1);
        assert_eq!(report.tallies[&RecordKind::Folder].conflicts, 1);
        assert_eq!(report.conflicts.len(), 2);
        assert_eq!(
            library
                .records
                .bookmarks
                .values()
                .next()
                .map(|bookmark| bookmark.position),
            Some(0)
        );
    }

    #[test]
    fn playlist_entries_append_by_occurrence_and_renames_conflict() {
        let mut library = Library::default();
        library.merge(fingerprint("s1"), batch());

        let mut grown = Records::default();
        grown.playlists.insert(
            "Default.nvpls".into(),
            vec![
                item(r"D:\a.zip\001.jpg", None),
                item(r"D:\a.zip\001.jpg", Some("renamed")),
                item(r"D:\b.zip", None),
            ],
        );
        let report = library.merge(fingerprint("s2"), grown);
        let tally = report.tallies[&RecordKind::PlaylistItem];
        assert_eq!(
            (tally.inserted, tally.unchanged, tally.conflicts),
            (1, 1, 1)
        );
        let names: Vec<_> = library.records.playlists["Default.nvpls"]
            .iter()
            .map(|entry| entry.name.as_deref())
            .collect();
        assert_eq!(names, [None, Some("again"), None]);
    }
}
