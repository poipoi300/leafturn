//! The profile files carried by the app's library backup commands.

use std::{collections::BTreeMap, fs, path::Path};

use lt_catalog::{
    backup::{BackupOutcome, ProfileFiles, export_backup, restore_backup},
    file_ops::publish_directory,
    journal::now,
    store::Catalog,
};
use lt_layout::persist::{ACTIVE_FILE, LayoutStore};
use lt_settings::neeview::apply::{IMPORT_STATE_FILE, IMPORT_STATE_SCHEMA_VERSION, ProfileTarget};

const ACTIVE_BACKUP_FILE: &str = concat!("workspace.toml", ".bak");

pub(super) fn export(
    profile: &ProfileTarget,
    archive: &Path,
) -> Result<(), Box<dyn std::error::Error>> {
    let result = with_files(profile, |files| {
        export_backup(files, &schemas(), archive, now())
    })?;
    report(result);
    Ok(())
}

pub(super) fn restore(directory: &Path, archive: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let parent = directory
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    #[cfg(unix)]
    let staging = {
        use std::os::unix::fs::PermissionsExt as _;
        tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir_in(parent)?
    };
    #[cfg(not(unix))]
    let staging = tempfile::tempdir_in(parent)?;
    let profile = ProfileTarget::single(staging.path());
    fs::create_dir(profile.layouts_dir())?;
    let result = with_files(&profile, |files| restore_backup(archive, files, &schemas()))?;
    // Upgrade the verified copy while its path is still private, so read-only
    // commands can open it immediately. Keep the migration's backup beside it.
    drop(Catalog::open(&profile.library_path())?);
    publish_directory(staging.path(), directory)
        .map_err(|error| format!("{}: {error}", directory.display()))?;
    let _ = staging.keep();
    report(result);
    #[cfg(unix)]
    if let Err(error) = fs::File::open(parent).and_then(|directory| directory.sync_all()) {
        eprintln!("{} was not flushed to disk: {error}", parent.display());
    }
    Ok(())
}

fn with_files<T>(profile: &ProfileTarget, action: impl FnOnce(&ProfileFiles<'_>) -> T) -> T {
    let library = profile.library_path();
    let workspace = profile.workspace_path();
    let previous_workspace = LayoutStore::backup_path(&workspace);
    let files = [
        ("settings.toml", profile.settings_path()),
        (
            "settings.toml.previous",
            profile.config_dir.join("settings.toml.previous"),
        ),
        ("keymap.toml", profile.keymap_path()),
        (
            "keymap.toml.previous",
            profile.config_dir.join("keymap.toml.previous"),
        ),
        (IMPORT_STATE_FILE, profile.import_state_path()),
        (ACTIVE_FILE, workspace),
        (ACTIVE_BACKUP_FILE, previous_workspace),
    ];
    action(&ProfileFiles {
        library: &library,
        settings: &files.each_ref().map(|(name, path)| (*name, path.as_path())),
    })
}

fn schemas() -> BTreeMap<String, u32> {
    BTreeMap::from([
        (
            "settings.toml".into(),
            u32::try_from(lt_settings::native::SCHEMA_VERSION).expect("settings schema fits u32"),
        ),
        (
            "keymap.toml".into(),
            u32::try_from(lt_input::keymap_file::SCHEMA_VERSION).expect("keymap schema fits u32"),
        ),
        (IMPORT_STATE_FILE.into(), IMPORT_STATE_SCHEMA_VERSION),
        (ACTIVE_FILE.into(), lt_layout::persist::SCHEMA),
    ])
}

fn report(result: BackupOutcome) {
    if let Some(warning) = result.unflushed {
        eprintln!("{warning}");
    }
}
