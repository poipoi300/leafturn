//! The shared PCM ring of an `lt:stream@1` worker, from the host's side.
//!
//! The worker owns the ring's memory as much as the host does, so it can
//! write anything into the cursors and records the host's [`PcmReader`]
//! trusts least. The input mixes records from the real writer with what a
//! hostile worker writes through the shared descriptor between reads: the
//! write cursor, the read cursor and the data region. The real writer keeps
//! running on whatever cursors that leaves, so its arithmetic meets them too.
//! Neither side may panic. AddressSanitizer cannot see into the shared
//! mapping, so the harness checks the bounds itself. The writer writes only
//! from a cursor on a record boundary, which keeps a pad and its header
//! inside the ring, and never fills the ring past its limit. Every read
//! either reports the ring corrupt or delivers a record from inside the
//! bytes the writer published, whose samples match the ring's bytes read
//! back through the descriptor, which ends where the ring does. Linux only,
//! where the ring is a sealed memfd.

use crate::Verdict;

#[cfg(target_os = "linux")]
pub(crate) fn run(data: &[u8]) -> Verdict {
    use std::fs::File;
    use std::os::unix::fs::FileExt;

    use lt_format_api::stream::{AudioFormat, PcmRing};

    use crate::input::Input;

    /// Byte offsets of the shared layout: two cursors, then the records.
    const WRITE_AT: u64 = 0;
    const READ_AT: u64 = 64;
    const DATA_AT: u64 = 128;
    /// The smallest ring the host makes.
    const CAPACITY: usize = 64 << 10;
    /// Operations per input.
    const STEPS: usize = 128;

    let mut input = Input::new(data);
    let format = AudioFormat {
        sample_rate: 48_000,
        channels: 1 + u16::from(input.u8() % 8),
    };
    let per_frame = format.bytes_per_frame() as usize;
    let (fd, ring) = PcmRing::create(format, CAPACITY).expect("a memfd ring");
    let capacity = ring.capacity() as u64;
    let shared = File::from(fd);
    let cursor = |at: u64| {
        let mut bytes = [0; 8];
        shared
            .read_exact_at(&mut bytes, at)
            .expect("the ring is readable");
        u64::from_le_bytes(bytes)
    };
    // A worker may set the read cursor before the host takes its reader.
    if input.bool() {
        shared
            .write_all_at(&input.u64().to_le_bytes(), READ_AT)
            .expect("the ring is writable");
    }
    let limit = match input.u16() {
        0 => CAPACITY,
        units => usize::from(units) * 16,
    };
    let mut writer = ring.writer(limit);
    let fill = limit.clamp(16, CAPACITY) as u64;
    let mut reader = ring.reader();
    // Where the reader is: the cursor it copied, then the one it publishes.
    let mut consumed = cursor(READ_AT);
    let mut out = Vec::new();
    let mut delivered = false;
    for _ in 0..STEPS {
        if input.is_empty() {
            break;
        }
        match input.u8() % 6 {
            0 => {
                let samples = vec![input.u8(); usize::from(input.u16() % 4096)];
                let (generation, pts_us) = (input.u32(), i64::from(input.u32()));
                let (from, read) = (cursor(WRITE_AT), cursor(READ_AT));
                if writer.try_write(generation, pts_us, &samples).is_ok() {
                    let to = cursor(WRITE_AT);
                    assert_eq!(
                        from % 16,
                        0,
                        "the writer wrote from {from}, off a record boundary"
                    );
                    assert!(to.wrapping_sub(from) >= 16 + samples.len() as u64);
                    assert!(
                        to.wrapping_sub(read) <= fill,
                        "the writer filled the ring past its limit"
                    );
                }
            }
            1 => {
                shared
                    .write_all_at(&input.u64().to_le_bytes(), WRITE_AT)
                    .expect("the ring is writable");
            }
            2 => {
                let at = u64::from(input.u32()) % capacity;
                let bytes = input.bytes(64);
                let room = usize::try_from(capacity - at).expect("inside the ring");
                shared
                    .write_all_at(&bytes[..bytes.len().min(room)], DATA_AT + at)
                    .expect("the ring is writable");
            }
            _ => {
                let write = cursor(WRITE_AT);
                match reader.read(&mut out) {
                    Ok(Some(chunk)) => {
                        // The record, and a pad skipped before it, lay inside
                        // the bytes published when the read began.
                        let read = cursor(READ_AT);
                        let taken = read.wrapping_sub(consumed);
                        assert!(
                            taken <= write.wrapping_sub(consumed),
                            "a read passed the write cursor"
                        );
                        assert!(taken >= 16 + out.len() as u64);
                        assert_eq!(read % 16, 0);
                        assert_eq!(out.len(), chunk.frames as usize * per_frame);
                        // The samples are the bytes at the record's place in
                        // the ring. The descriptor ends where the ring does,
                        // so samples from past its end read back short.
                        let record = 16 + out.len().next_multiple_of(16) as u64;
                        let at = read.wrapping_sub(record) % capacity;
                        let mut ring_bytes = vec![0; out.len()];
                        assert!(
                            shared
                                .read_exact_at(&mut ring_bytes, DATA_AT + at + 16)
                                .is_ok()
                                && ring_bytes == out,
                            "a read delivered bytes from outside its record"
                        );
                        consumed = read;
                        delivered = true;
                    }
                    Ok(None) => assert_eq!(write, consumed, "published bytes went unread"),
                    // A corrupt ring ends the stream.
                    Err(_) => break,
                }
            }
        }
    }
    let _ = (ring.unread_bytes(), reader.unread_bytes());
    Verdict::of(delivered)
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn run(data: &[u8]) -> Verdict {
    let _ = data;
    Verdict::Rejected
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn a_record_the_writer_published_is_delivered() {
        // Mono; leave the read cursor; the whole ring as the fill limit;
        // one 4-sample record; read it.
        let mut data = vec![0, 0, 0, 0, 0, 7, 8, 0];
        data.extend(1u32.to_le_bytes());
        data.extend(2u32.to_le_bytes());
        data.push(3);
        assert_eq!(run(&data), Verdict::Accepted);
    }
}
