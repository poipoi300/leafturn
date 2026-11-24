use crate::byte_source::{ByteSource, SeekClass};
use std::error::Error;
use std::fmt;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// The error a [`WatchedSource`] raises for a read its mount's quarantine
/// has abandoned. It is recoverable: the mount may answer later, and the
/// user can retry or open the book elsewhere.
#[derive(Debug)]
pub struct MountBlocked;

impl fmt::Display for MountBlocked {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the mount is not answering reads")
    }
}

impl Error for MountBlocked {}

/// Whether `error` is a [`MountBlocked`], as opposed to a failure of the medium.
pub fn is_mount_blocked(error: &io::Error) -> bool {
    error
        .get_ref()
        .is_some_and(|inner| inner.downcast_ref::<MountBlocked>().is_some())
}

/// What a watchdog sees of one source: the reads in flight and how long the
/// oldest has run, and the switch that abandons them.
///
/// A kernel-blocked read cannot be interrupted, so cancellation alone cannot
/// free its worker. The watch lets a coordinator tell a worker stuck inside a
/// read from one busy decoding, which cancellation reaches at its next check.
/// Reads are tracked one by one: another read starting and finishing on the
/// same source never hides one that is still stuck.
#[derive(Debug)]
pub struct ReadWatch {
    reads: Mutex<InFlight>,
    abandoned: AtomicBool,
}

#[derive(Debug, Default)]
struct InFlight {
    next: u64,
    started: Vec<(u64, Instant)>,
}

impl Default for ReadWatch {
    fn default() -> Self {
        Self {
            reads: Mutex::default(),
            abandoned: AtomicBool::new(false),
        }
    }
}

impl ReadWatch {
    /// A watch with no read in flight.
    #[must_use]
    pub fn new() -> Arc<Self> {
        Arc::default()
    }

    fn reads(&self) -> MutexGuard<'_, InFlight> {
        self.reads.lock().expect("read watch is never poisoned")
    }

    /// How long the oldest read in flight has run at `now`, or `None` between reads.
    #[must_use]
    pub fn blocked_for(&self, now: Instant) -> Option<Duration> {
        let oldest = self.reads().started.iter().map(|&(_, at)| at).min()?;
        Some(now.saturating_duration_since(oldest))
    }

    /// Makes the source refuse its next read and discard the ones in flight when they return.
    pub fn abandon(&self) {
        self.abandoned.store(true, Ordering::Release);
    }

    /// Whether [`Self::abandon`] was called.
    #[must_use]
    pub fn is_abandoned(&self) -> bool {
        self.abandoned.load(Ordering::Acquire)
    }

    /// Registers a read until the returned guard is dropped, on every path
    /// out of it, including a panic in the source.
    fn enter(&self) -> InFlightRead<'_> {
        let mut reads = self.reads();
        reads.next += 1;
        let id = reads.next;
        reads.started.push((id, Instant::now()));
        InFlightRead { watch: self, id }
    }
}

struct InFlightRead<'a> {
    watch: &'a ReadWatch,
    id: u64,
}

impl Drop for InFlightRead<'_> {
    fn drop(&mut self) {
        // A poisoned lock means another reader panicked mid-update; the
        // list is still a list, so recover it rather than leak this entry.
        let mut reads = self
            .watch
            .reads
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        reads.started.retain(|&(read, _)| read != self.id);
    }
}

impl lt_core::read_guard::ReadGuard for ReadWatch {
    /// An abandoned watch reports nothing: its source refuses every later read
    /// without reading, so only the read already stuck is in flight, and that
    /// one has been dealt with.
    fn stalled_for(&self, now: Instant) -> Option<Duration> {
        if self.is_abandoned() {
            return None;
        }
        self.blocked_for(now)
    }

    fn abandon(&self) {
        Self::abandon(self);
    }
}

/// Publishes the start and end of every read to a [`ReadWatch`], and turns
/// the result of an abandoned read into [`MountBlocked`].
#[derive(Debug)]
pub struct WatchedSource<S> {
    inner: S,
    watch: Arc<ReadWatch>,
}

impl<S> WatchedSource<S> {
    /// Reports `inner`'s reads to `watch`.
    pub const fn new(inner: S, watch: Arc<ReadWatch>) -> Self {
        Self { inner, watch }
    }
}

impl<S: ByteSource> ByteSource for WatchedSource<S> {
    fn len(&self) -> Option<u64> {
        self.inner.len()
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        let blocked = || io::Error::new(io::ErrorKind::TimedOut, MountBlocked);
        if self.watch.is_abandoned() {
            return Err(blocked());
        }
        let result = {
            let _in_flight = self.watch.enter();
            self.inner.read_at(offset, buf)
        };
        // Bytes that arrive after the abandonment belong to a job nobody waits for.
        if self.watch.is_abandoned() {
            return Err(blocked());
        }
        result
    }

    fn seek_class(&self) -> SeekClass {
        self.inner.seek_class()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    /// Blocks inside `read_at` until the test sends a byte count.
    struct Held(std::sync::Mutex<mpsc::Receiver<usize>>);

    impl ByteSource for Held {
        fn len(&self) -> Option<u64> {
            None
        }

        fn read_at(&self, _: u64, buf: &mut [u8]) -> io::Result<usize> {
            let count = self.0.lock().unwrap().recv().unwrap().min(buf.len());
            buf[..count].fill(1);
            Ok(count)
        }
    }

    #[test]
    fn a_read_in_flight_is_visible_until_it_returns() {
        let watch = ReadWatch::new();
        let (release, held) = mpsc::channel();
        let source = Arc::new(WatchedSource::new(
            Held(std::sync::Mutex::new(held)),
            Arc::clone(&watch),
        ));
        assert_eq!(watch.blocked_for(Instant::now()), None);
        let reader = {
            let source = Arc::clone(&source);
            std::thread::spawn(move || source.read_at(0, &mut [0; 4]))
        };
        while watch.blocked_for(Instant::now()).is_none() {
            std::thread::yield_now();
        }
        let later = Instant::now() + Duration::from_secs(30);
        assert!(watch.blocked_for(later).unwrap() >= Duration::from_secs(30));
        release.send(4).unwrap();
        assert_eq!(reader.join().unwrap().unwrap(), 4);
        assert_eq!(watch.blocked_for(Instant::now()), None);
    }

    #[test]
    fn an_abandoned_read_discards_its_bytes_and_later_reads_are_refused() {
        let watch = ReadWatch::new();
        let (release, held) = mpsc::channel();
        let source = Arc::new(WatchedSource::new(
            Held(std::sync::Mutex::new(held)),
            Arc::clone(&watch),
        ));
        let reader = {
            let source = Arc::clone(&source);
            std::thread::spawn(move || source.read_at(0, &mut [0; 4]))
        };
        while watch.blocked_for(Instant::now()).is_none() {
            std::thread::yield_now();
        }
        watch.abandon();
        assert!(watch.is_abandoned());
        release.send(4).unwrap();
        let error = reader.join().unwrap().unwrap_err();
        assert!(is_mount_blocked(&error));
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert_eq!(error.to_string(), "the mount is not answering reads");
        // Refused before the inner source is touched: nothing is left to receive.
        assert!(is_mount_blocked(
            &source.read_at(0, &mut [0; 4]).unwrap_err()
        ));
        assert_eq!(source.len(), None);
        assert_eq!(source.seek_class(), SeekClass::Random);
    }

    #[test]
    fn the_oldest_read_in_flight_sets_the_blocked_time() {
        let watch = ReadWatch::new();
        let first = watch.enter();
        let second = watch.enter();
        let later = Instant::now() + Duration::from_secs(5);
        assert!(watch.blocked_for(later).unwrap() >= Duration::from_secs(5));
        // The younger read finishing leaves the older one visible.
        drop(second);
        assert!(watch.blocked_for(later).is_some());
        drop(first);
        assert_eq!(watch.blocked_for(later), None);
    }

    #[test]
    fn a_panicking_read_does_not_leave_the_watchdog_active() {
        struct Panics;
        impl ByteSource for Panics {
            fn len(&self) -> Option<u64> {
                None
            }
            fn read_at(&self, _: u64, _: &mut [u8]) -> io::Result<usize> {
                panic!("the mount's driver failed");
            }
        }
        let watch = ReadWatch::new();
        let source = WatchedSource::new(Panics, Arc::clone(&watch));
        let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            source.read_at(0, &mut [0; 1])
        }));
        assert!(unwound.is_err());
        assert_eq!(watch.blocked_for(Instant::now()), None);
    }

    #[test]
    fn a_watch_is_a_read_guard() {
        use lt_core::read_guard::ReadGuard;
        let watch = ReadWatch::new();
        let guard: Arc<dyn ReadGuard> = watch.clone();
        let _read = watch.enter();
        assert!(guard.stalled_for(Instant::now()).is_some());
        guard.abandon();
        assert!(watch.is_abandoned());
        // The read stuck before the abandonment is not a stall of later work.
        assert!(guard.stalled_for(Instant::now()).is_none());
        assert!(watch.blocked_for(Instant::now()).is_some());
    }

    #[test]
    fn other_errors_are_not_a_blocked_mount() {
        assert!(!is_mount_blocked(&io::ErrorKind::TimedOut.into()));
        assert!(!is_mount_blocked(&io::Error::other("x")));
    }
}
