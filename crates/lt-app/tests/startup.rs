//! Exercise the binary's argument handling without starting a platform window.

use std::process::{Command, Output};

fn run(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_lt-app"))
        .args(args)
        .output()
        .expect("launch lt-app")
}

#[test]
fn help_prints_the_invocation_and_controls() {
    let output = run(&["--help"]);
    assert!(output.status.success());
    let help = String::from_utf8(output.stdout).unwrap();
    assert!(help.contains("lt-app <folder|image|file.zip|file.cbz|file.cbr> [OPTIONS]"));
    for flag in [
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
    for args in [
        &[][..],
        &["a.cbz", "b.cbr"],
        &["book.pdf"],
        &["--no-zip", "book.cbz"],
        &["--zip-extension", "book", "book.zip"],
        &["--recursive"],
        &["--no-recursive"],
        &["--recursive", "--no-recursive", "book"],
    ] {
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
