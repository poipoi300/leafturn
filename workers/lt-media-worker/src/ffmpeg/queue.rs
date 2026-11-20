//! The bounded queue between the demuxer and one decoder thread.
//!
//! Bounded by item count and by bytes, so a high-bitrate 4K video queue and a
//! small audio queue each hold a few seconds of media. A flush empties the
//! queue and leaves a marker first, so the consumer learns of the discontinuity
//! in order with the packets.
//!
//! The bounds are what keep playback from deadlocking: the demuxer blocks on
//! a full queue only while that stream's consumer is blocked downstream, and
//! the stream it is not feeding then starves. That cannot happen while the
//! container interleaves its streams more tightly than the smaller queue
//! holds; see the limits in [`super::Limits`].

use std::collections::VecDeque;
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

/// How long a blocked producer or consumer waits before rechecking its
/// cancel condition, which bounds a missed wake-up.
const RECHECK: Duration = Duration::from_millis(25);

/// Item and byte bounds of one queue.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Bounds {
    /// Most items held.
    pub items: usize,
    /// Most bytes held; one oversized item is still accepted into an empty
    /// queue.
    pub bytes: usize,
}

struct Inner<T> {
    items: VecDeque<(T, usize)>,
    bytes: usize,
    closed: bool,
}

/// A bounded multi-producer-safe FIFO with flush markers.
pub struct BoundedQueue<T> {
    inner: Mutex<Inner<T>>,
    changed: Condvar,
    bounds: Bounds,
}

impl<T> BoundedQueue<T> {
    /// An empty queue.
    #[must_use]
    pub fn new(bounds: Bounds) -> Self {
        Self {
            inner: Mutex::new(Inner {
                items: VecDeque::new(),
                bytes: 0,
                closed: false,
            }),
            changed: Condvar::new(),
            bounds,
        }
    }

    fn lock(&self) -> MutexGuard<'_, Inner<T>> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Items waiting.
    #[cfg(test)]
    #[must_use]
    pub fn len(&self) -> usize {
        self.lock().items.len()
    }

    /// Whether nothing waits.
    #[cfg(test)]
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.lock().items.is_empty()
    }

    /// Bytes waiting.
    #[cfg(test)]
    #[must_use]
    pub fn bytes(&self) -> usize {
        self.lock().bytes
    }

    /// Appends `item` of `weight` bytes, waiting while the queue is full.
    /// Returns `false` and drops the item when the queue closes or `cancel`
    /// says to give up. Calls `on_full` once before blocking, outside the lock.
    pub fn push(
        &self,
        item: T,
        weight: usize,
        cancel: impl Fn() -> bool,
        on_full: impl FnOnce(),
    ) -> bool {
        let mut on_full = Some(on_full);
        let mut inner = self.lock();
        loop {
            if inner.closed || cancel() {
                return false;
            }
            let fits = inner.items.len() < self.bounds.items
                && (inner.items.is_empty() || inner.bytes + weight <= self.bounds.bytes);
            if fits {
                inner.bytes += weight;
                inner.items.push_back((item, weight));
                self.changed.notify_all();
                return true;
            }
            if let Some(notify) = on_full.take() {
                drop(inner);
                notify();
                inner = self.lock();
                continue;
            }
            inner = self
                .changed
                .wait_timeout(inner, RECHECK)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }

    /// Appends a marker regardless of the bounds.
    pub fn push_marker(&self, marker: T) {
        let mut inner = self.lock();
        inner.items.push_back((marker, 0));
        self.changed.notify_all();
    }

    /// Drops everything waiting and leaves `marker` as the only item.
    pub fn flush_with(&self, marker: T) {
        let mut inner = self.lock();
        inner.items.clear();
        inner.bytes = 0;
        inner.items.push_back((marker, 0));
        self.changed.notify_all();
    }

    /// Takes the oldest item, waiting for one. `None` once the queue is
    /// closed and empty.
    pub fn pop(&self) -> Option<T> {
        let mut inner = self.lock();
        loop {
            if let Some((item, weight)) = inner.items.pop_front() {
                inner.bytes -= weight;
                self.changed.notify_all();
                return Some(item);
            }
            if inner.closed {
                return None;
            }
            inner = self
                .changed
                .wait_timeout(inner, RECHECK)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }

    /// Wakes every waiter so it rechecks its cancel condition.
    pub fn wake(&self) {
        let _inner = self.lock();
        self.changed.notify_all();
    }

    /// Closes the queue: waiting pops drain what is left and then return
    /// `None`, and pushes fail.
    pub fn close(&self) {
        self.lock().closed = true;
        self.changed.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Instant;

    use super::*;

    const SMALL: Bounds = Bounds {
        items: 3,
        bytes: 100,
    };

    #[test]
    fn items_come_out_in_order_and_bytes_are_tracked() {
        let queue = BoundedQueue::new(SMALL);
        assert!(queue.push(1, 10, || false, || ()));
        assert!(queue.push(2, 20, || false, || ()));
        assert_eq!((queue.len(), queue.bytes()), (2, 30));
        assert_eq!(queue.pop(), Some(1));
        assert_eq!(queue.bytes(), 20);
        assert_eq!(queue.pop(), Some(2));
        assert!(queue.is_empty());
    }

    #[test]
    fn a_full_queue_blocks_the_producer_until_the_consumer_pops() {
        let queue = Arc::new(BoundedQueue::new(SMALL));
        for item in 0..3 {
            assert!(queue.push(item, 1, || false, || ()));
        }
        let producer = {
            let queue = Arc::clone(&queue);
            std::thread::spawn(move || queue.push(9, 1, || false, || ()))
        };
        std::thread::sleep(Duration::from_millis(60));
        assert!(!producer.is_finished(), "the producer should be blocked");
        assert_eq!(queue.pop(), Some(0));
        assert!(producer.join().unwrap());
        assert_eq!(queue.len(), 3);
    }

    #[test]
    fn the_byte_bound_blocks_too_but_a_lone_oversized_item_is_accepted() {
        let queue = BoundedQueue::new(SMALL);
        assert!(queue.push(1, 500, || false, || ()));
        let cancel = AtomicBool::new(false);
        let started = Instant::now();
        let blocked = std::thread::scope(|scope| {
            let pusher = scope.spawn(|| queue.push(2, 1, || cancel.load(Ordering::Relaxed), || ()));
            std::thread::sleep(Duration::from_millis(60));
            cancel.store(true, Ordering::Relaxed);
            pusher.join().unwrap()
        });
        assert!(!blocked, "an oversized resident item blocks later ones");
        assert!(started.elapsed() < Duration::from_secs(2));
        assert_eq!(queue.len(), 1);
    }

    #[test]
    fn cancelling_releases_a_blocked_producer_without_enqueuing() {
        let queue = BoundedQueue::new(Bounds {
            items: 1,
            bytes: 10,
        });
        assert!(queue.push(1, 1, || false, || ()));
        assert!(!queue.push(2, 1, || true, || ()));
        assert_eq!(queue.len(), 1);
    }

    #[test]
    fn a_flush_leaves_only_its_marker_and_ignores_the_bounds() {
        let queue = BoundedQueue::new(SMALL);
        for item in 0..3 {
            assert!(queue.push(item, 30, || false, || ()));
        }
        queue.flush_with(100);
        queue.push_marker(101);
        queue.push_marker(102);
        queue.push_marker(103);
        assert_eq!(queue.bytes(), 0);
        assert_eq!(
            (0..4).map(|_| queue.pop().unwrap()).collect::<Vec<_>>(),
            vec![100, 101, 102, 103]
        );
    }

    #[test]
    fn closing_drains_then_ends_and_refuses_new_items() {
        let queue = BoundedQueue::new(SMALL);
        assert!(queue.push(1, 1, || false, || ()));
        queue.close();
        assert!(!queue.push(2, 1, || false, || ()));
        assert_eq!(queue.pop(), Some(1));
        assert_eq!(queue.pop(), None);
    }

    #[test]
    fn a_consumer_waiting_on_an_empty_queue_wakes_for_a_new_item() {
        let queue = Arc::new(BoundedQueue::new(SMALL));
        let consumer = {
            let queue = Arc::clone(&queue);
            std::thread::spawn(move || queue.pop())
        };
        std::thread::sleep(Duration::from_millis(40));
        queue.wake();
        assert!(queue.push(7, 1, || false, || ()));
        assert_eq!(consumer.join().unwrap(), Some(7));
    }
}
