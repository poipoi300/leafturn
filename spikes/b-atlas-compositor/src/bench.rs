//! The rung 2 and rung 3 benchmarks over the drag-rotate workload.

use std::num::NonZeroUsize;
use std::time::{Duration, Instant};

use lt_fx::offscreen::{FxError, Offscreen};
use lt_raster::compose::{Composition, Filter, SpriteLevel, compose};
use lt_raster::image::Bgra8Image;

use crate::rotate::{Workload, drag_angles};

const BACKGROUND: [u8; 4] = [33, 31, 31, 255];

/// Nearest-rank percentiles of millisecond samples as JSON.
#[must_use]
pub fn summary(mut ms: Vec<f64>) -> serde_json::Value {
    if ms.is_empty() {
        return serde_json::json!({ "n": 0 });
    }
    ms.sort_by(f64::total_cmp);
    let rank = |p: f64| {
        #[allow(
            clippy::cast_precision_loss,
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss
        )]
        let index = ((p * ms.len() as f64).ceil() as usize).clamp(1, ms.len()) - 1;
        ms[index]
    };
    serde_json::json!({
        "n": ms.len(),
        "p50": rank(0.5),
        "p95": rank(0.95),
        "p99": rank(0.99),
        "max": ms[ms.len() - 1],
    })
}

fn millis(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1e3
}

/// Rung 2: CPU-composites `frames` drag frames at `scale` of the viewport
/// with `threads` workers and returns each frame's time in milliseconds.
#[must_use]
pub fn rung2(work: &Workload, scale: f64, threads: NonZeroUsize, frames: u32) -> Vec<f64> {
    let level = work.level(scale);
    let sprites = work.sprites(level);
    let source = SpriteLevel::new(&work.pyramid, level, |key| sprites.get(&key));
    let (width, height) = work.output_size(scale);
    let mut out = Bgra8Image::filled(width, height, [0; 4]);
    drag_angles(frames)
        .into_iter()
        .map(|angle| {
            let job = Composition {
                device_to_level: work.device_to_level(angle, scale),
                filter: Filter::Bilinear,
                background: BACKGROUND,
            };
            let started = Instant::now();
            let stats = compose(&mut out, &source, &job, threads);
            assert_eq!(stats.missing, 0, "every sprite of the level is resident");
            millis(started.elapsed())
        })
        .collect()
}

/// Rung 3 timings of one configuration, in milliseconds.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Rung3 {
    /// CPU encode and submit per pass.
    pub encode: Vec<f64>,
    /// GPU execution per pass, when the adapter has timestamps.
    pub gpu: Vec<f64>,
    /// Submission to pixels in CPU memory, one pass at a time.
    pub latency: Vec<f64>,
    /// Interval between finished passes with two passes in flight.
    pub pipelined: Vec<f64>,
}

/// Rung 3: renders `frames` drag frames at `scale` of the viewport on the
/// GPU and reads each back, first one at a time, then two in flight.
///
/// # Errors
///
/// Fails when the GPU pass fails.
pub fn rung3(
    gpu: &mut Offscreen,
    work: &Workload,
    scale: f64,
    frames: u32,
) -> Result<Rung3, FxError> {
    let level = work.level(scale);
    let source = gpu.upload(&work.level_image(level))?;
    let (width, height) = work.output_size(scale);
    let mut out = Bgra8Image::filled(width, height, [0; 4]);
    let job = |angle| Composition {
        device_to_level: work.device_to_level(angle, scale),
        filter: Filter::Bilinear,
        background: BACKGROUND,
    };
    let angles = drag_angles(frames);
    let mut result = Rung3::default();
    // Warm the pipeline and the target before timing.
    gpu.render(&source, &job(0.0), &mut out)?;
    for &angle in &angles {
        let timing = gpu.render(&source, &job(angle), &mut out)?;
        result.encode.push(millis(timing.encode));
        result.gpu.extend(timing.gpu.map(millis));
        result.latency.push(millis(timing.readback));
    }
    let mut in_flight = std::collections::VecDeque::new();
    let mut last = Instant::now();
    for &angle in &angles {
        in_flight.push_back(gpu.submit(&source, &job(angle), width, height)?);
        if in_flight.len() == 2 {
            let ticket = in_flight.pop_front().expect("two in flight");
            gpu.finish(&ticket, &mut out)?;
            result.pipelined.push(millis(last.elapsed()));
            last = Instant::now();
        }
    }
    while let Some(ticket) = in_flight.pop_front() {
        gpu.finish(&ticket, &mut out)?;
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summaries_rank_and_handle_empty_samples() {
        let json = summary((1..=20).map(f64::from).collect());
        assert_eq!(
            (
                json["n"].as_u64(),
                json["p50"].as_f64(),
                json["p95"].as_f64()
            ),
            (Some(20), Some(10.0), Some(19.0))
        );
        assert_eq!(json["max"], 20.0);
        assert_eq!(summary(Vec::new())["n"], 0);
    }

    #[test]
    fn rung2_composites_every_frame_from_resident_sprites() {
        let times = rung2(
            &Workload::huge_in_1440p(),
            0.1,
            NonZeroUsize::new(2).expect("non-zero"),
            3,
        );
        assert_eq!(times.len(), 3);
        assert!(times.iter().all(|&ms| ms > 0.0));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn rung3_times_latency_and_pipelined_passes() {
        let mut gpu = Offscreen::new(None).expect("CI provides a software Vulkan adapter");
        let result = rung3(&mut gpu, &Workload::huge_in_1440p(), 0.1, 4).expect("passes run");
        assert_eq!(result.latency.len(), 4);
        assert_eq!(result.encode.len(), 4);
        assert_eq!(result.pipelined.len(), 3);
        assert_eq!(result.gpu.len(), if gpu.has_timestamps() { 4 } else { 0 });
    }
}

/// Writes rung 2 summaries for each preview scale and thread count.
///
/// # Errors
///
/// Fails when the output cannot be written.
pub fn report_rung2(
    out: &mut dyn std::io::Write,
    scales: &[f64],
    threads: &[NonZeroUsize],
    frames: u32,
) -> std::io::Result<()> {
    let work = Workload::huge_in_1440p();
    for &scale in scales {
        for &threads in threads {
            let (width, height) = work.output_size(scale);
            let line = serde_json::json!({
                "rung": 2,
                "scale": scale,
                "threads": threads.get(),
                "width": width,
                "height": height,
                "level": work.level(scale),
                "compose_ms": summary(rung2(&work, scale, threads, frames)),
            });
            writeln!(out, "{line}")?;
            out.flush()?;
        }
    }
    Ok(())
}

/// Writes rung 3 summaries for each scale on one adapter.
///
/// # Errors
///
/// Fails when the output cannot be written or a GPU pass fails.
pub fn report_rung3(
    out: &mut dyn std::io::Write,
    gpu: &mut Offscreen,
    scales: &[f64],
    frames: u32,
) -> Result<(), Box<dyn std::error::Error>> {
    let work = Workload::huge_in_1440p();
    for &scale in scales {
        let (width, height) = work.output_size(scale);
        let result = rung3(gpu, &work, scale, frames)?;
        let info = gpu.info();
        let line = serde_json::json!({
            "rung": 3,
            "adapter": info.name,
            "backend": info.backend,
            "driver": info.driver,
            "device_type": info.device_type,
            "scale": scale,
            "width": width,
            "height": height,
            "level": work.level(scale),
            "encode_ms": summary(result.encode),
            "gpu_ms": summary(result.gpu),
            "latency_ms": summary(result.latency),
            "pipelined_interval_ms": summary(result.pipelined),
        });
        writeln!(out, "{line}")?;
        out.flush()?;
    }
    Ok(())
}

#[cfg(test)]
mod report_tests {
    use super::*;

    #[test]
    fn rung2_reports_one_line_per_configuration() {
        let mut out = Vec::new();
        let threads = [
            NonZeroUsize::new(1).expect("non-zero"),
            NonZeroUsize::new(2).expect("non-zero"),
        ];
        report_rung2(&mut out, &[0.1], &threads, 2).expect("writes to memory");
        let lines: Vec<serde_json::Value> = String::from_utf8(out)
            .expect("utf-8")
            .lines()
            .map(|l| serde_json::from_str(l).expect("JSON"))
            .collect();
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[1]["threads"], 2);
        assert_eq!(lines[0]["compose_ms"]["n"], 2);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn rung3_reports_the_adapter_with_each_line() {
        let mut gpu = Offscreen::new(None).expect("CI provides a software Vulkan adapter");
        let mut out = Vec::new();
        report_rung3(&mut out, &mut gpu, &[0.1], 3).expect("passes run");
        let line: serde_json::Value =
            serde_json::from_str(String::from_utf8(out).expect("utf-8").trim()).expect("JSON");
        assert_eq!(line["adapter"], gpu.info().name.as_str());
        assert_eq!(line["latency_ms"]["n"], 3);
    }
}
