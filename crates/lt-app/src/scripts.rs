//! The profile's reviewed Luau scripts (RFC 0009). Linux confines the
//! script worker, so the registry exists there when the worker is found.

use gpui_kit::{App, Entity};
use lt_platform::profile::Profile;
use lt_ui::reader::scripts::ScriptsModel;

/// The variable that names the script worker, for development builds.
const WORKER_VARIABLE: &str = "LEAFTURN_SCRIPT_WORKER";
const WORKER: &str = "lt-script-worker";

/// Shares `profile`'s scripts with every reader window opened afterwards,
/// read from its scripts folder and run by the script worker. Without a
/// worker there is no registry and the settings window says why.
pub(crate) fn install(profile: &Profile, cx: &mut App) {
    install_with(
        std::env::var_os(WORKER_VARIABLE),
        std::env::current_exe(),
        profile,
        cx,
    );
}

fn install_with(
    configured: Option<std::ffi::OsString>,
    current_exe: std::io::Result<std::path::PathBuf>,
    profile: &Profile,
    cx: &mut App,
) -> Option<Entity<ScriptsModel>> {
    let program = crate::sidecar_program(configured, current_exe, WORKER)?;
    let shown = program.display().to_string();
    ScriptsModel::install(
        program,
        profile.scripts_directory(),
        profile.script_reviews_path(),
        cx,
    )
    .inspect_err(|error| {
        eprintln!("Scripts are off: {shown} cannot be the script worker — {error}")
    })
    .ok()
}

#[cfg(test)]
mod tests {
    use gpui_kit::TestApp;
    use lt_platform::profile::{Environment, Os, ProfileMode};

    use super::*;

    fn profile(directory: &std::path::Path) -> Profile {
        Profile::resolve(
            ProfileMode::Portable,
            &Environment {
                os: Os::current(),
                home: None,
                xdg_config_home: None,
                xdg_data_home: None,
                app_data: None,
                executable_directory: Some(directory.to_path_buf()),
            },
        )
        .unwrap()
    }

    #[test]
    fn reader_windows_opened_after_the_install_take_the_scripts() {
        let directory = tempfile::tempdir().unwrap();
        let profile = profile(directory.path());
        let args = crate::arguments().try_get_matches_from(["lt-app"]).unwrap();
        // Without a profile the launch installs no scripts, whatever the
        // environment names as the worker.
        let launch = crate::book_open::ReaderLaunch::from_args_with(&args, None).unwrap();
        let book = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/kill-test/sample.cbz");
        let mut app = TestApp::new();
        app.update(|cx| launch.bind_open(cx));
        assert!(app.read(|cx| ScriptsModel::global(cx).is_none()));
        let plain = app
            .update(|cx| crate::open_window(book.clone(), launch.clone(), cx))
            .unwrap();
        let program = std::env::current_exe().unwrap();
        app.update(|cx| {
            install_with(
                Some(program.into_os_string()),
                Ok(Default::default()),
                &profile,
                cx,
            )
        })
        .unwrap();
        let scripted = app
            .update(|cx| crate::open_window(book, launch, cx))
            .unwrap();
        app.update(|cx| {
            assert!(!plain.read(cx).unwrap().has_scripts());
            assert!(scripted.read(cx).unwrap().has_scripts());
        });
    }

    #[test]
    fn scripts_need_the_worker_and_use_the_profile_folders() {
        let directory = tempfile::tempdir().unwrap();
        let profile = profile(directory.path());
        let mut app = TestApp::new();
        let missing =
            app.update(|cx| install_with(None, Ok(directory.path().join("lt-app")), &profile, cx));
        assert!(missing.is_none());
        assert!(app.read(|cx| ScriptsModel::global(cx).is_none()));
        let program = std::env::current_exe().unwrap();
        let installed = app
            .update(|cx| {
                install_with(
                    Some(program.into_os_string()),
                    Ok(Default::default()),
                    &profile,
                    cx,
                )
            })
            .unwrap();
        app.run_until_parked();
        app.read(|cx| {
            let model = installed.read(cx);
            assert_eq!(model.folder(), Some(profile.scripts_directory().as_path()));
            assert_eq!(
                model.reviews_file(),
                Some(profile.script_reviews_path().as_path())
            );
            assert!(model.loaded());
            assert!(model.files().is_empty());
            assert!(ScriptsModel::global(cx).is_some());
        });
    }
}
