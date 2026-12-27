//! Profile backups: export, inspection and restore, and every refusal a
//! restore makes before it changes anything.

use std::{
    collections::BTreeMap,
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
};

use lt_catalog::{
    backup::{
        BackupError, BackupManifest, BackupOutcome, FORMAT, FORMAT_VERSION, LIBRARY_SCHEMA,
        PLATFORM, ProfileFiles, export_backup, inspect_backup, restore_backup,
    },
    library::Timestamp,
    store::{Catalog, SCHEMA_VERSION},
};
use sha2::{Digest, Sha256};
use zip::{ZipArchive, ZipWriter, write::SimpleFileOptions};

struct Profile {
    directory: tempfile::TempDir,
}

impl Profile {
    /// A profile with a library holding one history book and one playlist,
    /// and both settings files.
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let profile = Self { directory };
        let mut catalog = Catalog::open(&profile.library()).unwrap();
        catalog
            .write(|writer| {
                let book = writer.native_book(&profile.path("a.zip"))?;
                writer.set_history(book, Some(Timestamp(10)))?;
                writer.add_bookmark_folder(None, "Kept", None)?;
                writer.create_playlist("Kept.nvpls").map(drop)
            })
            .unwrap();
        drop(catalog);
        fs::write(profile.path("settings.toml"), "schema_version = 1\n").unwrap();
        fs::write(profile.path("keymap.toml"), "[keys]\n").unwrap();
        profile
    }

    fn path(&self, name: &str) -> PathBuf {
        self.directory.path().join(name)
    }

    fn library(&self) -> PathBuf {
        self.path("library.sqlite")
    }

    fn settings(&self) -> [(&'static str, PathBuf); 2] {
        [
            ("settings.toml", self.path("settings.toml")),
            ("keymap.toml", self.path("keymap.toml")),
        ]
    }
}

fn supported() -> BTreeMap<String, u32> {
    BTreeMap::from([("settings".to_owned(), 1)])
}

/// Exports `profile` to `backup.zip` beside it.
fn export(profile: &Profile) -> (PathBuf, BackupManifest) {
    let library = profile.library();
    let settings = profile.settings();
    let borrowed: Vec<(&str, &Path)> = settings
        .iter()
        .map(|(name, path)| (*name, path.as_path()))
        .collect();
    let destination = profile.path("backup.zip");
    let outcome = export_backup(
        &ProfileFiles {
            library: &library,
            settings: &borrowed,
        },
        &supported(),
        &destination,
        Timestamp(99),
    )
    .unwrap();
    assert!(outcome.unflushed.is_none(), "{:?}", outcome.unflushed);
    (destination, outcome.manifest)
}

/// A restore that must be refused: what is wrong, the archive, and whether
/// the error is the one it must give.
type Refusal = (&'static str, PathBuf, fn(&BackupError) -> bool);

fn restore(profile: &Profile, backup: &Path) -> Result<BackupManifest, BackupError> {
    restore_outcome(profile, backup).map(|outcome| {
        assert!(outcome.unflushed.is_none(), "{:?}", outcome.unflushed);
        outcome.manifest
    })
}

fn restore_outcome(profile: &Profile, backup: &Path) -> Result<BackupOutcome, BackupError> {
    let library = profile.library();
    let settings = profile.settings();
    let borrowed: Vec<(&str, &Path)> = settings
        .iter()
        .map(|(name, path)| (*name, path.as_path()))
        .collect();
    restore_backup(
        backup,
        &ProfileFiles {
            library: &library,
            settings: &borrowed,
        },
        &supported(),
    )
}

/// The members of a ZIP archive with their contents, in archive order.
fn members(path: &Path) -> Vec<(String, Vec<u8>)> {
    let mut archive = ZipArchive::new(fs::File::open(path).unwrap()).unwrap();
    (0..archive.len())
        .map(|index| {
            let mut entry = archive.by_index(index).unwrap();
            let mut contents = Vec::new();
            entry.read_to_end(&mut contents).unwrap();
            (
                String::from_utf8(entry.name_raw().to_vec()).unwrap(),
                contents,
            )
        })
        .collect()
}

/// Writes an archive with exactly these members.
fn write_archive(path: &Path, members: &[(String, Vec<u8>)]) {
    let mut writer = ZipWriter::new(fs::File::create(path).unwrap());
    for (name, contents) in members {
        writer
            .start_file(name, SimpleFileOptions::default())
            .unwrap();
        writer.write_all(contents).unwrap();
    }
    writer.finish().unwrap();
}

fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// The archive of `backup` with its manifest edited by `edit` and the
/// member contents edited by `contents`, written beside it as
/// `<label>.zip`.
fn tampered(
    backup: &Path,
    label: &str,
    edit: impl FnOnce(&mut serde_json::Value),
    contents: impl Fn(&str, &mut Vec<u8>),
) -> PathBuf {
    let mut members = members(backup);
    let mut edit = Some(edit);
    for (name, bytes) in &mut members {
        if name == "manifest.json" {
            let mut manifest: serde_json::Value = serde_json::from_slice(bytes).unwrap();
            edit.take().expect("one manifest")(&mut manifest);
            *bytes = serde_json::to_vec(&manifest).unwrap();
        } else {
            contents(name, bytes);
        }
    }
    let path = backup.with_file_name(format!("{}.zip", label.replace(' ', "-")));
    write_archive(&path, &members);
    path
}

/// The archive of `backup` with its member `name` stored a second time,
/// written beside it. ZIP writers refuse a name twice, so the copy is
/// written as `stand_in`, a name of the same length, and renamed in the
/// archive's bytes.
fn stored_twice(backup: &Path, name: &str, stand_in: &str) -> PathBuf {
    assert_eq!(name.len(), stand_in.len());
    let mut members = members(backup);
    let copy = members
        .iter()
        .find(|(member, _)| member == name)
        .unwrap()
        .1
        .clone();
    members.insert(0, (stand_in.to_owned(), copy));
    let path = backup.with_file_name("stored-twice.zip");
    write_archive(&path, &members);
    let mut bytes = fs::read(&path).unwrap();
    let mut renamed = 0;
    for start in 0..=bytes.len() - stand_in.len() {
        if bytes[start..].starts_with(stand_in.as_bytes()) {
            bytes[start..start + name.len()].copy_from_slice(name.as_bytes());
            renamed += 1;
        }
    }
    assert_eq!(renamed, 2, "the local header and the central directory");
    fs::write(&path, bytes).unwrap();
    path
}

fn untouched(profile: &Profile) -> Vec<(String, Vec<u8>)> {
    let mut files: Vec<_> = fs::read_dir(profile.directory.path())
        .unwrap()
        .map(|entry| {
            let entry = entry.unwrap();
            let contents = if entry.file_type().unwrap().is_file() {
                fs::read(entry.path()).unwrap()
            } else {
                Vec::new()
            };
            (entry.file_name().into_string().unwrap(), contents)
        })
        .filter(|(name, _)| !name.ends_with(".zip"))
        .collect();
    files.sort();
    files
}

#[test]
fn the_manifest_names_every_member_with_its_size_digest_and_schema() {
    let profile = Profile::new();
    let (backup, manifest) = export(&profile);
    let stored = members(&backup);
    let names: Vec<_> = stored.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(
        names,
        [
            "library.sqlite",
            "settings/settings.toml",
            "settings/keymap.toml",
            "manifest.json"
        ]
    );
    let written: BackupManifest = serde_json::from_slice(&stored[3].1).unwrap();
    assert_eq!(written, manifest);
    assert_eq!(manifest.format, FORMAT);
    assert_eq!(manifest.version, FORMAT_VERSION);
    assert_eq!(manifest.platform, PLATFORM);
    assert_eq!(manifest.created_at, 99);
    assert_eq!(
        manifest.schemas,
        BTreeMap::from([
            (
                LIBRARY_SCHEMA.to_owned(),
                u32::try_from(SCHEMA_VERSION).unwrap()
            ),
            ("settings".to_owned(), 1),
        ])
    );
    for (member, (name, contents)) in manifest.members.iter().zip(&stored) {
        assert_eq!(member.name, *name);
        assert_eq!(member.size, u64::try_from(contents.len()).unwrap());
        assert_eq!(member.sha256, sha256(contents));
    }
    assert_eq!(&stored[1].1, b"schema_version = 1\n");
    assert_eq!(inspect_backup(&backup, &supported()).unwrap(), manifest);
}

#[test]
fn a_restore_brings_back_the_library_and_settings_and_keeps_what_it_replaced() {
    let profile = Profile::new();
    let (backup, manifest) = export(&profile);
    let mut catalog = Catalog::open(&profile.library()).unwrap();
    catalog
        .write(|writer| {
            let book = writer.native_book(&profile.path("later.zip"))?;
            writer.set_history(book, Some(Timestamp(20)))
        })
        .unwrap();
    drop(catalog);
    fs::write(
        profile.path("settings.toml"),
        "schema_version = 1\nlater = true\n",
    )
    .unwrap();
    fs::remove_file(profile.path("keymap.toml")).unwrap();

    assert_eq!(restore(&profile, &backup).unwrap(), manifest);
    let catalog = Catalog::open(&profile.library()).unwrap();
    assert_eq!(
        catalog.history().unwrap().len(),
        1,
        "the later book is gone"
    );
    assert_eq!(catalog.playlists().unwrap().len(), 1);
    assert_eq!(
        fs::read_to_string(profile.path("settings.toml")).unwrap(),
        "schema_version = 1\n"
    );
    assert_eq!(
        fs::read_to_string(profile.path("keymap.toml")).unwrap(),
        "[keys]\n"
    );
    assert_eq!(
        fs::read_to_string(profile.path("settings.toml.pre-restore")).unwrap(),
        "schema_version = 1\nlater = true\n"
    );
    let replaced = Catalog::open(&profile.path("library.sqlite.pre-restore"));
    assert_eq!(replaced.unwrap().history().unwrap().len(), 2);
}

#[test]
fn a_settings_file_the_backup_left_out_is_set_aside() {
    let profile = Profile::new();
    fs::remove_file(profile.path("keymap.toml")).unwrap();
    let (backup, manifest) = export(&profile);
    assert_eq!(manifest.members.len(), 2);
    fs::write(profile.path("keymap.toml"), "[later]\n").unwrap();
    restore(&profile, &backup).unwrap();
    assert!(!profile.path("keymap.toml").exists());
    assert_eq!(
        fs::read_to_string(profile.path("keymap.toml.pre-restore")).unwrap(),
        "[later]\n"
    );
}

#[test]
fn an_export_never_replaces_a_file() {
    let profile = Profile::new();
    fs::write(profile.path("backup.zip"), "precious").unwrap();
    let library = profile.library();
    let result = export_backup(
        &ProfileFiles {
            library: &library,
            settings: &[],
        },
        &supported(),
        &profile.path("backup.zip"),
        Timestamp(1),
    );
    assert!(matches!(result, Err(BackupError::Exists(_))));
    assert_eq!(
        fs::read_to_string(profile.path("backup.zip")).unwrap(),
        "precious"
    );
    let bad = export_backup(
        &ProfileFiles {
            library: &library,
            settings: &[("../escape.toml", &library)],
        },
        &supported(),
        &profile.path("other.zip"),
        Timestamp(1),
    );
    assert!(matches!(bad, Err(BackupError::SettingsName(_))));
    let foreign = profile.path("foreign.sqlite");
    rusqlite::Connection::open(&foreign)
        .unwrap()
        .execute_batch("CREATE TABLE other (x)")
        .unwrap();
    let not_ours = export_backup(
        &ProfileFiles {
            library: &foreign,
            settings: &[],
        },
        &supported(),
        &profile.path("other.zip"),
        Timestamp(1),
    );
    assert!(matches!(not_ours, Err(BackupError::Library(_))));
    assert!(!profile.path("other.zip").exists());
}

#[test]
fn damaged_or_unexpected_archives_are_refused_before_anything_changes() {
    let profile = Profile::new();
    let (backup, _) = export(&profile);
    let before = untouched(&profile);
    let keep = |_: &mut serde_json::Value| {};
    let same = |_: &str, _: &mut Vec<u8>| {};
    let cases: Vec<Refusal> = vec![
        (
            "a flipped byte",
            tampered(&backup, "a flipped byte", keep, |name, bytes| {
                if name == "settings/settings.toml" {
                    bytes[0] ^= 1;
                }
            }),
            |error| matches!(error, BackupError::Checksum(name) if name == "settings/settings.toml"),
        ),
        (
            "a traversing name",
            tampered(
                &backup,
                "a traversing name",
                |manifest| manifest["members"][1]["name"] = "settings/../../escape".into(),
                same,
            ),
            |error| matches!(error, BackupError::UnsafeName(_)),
        ),
        (
            "an unknown member name",
            tampered(
                &backup,
                "an unknown member name",
                |manifest| manifest["members"][1]["name"] = "other.txt".into(),
                same,
            ),
            |error| matches!(error, BackupError::UnsafeName(_)),
        ),
        (
            "a listed member the archive lacks",
            tampered(
                &backup,
                "a listed member the archive lacks",
                |manifest| {
                    let extra = manifest["members"][1].clone();
                    let mut extra = extra;
                    extra["name"] = "settings/theme.toml".into();
                    manifest["members"].as_array_mut().unwrap().push(extra);
                },
                same,
            ),
            |error| matches!(error, BackupError::Members(_)),
        ),
        (
            "an unlisted member",
            tampered(
                &backup,
                "an unlisted member",
                |manifest| {
                    manifest["members"].as_array_mut().unwrap().remove(2);
                },
                same,
            ),
            |error| matches!(error, BackupError::Members(_)),
        ),
        (
            "a member listed twice",
            tampered(
                &backup,
                "a member listed twice",
                |manifest| {
                    let twice = manifest["members"][2].clone();
                    manifest["members"].as_array_mut().unwrap().push(twice);
                },
                same,
            ),
            |error| matches!(error, BackupError::Members(_)),
        ),
        (
            "a newer library",
            tampered(
                &backup,
                "a newer library",
                |manifest| manifest["schemas"]["library"] = (SCHEMA_VERSION + 1).into(),
                same,
            ),
            |error| matches!(error, BackupError::Schema { name, .. } if name == "library"),
        ),
        (
            "newer settings",
            tampered(
                &backup,
                "newer settings",
                |manifest| manifest["schemas"]["settings"] = 2.into(),
                same,
            ),
            |error| matches!(error, BackupError::Schema { name, version: 2 } if name == "settings"),
        ),
        (
            "an unknown component",
            tampered(
                &backup,
                "an unknown component",
                |manifest| manifest["schemas"]["plugins"] = 1.into(),
                same,
            ),
            |error| matches!(error, BackupError::Schema { name, .. } if name == "plugins"),
        ),
        (
            "an older library than the snapshot",
            tampered(
                &backup,
                "an older library than the snapshot",
                |manifest| manifest["schemas"]["library"] = (SCHEMA_VERSION - 1).into(),
                same,
            ),
            |error| matches!(error, BackupError::Library(_)),
        ),
        (
            "another format",
            tampered(
                &backup,
                "another format",
                |manifest| manifest["format"] = "Other".into(),
                same,
            ),
            |error| matches!(error, BackupError::Format(_)),
        ),
        (
            "another platform",
            tampered(
                &backup,
                "another platform",
                |manifest| {
                    manifest["platform"] = if cfg!(windows) { "unix" } else { "windows" }.into();
                },
                same,
            ),
            |error| matches!(error, BackupError::Platform(_)),
        ),
        (
            "a member stored twice",
            stored_twice(&backup, "settings/settings.toml", "settings/settingX.toml"),
            |error| matches!(error, BackupError::Members(_)),
        ),
        (
            "an oversized settings file",
            tampered(
                &backup,
                "an oversized settings file",
                |manifest| manifest["members"][1]["size"] = (64_u64 << 20).into(),
                same,
            ),
            |error| matches!(error, BackupError::TooLarge(_)),
        ),
    ];
    for (what, archive, refused) in cases {
        let error = restore(&profile, &archive).unwrap_err();
        assert!(refused(&error), "{what}: {error:?}");
        assert!(inspect_backup(&archive, &supported()).is_err(), "{what}");
        assert_eq!(untouched(&profile), before, "{what} changed nothing");
    }
}

#[test]
fn a_snapshot_that_is_not_a_library_is_refused() {
    let profile = Profile::new();
    let (backup, _) = export(&profile);
    for (label, garbage) in [
        ("garbage", &b"not a database at all"[..]),
        ("short", &b"tiny"[..]),
    ] {
        let archive = with_library(&backup, label, garbage, SCHEMA_VERSION);
        assert!(
            matches!(restore(&profile, &archive), Err(BackupError::Library(_))),
            "{label}"
        );
    }
}

#[test]
fn a_failed_swap_puts_back_every_file_it_moved() {
    let profile = Profile::new();
    let (backup, _) = export(&profile);
    let library_before = fs::read(profile.library()).unwrap();
    // What an earlier restore set aside, which this one moves first.
    fs::write(
        profile.path("library.sqlite.pre-restore"),
        "earlier library",
    )
    .unwrap();
    fs::write(
        profile.path("library.sqlite.pre-restore-journal"),
        "earlier journal",
    )
    .unwrap();
    fs::write(profile.path("keymap.toml.pre-restore"), "earlier keys").unwrap();
    // Setting the settings file aside fails: its place is a full folder.
    fs::create_dir(profile.path("settings.toml.pre-restore")).unwrap();
    fs::write(profile.path("settings.toml.pre-restore/blocker"), "x").unwrap();
    let before = untouched(&profile);

    let result = restore(&profile, &backup);
    assert!(
        matches!(&result, Err(BackupError::Io { path, source })
            if path == &profile.path("settings.toml.pre-restore")
                && source.kind() == std::io::ErrorKind::IsADirectory),
        "{result:?}"
    );
    assert_eq!(untouched(&profile), before);
    assert_eq!(fs::read(profile.library()).unwrap(), library_before);
    assert_eq!(
        fs::read_to_string(profile.path("library.sqlite.pre-restore")).unwrap(),
        "earlier library"
    );
    assert_eq!(
        fs::read_to_string(profile.path("keymap.toml.pre-restore")).unwrap(),
        "earlier keys"
    );
    assert_eq!(
        fs::read_to_string(profile.path("settings.toml")).unwrap(),
        "schema_version = 1\n"
    );
}

#[test]
fn a_library_is_set_aside_with_its_own_journal_files_and_no_earlier_ones() {
    let profile = Profile::new();
    let (backup, _) = export(&profile);
    let replaced = fs::read(profile.library()).unwrap();
    // What an earlier restore set aside: a library and its journal.
    fs::write(
        profile.path("library.sqlite.pre-restore"),
        "earlier library",
    )
    .unwrap();
    fs::write(
        profile.path("library.sqlite.pre-restore-journal"),
        "earlier journal",
    )
    .unwrap();

    restore(&profile, &backup).unwrap();
    assert_eq!(
        fs::read(profile.path("library.sqlite.pre-restore")).unwrap(),
        replaced
    );
    assert!(
        !profile.path("library.sqlite.pre-restore-journal").exists(),
        "the earlier library's journal went with it"
    );
}

#[test]
fn journal_files_with_no_library_are_set_aside_alone_and_the_earlier_library_stays() {
    let profile = Profile::new();
    let (backup, _) = export(&profile);
    // An earlier restore set this library aside, and since then only a
    // journal file of some library appeared.
    fs::rename(
        profile.library(),
        profile.path("library.sqlite.pre-restore"),
    )
    .unwrap();
    let earlier = fs::read(profile.path("library.sqlite.pre-restore")).unwrap();
    fs::write(profile.path("library.sqlite-wal"), "stray").unwrap();

    restore(&profile, &backup).unwrap();
    assert_eq!(
        fs::read(profile.path("library.sqlite.pre-restore")).unwrap(),
        earlier
    );
    assert_eq!(
        fs::read_to_string(profile.path("library.sqlite-wal.pre-restore")).unwrap(),
        "stray"
    );
    assert!(!profile.path("library.sqlite-wal").exists());
    assert!(!profile.path("library.sqlite.pre-restore-wal").exists());
    assert_eq!(
        Catalog::open(&profile.library())
            .unwrap()
            .history()
            .unwrap()
            .len(),
        1
    );
}

#[cfg(unix)]
#[test]
fn a_folder_that_cannot_be_flushed_once_the_files_are_in_place_fails_neither_export_nor_restore() {
    use std::os::unix::fs::PermissionsExt as _;

    let profile = Profile::new();
    let (backup, manifest) = export(&profile);
    let current = fs::read(profile.library()).unwrap();
    fs::write(
        profile.path("library.sqlite.pre-restore"),
        "earlier library",
    )
    .unwrap();
    let folder = profile.directory.path();
    let library = profile.library();

    // Names can be made in the profile, but it cannot be opened to flush them.
    fs::set_permissions(folder, fs::Permissions::from_mode(0o300)).unwrap();
    let exported = export_backup(
        &ProfileFiles {
            library: &library,
            settings: &[],
        },
        &supported(),
        &profile.path("again.zip"),
        Timestamp(1),
    );
    let restored = restore_outcome(&profile, &backup);
    fs::set_permissions(folder, fs::Permissions::from_mode(0o700)).unwrap();

    let (exported, restored) = (exported.unwrap(), restored.unwrap());
    assert_eq!(restored.manifest, manifest);
    for unflushed in [exported.unflushed, restored.unflushed] {
        let unflushed = unflushed.unwrap();
        assert_eq!(unflushed.folder, folder);
        assert!(
            unflushed
                .to_string()
                .starts_with(&format!("{} was not flushed to disk: ", folder.display())),
            "{unflushed}"
        );
    }
    inspect_backup(&profile.path("again.zip"), &supported()).unwrap();
    assert_eq!(
        fs::read(profile.path("library.sqlite.pre-restore")).unwrap(),
        current
    );
    assert_eq!(
        Catalog::open(&profile.library())
            .unwrap()
            .history()
            .unwrap()
            .len(),
        1
    );
    let leftovers: Vec<_> = fs::read_dir(folder)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .filter(|name| name.to_string_lossy().starts_with(".leafturn-"))
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
}

/// A library that crashed in the middle of a write: its file holds part of
/// the write and its hot journal what the write replaced. Returns both with
/// the history total the library last committed.
fn crashed_library(directory: &Path) -> (Vec<u8>, Vec<u8>, i64) {
    let path = directory.join("crashed.sqlite");
    let mut catalog = Catalog::open(&path).unwrap();
    catalog
        .write(|writer| {
            for n in 0..400 {
                let book = writer.native_book(&directory.join(format!("{n}.zip")))?;
                writer.set_history(book, Some(Timestamp(n)))?;
            }
            Ok(())
        })
        .unwrap();
    drop(catalog);
    let connection = rusqlite::Connection::open(&path).unwrap();
    let committed = history_total(&connection).unwrap();
    // A small cache writes changed pages out before the commit.
    connection
        .execute_batch(
            "PRAGMA cache_size = 1; BEGIN;
             UPDATE history SET last_access = last_access + 1;
             UPDATE book SET mapped_path = json_quote(json_extract(mapped_path, '$') || '-x')
                 WHERE id % 2 = 0;",
        )
        .unwrap();
    let main = fs::read(&path).unwrap();
    let journal = fs::read(directory.join("crashed.sqlite-journal")).unwrap();
    connection.execute_batch("ROLLBACK").unwrap();
    let alone = directory.join("alone.sqlite");
    fs::write(&alone, &main).unwrap();
    assert_ne!(
        history_total(&rusqlite::Connection::open(&alone).unwrap()).ok(),
        Some(committed),
        "the file alone holds part of the write"
    );
    (main, journal, committed)
}

fn history_total(connection: &rusqlite::Connection) -> rusqlite::Result<i64> {
    connection.query_row("SELECT sum(last_access) FROM history", [], |row| row.get(0))
}

/// Opens a database file alone and returns its integrity and history total.
fn committed_state(path: &Path) -> (String, i64) {
    let connection = rusqlite::Connection::open(path).unwrap();
    let check = connection
        .query_row("PRAGMA quick_check", [], |row| row.get(0))
        .unwrap();
    (check, history_total(&connection).unwrap())
}

#[test]
fn a_library_that_crashed_mid_write_is_rolled_back_before_it_is_set_aside() {
    let profile = Profile::new();
    let (backup, _) = export(&profile);
    let scratch = tempfile::tempdir().unwrap();
    let (main, journal, committed) = crashed_library(scratch.path());
    fs::write(profile.library(), main).unwrap();
    fs::write(profile.path("library.sqlite-journal"), journal).unwrap();

    restore(&profile, &backup).unwrap();
    assert!(!profile.path("library.sqlite.pre-restore-journal").exists());
    assert_eq!(
        committed_state(&profile.path("library.sqlite.pre-restore")),
        ("ok".to_owned(), committed)
    );
}

#[test]
fn a_set_aside_library_that_crashed_mid_write_goes_back_rolled_back_when_the_swap_fails() {
    let profile = Profile::new();
    let (backup, _) = export(&profile);
    let scratch = tempfile::tempdir().unwrap();
    let (main, journal, committed) = crashed_library(scratch.path());
    fs::write(profile.path("library.sqlite.pre-restore"), main).unwrap();
    fs::write(profile.path("library.sqlite.pre-restore-journal"), journal).unwrap();
    let library = fs::read(profile.library()).unwrap();
    // Setting the settings file aside fails: its place is a full folder.
    fs::create_dir(profile.path("settings.toml.pre-restore")).unwrap();
    fs::write(profile.path("settings.toml.pre-restore/blocker"), "x").unwrap();

    let result = restore(&profile, &backup);
    assert!(
        matches!(&result, Err(BackupError::Io { path, source })
            if path == &profile.path("settings.toml.pre-restore")
                && source.kind() == std::io::ErrorKind::IsADirectory),
        "{result:?}"
    );
    assert_eq!(fs::read(profile.library()).unwrap(), library);
    assert!(!profile.path("library.sqlite.pre-restore-journal").exists());
    assert_eq!(
        committed_state(&profile.path("library.sqlite.pre-restore")),
        ("ok".to_owned(), committed)
    );
}

#[test]
fn a_restore_replaces_what_an_earlier_restore_set_aside() {
    let profile = Profile::new();
    let (backup, _) = export(&profile);
    restore(&profile, &backup).unwrap();
    fs::write(
        profile.path("settings.toml"),
        "schema_version = 1\nsecond = true\n",
    )
    .unwrap();

    restore(&profile, &backup).unwrap();
    assert_eq!(
        fs::read_to_string(profile.path("settings.toml.pre-restore")).unwrap(),
        "schema_version = 1\nsecond = true\n"
    );
    let names: Vec<_> = untouched(&profile)
        .into_iter()
        .map(|(name, _)| name)
        .collect();
    assert_eq!(
        names,
        [
            "keymap.toml",
            "keymap.toml.pre-restore",
            "library.sqlite",
            "library.sqlite.pre-restore",
            "settings.toml",
            "settings.toml.pre-restore",
        ]
    );
}

/// The archive of `backup` with `library` as its library snapshot, and a
/// manifest that gives its size, digest and the schema `version`.
fn with_library(backup: &Path, label: &str, library: &[u8], version: i32) -> PathBuf {
    let digest = sha256(library);
    tampered(
        backup,
        label,
        |manifest| {
            manifest["members"][0]["size"] = library.len().into();
            manifest["members"][0]["sha256"] = digest.into();
            manifest["schemas"]["library"] = version.into();
        },
        |name, bytes| {
            if name == "library.sqlite" {
                *bytes = library.to_vec();
            }
        },
    )
}

#[test]
fn a_snapshot_without_the_tables_of_its_schema_version_is_refused() {
    let profile = Profile::new();
    let (backup, _) = export(&profile);
    let scratch = tempfile::tempdir().unwrap();
    let shell = scratch.path().join("shell.sqlite");
    let connection = rusqlite::Connection::open(&shell).unwrap();
    connection
        .execute_batch(&format!(
            "PRAGMA application_id = 0x4c544c42; PRAGMA user_version = {SCHEMA_VERSION};
             CREATE TABLE history (anything);"
        ))
        .unwrap();
    drop(connection);
    let archive = with_library(&backup, "shell", &fs::read(&shell).unwrap(), SCHEMA_VERSION);
    let before = untouched(&profile);
    assert!(matches!(
        restore(&profile, &archive),
        Err(BackupError::Library(detail)) if detail.contains("tables")
    ));
    assert_eq!(untouched(&profile), before);
}

#[test]
fn a_foreign_check_is_rejected_before_quick_check_evaluates_it() {
    let profile = Profile::new();
    let (backup, _) = export(&profile);
    let scratch = tempfile::tempdir().unwrap();
    let library = scratch.path().join("library.sqlite");
    fs::copy(profile.library(), &library).unwrap();
    let connection = rusqlite::Connection::open(&library).unwrap();
    connection
        .execute_batch(
            "CREATE TABLE leafturn_probe (id INTEGER);
             INSERT INTO leafturn_probe (id) VALUES (1);
             PRAGMA writable_schema = ON;",
        )
        .unwrap();
    connection
        .execute(
            "UPDATE sqlite_schema SET sql = ?1 WHERE name = 'leafturn_probe'",
            ["CREATE TABLE leafturn_probe (id INTEGER, CHECK (id = 2))"],
        )
        .unwrap();
    connection
        .execute_batch("PRAGMA writable_schema = OFF;")
        .unwrap();
    drop(connection);

    let probed = rusqlite::Connection::open(&library).unwrap();
    probed
        .execute_batch("PRAGMA trusted_schema = OFF;")
        .unwrap();
    let verdict: String = probed
        .query_row("PRAGMA quick_check", [], |row| row.get(0))
        .unwrap();
    assert!(
        verdict.contains("CHECK constraint failed"),
        "quick_check would evaluate the foreign check, but reported {verdict:?}"
    );
    drop(probed);

    let archive = with_library(
        &backup,
        "foreign-check",
        &fs::read(&library).unwrap(),
        SCHEMA_VERSION,
    );
    let before = untouched(&profile);
    let error = inspect_backup(&archive, &supported()).unwrap_err();
    let BackupError::Library(detail) = error else {
        panic!("{error:?}");
    };
    assert!(detail.contains("does not hold the tables"), "{detail}");
    assert!(
        !detail.contains("CHECK constraint failed"),
        "the foreign check was evaluated: {detail}"
    );
    assert!(matches!(
        restore(&profile, &archive),
        Err(BackupError::Library(detail)) if detail.contains("does not hold the tables")
    ));
    assert_eq!(untouched(&profile), before);
}

#[test]
fn too_many_or_too_large_settings_are_refused() {
    let profile = Profile::new();
    let (backup, _) = export(&profile);
    let before = untouched(&profile);
    let same = |_: &str, _: &mut Vec<u8>| {};
    let excessive = tampered(
        &backup,
        "too many settings",
        |manifest| {
            let member = manifest["members"][1].clone();
            for index in 0..255 {
                let mut extra = member.clone();
                extra["name"] = format!("settings/extra{index}.toml").into();
                extra["size"] = 1.into();
                manifest["members"].as_array_mut().unwrap().push(extra);
            }
        },
        same,
    );
    let oversized = tampered(
        &backup,
        "oversized settings",
        |manifest| {
            for index in 0..5 {
                let mut extra = manifest["members"][1].clone();
                extra["name"] = format!("settings/bulk{index}.toml").into();
                extra["size"] = (15_u64 << 20).into();
                manifest["members"].as_array_mut().unwrap().push(extra);
            }
        },
        same,
    );
    for archive in [&excessive, &oversized] {
        let error = inspect_backup(archive, &supported()).unwrap_err();
        assert!(
            matches!(error, BackupError::TooLarge(ref name) if name == "settings"),
            "{error:?}"
        );
        assert!(matches!(
            restore(&profile, archive),
            Err(BackupError::TooLarge(name)) if name == "settings"
        ));
    }
    assert_eq!(untouched(&profile), before);

    let names: Vec<String> = (0..257).map(|index| format!("s{index}.toml")).collect();
    let paths: Vec<PathBuf> = names
        .iter()
        .map(|name| {
            let path = profile.path(name);
            fs::write(&path, "x").unwrap();
            path
        })
        .collect();
    let listed: Vec<(&str, &Path)> = names
        .iter()
        .zip(&paths)
        .map(|(name, path)| (name.as_str(), path.as_path()))
        .collect();
    let library = profile.library();
    let exported = export_backup(
        &ProfileFiles {
            library: &library,
            settings: &listed,
        },
        &supported(),
        &profile.path("many.zip"),
        Timestamp(1),
    );
    assert!(
        matches!(exported, Err(BackupError::TooLarge(ref name)) if name == "settings"),
        "{exported:?}"
    );
    assert!(!profile.path("many.zip").exists());

    let bulky = profile.path("bulky.toml");
    fs::File::create(&bulky)
        .unwrap()
        .set_len((64 << 20) + 1)
        .unwrap();
    let exported = export_backup(
        &ProfileFiles {
            library: &library,
            settings: &[("bulky.toml", bulky.as_path())],
        },
        &supported(),
        &profile.path("bulky.zip"),
        Timestamp(1),
    );
    assert!(
        matches!(exported, Err(BackupError::TooLarge(ref name)) if name == "settings"),
        "{exported:?}"
    );
    assert!(!profile.path("bulky.zip").exists());
}

#[test]
fn duplicate_settings_names_and_paths_are_refused() {
    let profile = Profile::new();
    let library = profile.library();
    let settings = profile.path("settings.toml");
    let keymap = profile.path("keymap.toml");
    let before = untouched(&profile);
    let (backup, _) = export(&profile);
    let cases: Vec<(&str, Vec<(&str, &Path)>)> = vec![
        (
            "the same name twice",
            vec![
                ("settings.toml", settings.as_path()),
                ("settings.toml", keymap.as_path()),
            ],
        ),
        (
            "two names for one path",
            vec![
                ("settings.toml", settings.as_path()),
                ("keymap.toml", settings.as_path()),
            ],
        ),
        (
            "a settings file at the library path",
            vec![("settings.toml", library.as_path())],
        ),
    ];
    for (what, listed) in cases {
        let exported = export_backup(
            &ProfileFiles {
                library: &library,
                settings: &listed,
            },
            &supported(),
            &profile.path("dup.zip"),
            Timestamp(1),
        );
        assert!(
            matches!(exported, Err(BackupError::SettingsName(_))),
            "{what}: {exported:?}"
        );
        let restored = restore_backup(
            &backup,
            &ProfileFiles {
                library: &library,
                settings: &listed,
            },
            &supported(),
        );
        assert!(
            matches!(restored, Err(BackupError::SettingsName(_))),
            "{what}: {restored:?}"
        );
        assert!(!profile.path("dup.zip").exists(), "{what}");
    }
    assert_eq!(untouched(&profile), before);
}

#[test]
fn a_snapshot_in_wal_mode_is_checked_and_restored_without_wal_files() {
    // The write and read format versions of a database in WAL mode, and a
    // header that asks for WAL only to read, which SQLite honours as well.
    for versions in [[2, 2], [1, 2]] {
        let profile = Profile::new();
        let (backup, _) = export(&profile);
        let mut library = members(&backup).remove(0).1;
        library[18..20].copy_from_slice(&versions);
        let before = untouched(&profile);
        let misdated = with_library(&backup, "misdated", &library, SCHEMA_VERSION - 1);
        assert!(matches!(
            restore(&profile, &misdated),
            Err(BackupError::Library(_))
        ));
        assert_eq!(
            untouched(&profile),
            before,
            "{versions:?}: a refused check leaves nothing"
        );

        let wal = with_library(&backup, "wal", &library, SCHEMA_VERSION);
        restore(&profile, &wal).unwrap();
        let names: Vec<_> = untouched(&profile)
            .into_iter()
            .map(|(name, _)| name)
            .filter(|name| name.starts_with("library") || name.starts_with(".leafturn"))
            .collect();
        assert_eq!(
            names,
            ["library.sqlite", "library.sqlite.pre-restore"],
            "{versions:?}"
        );
        let restored = fs::read(profile.library()).unwrap();
        assert_eq!(restored[18..20], [1, 1], "{versions:?}");
        assert_eq!(
            Catalog::open(&profile.library())
                .unwrap()
                .history()
                .unwrap()
                .len(),
            1
        );
    }
}

/// Writes `members` as an archive beside `backup`, the member named
/// `link` as a symbolic link rather than a file.
fn rebuilt(
    backup: &Path,
    label: &str,
    members: &[(String, Vec<u8>)],
    link: Option<&str>,
) -> PathBuf {
    let path = backup.with_file_name(format!("{label}.zip"));
    let mut writer = ZipWriter::new(fs::File::create(&path).unwrap());
    for (name, contents) in members {
        if Some(name.as_str()) == link {
            writer
                .add_symlink(name, "elsewhere", SimpleFileOptions::default())
                .unwrap();
        } else {
            writer
                .start_file(name, SimpleFileOptions::default())
                .unwrap();
            writer.write_all(contents).unwrap();
        }
    }
    writer.finish().unwrap();
    path
}

#[test]
fn an_archive_that_is_not_a_whole_backup_is_refused() {
    let profile = Profile::new();
    let (backup, _) = export(&profile);
    let before = untouched(&profile);
    let stored = members(&backup);
    let without = |name: &str| -> Vec<(String, Vec<u8>)> {
        stored
            .iter()
            .filter(|(member, _)| member != name)
            .cloned()
            .collect()
    };
    let with_manifest = |bytes: Vec<u8>| -> Vec<(String, Vec<u8>)> {
        let mut members = without("manifest.json");
        members.push(("manifest.json".into(), bytes));
        members
    };
    let mut manifest: serde_json::Value = serde_json::from_slice(&stored[3].1).unwrap();
    manifest["members"].as_array_mut().unwrap().remove(0);
    let unlisted_library = {
        let mut members = without("manifest.json");
        members.retain(|(name, _)| name != "library.sqlite");
        members.push((
            "manifest.json".into(),
            serde_json::to_vec(&manifest).unwrap(),
        ));
        members
    };
    let mut padded: serde_json::Value = serde_json::from_slice(&stored[3].1).unwrap();
    padded["padding"] = "x".repeat(1 << 20).into();
    let mut unversioned: serde_json::Value = serde_json::from_slice(&stored[3].1).unwrap();
    unversioned["schemas"]
        .as_object_mut()
        .unwrap()
        .remove("library");

    let cases: Vec<Refusal> = vec![
        (
            "no manifest",
            rebuilt(&backup, "no-manifest", &without("manifest.json"), None),
            |error| matches!(error, BackupError::Format(_)),
        ),
        (
            "a manifest that is not JSON",
            rebuilt(
                &backup,
                "not-json",
                &with_manifest(b"{ nope".to_vec()),
                None,
            ),
            |error| matches!(error, BackupError::Format(_)),
        ),
        (
            "an oversized manifest",
            rebuilt(
                &backup,
                "padded",
                &with_manifest(serde_json::to_vec(&padded).unwrap()),
                None,
            ),
            |error| matches!(error, BackupError::TooLarge(name) if name == "manifest.json"),
        ),
        (
            "no library schema",
            rebuilt(
                &backup,
                "unversioned",
                &with_manifest(serde_json::to_vec(&unversioned).unwrap()),
                None,
            ),
            |error| matches!(error, BackupError::Format(_)),
        ),
        (
            "no library",
            rebuilt(&backup, "no-library", &unlisted_library, None),
            |error| matches!(error, BackupError::Members(_)),
        ),
        (
            "a member that is a link",
            rebuilt(&backup, "link", &stored, Some("settings/settings.toml")),
            |error| matches!(error, BackupError::UnsafeName(name) if name == "settings/settings.toml"),
        ),
    ];
    for (what, archive, refused) in cases {
        let error = restore(&profile, &archive).unwrap_err();
        assert!(refused(&error), "{what}: {error:?}");
        assert!(inspect_backup(&archive, &supported()).is_err(), "{what}");
        assert_eq!(untouched(&profile), before, "{what} changed nothing");
    }
}

#[test]
fn a_settings_file_this_profile_does_not_have_is_not_restored() {
    let profile = Profile::new();
    let (backup, _) = export(&profile);
    let before = untouched(&profile);
    let library = profile.library();
    let settings = profile.path("settings.toml");
    let refused = restore_backup(
        &backup,
        &ProfileFiles {
            library: &library,
            settings: &[("settings.toml", &settings)],
        },
        &supported(),
    );
    assert!(matches!(refused, Err(BackupError::Members(_))));
    assert_eq!(untouched(&profile), before);
}

#[test]
fn a_snapshot_of_another_sqlite_database_is_refused() {
    let profile = Profile::new();
    let (backup, _) = export(&profile);
    let scratch = tempfile::tempdir().unwrap();
    let foreign = scratch.path().join("foreign.sqlite");
    let connection = rusqlite::Connection::open(&foreign).unwrap();
    connection
        .execute_batch(&format!(
            "PRAGMA user_version = {SCHEMA_VERSION}; CREATE TABLE other (x);"
        ))
        .unwrap();
    drop(connection);
    let bytes = fs::read(&foreign).unwrap();
    let digest = sha256(&bytes);
    let archive = tampered(
        &backup,
        "foreign",
        |manifest| {
            manifest["members"][0]["size"] = bytes.len().into();
            manifest["members"][0]["sha256"] = digest.clone().into();
        },
        |name, contents| {
            if name == "library.sqlite" {
                contents.clone_from(&bytes);
            }
        },
    );
    assert!(matches!(
        restore(&profile, &archive),
        Err(BackupError::Library(detail)) if detail.contains("application ID")
    ));
}
