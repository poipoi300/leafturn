//! End-to-end PulseAudio tests against a private PipeWire/Pulse server with
//! `PULSE_SERVER` unset and `XDG_RUNTIME_DIR` pointing at the isolated dir.

#![cfg(all(target_os = "linux", feature = "pulse", feature = "testing"))]

use std::io;
use std::process::Command;
use std::time::Duration;

use lt_format_api::stream::AudioFormat;
use lt_format_host::stream::PcmSink;
use lt_format_host::stream::pulse::{PrivateAudioServer, PulseSink, sink_exists};

const FORMAT: AudioFormat = AudioFormat {
    sample_rate: 48_000,
    channels: 2,
};

#[test]
fn pulse_open_and_sink_exists_use_private_xdg_runtime_dir_without_pulse_server() {
    match std::env::var("LT_PULSE_CHILD_MODE").ok().as_deref() {
        Some("live") => {
            assert!(std::env::var_os("PULSE_SERVER").is_none());
            assert!(sink_exists("agent-test").unwrap());
            assert!(!sink_exists("no-such-sink-for-this-test").unwrap());

            let missing = PulseSink::open(
                "no-such-sink-for-this-test",
                "child-test",
                FORMAT,
                Duration::from_millis(100),
            )
            .unwrap_err();
            assert_eq!(missing.kind(), io::ErrorKind::NotFound);

            let mut sink = PulseSink::open(
                "agent-test",
                "child-test",
                FORMAT,
                Duration::from_millis(100),
            )
            .unwrap();
            let pcm = vec![0_u8; 48_000 / 50 * 4];
            sink.write(&pcm).unwrap();
            let _ = sink.latency().unwrap();
            sink.flush().unwrap();
            return;
        }
        Some("empty") => {
            assert!(std::env::var_os("PULSE_SERVER").is_none());
            assert!(sink_exists("agent-test").is_err());
            let err = PulseSink::open(
                "agent-test",
                "child-test",
                FORMAT,
                Duration::from_millis(100),
            )
            .unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::Other);
            return;
        }
        _ => {}
    }

    let server = PrivateAudioServer::start("agent-test").unwrap();
    let exe = std::env::current_exe().unwrap();
    let path = std::env::var_os("PATH").unwrap_or_else(|| "/usr/bin:/bin".into());
    let profile_file = std::env::var_os("LLVM_PROFILE_FILE");

    // Live private runtime dir, PULSE_SERVER unset.
    let mut live_cmd = Command::new(&exe);
    live_cmd
        .env_clear()
        .env("PATH", &path)
        .env("HOME", server.runtime_dir().join("home"))
        .env("XDG_RUNTIME_DIR", server.runtime_dir())
        .env("PIPEWIRE_RUNTIME_DIR", server.runtime_dir())
        .env("LT_PULSE_CHILD_MODE", "live")
        .args([
            "--exact",
            "pulse_open_and_sink_exists_use_private_xdg_runtime_dir_without_pulse_server",
            "--nocapture",
        ]);
    if let Some(profile) = &profile_file {
        live_cmd.env("LLVM_PROFILE_FILE", profile);
    }
    let live = live_cmd.output().unwrap();
    assert!(
        live.status.success(),
        "live child failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&live.stdout),
        String::from_utf8_lossy(&live.stderr),
    );

    // Empty private runtime dir, PULSE_SERVER unset: must NOT fall back to /run/user/<uid>
    // or autospawn a PulseAudio daemon.
    let empty_dir = tempfile::tempdir().unwrap();
    let client_conf = empty_dir.path().join("pulse-client.conf");
    std::fs::write(&client_conf, "autospawn = no\n").unwrap();
    let mut empty_cmd = Command::new(&exe);
    empty_cmd
        .env_clear()
        .env("PATH", &path)
        .env("HOME", empty_dir.path())
        .env("XDG_RUNTIME_DIR", empty_dir.path())
        .env("PULSE_CLIENTCONFIG", &client_conf)
        .env("LT_PULSE_CHILD_MODE", "empty")
        .args([
            "--exact",
            "pulse_open_and_sink_exists_use_private_xdg_runtime_dir_without_pulse_server",
            "--nocapture",
        ]);
    if let Some(profile) = &profile_file {
        empty_cmd.env("LLVM_PROFILE_FILE", profile);
    }
    let empty = empty_cmd.output().unwrap();
    assert!(
        empty.status.success(),
        "empty child failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&empty.stdout),
        String::from_utf8_lossy(&empty.stderr),
    );
}
