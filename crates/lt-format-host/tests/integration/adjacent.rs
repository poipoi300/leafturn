//! The collection of books beside an open book: which entries count, the
//! order they are in, and what each boundary and failure looks like.

use std::{
    fs,
    path::{Path, PathBuf},
};

use lt_format_host::{
    adjacent::{AdjacentBooks, AdjacentError, AdjacentLimits, BookKind},
    book::FolderOptions,
};
use tempfile::TempDir;

fn is_archive(path: &Path) -> bool {
    path.extension()
        .is_some_and(|extension| extension == "cbz" || extension == "zip")
}

fn is_page(path: &Path) -> bool {
    path.extension().is_some_and(|extension| extension == "png")
}

fn scan(active: &Path) -> Result<AdjacentBooks, AdjacentError> {
    scan_within(active, AdjacentLimits::default())
}

fn scan_within(active: &Path, limits: AdjacentLimits) -> Result<AdjacentBooks, AdjacentError> {
    AdjacentBooks::scan(
        active,
        &FolderOptions::default().exclusions,
        limits,
        is_archive,
        is_page,
    )
}

/// A parent directory holding the named folders (a trailing `/`) and files.
fn library(names: &[&str]) -> TempDir {
    let directory = tempfile::tempdir().unwrap();
    for name in names {
        let path = directory.path().join(name);
        if name.ends_with('/') {
            fs::create_dir(&path).unwrap();
        } else {
            fs::write(&path, b"x").unwrap();
        }
    }
    directory
}

fn names(books: &AdjacentBooks) -> Vec<String> {
    books
        .books()
        .iter()
        .map(|book| book.name().to_string_lossy().into_owned())
        .collect()
}

fn file_name(path: Option<PathBuf>) -> Option<String> {
    path.map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
}

#[test]
fn adjacent_book_navigation_is_ordered_bounded_and_uses_supported_books() {
    // Mixed folders and archives, natural numbering, duplicate display labels
    // (a folder and an archive of one name, and numbers that tie by value) and
    // everything that is not a supported book.
    let parent = library(&[
        "Vol 10.cbz",
        "Vol 2/",
        "Vol 1/",
        "Vol 1.cbz",
        "Vol 01/",
        "Vol 001.zip",
        "Vol 11/",
        "Vol 3.zip",
        "__MACOSX/",
        ".DS_Store",
        "notes.txt",
        "cover.png",
        "Vol 4.rar",
    ]);
    // A leading dot hides an entry only where the platform says so.
    #[cfg(unix)]
    {
        fs::create_dir(parent.path().join(".hidden")).unwrap();
        fs::write(parent.path().join(".hidden.cbz"), b"x").unwrap();
    }
    let active = parent.path().join("Vol 2");
    let books = scan(&active).unwrap();

    // Folders first, then archives, each in natural order. Equal numbers keep a
    // fixed order: `001` before `01` before `1`.
    assert_eq!(
        names(&books),
        [
            "Vol 01",
            "Vol 1",
            "Vol 2",
            "Vol 11",
            "Vol 001.zip",
            "Vol 1.cbz",
            "Vol 3.zip",
            "Vol 10.cbz",
        ]
    );
    assert!(books.contains_active());
    assert_eq!(books.directory(), parent.path());
    assert_eq!(
        books
            .books()
            .iter()
            .map(|book| book.kind())
            .collect::<Vec<_>>(),
        [BookKind::Folder; 4]
            .into_iter()
            .chain([BookKind::Archive; 4])
            .collect::<Vec<_>>()
    );
    assert_eq!(file_name(books.previous()), Some("Vol 1".into()));
    assert_eq!(file_name(books.next()), Some("Vol 11".into()));
    assert_eq!(books.parent(), Some(parent.path()));

    // The ends are boundaries; the collection does not wrap.
    let first = scan(&parent.path().join("Vol 01")).unwrap();
    assert_eq!(first.previous(), None);
    assert_eq!(file_name(first.next()), Some("Vol 1".into()));
    let last = scan(&parent.path().join("Vol 10.cbz")).unwrap();
    assert_eq!(file_name(last.previous()), Some("Vol 3.zip".into()));
    assert_eq!(last.next(), None);
    // Crossing from the last folder to the first archive.
    let folder = scan(&parent.path().join("Vol 11")).unwrap();
    assert_eq!(file_name(folder.next()), Some("Vol 001.zip".into()));

    // The same collection from a relative or trailing-slash spelling of the
    // path: only the parent directory and the file name matter.
    let slash = scan(&parent.path().join("Vol 2/")).unwrap();
    assert_eq!(names(&slash), names(&books));
    assert_eq!(slash.previous(), books.previous());

    // A book that was deleted since it opened still has neighbours around the
    // place its name would take.
    fs::remove_dir(&active).unwrap();
    let missing = scan(&active).unwrap();
    assert!(!missing.contains_active());
    assert_eq!(file_name(missing.previous()), Some("Vol 1".into()));
    assert_eq!(file_name(missing.next()), Some("Vol 11".into()));
    let gone = parent.path().join("Vol 5.cbz");
    let missing = scan(&gone).unwrap();
    assert_eq!(file_name(missing.previous()), Some("Vol 3.zip".into()));
    assert_eq!(file_name(missing.next()), Some("Vol 10.cbz".into()));
    let before_all = scan(&parent.path().join("A")).unwrap();
    assert_eq!(before_all.previous(), None);
    assert_eq!(file_name(before_all.next()), Some("Vol 01".into()));

    // A single image opened as a book is not a member either.
    let image = scan(&parent.path().join("cover.png")).unwrap();
    assert!(!image.contains_active());
    assert_eq!(image.previous(), None);
    assert_eq!(file_name(image.next()), Some("Vol 01".into()));

    a_lone_book_has_no_neighbours_and_a_parent_needs_pages();
    natural_ties_and_invalid_names_keep_one_total_order();
    the_root_a_missing_parent_and_an_unreadable_parent_are_errors();
    a_huge_parent_is_refused_instead_of_cut_short();
    #[cfg(unix)]
    symbolic_links_count_as_what_they_point_to();
    an_entry_spelled_with_other_case_is_still_the_open_book();
}

/// Where the filesystem ignores case, the open book may be spelled either way.
fn an_entry_spelled_with_other_case_is_still_the_open_book() {
    let parent = library(&["Vol 1.cbz", "Vol 2.cbz", "Vol 3.cbz"]);
    let respelled = parent.path().join("vol 2.CBZ");
    let books = scan(&respelled).unwrap();
    if respelled.exists() {
        assert!(books.contains_active());
        assert_eq!(file_name(books.previous()), Some("Vol 1.cbz".into()));
        assert_eq!(file_name(books.next()), Some("Vol 3.cbz".into()));
    } else {
        // Where case matters, that is simply another, missing, book.
        assert!(!books.contains_active());
    }
}

fn a_lone_book_has_no_neighbours_and_a_parent_needs_pages() {
    let lone = library(&["Only/"]);
    let books = scan(&lone.path().join("Only")).unwrap();
    assert_eq!((books.previous(), books.next()), (None, None));
    // The parent holds no page of its own, so it would open as an empty book.
    assert_eq!(books.parent(), None);

    let with_cover = library(&["Only/", "cover.png"]);
    let books = scan(&with_cover.path().join("Only")).unwrap();
    assert_eq!(books.parent(), Some(with_cover.path()));

    // Excluded and hidden names are neither books nor pages.
    let junk = library(&["Only/", "__MACOSX/", ".DS_Store"]);
    #[cfg(unix)]
    fs::write(junk.path().join(".hidden.png"), b"x").unwrap();
    let books = scan(&junk.path().join("Only")).unwrap();
    assert_eq!(names(&books), ["Only"]);
    assert_eq!(books.parent(), None);
}

fn natural_ties_and_invalid_names_keep_one_total_order() {
    // Names that natural order ranks equal are still ordered, by their bytes.
    let parent = library(&["a 2/", "a 02/", "a 002/", "a 1.cbz", "a 01.cbz", "b/"]);
    let books = scan(&parent.path().join("a 2")).unwrap();
    assert_eq!(
        names(&books),
        ["a 002", "a 02", "a 2", "b", "a 01.cbz", "a 1.cbz"]
    );
    let listed = scan(&parent.path().join("b")).unwrap();
    assert_eq!(listed.previous(), Some(parent.path().join("a 2")));
    assert_eq!(names(&listed), names(&books));

    // Other filesystems, macOS's among them, refuse names that are not UTF-8.
    #[cfg(target_os = "linux")]
    {
        use std::{ffi::OsStr, os::unix::ffi::OsStrExt as _};
        // Both names show as `a-\u{fffd}`, so only their bytes tell them apart.
        let parent = tempfile::tempdir().unwrap();
        let high = parent.path().join(OsStr::from_bytes(b"a-\xff"));
        let low = parent.path().join(OsStr::from_bytes(b"a-\xfe"));
        fs::create_dir(&high).unwrap();
        fs::create_dir(&low).unwrap();
        let books = scan(&high).unwrap();
        assert!(books.contains_active());
        assert_eq!(books.previous(), Some(low.clone()));
        assert_eq!(books.next(), None);
        assert_eq!(scan(&low).unwrap().next(), Some(high));
    }
}

fn the_root_a_missing_parent_and_an_unreadable_parent_are_errors() {
    let anywhere = tempfile::tempdir().unwrap();
    let root = anywhere.path().ancestors().last().unwrap();
    assert!(matches!(scan(root), Err(AdjacentError::NoParent)));
    assert!(matches!(
        scan(&anywhere.path().join("..")),
        Err(AdjacentError::NoParent)
    ));

    let missing = anywhere.path().join("gone").join("book.cbz");
    let error = scan(&missing).unwrap_err();
    assert!(matches!(error, AdjacentError::Unreadable(_)));
    assert!(!error.is_access_denied());

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let locked = library(&["Book/"]);
        fs::set_permissions(locked.path(), fs::Permissions::from_mode(0o000)).unwrap();
        let refused = fs::read_dir(locked.path()).is_err();
        let outcome = scan(&locked.path().join("Book"));
        // The directory has to be readable again to be removed.
        fs::set_permissions(locked.path(), fs::Permissions::from_mode(0o700)).unwrap();
        // A superuser reads it anyway, and nothing is denied.
        if refused {
            let error = outcome.unwrap_err();
            assert!(error.is_access_denied(), "{error}");
            assert!(error.to_string().contains("could not read"));
        }
    }
}

fn a_huge_parent_is_refused_instead_of_cut_short() {
    let parent = library(&["a/", "b/", "c/", "d/", "e.txt"]);
    let active = parent.path().join("c");
    let within = AdjacentLimits {
        entries: 5,
        ..AdjacentLimits::default()
    };
    assert_eq!(scan_within(&active, within).unwrap().books().len(), 4);

    let entries = AdjacentLimits {
        entries: 4,
        ..AdjacentLimits::default()
    };
    let error = scan_within(&active, entries).unwrap_err();
    assert!(matches!(error, AdjacentError::TooLarge(4)));
    assert!(!error.is_access_denied());

    // Names count too: these five take nine bytes, and `e.txt` alone is five.
    let names = AdjacentLimits {
        name_bytes: 8,
        ..AdjacentLimits::default()
    };
    assert!(matches!(
        scan_within(&active, names),
        Err(AdjacentError::TooLarge(_))
    ));
}

#[cfg(unix)]
fn symbolic_links_count_as_what_they_point_to() {
    use std::os::unix::fs::symlink;

    let elsewhere = library(&["Real/", "Real.cbz"]);
    let parent = library(&["Book/"]);
    symlink(elsewhere.path().join("Real"), parent.path().join("Linked")).unwrap();
    symlink(
        elsewhere.path().join("Real.cbz"),
        parent.path().join("Linked.cbz"),
    )
    .unwrap();
    symlink(
        elsewhere.path().join("nowhere"),
        parent.path().join("Broken"),
    )
    .unwrap();
    let books = scan(&parent.path().join("Linked")).unwrap();
    assert_eq!(names(&books), ["Book", "Linked", "Linked.cbz"]);
    assert_eq!(file_name(books.previous()), Some("Book".into()));
    assert_eq!(file_name(books.next()), Some("Linked.cbz".into()));

    // A link that is not a member, here a hidden one, is not the book it
    // points to, so the book keeps its own place beside it.
    symlink(parent.path().join("Book"), parent.path().join(".link")).unwrap();
    let alias = scan(&parent.path().join(".link")).unwrap();
    assert!(!alias.contains_active());
    // Nor is it with a trailing separator, which names the target directory.
    assert!(
        !scan(&parent.path().join(".link/"))
            .unwrap()
            .contains_active()
    );

    // A symbolic link to an image is no page of a folder book, so it does not
    // make the parent a book.
    fs::write(elsewhere.path().join("cover.png"), b"x").unwrap();
    let linked = library(&["Book/"]);
    symlink(
        elsewhere.path().join("cover.png"),
        linked.path().join("cover.png"),
    )
    .unwrap();
    assert_eq!(scan(&linked.path().join("Book")).unwrap().parent(), None);
}
