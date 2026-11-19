use crate::byte_source::{ByteSource, SeekClass};
use std::error::Error;
use std::fmt;
use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// A flag one owner raises and any number of readers poll.
#[derive(Clone, Debug, Default)]
pub struct CancelToken(Arc<AtomicBool>);

impl CancelToken {
    /// A token that has not been cancelled.
    pub fn new() -> Self {
        Self::default()
    }

    /// Cancels every clone of this token. It cannot be undone.
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Release);
    }

    /// Whether any clone has been cancelled.
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

/// The error a [`CancellableSource`] raises once its token is cancelled.
#[derive(Debug)]
pub struct Cancelled;

impl fmt::Display for Cancelled {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("operation cancelled")
    }
}

impl Error for Cancelled {}

/// Whether `error` is a [`Cancelled`] raised by a source, as opposed to an IO failure.
pub fn is_cancelled(error: &io::Error) -> bool {
    error
        .get_ref()
        .is_some_and(|inner| inner.downcast_ref::<Cancelled>().is_some())
}

/// Fails every read once its token is cancelled.
///
/// A decoder that reads its input through this source stops at its next read,
/// so cancellation latency is bounded by how much one read lets the decoder
/// produce, not by the size of the member.
#[derive(Debug)]
pub struct CancellableSource<S> {
    inner: S,
    token: CancelToken,
}

impl<S> CancellableSource<S> {
    /// Guards `inner` with `token`.
    pub fn new(inner: S, token: CancelToken) -> Self {
        Self { inner, token }
    }
}

impl<S: ByteSource> ByteSource for CancellableSource<S> {
    fn len(&self) -> Option<u64> {
        self.inner.len()
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        if self.token.is_cancelled() {
            return Err(io::Error::other(Cancelled));
        }
        self.inner.read_at(offset, buf)
    }

    fn seek_class(&self) -> SeekClass {
        self.inner.seek_class()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancelling_one_clone_cancels_them_all() {
        let token = CancelToken::new();
        let other = token.clone();
        assert!(!other.is_cancelled());
        token.cancel();
        assert!(other.is_cancelled());
    }

    #[test]
    fn reads_fail_with_a_recognisable_error_after_cancellation() {
        let token = CancelToken::new();
        let source = CancellableSource::new(b"abcdef".to_vec(), token.clone());
        let mut buf = [0_u8; 3];
        assert_eq!(source.read_at(0, &mut buf).unwrap(), 3);
        token.cancel();
        let error = source.read_at(0, &mut buf).unwrap_err();
        assert!(is_cancelled(&error));
        assert_eq!(error.to_string(), "operation cancelled");
        assert_eq!(source.len(), Some(6));
        assert_eq!(source.seek_class(), SeekClass::Random);
    }

    #[test]
    fn other_io_errors_are_not_cancellation() {
        assert!(!is_cancelled(&io::ErrorKind::NotFound.into()));
        assert!(!is_cancelled(&io::Error::other("something else")));
    }
}
