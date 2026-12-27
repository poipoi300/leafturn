//! The media probe binary's argument handling. Opening its window needs a
//! display, so these stop at the usage checks.

use std::process::Command;

fn probe(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_lt-media-probe"))
        .args(args)
        .output()
        .expect("launch lt-media-probe")
}

#[cfg(target_os = "linux")]
#[test]
fn the_probe_needs_an_output_path_and_says_how_to_call_it() {
    let output = probe(&[]);
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains("usage: lt-media-probe"));
}

#[cfg(target_os = "linux")]
#[test]
fn the_probe_names_a_bad_flag_before_opening_anything() {
    let output = probe(&["unused.jsonl", "--backend", "nope"]);
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains("unknown backend nope"));
}

#[cfg(target_os = "linux")]
#[test]
fn an_unnamed_audio_sink_cannot_be_the_default_device() {
    let output = probe(&[
        "unused.jsonl",
        "--worker",
        "w",
        "--backend",
        "synthetic",
        "--clip",
        "c",
        "--sink",
        "",
    ]);
    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&output.stderr).contains("explicit sink"));
}

#[cfg(not(target_os = "linux"))]
#[test]
fn the_probe_explains_its_platform_requirement() {
    let output = probe(&[]);
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains("The media probe runs on Linux only"));
}
