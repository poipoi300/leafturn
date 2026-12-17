use crate::error::ZipError;
use crate::location::{DirectoryLocation, MIN_ENTRY_LEN, le16, le32, le64};
use lt_source::{ByteSource, MAX_READ_AT, SeekClass, read_exact_at};

pub(crate) const ENTRY_SIGNATURE: [u8; 4] = *b"PK\x01\x02";
const FIXED_LEN: usize = MIN_ENTRY_LEN;
/// Bytes requested per read; one entry may need more (name, extra and comment can each reach 64 KiB).
pub(crate) const WINDOW: usize = 64 * 1024;
/// How much a window grows after each read on a source where every read costs
/// a round trip. The first window stays small, so a book whose first rows are
/// all that is wanted does not wait for a megabyte, and the directory is then
/// read in a handful of round trips. A window never reaches past the
/// directory, so growth fetches no byte the directory does not hold.
pub(crate) const REMOTE_GROWTH: usize = 4;
const ZIP64_EXTRA_ID: u16 = 1;

/// One central-directory entry, borrowed from the iterator's window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RawEntry<'a> {
    /// The name exactly as stored, in whatever encoding the writer used.
    pub name: &'a [u8],
    /// General-purpose flags: bit 0 encrypted, bit 3 data descriptor, bit 11 UTF-8 name.
    pub flags: u16,
    /// Compression method: 0 stored, 8 deflate.
    pub method: u16,
    /// MS-DOS date (high half) and time (low half), local time without a zone.
    pub dos_datetime: u32,
    /// CRC-32 of the uncompressed data.
    pub crc32: u32,
    /// Bytes stored in the archive.
    pub compressed_size: u64,
    /// Bytes after decompression.
    pub uncompressed_size: u64,
    /// Offset of the local file header.
    pub header_offset: u64,
}

/// Streams central-directory entries in archive order using a bounded window.
///
/// Memory stays at one window whatever the entry count, and the first entries
/// are available after one read. Each [`EntryIter::next_entry`] call
/// invalidates the previous entry.
pub struct EntryIter<'a, S: ?Sized> {
    source: &'a S,
    next_read: u64,
    end: u64,
    remaining: u64,
    end_checked: bool,
    buffer: Vec<u8>,
    start: usize,
    filled: usize,
    window: usize,
    growing: bool,
}

impl<'a, S: ByteSource + ?Sized> EntryIter<'a, S> {
    /// Starts at the first entry of the directory at `location`.
    ///
    /// # Errors
    ///
    /// [`ZipError::Corrupt`] if the location's span overflows a 64-bit offset.
    pub fn new(source: &'a S, location: DirectoryLocation) -> Result<Self, ZipError> {
        let Some(end) = location.offset.checked_add(location.size) else {
            return Err(ZipError::Corrupt("directory span overflows"));
        };
        Ok(Self {
            source,
            next_read: location.offset,
            end,
            remaining: location.entry_count,
            end_checked: false,
            buffer: Vec::new(),
            start: 0,
            filled: 0,
            window: WINDOW,
            growing: source.seek_class() == SeekClass::Sequential,
        })
    }

    /// Entries not yet returned, as announced by the end record.
    pub fn remaining(&self) -> u64 {
        self.remaining
    }

    /// Returns the next entry, or `None` after the last one.
    ///
    /// # Errors
    ///
    /// [`ZipError::Truncated`] if the source ends inside the directory,
    /// [`ZipError::Corrupt`] for a bad signature or ZIP64 field, an entry
    /// that runs past the directory, or an announced count smaller than the
    /// entries present, and [`ZipError::Unsupported`] for a multi-disk entry.
    pub fn next_entry(&mut self) -> Result<Option<RawEntry<'_>>, ZipError> {
        if self.remaining == 0 {
            self.check_directory_end()?;
            return Ok(None);
        }
        self.ensure(FIXED_LEN)?;
        let header = &self.buffer[self.start..self.start + FIXED_LEN];
        if header[..4] != ENTRY_SIGNATURE {
            return Err(ZipError::Corrupt(
                "central directory entry signature missing",
            ));
        }
        let name_len = usize::from(le16(header, 28));
        let extra_len = usize::from(le16(header, 30));
        let comment_len = usize::from(le16(header, 32));
        let total = FIXED_LEN + name_len + extra_len + comment_len;
        self.ensure(total)?;
        self.remaining -= 1;
        let begin = self.start;
        self.start += total;
        let entry = &self.buffer[begin..begin + total];
        parse_entry(entry, name_len, extra_len).map(Some)
    }

    /// Refuses a directory that holds another entry after the announced count,
    /// which would otherwise hide that entry without a sign.
    fn check_directory_end(&mut self) -> Result<(), ZipError> {
        if self.end_checked {
            return Ok(());
        }
        let unread = (self.filled - self.start) as u64 + (self.end - self.next_read);
        if unread >= ENTRY_SIGNATURE.len() as u64 {
            self.ensure(ENTRY_SIGNATURE.len())?;
            if self.buffer[self.start..self.start + ENTRY_SIGNATURE.len()] == ENTRY_SIGNATURE {
                return Err(ZipError::Corrupt(
                    "directory holds more entries than the end record announces",
                ));
            }
        }
        // Set only once the check has run to completion, so a failure repeats.
        self.end_checked = true;
        Ok(())
    }

    /// Makes at least `needed` bytes available at `self.start`.
    fn ensure(&mut self, needed: usize) -> Result<(), ZipError> {
        if self.filled - self.start >= needed {
            return Ok(());
        }
        self.buffer.copy_within(self.start..self.filled, 0);
        self.filled -= self.start;
        self.start = 0;
        let capacity = self.window.max(needed);
        if self.buffer.len() < capacity {
            self.buffer.resize(capacity, 0);
        }
        let room = self.buffer.len() - self.filled;
        let available = self.end - self.next_read;
        let take = usize::try_from(available).map_or(room, |available| available.min(room));
        let target = &mut self.buffer[self.filled..self.filled + take];
        read_exact_at(self.source, self.next_read, target)
            .map_err(|error| ZipError::from_io(error, "central directory"))?;
        self.next_read += take as u64;
        self.filled += take;
        if self.growing {
            self.window = (self.window * REMOTE_GROWTH).min(MAX_READ_AT);
        }
        if self.filled < needed {
            return Err(ZipError::Corrupt(
                "central directory entry runs past the end of the directory",
            ));
        }
        Ok(())
    }
}

pub(crate) fn parse_entry(
    entry: &[u8],
    name_len: usize,
    extra_len: usize,
) -> Result<RawEntry<'_>, ZipError> {
    let mut compressed = u64::from(le32(entry, 20));
    let mut uncompressed = u64::from(le32(entry, 24));
    let mut disk = le16(entry, 34);
    let mut header_offset = u64::from(le32(entry, 42));
    let needs_extra = compressed == u64::from(u32::MAX)
        || uncompressed == u64::from(u32::MAX)
        || header_offset == u64::from(u32::MAX)
        || disk == u16::MAX;
    if needs_extra {
        let extra = &entry[FIXED_LEN + name_len..FIXED_LEN + name_len + extra_len];
        let mut fields = zip64_fields(extra)?;
        if uncompressed == u64::from(u32::MAX) {
            uncompressed = fields.take_u64()?;
        }
        if compressed == u64::from(u32::MAX) {
            compressed = fields.take_u64()?;
        }
        if header_offset == u64::from(u32::MAX) {
            header_offset = fields.take_u64()?;
        }
        if disk == u16::MAX {
            disk = u16::try_from(fields.take_u32()?).unwrap_or(u16::MAX);
        }
    }
    if disk != 0 {
        return Err(ZipError::Unsupported("entry on another disk".into()));
    }
    Ok(RawEntry {
        name: &entry[FIXED_LEN..FIXED_LEN + name_len],
        flags: le16(entry, 8),
        method: le16(entry, 10),
        dos_datetime: (u32::from(le16(entry, 14)) << 16) | u32::from(le16(entry, 12)),
        crc32: le32(entry, 16),
        compressed_size: compressed,
        uncompressed_size: uncompressed,
        header_offset,
    })
}

/// The data of the ZIP64 extended-information field, consumed front to back.
struct Zip64Fields<'a>(&'a [u8]);

impl Zip64Fields<'_> {
    fn take_u64(&mut self) -> Result<u64, ZipError> {
        if self.0.len() < 8 {
            return Err(ZipError::Corrupt("ZIP64 extra field is too short"));
        }
        let value = le64(self.0, 0);
        self.0 = &self.0[8..];
        Ok(value)
    }

    fn take_u32(&mut self) -> Result<u32, ZipError> {
        if self.0.len() < 4 {
            return Err(ZipError::Corrupt("ZIP64 extra field is too short"));
        }
        let value = le32(self.0, 0);
        self.0 = &self.0[4..];
        Ok(value)
    }
}

fn zip64_fields(mut extra: &[u8]) -> Result<Zip64Fields<'_>, ZipError> {
    while extra.len() >= 4 {
        let id = le16(extra, 0);
        let size = usize::from(le16(extra, 2));
        let Some(data) = extra[4..].get(..size) else {
            return Err(ZipError::Corrupt("extra field overruns its block"));
        };
        if id == ZIP64_EXTRA_ID {
            return Ok(Zip64Fields(data));
        }
        extra = &extra[4 + size..];
    }
    Err(ZipError::Corrupt(
        "entry fields are 0xFFFFFFFF without a ZIP64 extra field",
    ))
}
