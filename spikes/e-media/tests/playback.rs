//! End-to-end audio isolation and playback CLI checks against a private
//! PipeWire/PulseAudio server (zero real hardware devices).

#![cfg(target_os = "linux")]

use std::fs;
use std::io;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use lt_format_api::stream::AudioFormat;
use lt_format_host::stream::PcmSink;
use lt_format_host::stream::pulse::{PrivateAudioServer, PulseSink};
use spike_e_media::avsync::Capture;
use spike_e_media::avsync::pulse::PulseCapture;
use spike_e_media::isolation;

const AUDIO: AudioFormat = AudioFormat {
    sample_rate: 48_000,
    channels: 2,
};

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

fn emedia_command(path: &std::ffi::OsStr) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_e-media"));
    command.env_clear().env("PATH", path);
    if let Some(profile) = std::env::var_os("LLVM_PROFILE_FILE") {
        command.env("LLVM_PROFILE_FILE", profile);
    }
    command
}

#[test]
fn private_audio_server_isolates_sinks_checks_audio_captures_monitor_and_cleans_up() {
    let server = PrivateAudioServer::start("agent-test").unwrap();
    let addr = server.pulse_server().to_owned();
    let runtime_dir = server.runtime_dir().to_path_buf();
    let (pw_pid, wp_pid) = server.pids();
    let path = std::env::var_os("PATH").unwrap_or_else(|| "/usr/bin:/bin".into());

    assert!(addr.starts_with("unix:"));
    assert!(!addr.contains("/run/user/"), "leaked user runtime: {addr}");

    // `pactl list sinks` sees ONLY the private virtual null sink (zero hardware sinks).
    let sinks_json = isolation::pactl_on(Some(&addr), "sinks").unwrap();
    let sinks = isolation::parse_sinks(&sinks_json).unwrap();
    assert_eq!(sinks.len(), 1, "expected only one null sink: {sinks:?}");
    assert_eq!(sinks[0].name, "agent-test");
    assert!(sinks[0].null, "sink must be a virtual null sink: {sinks:?}");

    // `e-media check-sink` succeeds on the private server and rejects a missing sink.
    let mut check_sink_cmd = emedia_command(&path);
    server
        .apply_env(&mut check_sink_cmd)
        .args(["check-sink", "--sink", "agent-test"]);
    let check_sink_out = check_sink_cmd.output().unwrap();
    assert!(
        check_sink_out.status.success(),
        "check-sink failed: {}",
        String::from_utf8_lossy(&check_sink_out.stderr)
    );
    let check_sink: serde_json::Value = serde_json::from_slice(&check_sink_out.stdout).unwrap();
    assert_eq!(check_sink["null_sink"], "agent-test");
    assert_eq!(check_sink["sinks"], 1);

    let mut missing_sink_cmd = emedia_command(&path);
    server
        .apply_env(&mut missing_sink_cmd)
        .args(["check-sink", "--sink", "missing-sink"]);
    assert!(!missing_sink_cmd.output().unwrap().status.success());

    // `e-media check-sink` also works with PULSE_SERVER unset and XDG_RUNTIME_DIR pointing here.
    let check_via_xdg = emedia_command(&path)
        .env("HOME", runtime_dir.join("home"))
        .env("XDG_RUNTIME_DIR", &runtime_dir)
        .env("PIPEWIRE_RUNTIME_DIR", &runtime_dir)
        .args(["check-sink", "--sink", "agent-test"])
        .output()
        .unwrap();
    assert!(
        check_via_xdg.status.success(),
        "check-sink via XDG_RUNTIME_DIR failed: {}",
        String::from_utf8_lossy(&check_via_xdg.stderr)
    );

    // `e-media playback --sink agent-test` opens the real private PulseSink before failing on the missing worker.
    let clip_dir = tempfile::tempdir().unwrap();
    let clip = clip_dir.path().join("clip.bin");
    fs::write(&clip, b"fixture").unwrap();
    let mut playback_cmd = emedia_command(&path);
    server
        .apply_env(&mut playback_cmd)
        .args([
            "playback",
            "--worker",
            "/nonexistent",
            "--backend",
            "synthetic",
            "--clip",
        ])
        .arg(&clip)
        .args(["--sink", "agent-test"]);
    let playback_out = playback_cmd.output().unwrap();
    assert!(!playback_out.status.success());
    let playback_err = String::from_utf8(playback_out.stderr).unwrap();
    assert!(playback_err.contains("spawn failed"), "{playback_err}");

    // Unknown sink is refused with NotFound.
    let missing = PulseSink::open_on(
        Some(&addr),
        "no-such-sink",
        "integration",
        AUDIO,
        Duration::from_millis(100),
    )
    .unwrap_err();
    assert_eq!(missing.kind(), io::ErrorKind::NotFound);

    // Open a real PulseCapture on the monitor source and a PulseSink on the null sink,
    // play a loud square wave, verify `e-media check-audio` sees our stream on `agent-test`,
    // and verify non-zero audio arrives on `agent-test.monitor`.
    let mut capture = PulseCapture::open_on(Some(&addr), &server.monitor_source()).unwrap();
    let mut sink = PulseSink::open_on(
        Some(&addr),
        "agent-test",
        "integration-test",
        AUDIO,
        Duration::from_millis(100),
    )
    .unwrap();

    // 100 ms of loud 1 kHz stereo s16le square wave.
    let mut tone = Vec::with_capacity(4800 * 4);
    for frame in 0..4800 {
        let sample: i16 = if (frame % 48) < 24 { 20_000 } else { -20_000 };
        tone.extend_from_slice(&sample.to_le_bytes());
        tone.extend_from_slice(&sample.to_le_bytes());
    }
    sink.write(&tone).unwrap();
    let _ = sink.latency().unwrap();

    let mut check_audio_cmd = emedia_command(&path);
    server.apply_env(&mut check_audio_cmd).args([
        "check-audio",
        "--sink",
        "agent-test",
        "--pid",
        &std::process::id().to_string(),
    ]);
    let check_audio_out = check_audio_cmd.output().unwrap();
    assert!(
        check_audio_out.status.success(),
        "check-audio failed: {}",
        String::from_utf8_lossy(&check_audio_out.stderr)
    );
    let check_audio: serde_json::Value = serde_json::from_slice(&check_audio_out.stdout).unwrap();
    assert_eq!(check_audio["all_on"], "agent-test");
    assert_eq!(check_audio["streams_of_the_tree"], 1);

    let mut peak = 0_u16;
    let mut buf = vec![0_u8; 480 * 4];
    for _ in 0..30 {
        capture.read(&mut buf).unwrap();
        let _ = capture.latency_ns().unwrap();
        for chunk in buf.as_chunks::<2>().0 {
            let sample = i16::from_le_bytes(*chunk).unsigned_abs();
            peak = peak.max(sample);
        }
        if peak > 10_000 {
            break;
        }
        sink.write(&tone[..480 * 4]).unwrap();
    }
    assert!(
        peak > 10_000,
        "monitor source did not hear playback (peak={peak})"
    );

    sink.flush().unwrap();
    drop(sink);
    drop(capture);
    drop(server);

    assert!(!Path::new(&format!("/proc/{pw_pid}")).exists());
    assert!(!Path::new(&format!("/proc/{wp_pid}")).exists());
    assert!(!runtime_dir.exists());
}

#[test]
fn private_audio_shell_helper_isolates_sinks_and_tears_down_cleanly() {
    let dir = tempfile::tempdir().unwrap();
    let audio_dir = dir.path().join("audio");
    let helper = Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/private-audio.sh");
    let emedia = env!("CARGO_BIN_EXE_e-media");
    let script = format!(
        r#"
set -euo pipefail
source "{helper}"
trap private_audio_stop EXIT
private_audio_start "{audio}" agent-test
pw=$PRIVATE_AUDIO_PW_PID
wp=$PRIVATE_AUDIO_WP_PID
[[ $PRIVATE_AUDIO_PULSE_SERVER == "unix:{audio}/pulse/native" ]]
[[ $PRIVATE_AUDIO_PULSE_SERVER != */run/user/* ]]
env -i PATH="$PATH" HOME="{audio}/home" XDG_RUNTIME_DIR="{audio}" \
  PULSE_SERVER="$PRIVATE_AUDIO_PULSE_SERVER" \
  ${{LLVM_PROFILE_FILE:+LLVM_PROFILE_FILE="$LLVM_PROFILE_FILE"}} \
  "{emedia}" check-sink --sink agent-test
private_audio_stop
! kill -0 "$pw" 2>/dev/null
! kill -0 "$wp" 2>/dev/null
"#,
        helper = helper.display(),
        audio = audio_dir.display(),
    );
    let output = Command::new("bash").args(["-c", &script]).output().unwrap();
    assert!(
        output.status.success(),
        "private-audio.sh failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    let check: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(check["null_sink"], "agent-test");
    assert_eq!(check["sinks"], 1);

    // Non-empty existing directory must be refused rather than chmodded.
    let populated = dir.path().join("populated");
    fs::create_dir(&populated).unwrap();
    fs::write(populated.join("keep"), b"data").unwrap();
    let refused = Command::new("bash")
        .args([
            "-c",
            &format!(
                r#"set -euo pipefail; source "{}"; private_audio_start "{}" agent-test"#,
                helper.display(),
                populated.display()
            ),
        ])
        .output()
        .unwrap();
    assert!(!refused.status.success());
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains("must be absent or empty"),
        "{}",
        String::from_utf8_lossy(&refused.stderr)
    );
}

#[test]
fn headless_session_reuses_private_audio_dir_and_rejects_user_runtime_dir() {
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/headless-session.sh");
    let emedia = env!("CARGO_BIN_EXE_e-media");
    let path = std::env::var_os("PATH").unwrap_or_else(|| "/usr/bin:/bin".into());
    let out = tempfile::tempdir().unwrap();

    // 1. PRIVATE_AUDIO_DIR pointing into /run/user/ must be preserved across
    //    `source private-audio.sh` and immediately rejected.
    let mut reject_cmd = Command::new("bash");
    reject_cmd
        .current_dir(out.path())
        .env_clear()
        .env("PATH", &path)
        .env("EMEDIA", emedia)
        .env("PRIVATE_AUDIO_DIR", "/run/user/1000")
        .arg(&script)
        .args([
            "/dev/dri/renderD129",
            "1280x720",
            &out.path().join("reject").display().to_string(),
            "none",
            "--",
            "true",
        ]);
    if let Some(tmpdir) = std::env::var_os("TMPDIR") {
        reject_cmd.env("TMPDIR", tmpdir);
    }
    if let Some(profile) = std::env::var_os("LLVM_PROFILE_FILE") {
        reject_cmd.env("LLVM_PROFILE_FILE", profile);
    }
    let reject_out = reject_cmd.output().unwrap();
    assert!(!reject_out.status.success());
    let reject_err = String::from_utf8_lossy(&reject_out.stderr);
    assert!(
        reject_err.contains("PRIVATE_AUDIO_DIR must not point into /run/user"),
        "expected /run/user refusal, got: {reject_err}"
    );

    // 2. Passing a pre-started server via PRIVATE_AUDIO_DIR must reuse that server
    //    (not clobber PRIVATE_AUDIO_DIR and spin up a fresh server with AUDIO_SINK).
    let server = PrivateAudioServer::start("shared-null").unwrap();
    let mut reuse_cmd = Command::new("bash");
    reuse_cmd
        .current_dir(out.path())
        .env_clear()
        .env("PATH", &path)
        .env("EMEDIA", emedia)
        .env("PRIVATE_AUDIO_DIR", server.runtime_dir())
        .env("AUDIO_SINK", "missing-on-shared")
        .arg(&script)
        .args([
            "/dev/dri/renderD129",
            "1280x720",
            &out.path().join("reuse").display().to_string(),
            "none",
            "--",
            "true",
        ]);
    if let Some(tmpdir) = std::env::var_os("TMPDIR") {
        reuse_cmd.env("TMPDIR", tmpdir);
    }
    if let Some(profile) = std::env::var_os("LLVM_PROFILE_FILE") {
        reuse_cmd.env("LLVM_PROFILE_FILE", profile);
    }
    let reuse_out = reuse_cmd.output().unwrap();
    assert!(!reuse_out.status.success());
    let reuse_err = String::from_utf8_lossy(&reuse_out.stderr);
    assert!(
        reuse_err.contains("audio sink missing-on-shared is missing"),
        "expected check-sink failure against reused server, got: {reuse_err}"
    );
}
