use std::io::{ErrorKind, Read, Seek, SeekFrom};
use std::sync::{Arc, Mutex};

use lt_format_api::{ByteSource, ReadError};

use super::super::Shared;
use super::{BLOCK, Pin};

/// A source whose bytes can change after a pin is taken.
struct Changing(Arc<Mutex<Vec<u8>>>);

impl ByteSource for Changing {
    fn len(&self) -> Option<u64> {
        Some(self.0.lock().unwrap().len() as u64)
    }

    fn read_at(&self, offset: u64, bytes: &mut [u8]) -> Result<usize, ReadError> {
        let file = self.0.lock().unwrap();
        let start = usize::try_from(offset).unwrap().min(file.len());
        let len = bytes.len().min(file.len() - start);
        bytes[..len].copy_from_slice(&file[start..start + len]);
        Ok(len)
    }
}

fn source(bytes: &Arc<Mutex<Vec<u8>>>) -> Shared {
    Shared(Arc::new(Mutex::new(Box::new(Changing(Arc::clone(bytes))))))
}

fn file() -> Vec<u8> {
    (0..3 * BLOCK)
        .map(|index| u8::try_from(index % 251).unwrap())
        .collect()
}

#[test]
fn an_unchanged_source_reads_whole_and_seeks_forward() {
    let bytes = Arc::new(Mutex::new(file()));
    let source = source(&bytes);
    let head = BLOCK as u64 + 10;
    let pin = Pin::of(&source, head).unwrap();
    let mut read = Vec::new();
    pin.reader(&source).read_to_end(&mut read).unwrap();
    assert_eq!(read, file());
    // Forward moves read what they pass, within the head and after it.
    let mut reader = pin.reader(&source);
    reader.seek_relative(BLOCK as i64 + 20).unwrap();
    assert_eq!(reader.stream_position().unwrap(), BLOCK as u64 + 20);
    let mut inner = pin.reader(&source).into_inner();
    assert_eq!(inner.seek(SeekFrom::Current(20)).unwrap(), 20);
    let mut byte = [0];
    inner.read_exact(&mut byte).unwrap();
    assert_eq!(byte[0], file()[20]);
    assert_eq!(
        inner.seek(SeekFrom::Current(2 * BLOCK as i64)).unwrap(),
        2 * BLOCK as u64 + 21
    );
    inner.read_exact(&mut byte).unwrap();
    assert_eq!(byte[0], file()[2 * BLOCK + 21]);
    // Backward or absolute moves are refused, and so is a move past the end.
    assert_eq!(
        inner.seek(SeekFrom::Current(-1)).unwrap_err().kind(),
        ErrorKind::Unsupported
    );
    assert_eq!(
        inner.seek(SeekFrom::Start(0)).unwrap_err().kind(),
        ErrorKind::Unsupported
    );
    assert_eq!(
        inner
            .seek(SeekFrom::Current(4 * BLOCK as i64))
            .unwrap_err()
            .kind(),
        ErrorKind::UnexpectedEof
    );
}

#[test]
fn a_head_changed_after_the_pin_fails_before_it_is_served() {
    let bytes = Arc::new(Mutex::new(file()));
    let source = source(&bytes);
    let pin = Pin::of(&source, BLOCK as u64 + 10).unwrap();
    // A change in the second block: the first is served, the second not.
    bytes.lock().unwrap()[BLOCK + 5] ^= 1;
    let mut reader = pin.reader(&source);
    let mut first = vec![0; BLOCK];
    reader.read_exact(&mut first).unwrap();
    let mut next = [0];
    assert_eq!(
        reader.read_exact(&mut next).unwrap_err().kind(),
        ErrorKind::InvalidData
    );
    // A change after the head is read through.
    bytes.lock().unwrap()[BLOCK + 5] ^= 1;
    bytes.lock().unwrap()[2 * BLOCK] ^= 1;
    let mut read = Vec::new();
    pin.reader(&source).read_to_end(&mut read).unwrap();
    assert_eq!(read[2 * BLOCK], file()[2 * BLOCK] ^ 1);
    // A source cut short of its head is pinned as far as it goes.
    bytes.lock().unwrap().truncate(10);
    let short = Pin::of(&source, BLOCK as u64).unwrap();
    assert_eq!(short.len, 10);
}

#[test]
fn a_failed_last_block_serves_nothing_more_and_keeps_its_place() {
    let bytes = Arc::new(Mutex::new(file()));
    let source = source(&bytes);
    let pin = Pin::of(&source, BLOCK as u64 + 10).unwrap();
    bytes.lock().unwrap()[BLOCK + 5] ^= 1;
    let mut inner = pin.reader(&source).into_inner();
    let mut first = vec![0; BLOCK];
    inner.read_exact(&mut first).unwrap();
    // The short last block fails: the place told stays at its start, the
    // last offset checked, and every later read fails too.
    let mut next = [0];
    assert_eq!(
        inner.read(&mut next).unwrap_err().kind(),
        ErrorKind::InvalidData
    );
    assert_eq!(inner.stream_position().unwrap(), BLOCK as u64);
    bytes.lock().unwrap()[BLOCK + 5] ^= 1;
    assert_eq!(
        inner.read(&mut next).unwrap_err().kind(),
        ErrorKind::InvalidData
    );
}
