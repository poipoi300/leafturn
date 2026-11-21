//! Playback command diagnostics.

#![cfg(target_os = "linux")]

use std::{fs, process::Command};

#[test]
fn playback_names_the_audio_sink_when_the_server_is_unavailable() {
    let directory = tempfile::tempdir().unwrap();
    let clip = directory.path().join("clip.bin");
    fs::write(&clip, b"fixture").unwrap();
    let socket = directory.path().join("unavailable");
    let output = Command::new(env!("CARGO_BIN_EXE_e-media"))
        .env("XDG_RUNTIME_DIR", directory.path())
        .env("PULSE_SERVER", format!("unix:{}", socket.display()))
        .args([
            "playback",
            "--worker",
            "/nonexistent",
            "--backend",
            "synthetic",
            "--clip",
        ])
        .arg(&clip)
        .args(["--sink", "agent-test"])
        .output()
        .unwrap();

    assert!(!output.status.success());
    let error = String::from_utf8(output.stderr).unwrap();
    assert!(error.starts_with("audio sink agent-test:"), "{error}");
}
