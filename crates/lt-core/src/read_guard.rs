//! What a watchdog may ask of a source whose reads can stop answering.

use std::time::{Duration, Instant};

/// A source's reads as a watchdog sees them, without the source's IO.
///
/// A read stuck in a mount cannot be interrupted, so cancelling its decode
/// never frees the worker. The guard lets a coordinator tell a worker stuck
/// inside a read from one busy decoding, and abandon the source so the stuck
/// read's bytes are discarded when it finally returns.
pub trait ReadGuard: Send + Sync + std::fmt::Debug {
    /// How long the oldest read in flight has run at `now`, or `None`
    /// between reads.
    fn stalled_for(&self, now: Instant) -> Option<Duration>;

    /// Makes the source refuse its next read and discard those in flight
    /// when they return.
    fn abandon(&self);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[derive(Debug, Default)]
    struct Fixed(AtomicBool);

    impl ReadGuard for Fixed {
        fn stalled_for(&self, _: Instant) -> Option<Duration> {
            Some(Duration::from_secs(1))
        }

        fn abandon(&self) {
            self.0.store(true, Ordering::Release);
        }
    }

    #[test]
    fn a_guard_is_used_through_a_trait_object() {
        let guard: std::sync::Arc<dyn ReadGuard> = std::sync::Arc::new(Fixed::default());
        assert_eq!(
            guard.stalled_for(Instant::now()),
            Some(Duration::from_secs(1))
        );
        guard.abandon();
    }
}
