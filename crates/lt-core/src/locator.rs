//! Durable page locators and reconciliation across source revisions.

use std::{borrow::Borrow, path::PathBuf, sync::Arc, time::SystemTime};

/// Native identity of a local filesystem object, when available.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct FileId {
    /// Volume or device identifier.
    pub volume: u64,
    /// File identifier within the volume.
    pub file: u64,
}

/// Metadata evidence observed together from a filesystem object.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct FileStamp {
    /// Native identity, if exposed by the platform.
    pub id: Option<FileId>,
    /// Number of filesystem names linked to this object, if reported.
    pub links: Option<u64>,
    /// Size at observation.
    pub size: u64,
    /// Last modification, if reported.
    pub modified: Option<SystemTime>,
    /// Last metadata change, if available.
    pub changed: Option<(i64, i64)>,
}

/// Persistent location and revision evidence for the outermost source.
#[derive(Clone, Debug, Eq, PartialEq, Hash)]
pub struct RootLocator {
    /// Absolute native path. Its platform encoding is independent of display text.
    pub path: PathBuf,
    /// Observed filesystem evidence.
    pub stamp: FileStamp,
}

/// One container traversed on the way to a nested page occurrence.
#[derive(Clone, Debug, Eq, PartialEq, Hash)]
pub enum ContainerStep {
    /// An archive file inside a folder book, stored as a native relative path.
    File(PathBuf),
    /// An archive member inside a parent archive, including exact duplicate names.
    Member {
        /// Original container bytes.
        raw_name: Arc<[u8]>,
        /// Zero-based occurrence among members with those exact bytes.
        duplicate: u32,
    },
}

impl ContainerStep {
    fn same_name(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Member { raw_name: a, .. }, Self::Member { raw_name: b, .. }) => a == b,
            _ => self == other,
        }
    }
}

/// Provider-specific name of a page occurrence, independent of sorting and filtering.
#[derive(Clone, Debug, Eq, PartialEq, Hash)]
pub enum PageSelector {
    /// The root itself is the page.
    Loose,
    /// A file inside a folder book, stored as a native relative path.
    File(PathBuf),
    /// An archive member, including exact duplicate names.
    Member {
        /// Original container bytes.
        raw_name: Arc<[u8]>,
        /// Zero-based occurrence among members with those exact bytes.
        duplicate: u32,
    },
    /// A member inside one or more nested archives.
    Nested {
        /// Outer-to-inner containers traversed from the book root.
        containers: Arc<[ContainerStep]>,
        /// Original container bytes of the leaf member.
        raw_name: Arc<[u8]>,
        /// Zero-based occurrence among members with those exact bytes in the innermost archive.
        duplicate: u32,
    },
}

/// An archive member identity within one immutable source revision.
#[derive(Clone, Debug, Eq, PartialEq, Hash)]
pub enum DecodeMember {
    /// The built-in ZIP reader's physical central-directory slot.
    ZipSlot(u64),
    /// A provider-scoped raw member occurrence. Live provider tokens stay in
    /// the worker's read capability.
    Provider {
        /// Provider identity and version.
        provider: Arc<str>,
        /// Original name and duplicate ordinal.
        occurrence: PageSelector,
    },
    /// A chain of container-to-leaf member identities across nested archives.
    Nested(Arc<[DecodeMember]>),
}

/// Evidence associated with a selector at the time it was saved.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PageEvidence {
    /// Filesystem metadata for the page file.
    File(FileStamp),
    /// Archive member metadata in the listing.
    Member {
        /// Unpacked size, if supplied by the provider.
        size: Option<u64>,
        /// A content digest, if already known.
        digest: Option<[u8; 32]>,
    },
    /// Physical identity in the saved revision of a built-in ZIP book.
    ZipMember {
        /// Unpacked size of the encoded image.
        size: u64,
        /// Offset of the member's local header.
        header_offset: u64,
        /// CRC recorded by the central directory.
        crc32: u32,
    },
    /// Nested archive member metadata, optionally anchored to an outer archive file's stamp.
    NestedMember {
        /// Filesystem metadata of the outermost archive file when rooted in a folder.
        archive: Option<FileStamp>,
        /// Unpacked size of the leaf member, if supplied by the provider.
        size: Option<u64>,
        /// A content digest of the leaf member, if already known.
        digest: Option<[u8; 32]>,
    },
}

/// A root-relative durable page occurrence.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OccurrenceLocator {
    /// Original selector.
    pub selector: PageSelector,
    /// Original evidence.
    pub evidence: PageEvidence,
}

/// A page locator that can be retained when the book closes.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PageLocator {
    /// Root of the book.
    pub root: RootLocator,
    /// Selected occurrence.
    pub occurrence: OccurrenceLocator,
}

/// Result of reconciling an older locator against current occurrences.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Resolution<T> {
    /// Unique matching selector and evidence in the same source revision.
    Exact(T),
    /// Unique match supported by independent evidence.
    Recovered(T),
    /// No candidate for that location or evidence.
    Missing,
    /// The location is occupied, but its old occurrence cannot be verified.
    Changed,
    /// More than one candidate could be the old occurrence.
    Ambiguous,
}

impl PageLocator {
    /// Resolves against all current occurrences, including ones hidden by the page filter.
    ///
    /// A duplicate number is authoritative only in the original archive revision.
    /// A file ID or digest can recover a moved occurrence, provided it is unique.
    pub fn resolve<T: Copy>(
        &self,
        root: &RootLocator,
        candidates: impl IntoIterator<Item = (T, impl Borrow<OccurrenceLocator>)>,
    ) -> Resolution<T> {
        let same_path = self.root.path == root.path;
        let same_file = self.root.stamp.id.is_some() && self.root.stamp.id == root.stamp.id;
        if !same_path && !same_file {
            return Resolution::Missing;
        }

        let same_revision = same_path && self.root.stamp == root.stamp;
        let mut exact = None;
        let mut recovered = None;
        let mut ambiguous_recovery = false;
        let mut at_location = 0;
        let mut possible_duplicates = 0;
        for (id, candidate) in candidates {
            let candidate = candidate.borrow();
            let same_selector = self.occurrence.selector == candidate.selector;
            let same_name = self.occurrence.selector.same_name(&candidate.selector);
            at_location += usize::from(same_name);
            if same_revision
                && same_selector
                && self
                    .occurrence
                    .evidence
                    .matches_revision(candidate.evidence)
            {
                if exact.replace(id).is_some() {
                    return Resolution::Ambiguous;
                }
            } else if self
                .occurrence
                .evidence
                .identifies(candidate.evidence, same_path && same_selector)
            {
                ambiguous_recovery |= recovered.replace(id).is_some();
            } else if same_name
                && self
                    .occurrence
                    .evidence
                    .could_be_duplicate(candidate.evidence)
            {
                possible_duplicates += 1;
            }
        }
        if let Some(id) = exact {
            return Resolution::Exact(id);
        }
        if ambiguous_recovery || (recovered.is_some() && possible_duplicates > 0) {
            return Resolution::Ambiguous;
        }
        if let Some(id) = recovered {
            return Resolution::Recovered(id);
        }
        match (at_location, possible_duplicates) {
            (0, _) => Resolution::Missing,
            (_, 2..) => Resolution::Ambiguous,
            _ => Resolution::Changed,
        }
    }
}

impl PageSelector {
    fn same_name(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Member { raw_name: a, .. }, Self::Member { raw_name: b, .. }) => a == b,
            (
                Self::Nested {
                    containers: ca,
                    raw_name: a,
                    ..
                },
                Self::Nested {
                    containers: cb,
                    raw_name: b,
                    ..
                },
            ) => {
                a == b
                    && ca.len() == cb.len()
                    && ca.iter().zip(cb.iter()).all(|(x, y)| x.same_name(y))
            }
            _ => self == other,
        }
    }
}

fn file_stamp_identifies(a: FileStamp, b: FileStamp, same_location: bool) -> bool {
    a.id.is_some()
        && a.id == b.id
        && a.size == b.size
        && a.modified.is_some()
        && a.modified == b.modified
        && if same_location {
            a.changed == b.changed
        } else {
            a.links == Some(1) && b.links == Some(1)
        }
}

impl PageEvidence {
    fn matches_revision(self, other: Self) -> bool {
        self == other
            || matches!(
                (self, other),
                (
                    Self::Member { size: Some(legacy), digest: None },
                    Self::ZipMember { size, .. }
                )
                | (
                    Self::ZipMember { size, .. },
                    Self::Member { size: Some(legacy), digest: None }
                ) if legacy == size
            )
    }

    fn identifies(self, other: Self, same_location: bool) -> bool {
        match (self, other) {
            (Self::File(a), Self::File(b)) => file_stamp_identifies(a, b, same_location),
            (
                Self::Member {
                    digest: Some(a), ..
                },
                Self::Member {
                    digest: Some(b), ..
                },
            ) => a == b,
            (
                Self::NestedMember {
                    archive: aa,
                    size: sa,
                    digest: da,
                },
                Self::NestedMember {
                    archive: ab,
                    size: sb,
                    digest: db,
                },
            ) => match (da, db) {
                (Some(a), Some(b)) => a == b,
                _ => {
                    same_location
                        && matches!((aa, ab), (Some(a), Some(b)) if file_stamp_identifies(a, b, true))
                        && sa == sb
                }
            },
            _ => false,
        }
    }

    fn could_be_duplicate(self, other: Self) -> bool {
        match (self, other) {
            (Self::ZipMember { size: a, .. }, Self::ZipMember { size: b, .. }) => a == b,
            (Self::ZipMember { size, .. }, Self::Member { size: other, .. })
            | (Self::Member { size: other, .. }, Self::ZipMember { size, .. }) => {
                compatible(Some(size), other)
            }
            (
                Self::Member {
                    size: a,
                    digest: da,
                },
                Self::Member {
                    size: b,
                    digest: db,
                },
            )
            | (
                Self::NestedMember {
                    size: a,
                    digest: da,
                    ..
                },
                Self::NestedMember {
                    size: b,
                    digest: db,
                    ..
                },
            ) => compatible(a, b) && compatible(da, db),
            _ => false,
        }
    }
}

fn compatible<T: Eq>(a: Option<T>, b: Option<T>) -> bool {
    a.is_none() || b.is_none() || a == b
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stamp(size: u64) -> FileStamp {
        FileStamp {
            id: Some(FileId { volume: 1, file: 2 }),
            size,
            links: Some(1),
            modified: Some(SystemTime::UNIX_EPOCH),
            changed: None,
        }
    }

    fn member(duplicate: u32, digest: Option<[u8; 32]>) -> OccurrenceLocator {
        OccurrenceLocator {
            selector: PageSelector::Member {
                raw_name: Arc::from(b"page.png".as_slice()),
                duplicate,
            },
            evidence: PageEvidence::Member {
                size: Some(10),
                digest,
            },
        }
    }

    #[test]
    fn locator_resolution_refuses_ambiguous_matches() {
        let mut root = RootLocator {
            path: "book.cbz".into(),
            stamp: stamp(10),
        };
        let mut old = PageLocator {
            root: root.clone(),
            occurrence: member(0, Some([1; 32])),
        };
        let exact = member(0, Some([1; 32]));
        let duplicate = member(1, Some([1; 32]));
        assert_eq!(
            old.resolve(&root, [(0, &exact), (1, &duplicate)]),
            Resolution::Exact(0)
        );
        assert_eq!(
            old.resolve(&root, [(0, &exact), (1, &exact)]),
            Resolution::Ambiguous
        );

        root.stamp.size += 1;
        let replaced = member(0, Some([2; 32]));
        assert_eq!(
            old.resolve(&root, [(0, &replaced), (1, &duplicate)]),
            Resolution::Recovered(1)
        );
        assert_eq!(
            old.resolve(&root, [(0, &exact), (1, &duplicate)]),
            Resolution::Ambiguous
        );
        assert_eq!(old.resolve(&root, [(0, &replaced)]), Resolution::Changed);
        let unverified = member(2, None);
        assert_eq!(
            old.resolve(&root, [(0, &duplicate), (1, &unverified)]),
            Resolution::Ambiguous
        );
        assert_eq!(
            old.resolve(&root, std::iter::empty::<(u32, &OccurrenceLocator)>()),
            Resolution::Missing
        );

        old.occurrence = member(0, None);
        assert_eq!(
            old.resolve(&root, [(0, &exact), (1, &duplicate)]),
            Resolution::Ambiguous
        );
        root.path = "elsewhere.cbz".into();
        root.stamp.id = None;
        assert_eq!(old.resolve(&root, [(0, &exact)]), Resolution::Missing);
    }

    #[test]
    fn file_recovery_requires_identity_and_unchanged_content_metadata() {
        let mut root = RootLocator {
            path: "book".into(),
            stamp: stamp(0),
        };
        let occurrence = OccurrenceLocator {
            selector: PageSelector::File("original.png".into()),
            evidence: PageEvidence::File(stamp(3)),
        };
        let old = PageLocator {
            root: root.clone(),
            occurrence: occurrence.clone(),
        };
        root.stamp.size = 1;
        let mut moved = occurrence.clone();
        moved.selector = PageSelector::File("moved.png".into());
        assert_eq!(old.resolve(&root, [(0, &moved)]), Resolution::Recovered(0));
        assert_eq!(
            old.resolve(&root, [(0, &occurrence), (1, &moved)]),
            Resolution::Ambiguous
        );
        let edited = OccurrenceLocator {
            evidence: PageEvidence::File(stamp(4)),
            ..occurrence
        };
        assert_eq!(old.resolve(&root, [(0, &edited)]), Resolution::Changed);
        let touched = OccurrenceLocator {
            evidence: PageEvidence::File(FileStamp {
                changed: Some((1, 0)),
                ..stamp(3)
            }),
            ..old.occurrence.clone()
        };
        assert_eq!(old.resolve(&root, [(0, &touched)]), Resolution::Changed);
    }

    #[test]
    fn another_hard_link_never_recovers_a_filtered_occurrence() {
        let root = RootLocator {
            path: "book".into(),
            stamp: stamp(0),
        };
        let shared = PageEvidence::File(FileStamp {
            links: Some(2),
            ..stamp(3)
        });
        let old = PageLocator {
            root: root.clone(),
            occurrence: OccurrenceLocator {
                selector: PageSelector::File("cover.png".into()),
                evidence: shared,
            },
        };
        let other = OccurrenceLocator {
            selector: PageSelector::File("alias.png".into()),
            evidence: shared,
        };
        assert_eq!(old.resolve(&root, [(0, &other)]), Resolution::Missing);
    }

    #[test]
    fn nested_archive_locators_resolve_exact_recovered_changed_missing_and_ambiguous() {
        let mut root = RootLocator {
            path: "outer.cbz".into(),
            stamp: stamp(100),
        };
        let nested = |outer_dup: u32, leaf_dup: u32, digest: Option<[u8; 32]>| OccurrenceLocator {
            selector: PageSelector::Nested {
                containers: Arc::from([ContainerStep::Member {
                    raw_name: Arc::from(b"ch1.zip".as_slice()),
                    duplicate: outer_dup,
                }]),
                raw_name: Arc::from(b"01.png".as_slice()),
                duplicate: leaf_dup,
            },
            evidence: PageEvidence::NestedMember {
                archive: None,
                size: Some(42),
                digest,
            },
        };
        let first = nested(0, 0, Some([9; 32]));
        let second = nested(1, 0, Some([8; 32]));
        let old = PageLocator {
            root: root.clone(),
            occurrence: first.clone(),
        };
        assert_eq!(
            old.resolve(&root, [(0, &first), (1, &second)]),
            Resolution::Exact(0)
        );
        // Rewritten outer archive: unique digest recovers even if duplicate ordinal shifts.
        root.stamp.size += 1;
        let shifted = nested(1, 0, Some([9; 32]));
        assert_eq!(
            old.resolve(&root, [(0, &nested(0, 0, Some([2; 32]))), (1, &shifted)]),
            Resolution::Recovered(1)
        );
        // Different digest at same location is Changed.
        assert_eq!(
            old.resolve(&root, [(0, &nested(0, 0, Some([2; 32])))]),
            Resolution::Changed
        );
        // Absent location and absent digest is Missing.
        assert_eq!(
            old.resolve(&root, std::iter::empty::<(u32, &OccurrenceLocator)>()),
            Resolution::Missing
        );
        // Multiple compatible candidates at same name without digest is Ambiguous.
        let no_digest = PageLocator {
            root: RootLocator {
                path: "outer.cbz".into(),
                stamp: stamp(100),
            },
            occurrence: nested(0, 0, None),
        };
        assert_eq!(
            no_digest.resolve(&root, [(0, &nested(0, 0, None)), (1, &nested(1, 0, None))]),
            Resolution::Ambiguous
        );
    }

    #[test]
    fn folder_nested_archive_recovers_when_sibling_changes_folder_stamp() {
        let mut root = RootLocator {
            path: "series".into(),
            stamp: stamp(10),
        };
        let archive_stamp = stamp(500);
        let occ = |arch: FileStamp| OccurrenceLocator {
            selector: PageSelector::Nested {
                containers: Arc::from([
                    ContainerStep::File("ch1.cbz".into()),
                    ContainerStep::Member {
                        raw_name: Arc::from(b"inner.zip".as_slice()),
                        duplicate: 0,
                    },
                ]),
                raw_name: Arc::from(b"p1.png".as_slice()),
                duplicate: 0,
            },
            evidence: PageEvidence::NestedMember {
                archive: Some(arch),
                size: Some(12),
                digest: None,
            },
        };
        let saved = PageLocator {
            root: root.clone(),
            occurrence: occ(archive_stamp),
        };
        // Same folder revision -> Exact.
        assert_eq!(
            saved.resolve(&root, [(0, &occ(archive_stamp))]),
            Resolution::Exact(0)
        );
        // Folder stamp changed (sibling added), archive file untouched -> Recovered.
        root.stamp.size += 1;
        assert_eq!(
            saved.resolve(&root, [(0, &occ(archive_stamp))]),
            Resolution::Recovered(0)
        );
        // Archive file modified -> Changed.
        let modified = FileStamp {
            size: 501,
            ..archive_stamp
        };
        assert_eq!(
            saved.resolve(&root, [(0, &occ(modified))]),
            Resolution::Changed
        );
        let decode_member = DecodeMember::Nested(Arc::from([
            DecodeMember::ZipSlot(0),
            DecodeMember::ZipSlot(1),
        ]));
        assert_eq!(decode_member, decode_member.clone());
    }
}
