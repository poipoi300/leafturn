use crate::byte_source::ByteSource;
use std::io::{self, Read, Seek, SeekFrom};

/// A private seek position over a shared source, for readers that want `Read + Seek`.
///
/// Each cursor owns its position, so one source serves many consumers. Reads
/// are not buffered: wrap the cursor in `BufReader` when the consumer issues
/// many small reads.
#[derive(Debug)]
pub struct ReadAtCursor<S> {
    source: S,
    position: u64,
}

impl<S: ByteSource> ReadAtCursor<S> {
    /// Starts at offset zero.
    pub fn new(source: S) -> Self {
        Self {
            source,
            position: 0,
        }
    }
}

impl<S: ByteSource> Read for ReadAtCursor<S> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let count = self.source.read_at(self.position, buf)?;
        self.position += count as u64;
        Ok(count)
    }
}

impl<S: ByteSource> Seek for ReadAtCursor<S> {
    fn seek(&mut self, target: SeekFrom) -> io::Result<u64> {
        let next = match target {
            SeekFrom::Start(offset) => Some(offset),
            SeekFrom::Current(delta) => self.position.checked_add_signed(delta),
            SeekFrom::End(delta) => {
                let Some(end) = self.source.len() else {
                    return Err(io::Error::new(
                        io::ErrorKind::Unsupported,
                        "cannot seek from the end of a source of unknown length",
                    ));
                };
                end.checked_add_signed(delta)
            }
        };
        let Some(next) = next else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "seek before the start or past the 64-bit range",
            ));
        };
        self.position = next;
        Ok(next)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursor_reads_sequentially_from_the_start() {
        let mut cursor = ReadAtCursor::new(b"hello world".to_vec());
        let mut text = String::new();
        cursor.read_to_string(&mut text).unwrap();
        assert_eq!(text, "hello world");
    }

    #[test]
    fn cursor_seeks_from_start_current_and_end() {
        let mut cursor = ReadAtCursor::new(b"0123456789".to_vec());
        let mut two = [0_u8; 2];
        assert_eq!(cursor.seek(SeekFrom::Start(4)).unwrap(), 4);
        cursor.read_exact(&mut two).unwrap();
        assert_eq!(&two, b"45");
        assert_eq!(cursor.seek(SeekFrom::Current(-3)).unwrap(), 3);
        cursor.read_exact(&mut two).unwrap();
        assert_eq!(&two, b"34");
        assert_eq!(cursor.seek(SeekFrom::End(-2)).unwrap(), 8);
        cursor.read_exact(&mut two).unwrap();
        assert_eq!(&two, b"89");
        assert_eq!(cursor.read(&mut two).unwrap(), 0);
    }

    #[test]
    fn seeking_before_the_start_fails_without_moving() {
        let mut cursor = ReadAtCursor::new(b"abc".to_vec());
        cursor.seek(SeekFrom::Start(1)).unwrap();
        for target in [
            SeekFrom::Current(-2),
            SeekFrom::End(-4),
            SeekFrom::Current(i64::MIN),
        ] {
            let error = cursor.seek(target).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        }
        assert_eq!(cursor.stream_position().unwrap(), 1);
    }

    #[test]
    fn seeking_from_the_end_needs_a_known_length() {
        struct Stream;
        impl ByteSource for Stream {
            fn len(&self) -> Option<u64> {
                None
            }
            fn read_at(&self, _: u64, _: &mut [u8]) -> io::Result<usize> {
                Ok(0)
            }
        }
        let mut cursor = ReadAtCursor::new(Stream);
        let error = cursor.seek(SeekFrom::End(0)).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::Unsupported);
        assert_eq!(cursor.seek(SeekFrom::Start(9)).unwrap(), 9);
    }

    #[test]
    fn two_cursors_over_one_source_do_not_share_a_position() {
        let source = b"abcdef".to_vec();
        let mut first = ReadAtCursor::new(&source);
        let mut second = ReadAtCursor::new(&source);
        let mut one = [0_u8; 1];
        first.seek(SeekFrom::Start(4)).unwrap();
        first.read_exact(&mut one).unwrap();
        second.read_exact(&mut one).unwrap();
        assert_eq!(&one, b"a");
    }
}
