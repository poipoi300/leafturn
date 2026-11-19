//! A source that records what a backend asks of it.

use lt_source::{ByteSource, CancelToken, Cancelled, SeekClass};
use std::io;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// Reads closer together than this to the last recorded event are counted but not recorded.
const EVENT_SPACING: Duration = Duration::from_millis(1);

/// One observation: cumulative source bytes at a time since the probe started.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReadEvent {
    /// Microseconds since [`Probe::restart`].
    pub micros: u64,
    /// Bytes served since [`Probe::restart`].
    pub bytes: u64,
}

/// Wraps a source, counting its traffic, timestamping reads and honouring a cancel token.
pub struct Probe<S> {
    inner: S,
    token: CancelToken,
    bytes: AtomicU64,
    calls: AtomicU64,
    started: Mutex<Instant>,
    events: Mutex<Vec<ReadEvent>>,
}

/// Totals since the last [`Probe::restart`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Traffic {
    /// Bytes served.
    pub bytes: u64,
    /// Calls to `read_at`.
    pub calls: u64,
}

impl<S: ByteSource> Probe<S> {
    /// Starts counting now.
    pub fn new(inner: S, token: CancelToken) -> Self {
        Self {
            inner,
            token,
            bytes: AtomicU64::new(0),
            calls: AtomicU64::new(0),
            started: Mutex::new(Instant::now()),
            events: Mutex::new(Vec::new()),
        }
    }

    /// Zeroes the counters and the event log and restarts the clock.
    pub fn restart(&self) {
        self.bytes.store(0, Ordering::Relaxed);
        self.calls.store(0, Ordering::Relaxed);
        *self.started.lock().expect("probe clock") = Instant::now();
        self.events.lock().expect("probe events").clear();
    }

    /// Traffic since the last restart.
    pub fn traffic(&self) -> Traffic {
        Traffic {
            bytes: self.bytes.load(Ordering::Relaxed),
            calls: self.calls.load(Ordering::Relaxed),
        }
    }

    /// The read events since the last restart, oldest first.
    pub fn events(&self) -> Vec<ReadEvent> {
        self.events.lock().expect("probe events").clone()
    }
}

impl<S: ByteSource> ByteSource for Probe<S> {
    fn len(&self) -> Option<u64> {
        self.inner.len()
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        if self.token.is_cancelled() {
            return Err(io::Error::other(Cancelled));
        }
        let count = self.inner.read_at(offset, buf)?;
        self.calls.fetch_add(1, Ordering::Relaxed);
        let total = self.bytes.fetch_add(count as u64, Ordering::Relaxed) + count as u64;
        let elapsed = self.started.lock().expect("probe clock").elapsed();
        let mut events = self.events.lock().expect("probe events");
        let micros = u64::try_from(elapsed.as_micros()).unwrap_or(u64::MAX);
        // Keep the first read of a burst; a read within the spacing of the last
        // recorded one is counted in the totals but not recorded.
        let due = events.last().is_none_or(|last| {
            elapsed.saturating_sub(Duration::from_micros(last.micros)) >= EVENT_SPACING
        });
        if due {
            events.push(ReadEvent {
                micros,
                bytes: total,
            });
        }
        Ok(count)
    }

    fn seek_class(&self) -> SeekClass {
        self.inner.seek_class()
    }
}

/// The longest wait between consecutive events, with the first event's delay,
/// both in milliseconds, over `[0, end_micros]`.
pub fn progress_gaps(event_micros: &[u64], end_micros: u64) -> (Option<f64>, Option<f64>) {
    let Some(&first) = event_micros.first() else {
        return (None, None);
    };
    let mut worst = first;
    let mut previous = first;
    for &at in &event_micros[1..] {
        worst = worst.max(at - previous);
        previous = at;
    }
    worst = worst.max(end_micros.saturating_sub(previous));
    (Some(first as f64 / 1000.0), Some(worst as f64 / 1000.0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use lt_source::is_cancelled;

    #[test]
    fn traffic_counts_bytes_and_calls_until_restart() {
        let probe = Probe::new(vec![7_u8; 100], CancelToken::new());
        let mut buf = [0_u8; 30];
        probe.read_at(0, &mut buf).unwrap();
        probe.read_at(90, &mut buf).unwrap();
        assert_eq!(
            probe.traffic(),
            Traffic {
                bytes: 40,
                calls: 2
            }
        );
        assert_eq!(probe.len(), Some(100));
        assert_eq!(probe.seek_class(), SeekClass::Random);
        probe.restart();
        assert_eq!(probe.traffic(), Traffic::default());
        assert!(probe.events().is_empty());
    }

    #[test]
    fn a_dense_burst_of_reads_is_recorded_at_most_once_per_millisecond_at_the_burst_start() {
        let probe = Probe::new(vec![0_u8; 1 << 20], CancelToken::new());
        let mut buf = [0_u8; 10];
        let started = Instant::now();
        let mut reads = 0_u64;
        while started.elapsed() < Duration::from_millis(40) {
            probe.read_at(reads * 10 % 1000, &mut buf).unwrap();
            reads += 1;
        }
        let events = probe.events();
        assert_eq!(probe.traffic().calls, reads);
        assert!(events.len() > 10, "{} events", events.len());
        assert!(events.len() as u64 <= reads);
        assert!(
            events
                .windows(2)
                .all(|pair| pair[1].micros - pair[0].micros >= 1000)
        );
        // The first recorded read is the first read, not the last one of the burst.
        assert!(events[0].micros < 5_000, "{:?}", events[0]);
        let latest = events.last().unwrap();
        assert!(latest.micros > 30_000 && latest.bytes <= reads * 10);
    }

    #[test]
    fn reads_after_cancellation_fail_with_the_cancelled_error() {
        let token = CancelToken::new();
        let probe = Probe::new(vec![0_u8; 10], token.clone());
        token.cancel();
        let error = probe.read_at(0, &mut [0; 4]).unwrap_err();
        assert!(is_cancelled(&error));
        assert_eq!(probe.traffic().calls, 0);
    }

    #[test]
    fn gaps_report_the_first_delay_and_the_longest_silence_including_the_tail() {
        assert_eq!(progress_gaps(&[], 100), (None, None));
        assert_eq!(
            progress_gaps(&[2_000, 3_000, 9_000], 10_000),
            (Some(2.0), Some(6.0))
        );
        assert_eq!(progress_gaps(&[1_000], 50_000), (Some(1.0), Some(49.0)));
    }
}
