//! Drive `lt-app plugins` through the installed application's entry point.

use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

fn app(home: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_lt-app"))
        .env_clear()
        .envs(std::env::vars_os().filter(|(key, _)| key == "LLVM_PROFILE_FILE"))
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("APPDATA", home)
        .env("XDG_CONFIG_HOME", home.join("config"))
        .env("XDG_DATA_HOME", home.join("data"))
        .args(args)
        .output()
        .unwrap()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn plugins_are_listed_and_reviewed_without_the_reader() {
    let home = tempfile::tempdir().unwrap();
    let profile = home.path().join("profile");
    let profile = profile.to_str().unwrap();

    let listed = app(home.path(), &["plugins", "--profile", profile, "list"]);
    assert!(listed.status.success(), "{}", stderr(&listed));
    assert!(listed.stdout.is_empty());
    assert!(!home.path().join("profile/plugins.toml").exists());

    let missing = app(
        home.path(),
        &[
            "plugins",
            "--profile",
            profile,
            "show",
            "org.example.absent",
        ],
    );
    assert_eq!(missing.status.code(), Some(1));
    assert_eq!(
        stderr(&missing),
        "No plugin is called org.example.absent. `list` shows the plugins found.\n"
    );

    // What is printed cannot drive the terminal.
    let hostile = app(
        home.path(),
        &[
            "plugins",
            "--profile",
            profile,
            "show",
            "org.\u{1b}]52;c;eA==\u{7}x",
        ],
    );
    assert_eq!(hostile.status.code(), Some(1));
    assert_eq!(
        stderr(&hostile),
        "No plugin is called org.\\u{1b}]52;c;eA==\\u{7}x. `list` shows the plugins found.\n"
    );

    // The native profile, from the environment, looks the same way.
    let native = app(home.path(), &["plugins", "--native", "list"]);
    assert!(native.status.success(), "{}", stderr(&native));

    // A plugin directory meant for the plugin commands goes after them.
    let plugins = home.path().join("more");
    fs::create_dir(&plugins).unwrap();
    let misplaced = app(
        home.path(),
        &[
            "--plugin-dir",
            plugins.to_str().unwrap(),
            "plugins",
            "--profile",
            profile,
            "list",
        ],
    );
    assert_eq!(misplaced.status.code(), Some(2));
    assert_eq!(
        stderr(&misplaced),
        "Put plugin options after `lt-app plugins`.\n"
    );
}

#[test]
fn this_build_fetches_no_plugin_index_until_one_is_chosen() {
    let home = tempfile::tempdir().unwrap();
    let profile = home.path().join("profile");
    let profile = profile.to_str().unwrap();
    for command in [["fetch"].as_slice(), &["install", "org.example.netpbm"]] {
        let args = [["plugins", "--profile", profile].as_slice(), command].concat();
        let refused = app(home.path(), &args);
        assert_eq!(refused.status.code(), Some(1));
        assert_eq!(
            stderr(&refused),
            "This build names no plugin index to fetch.\n"
        );
        assert!(refused.stdout.is_empty());
    }
    let interval = app(
        home.path(),
        &["plugins", "--profile", profile, "interval", "14"],
    );
    assert!(interval.status.success(), "{}", stderr(&interval));
    assert_eq!(
        String::from_utf8_lossy(&interval.stdout),
        "The reader fetches the plugin index every 14 days. This build names no plugin index to fetch.\n"
    );
    let state = fs::read_to_string(home.path().join("profile/plugins.toml")).unwrap();
    assert!(state.contains("interval-days = 14"), "{state}");
}
