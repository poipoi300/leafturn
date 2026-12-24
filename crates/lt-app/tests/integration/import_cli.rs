//! End-to-end headless tests for `lt-app import neeview <dir|backup.zip>`.

use std::fs;
use std::io::Cursor;
use std::path::Path;
use std::process::{Command, Output};

use lt_catalog::store::{BookResolution, Catalog};
use lt_core::book_setting::{BookSettingPolicy, PageSelectMode, SelectMode};
use lt_provider_zip::builder::{MemberSpec, Storage, Zip64, ZipBuilder};
use lt_settings::{native::SettingsFile, neeview::apply::ProfileTarget};

fn app(home: &Path) -> Command {
    let runtime = home.join("runtime");
    fs::create_dir_all(&runtime).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(&runtime, fs::Permissions::from_mode(0o700)).unwrap();
    }
    let mut command = Command::new(env!("CARGO_BIN_EXE_lt-app"));
    command
        .env_remove("WAYLAND_DISPLAY")
        .env_remove("WAYLAND_SOCKET")
        .env_remove("DISPLAY")
        .env_remove("NIRI_SOCKET")
        .env_remove("SWAYSOCK")
        .env_remove("I3SOCK")
        .env_remove("HYPRLAND_INSTANCE_SIGNATURE")
        .env_remove("PULSE_SERVER")
        .env_remove("PIPEWIRE_REMOTE")
        .env_remove("DBUS_SESSION_BUS_ADDRESS")
        .env("XDG_RUNTIME_DIR", &runtime)
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("APPDATA", home)
        .env("XDG_CONFIG_HOME", home.join("config"))
        .env("XDG_DATA_HOME", home.join("data"));
    command
}

fn run(args: &[&str], home: &Path) -> Output {
    app(home).args(args).output().expect("launch lt-app")
}

fn write_sample_backup(path: &Path) {
    let entries: &[(&str, &[u8])] = &[
        (
            "UserSetting.json",
            br#"{
  "Format": "NeeView/46.3.0",
  "Config": {
    "BookSettingPolicy": {
      "Page": "RestoreOrDefaultReset",
      "PageMode": "Continue",
      "BookReadOrder": "RestoreOrContinue",
      "IsSupportedDividePage": "Default"
    },
    "Theme": { "ThemeType": "Light" },
    "Susie": { "IsEnabled": true },
    "Image": { "Standard": { "UseWicInformation": true } }
  },
  "Commands": {
    "NextPage": { "ShortCutKey": "Right,Space" }
  },
  "ContextMenu": { "Children": [] }
}"#,
        ),
        (
            "History.json",
            br#"{
  "Format": "NeeView.History/46.3.0",
  "Items": [
    {
      "Path": "D:\\Manga\\Vol 01.zip",
      "LastAccessTime": "2026-08-14T22:31:07.0000000+09:00",
      "Page": "001.jpg",
      "Props": "WidePage"
    },
    {
      "Path": "\\\\NAS\\Comics\\Vol 02.cbz",
      "LastAccessTime": "2026-08-13T08:00:00.0000000+09:00",
      "Page": "004.jpg",
      "Props": "IsWide"
    }
  ],
  "BookshelfSearchHistory": ["vol"]
}"#,
        ),
        ("Cache.db", b"THUMBNAIL_CACHE_NEVER_IMPORTED"),
        (r"Plugins\ifjpeg.spi", b"SUSIE_BINARY_NEVER_IMPORTED"),
    ];
    let mut builder = ZipBuilder::new(Cursor::new(Vec::new()));
    for &(name, bytes) in entries {
        let mut spec = MemberSpec::stored(name.as_bytes());
        spec.storage = Storage::Deflated;
        builder.add(spec, bytes).unwrap();
    }
    fs::write(path, builder.finish(&[], Zip64::Auto).unwrap().into_inner()).unwrap();
}

#[test]
fn cli_legacy_script_guidance_is_read_only_in_text_and_json() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let source = dir.path().join("source");
    let script = source.join("Scripts/OnStartup.nvjs");
    fs::create_dir_all(script.parent().unwrap()).unwrap();
    let bytes = b"\xef\xbb\xbf// Synthetic\r\n\
                  nv.Args[nv.ShowToast('PRIVATE_TOAST')];\r\n\
                  system('PRIVATE_PROGRAM');\r\n\
                  nv.Command['app.quick-open'].Execute()";
    fs::write(&script, bytes).unwrap();
    let settings = source.join("UserSetting.json");
    let settings_bytes = br#"{
        "Format": "NeeView/46.3.0",
        "Config": { "Theme": { "ThemeType": "Light" } },
        "Commands": { "Script_OnStartup": { "Marker\n\u202e": "Label\u202e" } }
    }"#;
    fs::write(&settings, settings_bytes).unwrap();
    let target = dir.path().join("target");
    let arguments = [
        "import",
        "neeview",
        source.to_str().unwrap(),
        "--dry-run",
        "--profile",
        target.to_str().unwrap(),
    ];
    let output = run(&arguments, &home);
    assert!(output.status.success(), "{output:?}");
    let text = String::from_utf8(output.stdout).unwrap();
    for expected in [
        "Legacy script porting guidance",
        "Scripts/OnStartup.nvjs",
        "the OnStartup event",
        "line 2: nv.ShowToast -> nv.ShowToast [message]",
        "line 3: system -> no replacement",
        r#"line 4: nv.Command["app.quick-open"].Execute -> nv.Command["app.quick-open"]:Execute() [command]"#,
        "process grant",
        "grants for a port: command, message",
        r#"Commands.Script_OnStartup.Marker\n\u{202e} = "Label\u202e""#,
        "Dry run only:",
    ] {
        assert!(text.contains(expected), "missing {expected:?} in {text}");
    }
    assert!(!text.contains("PRIVATE_"));
    assert!(!text.contains('\u{202e}'));
    let output = run(&[arguments.as_slice(), &["--json"]].concat(), &home);
    assert!(output.status.success(), "{output:?}");
    let (summary, dialect) = lt_settings::neeview::json::parse(&output.stdout).unwrap();
    assert_eq!(dialect, lt_settings::neeview::json::Dialect::Strict);
    assert_eq!(summary["dry_run"], true);
    assert!(summary["apply"].is_null());
    let guidance = &summary["report"]["legacy_scripts"][0];
    assert_eq!(guidance["trigger"]["name"], "OnStartup");
    assert_eq!(guidance["findings"][0]["line"], 2);
    assert_eq!(guidance["findings"][1]["member"], "nv.ShowToast");
    assert_eq!(guidance["findings"][2]["member"], "system");
    assert!(!summary.to_string().contains('\u{202e}'));
    assert!(!summary.to_string().contains("PRIVATE_"));
    assert_eq!(fs::read(&script).unwrap(), bytes);
    assert!(!target.exists());

    let output = run(
        &[
            "import",
            "neeview",
            source.to_str().unwrap(),
            "--profile",
            target.to_str().unwrap(),
            "--json",
        ],
        &home,
    );
    assert!(output.status.success(), "{output:?}");
    let (summary, _) = lt_settings::neeview::json::parse(&output.stdout).unwrap();
    assert_eq!(summary["dry_run"], false);
    assert_eq!(summary["apply"]["settings_written"], true);
    assert!(
        summary["report"]["declined"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| {
                row["file"] == "Scripts/OnStartup.nvjs" && row["category"] == "UnsupportedFeature"
            })
    );
    assert!(!target.join("Scripts").exists());
    assert_eq!(fs::read(&script).unwrap(), bytes);
    assert_eq!(fs::read(&settings).unwrap(), settings_bytes);
}

#[test]
fn cli_dry_run_apply_idempotent_rerun_and_json_output_work_headlessly() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let backup = dir.path().join("backup.nvzip");
    write_sample_backup(&backup);
    let backup_before = fs::read(&backup).unwrap();

    let native_manga = dir.path().join("mnt-manga");
    let native_comics = dir.path().join("mnt-comics");
    fs::create_dir_all(&native_manga).unwrap();
    fs::create_dir_all(&native_comics).unwrap();
    fs::write(native_manga.join("Vol 01.zip"), b"placeholder").unwrap();

    let profile_dir = dir.path().join("target-profile");
    let map_drive = format!(r"D:\Manga={}", native_manga.display());
    let map_unc = format!(r"\\NAS\Comics={}", native_comics.display());

    // 1) --dry-run prints summary and does NOT create target profile files.
    let dry = run(
        &[
            "import",
            "neeview",
            backup.to_str().unwrap(),
            "--dry-run",
            "--probe",
            "--map",
            &map_drive,
            "--map",
            &map_unc,
            "--profile",
            profile_dir.to_str().unwrap(),
        ],
        &home,
    );
    assert!(
        dry.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&dry.stderr)
    );
    let dry_out = String::from_utf8(dry.stdout).unwrap();
    assert!(dry_out.contains("Explicitly declined: 5"), "{dry_out}");
    assert!(dry_out.contains("Unresolved Windows roots: 0"), "{dry_out}");
    assert!(dry_out.contains("Mapped but not found: 1"), "{dry_out}");
    assert!(dry_out.contains("Dry run only:"), "{dry_out}");
    assert!(!profile_dir.exists());

    // 2) First apply commits atomically into --profile.
    let applied = run(
        &[
            "import",
            "neeview",
            backup.to_str().unwrap(),
            "--map",
            &map_drive,
            "--map",
            &map_unc,
            "--profile",
            profile_dir.to_str().unwrap(),
        ],
        &home,
    );
    assert!(
        applied.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&applied.stderr)
    );
    let applied_out = String::from_utf8(applied.stdout).unwrap();
    assert!(
        applied_out.contains("Apply result: committed"),
        "{applied_out}"
    );

    assert!(
        applied_out.contains("layouts/workspace.toml written: true"),
        "{applied_out}"
    );
    let target = ProfileTarget::single(&profile_dir);
    assert_eq!(
        fs::read_to_string(target.workspace_path()).unwrap(),
        "schema = 1\nworkspace = \"neeview-classic\"\n",
    );

    let settings = SettingsFile::new(profile_dir.join("settings.toml"))
        .load()
        .unwrap();
    assert_eq!(format!("{:?}", settings.settings().theme), "Light");
    assert_eq!(
        settings.settings().book_policy,
        BookSettingPolicy {
            page: PageSelectMode::RestoreOrDefaultReset,
            page_mode: SelectMode::Continue,
            read_order: SelectMode::RestoreOrContinue,
            divide_page: SelectMode::Default,
            ..BookSettingPolicy::default()
        }
    );

    let catalog = Catalog::open(&profile_dir.join("library.sqlite")).unwrap();
    let unc_id = catalog
        .find_neeview(r"\\NAS\Comics\Vol 02.cbz")
        .unwrap()
        .unwrap();
    assert_eq!(
        catalog.book(unc_id).unwrap().unwrap().resolution,
        BookResolution::Mapped {
            path: native_comics.join("Vol 02.cbz"),
            confirmed: false,
        }
    );
    drop(catalog);

    // 3) Second apply with --json is a clean idempotent no-op.
    let second = run(
        &[
            "import",
            "neeview",
            backup.to_str().unwrap(),
            "--map",
            &map_drive,
            "--map",
            &map_unc,
            "--profile",
            profile_dir.to_str().unwrap(),
            "--json",
        ],
        &home,
    );
    assert!(
        second.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&second.stderr)
    );
    let json_out = String::from_utf8(second.stdout).unwrap();
    assert!(json_out.contains("\"dry_run\": false"), "{json_out}");
    assert!(
        json_out.contains("\"settings_written\": false"),
        "{json_out}"
    );
    assert!(json_out.contains("\"keymap_written\": false"), "{json_out}");
    assert!(
        json_out.contains("\"workspace_written\": false"),
        "{json_out}"
    );
    assert!(
        json_out.contains("\"catalog_written\": false"),
        "{json_out}"
    );
    assert!(
        json_out.contains("\"import_state_written\": false"),
        "{json_out}"
    );

    // Source backup was never mutated.
    assert_eq!(fs::read(&backup).unwrap(), backup_before);
}

#[test]
fn cli_reports_errors_with_exit_code_2_without_opening_gui() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");

    let missing = run(&["import", "neeview", "/no/such/backup.nvzip"], &home);
    assert_eq!(missing.status.code(), Some(2));

    let bad_map = run(
        &[
            "import",
            "neeview",
            dir.path().to_str().unwrap(),
            "--map",
            "not-a-valid-rule",
        ],
        &home,
    );
    assert_eq!(bad_map.status.code(), Some(2));
}

#[test]
fn cli_preview_is_available_while_a_reader_holds_the_profile_lock() {
    let home = tempfile::tempdir().unwrap();
    let source = home.path().join("sample.nvzip");
    write_sample_backup(&source);
    let profile = home.path().join("profile");
    fs::create_dir(&profile).unwrap();
    let lock = fs::File::create(profile.join("neeview-import-session.lock")).unwrap();
    lock.lock().unwrap();
    let args = [
        "import",
        "neeview",
        source.to_str().unwrap(),
        "--profile",
        profile.to_str().unwrap(),
    ];
    let preview = run(&[args.as_slice(), &["--dry-run"]].concat(), home.path());
    assert!(preview.status.success());
    let refused = run(&args, home.path());
    assert_eq!(refused.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains("Could not acquire the profile lock")
    );
    assert!(!profile.join("settings.toml").exists());
    drop(lock);
    assert!(run(&args, home.path()).status.success());
}

#[test]
fn first_run_startup_reports_unavailable_or_locked_profiles_before_opening_a_window() {
    use lt_platform::profile::{Environment, Os, Profile, ProfileMode};

    let home = tempfile::tempdir().unwrap();
    let unavailable = app(home.path())
        .arg("--import-wizard")
        .env_remove("HOME")
        .env_remove("USERPROFILE")
        .env_remove("APPDATA")
        .env_remove("XDG_CONFIG_HOME")
        .env_remove("XDG_DATA_HOME")
        .output()
        .unwrap();
    assert_eq!(unavailable.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&unavailable.stderr).contains("needs a Leafturn profile"));

    let profile = Profile::resolve(
        ProfileMode::Native,
        &Environment {
            os: Os::current(),
            home: Some(home.path().to_path_buf()),
            xdg_config_home: Some(home.path().join("config")),
            xdg_data_home: Some(home.path().join("data")),
            app_data: Some(home.path().to_path_buf()),
            executable_directory: None,
        },
    )
    .unwrap();
    let config = profile.instance_directory();
    fs::create_dir_all(config).unwrap();
    let lock = fs::File::create(config.join("neeview-import-session.lock")).unwrap();
    lock.lock().unwrap();

    let refused = run(&["--blank"], home.path());
    assert_eq!(refused.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains("Could not acquire the profile lock")
    );
    assert!(!profile.settings_path().exists());
    assert!(!profile.library_path().exists());
}
