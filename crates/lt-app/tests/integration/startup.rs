//! Exercise the binary's argument handling without starting a platform window.

use std::process::{Command, Output};

/// Runs the binary with its profile in an empty directory and with no
/// display, sound server or session bus of the user's, so a launch that is
/// unexpectedly accepted can neither touch their files nor open a window on
/// their screen. It has nowhere to connect and exits on its own.
fn run(args: &[&str]) -> Output {
    let profile = tempfile::tempdir().unwrap();
    let runtime = profile.path().join("runtime");
    std::fs::create_dir(&runtime).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&runtime, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    Command::new(env!("CARGO_BIN_EXE_lt-app"))
        .args(args)
        .env_remove("WAYLAND_DISPLAY")
        .env_remove("DISPLAY")
        .env_remove("NIRI_SOCKET")
        .env_remove("SWAYSOCK")
        .env_remove("PULSE_SERVER")
        .env_remove("PIPEWIRE_REMOTE")
        .env_remove("DBUS_SESSION_BUS_ADDRESS")
        .env("XDG_RUNTIME_DIR", &runtime)
        .env("HOME", profile.path())
        .env("USERPROFILE", profile.path())
        .env("APPDATA", profile.path())
        .env("XDG_CONFIG_HOME", profile.path().join("config"))
        .env("XDG_DATA_HOME", profile.path().join("data"))
        .output()
        .expect("launch lt-app")
}

#[test]
fn help_prints_the_invocation_and_controls() {
    let output = run(&["--help"]);
    assert!(output.status.success());
    let help = String::from_utf8(output.stdout).unwrap();
    assert!(
        help.contains(
            "lt-app [OPTIONS] [--] <folder|image|file.zip|file.cbz|file.rar|file.cbr|file.7z|file.cb7|file.tar|file.cbt|file.lha|file.lzh|file.pdf>..."
        )
    );
    for flag in [
        "--new-window",
        "--portable",
        "--blank",
        "--settings",
        "--recursive",
        "--no-recursive",
        "--add-extension",
        "--exclude-extension",
        "--pixel-aspect",
        "--maximum-source-size",
        "--no-zip",
        "--zip-extension",
        "--zip-encoding",
        "--zip-code-page",
        "--theme",
        "--theme-file",
        "--safe-theme",
    ] {
        assert!(help.contains(flag), "{flag} missing from help");
    }
    assert!(help.contains("Left or Page Up: previous frame. Right or Page Down: next frame."));
    assert!(help.contains("Hold Shift to step one page"));
    assert!(help.contains("Press S to switch between single and facing pages"));
    assert!(help.contains("Press T to cycle themes"));
}

#[test]
fn missing_extra_and_unsupported_arguments_exit_with_usage() {
    // Finder opens lt-app with no arguments, then delivers the books to
    // the running application. An empty invocation is valid on macOS.
    let empty_invocation = (!cfg!(target_os = "macos")).then_some(&[][..]);
    for args in empty_invocation.into_iter().chain([
        &["a.cbz", "book.txt"][..],
        &["book.txt"],
        &["--no-zip", "book.cbz"],
        &["--zip-extension", "book", "book.zip"],
        &["--recursive"],
        &["--no-recursive"],
        &["--recursive", "--no-recursive", "book"],
    ]) {
        let output = run(args);
        assert_eq!(output.status.code(), Some(2));
        assert!(
            String::from_utf8(output.stderr).unwrap().contains("Usage:"),
            "{args:?}"
        );
    }
}

#[test]
fn an_unknown_zip_code_page_fails_before_opening_a_window() {
    let output = run(&["--zip-code-page", "invalid", "book.zip"]);
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains("unsupported ZIP code page"));
}

#[test]
fn invalid_native_settings_fail_before_opening_a_window() {
    let directory = tempfile::tempdir().unwrap();
    let settings = directory.path().join("settings.toml");
    std::fs::write(&settings, "schema_version = 3").unwrap();
    let output = run(&["--settings", settings.to_str().unwrap(), "book.cbr"]);
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains("expected settings schema_version 1"));
}

#[test]
fn a_name_that_starts_with_a_dash_is_a_book_after_the_separator() {
    // Without `--` it is an option, which clap refuses.
    let output = run(&["-x.txt"]);
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains("unexpected argument"));
    // After it, it is a path, and a path that is not a book is named.
    let output = run(&["--", "-x.txt"]);
    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("-x.txt") && stderr.contains("Usage:"),
        "{stderr}"
    );
}

#[test]
fn an_address_that_is_not_a_local_file_is_refused_with_its_reason() {
    for (address, reason) in [
        ("https://example.com/a.cbz", "only file: URIs"),
        ("file://remote.example/share/a.cbz", "not a local file URI"),
    ] {
        if cfg!(windows) && address.starts_with("file://") {
            // A host in a file URI is a UNC share on Windows, which is a path:
            // the launch would open a window.
            continue;
        }
        let output = run(&[address]);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(2), "{address}");
        assert!(
            stderr.contains(address) && stderr.contains(reason),
            "{stderr}"
        );
    }
}

#[test]
fn new_window_takes_on_or_off_and_nothing_else() {
    let output = run(&["--new-window=sometimes", "book.txt"]);
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains("possible values"));
    // Valid spellings reach the book check, which refuses this one.
    for flag in ["--new-window", "-n", "--new-window=on", "--new-window=off"] {
        let output = run(&[flag, "book.txt"]);
        assert_eq!(output.status.code(), Some(2), "{flag}");
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("book.txt"),
            "{flag}"
        );
    }
}
