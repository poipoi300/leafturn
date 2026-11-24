//! Deadline queues, subscriber coalescing and byte leases with a replayable clock.
//! May use lt-core and headless scheduling primitives.
//!
//! [`media`] holds the host-owned media clock and the due-frame scheduler.

pub mod media;
pub mod still;
pub mod thumbnail;

/// The pending demand for a serial worker. New requests replace pending
/// work, without interrupting the operation already in progress.
pub struct Latest<T>(async_channel::Sender<T>);

impl<T> Latest<T> {
    /// Creates a demand slot and its worker's receiver.
    #[must_use]
    pub fn channel() -> (Self, async_channel::Receiver<T>) {
        let (sender, receiver) = async_channel::bounded(1);
        (Self(sender), receiver)
    }

    /// Sets the latest demand. Returns false if the worker has stopped.
    pub fn request(&self, value: T) -> bool {
        self.0.force_send(value).is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_replace_pending_work_and_report_a_closed_worker() {
        let (requests, worker) = Latest::channel();
        assert!(requests.request(1));
        assert_eq!(worker.try_recv().unwrap(), 1);
        assert!(requests.request(2));
        assert!(requests.request(3));
        assert_eq!(worker.try_recv().unwrap(), 3);
        assert!(worker.is_empty());
        drop(worker);
        assert!(!requests.request(4));
    }
}
