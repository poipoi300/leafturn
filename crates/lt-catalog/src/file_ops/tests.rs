use std::{cell::Cell, ffi::OsStr, fs};

use super::*;

thread_local! {
    /// Makes flushing a directory fail, as filesystems that cannot do.
    pub(super) static DIRECTORY_SYNC_FAILS: Cell<bool> = const { Cell::new(false) };
    /// Makes unlinking a renamed file's old name fail once the new one exists.
    pub(super) static SOURCE_UNLINK_FAILS: Cell<bool> = const { Cell::new(false) };
}

#[test]
fn a_file_name_is_one_plain_component() {
    for name in ["a.jpg", "a b", ".hidden", "...", "ü"] {
        assert!(is_file_name(OsStr::new(name)), "{name:?}");
    }
    for name in ["", ".", "..", "a/b", "a/", "/a", "./a"] {
        assert!(!is_file_name(OsStr::new(name)), "{name:?}");
    }
}

#[test]
fn kinds_and_states_read_back_by_their_stored_names() {
    for kind in [
        FileOperationKind::Copy,
        FileOperationKind::Move,
        FileOperationKind::Rename,
        FileOperationKind::Delete,
        FileOperationKind::Trash,
    ] {
        assert_eq!(FileOperationKind::named(kind.name()), Some(kind));
    }
    for state in [
        FileOperationState::Pending,
        FileOperationState::Done,
        FileOperationState::Failed,
        FileOperationState::Interrupted,
    ] {
        assert_eq!(FileOperationState::named(state.name()), Some(state));
    }
    assert_eq!(FileOperationKind::named("shred"), None);
    assert_eq!(FileOperationState::named("lost"), None);
}

#[test]
fn a_staged_copy_waits_beside_its_destination_under_the_operation_id() {
    assert_eq!(
        staging_path(Path::new("/shelf/a.jpg"), FileOperationId(12)),
        Path::new("/shelf/.leafturn-copy-12")
    );
}

#[cfg(not(windows))]
#[test]
fn the_checked_rename_replaces_nothing() {
    let directory = tempfile::tempdir().unwrap();
    let path = |name: &str| directory.path().join(name);
    fs::write(path("a"), "a").unwrap();
    fs::write(path("taken"), "taken").unwrap();
    fs::create_dir(path("folder")).unwrap();
    fs::create_dir(path("full")).unwrap();
    fs::write(path("full/inside"), "inside").unwrap();

    let refused = rename_checked(&path("a"), &path("taken")).unwrap_err();
    assert_eq!(refused.kind(), io::ErrorKind::AlreadyExists);
    let refused = rename_checked(&path("folder"), &path("full")).unwrap_err();
    assert_eq!(refused.kind(), io::ErrorKind::AlreadyExists);
    rename_checked(&path("a"), &path("b")).unwrap();
    rename_checked(&path("folder"), &path("moved")).unwrap();
    assert_eq!(fs::read_to_string(path("b")).unwrap(), "a");
    assert_eq!(fs::read_to_string(path("taken")).unwrap(), "taken");
    assert!(path("moved").is_dir());
    assert!(!path("a").exists() && !path("folder").exists());
    assert_eq!(
        rename_checked(&path("a"), &path("c")).unwrap_err().kind(),
        io::ErrorKind::NotFound
    );
}

#[cfg(unix)]
#[test]
fn the_checked_rename_moves_a_symlink_without_following_it() {
    let directory = tempfile::tempdir().unwrap();
    let path = |name: &str| directory.path().join(name);
    fs::write(path("target"), "data").unwrap();
    std::os::unix::fs::symlink("target", path("link")).unwrap();
    fs::create_dir(path("dir")).unwrap();
    std::os::unix::fs::symlink("dir", path("dirlink")).unwrap();

    rename_checked(&path("link"), &path("moved")).unwrap();
    rename_checked(&path("dirlink"), &path("moveddir")).unwrap();

    assert!(
        fs::symlink_metadata(path("moved"))
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(fs::read_link(path("moved")).unwrap(), Path::new("target"));
    assert_eq!(fs::read_to_string(path("target")).unwrap(), "data");
    assert!(!path("link").exists());
    assert!(
        fs::symlink_metadata(path("moveddir"))
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert!(path("dir").is_dir());
    assert!(!path("dirlink").exists());
}

#[cfg(unix)]
#[test]
fn a_checked_rename_removes_the_new_name_when_the_old_one_stays() {
    let directory = tempfile::tempdir().unwrap();
    let path = |name: &str| directory.path().join(name);
    fs::write(path("a"), "a").unwrap();
    SOURCE_UNLINK_FAILS.set(true);
    let error = rename_checked(&path("a"), &path("b")).unwrap_err();
    SOURCE_UNLINK_FAILS.set(false);

    assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
    assert_eq!(fs::read_to_string(path("a")).unwrap(), "a");
    assert!(!path("b").exists());
}

#[cfg(any(target_os = "linux", target_os = "android", target_vendor = "apple"))]
#[test]
fn a_no_replace_rename_falls_back_only_when_the_filesystem_cannot() {
    use rustix::io::Errno;

    for errno in [Errno::INVAL, Errno::NOSYS, Errno::NOTSUP, Errno::OPNOTSUPP] {
        assert!(rename_falls_back(errno), "{errno}");
    }
    for errno in [
        Errno::EXIST,
        Errno::XDEV,
        Errno::ACCESS,
        Errno::PERM,
        Errno::NOENT,
    ] {
        assert!(!rename_falls_back(errno), "{errno}");
    }

    let directory = tempfile::tempdir().unwrap();
    let path = |name: &str| directory.path().join(name);
    fs::write(path("a"), "a").unwrap();
    fs::write(path("taken"), "taken").unwrap();
    std::os::unix::fs::symlink("a", path("link")).unwrap();

    let refused = rename_no_replace(&path("a"), &path("taken")).unwrap_err();
    assert_eq!(refused.kind(), io::ErrorKind::AlreadyExists);
    assert_eq!(fs::read_to_string(path("taken")).unwrap(), "taken");
    assert_eq!(fs::read_to_string(path("a")).unwrap(), "a");
    rename_no_replace(&path("link"), &path("moved")).unwrap();
    assert!(
        fs::symlink_metadata(path("moved"))
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(fs::read_to_string(path("a")).unwrap(), "a");
    assert!(!path("link").exists());
}

#[test]
fn no_trash_refuses_every_request() {
    assert!(matches!(
        NoTrash.trash(Path::new("/a"), Timestamp(0)),
        Err(FileError::NoTrash(_))
    ));
}

fn verified(path: &Path) -> Verified {
    Verified {
        path: path.to_owned(),
        evidence: FileSource::path_stamp(path).unwrap(),
    }
}

#[test]
fn a_move_across_volumes_copies_checks_the_source_again_and_removes_it() {
    let directory = tempfile::tempdir().unwrap();
    let path = |name: &str| directory.path().join(name);
    fs::create_dir(path("series")).unwrap();
    fs::write(path("series/001.jpg"), "one").unwrap();
    let source = verified(&path("series"));
    fs::create_dir(path("shelf")).unwrap();

    move_by_copy(&source, &path("shelf/series"), &path("shelf/.staged")).unwrap();
    assert_eq!(
        fs::read_to_string(path("shelf/series/001.jpg")).unwrap(),
        "one"
    );
    assert!(!path("series").exists());
    assert!(!path("shelf/.staged").exists());

    fs::write(path("a.jpg"), "a").unwrap();
    let observed = verified(&path("a.jpg"));
    fs::write(path("a.jpg"), "changed since").unwrap();
    assert!(matches!(
        move_by_copy(&observed, &path("shelf/a.jpg"), &path("shelf/.staged")),
        Err(Failure {
            error: FileError::Changed(_),
            left_copy: false
        })
    ));
    assert_eq!(fs::read_to_string(path("a.jpg")).unwrap(), "changed since");
    assert!(!path("shelf/a.jpg").exists() && !path("shelf/.staged").exists());

    let unchanged = verified(&path("a.jpg"));
    fs::write(path("shelf/a.jpg"), "taken meanwhile").unwrap();
    assert!(matches!(
        move_by_copy(&unchanged, &path("shelf/a.jpg"), &path("shelf/.staged")),
        Err(Failure {
            error: FileError::Exists(_),
            left_copy: false
        })
    ));
    assert!(path("a.jpg").exists() && !path("shelf/.staged").exists());
}

#[cfg(unix)]
#[test]
fn a_move_whose_source_cannot_all_be_removed_is_done_and_says_what_stayed() {
    use std::os::unix::fs::PermissionsExt as _;

    let directory = tempfile::tempdir().unwrap();
    let path = |name: &str| directory.path().join(name);
    fs::create_dir_all(path("series/read-only")).unwrap();
    fs::write(path("series/001.jpg"), "one").unwrap();
    fs::write(path("series/read-only/002.jpg"), "two").unwrap();
    fs::set_permissions(path("series/read-only"), fs::Permissions::from_mode(0o555)).unwrap();
    fs::create_dir(path("shelf")).unwrap();
    let mut catalog = Catalog::open(&path("library.sqlite")).unwrap();
    let book = catalog
        .write(|writer| writer.native_book(&path("series/001.jpg")))
        .unwrap();
    let source = verified(&path("series"));
    let target = FileTarget::Observed {
        path: source.path.clone(),
        evidence: source.evidence,
    };
    let destination = path("shelf/series");
    let id = catalog
        .begin(
            &target,
            FileOperationKind::Move,
            &source,
            Some(&destination),
            Timestamp(1),
        )
        .unwrap();

    let note = move_by_copy(&source, &destination, &staging_path(&destination, id)).unwrap();
    let outcome = catalog
        .settle(
            id,
            &source.path,
            FileOperationKind::Move,
            Ok(Finished::at(&destination, note)),
            Timestamp(2),
        )
        .unwrap();
    for folder in ["series/read-only", "shelf/series/read-only"] {
        fs::set_permissions(path(folder), fs::Permissions::from_mode(0o755)).unwrap();
    }
    assert_eq!(outcome.record.state, FileOperationState::Done);
    let detail = outcome.record.detail.unwrap();
    assert!(detail.contains("could not be removed"), "{detail}");
    assert_eq!(outcome.relinked, [book]);
    assert_eq!(
        catalog.book(book).unwrap().unwrap().resolution,
        BookResolution::Mapped {
            path: destination.join("001.jpg"),
            confirmed: true,
        }
    );
    assert_eq!(
        fs::read_to_string(destination.join("read-only/002.jpg")).unwrap(),
        "two"
    );
    assert!(
        path("series/read-only/002.jpg").exists(),
        "what stayed is named"
    );
}

#[cfg(unix)]
#[test]
fn folders_of_a_copy_that_cannot_be_flushed_are_noted_and_the_copy_lands() {
    let directory = tempfile::tempdir().unwrap();
    let path = |name: &str| directory.path().join(name);
    fs::create_dir_all(path("series/vol1")).unwrap();
    fs::write(path("series/vol1/001.jpg"), "one").unwrap();
    fs::create_dir(path("shelf")).unwrap();

    DIRECTORY_SYNC_FAILS.set(true);
    let copied = copy_into_place(
        &path("series"),
        &path("shelf/copied"),
        &path("shelf/.staged-1"),
    );
    let moved = move_by_copy(
        &verified(&path("series")),
        &path("shelf/moved"),
        &path("shelf/.staged-2"),
    );
    DIRECTORY_SYNC_FAILS.set(false);

    for note in [copied.unwrap(), moved.unwrap()] {
        let note = note.unwrap();
        assert!(
            note.starts_with("the folders of the copy were not flushed to disk: "),
            "{note}"
        );
    }
    for landed in ["shelf/copied", "shelf/moved"] {
        assert_eq!(
            fs::read_to_string(path(landed).join("vol1/001.jpg")).unwrap(),
            "one"
        );
    }
    assert!(!path("series").exists(), "the move removed its source");
}

#[test]
fn a_rename_that_finds_its_name_taken_reports_the_destination() {
    let taken = not_placed(
        io::ErrorKind::AlreadyExists.into(),
        Path::new("/shelf/a.jpg"),
        Path::new("/books/a.jpg"),
    );
    assert!(matches!(taken, FileError::Exists(path) if path == Path::new("/shelf/a.jpg")));
    let refused = not_placed(
        io::ErrorKind::PermissionDenied.into(),
        Path::new("/shelf/a.jpg"),
        Path::new("/books/a.jpg"),
    );
    assert!(matches!(refused, FileError::Io { path, .. } if path == Path::new("/books/a.jpg")));
}

#[cfg(unix)]
#[test]
fn only_files_folders_and_links_are_copied() {
    let directory = tempfile::tempdir().unwrap();
    let socket = directory.path().join("socket");
    let _listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    let error = copy_tree(&socket, &directory.path().join("copy")).unwrap_err();
    assert!(
        matches!(&error, CopyFailure::Unmade(error) if error.kind() == io::ErrorKind::Unsupported),
        "{error:?}"
    );
    assert!(!directory.path().join("copy").exists());
}

#[cfg(unix)]
#[test]
fn a_copy_owns_its_target_only_once_it_made_it() {
    use std::os::unix::fs::PermissionsExt as _;

    let directory = tempfile::tempdir().unwrap();
    let path = |name: &str| directory.path().join(name);
    fs::create_dir_all(path("series/locked")).unwrap();
    fs::write(path("series/locked/001.jpg"), "one").unwrap();
    fs::create_dir(path("taken")).unwrap();

    let taken = copy_tree(&path("series"), &path("taken")).unwrap_err();
    assert!(
        matches!(&taken, CopyFailure::Unmade(error) if error.kind() == io::ErrorKind::AlreadyExists),
        "{taken:?}"
    );
    fs::set_permissions(path("series/locked"), fs::Permissions::from_mode(0o000)).unwrap();
    let partial = copy_tree(&path("series"), &path("copy"));
    fs::set_permissions(path("series/locked"), fs::Permissions::from_mode(0o755)).unwrap();
    assert!(
        matches!(&partial, Err(CopyFailure::Partial(error)) if error.kind() == io::ErrorKind::PermissionDenied),
        "{partial:?}"
    );
    assert!(path("copy/locked").is_dir(), "the copy got part way");
}

#[cfg(unix)]
#[test]
fn a_failed_operation_leaves_a_copy_it_cannot_remove_to_recovery() {
    use std::os::unix::fs::PermissionsExt as _;

    let directory = tempfile::tempdir().unwrap();
    let path = |name: &str| directory.path().join(name);
    fs::write(path("a.jpg"), "a").unwrap();
    fs::create_dir(path("shelf")).unwrap();
    let mut catalog = Catalog::open(&path("library.sqlite")).unwrap();
    let source = verified(&path("a.jpg"));
    let target = FileTarget::Observed {
        path: source.path.clone(),
        evidence: source.evidence,
    };
    let destination = path("shelf/a.jpg");
    let id = catalog
        .begin(
            &target,
            FileOperationKind::Copy,
            &source,
            Some(&destination),
            Timestamp(1),
        )
        .unwrap();
    let staging = staging_path(&destination, id);
    fs::write(&staging, "half").unwrap();
    // Nothing can be removed from the shelf.
    fs::set_permissions(path("shelf"), fs::Permissions::from_mode(0o555)).unwrap();
    let failure = discarded(&staging, FileError::Changed(source.path.clone()));
    let refused = catalog.recover_file_operations(Timestamp(2));
    fs::set_permissions(path("shelf"), fs::Permissions::from_mode(0o755)).unwrap();
    assert!(failure.left_copy);
    assert!(matches!(refused, Err(FileError::Io { path, .. }) if path == staging));

    let failed = catalog.settle(
        id,
        &source.path,
        FileOperationKind::Copy,
        Err(failure),
        Timestamp(2),
    );
    assert!(matches!(failed, Err(FileError::Changed(_))), "{failed:?}");
    let left_copy = |catalog: &Catalog| -> bool {
        catalog
            .connection
            .query_row(
                "SELECT left_copy FROM file_operation WHERE id = ?1",
                [id.0],
                |row| row.get(0),
            )
            .unwrap()
    };
    assert!(left_copy(&catalog));
    assert!(staging.exists());

    assert_eq!(catalog.recover_file_operations(Timestamp(3)).unwrap(), []);
    assert!(!staging.exists());
    assert!(!left_copy(&catalog));
    let record = catalog.file_operation(id).unwrap().unwrap();
    assert_eq!(record.state, FileOperationState::Failed);
    assert_eq!(
        record.detail,
        Some(FileError::Changed(source.path).to_string())
    );
}

#[test]
fn catalog_failures_surface_as_store_errors() {
    assert!(matches!(
        FileError::from(rusqlite::Error::InvalidQuery),
        FileError::Store(StoreError::Sqlite(_))
    ));
    let json = serde_json::from_str::<u8>("x").unwrap_err();
    assert!(matches!(
        FileError::from(json),
        FileError::Store(StoreError::Data(_))
    ));
}
