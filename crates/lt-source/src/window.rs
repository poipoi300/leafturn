use crate::byte_source::{ByteSource, SeekClass};
use std::io;

/// A fixed span `[start, start + len)` of another source.
///
/// A stored archive member or a nested archive that sits uncompressed inside
/// its parent is read through a `Window` without being copied.
#[derive(Debug)]
pub struct Window<S> {
    inner: S,
    start: u64,
    len: u64,
}

impl<S: ByteSource> Window<S> {
    /// Selects `len` bytes of `inner` starting at `start`.
    ///
    /// # Errors
    ///
    /// `InvalidInput` when `inner` has no known length or the span does not
    /// lie inside it.
    pub fn new(inner: S, start: u64, len: u64) -> io::Result<Self> {
        let Some(total) = inner.len() else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "a window needs a source of known length",
            ));
        };
        match start.checked_add(len) {
            Some(end) if end <= total => Ok(Self { inner, start, len }),
            _ => Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "window lies outside its source",
            )),
        }
    }
}

impl<S: ByteSource> ByteSource for Window<S> {
    fn len(&self) -> Option<u64> {
        Some(self.len)
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        if offset >= self.len {
            return Ok(0);
        }
        let remaining = self.len - offset;
        let take =
            usize::try_from(remaining).map_or(buf.len(), |remaining| remaining.min(buf.len()));
        self.inner.read_at(self.start + offset, &mut buf[..take])
    }

    fn seek_class(&self) -> SeekClass {
        self.inner.seek_class()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_exposes_only_its_span() {
        let data = b"0123456789".to_vec();
        let window = Window::new(&data, 2, 5).unwrap();
        assert_eq!(window.len(), Some(5));
        let mut buf = [0_u8; 8];
        assert_eq!(window.read_at(0, &mut buf).unwrap(), 5);
        assert_eq!(&buf[..5], b"23456");
        assert_eq!(window.read_at(3, &mut buf).unwrap(), 2);
        assert_eq!(&buf[..2], b"56");
        assert_eq!(window.read_at(5, &mut buf).unwrap(), 0);
        assert_eq!(window.read_at(u64::MAX, &mut buf).unwrap(), 0);
    }

    #[test]
    fn window_rejects_a_span_outside_its_source() {
        let data = b"0123456789".to_vec();
        for (start, len) in [(0, 11), (10, 1), (u64::MAX, 2), (5, u64::MAX)] {
            let error = Window::new(&data, start, len).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "{start} {len}");
        }
        assert!(Window::new(&data, 10, 0).is_ok());
    }

    #[test]
    fn window_requires_a_known_length() {
        #[derive(Debug)]
        struct Unsized;
        impl ByteSource for Unsized {
            fn len(&self) -> Option<u64> {
                None
            }
            fn read_at(&self, _: u64, _: &mut [u8]) -> io::Result<usize> {
                Ok(0)
            }
            fn seek_class(&self) -> SeekClass {
                SeekClass::Sequential
            }
        }
        let error = Window::new(Unsized, 0, 0).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    }

    #[test]
    fn nested_windows_compose_offsets() {
        let data = b"0123456789".to_vec();
        let outer = Window::new(&data, 2, 6).unwrap();
        let inner = Window::new(&outer, 1, 3).unwrap();
        let mut buf = [0_u8; 3];
        assert_eq!(inner.read_at(0, &mut buf).unwrap(), 3);
        assert_eq!(&buf, b"345");
        assert_eq!(inner.seek_class(), SeekClass::Random);
    }
}
