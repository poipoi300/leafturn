use std::sync::atomic::{AtomicUsize, Ordering};

/// What every range cache and held member may use together, whatever the
/// number of open books: PLAN §4.4's input and range cache, kept below the
/// 64 MiB it names so the scheduler's own input credit has room beside it.
/// These bytes are outside the scheduler's leases; this cap is their bound.
pub const RANGE_POOL_BYTES: usize = 32 << 20;

/// A byte budget shared by caches that live outside the scheduler's credit.
#[derive(Debug)]
pub struct RangePool {
    capacity: usize,
    used: AtomicUsize,
}

/// The process-wide pool the book readers draw on.
pub static GLOBAL: RangePool = RangePool::new(RANGE_POOL_BYTES);

impl RangePool {
    /// A pool of `capacity` bytes.
    #[must_use]
    pub const fn new(capacity: usize) -> Self {
        Self {
            capacity,
            used: AtomicUsize::new(0),
        }
    }

    /// Bytes leased now.
    #[must_use]
    pub fn used(&self) -> usize {
        self.used.load(Ordering::Acquire)
    }

    /// Reserves `bytes`, or `None` when the pool cannot spare them. The
    /// bytes return to the pool when the lease is dropped.
    #[must_use]
    pub fn lease(&'static self, bytes: usize) -> Option<RangeLease> {
        let mut used = self.used.load(Ordering::Relaxed);
        loop {
            let next = used
                .checked_add(bytes)
                .filter(|&next| next <= self.capacity)?;
            match self
                .used
                .compare_exchange_weak(used, next, Ordering::AcqRel, Ordering::Relaxed)
            {
                Ok(_) => {
                    return Some(RangeLease { pool: self, bytes });
                }
                Err(now) => used = now,
            }
        }
    }
}

/// Bytes reserved from a [`RangePool`] until dropped.
#[derive(Debug)]
pub struct RangeLease {
    pool: &'static RangePool,
    bytes: usize,
}

impl Drop for RangeLease {
    fn drop(&mut self) {
        self.pool.used.fetch_sub(self.bytes, Ordering::AcqRel);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pool(capacity: usize) -> &'static RangePool {
        Box::leak(Box::new(RangePool::new(capacity)))
    }

    #[test]
    fn leases_are_refused_past_the_capacity_and_returned_on_drop() {
        let pool = pool(100);
        let first = pool.lease(60).unwrap();
        assert_eq!(pool.used(), 60);
        assert!(pool.lease(41).is_none());
        let second = pool.lease(40).unwrap();
        assert_eq!(pool.used(), 100);
        drop(first);
        assert_eq!(pool.used(), 40);
        assert!(pool.lease(60).is_some());
        drop(second);
        assert_eq!(pool.used(), 0);
        assert!(
            pool.lease(usize::MAX).is_none(),
            "an overflowing request is refused"
        );
    }

    #[test]
    fn the_global_pool_is_the_documented_size() {
        assert_eq!(GLOBAL.capacity, RANGE_POOL_BYTES);
    }
}
