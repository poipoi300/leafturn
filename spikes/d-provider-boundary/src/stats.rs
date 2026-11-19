//! Order statistics over timing samples.

use std::time::Duration;

use serde::Serialize;

/// Nearest-rank percentiles of a sample set, in microseconds.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct Summary {
    /// Samples.
    pub count: usize,
    /// Smallest sample.
    pub min_us: f64,
    /// Median.
    pub p50_us: f64,
    /// 95th percentile.
    pub p95_us: f64,
    /// 99th percentile.
    pub p99_us: f64,
    /// Largest sample.
    pub max_us: f64,
}

/// Nearest-rank percentile of sorted `values`, `percent` in `1..=100`.
fn percentile(sorted: &[f64], percent: usize) -> f64 {
    let rank = (percent * sorted.len()).div_ceil(100).max(1);
    sorted[rank - 1]
}

/// Summarises signed microsecond values (overheads may be negative).
///
/// # Panics
///
/// On an empty sample set or a NaN.
#[must_use]
pub fn summarise(values: &[f64]) -> Summary {
    assert!(!values.is_empty(), "no samples");
    let mut sorted = values.to_vec();
    sorted.sort_by(|a, b| a.partial_cmp(b).expect("timings are never NaN"));
    Summary {
        count: sorted.len(),
        min_us: sorted[0],
        p50_us: percentile(&sorted, 50),
        p95_us: percentile(&sorted, 95),
        p99_us: percentile(&sorted, 99),
        max_us: sorted[sorted.len() - 1],
    }
}

/// Durations as microseconds.
#[must_use]
pub fn micros(durations: &[Duration]) -> Vec<f64> {
    durations
        .iter()
        .map(|duration| duration.as_secs_f64() * 1e6)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percentiles_use_nearest_rank() {
        let values: Vec<f64> = (1..=100).map(f64::from).collect();
        let summary = summarise(&values);
        assert_eq!(
            (
                summary.min_us,
                summary.p50_us,
                summary.p95_us,
                summary.p99_us,
                summary.max_us
            ),
            (1.0, 50.0, 95.0, 99.0, 100.0)
        );
        assert_eq!(summarise(&[-3.0]).p95_us, -3.0);
        assert_eq!(summarise(&[2.0, 1.0]).p50_us, 1.0);
    }

    #[test]
    fn durations_convert_to_microseconds() {
        assert_eq!(micros(&[Duration::from_millis(2)]), [2000.0]);
    }

    #[test]
    #[should_panic(expected = "no samples")]
    fn empty_samples_are_a_bug() {
        let _ = summarise(&[]);
    }
}
