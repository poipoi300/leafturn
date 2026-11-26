use std::fs::File;
use std::io;
use std::os::fd::OwnedFd;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use memmap2::{MmapOptions, MmapRaw};

use super::message::AudioFormat;

/// Cache-line separated cursors, then the data.
const WRITE_AT: usize = 0;
const READ_AT: usize = 64;
const DATA_AT: usize = 128;

/// Bytes of a record header: generation, frames, pts.
const RECORD_HEADER: usize = 16;

/// Records and the data region are multiples of this, so a header never
/// straddles the end of the ring.
const ALIGN: usize = 16;

/// Marks a record that only skips to the end of the ring.
const PAD: u32 = u32::MAX;

/// The smallest data region a ring may have.
const MIN_CAPACITY: usize = 64 << 10;

/// The ring cannot take the chunk now.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum RingFull {
    /// Wait for the reader and retry.
    #[error("the ring has no room yet")]
    Wait,
    /// The chunk can never fit this ring.
    #[error("the chunk is larger than the ring allows")]
    TooLarge,
    /// The chunk is empty or not a whole number of sample frames.
    #[error("the chunk is not a whole number of sample frames")]
    Misaligned,
    /// The cursors are corrupt: the write cursor is off a record boundary or
    /// further ahead of the read cursor than the ring holds. The stream
    /// cannot continue.
    #[error("the ring's cursors are corrupt")]
    Corrupt,
}

const fn align_up(value: usize) -> usize {
    value.div_ceil(ALIGN) * ALIGN
}

/// Where a cursor sits in a ring of `capacity` bytes.
///
/// Cursors only wrap past `u64::MAX` in a corrupt ring. Positions stay
/// continuous across that wrap when the capacity divides 2^64, as a power of
/// two does. With another capacity the writer and reader can place the record
/// after the wrap differently, and the reader's checks decide what it gets.
fn position(cursor: u64, capacity: usize) -> usize {
    usize::try_from(cursor % capacity as u64).expect("a remainder below the capacity fits usize")
}

/// A single-producer single-consumer ring of PCM records in shared memory.
///
/// Each record is a header (`generation: u32`, `frames: u32`, `pts_us: i64`)
/// and `frames` interleaved sample frames, padded to 16 bytes, and never wraps
/// the end: a short pad record skips it. The writer publishes with a release
/// store of its cursor and the reader consumes with a release store of its
/// own, so neither side takes a lock.
#[derive(Clone, Debug)]
pub struct PcmRing {
    shared: Arc<Shared>,
}

#[derive(Debug)]
struct Shared {
    map: MmapRaw,
    format: AudioFormat,
    /// Bytes of the data region.
    capacity: usize,
}

impl Shared {
    fn cursor(&self, at: usize) -> &AtomicU64 {
        // SAFETY: `at` is a cache-line offset inside the mapping, which is
        // page aligned and at least `DATA_AT` bytes, and only this module
        // accesses those eight bytes, always atomically.
        unsafe { AtomicU64::from_ptr(self.map.as_mut_ptr().add(at).cast::<u64>()) }
    }

    fn data(&self) -> *mut u8 {
        // SAFETY: the mapping holds `DATA_AT + capacity` bytes.
        unsafe { self.map.as_mut_ptr().add(DATA_AT) }
    }
}

impl PcmRing {
    /// Creates a sealed memfd ring of `capacity` data bytes (rounded up to
    /// 16) and maps it.
    ///
    /// # Errors
    ///
    /// `InvalidInput` for a capacity under 64 KiB or a format with no
    /// channels, and `memfd_create`, `ftruncate` or `mmap` failures.
    #[cfg(target_os = "linux")]
    pub fn create(format: AudioFormat, capacity: usize) -> io::Result<(OwnedFd, Self)> {
        use rustix::fs::{MemfdFlags, SealFlags};
        Self::check_format(format)?;
        let capacity = align_up(capacity.max(MIN_CAPACITY));
        let fd = rustix::fs::memfd_create(
            "lt-stream-pcm",
            MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING,
        )?;
        rustix::fs::ftruncate(&fd, (DATA_AT + capacity) as u64)?;
        rustix::fs::fcntl_add_seals(&fd, SealFlags::SHRINK | SealFlags::GROW | SealFlags::SEAL)?;
        let ring = Self::map(&fd, format)?;
        Ok((fd, ring))
    }

    fn check_format(format: AudioFormat) -> io::Result<()> {
        if format.channels == 0 || format.sample_rate == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "a PCM ring needs a sample rate and channels",
            ));
        }
        Ok(())
    }

    /// Maps a ring descriptor received from the peer; the capacity is what
    /// the descriptor holds past the cursors.
    ///
    /// # Errors
    ///
    /// `InvalidInput` for a format [`Self::create`] would refuse or a
    /// descriptor under 64 KiB of data, and `mmap` failures.
    pub fn map(fd: &OwnedFd, format: AudioFormat) -> io::Result<Self> {
        Self::check_format(format)?;
        let file = File::from(fd.try_clone()?);
        let total = usize::try_from(file.metadata()?.len())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "ring too large"))?;
        let capacity = total.saturating_sub(DATA_AT) / ALIGN * ALIGN;
        if capacity < MIN_CAPACITY {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "PCM ring descriptor holds under 64 KiB of data",
            ));
        }
        let map = MmapOptions::new().len(DATA_AT + capacity).map_raw(&file)?;
        Ok(Self {
            shared: Arc::new(Shared {
                map,
                format,
                capacity,
            }),
        })
    }

    /// The sample format.
    #[must_use]
    pub fn format(&self) -> AudioFormat {
        self.shared.format
    }

    /// Bytes of the data region.
    #[must_use]
    pub fn capacity(&self) -> usize {
        self.shared.capacity
    }

    /// Bytes written and not yet consumed, pads included.
    #[must_use]
    pub fn unread_bytes(&self) -> usize {
        let write = self.shared.cursor(WRITE_AT).load(Ordering::Acquire);
        let read = self.shared.cursor(READ_AT).load(Ordering::Acquire);
        usize::try_from(write.wrapping_sub(read)).unwrap_or(usize::MAX)
    }

    /// The producing end. One writer per ring, by protocol.
    #[must_use]
    pub fn writer(&self, fill_limit: usize) -> PcmWriter {
        PcmWriter {
            shared: Arc::clone(&self.shared),
            limit: fill_limit.clamp(ALIGN, self.shared.capacity),
        }
    }

    /// The consuming end. One reader per ring, by protocol.
    #[must_use]
    pub fn reader(&self) -> PcmReader {
        PcmReader {
            shared: Arc::clone(&self.shared),
            read: self.shared.cursor(READ_AT).load(Ordering::Acquire),
        }
    }
}

/// Appends records.
#[derive(Debug)]
pub struct PcmWriter {
    shared: Arc<Shared>,
    /// Unread bytes above which the writer waits, so a deep ring does not
    /// mean deep latency.
    limit: usize,
}

impl PcmWriter {
    /// Appends one record of whole sample frames.
    ///
    /// # Errors
    ///
    /// [`RingFull::Wait`] when the reader has not freed enough room yet,
    /// [`RingFull::TooLarge`] when the record could never fit,
    /// [`RingFull::Misaligned`] for an empty or fractional chunk and
    /// [`RingFull::Corrupt`] when the cursors are corrupt.
    pub fn try_write(
        &mut self,
        generation: u32,
        pts_us: i64,
        samples: &[u8],
    ) -> Result<(), RingFull> {
        let per_frame = self.shared.format.bytes_per_frame() as usize;
        if samples.is_empty() || !samples.len().is_multiple_of(per_frame) {
            return Err(RingFull::Misaligned);
        }
        let frames = u32::try_from(samples.len() / per_frame)
            .ok()
            .filter(|frames| *frames != PAD)
            .ok_or(RingFull::TooLarge)?;
        let record = RECORD_HEADER + align_up(samples.len());
        let capacity = self.shared.capacity;
        if record > self.limit / 2 {
            return Err(RingFull::TooLarge);
        }
        let write = self.shared.cursor(WRITE_AT).load(Ordering::Relaxed);
        let read = self.shared.cursor(READ_AT).load(Ordering::Acquire);
        // The cursors advance by wrapping arithmetic, as the reader's do. In
        // an intact ring the write cursor sits on a record boundary at most
        // the ring's length ahead of the read cursor. From any other cursor a
        // pad could be shorter than its header and end past the ring.
        let unread = write.wrapping_sub(read);
        if !write.is_multiple_of(ALIGN as u64) || unread > capacity as u64 {
            return Err(RingFull::Corrupt);
        }
        let unread = usize::try_from(unread).expect("at most the capacity");
        let at = position(write, capacity);
        let to_end = capacity - at;
        let pad = if record > to_end { to_end } else { 0 };
        if unread + pad + record > self.limit {
            return Err(RingFull::Wait);
        }
        let data = self.shared.data();
        let mut start = at;
        if pad > 0 {
            self.put_header(start, 0, PAD, 0);
            start = 0;
        }
        self.put_header(start, generation, frames, pts_us);
        // SAFETY: `start + record <= capacity`; the reader does not touch
        // bytes beyond the published write cursor.
        unsafe {
            std::ptr::copy_nonoverlapping(
                samples.as_ptr(),
                data.add(start + RECORD_HEADER),
                samples.len(),
            );
        }
        self.shared
            .cursor(WRITE_AT)
            .store(write.wrapping_add((pad + record) as u64), Ordering::Release);
        Ok(())
    }

    fn put_header(&self, at: usize, generation: u32, frames: u32, pts_us: i64) {
        let mut header = [0_u8; RECORD_HEADER];
        header[..4].copy_from_slice(&generation.to_le_bytes());
        header[4..8].copy_from_slice(&frames.to_le_bytes());
        header[8..].copy_from_slice(&pts_us.to_le_bytes());
        // SAFETY: `at + RECORD_HEADER <= capacity` by the callers' checks.
        unsafe { std::ptr::copy_nonoverlapping(header.as_ptr(), self.shared.data().add(at), 16) };
    }
}

/// One record read from the ring.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PcmChunk {
    /// The generation that produced it.
    pub generation: u32,
    /// Media time of its first sample frame.
    pub pts_us: i64,
    /// Sample frames in `data`.
    pub frames: u32,
}

/// The writer broke the ring's rules; the stream cannot continue.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("the PCM ring is corrupt: {0}")]
pub struct RingCorrupt(pub &'static str);

/// Consumes records.
///
/// The ring lives in memory the writer can change, so the reader keeps its own
/// cursor and only publishes it for the writer's benefit. It never reads the
/// published copy back, and it checks every cursor and record the writer
/// published before it touches the bytes they describe.
#[derive(Debug)]
pub struct PcmReader {
    shared: Arc<Shared>,
    /// Bytes consumed. It advances by whole records, so it stays a multiple
    /// of 16 once it starts as one; [`PcmRing::reader`] copies it from the shared
    /// cursor, which the writer may have set to anything, so `read` checks it.
    read: u64,
}

impl PcmReader {
    /// Reads the next record into `out` (replacing its contents), or `None`
    /// when the ring is empty.
    ///
    /// # Errors
    ///
    /// [`RingCorrupt`] when the writer's cursor is misaligned or further
    /// ahead than the ring holds, or a record is empty, overruns the ring or
    /// the published bytes, or follows a pad with a pad.
    pub fn read(&mut self, out: &mut Vec<u8>) -> Result<Option<PcmChunk>, RingCorrupt> {
        let capacity = self.shared.capacity;
        let per_frame = self.shared.format.bytes_per_frame() as usize;
        if !self.read.is_multiple_of(ALIGN as u64) {
            return Err(RingCorrupt("the reader's starting cursor is misaligned"));
        }
        let write = self.shared.cursor(WRITE_AT).load(Ordering::Acquire);
        let published = write.wrapping_sub(self.read);
        if published == 0 {
            return Ok(None);
        }
        if published > capacity as u64 || !write.is_multiple_of(ALIGN as u64) {
            return Err(RingCorrupt(
                "the write cursor is misaligned or too far ahead",
            ));
        }
        let mut padded = false;
        loop {
            let left = write.wrapping_sub(self.read);
            let at = position(self.read, capacity);
            if left < RECORD_HEADER as u64 {
                return Err(RingCorrupt("a record is cut off before its header"));
            }
            let mut header = [0_u8; RECORD_HEADER];
            // SAFETY: `self.read` is a multiple of 16 and the capacity is, so
            // `at + RECORD_HEADER <= capacity`; the writer published at
            // least `left >= RECORD_HEADER` bytes from here.
            unsafe {
                std::ptr::copy_nonoverlapping(self.shared.data().add(at), header.as_mut_ptr(), 16);
            }
            let generation = u32::from_le_bytes([header[0], header[1], header[2], header[3]]);
            let frames = u32::from_le_bytes([header[4], header[5], header[6], header[7]]);
            let mut pts = [0_u8; 8];
            pts.copy_from_slice(&header[8..]);
            if frames == PAD {
                let skip = (capacity - at) as u64;
                // A writer pads once, then writes the record that did not
                // fit, in the same publication.
                if padded || skip >= left {
                    return Err(RingCorrupt("a pad is repeated or has no record after it"));
                }
                padded = true;
                self.advance(skip);
                continue;
            }
            let bytes = (frames as usize)
                .checked_mul(per_frame)
                .filter(|bytes| *bytes > 0)
                .ok_or(RingCorrupt("a record is empty or its length overflows"))?;
            let record = RECORD_HEADER + align_up(bytes);
            if at + record > capacity || record as u64 > left {
                return Err(RingCorrupt(
                    "a record overruns the ring or what was published",
                ));
            }
            out.clear();
            out.resize(bytes, 0);
            // SAFETY: `at + RECORD_HEADER + bytes <= at + record <= capacity`
            // and the record lies inside the published bytes.
            unsafe {
                std::ptr::copy_nonoverlapping(
                    self.shared.data().add(at + RECORD_HEADER),
                    out.as_mut_ptr(),
                    bytes,
                );
            }
            self.advance(record as u64);
            return Ok(Some(PcmChunk {
                generation,
                pts_us: i64::from_le_bytes(pts),
                frames,
            }));
        }
    }

    /// Consumes `bytes` and tells the writer it has the room.
    fn advance(&mut self, bytes: u64) {
        // The writer may have started the cursor anywhere, up to just below
        // `u64::MAX`; it is compared with the write cursor by wrapping
        // arithmetic, so it advances by wrapping arithmetic too.
        self.read = self.read.wrapping_add(bytes);
        self.shared
            .cursor(READ_AT)
            .store(self.read, Ordering::Release);
    }

    /// Bytes written and not yet consumed, pads included.
    #[must_use]
    pub fn unread_bytes(&self) -> usize {
        let write = self.shared.cursor(WRITE_AT).load(Ordering::Acquire);
        usize::try_from(write.wrapping_sub(self.read)).unwrap_or(usize::MAX)
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    const FORMAT: AudioFormat = AudioFormat {
        sample_rate: 48_000,
        channels: 2,
    };

    fn ring() -> (OwnedFd, PcmRing) {
        PcmRing::create(FORMAT, 64 << 10).unwrap()
    }

    fn samples(frames: usize, seed: u8) -> Vec<u8> {
        (0..frames * 4)
            .map(|i| seed.wrapping_add(u8::try_from(i % 251).unwrap()))
            .collect()
    }

    #[test]
    fn records_come_out_in_order_with_their_timing() {
        let (_fd, ring) = ring();
        let mut writer = ring.writer(usize::MAX);
        let mut reader = ring.reader();
        writer.try_write(1, 100, &samples(480, 1)).unwrap();
        writer.try_write(1, 10_100, &samples(480, 2)).unwrap();
        let mut out = Vec::new();
        let first = reader.read(&mut out).unwrap().unwrap();
        assert_eq!(
            first,
            PcmChunk {
                generation: 1,
                pts_us: 100,
                frames: 480
            }
        );
        assert_eq!(out, samples(480, 1));
        assert_eq!(reader.read(&mut out).unwrap().unwrap().pts_us, 10_100);
        assert_eq!(out, samples(480, 2));
        assert!(reader.read(&mut out).unwrap().is_none());
        assert_eq!(ring.unread_bytes(), 0);
        assert_eq!(ring.format(), FORMAT);
    }

    #[test]
    fn records_wrap_through_a_pad_and_keep_their_bytes() {
        let (_fd, ring) = ring();
        let mut writer = ring.writer(usize::MAX);
        let mut reader = ring.reader();
        let mut out = Vec::new();
        // 3000 frames is 12 KB; seven of them wrap a 64 KiB ring.
        for round in 0_u8..40 {
            writer
                .try_write(round.into(), i64::from(round), &samples(3000, round))
                .unwrap();
            let chunk = reader.read(&mut out).unwrap().unwrap();
            assert_eq!(chunk.generation, u32::from(round));
            assert_eq!(out, samples(3000, round), "round {round}");
        }
    }

    #[test]
    fn a_full_ring_asks_the_writer_to_wait_until_the_reader_catches_up() {
        let (_fd, ring) = ring();
        let mut writer = ring.writer(20 << 10);
        let mut reader = ring.reader();
        let chunk = samples(1000, 0);
        let mut written = 0;
        while writer.try_write(0, 0, &chunk).is_ok() {
            written += 1;
        }
        assert!(written >= 4, "{written}");
        assert_eq!(writer.try_write(0, 0, &chunk), Err(RingFull::Wait));
        assert!(reader.unread_bytes() > 16 << 10);
        let mut out = Vec::new();
        reader.read(&mut out).unwrap().unwrap();
        writer.try_write(0, 0, &chunk).unwrap();
    }

    #[test]
    fn empty_fractional_and_oversized_chunks_are_refused() {
        let (_fd, ring) = ring();
        let mut writer = ring.writer(usize::MAX);
        assert_eq!(writer.try_write(0, 0, &[]), Err(RingFull::Misaligned));
        assert_eq!(
            writer.try_write(0, 0, &[1, 2, 3]),
            Err(RingFull::Misaligned)
        );
        assert_eq!(
            writer.try_write(0, 0, &samples(9000, 0)),
            Err(RingFull::TooLarge)
        );
    }

    #[test]
    fn a_second_mapping_shares_the_ring() {
        let (fd, ring) = ring();
        let peer = PcmRing::map(&fd, FORMAT).unwrap();
        ring.writer(usize::MAX)
            .try_write(7, 3, &samples(10, 4))
            .unwrap();
        let mut out = Vec::new();
        assert_eq!(peer.reader().read(&mut out).unwrap().unwrap().generation, 7);
    }

    #[test]
    fn bad_formats_capacities_and_descriptors_are_refused() {
        let silent = AudioFormat {
            sample_rate: 48_000,
            channels: 0,
        };
        assert!(PcmRing::create(silent, 64 << 10).is_err());
        assert_eq!(PcmRing::create(FORMAT, 100).unwrap().1.capacity(), 64 << 10);
        let small = rustix::fs::memfd_create("small", rustix::fs::MemfdFlags::CLOEXEC).unwrap();
        rustix::fs::ftruncate(&small, 100).unwrap();
        assert!(PcmRing::map(&small, FORMAT).is_err());
    }

    /// Overwrites `bytes` of the data region, as a hostile writer could.
    fn scribble(ring: &PcmRing, at: usize, bytes: &[u8]) {
        // SAFETY: the test owns both ends of the ring and stays inside it.
        unsafe {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), ring.shared.data().add(at), bytes.len());
        }
    }

    #[test]
    fn the_shared_read_cursor_is_for_the_writer_and_cannot_steer_the_reader() {
        let (_fd, ring) = ring();
        let mut writer = ring.writer(usize::MAX);
        let mut reader = ring.reader();
        writer.try_write(3, 9, &samples(10, 4)).unwrap();
        // A hostile writer parks the shared cursor four bytes before the end,
        // where a header read would run past the mapping.
        ring.shared
            .cursor(READ_AT)
            .store((ring.capacity() - 4) as u64, Ordering::Release);
        let mut out = Vec::new();
        let chunk = reader.read(&mut out).unwrap().unwrap();
        assert_eq!((chunk.generation, chunk.pts_us, chunk.frames), (3, 9, 10));
        assert_eq!(out, samples(10, 4));
        assert!(reader.read(&mut out).unwrap().is_none());
    }

    #[test]
    fn a_read_cursor_poisoned_before_the_reader_starts_is_corruption() {
        let (_fd, ring) = ring();
        // The worker holds the ring before Bound: a read cursor four bytes
        // before the end, and a write cursor 20 bytes past it, would make an
        // unchecked header copy run 12 bytes past the mapping.
        let read = (ring.capacity() - 4) as u64;
        ring.shared.cursor(READ_AT).store(read, Ordering::Release);
        ring.shared
            .cursor(WRITE_AT)
            .store(read + 20, Ordering::Release);
        let mut reader = ring.reader();
        assert!(reader.read(&mut Vec::new()).is_err());
    }

    #[test]
    fn a_read_cursor_poisoned_just_below_the_top_wraps_with_the_write_cursor() {
        let (_fd, ring) = ring();
        // Before Bound the worker parks the read cursor 16 bytes below
        // `u64::MAX`, behind a pad at the end of the ring and a record at
        // its start, so reading the pad carries the cursor past the top.
        let read = u64::MAX - 15;
        ring.shared.cursor(READ_AT).store(read, Ordering::Release);
        scribble(&ring, ring.capacity() - 16 + 4, &u32::MAX.to_le_bytes());
        let mut header = [0_u8; RECORD_HEADER];
        header[..4].copy_from_slice(&7_u32.to_le_bytes());
        header[4..8].copy_from_slice(&4_u32.to_le_bytes());
        scribble(&ring, 0, &header);
        scribble(&ring, RECORD_HEADER, &samples(4, 9));
        ring.shared
            .cursor(WRITE_AT)
            .store(read.wrapping_add(16 + 32), Ordering::Release);
        let mut reader = ring.reader();
        let mut out = Vec::new();
        let chunk = reader.read(&mut out).unwrap().unwrap();
        assert_eq!((chunk.generation, chunk.frames), (7, 4));
        assert_eq!(out, samples(4, 9));
        assert!(reader.read(&mut out).unwrap().is_none());
    }

    #[test]
    fn a_read_cursor_ahead_of_the_writer_is_corruption() {
        // The host publishes the read cursor; one ahead of the write cursor
        // is corrupt, and the writer stops instead of counting below zero.
        let (_fd, ring) = ring();
        ring.shared.cursor(READ_AT).store(64, Ordering::Release);
        let mut writer = ring.writer(usize::MAX);
        assert_eq!(
            writer.try_write(1, 0, &samples(4, 1)),
            Err(RingFull::Corrupt)
        );
        assert_eq!(ring.shared.cursor(WRITE_AT).load(Ordering::Acquire), 0);
    }

    #[test]
    fn a_write_cursor_off_a_record_boundary_is_corruption() {
        // 4 bytes before the end, a pad would be shorter than its own
        // header; nothing may be written from there.
        let (_fd, ring) = ring();
        let end = ring.capacity() as u64;
        ring.shared
            .cursor(READ_AT)
            .store(end - 16, Ordering::Release);
        ring.shared
            .cursor(WRITE_AT)
            .store(end - 4, Ordering::Release);
        let mut writer = ring.writer(usize::MAX);
        assert_eq!(
            writer.try_write(1, 0, &samples(2, 1)),
            Err(RingFull::Corrupt)
        );
        assert_eq!(
            ring.shared.cursor(WRITE_AT).load(Ordering::Acquire),
            end - 4
        );
        // The old writer padded from there and put the record at the ring's
        // start; nothing may land anywhere in the ring.
        // SAFETY: the test owns the ring and reads inside it.
        let data = unsafe { std::slice::from_raw_parts(ring.shared.data(), ring.capacity()) };
        assert!(
            data.iter().all(|byte| *byte == 0),
            "the writer wrote into the ring"
        );
    }

    #[test]
    fn cursors_that_start_near_the_top_carry_past_it_on_both_sides() {
        let (_fd, ring) = ring();
        // 16 bytes below the top, so the record pads to the ring's end and
        // the write cursor passes `u64::MAX`.
        let top = u64::MAX - 15;
        for cursor in [READ_AT, WRITE_AT] {
            ring.shared.cursor(cursor).store(top, Ordering::Release);
        }
        let mut writer = ring.writer(usize::MAX);
        let mut reader = ring.reader();
        writer.try_write(7, 0, &samples(4, 9)).unwrap();
        assert_eq!(ring.unread_bytes(), 16 + 32);
        let mut out = Vec::new();
        let chunk = reader.read(&mut out).unwrap().unwrap();
        assert_eq!((chunk.generation, chunk.frames), (7, 4));
        assert_eq!(out, samples(4, 9));
        assert_eq!(ring.unread_bytes(), 0);
    }

    #[test]
    fn a_misaligned_or_runaway_write_cursor_is_corruption() {
        for cursor in [5_u64, 64 << 10 | 16, u64::MAX - 15] {
            let (_fd, ring) = ring();
            let mut reader = ring.reader();
            ring.shared
                .cursor(WRITE_AT)
                .store(cursor, Ordering::Release);
            assert!(reader.read(&mut Vec::new()).is_err(), "cursor {cursor}");
        }
    }

    #[test]
    fn records_that_lie_about_their_length_are_corruption() {
        let lie = |frames: u32| {
            let (_fd, ring) = ring();
            let mut writer = ring.writer(usize::MAX);
            writer.try_write(0, 0, &samples(10, 0)).unwrap();
            scribble(&ring, 4, &frames.to_le_bytes());
            ring.reader().read(&mut Vec::new())
        };
        // More frames than were published (eleven still fit the record's padding),
        // more than the ring holds, none, and a count whose length overflows.
        for frames in [13, 0xffff, 0, u32::MAX - 1] {
            assert!(lie(frames).is_err(), "{frames} frames");
        }
        assert_eq!(lie(10).unwrap().unwrap().frames, 10);
        assert_eq!(lie(11).unwrap().unwrap().frames, 11);
    }

    #[test]
    fn a_pad_with_no_record_after_it_is_corruption() {
        let (_fd, ring) = ring();
        scribble(&ring, 4, &u32::MAX.to_le_bytes());
        ring.shared.cursor(WRITE_AT).store(16, Ordering::Release);
        assert_eq!(
            ring.reader().read(&mut Vec::new()),
            Err(RingCorrupt("a pad is repeated or has no record after it"))
        );
    }

    #[test]
    fn a_reader_starts_where_the_ring_already_is() {
        let (_fd, ring) = ring();
        let mut writer = ring.writer(usize::MAX);
        let mut first = ring.reader();
        writer.try_write(1, 0, &samples(10, 1)).unwrap();
        writer.try_write(2, 0, &samples(10, 2)).unwrap();
        let mut out = Vec::new();
        assert_eq!(first.read(&mut out).unwrap().unwrap().generation, 1);
        // A second reader, as the host's after a worker restart would be,
        // continues from the published cursor.
        let mut second = ring.reader();
        assert_eq!(second.read(&mut out).unwrap().unwrap().generation, 2);
        assert_eq!(second.unread_bytes(), 0);
    }
}
