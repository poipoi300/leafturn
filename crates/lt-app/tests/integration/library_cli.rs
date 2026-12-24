//! Drive library commands through the installed application's headless entry point.

use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

use lt_catalog::{
    library::Timestamp,
    playlist::{PlaylistFile, PlaylistFileItem},
    store::Catalog,
};
use lt_core::locator::{OccurrenceLocator, PageEvidence, PageLocator, PageSelector, RootLocator};

fn app(home: &Path) -> Command {
    let mut app = Command::new(env!("CARGO_BIN_EXE_lt-app"));
    app.env_clear()
        .envs(std::env::vars_os().filter(|(key, _)| key == "LLVM_PROFILE_FILE"))
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("APPDATA", home)
        .env("XDG_CONFIG_HOME", home.join("config"))
        .env("XDG_DATA_HOME", home.join("data"));
    app
}

fn run(home: &Path, profile: &Path, args: &[&str]) -> Output {
    app(home)
        .args(["library", "--profile"])
        .arg(profile)
        .args(args)
        .output()
        .unwrap()
}

fn playlist_with(names: &[&str]) -> PlaylistFile {
    PlaylistFile::new(
        names
            .iter()
            .map(|name| PlaylistFileItem {
                path: r"C:\Books\comic.cbz\001.png".into(),
                name: Some((*name).into()),
                invalid: false,
            })
            .collect(),
    )
}

fn success(result: Output) -> String {
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    String::from_utf8(result.stdout).unwrap()
}

#[test]
fn bookmark_folders_require_opt_in_and_are_searchable() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    let profile = home.join("profile");
    let call = |args: &[&str]| run(home, &profile, args);

    for args in [&["search", "manga"][..], &["bookmark-folder", "Manga"]] {
        assert!(!call(args).status.success());
        assert!(!profile.exists());
    }
    let parent = success(call(&["bookmark-folder", "Manga", "--apply"]));
    let parent = parent.trim();
    let book = home.join("Sample Comic.cbz");
    fs::write(&book, "synthetic book").unwrap();
    let put = || {
        call(&[
            "bookmark-add",
            book.to_str().unwrap(),
            "--parent",
            parent,
            "--apply",
        ])
    };
    assert_eq!(success(put()), success(put()));
    let children = success(call(&["bookmarks", "--parent", parent]));
    assert_eq!(children.lines().count(), 1);
    assert!(children.contains("Sample Comic.cbz"));
    assert!(success(call(&["search", "manga"])).contains("Manga"));
    assert!(success(call(&["search", "sample comic"])).contains("Sample Comic.cbz"));
}

#[test]
fn playlists_keep_duplicates_and_require_explicit_replacement() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    let profile = home.join("profile");
    let library = profile.join("library.sqlite");
    let input = home.join("input.nvpls");
    let output = home.join("output.nvpls");
    let call = |args: &[&str]| run(home, &profile, args);
    let import = [
        "playlist-import",
        input.to_str().unwrap(),
        "comic.nvpls",
        "--apply",
    ];
    let export = [
        "playlist-export",
        "comic.nvpls",
        output.to_str().unwrap(),
        "--apply",
    ];
    let original = playlist_with(&["First occurrence", "Second occurrence"]);
    fs::write(&input, original.to_bytes()).unwrap();
    assert!(!call(&import[..3]).status.success());
    assert!(!profile.exists());
    let id = success(call(&import));
    assert!(success(call(&["playlists"])).contains("2\t\"comic.nvpls\""));
    assert!(success(call(&["search", "second occurrence"])).contains("Second occurrence"));

    assert!(!call(&export[..3]).status.success());
    assert!(!output.exists());
    success(call(&export));
    let original_export = fs::read(&output).unwrap();
    let exported = PlaylistFile::parse(&original_export).unwrap();
    assert_eq!(exported, original);
    assert!(!call(&export).status.success());
    assert_eq!(fs::read(&output).unwrap(), original_export);

    let entries = || {
        let catalog = Catalog::open_read_only(&library).unwrap();
        let id = catalog.find_playlist("comic.nvpls").unwrap().unwrap();
        catalog.playlist_entries(id).unwrap()
    };
    let repeated = entries();
    assert_ne!(repeated[0].id, repeated[1].id);
    assert_eq!(repeated[0].decode_identity(), repeated[1].decode_identity());
    let book = home.join("comic.png");
    fs::write(&book, "synthetic page").unwrap();
    let stamp = lt_source::FileSource::path_stamp(&book).unwrap();
    let locator = PageLocator {
        root: RootLocator {
            path: book.clone(),
            stamp,
        },
        occurrence: OccurrenceLocator {
            selector: PageSelector::Loose,
            evidence: PageEvidence::File(stamp),
        },
    };
    Catalog::open(&library)
        .unwrap()
        .write(|writer| {
            let book = writer.native_book(&book)?;
            writer.set_page_mark(repeated[1].id, book, &locator, Timestamp(10))
        })
        .unwrap();
    let before = entries();
    assert!(before[1].mark.is_some());
    let changed = playlist_with(&["Replacement"]);
    fs::write(&input, changed.to_bytes()).unwrap();
    assert!(!call(&import).status.success());
    assert_eq!(entries(), before);
    let mut replace = import.to_vec();
    replace.push("--replace");
    let mut invalid = playlist_with(&["Temporary", "Broken"]);
    invalid.items[1].path.clear();
    fs::write(&input, invalid.to_bytes()).unwrap();
    assert!(!call(&replace).status.success());
    assert_eq!(entries(), before);
    fs::write(&input, changed.to_bytes()).unwrap();
    assert_eq!(success(call(&replace)), id);
    assert_eq!(entries()[0].name.as_deref(), Some("Replacement"));
    assert_eq!(entries().len(), 1);
}

#[test]
fn oversized_playlists_are_refused_before_opening_the_profile() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    let input = home.join("huge.nvpls");
    let limit = lt_settings::neeview::source::Limits::default().file_bytes;
    fs::File::create(&input)
        .unwrap()
        .set_len(limit + 1)
        .unwrap();
    let profile = home.join("new");
    let result = run(
        home,
        &profile,
        &[
            "playlist-import",
            input.to_str().unwrap(),
            "huge.nvpls",
            "--apply",
        ],
    );
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("playlist limit"));
    assert!(!profile.exists());
}

#[test]
fn a_session_lock_blocks_writes_but_not_search() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    let profile = home.join("profile");
    let call = |args: &[&str]| run(home, &profile, args);
    success(call(&["bookmark-folder", "Manga", "--apply"]));
    let lock = fs::File::options()
        .write(true)
        .open(profile.join("neeview-import-session.lock"))
        .unwrap();
    lock.try_lock().unwrap();
    let refused = call(&["bookmark-folder", "Other", "--apply"]);
    assert!(!refused.status.success());
    assert!(String::from_utf8_lossy(&refused.stderr).contains("profile lock"));
    assert!(success(call(&["search", "manga"])).contains("Manga"));
    assert!(success(call(&["search", "other"])).is_empty());
}

/// A link planted at the profile lock stops a write, says how to recover,
/// and the file it points to is never made.
#[cfg(target_os = "linux")]
#[test]
fn a_symlink_at_the_profile_lock_is_refused() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    let profile = home.join("profile");
    fs::create_dir(&profile).unwrap();
    let elsewhere = home.join("elsewhere");
    let lock = profile.join("neeview-import-session.lock");
    std::os::unix::fs::symlink(&elsewhere, &lock).unwrap();
    let refused = run(home, &profile, &["bookmark-folder", "Manga", "--apply"]);
    assert!(!refused.status.success());
    let message = String::from_utf8_lossy(&refused.stderr);
    assert!(message.contains(&lock.display().to_string()), "{message}");
    assert!(message.contains("Remove the link"), "{message}");
    assert!(!elsewhere.exists());
    assert!(!profile.join("library.sqlite").exists());
}

#[cfg(target_os = "linux")]
#[test]
fn native_commands_use_the_configuration_lock_and_the_data_catalog() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    let config = home.join("config/leafturn");
    fs::create_dir_all(&config).unwrap();
    let lock = fs::File::create(config.join("neeview-import-session.lock")).unwrap();
    lock.try_lock().unwrap();
    let args = [
        "library",
        "--native",
        "bookmark-folder",
        "Comics",
        "--apply",
    ];
    assert!(!app(home).args(args).output().unwrap().status.success());
    let library = home.join("data/leafturn/library.sqlite");
    assert!(!library.exists());
    let alias = library.parent().unwrap();
    let refused = run(home, alias, &["bookmark-folder", "Other", "--apply"]);
    assert!(!refused.status.success());
    assert!(String::from_utf8_lossy(&refused.stderr).contains("Use --native"));
    assert!(!alias.exists());
    drop(lock);
    success(app(home).args(args).output().unwrap());
    assert!(library.is_file());
    assert!(!config.join("library.sqlite").exists());
    let unresolved_alias = alias.join("missing/..");
    let refused = run(
        home,
        &unresolved_alias,
        &["bookmark-folder", "Unexpected", "--apply"],
    );
    assert!(!refused.status.success());
    assert!(!alias.join("missing").exists());
    assert!(
        success(
            app(home)
                .args(["library", "--native", "search", "comics"])
                .output()
                .unwrap()
        )
        .contains("Comics")
    );
    let archive = home.join("profile.zip");
    let refused = app(home)
        .args([
            "library",
            "--native",
            "backup-restore",
            archive.to_str().unwrap(),
            "--apply",
        ])
        .output()
        .unwrap();
    assert!(!refused.status.success());
    assert!(String::from_utf8_lossy(&refused.stderr).contains("requires --profile"));
}

#[test]
fn reader_flags_cannot_select_a_different_library_for_an_operation() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    let profile = home.join("profile");
    for prefix in [
        &["--portable"][..],
        &["--settings", "other.toml"],
        &["--library", "other.sqlite"],
    ] {
        let outcome = app(home)
            .args(prefix)
            .args(["library", "--profile"])
            .arg(&profile)
            .args(["bookmark-folder", "Manga", "--apply"])
            .output()
            .unwrap();
        assert!(!outcome.status.success());
        assert!(String::from_utf8_lossy(&outcome.stderr).contains("Put library options after"));
        assert!(!profile.exists());
    }
}

#[test]
fn backup_round_trip_restores_the_library_and_settings_into_a_new_profile() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    let source = home.join("source");
    let target = home.join("restored");
    let archive = home.join("profile.zip");
    let input = home.join("source.nvpls");
    let folder = success(run(home, &source, &["bookmark-folder", "Manga", "--apply"]));
    let child = success(run(
        home,
        &source,
        &[
            "bookmark-folder",
            "Series",
            "--parent",
            folder.trim(),
            "--apply",
        ],
    ));
    fs::write(&input, playlist_with(&["First", "Again"]).to_bytes()).unwrap();
    success(run(
        home,
        &source,
        &[
            "playlist-import",
            input.to_str().unwrap(),
            "comic.nvpls",
            "--apply",
        ],
    ));
    let settings = lt_settings::native::NativeSettings::default()
        .to_toml()
        .unwrap();
    fs::write(source.join("settings.toml"), &settings).unwrap();
    lt_settings::keymap::KeymapFile::new(source.join("keymap.toml"))
        .save(&lt_input::Overrides::default())
        .unwrap();
    fs::write(source.join("settings.toml.previous"), &settings).unwrap();
    fs::create_dir(source.join("layouts")).unwrap();
    let workspace = lt_layout::persist::dump_active(lt_layout::Preset::NeeViewClassic).unwrap();
    fs::write(source.join("layouts/workspace.toml"), &workspace).unwrap();

    let export = ["backup-export", archive.to_str().unwrap(), "--apply"];
    let restore = ["backup-restore", archive.to_str().unwrap(), "--apply"];
    assert!(!run(home, &source, &export[..2]).status.success());
    assert!(!archive.exists());
    success(run(home, &source, &export));
    assert!(!run(home, &target, &restore[..2]).status.success());
    assert!(!target.exists());
    success(run(home, &target, &restore));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        assert_eq!(
            fs::metadata(&target).unwrap().permissions().mode() & 0o077,
            0
        );
    }

    let listing = success(run(
        home,
        &target,
        &["bookmarks", "--parent", folder.trim()],
    ));
    assert_eq!(listing, format!("{}\tfolder\t\"Series\"\n", child.trim()));
    assert_eq!(
        success(run(home, &target, &["playlists"])),
        "2\t\"comic.nvpls\"\n"
    );
    for name in [
        "settings.toml",
        "keymap.toml",
        "settings.toml.previous",
        "layouts/workspace.toml",
    ] {
        assert_eq!(
            fs::read(target.join(name)).unwrap(),
            fs::read(source.join(name)).unwrap()
        );
    }

    assert!(!run(home, &target, &restore).status.success());
    assert_eq!(
        success(run(
            home,
            &target,
            &["bookmarks", "--parent", folder.trim()]
        )),
        listing
    );
    let empty = home.join("empty");
    fs::create_dir(&empty).unwrap();
    assert!(!run(home, &empty, &restore).status.success());
    assert_eq!(fs::read_dir(&empty).unwrap().count(), 0);
    let invalid = home.join("invalid.zip");
    let absent = home.join("absent");
    fs::write(&invalid, "not a ZIP").unwrap();
    assert!(
        !run(
            home,
            &absent,
            &["backup-restore", invalid.to_str().unwrap(), "--apply"]
        )
        .status
        .success()
    );
    assert!(!absent.exists());
}

#[test]
fn restoring_a_version_three_backup_migrates_the_copy_before_publication() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    let source = home.join("legacy");
    let target = home.join("restored");
    let archive = home.join("backup.zip");
    fs::create_dir(&source).unwrap();
    let path = source.join("library.sqlite");
    let legacy = rusqlite::Connection::open(&path).unwrap();
    for migration in [
        include_str!("../../../lt-catalog/src/store/v1.sql"),
        include_str!("../../../lt-catalog/src/store/v2.sql"),
        include_str!("../../../lt-catalog/src/store/v3.sql"),
    ] {
        legacy.execute_batch(migration).unwrap();
    }
    legacy
        .pragma_update(None, "application_id", u32::from_be_bytes(*b"LTLB"))
        .unwrap();
    legacy.pragma_update(None, "user_version", 3).unwrap();
    legacy
        .execute(
            "INSERT INTO bookmark_node (position, name) VALUES (0, 'Legacy folder')",
            [],
        )
        .unwrap();
    drop(legacy);

    success(run(
        home,
        &source,
        &["backup-export", archive.to_str().unwrap(), "--apply"],
    ));
    assert!(!run(home, &source, &["bookmarks"]).status.success());
    assert!(!source.join("library.sqlite.v3.previous").exists());
    success(run(
        home,
        &target,
        &["backup-restore", archive.to_str().unwrap(), "--apply"],
    ));
    assert!(success(run(home, &target, &["bookmarks"])).contains("Legacy folder"));
    assert!(target.join("library.sqlite.v3.previous").is_file());
}
