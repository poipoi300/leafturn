use crate::byte_source::{ByteSource, SeekClass};
use std::io;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

const NANOS: u128 = 1_000_000_000;

/// Latency and bandwidth of a medium: what one read costs before it returns.
///
/// A read of `n` bytes takes one round trip plus `n / bytes_per_second`. The
/// model has no jitter, so a run replays exactly.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LinkProfile {
    /// Round-trip time charged to every read, including one that returns no bytes.
    pub rtt: Duration,
    /// Sustained transfer rate.
    pub bytes_per_second: u64,
    /// Largest span one read returns, as a share protocol's maximum read size does.
    pub max_read: usize,
}

impl LinkProfile {
    /// A read costs nothing: the baseline a shaped run is compared with.
    pub const LOCAL: Self = Self {
        rtt: Duration::ZERO,
        bytes_per_second: u64::MAX,
        max_read: crate::MAX_READ_AT,
    };

    /// PLAN §12's remote gate: a share with a 40 ms round trip and 20 MiB/s.
    pub const SHARE_40MS_20MIB: Self = Self {
        rtt: Duration::from_millis(40),
        bytes_per_second: 20 << 20,
        max_read: crate::MAX_READ_AT,
    };

    /// What one read of `bytes` costs on this link.
    #[must_use]
    pub fn read_cost(&self, bytes: usize) -> Duration {
        let transfer = bytes as u128 * NANOS / u128::from(self.bytes_per_second.max(1));
        self.rtt + Duration::from_nanos(u64::try_from(transfer).unwrap_or(u64::MAX))
    }
}

/// One read as the link saw it, in the link's own time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReadRecord {
    /// Where the read started.
    pub offset: u64,
    /// Bytes it returned.
    pub bytes: usize,
    /// Link time when the read was issued.
    pub issued: Duration,
    /// Link time when it returned.
    pub returned: Duration,
}

#[derive(Default)]
struct LinkState {
    elapsed: Duration,
    reads: Vec<ReadRecord>,
    trigger: Option<(Duration, Trigger)>,
}

type Trigger = Box<dyn FnOnce() + Send>;

/// A simulated connection that every [`ShapedSource`] on it shares.
///
/// Time is virtual: a read advances the link's clock by its cost and sleeps
/// for nothing, so a measurement is exact and fast. The link serialises its
/// reads, which makes the model pessimistic for concurrent readers on a real
/// share, where round trips overlap.
pub struct Link {
    profile: LinkProfile,
    state: Mutex<LinkState>,
}

impl std::fmt::Debug for Link {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Link")
            .field("profile", &self.profile)
            .field("elapsed", &self.elapsed())
            .finish_non_exhaustive()
    }
}

impl Link {
    /// A link that starts at time zero.
    #[must_use]
    pub fn new(profile: LinkProfile) -> Arc<Self> {
        Arc::new(Self {
            profile,
            state: Mutex::default(),
        })
    }

    /// The costs this link charges.
    #[must_use]
    pub const fn profile(&self) -> LinkProfile {
        self.profile
    }

    fn state(&self) -> MutexGuard<'_, LinkState> {
        self.state.lock().expect("link state is never poisoned")
    }

    /// Link time spent in reads so far.
    #[must_use]
    pub fn elapsed(&self) -> Duration {
        self.state().elapsed
    }

    /// Every read so far, in issue order.
    #[must_use]
    pub fn reads(&self) -> Vec<ReadRecord> {
        self.state().reads.clone()
    }

    /// Bytes returned by every read so far.
    #[must_use]
    pub fn bytes(&self) -> u64 {
        self.state()
            .reads
            .iter()
            .map(|read| read.bytes as u64)
            .sum()
    }

    /// Runs `raise` when the first read that ends at or after `at` returns.
    ///
    /// Raising a cancellation from it models a user acting while a read is in
    /// flight: that read cannot be interrupted, so the consumer learns of the
    /// cancellation when it returns. The gap between `at` and the link time
    /// at which the consumer stops is the acknowledgement latency on a source
    /// that returns promptly.
    pub fn trigger_at(&self, at: Duration, raise: impl FnOnce() + Send + 'static) {
        self.state().trigger = Some((at, Box::new(raise)));
    }

    /// Forgets the recorded reads and trigger and restarts the clock.
    pub fn reset(&self) {
        *self.state() = LinkState::default();
    }

    fn charge(&self, offset: u64, bytes: usize) {
        let raise = {
            let mut state = self.state();
            let issued = state.elapsed;
            let returned = issued + self.profile.read_cost(bytes);
            state.elapsed = returned;
            state.reads.push(ReadRecord {
                offset,
                bytes,
                issued,
                returned,
            });
            if state
                .trigger
                .as_ref()
                .is_some_and(|(at, _)| returned >= *at)
            {
                state.trigger.take().map(|(_, raise)| raise)
            } else {
                None
            }
        };
        // Outside the lock, so the callback can ask the link for its own time.
        if let Some(raise) = raise {
            raise();
        }
    }
}

/// Reads `inner` and bills each read to a [`Link`].
///
/// The source reports [`SeekClass::Sequential`]: it models a share, where a
/// distant read costs a round trip.
#[derive(Debug)]
pub struct ShapedSource<S> {
    inner: S,
    link: Arc<Link>,
}

impl<S> ShapedSource<S> {
    /// Bills `inner`'s reads to `link`.
    pub const fn new(inner: S, link: Arc<Link>) -> Self {
        Self { inner, link }
    }
}

impl<S: ByteSource> ByteSource for ShapedSource<S> {
    fn len(&self) -> Option<u64> {
        self.inner.len()
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        let take = buf.len().min(self.link.profile.max_read);
        let count = self.inner.read_at(offset, &mut buf[..take])?;
        self.link.charge(offset, count);
        Ok(count)
    }

    fn seek_class(&self) -> SeekClass {
        SeekClass::Sequential
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIB: usize = 1 << 20;

    #[test]
    fn a_read_costs_one_round_trip_plus_its_transfer_time() {
        let profile = LinkProfile::SHARE_40MS_20MIB;
        assert_eq!(profile.read_cost(0), Duration::from_millis(40));
        assert_eq!(
            profile.read_cost(20 * MIB),
            Duration::from_millis(40) + Duration::from_secs(1)
        );
        assert_eq!(LinkProfile::LOCAL.read_cost(MIB), Duration::ZERO);
    }

    #[test]
    fn reads_advance_the_link_clock_and_are_recorded() {
        let link = Link::new(LinkProfile::SHARE_40MS_20MIB);
        let source = ShapedSource::new(vec![7_u8; 3 * MIB], Arc::clone(&link));
        let mut buf = vec![0_u8; 2 * MIB];
        assert_eq!(source.read_at(0, &mut buf).unwrap(), MIB);
        assert_eq!(source.read_at(MIB as u64, &mut buf[..16]).unwrap(), 16);
        let reads = link.reads();
        assert_eq!(reads.len(), 2);
        assert_eq!(reads[0].issued, Duration::ZERO);
        assert_eq!(reads[1].issued, reads[0].returned);
        assert_eq!(link.elapsed(), reads[1].returned);
        assert_eq!(link.bytes(), MIB as u64 + 16);
        assert_eq!(source.len(), Some(3 * MIB as u64));
        assert_eq!(source.seek_class(), SeekClass::Sequential);
        assert_eq!(link.profile(), LinkProfile::SHARE_40MS_20MIB);
    }

    #[test]
    fn a_read_past_the_end_still_costs_a_round_trip() {
        let link = Link::new(LinkProfile::SHARE_40MS_20MIB);
        let source = ShapedSource::new(vec![1_u8; 4], Arc::clone(&link));
        assert_eq!(source.read_at(9, &mut [0; 4]).unwrap(), 0);
        assert_eq!(link.elapsed(), Duration::from_millis(40));
    }

    #[test]
    fn errors_from_the_inner_source_are_not_billed() {
        struct Broken;
        impl ByteSource for Broken {
            fn len(&self) -> Option<u64> {
                None
            }
            fn read_at(&self, _: u64, _: &mut [u8]) -> io::Result<usize> {
                Err(io::ErrorKind::TimedOut.into())
            }
        }
        let link = Link::new(LinkProfile::SHARE_40MS_20MIB);
        let source = ShapedSource::new(Broken, Arc::clone(&link));
        assert_eq!(
            source.read_at(0, &mut [0; 1]).unwrap_err().kind(),
            io::ErrorKind::TimedOut
        );
        assert_eq!(link.elapsed(), Duration::ZERO);
    }

    #[test]
    fn the_trigger_fires_when_the_first_read_ending_past_it_returns() {
        let link = Link::new(LinkProfile::SHARE_40MS_20MIB);
        let token = crate::CancelToken::new();
        let raise = token.clone();
        link.trigger_at(Duration::from_millis(60), move || raise.cancel());
        let source = ShapedSource::new(vec![0_u8; MIB], Arc::clone(&link));
        let mut buf = [0_u8; 1];
        source.read_at(0, &mut buf).unwrap();
        // One round trip is 40 ms plus a byte; 60 ms has not passed.
        assert!(!token.is_cancelled());
        source.read_at(1, &mut buf).unwrap();
        assert!(token.is_cancelled());
        assert!(link.elapsed() >= Duration::from_millis(80));
    }

    #[test]
    fn a_trigger_can_sample_the_link_it_fires_on() {
        let link = Link::new(LinkProfile::SHARE_40MS_20MIB);
        let seen = Arc::new(Mutex::new(None));
        {
            let (link, seen) = (Arc::clone(&link), Arc::clone(&seen));
            link.clone().trigger_at(Duration::from_millis(1), move || {
                *seen.lock().unwrap() = Some((link.elapsed(), link.reads().len()));
            });
        }
        ShapedSource::new(vec![0_u8; 8], Arc::clone(&link))
            .read_at(0, &mut [0; 8])
            .unwrap();
        let (elapsed, reads) = seen.lock().unwrap().unwrap();
        assert_eq!((elapsed, reads), (link.elapsed(), 1));
    }

    #[test]
    fn reset_restarts_the_clock() {
        let link = Link::new(LinkProfile::SHARE_40MS_20MIB);
        let source = ShapedSource::new(vec![0_u8; 8], Arc::clone(&link));
        source.read_at(0, &mut [0; 8]).unwrap();
        link.reset();
        assert_eq!(link.elapsed(), Duration::ZERO);
        assert!(link.reads().is_empty());
    }
}
