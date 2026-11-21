//! Seek latency and the stale-frame check (PLAN §13: seek p95 ≤ 350 ms on a
//! local indexed file; a stale frame never overwrites a newer seek).

use std::time::{Duration, Instant};

use lt_format_api::stream::{BackendKind, SeekMode, pattern};
use lt_format_host::stream::{FrameLease, MediaSession};
use serde_json::json;

use crate::stats::{Summary, XorShift};

fn counter(lease: &FrameLease) -> Option<u32> {
    pattern::frame_index(
        lease.pixels(),
        lease.stride(),
        lease.width(),
        lease.height(),
    )
}

/// The frame that covers `pts_us` in a clip at `fps`: the last one starting at
/// or before it, with start times rounded down to the microsecond.
#[must_use]
pub fn frame_at(pts_us: i64, fps: u32) -> u32 {
    let pts_us = pts_us.max(0);
    let start = |index: u32| i64::from(index) * 1_000_000 / i64::from(fps);
    let mut index = u32::try_from(pts_us * i64::from(fps) / 1_000_000).unwrap_or(u32::MAX);
    while start(index.saturating_add(1)) <= pts_us && index < u32::MAX {
        index += 1;
    }
    index
}

/// The middle of frame `index`: a target no backend's rounding of frame
/// start times can move into a neighbouring frame.
#[must_use]
pub fn mid_frame_us(index: u32, fps: u32) -> i64 {
    (2 * i64::from(index) + 1) * 1_000_000 / (2 * i64::from(fps))
}

/// What one seek cost.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SeekSample {
    /// Requested media time.
    pub target_us: i64,
    /// From the call to the first frame handed to the presenter.
    pub latency_ms: f64,
    /// From the call to the worker adopting the generation.
    pub flush_ms: Option<f64>,
    /// From the call to FFmpeg completing the demux seek and decoder resets.
    pub flush_complete_ms: Option<f64>,
    /// From the call to the first frame of the generation reaching the host.
    pub first_frame_ms: Option<f64>,
    /// Whether the first picture was the one covering the target.
    pub exact: bool,
}

fn poll_for_frame(session: &MediaSession, timeout: Duration) -> Option<FrameLease> {
    let until = Instant::now() + timeout;
    while Instant::now() < until {
        if let Some(lease) = session.next_frame() {
            return Some(lease);
        }
        session.wait_activity(Duration::from_millis(1));
    }
    None
}

/// Seeks `count` times to seeded random targets of a clip `duration_us` long
/// at `fps`, letting playback settle for `settle` between seeks.
///
/// # Errors
///
/// A message when a seek produced no frame within `timeout`.
pub fn benchmark(
    session: &MediaSession,
    fps: u32,
    duration_us: i64,
    count: usize,
    seed: u64,
    settle: Duration,
    timeout: Duration,
) -> Result<Vec<SeekSample>, String> {
    let mut rng = XorShift::new(seed);
    session.play().map_err(|error| error.to_string())?;
    let span = u64::try_from(duration_us - 3_000_000).unwrap_or(0);
    let mut samples = Vec::with_capacity(count);
    for _ in 0..count {
        let settled = Instant::now() + settle;
        while Instant::now() < settled {
            drop(session.next_frame());
            session.wait_activity(Duration::from_millis(4));
        }
        let frame = u32::try_from(rng.below(span * u64::from(fps) / 1_000_000)).unwrap_or(0);
        let target_us = mid_frame_us(frame, fps);
        let issued = Instant::now();
        let generation = session
            .seek(target_us, SeekMode::Exact)
            .map_err(|error| error.to_string())?;
        let lease = poll_for_frame(session, timeout)
            .ok_or_else(|| format!("no frame {timeout:?} after a seek to {target_us} us"))?;
        let latency_ms = issued.elapsed().as_secs_f64() * 1000.0;
        let exact =
            lease.generation() == generation && counter(&lease) == Some(frame_at(target_us, fps));
        drop(lease);
        let record = loop {
            if let Some(record) = session.seek_timing(generation) {
                break record;
            }
            if issued.elapsed() >= timeout {
                return Err(format!(
                    "missing seek timing for generation {generation} after {timeout:?}"
                ));
            }
            session.wait_activity(Duration::from_millis(1));
        };
        let since = |at: u64| at.saturating_sub(record.issued_us) as f64 / 1000.0;
        samples.push(SeekSample {
            target_us,
            latency_ms,
            flush_ms: record.flushed_us.map(since),
            flush_complete_ms: record.flush_complete_us.map(since),
            first_frame_ms: record.first_frame_us.map(since),
            exact,
        });
    }
    session.take_records();
    Ok(samples)
}

/// The seek benchmark's summary as JSON.
///
/// # Errors
///
/// The FFmpeg flush-completion p95 exceeds the 350 ms Spike E budget, or
/// some completion times are missing.
pub fn summarize(
    samples: &[SeekSample],
    backend: BackendKind,
) -> Result<serde_json::Value, String> {
    let mut summary = json!({
        "seeks": samples.len(),
        "exact": samples.iter().filter(|s| s.exact).count(),
        "latency_ms": Summary::of(samples.iter().map(|s| s.latency_ms).collect()).json(),
        "flush_ms": Summary::of(samples.iter().filter_map(|s| s.flush_ms).collect()).json(),
        "first_frame_ms": Summary::of(samples.iter().filter_map(|s| s.first_frame_ms).collect()).json(),
    });
    if backend == BackendKind::Ffmpeg {
        let completion = Summary::of(samples.iter().filter_map(|s| s.flush_complete_ms).collect());
        summary["flush_complete_ms"] = completion.json();
        let passed = completion.n > 0 && completion.n == samples.len() && completion.p95 <= 350.0;
        summary["flush_gate_passed"] = json!(passed);
        if !passed {
            return Err(format!(
                "FFmpeg seek flush gate requires all samples and p95 ≤ 350 ms: {summary}"
            ));
        }
    }
    Ok(summary)
}

/// What a seek storm found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StormReport {
    /// Seeks issued.
    pub seeks: usize,
    /// Pictures shown while the storm ran.
    pub shown: usize,
    /// Pictures that came from an older seek than the latest, or from the
    /// wrong place for the latest.
    pub violations: Vec<String>,
    /// Whether the picture after the last seek was the one it asked for.
    pub settled_on_target: bool,
    /// The frame counter of the first picture after the last seek.
    pub final_frame: Option<u32>,
    /// The generation of that picture.
    pub final_generation: Option<u32>,
    /// The generation the last seek returned.
    pub last_seek_generation: u32,
}

/// A storm target's acceptance window: one second of frames. Targets sit in
/// disjoint slots of the clip, so a picture from an earlier seek is never
/// inside the window of a later one.
const fn storm_window_frames(fps: u32) -> u32 {
    fps
}

/// Issues `rounds` seeks `gap` apart to seeded targets of a clip at `fps`,
/// polling after each, and checks that every picture shown belongs to the
/// latest seek and lies within one second after its target. Each seek gets
/// its own slot of the clip, visited in a seeded order, so the windows of two
/// seeks never overlap.
///
/// # Errors
///
/// A message when the clip is too short for `rounds` disjoint windows, or
/// the final seek produced no frame within `timeout`.
pub fn storm(
    session: &MediaSession,
    fps: u32,
    duration_us: i64,
    rounds: usize,
    gap: Duration,
    seed: u64,
    timeout: Duration,
) -> Result<StormReport, String> {
    let mut rng = XorShift::new(seed);
    let window = storm_window_frames(fps);
    let span_frames =
        u64::try_from(duration_us - 5_000_000).unwrap_or(0) * u64::from(fps) / 1_000_000;
    let slot = span_frames / rounds.max(1) as u64;
    if slot < u64::from(window) * 2 {
        return Err(format!(
            "a clip of {span_frames} frames has no disjoint {window}-frame windows for {rounds} seeks"
        ));
    }
    let mut slots: Vec<u64> = (0..rounds as u64).collect();
    for i in (1..slots.len()).rev() {
        let j = usize::try_from(rng.below(i as u64 + 1)).unwrap_or(0);
        slots.swap(i, j);
    }
    session.play().map_err(|error| error.to_string())?;
    let (mut violations, mut shown, mut last_frame) = (Vec::new(), 0, 0_u32);
    let mut first_after_last: Option<(Option<u32>, u32)> = None;
    let mut last_seek_generation = 0;
    for (round, slot_index) in slots.into_iter().enumerate() {
        let start = slot_index * slot + rng.below(slot - u64::from(window));
        let frame = u32::try_from(start).unwrap_or(0);
        let target_us = mid_frame_us(frame, fps);
        last_frame = frame;
        first_after_last = None;
        let generation = session
            .seek(target_us, SeekMode::Exact)
            .map_err(|error| error.to_string())?;
        last_seek_generation = generation;
        let until = Instant::now() + gap;
        while Instant::now() < until {
            if let Some(lease) = session.next_frame() {
                shown += 1;
                let seen = counter(&lease);
                first_after_last = first_after_last.or(Some((seen, lease.generation())));
                let near = seen.is_some_and(|c| c >= frame && c < frame + window);
                if lease.generation() != generation || !near {
                    violations.push(format!(
                        "round {round}: generation {} (want {generation}), counter {seen:?} (want {frame}..{})",
                        lease.generation(),
                        frame + window
                    ));
                }
            }
            session.wait_activity(Duration::from_millis(1));
        }
    }
    let (landed, landed_generation) = match first_after_last {
        Some((seen, generation)) => (seen, Some(generation)),
        None => {
            let lease = poll_for_frame(session, timeout).ok_or("no frame after the last seek")?;
            (counter(&lease), Some(lease.generation()))
        }
    };
    Ok(StormReport {
        seeks: rounds,
        shown,
        violations,
        settled_on_target: landed == Some(last_frame),
        final_frame: landed,
        final_generation: landed_generation,
        last_seek_generation,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::headless::tests::scripted_session;

    #[test]
    fn a_mid_frame_target_stays_inside_its_frame_whatever_the_rounding() {
        for fps in [24, 30, 60] {
            for index in [0, 1, 1289, 5850, 17_999] {
                let target = mid_frame_us(index, fps);
                assert_eq!(frame_at(target, fps), index, "{fps} fps frame {index}");
                // Half a frame from either edge, far above microsecond rounding.
                let half_frame = 1_000_000 / i64::from(fps) / 2;
                let start = i64::from(index) * 1_000_000 / i64::from(fps);
                assert!(target - start >= half_frame - 1);
            }
        }
    }

    #[test]
    fn frames_are_found_by_time() {
        assert_eq!(frame_at(0, 30), 0);
        assert_eq!(frame_at(1_000_000, 30), 30);
        assert_eq!(frame_at(-5, 30), 0);
        assert_eq!(frame_at(33_332, 30), 0);
        assert_eq!(frame_at(33_333, 30), 1);
        assert_eq!(frame_at(1_000_000 * 1289 / 30, 30), 1289);
    }

    #[test]
    fn a_benchmark_lands_exactly_and_reports_where_the_time_went() {
        let (session, worker) = scripted_session(3000);
        // The scripted worker keeps filling slots while the host holds each
        // seek target. The benchmark still measures elapsed seek time.
        session.set_rate(0).unwrap();
        let samples = benchmark(
            &session,
            30,
            100_000_000,
            12,
            7,
            Duration::ZERO,
            Duration::from_secs(5),
        )
        .unwrap();
        assert_eq!(samples.len(), 12);
        assert!(samples.iter().all(|s| s.exact), "{samples:?}");
        for sample in &samples {
            let flushed = sample.flush_ms.unwrap();
            let received = sample.first_frame_ms.unwrap();
            assert!(0.0 <= flushed && flushed <= received && received <= sample.latency_ms);
        }
        let summary = summarize(&samples, BackendKind::Synthetic).unwrap();
        assert_eq!(summary["seeks"], 12);
        assert_eq!(summary["exact"], 12);
        assert!(summary["latency_ms"]["p95"].as_f64().unwrap() > 0.0);
        drop(session);
        worker.join().unwrap();
    }

    #[test]
    fn the_flush_gate_requires_every_seek_and_accepts_the_budget_boundary() {
        let mut sample = SeekSample {
            target_us: 0,
            latency_ms: 3.0,
            flush_ms: Some(0.1),
            flush_complete_ms: Some(350.0),
            first_frame_ms: Some(2.0),
            exact: true,
        };
        let gate = |samples: &[SeekSample]| summarize(samples, BackendKind::Ffmpeg);
        assert_eq!(gate(&[sample]).unwrap()["flush_gate_passed"], true);
        let mut samples = vec![sample; 20];
        sample.flush_complete_ms = Some(350.001);
        samples[0] = sample;
        assert!(gate(&samples).is_ok(), "one outlier is above p95");
        assert!(gate(&[sample]).is_err());
        sample.flush_complete_ms = None;
        samples[0] = sample;
        assert!(gate(&samples).is_err());
        assert!(gate(&[]).is_err());
    }

    #[test]
    fn a_storm_with_a_correct_session_has_no_violations() {
        let (session, worker) = scripted_session(3000);
        session.set_rate(0).unwrap();
        let report = storm(
            &session,
            30,
            100_000_000,
            40,
            Duration::from_millis(6),
            9,
            Duration::from_secs(5),
        )
        .unwrap();
        assert_eq!(report.seeks, 40);
        assert!(report.violations.is_empty(), "{:?}", report.violations);
        assert!(report.settled_on_target);
        assert_eq!(report.final_generation, Some(report.last_seek_generation));
        assert!(report.final_frame.is_some());
        drop(session);
        worker.join().unwrap();
    }

    #[test]
    fn a_clip_too_short_for_disjoint_windows_is_refused() {
        let (session, worker) = scripted_session(3000);
        let error = storm(
            &session,
            30,
            20_000_000,
            200,
            Duration::from_millis(6),
            9,
            Duration::from_secs(1),
        )
        .unwrap_err();
        assert!(error.contains("no disjoint"), "{error}");
        drop(session);
        worker.join().unwrap();
    }

    #[test]
    fn a_session_that_never_answers_a_seek_is_reported() {
        let (session, worker) = scripted_session(5);
        let error = benchmark(
            &session,
            30,
            100_000_000,
            1,
            1,
            Duration::from_millis(5),
            Duration::from_millis(100),
        )
        .unwrap_err();
        // The scripted clip has five frames: any target past them yields none.
        assert!(error.contains("no frame"), "{error}");
        drop(session);
        worker.join().unwrap();
    }
}
