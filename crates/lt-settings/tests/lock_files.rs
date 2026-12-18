//! The lock files a settings save, a keymap save and a NeeView import take
//! beside the files they change. In a shared profile directory another user
//! who could open one could hold it and stall every save, so each is this
//! user's alone, and a link planted at one is refused.

#![cfg(unix)]

use std::fs;
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};

use lt_command::Preset;
use lt_input::Overrides;
use lt_settings::keymap::KeymapFile;
use lt_settings::native::{NativeSettings, SettingsFile};
use lt_settings::neeview::apply::{ProfileTarget, apply_to_profile};
use lt_settings::neeview::dry_run;
use lt_settings::neeview::paths::{PathMap, PathStyle};
use lt_settings::neeview::schema::Schema;
use lt_settings::neeview::source::Profile;

fn lock_of(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".lock");
    name.into()
}

/// A lock file an earlier build left under the usual umask.
fn plant_loose(lock: &Path) {
    fs::write(lock, "").unwrap();
    fs::set_permissions(lock, fs::Permissions::from_mode(0o644)).unwrap();
}

fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().mode() & 0o7777
}

#[test]
fn a_settings_save_leaves_its_lock_file_private() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("settings.toml");
    let lock = lock_of(&path);
    plant_loose(&lock);
    SettingsFile::new(&path)
        .save(&NativeSettings::default())
        .unwrap();
    assert_eq!(mode(&lock), 0o600);
    // A save that makes the lock file makes it private.
    fs::remove_file(&lock).unwrap();
    SettingsFile::new(&path)
        .save(&NativeSettings::default())
        .unwrap();
    assert_eq!(mode(&lock), 0o600);
}

#[test]
fn a_keymap_save_leaves_its_lock_file_private() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("keymap.toml");
    let lock = lock_of(&path);
    plant_loose(&lock);
    KeymapFile::new(&path)
        .save(&Overrides::new(Preset::default()))
        .unwrap();
    assert_eq!(mode(&lock), 0o600);
}

#[test]
fn a_neeview_import_leaves_its_lock_files_private() {
    let directory = tempfile::tempdir().unwrap();
    let target = ProfileTarget::single(directory.path());
    let locks = [
        lock_of(&target.settings_path()),
        lock_of(&target.keymap_path()),
        lock_of(&target.import_state_path()),
    ];
    for lock in &locks {
        plant_loose(lock);
    }
    let profile = Profile::from_files([(
        "UserSetting.json".into(),
        br#"{"Format":"NeeView/46.3.0"}"#.to_vec(),
    )]);
    let plan = dry_run(
        &profile,
        Schema::neeview_46_3(),
        &PathMap::new(PathStyle::native()),
        None,
    )
    .unwrap();
    assert!(apply_to_profile(&plan, &target).unwrap().settings_written);
    for lock in &locks {
        assert_eq!(mode(lock), 0o600, "{}", lock.display());
    }
}

/// Plants a symlink at `lock` to a file that does not exist yet.
fn plant_link(directory: &Path, lock: &Path) -> PathBuf {
    let elsewhere = directory.join("elsewhere");
    std::os::unix::fs::symlink(&elsewhere, lock).unwrap();
    elsewhere
}

/// The refusal names the link, so its user can remove it, and nothing is
/// made where it points.
#[test]
fn a_link_at_the_settings_lock_file_is_refused_and_named() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("settings.toml");
    let lock = lock_of(&path);
    let elsewhere = plant_link(directory.path(), &lock);
    let error = SettingsFile::new(&path)
        .save(&NativeSettings::default())
        .unwrap_err()
        .to_string();
    assert!(error.contains(&lock.display().to_string()), "{error}");
    assert!(error.contains("symbolic link"), "{error}");
    assert!(!elsewhere.exists());
    assert!(!path.exists());
}

#[test]
fn a_link_at_an_import_lock_file_is_refused_and_named() {
    let directory = tempfile::tempdir().unwrap();
    let target = ProfileTarget::single(directory.path());
    let lock = lock_of(&target.settings_path());
    let elsewhere = plant_link(directory.path(), &lock);
    let plan = dry_run(
        &Profile::from_files([]),
        Schema::neeview_46_3(),
        &PathMap::new(PathStyle::native()),
        None,
    )
    .unwrap();
    let error = apply_to_profile(&plan, &target).unwrap_err().to_string();
    assert!(error.contains(&lock.display().to_string()), "{error}");
    assert!(error.contains("symbolic link"), "{error}");
    assert!(!elsewhere.exists());
}
