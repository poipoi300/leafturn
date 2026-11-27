use std::{fs, os::unix::fs::PermissionsExt as _};

use super::*;

fn uid() -> u32 {
    rustix::process::getuid().as_raw()
}

#[test]
fn the_data_home_follows_the_xdg_base_directory_rules() {
    let some = |text: &'static str| Some(OsStr::new(text));
    assert_eq!(data_home(some("/x"), some("/h")), Some(PathBuf::from("/x")));
    assert_eq!(
        data_home(some("relative"), some("/h")),
        Some(PathBuf::from("/h/.local/share"))
    );
    assert_eq!(
        data_home(None, some("/h")),
        Some(PathBuf::from("/h/.local/share"))
    );
    assert_eq!(data_home(None, some("h")), None);
    assert_eq!(data_home(None, None), None);
}

#[test]
fn the_current_users_trash_is_named_without_being_touched() {
    let expected = data_home(
        std::env::var_os("XDG_DATA_HOME").as_deref(),
        std::env::var_os("HOME").as_deref(),
    )
    .map(|home| home.join("Trash"));
    match FreedesktopTrash::for_current_user() {
        Ok(trash) => assert_eq!(Some(trash.directory().to_owned()), expected),
        Err(FileError::NoTrash(_)) => assert_eq!(expected, None),
        Err(other) => panic!("{other}"),
    }
}

#[test]
fn a_volume_shares_its_trash_only_through_a_sticky_directory() {
    let top = tempfile::tempdir().unwrap();
    let trash = FreedesktopTrash::new(top.path(), uid(), TimeZone::UTC);
    let own = top.path().join(format!(".Trash-{}", uid()));
    assert_eq!(trash.volume_trash(top.path()).unwrap(), own);
    assert_eq!(
        fs::metadata(&own).unwrap().permissions().mode() & 0o777,
        0o700
    );
    fs::create_dir(top.path().join(".Trash")).unwrap();
    assert_eq!(trash.volume_trash(top.path()).unwrap(), own);
    fs::set_permissions(
        top.path().join(".Trash"),
        fs::Permissions::from_mode(0o1777),
    )
    .unwrap();
    assert_eq!(
        trash.volume_trash(top.path()).unwrap(),
        top.path().join(".Trash").join(uid().to_string())
    );
}

#[test]
fn a_trash_directory_must_be_the_users_own_real_directory() {
    let top = tempfile::tempdir().unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink(
        elsewhere.path(),
        top.path().join(format!(".Trash-{}", uid())),
    )
    .unwrap();
    let trash = FreedesktopTrash::new(top.path(), uid(), TimeZone::UTC);
    assert!(matches!(
        trash.volume_trash(top.path()),
        Err(FileError::NoTrash(_))
    ));
    let stranger = uid().wrapping_add(1);
    fs::create_dir(top.path().join(format!(".Trash-{stranger}"))).unwrap();
    let theirs = FreedesktopTrash::new(top.path(), stranger, TimeZone::UTC);
    assert!(matches!(
        theirs.volume_trash(top.path()),
        Err(FileError::NoTrash(_))
    ));
    assert_eq!(fs::read_dir(elsewhere.path()).unwrap().count(), 0);
}

#[test]
fn an_object_on_another_volume_is_recorded_below_its_mount_point() {
    let root = tempfile::tempdir().unwrap();
    let data = root.path().join("data");
    fs::create_dir_all(root.path().join("volume/books")).unwrap();
    let object = root.path().join("volume/books/a.jpg");
    fs::write(&object, "a").unwrap();
    let trash = FreedesktopTrash::new(&data, uid(), TimeZone::UTC);

    let device = fs::metadata(&object).unwrap().dev();
    assert_eq!(
        trash.trash_for(&object, device).unwrap(),
        (data.join("Trash"), object.clone())
    );
}

#[test]
fn an_object_on_another_device_than_its_parent_has_no_trash() {
    let root = tempfile::tempdir().unwrap();
    let data = root.path().join("data");
    fs::create_dir_all(root.path().join("volume/books")).unwrap();
    let object = root.path().join("volume/books/a.jpg");
    fs::write(&object, "a").unwrap();
    let trash = FreedesktopTrash::new(&data, uid(), TimeZone::UTC);
    let books = fs::canonicalize(root.path().join("volume/books")).unwrap();

    // The object's device is not its parent's, as when the object is a
    // mount point. A trash must not be created on the parent's volume.
    let error = trash.trash_for(&object, u64::MAX).unwrap_err();
    assert!(matches!(error, FileError::NoTrash(_)), "{error}");
    assert!(!books.join(format!(".Trash-{}", uid())).exists());
    assert!(!books.join(".Trash").exists());
}

#[test]
fn the_mount_point_is_the_topmost_directory_on_the_device() {
    let directory = tempfile::tempdir().unwrap();
    let device = fs::metadata(directory.path()).unwrap().dev();
    let top = mount_point(directory.path(), device).unwrap();
    assert!(directory.path().starts_with(&top));
    assert_eq!(fs::metadata(&top).unwrap().dev(), device);
    if let Some(above) = top.parent() {
        assert_ne!(fs::metadata(above).unwrap().dev(), device);
    }
}

#[test]
fn deletion_dates_are_civil_times_in_the_trash_zone() {
    let trash = FreedesktopTrash::new(
        Path::new("/unused"),
        0,
        TimeZone::fixed(jiff::tz::offset(-5)),
    );
    // 2024-02-29T12:34:56Z in 100 ns ticks.
    assert_eq!(
        trash
            .deletion_date(Timestamp(17_092_100_960_000_000))
            .unwrap(),
        "2024-02-29T07:34:56"
    );
    assert!(trash.deletion_date(Timestamp(i64::MAX)).is_err());
}

#[test]
fn a_taken_name_gains_a_number_before_its_first_dot() {
    for (base, attempt, name) in [
        ("a.jpg", 1, "a.jpg"),
        ("a.jpg", 3, "a.3.jpg"),
        ("a.tar.gz", 2, "a.2.tar.gz"),
        ("README", 2, "README.2"),
        (".hidden", 2, ".2.hidden"),
    ] {
        assert_eq!(
            trash_name(OsStr::new(base), attempt),
            name,
            "{base} {attempt}"
        );
    }
}

#[test]
fn a_name_too_long_for_its_record_loses_its_front() {
    // 82 three-byte characters and an extension: 250 bytes, a legal name.
    let long = format!("{}.zip", "漫".repeat(82));
    assert_eq!(
        trash_name(OsStr::new(&long), 1),
        OsString::from(format!("{}.zip", "漫".repeat(80)))
    );
    assert_eq!(
        trash_name(OsStr::new(&long), 2),
        OsString::from(format!("{}.2.zip", "漫".repeat(79)))
    );
    for attempt in [1, 2, 10, 1000] {
        let name = trash_name(OsStr::new(&long), attempt);
        assert!(name.len() + ".trashinfo".len() <= 255, "{attempt}");
    }
    let bytes = OsStr::from_bytes(&[0xff; 300]);
    assert_eq!(trash_name(bytes, 1), OsStr::from_bytes(&[0xff; 245]));
}

#[test]
fn no_data_directory_means_no_trash() {
    assert!(matches!(
        FreedesktopTrash::in_data_home(None, TimeZone::UTC),
        Err(FileError::NoTrash(_))
    ));
    let trash =
        FreedesktopTrash::in_data_home(Some(PathBuf::from("/data")), TimeZone::UTC).unwrap();
    assert_eq!(trash.directory(), Path::new("/data/Trash"));
}

#[test]
fn a_shared_trash_the_user_cannot_use_falls_back_to_their_own() {
    let top = tempfile::tempdir().unwrap();
    let shared = top.path().join(".Trash");
    fs::create_dir(&shared).unwrap();
    fs::set_permissions(&shared, fs::Permissions::from_mode(0o1777)).unwrap();
    fs::write(shared.join(uid().to_string()), "a file, not a folder").unwrap();
    let trash = FreedesktopTrash::new(top.path(), uid(), TimeZone::UTC);
    assert_eq!(
        trash.volume_trash(top.path()).unwrap(),
        top.path().join(format!(".Trash-{}", uid()))
    );
}

#[test]
fn nothing_moves_without_a_name_or_a_date_the_record_can_hold() {
    let data = tempfile::tempdir().unwrap();
    let trash = FreedesktopTrash::new(data.path(), uid(), TimeZone::UTC);
    assert!(matches!(
        trash.trash(Path::new("/"), Timestamp(0)),
        Err(FileError::InvalidName(_))
    ));
    let object = data.path().join("a.jpg");
    fs::write(&object, "a").unwrap();
    assert!(matches!(
        trash.trash(&object, Timestamp(i64::MAX)),
        Err(FileError::Io { .. })
    ));
    assert!(object.exists());
    assert!(!data.path().join("Trash").exists());
}
