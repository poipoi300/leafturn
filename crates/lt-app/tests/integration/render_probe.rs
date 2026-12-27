//! Exercise the renderer probe binary's argument handling. Opening its
//! windows needs a display, so headless runs stop at the usage checks.

use std::process::Command;

fn probe(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_lt-render-probe"))
        .args(args)
        .output()
        .expect("launch lt-render-probe")
}

#[test]
fn the_probe_needs_an_output_path() {
    let output = probe(&[]);
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains("usage: lt-render-probe"));
}

#[test]
fn the_probe_names_a_bad_flag_before_opening_anything() {
    let output = probe(&["unused.jsonl", "--scenario", "nope"]);
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains("unknown scenario nope"));
}
