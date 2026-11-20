//! Turns the per-second records of a probe or headless run into the numbers
//! the media gate (PLAN §12) asks for.

use serde_json::{Value, json};

use crate::stats::Summary;

/// What a run's records add up to.
#[derive(Clone, Debug, PartialEq)]
pub struct RunSummary {
    /// Seconds recorded.
    pub seconds: u64,
    /// Pictures shown.
    pub shown: u64,
    /// Frames missing from the pictures' counters.
    pub missing: u64,
    /// Missing frames over frames that should have been shown.
    pub miss_ratio: f64,
    /// The scheduler's late drops over frames that came due.
    pub due_drop_ratio: f64,
    /// Lateness of every shown picture (clock minus pts, ms), across the run.
    pub lateness_ms: Summary,
    /// GPUI draw time per frame: the worst second's 95th percentile (ms).
    pub worst_draw_p95_ms: f64,
    /// GPUI present time per frame: the worst second's 95th percentile (ms).
    pub worst_present_p95_ms: f64,
    /// Present intervals longer than two refresh periods, over the run.
    pub late_intervals: u64,
    /// Present intervals measured.
    pub intervals: u64,
    /// Copy time per picture (ms), worst second's 95th percentile.
    pub worst_copy_p95_ms: f64,
    /// Median over seconds of the copy time's median (ms).
    pub median_copy_ms: f64,
    /// Process CPU seconds per second of video, from the last record.
    pub cpu_per_second: f64,
    /// Peak resident MiB, when the records carry it.
    pub peak_rss_mib: f64,
}

fn number(value: &Value, path: &[&str]) -> f64 {
    path.iter()
        .fold(value, |value, key| &value[*key])
        .as_f64()
        .unwrap_or(0.0)
}

/// Summarises records, one JSON object per line.
///
/// # Errors
///
/// A message naming the first line that is not a JSON object.
pub fn summarize(text: &str) -> Result<RunSummary, String> {
    let mut records = Vec::new();
    for (line, content) in text
        .lines()
        .enumerate()
        .filter(|(_, l)| !l.trim().is_empty())
    {
        let value: Value =
            serde_json::from_str(content).map_err(|error| format!("line {}: {error}", line + 1))?;
        if !value.is_object() {
            return Err(format!("line {}: not an object", line + 1));
        }
        records.push(value);
    }
    let last = records.last().cloned().unwrap_or(Value::Null);
    let count = |key: &str| {
        records
            .iter()
            .map(|r| r[key].as_u64().unwrap_or(0))
            .sum::<u64>()
    };
    let (shown, missing) = (count("shown"), count("missing"));
    let lateness: Vec<f64> = records
        .iter()
        .flat_map(|r| r["lateness_raw_ms"].as_array().cloned().unwrap_or_default())
        .filter_map(|v| v.as_f64())
        .collect();
    let worst = |path: &[&str]| {
        records
            .iter()
            .map(|r| number(r, path))
            .fold(0.0_f64, f64::max)
    };
    let late_dropped = number(&last, &["late_dropped"]);
    let presented = number(&last, &["presented"]);
    Ok(RunSummary {
        seconds: records.len() as u64,
        shown,
        missing,
        miss_ratio: if shown + missing == 0 {
            0.0
        } else {
            missing as f64 / (shown + missing) as f64
        },
        due_drop_ratio: if presented + late_dropped == 0.0 {
            0.0
        } else {
            late_dropped / (presented + late_dropped)
        },
        lateness_ms: Summary::of(lateness),
        worst_draw_p95_ms: worst(&["draw_ms", "p95"]),
        worst_present_p95_ms: worst(&["present_ms", "p95"]),
        late_intervals: count("late_intervals"),
        intervals: records
            .iter()
            .map(|r| r["interval_ms"]["n"].as_u64().unwrap_or(0))
            .sum(),
        worst_copy_p95_ms: worst(&["copy_ms", "p95"]),
        median_copy_ms: Summary::of(
            records
                .iter()
                .map(|r| number(r, &["copy_ms", "p50"]))
                .collect(),
        )
        .p50,
        cpu_per_second: if records.is_empty() {
            0.0
        } else {
            number(&last, &["cpu_s"]) / records.len() as f64
        },
        peak_rss_mib: worst(&["rss_mib"]),
    })
}

impl RunSummary {
    /// The summary as JSON.
    #[must_use]
    pub fn json(&self) -> Value {
        json!({
            "seconds": self.seconds,
            "shown": self.shown,
            "missing": self.missing,
            "miss_ratio": self.miss_ratio,
            "due_drop_ratio": self.due_drop_ratio,
            "lateness_ms": self.lateness_ms.json(),
            "worst_draw_p95_ms": self.worst_draw_p95_ms,
            "worst_present_p95_ms": self.worst_present_p95_ms,
            "late_intervals": self.late_intervals,
            "intervals": self.intervals,
            "worst_copy_p95_ms": self.worst_copy_p95_ms,
            "median_copy_ms": self.median_copy_ms,
            "cpu_per_second": self.cpu_per_second,
            "peak_rss_mib": self.peak_rss_mib,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(t: u64, shown: u64, missing: u64, late: &[f64]) -> String {
        json!({
            "t": t, "shown": shown, "missing": missing, "lateness_raw_ms": late,
            "late_dropped": t, "presented": 30 * t, "cpu_s": 0.5 * t as f64, "rss_mib": 100.0 + t as f64,
            "draw_ms": {"p95": 1.0 + t as f64}, "present_ms": {"p95": 2.0},
            "interval_ms": {"n": 59}, "late_intervals": 1,
            "copy_ms": {"p50": 2.0 + t as f64, "p95": 3.0},
        })
        .to_string()
    }

    #[test]
    fn a_runs_records_add_up_to_the_gate_numbers() {
        let text = [
            line(1, 30, 0, &[1.0, 2.0, 3.0]),
            line(2, 29, 1, &[4.0, 5.0]),
            String::new(),
            line(3, 30, 0, &[50.0]),
        ]
        .join("\n");
        let summary = summarize(&text).unwrap();
        assert_eq!(
            (summary.seconds, summary.shown, summary.missing),
            (3, 89, 1)
        );
        assert!((summary.miss_ratio - 1.0 / 90.0).abs() < 1e-12);
        assert!((summary.due_drop_ratio - 3.0 / 93.0).abs() < 1e-12);
        assert_eq!(summary.lateness_ms.n, 6);
        assert_eq!(summary.lateness_ms.max, 50.0);
        assert_eq!(summary.worst_draw_p95_ms, 4.0);
        assert_eq!(summary.worst_present_p95_ms, 2.0);
        assert_eq!((summary.late_intervals, summary.intervals), (3, 177));
        assert_eq!(summary.worst_copy_p95_ms, 3.0);
        assert_eq!(summary.median_copy_ms, 4.0);
        assert!((summary.cpu_per_second - 0.5).abs() < 1e-12);
        assert_eq!(summary.peak_rss_mib, 103.0);
        assert_eq!(summary.json()["shown"], 89);
    }

    #[test]
    fn empty_input_is_an_empty_summary_and_bad_lines_are_named() {
        let empty = summarize("").unwrap();
        assert_eq!(
            (empty.seconds, empty.miss_ratio, empty.due_drop_ratio),
            (0, 0.0, 0.0)
        );
        assert_eq!(empty.cpu_per_second, 0.0);
        assert!(summarize("{}\nnope").unwrap_err().starts_with("line 2"));
        assert!(summarize("[1]").unwrap_err().contains("not an object"));
    }
}
