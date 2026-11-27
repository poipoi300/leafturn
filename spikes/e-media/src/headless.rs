//! Playback without a window: a presenter thread polling the session at a
//! display's rate, with the cost of presentation reduced to one copy of each
//! shown picture. It measures the decode, queue, clock and copy path; the
//! window adds GPUI's atlas upload, which `lt-media-probe` measures.

use std::io::Write;
use std::time::{Duration, Instant};

use lt_format_api::stream::pattern;
use lt_format_host::stream::MediaSession;
use serde_json::json;

use crate::procstat;
use crate::stats::Summary;

/// `CLOCK_MONOTONIC` in nanoseconds, the clock every process of a
/// measurement shares.
#[must_use]
pub fn monotonic_ns() -> u64 {
    let now = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
    u64::try_from(now.tv_sec).unwrap_or(0) * 1_000_000_000 + u64::try_from(now.tv_nsec).unwrap_or(0)
}

/// How to play.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Playback {
    /// Wall time to play for.
    pub duration: Duration,
    /// Presenter polls per second.
    pub present_hz: u32,
    /// Copy each shown picture, as presentation does.
    pub copy_pictures: bool,
}

/// One picture the presenter took.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Taken {
    /// `CLOCK_MONOTONIC` when it was taken.
    pub mono_ns: u64,
    /// Its generation.
    pub generation: u32,
    /// The counter in its pixels.
    pub counter: Option<u32>,
    /// Whether it is a flash frame.
    pub flash: bool,
    /// The clock minus its pts, in milliseconds: how late it was shown.
    pub lateness_ms: f64,
    /// The cost of copying it.
    pub copy: Duration,
}

/// Frames missing from the counter sequence, by generation run.
#[must_use]
pub fn missing(taken: &[Taken]) -> u64 {
    let mut missing = 0;
    let mut previous: Option<(u32, u32)> = None;
    for picture in taken {
        let Some(counter) = picture.counter else {
            previous = None;
            continue;
        };
        if let Some((generation, last)) = previous
            && generation == picture.generation
            && counter > last
        {
            missing += u64::from(counter - last - 1);
        }
        previous = Some((picture.generation, counter));
    }
    missing
}

/// What a playback run found.
#[derive(Clone, Debug, PartialEq)]
pub struct Report {
    /// Pictures shown.
    pub shown: u64,
    /// Frames missing from the counter sequence.
    pub missing: u64,
    /// Frames the scheduler dropped as late.
    pub late_dropped: u64,
    /// Late drops over frames that came due.
    pub due_drop_ratio: f64,
    /// Lateness of shown pictures, in milliseconds.
    pub lateness_ms: Summary,
    /// Copy time per picture, in milliseconds.
    pub copy_ms: Summary,
    /// Worker plus host CPU seconds used during the run.
    pub cpu_seconds: f64,
    /// Peak resident MiB of worker plus host.
    pub peak_rss_mib: f64,
    /// Seconds played.
    pub seconds: f64,
    /// Polls the presenter missed because it was late for them.
    pub overruns: u64,
}

fn tree_totals(root: u32) -> (f64, f64) {
    let samples = procstat::sample_tree(root);
    (
        samples.iter().map(|s| s.cpu_seconds).sum(),
        samples.iter().map(|s| s.rss_mib).sum(),
    )
}

/// Plays `session` for `playback.duration`, writing one JSON line per second
/// to `out` and flushing it, and returns the totals. The caller has bound the
/// session; this starts it.
///
/// # Errors
///
/// Failures of the session or the writer.
pub fn run(
    session: &MediaSession,
    playback: &Playback,
    out: &mut dyn Write,
) -> std::io::Result<Report> {
    let root = std::process::id();
    let (cpu_start, _) = tree_totals(root);
    session
        .play()
        .map_err(|error| std::io::Error::other(error.to_string()))?;
    let period = Duration::from_secs(1) / playback.present_hz.max(1);
    let began = Instant::now();
    let (mut next_poll, mut next_second) = (began, began + Duration::from_secs(1));
    let (mut all, mut second_buffer): (Vec<Taken>, Vec<Taken>) = (Vec::new(), Vec::new());
    let (mut copies, mut overruns, mut peak_rss, mut seconds) = (Vec::new(), 0_u64, 0.0_f64, 0_u64);
    let mut scratch = Vec::new();
    while began.elapsed() < playback.duration {
        if let Some(error) = session.error() {
            return Err(std::io::Error::other(format!("stream failed: {error}")));
        }
        let now = Instant::now();
        if now >= next_poll {
            if now > next_poll + period {
                overruns += 1;
            }
            next_poll += period;
            if let Some(lease) = session.next_frame() {
                let taken_at = monotonic_ns();
                let started = Instant::now();
                if playback.copy_pictures {
                    scratch.clear();
                    scratch.extend_from_slice(lease.pixels());
                }
                let copy = started.elapsed();
                let (stride, w, h) = (lease.stride(), lease.width(), lease.height());
                let taken = Taken {
                    mono_ns: taken_at,
                    generation: lease.generation(),
                    counter: pattern::frame_index(lease.pixels(), stride, w, h),
                    flash: pattern::is_flash(lease.pixels(), stride, w, h),
                    lateness_ms: (session.clock_us() - lease.pts_us()) as f64 / 1000.0,
                    copy,
                };
                copies.push(copy.as_secs_f64() * 1000.0);
                second_buffer.push(taken);
            }
        }
        if now >= next_second {
            next_second += Duration::from_secs(1);
            seconds += 1;
            let (cpu, rss) = tree_totals(root);
            peak_rss = peak_rss.max(rss);
            let (scheduler, host) = session.stats();
            let line = json!({
                "t": seconds,
                "shown": second_buffer.len(),
                "missing": missing(&second_buffer),
                "lateness_ms": Summary::of(second_buffer.iter().map(|t| t.lateness_ms).collect()).json(),
                "lateness_raw_ms": second_buffer.iter().map(|t| t.lateness_ms).collect::<Vec<_>>(),
                "copy_ms": Summary::of(second_buffer.iter().map(|t| t.copy.as_secs_f64() * 1000.0).collect()).json(),
                "presented": scheduler.presented,
                "late_dropped": scheduler.late_dropped,
                "stale_dropped": scheduler.stale_dropped,
                "frames_received": host.frames_received,
                "audio_chunks": host.audio_chunks,
                "clock_us": session.clock_us(),
                "cpu_s": cpu - cpu_start,
                "rss_mib": rss,
                "overruns": overruns,
                "flashes": second_buffer.iter().filter(|t| t.flash).map(|t| json!([t.counter, t.mono_ns])).collect::<Vec<_>>(),
            });
            writeln!(out, "{line}")?;
            out.flush()?;
            all.append(&mut second_buffer);
        }
        let until = next_poll.min(next_second);
        if let Some(wait) = until.checked_duration_since(Instant::now()) {
            session.wait_activity(wait.min(Duration::from_millis(2)));
        }
    }
    all.append(&mut second_buffer);
    let (scheduler, _) = session.stats();
    let (cpu_end, rss_end) = tree_totals(root);
    Ok(Report {
        shown: all.len() as u64,
        missing: missing(&all),
        late_dropped: scheduler.late_dropped,
        due_drop_ratio: scheduler.due_drop_ratio(),
        lateness_ms: Summary::of(all.iter().map(|t| t.lateness_ms).collect()),
        copy_ms: Summary::of(copies),
        cpu_seconds: cpu_end - cpu_start,
        peak_rss_mib: peak_rss.max(rss_end),
        seconds: began.elapsed().as_secs_f64(),
        overruns,
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use std::os::unix::net::UnixStream;
    use std::path::PathBuf;

    use lt_format_api::stream::{BackendKind, ClockMaster, StreamCaps};
    use lt_format_host::stream::testing::{Script, scripted_worker};
    use lt_format_host::stream::{StreamSource, StreamSpec};

    use super::*;

    pub fn scripted_session(frames: u32) -> (MediaSession, std::thread::JoinHandle<()>) {
        let (ours, theirs) = UnixStream::pair().unwrap();
        let worker = scripted_worker(theirs, Script::new(frames));
        let caps = StreamCaps {
            max_width: 640,
            max_height: 360,
            max_fps: 0,
            audio: None,
            audio_lead_ms: 0,
            clock: ClockMaster::Host,
        };
        let source =
            StreamSource::from_span(std::fs::File::open("/dev/null").unwrap(), 0, 0, None).unwrap();
        let spec = StreamSpec::new(PathBuf::from("unused"), BackendKind::Synthetic);
        (
            MediaSession::attach(&spec, ours, &source, caps, None).unwrap(),
            worker,
        )
    }

    fn taken(counter: Option<u32>, generation: u32) -> Taken {
        Taken {
            mono_ns: 0,
            generation,
            counter,
            flash: false,
            lateness_ms: 0.0,
            copy: Duration::ZERO,
        }
    }

    #[test]
    fn counter_gaps_count_as_missing_within_a_generation() {
        let run: Vec<_> = [0, 1, 4, 5, 9].iter().map(|c| taken(Some(*c), 0)).collect();
        assert_eq!(missing(&run), 2 + 3);
        let seek = [
            taken(Some(10), 0),
            taken(Some(100), 1),
            taken(None, 1),
            taken(Some(105), 1),
            taken(Some(107), 1),
        ];
        assert_eq!(missing(&seek), 1);
        assert_eq!(missing(&[]), 0);
    }

    #[test]
    fn a_run_reports_every_second_and_accounts_for_frames() {
        let (session, worker) = scripted_session(600);
        let mut out = Vec::new();
        let playback = Playback {
            duration: Duration::from_millis(2300),
            present_hz: 120,
            copy_pictures: true,
        };
        let report = run(&session, &playback, &mut out).unwrap();
        let lines: Vec<serde_json::Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0]["t"], 1);
        assert_eq!(lines[1]["t"], 2);
        let (presented, _) = session.take_records();
        let first = crate::seek::frame_at(presented.first().unwrap().pts_us, 30);
        let last = crate::seek::frame_at(presented.last().unwrap().pts_us, 30);
        assert_eq!(report.shown, presented.len() as u64);
        assert_eq!(report.shown + report.missing, u64::from(last - first + 1));
        assert!(report.cpu_seconds >= 0.0 && report.peak_rss_mib > 1.0);
        assert_eq!(report.lateness_ms.n as u64, report.shown);
        assert_eq!(report.copy_ms.n as u64, report.shown);
        drop(session);
        worker.join().unwrap();
    }

    #[test]
    fn a_failed_stream_ends_the_run_with_its_error() {
        let (ours, theirs) = UnixStream::pair().unwrap();
        let worker = scripted_worker(theirs, Script::new(100).failing_at(3));
        let caps = StreamCaps {
            max_width: 640,
            max_height: 360,
            max_fps: 0,
            audio: None,
            audio_lead_ms: 0,
            clock: ClockMaster::Host,
        };
        let source =
            StreamSource::from_span(std::fs::File::open("/dev/null").unwrap(), 0, 0, None).unwrap();
        let spec = StreamSpec::new(PathBuf::from("unused"), BackendKind::Synthetic);
        let session = MediaSession::attach(&spec, ours, &source, caps, None).unwrap();
        let playback = Playback {
            duration: Duration::from_secs(10),
            present_hz: 60,
            copy_pictures: false,
        };
        let error = run(&session, &playback, &mut Vec::new()).unwrap_err();
        assert!(error.to_string().contains("stream failed"), "{error}");
        drop(session);
        worker.join().unwrap();
    }

    #[test]
    fn the_monotonic_clock_advances() {
        let first = monotonic_ns();
        std::thread::sleep(Duration::from_millis(2));
        assert!(monotonic_ns() > first);
    }
}
