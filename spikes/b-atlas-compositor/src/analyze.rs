//! Run-level summaries of the probe's per-second records and memwatch samples.
//!
//! The probe records percentiles within each one-second window, which cannot
//! be merged into exact run percentiles. Summaries therefore report the
//! median and worst per-second value of a statistic, alongside exact totals:
//! frame counts, late intervals, uploads, every cold open and, from the raw
//! samples each record carries, exact exposure-latency percentiles.
//! The reader's final per-window records also carry whole-run statistics,
//! which are reported separately from the warmup-filtered spike statistics.

use std::collections::BTreeMap;

use serde_json::{Value, json};

/// Parses JSON lines, skipping blank ones.
///
/// # Errors
///
/// Fails on the first line that is not JSON.
pub fn parse_lines(text: &str) -> Result<Vec<Value>, serde_json::Error> {
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .map(serde_json::from_str)
        .collect()
}

fn number(value: &Value) -> Option<f64> {
    value.as_f64()
}

fn median_and_max(mut values: Vec<f64>) -> Value {
    if values.is_empty() {
        return Value::Null;
    }
    values.sort_by(f64::total_cmp);
    json!({ "median_second": values[values.len() / 2], "worst_second": values[values.len() - 1] })
}

/// Summarises one run directory: its `probe.jsonl` and `memwatch.jsonl`.
///
/// # Errors
///
/// Fails when the directory or either file is missing or not JSON lines.
pub fn summarize_run(dir: &std::path::Path) -> Result<Value, String> {
    if !dir.is_dir() {
        return Err(format!("{} is not a run directory", dir.display()));
    }
    let read = |name: &str| -> Result<Vec<Value>, String> {
        let path = dir.join(name);
        let text =
            std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        parse_lines(&text).map_err(|e| format!("{}: {e}", path.display()))
    };
    let (probe, memory) = (read("probe.jsonl")?, read("memwatch.jsonl")?);
    Ok(json!({
        "run": dir.file_name().map(|n| n.to_string_lossy().into_owned()),
        "probe": summarize_probe(&probe, 5),
        "memory": summarize_memory(&memory),
    }))
}

/// Exact nearest-rank percentiles of raw values.
#[must_use]
pub fn percentiles(values: &[f64]) -> Value {
    let mut sorted = values.to_vec();
    if sorted.is_empty() {
        return json!({ "n": 0 });
    }
    sorted.sort_by(f64::total_cmp);
    let rank = |p: f64| {
        #[allow(
            clippy::cast_precision_loss,
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss
        )]
        let index = ((p * sorted.len() as f64).ceil() as usize).clamp(1, sorted.len()) - 1;
        sorted[index]
    };
    json!({ "n": sorted.len(), "p50": rank(0.5), "p95": rank(0.95), "max": sorted[sorted.len() - 1] })
}

/// Summarises probe records, dropping the first `warmup` seconds.
#[must_use]
pub fn summarize_probe(records: &[Value], warmup: u64) -> Value {
    let kept: Vec<&Value> = records
        .iter()
        .filter(|r| r["t"].as_u64().is_some_and(|t| t > warmup))
        .collect();
    let stat = |field: &str, key: &str| -> Vec<f64> {
        kept.iter()
            .filter(|r| r[field]["n"].as_u64().is_some_and(|n| n > 0))
            .filter_map(|r| number(&r[field][key]))
            .collect()
    };
    let total = |field: &str| kept.iter().filter_map(|r| number(&r[field])).sum::<f64>();
    let mut summary = json!({
        "seconds": kept.iter().filter_map(|r| r["t"].as_u64()).max(),
        "draws_counted": stat("draw_ms", "n").iter().sum::<f64>(),
        "draw_ms_p95": median_and_max(stat("draw_ms", "p95")),
        "draw_ms_max": median_and_max(stat("draw_ms", "max")),
        "paint_ms_p95": median_and_max(stat("paint_ms", "p95")),
        "present_ms_p95": median_and_max(stat("present_ms", "p95")),
        "uploads": total("uploads"),
        "upload_mib": total("upload_mib"),
        "max_upload_mib_per_frame": kept.iter().filter_map(|r| number(&r["max_upload_mib_per_frame"])).fold(0.0, f64::max),
        "deferred": total("deferred"),
        "evicted": total("evicted"),
        "exposure_ms_p95": median_and_max(stat("exposure_ms", "p95")),
        "exposure_ms_max": median_and_max(stat("exposure_ms", "max")),
        "exposed_tiles": stat("exposure_ms", "n").iter().sum::<f64>(),
        "exposure_ms": percentiles(
            &kept
                .iter()
                .flat_map(|r| r["exposure_raw_ms"].as_array().cloned().unwrap_or_default())
                .filter_map(|v| v.as_f64())
                .collect::<Vec<_>>()
        ),
    });
    let mut reader_ticks = BTreeMap::<u64, u64>::new();
    for (window, tick) in records
        .iter()
        .filter(|r| r.get("page_atlas_mib").is_some())
        .filter_map(|r| Some((r["window"].as_u64()?, r["t"].as_u64()?)))
    {
        let last = reader_ticks.entry(window).or_default();
        *last = (*last).max(tick);
    }
    let reader_summaries: BTreeMap<u64, &Value> = records
        .iter()
        .filter(|r| r["summary"] == true)
        .filter_map(|r| Some((r["window"].as_u64()?, r)))
        .collect();
    if !reader_ticks.is_empty() || !reader_summaries.is_empty() {
        summary["reader_whole_run_by_window"] = json!(
            reader_summaries
                .values()
                .map(|r| reader_window_summary(r))
                .collect::<Vec<_>>()
        );
        summary["reader_windows_missing_summary"] = json!(
            reader_ticks
                .keys()
                .filter(|window| !reader_summaries.contains_key(window))
                .collect::<Vec<_>>()
        );
        summary["reader_last_tick_by_window"] = json!(reader_ticks);
        return summary;
    }

    let intervals: f64 = kept
        .iter()
        .filter_map(|r| number(&r["interval_ms"]["n"]))
        .sum();
    let late = total("late_intervals");
    let opens: Vec<(f64, f64)> = records
        .iter()
        .flat_map(|r| r["opens"].as_array().cloned().unwrap_or_default())
        .filter_map(|pair| Some((number(&pair[0])?, number(&pair[1])?)))
        .collect();
    let mut per_window: BTreeMap<u64, Vec<f64>> = BTreeMap::new();
    for r in &kept {
        if let (Some(window), Some(atlas)) = (r["window"].as_u64(), number(&r["atlas_mib"])) {
            per_window.entry(window).or_default().push(atlas);
        }
    }
    summary["interval_ms_p95"] = median_and_max(stat("interval_ms", "p95"));
    summary["interval_ms_max"] = median_and_max(stat("interval_ms", "max"));
    summary["late_interval_share"] = json!(if intervals > 0.0 {
        late / intervals
    } else {
        0.0
    });
    summary["intervals"] = json!(intervals);
    summary["atlas_mib_max_per_window"] = json!(
        per_window
            .values()
            .map(|v| v.iter().copied().fold(0.0, f64::max))
            .collect::<Vec<_>>()
    );
    summary["sprite_ms_p95"] = median_and_max(stat("sprite_ms", "p95"));
    summary["opens"] = json!(opens.len());
    summary["first_preview_ms"] = percentiles(&opens.iter().map(|o| o.0).collect::<Vec<_>>());
    summary["first_complete_ms"] = percentiles(&opens.iter().map(|o| o.1).collect::<Vec<_>>());
    summary["compose_ms_p95"] = median_and_max(stat("compose_ms", "p95"));
    summary["refine_ms"] = percentiles(
        &kept
            .iter()
            .filter(|r| r["refine_ms"]["n"].as_u64() > Some(0))
            .filter_map(|r| number(&r["refine_ms"]["max"]))
            .collect::<Vec<_>>(),
    );
    summary["upload_paint_ms_p95"] = median_and_max(stat("upload_paint_ms", "p95"));
    summary
}

/// Keep exact end-of-run statistics. The producer zero-fills percentiles of
/// empty samples, which would otherwise look like measured zero latencies.
fn reader_window_summary(record: &Value) -> Value {
    let stat = |field: &str| {
        if record[field]["n"].as_u64() == Some(0) {
            json!({ "n": 0 })
        } else {
            record[field].clone()
        }
    };
    json!({
        "window": record["window"],
        "paint_ms": stat("paint_ms"),
        "draw_ms": stat("draw_ms"),
        "present_ms": stat("present_ms"),
        "input_to_paint_ms": stat("input_to_paint_ms"),
        "refine_after_rest_ms": stat("refine_after_rest_ms"),
        "exposure_ms": stat("exposure_ms"),
        "first_preview_ms": record["first_preview_ms"],
        "first_complete_ms": record["first_complete_ms"],
        "peak_page_atlas_mib": record["peak_page_atlas_mib"],
    })
}

/// amdgpu memory of one memwatch sample in MiB: resident VRAM plus GTT.
#[must_use]
pub fn amdgpu_mib(sample: &Value) -> Option<f64> {
    let drm = &sample["drm_mib"];
    let vram = number(&drm["drm-resident-vram"]).or_else(|| number(&drm["drm-memory-vram"]))?;
    Some(
        vram + number(&drm["drm-resident-gtt"])
            .or_else(|| number(&drm["drm-memory-gtt"]))
            .unwrap_or(0.0),
    )
}

fn mean(values: &[f64]) -> Option<f64> {
    #[allow(clippy::cast_precision_loss)] // Sample counts are small.
    let n = values.len() as f64;
    (!values.is_empty()).then(|| values.iter().sum::<f64>() / n)
}

/// Least-squares slope of `(t seconds, value)` points in units per minute.
#[must_use]
pub fn slope_per_minute(points: &[(f64, f64)]) -> Option<f64> {
    let tm = mean(&points.iter().map(|p| p.0).collect::<Vec<_>>())?;
    let vm = mean(&points.iter().map(|p| p.1).collect::<Vec<_>>())?;
    let num: f64 = points.iter().map(|(t, v)| (t - tm) * (v - vm)).sum();
    let den: f64 = points.iter().map(|(t, _)| (t - tm).powi(2)).sum();
    (den > 0.0).then(|| 60.0 * num / den)
}

/// Memory growth of one series: first and last minute means, peak, and the
/// slope over the second half of the run.
fn growth(points: &[(f64, f64)]) -> Value {
    let Some(end) = points.iter().map(|p| p.0).reduce(f64::max) else {
        return Value::Null;
    };
    let window = |from: f64, to: f64| {
        mean(
            &points
                .iter()
                .filter(|p| p.0 >= from && p.0 < to)
                .map(|p| p.1)
                .collect::<Vec<_>>(),
        )
    };
    let second_half: Vec<(f64, f64)> = points
        .iter()
        .copied()
        .filter(|p| p.0 >= end / 2.0)
        .collect();
    json!({
        "first_minute_mean": window(0.0, 60.0),
        "last_minute_mean": window(end - 60.0, end + 1.0),
        "peak": points.iter().map(|p| p.1).fold(f64::MIN, f64::max),
        "second_half_slope_per_minute": slope_per_minute(&second_half),
    })
}

/// Summarises memwatch samples: RSS and GPU memory growth in MiB.
#[must_use]
pub fn summarize_memory(samples: &[Value]) -> Value {
    let series = |pick: &dyn Fn(&Value) -> Option<f64>| -> Vec<(f64, f64)> {
        samples
            .iter()
            .filter_map(|s| Some((number(&s["t"])?, pick(s)?)))
            .collect()
    };
    // Each vendor is its own series: Vulkan adapter enumeration leaves a
    // small context on GPUs the probe does not render with.
    json!({
        "samples": samples.len(),
        "rss_mib": growth(&series(&|s| number(&s["rss_mib"]))),
        "amdgpu_mib": growth(&series(&amdgpu_mib)),
        "nvidia_mib": growth(&series(&|s| number(&s["nvidia_mib"]))),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(t: u64, window: u64, draw_p95: f64, late: u64, intervals: u64) -> Value {
        json!({
            "t": t, "window": window,
            "draw_ms": {"n": 60, "p95": draw_p95, "max": draw_p95 * 2.0},
            "paint_ms": {"n": 60, "p95": 0.5, "max": 1.0},
            "present_ms": {"n": 60, "p95": 1.0, "max": 2.0},
            "interval_ms": {"n": intervals, "p95": 16.7, "max": 40.0},
            "late_intervals": late, "uploads": 3, "upload_mib": 3.0, "max_upload_mib_per_frame": 2.0,
            "deferred": 1, "evicted": 2, "atlas_mib": 10.0 * f64::from(u32::try_from(t).unwrap()),
            "exposure_ms": {"n": 4, "p95": 90.0, "max": 120.0},
            "sprite_ms": {"n": 4, "p95": 3.5, "max": 4.0},
            "opens": if t == 3 { json!([[100.0, 400.0], [120.0, 500.0]]) } else { json!([]) },
            "compose_ms": {"n": 0}, "refine_ms": {"n": 0}, "upload_paint_ms": {"n": 0},
        })
    }

    #[test]
    fn probe_summaries_keep_exact_totals_and_bound_percentiles() {
        let records: Vec<Value> = (1..=4)
            .flat_map(|t| {
                [
                    record(t, 0, f64::from(u32::try_from(t).unwrap()), 1, 60),
                    record(t, 1, 0.5, 0, 60),
                ]
            })
            .collect();
        let summary = summarize_probe(&records, 1);
        assert_eq!(summary["seconds"], 4);
        assert_eq!(summary["draw_ms_p95"]["worst_second"], 4.0);
        assert_eq!(summary["late_interval_share"], 3.0 / 360.0);
        assert_eq!(summary["uploads"], 18.0);
        assert_eq!(summary["atlas_mib_max_per_window"], json!([40.0, 40.0]));
        assert_eq!(summary["opens"], 4);
        assert_eq!(summary["first_complete_ms"]["max"], 500.0);
        assert_eq!(summary["exposed_tiles"], 24.0);
        assert!(summary["compose_ms_p95"].is_null());
        assert_eq!(summarize_probe(&records, 5)["late_interval_share"], 0.0);
    }

    #[test]
    fn reader_summaries_keep_cold_and_run_wide_samples_by_window() {
        let records = parse_lines(
            r#"
{"t":1,"window":0,"page_atlas_mib":2,"milestones":[["preview",900]],"exposure_raw_ms":[160]}
{"t":6,"window":0,"page_atlas_mib":31.25,"draw_ms":{"n":5,"p95":3},"exposure_raw_ms":[12]}
{"summary":true,"window":0,"draw_ms":{"n":40,"p95":7},"present_ms":{"n":40,"p95":0.4},"paint_ms":{"n":30,"p95":5},"input_to_paint_ms":{"n":6,"p95":15},"refine_after_rest_ms":{"n":3,"p95":30,"max":40},"exposure_ms":{"n":2,"p95":160},"first_preview_ms":[900],"first_complete_ms":[1100],"peak_page_atlas_mib":31.25}
{"t":6,"window":1,"page_atlas_mib":3}
{"summary":true,"window":1,"refine_after_rest_ms":{"n":0,"p50":0,"p95":0,"p99":0,"max":0},"exposure_ms":{"n":1,"p50":0,"p95":0,"p99":0,"max":0},"first_preview_ms":[950],"first_complete_ms":[]}
"#,
        )
        .expect("reader probe JSONL");
        let summary = summarize_probe(&records, 5);
        let windows = &summary["reader_whole_run_by_window"];
        assert_eq!(windows[0]["window"], 0);
        assert_eq!(windows[0]["draw_ms"]["p95"], 7);
        assert_eq!(windows[0]["present_ms"]["p95"], 0.4);
        assert_eq!(windows[0]["paint_ms"]["p95"], 5);
        assert_eq!(windows[0]["input_to_paint_ms"]["p95"], 15);
        assert_eq!(windows[0]["refine_after_rest_ms"]["max"], 40);
        assert_eq!(windows[0]["exposure_ms"]["p95"], 160);
        assert_eq!(windows[0]["first_preview_ms"], json!([900]));
        assert_eq!(windows[0]["first_complete_ms"], json!([1100]));
        assert_eq!(windows[0]["peak_page_atlas_mib"], 31.25);
        assert_eq!(windows[1]["window"], 1);
        assert_eq!(windows[1]["first_preview_ms"], json!([950]));
        assert_eq!(windows[1]["first_complete_ms"], json!([]));
        assert_eq!(windows[1]["refine_after_rest_ms"], json!({"n": 0}));
        assert_eq!(windows[1]["exposure_ms"]["p95"], 0);
        assert!(windows[1]["draw_ms"].is_null());
        assert_eq!(summary["reader_windows_missing_summary"], json!([]));
        assert_eq!(
            summary["reader_last_tick_by_window"],
            json!({"0": 6, "1": 6})
        );
        assert!(summary.get("late_interval_share").is_none());
        assert!(summary.get("opens").is_none());
        assert!(summary.get("refine_ms").is_none());
        assert!(summary.get("first_preview_ms").is_none());
        assert_eq!(summary["exposure_ms"]["p95"], 12.0);
    }

    #[test]
    fn unfinished_reader_windows_are_reported_without_fabricated_results() {
        let records = parse_lines(
            r#"
{"t":1,"window":0,"page_atlas_mib":5}
{"t":1,"window":1,"page_atlas_mib":3}
{"summary":true,"window":0,"first_preview_ms":[900]}
"#,
        )
        .expect("interrupted reader probe JSONL");
        let summary = summarize_probe(&records, 5);
        assert_eq!(summary["reader_windows_missing_summary"], json!([1]));
        assert_eq!(
            summary["reader_whole_run_by_window"]
                .as_array()
                .unwrap()
                .len(),
            1
        );

        let summary = summarize_probe(&records[..2], 5);
        assert_eq!(summary["reader_windows_missing_summary"], json!([0, 1]));
        assert_eq!(
            summary["reader_last_tick_by_window"],
            json!({"0": 1, "1": 1})
        );
        assert_eq!(summary["reader_whole_run_by_window"], json!([]));
        assert!(summary.get("late_interval_share").is_none());

        let summary = summarize_probe(&records[..1], 5);
        assert_eq!(summary["reader_windows_missing_summary"], json!([0]));
        assert_eq!(summary["reader_last_tick_by_window"], json!({"0": 1}));
    }

    #[test]
    fn an_early_window_close_is_visible_even_with_a_final_summary() {
        let records = parse_lines(
            r#"
{"t":6,"window":0,"page_atlas_mib":5}
{"t":2,"window":1,"page_atlas_mib":3}
{"t":1,"window":0,"page_atlas_mib":2}
{"summary":true,"window":1,"first_preview_ms":[950]}
{"summary":true,"window":0,"first_preview_ms":[900]}
"#,
        )
        .expect("reader probe JSONL with a closed window");
        let summary = summarize_probe(&records, 5);
        let windows = &summary["reader_whole_run_by_window"];
        assert_eq!(windows[0]["window"], 0);
        assert_eq!(windows[1]["window"], 1);
        assert_eq!(summary["reader_windows_missing_summary"], json!([]));
        assert_eq!(
            summary["reader_last_tick_by_window"],
            json!({"0": 6, "1": 2})
        );
    }

    #[test]
    fn memory_growth_separates_a_plateau_from_a_leak() {
        let plateau: Vec<Value> = (0..120)
            .map(|i| json!({"t": f64::from(i) * 5.0, "rss_mib": 400.0, "nvidia_mib": 300.0}))
            .collect();
        let summary = summarize_memory(&plateau);
        assert_eq!(summary["samples"], 120);
        assert_eq!(summary["nvidia_mib"]["second_half_slope_per_minute"], 0.0);
        let leak: Vec<Value> = (0..120)
            .map(|i| json!({"t": f64::from(i) * 5.0, "rss_mib": 400.0 + f64::from(i)}))
            .collect();
        let slope = summarize_memory(&leak)["rss_mib"]["second_half_slope_per_minute"]
            .as_f64()
            .unwrap();
        assert!(
            (slope - 12.0).abs() < 1e-9,
            "1 MiB per 5 s is 12 MiB per minute, got {slope}"
        );
        assert!(summarize_memory(&leak)["amdgpu_mib"].is_null());
    }

    #[test]
    fn vendors_are_separate_series() {
        let sample = json!({"t": 0.0, "drm_mib": {"drm-resident-vram": 500.0, "drm-resident-gtt": 16.0}, "nvidia_mib": 6.0});
        assert_eq!(amdgpu_mib(&sample), Some(516.0));
        let summary = summarize_memory(&[sample]);
        assert_eq!(summary["amdgpu_mib"]["peak"], 516.0);
        assert_eq!(summary["nvidia_mib"]["peak"], 6.0);
        assert_eq!(amdgpu_mib(&json!({"drm_mib": {}})), None);
        assert_eq!(
            amdgpu_mib(&json!({"drm_mib": {"drm-memory-vram": 7.0}})),
            Some(7.0)
        );
    }

    #[test]
    fn helpers_handle_degenerate_input() {
        assert_eq!(
            parse_lines("{\"a\":1}\n\n{\"a\":2}\n").expect("JSON").len(),
            2
        );
        assert!(parse_lines("nope").is_err());
        assert_eq!(percentiles(&[])["n"], 0);
        assert_eq!(percentiles(&[3.0, 1.0, 2.0])["p50"], 2.0);
        assert_eq!(slope_per_minute(&[(1.0, 1.0)]), None);
        assert!(median_and_max(Vec::new()).is_null());
    }

    #[test]
    fn runs_need_a_directory_with_both_files_and_report_raw_exposures() {
        let dir = std::env::temp_dir().join(format!("summarize-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("scratch dir");
        let mut line = record(6, 0, 1.0, 0, 60);
        line["exposure_raw_ms"] = json!([10.0, 20.0, 30.0]);
        std::fs::write(dir.join("probe.jsonl"), format!("{line}\n")).expect("writes");
        assert!(summarize_run(&dir).is_err_and(|e| e.contains("memwatch.jsonl")));
        std::fs::write(
            dir.join("memwatch.jsonl"),
            "{\"t\": 0.0, \"rss_mib\": 1.0}\n",
        )
        .expect("writes");
        let summary = summarize_run(&dir).expect("a complete run");
        assert_eq!(summary["probe"]["exposure_ms"]["p50"], 20.0);
        assert_eq!(summary["memory"]["samples"], 1);
        std::fs::write(dir.join("memwatch.jsonl"), "not json\n").expect("writes");
        assert!(summarize_run(&dir).is_err_and(|e| e.contains("memwatch.jsonl")));
        std::fs::remove_dir_all(&dir).expect("cleanup");
        assert!(summarize_run(&dir).is_err_and(|e| e.contains("not a run directory")));
    }
}
