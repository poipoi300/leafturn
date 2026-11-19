//! Percentiles and the other small statistics every measurement reports.

use serde_json::{Value, json};

/// Count, median, 95th and 99th percentile and maximum of a sample, by
/// nearest rank, so every reported value is one that was observed.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Summary {
    /// Samples.
    pub n: usize,
    /// Median.
    pub p50: f64,
    /// 95th percentile.
    pub p95: f64,
    /// 99th percentile.
    pub p99: f64,
    /// Largest.
    pub max: f64,
}

impl Summary {
    /// Summarises `values`; an empty sample is all zeros.
    #[must_use]
    pub fn of(mut values: Vec<f64>) -> Self {
        if values.is_empty() {
            return Self::default();
        }
        values.sort_by(f64::total_cmp);
        let rank = |q: f64| -> f64 {
            // The rank is a small non-negative index.
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let at = (q * values.len() as f64).ceil() as usize;
            values[at.clamp(1, values.len()) - 1]
        };
        Self {
            n: values.len(),
            p50: rank(0.5),
            p95: rank(0.95),
            p99: rank(0.99),
            max: values[values.len() - 1],
        }
    }

    /// The summary as a JSON object.
    #[must_use]
    pub fn json(&self) -> Value {
        json!({"n": self.n, "p50": self.p50, "p95": self.p95, "p99": self.p99, "max": self.max})
    }
}

/// A seeded generator, so a run and its repeat choose the same seeks.
#[derive(Clone, Debug)]
pub struct XorShift(u64);

impl XorShift {
    /// A generator; a zero seed is replaced by a fixed non-zero one.
    #[must_use]
    pub const fn new(seed: u64) -> Self {
        Self(if seed == 0 {
            0x9e37_79b9_7f4a_7c15
        } else {
            seed
        })
    }

    /// The next value.
    pub const fn next_u64(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    /// A value in `0..bound` (0 when `bound` is 0).
    pub const fn below(&mut self, bound: u64) -> u64 {
        if bound == 0 {
            0
        } else {
            self.next_u64() % bound
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nearest_rank_percentiles_are_observed_values() {
        let summary = Summary::of((1..=100).map(f64::from).collect());
        assert_eq!(
            (
                summary.n,
                summary.p50,
                summary.p95,
                summary.p99,
                summary.max
            ),
            (100, 50.0, 95.0, 99.0, 100.0)
        );
        let one = Summary::of(vec![7.0]);
        assert_eq!((one.p50, one.p95, one.max), (7.0, 7.0, 7.0));
        assert_eq!(Summary::of(Vec::new()), Summary::default());
        assert_eq!(summary.json()["p95"], 95.0);
    }

    #[test]
    fn the_generator_repeats_for_a_seed_and_respects_its_bound() {
        let draw = |seed| {
            let mut rng = XorShift::new(seed);
            (0..8).map(|_| rng.below(1000)).collect::<Vec<_>>()
        };
        assert_eq!(draw(42), draw(42));
        assert_ne!(draw(42), draw(43));
        assert!(draw(0).iter().all(|value| *value < 1000));
        assert_eq!(XorShift::new(1).below(0), 0);
    }
}
