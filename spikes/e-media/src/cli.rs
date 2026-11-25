//! The `e-media` command line: each subcommand runs one measurement and
//! prints its result as JSON (or Markdown for the matrix). The binary is a
//! one-line call of [`run`], so everything here is tested.

use std::collections::HashMap;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use lt_format_api::stream::{AudioFormat, BackendKind, ClockMaster, StreamCaps};
use lt_format_host::stream::pulse::PulseSink;
use lt_format_host::stream::{CaptureSink, MediaSession, PcmSink, StreamSource, StreamSpec};
use media_fixtures::{Clip, Container};
use serde_json::json;

use crate::avsync::{self, pulse::PulseCapture};
use crate::headless::{self, Playback, monotonic_ns};
use crate::{isolation, matrix, procstat, seek, summarize};

const AUDIO: AudioFormat = AudioFormat {
    sample_rate: 48_000,
    channels: 2,
};

/// `--flag value` pairs after the subcommand's positional arguments.
#[derive(Debug, Default)]
struct Flags(HashMap<String, String>);

impl Flags {
    fn parse(args: &[String]) -> Result<Self, String> {
        let mut flags = HashMap::new();
        let mut args = args.iter();
        while let Some(flag) = args.next() {
            let name = flag
                .strip_prefix("--")
                .ok_or(format!("unexpected {flag}"))?;
            let value = args.next().ok_or(format!("--{name} needs a value"))?;
            flags.insert(name.to_owned(), value.clone());
        }
        Ok(Self(flags))
    }

    fn get(&self, name: &str) -> Option<&str> {
        self.0.get(name).map(String::as_str)
    }

    fn require(&self, name: &str) -> Result<&str, String> {
        self.get(name).ok_or(format!("--{name} is required"))
    }

    fn number<T: std::str::FromStr>(&self, name: &str, default: T) -> Result<T, String> {
        self.get(name).map_or(Ok(default), |text| {
            text.parse()
                .map_err(|_| format!("--{name}: {text} is not a number"))
        })
    }

    fn backend(&self) -> Result<BackendKind, String> {
        match self.require("backend")? {
            "ffmpeg" => Ok(BackendKind::Ffmpeg),
            "gstreamer" => Ok(BackendKind::Gstreamer),
            "mpv" => Ok(BackendKind::Mpv),
            "synthetic" => Ok(BackendKind::Synthetic),
            other => Err(format!("unknown backend {other}")),
        }
    }

    fn cpus(&self) -> Result<Vec<usize>, String> {
        self.get("cpus")
            .map_or(Ok(Vec::new()), lt_format_host::stream::parse_cpu_list)
    }
}

/// The session a measurement plays, from its common flags: `--worker`,
/// `--backend`, `--clip` (with `--member NAME` when it is a ZIP), `--box WxH`,
/// `--sink NAME|clocked|none`, `--cpus`, `--clock host|worker`, `--max-fps N`.
fn session(flags: &Flags) -> Result<MediaSession, String> {
    session_on(flags, None)
}

fn session_on(flags: &Flags, pulse_server: Option<&str>) -> Result<MediaSession, String> {
    let mut spec = StreamSpec::new(flags.require("worker")?.into(), flags.backend()?);
    spec.cpus = flags.cpus()?;
    let clip = PathBuf::from(flags.require("clip")?);
    let source = match flags.get("member") {
        Some(member) => media_fixtures::archive::member_source(&clip, member),
        None => StreamSource::from_path(&clip),
    }
    .map_err(|error| error.to_string())?;
    let (width, height) = flags
        .get("box")
        .unwrap_or("1920x1080")
        .split_once('x')
        .and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?)))
        .ok_or("--box takes WxH")?;
    let clock = match flags.get("clock").unwrap_or("host") {
        "host" => ClockMaster::Host,
        "worker" => ClockMaster::Worker,
        other => return Err(format!("unknown clock {other}")),
    };
    let sink: Option<Box<dyn PcmSink>> = match flags.get("sink").unwrap_or("none") {
        "none" => None,
        "clocked" => Some(Box::new(
            CaptureSink::new(AUDIO, Duration::from_millis(100)).0,
        )),
        name => {
            isolation::pactl_on(pulse_server, "sinks")
                .and_then(|sinks| isolation::isolated_null_sink_index(&sinks, name))
                .map_err(|error| format!("audio sink {name}: {error}"))?;
            Some(Box::new(
                PulseSink::open_on(
                    pulse_server,
                    name,
                    "leafturn e-media",
                    AUDIO,
                    Duration::from_millis(100),
                )
                .map_err(|error| format!("audio sink {name}: {error}"))?,
            ))
        }
    };
    let caps = StreamCaps {
        max_width: width,
        max_height: height,
        max_fps: flags.number("max-fps", 0)?,
        audio: (sink.is_some() && clock == ClockMaster::Host).then_some(AUDIO),
        audio_lead_ms: 400,
        clock,
    };
    MediaSession::start(&spec, &source, caps, sink).map_err(|error| error.to_string())
}

fn playback(flags: &Flags) -> Result<serde_json::Value, String> {
    let session = session(flags)?;
    let mut out = BufWriter::new(File::create(flags.require("out")?).map_err(|e| e.to_string())?);
    let report = headless::run(
        &session,
        &Playback {
            duration: Duration::from_secs(flags.number("seconds", 10)?),
            present_hz: flags.number("hz", 60)?,
            copy_pictures: flags.get("copy").unwrap_or("yes") == "yes",
        },
        &mut out,
    )
    .map_err(|error| error.to_string())?;
    out.flush().map_err(|error| error.to_string())?;
    let worker_stats = session.worker_stats(Duration::from_secs(2)).ok();
    Ok(json!({
        "shown": report.shown, "missing": report.missing, "late_dropped": report.late_dropped,
        "due_drop_ratio": report.due_drop_ratio, "lateness_ms": report.lateness_ms.json(),
        "copy_ms": report.copy_ms.json(), "cpu_seconds": report.cpu_seconds,
        "peak_rss_mib": report.peak_rss_mib, "seconds": report.seconds,
        "overruns": report.overruns, "library": session.library(),
        "worker": worker_stats.map(|s| json!({"decoded": s.decoded, "skipped": s.skipped, "delivered": s.delivered, "slot_waits": s.slot_waits})),
    }))
}

fn duration_and_fps(session: &MediaSession) -> Result<(i64, u32), String> {
    let info = session.info();
    Ok((
        info.duration_us.ok_or("the clip has no duration")?,
        (info.frame_rate_milli + 500) / 1000,
    ))
}

fn seek_command(flags: &Flags) -> Result<serde_json::Value, String> {
    let session = session(flags)?;
    let (duration_us, fps) = duration_and_fps(&session)?;
    let samples = seek::benchmark(
        &session,
        fps,
        duration_us,
        flags.number("count", 100)?,
        flags.number("seed", 1)?,
        Duration::from_millis(flags.number("settle-ms", 300)?),
        Duration::from_secs(10),
    )?;
    seek::summarize(&samples, flags.backend()?)
}

fn storm_command(flags: &Flags) -> Result<serde_json::Value, String> {
    let session = session(flags)?;
    let (duration_us, fps) = duration_and_fps(&session)?;
    let report = seek::storm(
        &session,
        fps,
        duration_us,
        flags.number("rounds", 200)?,
        Duration::from_millis(flags.number("gap-ms", 8)?),
        flags.number("seed", 1)?,
        Duration::from_secs(10),
    )?;
    Ok(json!({
        "seeks": report.seeks, "shown": report.shown,
        "violations": report.violations.len(), "first": report.violations.first(),
        "settled_on_target": report.settled_on_target, "final_frame": report.final_frame,
        "final_generation": report.final_generation,
        "last_seek_generation": report.last_seek_generation,
        "window_frames": fps,
    }))
}

fn matrix_command(flags: &Flags) -> Result<serde_json::Value, String> {
    let (worker, backend) = (flags.require("worker")?, flags.backend()?);
    let clock = if flags.get("clock") == Some("worker") {
        ClockMaster::Worker
    } else {
        ClockMaster::Host
    };
    let dir = PathBuf::from(flags.require("dir")?);
    let cells: Vec<_> = Container::ALL
        .into_iter()
        .map(|container| {
            matrix::probe_container(container, &dir, |path| {
                let mut spec = StreamSpec::new(worker.into(), backend);
                spec.cpus = Vec::new();
                let source = StreamSource::from_path(path)?;
                let (sink, captured) = CaptureSink::new(AUDIO, Duration::from_millis(100));
                let host_audio = clock == ClockMaster::Host;
                let caps = StreamCaps {
                    max_width: 640,
                    max_height: 360,
                    max_fps: 0,
                    audio: host_audio.then_some(AUDIO),
                    audio_lead_ms: 400,
                    clock,
                };
                let sink: Option<Box<dyn PcmSink>> = host_audio.then(|| Box::new(sink) as _);
                Ok((MediaSession::start(&spec, &source, caps, sink)?, captured))
            })
        })
        .collect();
    Ok(json!({ "markdown": matrix::markdown(flags.require("backend")?, &cells) }))
}

fn clips_command(flags: &Flags) -> Result<serde_json::Value, String> {
    let dir = PathBuf::from(flags.require("dir")?);
    let mut clip = Clip::new(Container::Mp4);
    clip.width = flags.number("width", 1920)?;
    clip.height = flags.number("height", 1080)?;
    clip.fps = flags.number("fps", 30)?;
    clip.seconds = flags.number("seconds", 600)?;
    clip.audio_tracks = flags.number("audio", 1)?;
    clip.gop = flags.number("gop", 60)?;
    clip.crf = flags.number("crf", 28)?;
    clip.noise = flags.number("noise", 0)?;
    let path = clip.generate(&dir).map_err(|error| error.to_string())?;
    Ok(json!({"clip": path, "bytes": path.metadata().map_or(0, |m| m.len())}))
}

fn zip_command(flags: &Flags) -> Result<serde_json::Value, String> {
    use lt_provider_zip::builder::Storage;
    let clip = PathBuf::from(flags.require("clip")?);
    let bytes = std::fs::read(&clip).map_err(|error| error.to_string())?;
    let storage = match flags.get("storage").unwrap_or("stored") {
        "stored" => Storage::Stored,
        "deflated" => Storage::Deflated,
        other => return Err(format!("unknown storage {other}")),
    };
    let out = PathBuf::from(flags.require("out")?);
    let (dir, name) = (
        out.parent().unwrap_or(std::path::Path::new(".")),
        out.file_name()
            .and_then(|n| n.to_str())
            .ok_or("--out needs a file name")?,
    );
    let member = flags.get("member").unwrap_or("clips/video.mp4");
    let path = media_fixtures::archive::write_zip(
        dir,
        name,
        &[
            ("001.txt", b"a page", Storage::Stored),
            (member, &bytes, storage),
        ],
    )
    .map_err(|error| error.to_string())?;
    Ok(json!({"zip": path, "member": member, "bytes": path.metadata().map_or(0, |m| m.len())}))
}

fn avsync_record(flags: &Flags) -> Result<serde_json::Value, String> {
    let mut capture = PulseCapture::open(flags.require("source")?).map_err(|e| e.to_string())?;
    let mut out = BufWriter::new(File::create(flags.require("out")?).map_err(|e| e.to_string())?);
    let stop = AtomicBool::new(false);
    let seconds: u64 = flags.number("seconds", 60)?;
    let deadline = monotonic_ns() + seconds * 1_000_000_000;
    let stopper = &stop;
    let found = std::thread::scope(|scope| {
        scope.spawn(move || {
            while monotonic_ns() < deadline {
                std::thread::sleep(Duration::from_millis(100));
            }
            stopper.store(true, std::sync::atomic::Ordering::Release);
        });
        avsync::record_clicks(&mut capture, 48_000, monotonic_ns, &mut out, &stop)
    })
    .map_err(|error| error.to_string())?;
    Ok(json!({"clicks": found}))
}

fn avsync_match(flags: &Flags) -> Result<serde_json::Value, String> {
    let read =
        |name: &str| std::fs::read_to_string(flags.require(name)?).map_err(|e| e.to_string());
    let (probe, clicks) = (read("probe")?, read("clicks")?);
    let flashes: Vec<u64> = probe
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .flat_map(|record| record["flashes"].as_array().cloned().unwrap_or_default())
        .filter_map(|flash| flash[1].as_u64().filter(|ns| *ns > 0))
        .collect();
    let clicks: Vec<u64> = clicks
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter_map(|record| record["click_ns"].as_u64())
        .collect();
    let window = flags.number("window-ms", 400_u64)? * 1_000_000;
    let (pairs, unmatched) = avsync::match_flashes(&flashes, &clicks, window);
    Ok(avsync::summarize(&pairs, unmatched))
}

fn check_audio(flags: &Flags) -> Result<serde_json::Value, String> {
    let sink = flags.require("sink")?;
    let root: u32 = flags.number("pid", 0)?;
    let (sink_index, _) = isolation::isolated_null_sink_index(&isolation::pactl("sinks")?, sink)?;
    let inputs = isolation::parse_sink_inputs(&isolation::pactl("sink-inputs")?)?;
    let pids = procstat::tree(root);
    let seen = isolation::check(&inputs, &pids, sink_index).map_err(|leak| leak.to_string())?;
    Ok(json!({"streams_of_the_tree": seen, "all_on": sink, "sink_index": sink_index}))
}

fn check_sink(flags: &Flags) -> Result<serde_json::Value, String> {
    let sink = flags.require("sink")?;
    let (index, count) = isolation::isolated_null_sink_index(&isolation::pactl("sinks")?, sink)?;
    Ok(json!({"null_sink": sink, "sink_index": index, "sinks": count}))
}

fn summarize_command(files: &[String]) -> Result<serde_json::Value, String> {
    let mut all = serde_json::Map::new();
    for file in files {
        let text = std::fs::read_to_string(file).map_err(|error| format!("{file}: {error}"))?;
        all.insert(file.clone(), summarize::summarize(&text)?.json());
    }
    Ok(all.into())
}

fn memsummary_command(files: &[String]) -> Result<serde_json::Value, String> {
    let mut all = serde_json::Map::new();
    for file in files {
        let text = std::fs::read_to_string(file).map_err(|error| format!("{file}: {error}"))?;
        all.insert(file.clone(), procstat::summarize_memwatch(&text)?);
    }
    Ok(all.into())
}

fn memwatch(args: &[String]) -> Result<serde_json::Value, String> {
    let (pid, out, every) = match args {
        [pid, out, every] => (
            pid.parse::<u32>().map_err(|_| "pid is a number")?,
            out,
            every.parse::<u64>().map_err(|_| "interval is a number")?,
        ),
        _ => return Err("usage: e-media memwatch PID OUT.jsonl SECONDS".into()),
    };
    let mut out = BufWriter::new(File::create(out).map_err(|error| error.to_string())?);
    let began = std::time::Instant::now();
    while std::path::Path::new(&format!("/proc/{pid}")).exists() {
        let samples = procstat::sample_tree(pid);
        writeln!(
            out,
            "{}",
            procstat::record(began.elapsed().as_secs_f64(), &samples)
        )
        .and_then(|()| out.flush())
        .map_err(|error| error.to_string())?;
        std::thread::sleep(Duration::from_secs(every));
    }
    Ok(json!({"watched": pid}))
}

/// Runs the subcommand in `args` (without the program name) and returns the
/// text to print.
///
/// # Errors
///
/// A message naming the problem; the caller prints it and exits non-zero.
pub fn run(args: &[String]) -> Result<String, String> {
    let (command, rest) = args.split_first().ok_or(USAGE)?;
    let flags = || Flags::parse(rest);
    let value = match command.as_str() {
        "playback" => playback(&flags()?)?,
        "seek" => seek_command(&flags()?)?,
        "storm" => storm_command(&flags()?)?,
        "matrix" => matrix_command(&flags()?)?,
        "clips" => clips_command(&flags()?)?,
        "zip" => zip_command(&flags()?)?,
        "avsync-record" => avsync_record(&flags()?)?,
        "avsync-match" => avsync_match(&flags()?)?,
        "check-audio" => check_audio(&flags()?)?,
        "check-sink" => check_sink(&flags()?)?,
        "summarize" => summarize_command(rest)?,
        "memsummary" => memsummary_command(rest)?,
        "memwatch" => memwatch(rest)?,
        other => return Err(format!("unknown subcommand {other}\n{USAGE}")),
    };
    Ok(value.to_string())
}

/// The usage text.
pub const USAGE: &str = "usage: e-media <playback|seek|storm|matrix|clips|zip|avsync-record|avsync-match|check-audio|check-sink|summarize|memsummary|memwatch> [--flag value]…";

#[cfg(test)]
mod tests {
    use super::*;

    fn words(text: &str) -> Vec<String> {
        text.split_whitespace().map(str::to_owned).collect()
    }

    #[test]
    fn flags_parse_pairs_and_name_what_is_wrong() {
        let flags = Flags::parse(&words("--worker w --backend mpv --n 5 --cpus 0,1")).unwrap();
        assert_eq!(flags.require("worker"), Ok("w"));
        assert_eq!(flags.backend(), Ok(BackendKind::Mpv));
        assert_eq!(flags.number("n", 1_u32), Ok(5));
        assert_eq!(flags.number("missing", 7_u32), Ok(7));
        assert_eq!(flags.cpus(), Ok(vec![0, 1]));
        assert_eq!(
            Flags::parse(&words("--cpus 0-1,4")).unwrap().cpus(),
            Ok(vec![0, 1, 4])
        );
        assert!(
            flags
                .require("nope")
                .unwrap_err()
                .contains("--nope is required")
        );
        assert!(
            Flags::parse(&words("--n"))
                .unwrap_err()
                .contains("needs a value")
        );
        assert!(
            Flags::parse(&words("stray"))
                .unwrap_err()
                .contains("unexpected")
        );
        assert!(
            Flags::parse(&words("--n x"))
                .unwrap()
                .number("n", 1_u32)
                .is_err()
        );
        assert!(
            Flags::parse(&words("--backend nope"))
                .unwrap()
                .backend()
                .is_err()
        );
        assert!(Flags::parse(&words("--cpus a")).unwrap().cpus().is_err());
    }

    #[test]
    fn unknown_commands_and_missing_arguments_print_usage_or_the_gap() {
        assert_eq!(run(&[]), Err(USAGE.to_owned()));
        assert!(
            run(&words("frobnicate"))
                .unwrap_err()
                .contains("unknown subcommand")
        );
        assert!(
            run(&words("playback"))
                .unwrap_err()
                .contains("--worker is required")
        );
        assert!(
            run(&words("memwatch 1"))
                .unwrap_err()
                .contains("usage: e-media memwatch")
        );
        assert!(
            run(&words("summarize /nonexistent/file"))
                .unwrap_err()
                .contains("/nonexistent/file")
        );
        assert!(run(&words("avsync-match --probe /nonexistent")).is_err());
        assert!(run(&words("check-audio --sink agent-test --pid x")).is_err());
        assert!(run(&words("check-sink")).is_err());
        assert!(run(&words("clips --dir /nonexistent/dir --seconds 1")).is_err());
    }

    #[test]
    fn a_probe_log_and_a_click_log_become_a_sync_summary() {
        let dir = tempfile::tempdir().unwrap();
        let probe = dir.path().join("probe.jsonl");
        let clicks = dir.path().join("clicks.jsonl");
        std::fs::write(
            &probe,
            "{\"flashes\":[[0,1000000000],[30,2040000000]]}\n{\"flashes\":[[60,3000000000]]}\n",
        )
        .unwrap();
        std::fs::write(
            &clicks,
            "{\"click_ns\":1010000000}\n{\"click_ns\":2000000000}\n{\"click_ns\":2990000000}\n",
        )
        .unwrap();
        let out = run(&words(&format!(
            "avsync-match --probe {} --clicks {}",
            probe.display(),
            clicks.display()
        )))
        .unwrap();
        let summary: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(summary["matched"], 3);
        assert_eq!(summary["abs_offset_ms"]["max"], 40.0);
    }

    #[test]
    fn a_zip_holds_the_clip_as_a_playable_member_in_either_storage() {
        let dir = tempfile::tempdir().unwrap();
        let clip = dir.path().join("c.bin");
        std::fs::write(&clip, vec![7_u8; 3000]).unwrap();
        for storage in ["stored", "deflated"] {
            let zip = dir.path().join(format!("{storage}.zip"));
            let out = run(&words(&format!(
                "zip --clip {} --out {} --storage {storage} --member m/x.mp4",
                clip.display(),
                zip.display()
            )))
            .unwrap();
            assert!(out.contains("m/x.mp4"));
            let source = media_fixtures::archive::member_source(&zip, "m/x.mp4").unwrap();
            assert_eq!(source.len, 3000);
        }
        let bad = run(&words(&format!(
            "zip --clip {} --out x.zip --storage nope",
            clip.display()
        )));
        assert!(bad.unwrap_err().contains("unknown storage"));
        assert!(run(&words("zip --clip /nonexistent --out x.zip")).is_err());
    }

    #[test]
    fn a_run_summary_reads_the_files_it_is_given() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("run.jsonl");
        std::fs::write(&file, "{\"t\":1,\"shown\":30,\"missing\":0}\n").unwrap();
        let out = run(&["summarize".into(), file.display().to_string()]).unwrap();
        let summary: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(summary[file.display().to_string()]["shown"], 30);
    }

    #[test]
    fn clips_and_the_container_matrix_run_end_to_end_against_the_scripted_path() {
        let dir = tempfile::tempdir().unwrap();
        let out = run(&words(&format!(
            "clips --dir {} --width 320 --height 180 --seconds 1 --audio 0",
            dir.path().display()
        )))
        .unwrap();
        let clip: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert!(clip["bytes"].as_u64().unwrap() > 1000);
        // No worker binary exists in this test: the matrix reports every
        // container as failing to start rather than panicking.
        let table = run(&words(&format!(
            "matrix --worker /nonexistent/worker --backend ffmpeg --dir {}",
            dir.path().display()
        )))
        .unwrap();
        assert_eq!(table.matches("spawn failed").count(), 6, "{table}");
    }

    #[test]
    fn the_session_flags_reject_what_cannot_start() {
        let dir = tempfile::tempdir().unwrap();
        let clip = dir.path().join("c.bin");
        std::fs::write(&clip, b"x").unwrap();
        let line = |extra: &str| {
            format!(
                "--worker /nonexistent --backend synthetic --clip {} {extra}",
                clip.display()
            )
        };
        let unreachable_audio = format!("unix:{}", dir.path().join("no-audio").display());
        for (extra, why) in [
            ("--box 12", "takes WxH"),
            ("--clock sun", "unknown clock"),
            ("--sink agent-test-does-not-exist", "audio sink"),
            ("", "spawn failed"),
        ] {
            let error = session_on(
                &Flags::parse(&words(&line(extra))).unwrap(),
                Some(&unreachable_audio),
            )
            .err()
            .unwrap();
            assert!(error.contains(why), "{extra}: {error}");
        }
        let missing = session(
            &Flags::parse(&words(
                "--worker w --backend synthetic --clip /nonexistent/x",
            ))
            .unwrap(),
        );
        assert!(missing.is_err());
    }
}
