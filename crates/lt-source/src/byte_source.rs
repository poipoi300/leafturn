use std::io;
use std::sync::Arc;

/// Largest span one [`ByteSource::read_at`] call transfers (PLAN §6.2).
pub const MAX_READ_AT: usize = 1 << 20;

/// How a source prefers to be read; the scheduler uses it to size read slots.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SeekClass {
    /// A read costs the same wherever it lands, such as memory or a local SSD.
    Random,
    /// A read far from the previous one is expensive: a network share, a
    /// spinning disk or a solid decoder.
    Sequential,
}

/// Positional, shareable access to bytes.
///
/// There is no cursor: every call names its offset, so concurrent consumers
/// never share a seek position. Implementations may return fewer bytes than
/// requested, never more than [`MAX_READ_AT`], and return `Ok(0)` only when
/// `buf` is empty or `offset` is at or past the end.
pub trait ByteSource: Send + Sync {
    /// Total length in bytes, or `None` when the source cannot say.
    fn len(&self) -> Option<u64>;

    /// Whether the source is known to hold no bytes; `None` when its length is unknown.
    fn is_empty(&self) -> Option<bool> {
        self.len().map(|len| len == 0)
    }

    /// Reads up to `buf.len().min(MAX_READ_AT)` bytes starting at `offset`.
    ///
    /// # Errors
    ///
    /// Returns the underlying IO error.
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize>;

    /// The access pattern this source is cheapest under.
    fn seek_class(&self) -> SeekClass {
        SeekClass::Random
    }
}

impl<T: ByteSource + ?Sized> ByteSource for &T {
    fn len(&self) -> Option<u64> {
        (**self).len()
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        (**self).read_at(offset, buf)
    }

    fn seek_class(&self) -> SeekClass {
        (**self).seek_class()
    }
}

impl<T: ByteSource + ?Sized> ByteSource for Box<T> {
    fn len(&self) -> Option<u64> {
        (**self).len()
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        (**self).read_at(offset, buf)
    }

    fn seek_class(&self) -> SeekClass {
        (**self).seek_class()
    }
}

impl<T: ByteSource + ?Sized> ByteSource for Arc<T> {
    fn len(&self) -> Option<u64> {
        (**self).len()
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        (**self).read_at(offset, buf)
    }

    fn seek_class(&self) -> SeekClass {
        (**self).seek_class()
    }
}

impl ByteSource for [u8] {
    fn len(&self) -> Option<u64> {
        Some(self.len() as u64)
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        let Ok(start) = usize::try_from(offset) else {
            return Ok(0);
        };
        let Some(available) = self.get(start..) else {
            return Ok(0);
        };
        let count = available.len().min(buf.len()).min(MAX_READ_AT);
        buf[..count].copy_from_slice(&available[..count]);
        Ok(count)
    }
}

impl ByteSource for Vec<u8> {
    fn len(&self) -> Option<u64> {
        Some(self.as_slice().len() as u64)
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        self.as_slice().read_at(offset, buf)
    }
}

/// Fills `buf` from `offset`, looping over short reads.
///
/// # Errors
///
/// `UnexpectedEof` when the source ends first, `InvalidInput` when the span
/// would overflow a 64-bit offset, or the underlying IO error. An
/// `Interrupted` read is retried.
pub fn read_exact_at<S: ByteSource + ?Sized>(
    source: &S,
    offset: u64,
    buf: &mut [u8],
) -> io::Result<()> {
    if offset.checked_add(buf.len() as u64).is_none() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "read span overflows a 64-bit offset",
        ));
    }
    let mut done = 0;
    while done < buf.len() {
        match source.read_at(offset + done as u64, &mut buf[done..]) {
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(count) => done += count,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Serves at most `limit` bytes per call and fails on request.
    struct Trickle<'a> {
        data: &'a [u8],
        limit: usize,
        interrupt_first: std::sync::atomic::AtomicBool,
    }

    impl ByteSource for Trickle<'_> {
        fn len(&self) -> Option<u64> {
            None
        }

        fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
            if self
                .interrupt_first
                .swap(false, std::sync::atomic::Ordering::SeqCst)
            {
                return Err(io::ErrorKind::Interrupted.into());
            }
            let take = buf.len().min(self.limit);
            self.data.read_at(offset, &mut buf[..take])
        }
    }

    #[test]
    fn slice_read_at_returns_requested_window() {
        let data = b"0123456789";
        let mut buf = [0_u8; 4];
        assert_eq!(data.as_slice().read_at(3, &mut buf).unwrap(), 4);
        assert_eq!(&buf, b"3456");
    }

    #[test]
    fn slice_read_at_is_short_at_the_end_and_zero_past_it() {
        let data = b"0123456789";
        let mut buf = [0_u8; 4];
        assert_eq!(data.as_slice().read_at(8, &mut buf).unwrap(), 2);
        assert_eq!(&buf[..2], b"89");
        assert_eq!(data.as_slice().read_at(10, &mut buf).unwrap(), 0);
        assert_eq!(data.as_slice().read_at(u64::MAX, &mut buf).unwrap(), 0);
    }

    #[test]
    fn slice_read_at_never_exceeds_the_read_bound() {
        let data = vec![7_u8; MAX_READ_AT + 10];
        let mut buf = vec![0_u8; MAX_READ_AT + 10];
        assert_eq!(data.read_at(0, &mut buf).unwrap(), MAX_READ_AT);
    }

    #[test]
    fn emptiness_follows_the_length() {
        assert_eq!(ByteSource::is_empty(&Vec::<u8>::new()), Some(true));
        assert_eq!(ByteSource::is_empty(&vec![0_u8]), Some(false));
        let unknown = Trickle {
            data: b"",
            limit: 1,
            interrupt_first: false.into(),
        };
        assert_eq!(unknown.is_empty(), None);
    }

    #[test]
    fn vec_reports_its_length() {
        assert_eq!(ByteSource::len(&vec![1_u8, 2, 3]), Some(3));
        assert_eq!(ByteSource::len(b"abc".as_slice()), Some(3));
        assert_eq!(vec![1_u8].seek_class(), SeekClass::Random);
    }

    #[test]
    fn reference_box_and_arc_forward_to_the_source() {
        let boxed: Box<dyn ByteSource> = Box::new(b"hello".to_vec());
        let shared: Arc<dyn ByteSource> = Arc::new(b"hello".to_vec());
        let source = b"hello".to_vec();
        let by_ref: &dyn ByteSource = &source;
        for view in [&boxed as &dyn ByteSource, &shared, &by_ref] {
            let mut buf = [0_u8; 3];
            assert_eq!(view.len(), Some(5));
            assert_eq!(view.read_at(1, &mut buf).unwrap(), 3);
            assert_eq!(&buf, b"ell");
            assert_eq!(view.seek_class(), SeekClass::Random);
        }
    }

    #[test]
    fn read_exact_at_loops_over_short_reads_and_retries_interruptions() {
        let source = Trickle {
            data: b"abcdefghij",
            limit: 3,
            interrupt_first: true.into(),
        };
        let mut buf = [0_u8; 8];
        read_exact_at(&source, 1, &mut buf).unwrap();
        assert_eq!(&buf, b"bcdefghi");
    }

    #[test]
    fn read_exact_at_reports_unexpected_eof() {
        let mut buf = [0_u8; 4];
        let error = read_exact_at(b"abc".as_slice(), 1, &mut buf).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::UnexpectedEof);
    }

    #[test]
    fn read_exact_at_rejects_a_span_that_overflows() {
        let mut buf = [0_u8; 4];
        let error = read_exact_at(b"abc".as_slice(), u64::MAX - 1, &mut buf).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    }

    #[test]
    fn read_exact_at_propagates_source_errors() {
        struct Broken;
        impl ByteSource for Broken {
            fn len(&self) -> Option<u64> {
                None
            }
            fn read_at(&self, _: u64, _: &mut [u8]) -> io::Result<usize> {
                Err(io::ErrorKind::PermissionDenied.into())
            }
        }
        let mut buf = [0_u8; 1];
        let error = read_exact_at(&Broken, 0, &mut buf).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
    }

    #[test]
    fn empty_read_at_an_empty_source_succeeds() {
        let mut buf = [];
        read_exact_at(b"".as_slice(), 0, &mut buf).unwrap();
    }
}
