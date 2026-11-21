use crate::byte_source::{ByteSource, SeekClass};
use std::error::Error;
use std::fmt;
use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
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

/// What a watchdog sees of one source: whether a read is in flight and for
/// how long, and the switch that abandons it.
///
/// A kernel-blocked read cannot be interrupted, so cancellation alone cannot
/// free its worker. The watch lets a coordinator tell a worker stuck inside a
/// read from one busy decoding, which cancellation reaches at its next check.
#[derive(Debug)]
pub struct ReadWatch {
    origin: Instant,
    /// Nanoseconds since `origin` at which the read in flight began, plus
    /// one; zero while no read is in flight.
    began: AtomicU64,
    abandoned: AtomicBool,
}

impl Default for ReadWatch {
    fn default() -> Self {
        Self {
            origin: Instant::now(),
            began: AtomicU64::new(0),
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

    /// How long the read in flight has run at `now`, or `None` between reads.
    #[must_use]
    pub fn blocked_for(&self, now: Instant) -> Option<Duration> {
        let began = self.began.load(Ordering::Acquire).checked_sub(1)?;
        let began = self.origin + Duration::from_nanos(began);
        Some(now.saturating_duration_since(began))
    }

    /// Makes the source refuse its next read and discard the one in flight when it returns.
    pub fn abandon(&self) {
        self.abandoned.store(true, Ordering::Release);
    }

    /// Whether [`Self::abandon`] was called.
    #[must_use]
    pub fn is_abandoned(&self) -> bool {
        self.abandoned.load(Ordering::Acquire)
    }

    fn enter(&self) {
        let nanos = u64::try_from(self.origin.elapsed().as_nanos()).unwrap_or(u64::MAX - 1);
        self.began.store(nanos + 1, Ordering::Release);
    }

    fn leave(&self) {
        self.began.store(0, Ordering::Release);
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
        self.watch.enter();
        let result = self.inner.read_at(offset, buf);
        self.watch.leave();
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
    fn other_errors_are_not_a_blocked_mount() {
        assert!(!is_mount_blocked(&io::ErrorKind::TimedOut.into()));
        assert!(!is_mount_blocked(&io::Error::other("x")));
    }
}
