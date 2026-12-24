//! Playlists in the library: repeated entries, positional navigation, shared
//! decode, page marks and the `.nvpls` files they load from and export to.

use super::common;

use std::{path::PathBuf, sync::Arc};

use common::{absolute, spelled};
use lt_catalog::{
    journal::{Journal, JournalConfig, PlaylistPageRequest},
    library::Timestamp,
    playlist::{Direction, PlaylistFile, PlaylistFileItem},
    resume::{NameMatches, OpenedPages},
    store::{
        BookId, Catalog, DecodeIdentity, EntryId, LocationState, MarkablePages, NewEntry,
        PageChange, PageEntries, PageToggle, PlaylistEntry, PlaylistId, StoreError,
    },
};
use lt_core::locator::{
    ContainerStep, FileId, FileStamp, OccurrenceLocator, PageEvidence, PageLocator, PageSelector,
    Resolution, RootLocator,
};

fn catalog() -> (tempfile::TempDir, Catalog) {
    let directory = tempfile::tempdir().unwrap();
    let catalog = Catalog::open(&directory.path().join("library.sqlite")).unwrap();
    (directory, catalog)
}

/// An open archive book whose pages are `names`, in that order. Repeated
/// names are distinct members with duplicate ordinals.
struct Opened {
    root: RootLocator,
    pages: Vec<(String, OccurrenceLocator)>,
}

impl Opened {
    fn new(path: impl Into<PathBuf>, names: &[&str]) -> Self {
        let pages = names
            .iter()
            .enumerate()
            .map(|(index, &name)| {
                let duplicate = names[..index]
                    .iter()
                    .filter(|&&earlier| earlier == name)
                    .count();
                let occurrence = OccurrenceLocator {
                    selector: PageSelector::Member {
                        raw_name: Arc::from(name.as_bytes()),
                        duplicate: u32::try_from(duplicate).unwrap(),
                    },
                    evidence: PageEvidence::Member {
                        size: Some(100 + u64::try_from(index).unwrap()),
                        digest: None,
                    },
                };
                (name.to_owned(), occurrence)
            })
            .collect();
        Self {
            root: RootLocator {
                path: path.into(),
                stamp: FileStamp {
                    id: Some(FileId { volume: 1, file: 9 }),
                    links: Some(1),
                    size: 4096,
                    modified: None,
                    changed: None,
                },
            },
            pages,
        }
    }

    fn page(&self, index: usize) -> PageLocator {
        PageLocator {
            root: self.root.clone(),
            occurrence: self.pages[index].1.clone(),
        }
    }
}

impl OpenedPages for Opened {
    fn count(&self) -> usize {
        self.pages.len()
    }

    fn resolve(&self, locator: &PageLocator) -> Resolution<usize> {
        locator.resolve(
            &self.root,
            self.pages
                .iter()
                .enumerate()
                .map(|(index, (_, occurrence))| (index, occurrence)),
        )
    }

    fn named(&self, entry_name: &str) -> NameMatches {
        let mut matches = self
            .pages
            .iter()
            .enumerate()
            .filter(|(_, (name, _))| name == entry_name)
            .map(|(index, _)| index);
        match (matches.next(), matches.next()) {
            (None, _) => NameMatches::None,
            (Some(only), None) => NameMatches::One(only),
            (Some(first), Some(_)) => NameMatches::Several { first },
        }
    }
}

impl MarkablePages for Opened {
    fn locator(&self, index: usize) -> PageLocator {
        self.page(index)
    }
}

fn entry(location: lt_catalog::store::LocationId) -> NewEntry {
    NewEntry {
        location,
        name: None,
        unlinked: false,
    }
}

fn texts(entries: &[PlaylistEntry]) -> Vec<String> {
    entries.iter().map(|entry| entry.place.text()).collect()
}

#[test]
fn playlists_are_named_by_their_file_and_refuse_clashes() {
    let (_directory, mut catalog) = catalog();
    let (default, other) = catalog
        .write(|writer| {
            let default = writer.create_playlist("Default.nvpls")?;
            let other = writer.create_playlist("Zeta.NVPLS")?;
            for bad in [
                "",
                ".nvpls",
                " .nvpls",
                "a/b.nvpls",
                r"a\b.nvpls",
                "a.json",
                "é.nvp",
            ] {
                assert!(
                    matches!(
                        writer.create_playlist(bad),
                        Err(StoreError::PlaylistName(_))
                    ),
                    "{bad}"
                );
            }
            assert!(matches!(
                writer.create_playlist("Default.nvpls"),
                Err(StoreError::PlaylistExists(_))
            ));
            Ok((default, other))
        })
        .unwrap();
    catalog
        .write(|writer| {
            writer.rename_playlist(other, "Alpha.nvpls")?;
            writer.rename_playlist(other, "Alpha.nvpls")?;
            assert!(matches!(
                writer.rename_playlist(other, "Default.nvpls"),
                Err(StoreError::PlaylistExists(_))
            ));
            Ok(())
        })
        .unwrap();
    let names: Vec<_> = catalog
        .playlists()
        .unwrap()
        .into_iter()
        .map(|summary| (summary.file_name, summary.entries))
        .collect();
    assert_eq!(
        names,
        [
            ("Alpha.nvpls".to_owned(), 0),
            ("Default.nvpls".to_owned(), 0)
        ]
    );
    assert_eq!(
        catalog.find_playlist("Default.nvpls").unwrap(),
        Some(default)
    );
    catalog
        .write(|writer| writer.delete_playlist(default))
        .unwrap();
    assert_eq!(catalog.find_playlist("Default.nvpls").unwrap(), None);
    for result in [
        catalog.write(|writer| writer.delete_playlist(default)),
        catalog.write(|writer| writer.rename_playlist(default, "New.nvpls")),
        catalog.write(|writer| writer.insert_entries(default, None, &[]).map(drop)),
    ] {
        assert!(
            matches!(result, Err(StoreError::UnknownPlaylist(_))),
            "{result:?}"
        );
    }
    assert!(matches!(
        catalog.playlist_entries(default),
        Err(StoreError::UnknownPlaylist(_))
    ));
}

#[test]
fn a_repeated_entry_has_its_own_neighbours_and_shares_its_decode() {
    let (_directory, mut catalog) = catalog();
    let (playlist, entries) = catalog
        .write(|writer| {
            let playlist = writer.create_playlist("Default.nvpls")?;
            let a = writer.neeview_location(r"D:\a.zip\001.jpg", None)?;
            let b = writer.neeview_location(r"D:\a.zip\002.jpg", None)?;
            let c = writer.neeview_location(r"D:\a.zip\003.jpg", None)?;
            let first = writer.insert_entries(playlist, None, &[entry(a), entry(b), entry(a)])?;
            let middle = writer.insert_entries(playlist, Some(1), &[entry(c)])?;
            Ok((playlist, [first, middle].concat()))
        })
        .unwrap();
    let listed = catalog.playlist_entries(playlist).unwrap();
    assert_eq!(
        texts(&listed),
        [
            r"D:\a.zip\001.jpg",
            r"D:\a.zip\003.jpg",
            r"D:\a.zip\002.jpg",
            r"D:\a.zip\001.jpg"
        ]
    );
    assert_eq!(
        listed
            .iter()
            .map(|entry| entry.position)
            .collect::<Vec<_>>(),
        [0, 1, 2, 3]
    );
    let (first, repeat) = (entries[0], entries[2]);
    assert_eq!(listed[0].id, first);
    assert_eq!(listed[3].id, repeat);
    assert_eq!(listed[0].decode_identity(), listed[3].decode_identity());
    assert_ne!(listed[0].decode_identity(), listed[1].decode_identity());

    let next = |entry| {
        catalog
            .playlist_neighbour(entry, Direction::Forward)
            .unwrap()
            .map(|found| found.id)
    };
    let previous = |entry| {
        catalog
            .playlist_neighbour(entry, Direction::Backward)
            .unwrap()
            .map(|found| found.id)
    };
    assert_eq!(next(first), Some(entries[3]));
    assert_eq!(
        next(repeat),
        None,
        "the repeat moves on from where it stands"
    );
    assert_eq!(previous(repeat), Some(entries[1]));
    assert_eq!(previous(first), None);

    catalog
        .write(|writer| {
            writer.remove_entry(first)?;
            writer.move_entry(repeat, 0)
        })
        .unwrap();
    let listed = catalog.playlist_entries(playlist).unwrap();
    assert_eq!(
        texts(&listed),
        [
            r"D:\a.zip\001.jpg",
            r"D:\a.zip\003.jpg",
            r"D:\a.zip\002.jpg"
        ],
        "removing one repeat keeps the other"
    );
    assert_eq!(listed[0].id, repeat);
    assert_eq!(catalog.playlists().unwrap()[0].entries, 3);
    for result in [
        catalog.write(|writer| writer.remove_entry(first)),
        catalog.write(|writer| writer.move_entry(first, 0)),
        catalog.write(|writer| writer.set_entry_unlinked(first, true)),
        catalog.write(|writer| writer.rename_entry(first, None)),
        catalog.write(|writer| writer.clear_page_mark(first)),
    ] {
        assert!(
            matches!(result, Err(StoreError::UnknownEntry(_))),
            "{result:?}"
        );
    }
    assert!(matches!(
        catalog.playlist_neighbour(first, Direction::Forward),
        Err(StoreError::UnknownEntry(_))
    ));
    assert_eq!(catalog.playlist_entry(first).unwrap(), None);
}

#[test]
fn entry_names_follow_neeviews_rules_and_unlinked_marks_stick() {
    let (_directory, mut catalog) = catalog();
    let entry_id = catalog
        .write(|writer| {
            let playlist = writer.create_playlist("Default.nvpls")?;
            let page = writer.neeview_location(r"D:\a.zip\001.jpg", None)?;
            let [id] = writer.insert_entries(playlist, None, &[entry(page)])?[..] else {
                panic!("one entry");
            };
            writer.rename_entry(id, Some("  Cover  "))?;
            writer.set_entry_unlinked(id, true)?;
            Ok(id)
        })
        .unwrap();
    let read = |catalog: &Catalog| catalog.playlist_entry(entry_id).unwrap().unwrap();
    assert_eq!(read(&catalog).name.as_deref(), Some("Cover"));
    assert!(read(&catalog).unlinked);
    for cleared in [Some("001.jpg"), Some("   "), None] {
        catalog
            .write(|writer| writer.rename_entry(entry_id, cleared))
            .unwrap();
        assert_eq!(read(&catalog).name, None, "{cleared:?}");
    }
}

#[test]
fn toggling_a_page_pins_an_entry_and_toggling_again_removes_the_first() {
    let (_directory, mut catalog) = catalog();
    let book = Opened::new(
        absolute("/books/vol 1.cbz"),
        &["001.png", "002.png", "001.png"],
    );
    let (playlist, book_id) = catalog
        .write(|writer| {
            let playlist = writer.create_playlist("Default.nvpls")?;
            let book_id = writer.native_book(&book.root.path)?;
            Ok((playlist, book_id))
        })
        .unwrap();
    let toggle = |catalog: &mut Catalog, index: usize| {
        catalog
            .write(|writer| writer.toggle_page(playlist, book_id, &book.page(index), Timestamp(7)))
            .unwrap()
    };
    assert!(toggle(&mut catalog, 0));
    assert!(toggle(&mut catalog, 2), "a repeated name is another page");
    let listed = catalog.playlist_entries(playlist).unwrap();
    assert_eq!(listed.len(), 2);
    assert_eq!(listed[0].place.text(), spelled("/books/vol 1.cbz/001.png"));
    assert_eq!(
        listed[0].place.id, listed[1].place.id,
        "both pages show one place"
    );
    assert_ne!(listed[0].decode_identity(), listed[1].decode_identity());
    assert_eq!(
        listed[0].decode_identity(),
        DecodeIdentity::Page {
            book: book_id,
            selector: book.page(0).occurrence.selector,
        }
    );
    let mark = listed[0].mark.as_ref().unwrap();
    assert_eq!((mark.book, mark.marked_at), (book_id, Timestamp(7)));
    assert!(matches!(
        listed[0].place.state,
        LocationState::Native { evidence: None, .. }
    ));

    // A repeat pinned to page 0 by hand, then the toggle removes the first.
    let repeat = catalog
        .write(|writer| {
            let ids = writer.insert_entries(playlist, None, &[entry(listed[0].place.id)])?;
            writer.set_page_mark(ids[0], book_id, &book.page(0), Timestamp(8))?;
            Ok(ids[0])
        })
        .unwrap();
    assert!(toggle(&mut catalog, 0), "the repeat keeps the page marked");
    let listed = catalog.playlist_entries(playlist).unwrap();
    assert_eq!(
        listed.iter().map(|entry| entry.id).collect::<Vec<_>>()[1],
        repeat
    );
    assert!(!toggle(&mut catalog, 0));
    assert_eq!(catalog.playlist_entries(playlist).unwrap().len(), 1);

    let loose = PageLocator {
        root: book.root.clone(),
        occurrence: OccurrenceLocator {
            selector: PageSelector::Loose,
            evidence: PageEvidence::File(book.root.stamp),
        },
    };
    let folder = PageLocator {
        root: RootLocator {
            path: absolute("/books/folder"),
            stamp: book.root.stamp,
        },
        occurrence: OccurrenceLocator {
            selector: PageSelector::File("sub/003.png".into()),
            evidence: PageEvidence::File(book.root.stamp),
        },
    };
    catalog
        .write(|writer| {
            writer.toggle_page(playlist, book_id, &loose, Timestamp(9))?;
            writer.toggle_page(playlist, book_id, &folder, Timestamp(9))
        })
        .unwrap();
    assert_eq!(
        texts(&catalog.playlist_entries(playlist).unwrap())[1..],
        [
            spelled("/books/vol 1.cbz"),
            spelled("/books/folder/sub/003.png")
        ]
    );
}

#[test]
fn page_marks_need_a_known_entry_and_book_and_can_be_cleared() {
    let (_directory, mut catalog) = catalog();
    let book = Opened::new(absolute("/books/a.cbz"), &["001.png"]);
    let (entry_id, book_id) = catalog
        .write(|writer| {
            let playlist = writer.create_playlist("Default.nvpls")?;
            let place = writer.native_location(&absolute("/books/a.cbz/001.png"))?;
            let ids = writer.insert_entries(playlist, None, &[entry(place)])?;
            let book_id = writer.native_book(&book.root.path)?;
            writer.set_page_mark(ids[0], book_id, &book.page(0), Timestamp(1))?;
            Ok((ids[0], book_id))
        })
        .unwrap();
    assert!(
        catalog
            .playlist_entry(entry_id)
            .unwrap()
            .unwrap()
            .mark
            .is_some()
    );
    catalog
        .write(|writer| writer.clear_page_mark(entry_id))
        .unwrap();
    assert!(
        catalog
            .playlist_entry(entry_id)
            .unwrap()
            .unwrap()
            .mark
            .is_none()
    );
    let unknown = scratch_book(3);
    assert!(matches!(
        catalog.write(|writer| writer.set_page_mark(
            entry_id,
            unknown,
            &book.page(0),
            Timestamp(2)
        )),
        Err(StoreError::UnknownBook(_))
    ));
    let playlist: PlaylistId = catalog.playlists().unwrap()[0].id;
    let unknown_location = scratch_location(4);
    assert!(matches!(
        catalog.write(|writer| writer
            .insert_entries(playlist, None, &[entry(unknown_location)])
            .map(drop)),
        Err(StoreError::UnknownLocation(_))
    ));
    assert_eq!(catalog.playlist_entries(playlist).unwrap()[0].id, entry_id);
    assert!(catalog.book(book_id).unwrap().is_some());
}

/// A book ID that a fresh catalog has no row for.
fn scratch_book(rows: usize) -> BookId {
    let (_directory, mut scratch) = catalog();
    scratch
        .write(|writer| {
            let mut last = None;
            for index in 0..rows {
                last = Some(writer.native_book(&absolute(&format!("/scratch/{index}")))?);
            }
            Ok(last.unwrap())
        })
        .unwrap()
}

/// A location ID that a fresh catalog has no row for.
fn scratch_location(rows: usize) -> lt_catalog::store::LocationId {
    let (_directory, mut scratch) = catalog();
    scratch
        .write(|writer| {
            let mut last = None;
            for index in 0..rows {
                last = Some(writer.native_location(&absolute(&format!("/scratch/{index}")))?);
            }
            Ok(last.unwrap())
        })
        .unwrap()
}

#[test]
fn a_playlist_file_loads_and_exports_with_its_repeats_names_and_missing_marks() {
    let (_directory, mut catalog) = catalog();
    let file = PlaylistFile::new(vec![
        PlaylistFileItem {
            path: r"D:\Manga\Vol 02.zip\012.jpg".into(),
            name: None,
            invalid: false,
        },
        PlaylistFileItem {
            path: "/srv/books/b.cbz".into(),
            name: Some("native".into()),
            invalid: false,
        },
        PlaylistFileItem {
            path: r"d:\Manga\Vol 02.zip\012.jpg".into(),
            name: Some("012.jpg".into()),
            invalid: true,
        },
    ]);
    let playlist = catalog
        .write(|writer| writer.load_playlist("Default.nvpls", &file))
        .unwrap();
    let listed = catalog.playlist_entries(playlist).unwrap();
    assert_eq!(listed[0].place.id, listed[2].place.id, "one key, one place");
    assert_eq!(
        listed[0].place.state,
        if cfg!(windows) {
            LocationState::MappedHint(r"D:\Manga\Vol 02.zip\012.jpg".into())
        } else {
            LocationState::Unresolved
        },
        "where the path is absolute it is also the hint"
    );
    assert_eq!(
        listed[1].place.key.is_none(),
        cfg!(unix),
        "a rooted path is native only where it is absolute"
    );
    assert_eq!(
        listed[2].name, None,
        "a name that is the file name is the one shown anyway"
    );
    let exported = catalog.export_playlist(playlist).unwrap();
    assert_eq!(
        exported.items[2].path, r"D:\Manga\Vol 02.zip\012.jpg",
        "the first spelling of a key is the one exported"
    );
    assert_eq!(
        exported.items[0].name.as_deref(),
        Some("012.jpg"),
        "every item is named, as NeeView's save names it"
    );
    assert_eq!(exported.items[1], file.items[1]);
    assert!(exported.items[2].invalid);

    let shorter = PlaylistFile::new(file.items[1..2].to_vec());
    let reloaded = catalog
        .write(|writer| writer.load_playlist("Default.nvpls", &shorter))
        .unwrap();
    assert_eq!(reloaded, playlist);
    assert_eq!(catalog.export_playlist(playlist).unwrap(), shorter);
    let parsed =
        PlaylistFile::parse(&catalog.export_playlist(playlist).unwrap().to_bytes()).unwrap();
    assert_eq!(parsed, shorter);
}

#[cfg(unix)]
#[test]
fn a_native_path_without_a_unicode_spelling_cannot_be_exported() {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt as _, path::Path};

    let (_directory, mut catalog) = catalog();
    let playlist = catalog
        .write(|writer| {
            let playlist = writer.create_playlist("Default.nvpls")?;
            let place = writer.native_location(Path::new(OsStr::from_bytes(b"/books/\xff.cbz")))?;
            writer.insert_entries(playlist, None, &[entry(place)])?;
            Ok(playlist)
        })
        .unwrap();
    assert!(matches!(
        catalog.export_playlist(playlist),
        Err(StoreError::NotUnicode(_))
    ));
}

#[test]
fn imported_entries_are_pinned_when_one_page_has_their_name_and_draw_slider_marks() {
    let (_directory, mut catalog) = catalog();
    let book = Opened::new(
        absolute("/mnt/d/Manga/Vol 02.zip"),
        &["011.jpg", "012.jpg", "sub\\013.jpg", "dup.jpg", "dup.jpg"],
    );
    let (below, elsewhere) = (
        spelled("/mnt/d/Manga/Vol 02.zip/sub/013.jpg"),
        spelled("/elsewhere/011.jpg"),
    );
    let file = PlaylistFile::new(
        [
            r"D:\Manga\Vol 02.zip\012.jpg",
            r"D:\Manga\Vol 02.zip\012.jpg",
            r"D:\Manga\Vol 02.zip\dup.jpg",
            r"D:\Manga\Vol 02.zip\missing.jpg",
            r"D:\Manga\Vol 03.zip\001.jpg",
            r"D:\Manga\Vol 02.zip",
            &below,
            &elsewhere,
        ]
        .map(|path| PlaylistFileItem {
            path: path.into(),
            name: None,
            invalid: false,
        })
        .to_vec(),
    );
    let (playlist, book_id) = catalog
        .write(|writer| {
            let book_id = writer.neeview_book(r"D:\Manga\Vol 02.zip", None)?;
            writer.relink(book_id, &book.root.path)?;
            let playlist = writer.load_playlist("Default.nvpls", &file)?;
            Ok((playlist, book_id))
        })
        .unwrap();
    let pinned = catalog
        .write(|writer| writer.resolve_page_marks(playlist, book_id, &book, Timestamp(5)))
        .unwrap();
    assert_eq!(pinned, 3, "both repeats of 012 and the native sub/013");
    let marks = catalog.slider_marks(playlist, book_id, &book).unwrap();
    assert_eq!(marks.pages(), [1, 2]);
    assert_eq!(
        catalog
            .write(|writer| writer.resolve_page_marks(playlist, book_id, &book, Timestamp(6)))
            .unwrap(),
        0,
        "pinned entries stay as they are"
    );

    // The reader shows the pages in another order: marks follow the pages.
    let mut resorted = Opened::new(absolute("/mnt/d/Manga/Vol 02.zip"), &[]);
    resorted.pages = [4, 3, 2, 1, 0]
        .map(|index| book.pages[index].clone())
        .to_vec();
    assert_eq!(
        catalog
            .slider_marks(playlist, book_id, &resorted)
            .unwrap()
            .pages(),
        [2, 3]
    );
    let other = Opened::new(absolute("/mnt/d/Manga/Other.zip"), &["012.jpg"]);
    assert!(
        catalog
            .slider_marks(playlist, book_id, &other)
            .unwrap()
            .pages()
            .is_empty()
    );
    let unbound = scratch_book(2);
    assert!(matches!(
        catalog.write(|writer| writer.resolve_page_marks(playlist, unbound, &book, Timestamp(5))),
        Err(StoreError::UnknownBook(_))
    ));

    // A book with no path pins nothing by path and nothing by a foreign key.
    let unresolved = catalog
        .write(|writer| writer.neeview_book(r"E:\Other.zip", None))
        .unwrap();
    assert_eq!(
        catalog
            .write(|writer| writer.resolve_page_marks(playlist, unresolved, &book, Timestamp(5)))
            .unwrap(),
        0
    );
}

#[test]
fn a_relink_that_merges_books_carries_their_page_marks_and_places() {
    let (directory, mut catalog) = catalog();
    let path = directory.path().join("a.cbz");
    let book = Opened::new(&path, &["001.png", "002.png"]);
    let (playlist, survivor) = catalog
        .write(|writer| {
            let playlist = writer.create_playlist("Default.nvpls")?;
            let native = writer.native_book(&path)?;
            let imported = writer.neeview_book(r"D:\a.cbz", None)?;
            writer.toggle_page(playlist, imported, &book.page(1), Timestamp(1))?;
            writer.add_bookmark(None, imported, None, Timestamp(2))?;
            let folder = writer.add_bookmark_folder(None, "Kept", None)?;
            writer.add_bookmark(Some(folder), native, None, Timestamp(3))?;
            assert_eq!(writer.relink(imported, &path)?, native);
            Ok((playlist, native))
        })
        .unwrap();
    assert_eq!(
        catalog
            .slider_marks(playlist, survivor, &book)
            .unwrap()
            .pages(),
        [1]
    );
    assert_eq!(catalog.bookmark_places(survivor).unwrap().len(), 2);
    assert_eq!(catalog.bookmarks().unwrap()[0].created_at, Timestamp(2));
    let _: EntryId = catalog.playlist_entries(playlist).unwrap()[0].id;
}

#[test]
fn an_entry_whose_place_lost_its_key_and_path_is_reported_on_export() {
    let (directory, mut catalog) = catalog();
    let (playlist, place) = catalog
        .write(|writer| {
            let playlist = writer.create_playlist("Default.nvpls")?;
            let place = writer.neeview_location(r"D:.zip.jpg", None)?;
            writer.insert_entries(playlist, None, &[entry(place)])?;
            Ok((playlist, place))
        })
        .unwrap();
    assert!(playlist.get() > 0);
    let entry_id = catalog.playlist_entries(playlist).unwrap()[0].id;
    assert!(entry_id.get() > 0);
    let raw = rusqlite::Connection::open(directory.path().join("library.sqlite")).unwrap();
    raw.execute_batch(&format!(
        "PRAGMA ignore_check_constraints = ON;
         UPDATE location SET key = NULL, spelling = NULL WHERE id = {};",
        place.get()
    ))
    .unwrap();
    assert!(matches!(
        catalog.export_playlist(playlist),
        Err(StoreError::Corrupt {
            table: "location",
            ..
        })
    ));
}

#[test]
fn a_member_name_only_ever_names_a_place_inside_its_book() {
    let (_directory, mut catalog) = catalog();
    let book = Opened::new(
        absolute("/books/a.cbz"),
        &[
            "/etc/passwd",
            r".\x//y.png",
            "../up.png",
            r"..\up.png",
            "a/../b.png",
            "",
            "./",
        ],
    );
    let (playlist, book_id) = catalog
        .write(|writer| {
            Ok((
                writer.create_playlist("Default.nvpls")?,
                writer.native_book(&book.root.path)?,
            ))
        })
        .unwrap();
    catalog
        .write(|writer| {
            writer.toggle_page(playlist, book_id, &book.page(0), Timestamp(1))?;
            writer.toggle_page(playlist, book_id, &book.page(1), Timestamp(1))
        })
        .unwrap();
    assert_eq!(
        texts(&catalog.playlist_entries(playlist).unwrap()),
        [
            spelled("/books/a.cbz/etc/passwd"),
            spelled("/books/a.cbz/x/y.png")
        ]
    );
    for index in 2..book.pages.len() {
        let refused = catalog
            .write(|writer| writer.toggle_page(playlist, book_id, &book.page(index), Timestamp(2)));
        assert!(
            matches!(refused, Err(StoreError::PageName(_))),
            "{index}: {refused:?}"
        );
    }
    let folder = PageLocator {
        root: book.root.clone(),
        occurrence: OccurrenceLocator {
            selector: PageSelector::File("../up.png".into()),
            evidence: PageEvidence::File(book.root.stamp),
        },
    };
    assert!(matches!(
        catalog.write(|writer| writer.toggle_page(playlist, book_id, &folder, Timestamp(2))),
        Err(StoreError::PageName(_))
    ));
    assert_eq!(catalog.playlist_entries(playlist).unwrap().len(), 2);
}

#[test]
fn nested_page_marks_preserve_each_container_and_stay_inside_the_book() {
    let (_directory, mut catalog) = catalog();
    let book = Opened::new(absolute("/books/series"), &["page.png"]);
    let (playlist, book_id) = catalog
        .write(|writer| {
            Ok((
                writer.create_playlist("Default.nvpls")?,
                writer.native_book(&book.root.path)?,
            ))
        })
        .unwrap();
    let page = |chapter: &str| PageLocator {
        root: book.root.clone(),
        occurrence: OccurrenceLocator {
            selector: PageSelector::Nested {
                containers: Arc::from([
                    ContainerStep::File("volume/one.cbz".into()),
                    ContainerStep::Member {
                        raw_name: Arc::from(chapter.as_bytes()),
                        duplicate: 0,
                    },
                ]),
                raw_name: Arc::from(&b"page.png"[..]),
                duplicate: 0,
            },
            evidence: PageEvidence::NestedMember {
                archive: Some(book.root.stamp),
                size: Some(100),
                digest: None,
            },
        },
    };
    let locator = page(r"parts\chapter.cbz");
    assert!(
        catalog
            .write(|writer| writer.toggle_page(playlist, book_id, &locator, Timestamp(1)))
            .unwrap()
    );
    for invalid in ["../chapter.cbz", ""] {
        assert!(matches!(
            catalog.write(|writer| writer.toggle_page(
                playlist,
                book_id,
                &page(invalid),
                Timestamp(2)
            )),
            Err(StoreError::PageName(_))
        ));
    }
    let entries = catalog.playlist_entries(playlist).unwrap();
    assert_eq!(
        texts(&entries),
        [spelled(
            "/books/series/volume/one.cbz/parts/chapter.cbz/page.png"
        )]
    );
    assert_eq!(entries[0].mark.as_ref().unwrap().locator, locator);
}

#[test]
fn a_refused_write_leaves_nothing_behind_even_when_the_caller_carries_on() {
    let (_directory, mut catalog) = catalog();
    let book = Opened::new(absolute("/books/a.cbz"), &["001.png"]);
    let unknown_location = scratch_location(4);
    let unknown_book = scratch_book(3);
    let playlist = catalog
        .write(|writer| {
            let playlist = writer.create_playlist("Default.nvpls")?;
            let place = writer.native_location(&absolute("/books/a.cbz/001.png"))?;
            let appended =
                writer.insert_entries(playlist, None, &[entry(place), entry(unknown_location)]);
            assert!(matches!(appended, Err(StoreError::UnknownLocation(_))));
            let toggled = writer.toggle_page(playlist, unknown_book, &book.page(0), Timestamp(1));
            assert!(matches!(toggled, Err(StoreError::UnknownBook(_))));
            Ok(playlist)
        })
        .unwrap();
    assert!(catalog.playlist_entries(playlist).unwrap().is_empty());
}

#[test]
fn a_book_at_a_drive_root_pins_the_entries_below_it_by_key() {
    let (_directory, mut catalog) = catalog();
    let book = Opened::new(absolute("/mnt/d"), &["001.jpg", "002.jpg"]);
    let file = PlaylistFile::new(
        [r"D:\002.jpg", r"E:\001.jpg", r"D:\"]
            .map(|path| PlaylistFileItem {
                path: path.into(),
                name: None,
                invalid: false,
            })
            .to_vec(),
    );
    let (playlist, book_id) = catalog
        .write(|writer| {
            let book_id = writer.neeview_book(r"D:\", None)?;
            Ok((writer.load_playlist("Default.nvpls", &file)?, book_id))
        })
        .unwrap();
    let pinned = catalog
        .write(|writer| writer.resolve_page_marks(playlist, book_id, &book, Timestamp(5)))
        .unwrap();
    assert_eq!(pinned, 1);
    assert_eq!(
        catalog
            .slider_marks(playlist, book_id, &book)
            .unwrap()
            .pages(),
        [1]
    );
}

#[test]
fn drive_and_share_paths_load_as_the_keys_an_import_matches_on_every_platform() {
    use lt_catalog::library::{
        Located, PlaylistItem, RecordKind, Records, Resolution as Mapping, SourceFingerprint,
    };

    let (_directory, mut catalog) = catalog();
    let spellings = [r"C:\a.zip", r"\\server\share\b.zip"];
    let file = PlaylistFile::new(
        spellings
            .map(|path| PlaylistFileItem {
                path: path.into(),
                name: None,
                invalid: false,
            })
            .to_vec(),
    );
    let playlist = catalog
        .write(|writer| writer.load_playlist("Default.nvpls", &file))
        .unwrap();
    let listed = catalog.playlist_entries(playlist).unwrap();
    for (entry, spelling) in listed.iter().zip(spellings) {
        let expected = if cfg!(windows) {
            LocationState::MappedHint(spelling.into())
        } else {
            LocationState::Unresolved
        };
        assert_eq!(
            entry.place.state, expected,
            "where the path is absolute it is also the hint"
        );
    }

    let mut records = Records::default();
    let mut items = Vec::new();
    for (entry, spelling) in listed.iter().zip(spellings) {
        let key = entry.place.key.clone().expect("a NeeView path is keyed");
        records.locations.insert(
            key.clone(),
            Located {
                original: spelling.to_owned(),
                resolution: Mapping::Unresolved,
            },
        );
        items.push(PlaylistItem {
            target: key,
            name: None,
            unlinked: false,
        });
    }
    records.playlists.insert("Default.nvpls".into(), items);
    let report = catalog
        .import(&SourceFingerprint("s1".into()), &records, Timestamp(1))
        .unwrap()
        .report;
    let tally = &report.tallies[&RecordKind::PlaylistItem];
    assert_eq!((tally.unchanged, tally.inserted), (2, 0));
    assert_eq!(catalog.playlist_entries(playlist).unwrap().len(), 2);
}

#[cfg(windows)]
#[test]
fn a_windows_playlist_entry_pins_to_a_native_book_by_its_path() {
    let (directory, mut catalog) = catalog();
    let path = directory.path().join("a.zip");
    let book = Opened::new(&path, &["001.jpg", "002.jpg"]);
    let page = path.join("002.jpg");
    let file = PlaylistFile::new(vec![PlaylistFileItem {
        path: page.to_str().unwrap().into(),
        name: None,
        invalid: false,
    }]);
    let (playlist, book_id) = catalog
        .write(|writer| {
            let book_id = writer.native_book(&path)?;
            Ok((writer.load_playlist("Default.nvpls", &file)?, book_id))
        })
        .unwrap();
    let listed = catalog.playlist_entries(playlist).unwrap();
    assert!(listed[0].place.key.is_some());
    assert_eq!(listed[0].place.native_path(), Some(page.as_path()));
    assert_eq!(
        catalog
            .write(|writer| writer.resolve_page_marks(playlist, book_id, &book, Timestamp(1)))
            .unwrap(),
        1
    );
    assert_eq!(
        catalog
            .slider_marks(playlist, book_id, &book)
            .unwrap()
            .pages(),
        [1]
    );
}

#[cfg(windows)]
#[test]
fn loading_a_playlist_keeps_the_hint_an_import_mapped() {
    let (directory, mut catalog) = catalog();
    let spelling = r"D:\Manga\Vol 02.zip\012.jpg";
    let mapped = directory.path().join(r"E\Manga\Vol 02.zip\012.jpg");
    let file = PlaylistFile::new(vec![PlaylistFileItem {
        path: spelling.into(),
        name: None,
        invalid: false,
    }]);
    let playlist = catalog
        .write(|writer| {
            writer.neeview_location(spelling, Some(&mapped))?;
            writer.load_playlist("Default.nvpls", &file)
        })
        .unwrap();
    assert_eq!(
        catalog.playlist_entries(playlist).unwrap()[0].place.state,
        LocationState::MappedHint(mapped)
    );
}

#[test]
fn a_page_change_acts_on_the_entries_the_reader_drew_there() {
    let (_directory, mut catalog) = catalog();
    let book = Opened::new(absolute("/books/moved.cbz"), &["001.png", "002.png"]);
    let (playlist, other, book_id) = catalog
        .write(|writer| {
            Ok((
                writer.create_playlist("Default.nvpls")?,
                writer.create_playlist("Other.nvpls")?,
                writer.native_book(&book.root.path)?,
            ))
        })
        .unwrap();
    let change = |catalog: &mut Catalog, index: usize, placed: PageEntries, change: PageChange| {
        catalog
            .write(|writer| {
                writer.change_page(
                    playlist,
                    book_id,
                    &book.page(index),
                    &placed,
                    change,
                    Timestamp(3),
                )
            })
            .unwrap()
    };
    let here = |here: &[EntryId]| PageEntries {
        here: here.to_vec(),
        elsewhere: Vec::new(),
    };
    let pin = |catalog: &mut Catalog, name: &str, page: usize| {
        catalog
            .write(|writer| {
                let mut locator = book.page(page);
                locator.occurrence.selector = PageSelector::Member {
                    raw_name: Arc::from(name.as_bytes()),
                    duplicate: 0,
                };
                let place =
                    writer.native_location(&absolute(&format!("/books/moved.cbz/{name}")))?;
                let ids = writer.insert_entries(playlist, None, &[entry(place)])?;
                writer.set_page_mark(ids[0], book_id, &locator, Timestamp(1))?;
                Ok(ids[0])
            })
            .unwrap()
    };

    // An entry pinned under the page's old name, which the reader followed
    // to page 1 by its evidence, is the page's entry: toggling removes it
    // instead of adding a second one.
    let moved = pin(&mut catalog, "old name.png", 1);
    assert_eq!(
        change(&mut catalog, 1, here(&[moved]), PageChange::Toggle),
        PageToggle {
            removed: Some(moved),
            entries: Vec::new(),
        }
    );
    assert!(catalog.playlist_entries(playlist).unwrap().is_empty());

    // On adds once and then keeps the page as it is; Off removes the first
    // of two entries and the page stays marked by the second.
    let added = change(&mut catalog, 0, here(&[]), PageChange::On);
    let [first] = added.entries[..] else {
        panic!("On adds an absent page: {added:?}");
    };
    assert_eq!(added.removed, None);
    assert_eq!(
        change(&mut catalog, 0, here(&[first]), PageChange::On),
        PageToggle {
            removed: None,
            entries: vec![first],
        }
    );
    let second = change(&mut catalog, 0, here(&[]), PageChange::Toggle);
    assert_eq!(
        second.removed,
        Some(first),
        "an entry pinned to the page that the reader placed nowhere else is the page's"
    );
    let again = change(&mut catalog, 0, here(&[]), PageChange::Toggle).entries[0];
    let place = catalog.playlist_entry(again).unwrap().unwrap().place.id;
    let repeat = catalog
        .write(|writer| {
            let ids = writer.insert_entries(playlist, None, &[entry(place)])?;
            writer.set_page_mark(ids[0], book_id, &book.page(0), Timestamp(4))?;
            Ok(ids[0])
        })
        .unwrap();
    assert_eq!(
        change(&mut catalog, 0, here(&[repeat, again]), PageChange::Off),
        PageToggle {
            removed: Some(again),
            entries: vec![repeat],
        },
        "the first entry by position goes, whatever order the reader lists"
    );
    assert_eq!(
        change(&mut catalog, 1, here(&[]), PageChange::Off),
        PageToggle {
            removed: None,
            entries: Vec::new(),
        }
    );

    // An entry of another playlist is never this playlist's to remove.
    let foreign = catalog
        .write(|writer| {
            let ids = writer.insert_entries(other, None, &[entry(place)])?;
            Ok(ids[0])
        })
        .unwrap();
    let toggled = change(&mut catalog, 1, here(&[foreign]), PageChange::Toggle);
    assert!(toggled.removed.is_none() && toggled.marked());
    assert_eq!(catalog.playlist_entries(other).unwrap().len(), 1);
}

#[test]
fn an_entry_the_reader_placed_elsewhere_is_not_the_page_its_old_name_now_names() {
    let (_directory, mut catalog) = catalog();
    let book = Opened::new(absolute("/books/renumbered"), &["006.png", "007.png"]);
    let (playlist, book_id) = catalog
        .write(|writer| {
            Ok((
                writer.create_playlist("Default.nvpls")?,
                writer.native_book(&book.root.path)?,
            ))
        })
        .unwrap();
    // Pinned to `006.png`, which was renamed `007.png` while another file
    // took its name. The reader follows the entry to `007.png`.
    let followed = catalog
        .write(|writer| {
            let place = writer.native_location(&absolute("/books/renumbered/006.png"))?;
            let ids = writer.insert_entries(playlist, None, &[entry(place)])?;
            writer.set_page_mark(ids[0], book_id, &book.page(0), Timestamp(1))?;
            Ok(ids[0])
        })
        .unwrap();
    let toggled = catalog
        .write(|writer| {
            writer.change_page(
                playlist,
                book_id,
                &book.page(0),
                &PageEntries {
                    here: Vec::new(),
                    elsewhere: vec![followed],
                },
                PageChange::Toggle,
                Timestamp(2),
            )
        })
        .unwrap();
    assert_eq!(toggled.removed, None, "the followed entry stays");
    assert!(toggled.marked() && !toggled.entries.contains(&followed));
    let entries = catalog.playlist_entries(playlist).unwrap();
    assert_eq!(
        entries.iter().map(|entry| entry.id).collect::<Vec<_>>(),
        [followed, toggled.entries[0]]
    );
}

#[test]
fn the_journal_changes_a_page_of_a_playlist_it_creates_on_first_use() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("library.sqlite");
    let journal = Journal::start(Catalog::open(&path).unwrap(), JournalConfig::default());
    let handle = journal.handle();
    let book = Opened::new(absolute("/books/journal.cbz"), &["001.png"]);
    let request = |here: Vec<EntryId>| PlaylistPageRequest {
        playlist: "Default.nvpls".to_owned(),
        locator: book.page(0),
        placed: PageEntries {
            here,
            elsewhere: Vec::new(),
        },
        change: PageChange::Toggle,
    };
    let added = handle.playlist_page(request(Vec::new())).unwrap();
    let [entry] = added.entries[..] else {
        panic!("the page is added: {added:?}");
    };
    let catalog = Catalog::open_read_only(&path).unwrap();
    let playlist = catalog.find_playlist("Default.nvpls").unwrap().unwrap();
    let book_id = catalog.find_native(&book.root.path).unwrap().unwrap();
    let listed = catalog.playlist_entries(playlist).unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].mark.as_ref().unwrap().book, book_id);
    assert_eq!(
        catalog.page_marks(playlist, book_id).unwrap(),
        [(entry, book.page(0))]
    );

    let removed = handle.playlist_page(request(vec![entry])).unwrap();
    assert_eq!((removed.removed, removed.marked()), (Some(entry), false));
    assert!(catalog.playlist_entries(playlist).unwrap().is_empty());

    let refused = handle.playlist_page(PlaylistPageRequest {
        playlist: "no extension".to_owned(),
        ..request(Vec::new())
    });
    assert!(refused.is_err(), "{refused:?}");
    journal.close().unwrap();
}
