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
    assert!(help.contains("lt-app <file.cbz|file.cbr>"));
    assert!(help.contains("Page Down"));
    assert!(help.contains("Hold Shift to step one page"));
    assert!(help.contains("Press S to switch between single and facing pages"));
}

#[test]
fn missing_extra_and_unsupported_arguments_exit_with_usage() {
    for args in [&[][..], &["a.cbz", "b.cbr"], &["book.pdf"]] {
        let output = run(args);
        assert_eq!(output.status.code(), Some(2));
        assert!(String::from_utf8(output.stderr).unwrap().contains("Usage:"));
    }
}
