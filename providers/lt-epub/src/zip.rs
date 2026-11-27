//! Bounded positional ZIP reader over [`lt_format_api::ByteSource`].
//!
//! Reads only the EOCD tail, central directory windows, and requested members
//! through bounded positional reads without buffering the full archive in RAM.
//! Compiles identically on native targets and `wasm32-unknown-unknown`.

use std::collections::HashMap;
use std::io::{self, Read};

use crc32fast::Hasher;
use flate2::read::DeflateDecoder;
use lt_format_api::{ByteSource, Limit, MAX_READ_BYTES, ProviderError, ReadError};

use crate::path::normalize_zip_path;

const LOCAL_SIG: [u8; 4] = *b"PK\x03\x04";
const CENTRAL_SIG: [u8; 4] = *b"PK\x01\x02";
const EOCD_SIG: [u8; 4] = *b"PK\x05\x06";
const ZIP64_LOCATOR_SIG: [u8; 4] = *b"PK\x06\x07";
const ZIP64_RECORD_SIG: [u8; 4] = *b"PK\x06\x06";

const LOCAL_FIXED_LEN: usize = 30;
const CENTRAL_FIXED_LEN: usize = 46;
const EOCD_LEN: usize = 22;
const MAX_COMMENT: usize = 0xFFFF;
const ZIP64_LOCATOR_LEN: usize = 20;
const ZIP64_RECORD_LEN: usize = 56;
const ZIP64_EXTRA_ID: u16 = 1;

const READ_CHUNK: usize = 64 << 10;
const DECODE_CHUNK: usize = 16 << 10;

/// Maximum central directory entries admitted in one EPUB container.
pub const MAX_ZIP_ENTRIES: u64 = 65_536;
/// Maximum central directory size in bytes admitted in one EPUB container.
pub const MAX_CENTRAL_DIR_BYTES: u64 = 16 << 20;
/// Maximum raw byte length of a single ZIP member name.
const MAX_ENTRY_NAME_BYTES: usize = 4096;

/// Metadata for one member in the ZIP central directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ZipEntry {
    /// Normalized UTF-8 archive path, when valid and safe (no `..` or leading `/`).
    pub path: Option<String>,
    /// General-purpose bit flags.
    pub flags: u16,
    /// Compression method (`0` = stored, `8` = deflate).
    pub method: u16,
    /// Expected CRC-32 of the uncompressed payload.
    pub crc32: u32,
    /// Compressed byte count stored in the archive.
    pub compressed_size: u64,
    /// Declared uncompressed byte count.
    pub uncompressed_size: u64,
    /// Byte offset of the local file header in the archive.
    pub header_offset: u64,
}

impl ZipEntry {
    /// Whether the ZIP entry declares encryption (traditional or WinZip AES).
    #[must_use]
    pub const fn is_encrypted(&self) -> bool {
        (self.flags & 1) != 0 || self.method == 99
    }
}

/// Indexed central directory of a ZIP container.
#[derive(Clone, Debug)]
pub struct ZipArchive {
    entries: Vec<ZipEntry>,
    by_path: HashMap<String, usize>,
}

impl ZipArchive {
    /// Parses and validates the central directory from `source` using bounded reads.
    ///
    /// # Errors
    ///
    /// Returns typed [`ProviderError`] on non-ZIP input, truncation, corruption,
    /// multi-disk archives, or central directory limit violations.
    pub fn open(source: &dyn ByteSource) -> Result<Self, ProviderError> {
        let location = locate_directory(source)?;
        if location.entry_count > MAX_ZIP_ENTRIES {
            return Err(ProviderError::LimitExceeded(Limit::Entries));
        }
        if location.size > MAX_CENTRAL_DIR_BYTES {
            return Err(ProviderError::LimitExceeded(Limit::Memory));
        }
        let expected_count = usize::try_from(location.entry_count)
            .map_err(|_| ProviderError::LimitExceeded(Limit::Entries))?;
        let mut entries = Vec::with_capacity(expected_count.min(1024));
        let mut by_path = HashMap::with_capacity(expected_count.min(1024));

        let cd_end = location
            .offset
            .checked_add(location.size)
            .ok_or_else(|| ProviderError::Corrupt("central directory span overflows".into()))?;
        let mut next_read = location.offset;
        let mut buffer = Vec::new();
        let mut start = 0usize;
        let mut filled = 0usize;

        for ordinal in 0..expected_count {
            ensure_window(
                source,
                &mut buffer,
                &mut start,
                &mut filled,
                &mut next_read,
                cd_end,
                CENTRAL_FIXED_LEN,
            )?;
            let header = &buffer[start..start + CENTRAL_FIXED_LEN];
            if header[..4] != CENTRAL_SIG {
                return Err(ProviderError::Corrupt(
                    "central directory entry signature missing".into(),
                ));
            }
            let name_len = usize::from(le16(header, 28));
            let extra_len = usize::from(le16(header, 30));
            let comment_len = usize::from(le16(header, 32));
            if name_len > MAX_ENTRY_NAME_BYTES {
                return Err(ProviderError::LimitExceeded(Limit::Memory));
            }
            let total = CENTRAL_FIXED_LEN + name_len + extra_len + comment_len;
            ensure_window(
                source,
                &mut buffer,
                &mut start,
                &mut filled,
                &mut next_read,
                cd_end,
                total,
            )?;

            let raw = &buffer[start..start + total];
            start += total;
            let entry = parse_central_entry(raw, name_len, extra_len)?;
            if let Some(path) = &entry.path
                && by_path.insert(path.clone(), ordinal).is_some()
            {
                return Err(ProviderError::Corrupt(format!(
                    "duplicate normalized ZIP entry path: {path}"
                )));
            }
            entries.push(entry);
        }

        // Refuse hidden extra entries past the announced count.
        let unread = (filled - start) as u64 + (cd_end - next_read);
        if unread >= CENTRAL_SIG.len() as u64 {
            ensure_window(
                source,
                &mut buffer,
                &mut start,
                &mut filled,
                &mut next_read,
                cd_end,
                CENTRAL_SIG.len(),
            )?;
            if buffer[start..start + CENTRAL_SIG.len()] == CENTRAL_SIG {
                return Err(ProviderError::Corrupt(
                    "central directory holds more entries than announced".into(),
                ));
            }
        }

        Ok(Self { entries, by_path })
    }

    /// Looks up a member by normalized archive path.
    #[must_use]
    pub fn get_by_path(&self, path: &str) -> Option<&ZipEntry> {
        let ordinal = *self.by_path.get(path)?;
        self.entries.get(ordinal)
    }

    /// Returns whether `path` is present in the archive.
    #[must_use]
    pub fn contains_path(&self, path: &str) -> bool {
        self.by_path.contains_key(path)
    }

    /// Reads and verifies `entry` from `source`, capping decompressed output at
    /// `max_bytes`.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::PasswordRequired`] for encrypted entries,
    /// [`ProviderError::LimitExceeded`] when the entry or its inflated stream
    /// exceeds `max_bytes`, [`ProviderError::Corrupt`] for header/size/CRC
    /// mismatches or damaged deflate streams, and [`ProviderError::Truncated`]
    /// on unexpected end of input.
    pub fn read_member(
        source: &dyn ByteSource,
        entry: &ZipEntry,
        max_bytes: u64,
    ) -> Result<Vec<u8>, ProviderError> {
        if entry.is_encrypted() {
            return Err(ProviderError::PasswordRequired);
        }
        if entry.uncompressed_size > max_bytes {
            return Err(ProviderError::LimitExceeded(Limit::OutputBytes));
        }
        if entry.method == 0 && entry.compressed_size != entry.uncompressed_size {
            return Err(ProviderError::Corrupt(
                "stored ZIP member sizes disagree".into(),
            ));
        }
        if entry.method != 0 && entry.method != 8 {
            return Err(ProviderError::Unsupported);
        }

        let length = source.len().ok_or(ProviderError::Unsupported)?;
        if entry
            .header_offset
            .checked_add(LOCAL_FIXED_LEN as u64)
            .is_none_or(|end| end > length)
        {
            return Err(ProviderError::Corrupt(
                "local file header lies past end of archive".into(),
            ));
        }
        let mut local = [0u8; LOCAL_FIXED_LEN];
        read_exact_at(source, entry.header_offset, &mut local)?;
        if local[..4] != LOCAL_SIG {
            return Err(ProviderError::Corrupt(
                "local file header signature missing".into(),
            ));
        }
        if le16(&local, 8) != entry.method {
            return Err(ProviderError::Corrupt(
                "local and central compression methods differ".into(),
            ));
        }
        let name_len = u64::from(le16(&local, 26));
        let extra_len = u64::from(le16(&local, 28));
        let data_offset = entry
            .header_offset
            .checked_add(LOCAL_FIXED_LEN as u64 + name_len + extra_len)
            .ok_or_else(|| ProviderError::Corrupt("member data offset overflows".into()))?;
        let data_end = data_offset
            .checked_add(entry.compressed_size)
            .ok_or_else(|| ProviderError::Corrupt("member data span overflows".into()))?;
        if data_end > length {
            return Err(ProviderError::Corrupt(
                "member data lies past end of archive".into(),
            ));
        }

        let expected_len = usize::try_from(entry.uncompressed_size)
            .map_err(|_| ProviderError::LimitExceeded(Limit::OutputBytes))?;
        let max_len = usize::try_from(max_bytes).unwrap_or(usize::MAX);
        let capacity = expected_len.min(max_len).min(1 << 20);
        let mut out = Vec::with_capacity(capacity);
        let mut hasher = Hasher::new();

        if entry.method == 0 {
            out.resize(expected_len, 0);
            read_exact_at(source, data_offset, &mut out)?;
            hasher.update(&out);
        } else {
            let reader = WindowReader::new(source, data_offset, entry.compressed_size);
            let mut decoder = DeflateDecoder::new(reader);
            let mut scratch = [0u8; DECODE_CHUNK];
            loop {
                match decoder.read(&mut scratch) {
                    Ok(0) => break,
                    Ok(n) => {
                        let new_len = out.len().saturating_add(n);
                        if new_len > max_len {
                            return Err(ProviderError::LimitExceeded(Limit::OutputBytes));
                        }
                        if (new_len as u64) > entry.uncompressed_size {
                            return Err(ProviderError::Corrupt(
                                "deflate stream exceeds declared uncompressed size".into(),
                            ));
                        }
                        hasher.update(&scratch[..n]);
                        out.extend_from_slice(&scratch[..n]);
                    }
                    Err(err) => return Err(map_deflate_io_error(err)),
                }
            }
            if (out.len() as u64) != entry.uncompressed_size {
                return Err(ProviderError::Corrupt(
                    "deflate stream shorter than declared uncompressed size".into(),
                ));
            }
        }

        if hasher.finalize() != entry.crc32 {
            return Err(ProviderError::Corrupt("ZIP member CRC-32 mismatch".into()));
        }
        Ok(out)
    }
}

struct DirectoryLocation {
    entry_count: u64,
    offset: u64,
    size: u64,
}

fn locate_directory(source: &dyn ByteSource) -> Result<DirectoryLocation, ProviderError> {
    let len = source.len().ok_or(ProviderError::Unsupported)?;
    if len < EOCD_LEN as u64 {
        return Err(missing_end_record(source, len));
    }
    let window_len = len.min((EOCD_LEN + MAX_COMMENT) as u64);
    let window_start = len - window_len;
    let mut window = vec![0u8; usize::try_from(window_len).expect("window fits in usize")];
    read_exact_at(source, window_start, &mut window)?;

    let found = (0..=window.len() - EOCD_LEN).rev().find(|&at| {
        window[at..at + 4] == EOCD_SIG
            && at + EOCD_LEN + usize::from(le16(&window, at + 20)) <= window.len()
    });
    let Some(at) = found else {
        return Err(missing_end_record(source, len));
    };
    let record_start = window_start + at as u64;

    let this_disk = le16(&window, at + 4);
    let cd_disk = le16(&window, at + 6);
    let count = le16(&window, at + 10);
    let size = le32(&window, at + 12);
    let offset = le32(&window, at + 16);
    let needs_zip64 =
        count == u16::MAX || size == u32::MAX || offset == u32::MAX || this_disk == u16::MAX;

    if needs_zip64 && let Some((loc, zip64_start)) = read_zip64(source, record_start)? {
        return validate_directory(loc, zip64_start);
    }
    if this_disk != 0 || cd_disk != 0 {
        return Err(ProviderError::Unsupported);
    }
    if size == u32::MAX || offset == u32::MAX {
        return Err(ProviderError::Corrupt(
            "ZIP directory fields are 0xFFFFFFFF without ZIP64 end records".into(),
        ));
    }
    validate_directory(
        DirectoryLocation {
            entry_count: u64::from(count),
            offset: u64::from(offset),
            size: u64::from(size),
        },
        record_start,
    )
}

fn missing_end_record(source: &dyn ByteSource, len: u64) -> ProviderError {
    if len < LOCAL_SIG.len() as u64 {
        return ProviderError::Unsupported;
    }
    let mut start = [0u8; 4];
    match read_exact_at(source, 0, &mut start) {
        Ok(()) if start == LOCAL_SIG => ProviderError::Truncated,
        Ok(()) => ProviderError::Unsupported,
        Err(err) => err,
    }
}

fn validate_directory(
    location: DirectoryLocation,
    records_start: u64,
) -> Result<DirectoryLocation, ProviderError> {
    let end = location
        .offset
        .checked_add(location.size)
        .ok_or_else(|| ProviderError::Corrupt("central directory span overflows".into()))?;
    if end > records_start {
        return Err(ProviderError::Corrupt(
            "central directory extends past end records".into(),
        ));
    }
    if location.entry_count > location.size / CENTRAL_FIXED_LEN as u64 {
        return Err(ProviderError::Corrupt(
            "entry count cannot fit in central directory size".into(),
        ));
    }
    Ok(location)
}

fn read_zip64(
    source: &dyn ByteSource,
    eocd_start: u64,
) -> Result<Option<(DirectoryLocation, u64)>, ProviderError> {
    let Some(locator_start) = eocd_start.checked_sub(ZIP64_LOCATOR_LEN as u64) else {
        return Ok(None);
    };
    let mut locator = [0u8; ZIP64_LOCATOR_LEN];
    read_exact_at(source, locator_start, &mut locator)?;
    if locator[..4] != ZIP64_LOCATOR_SIG {
        return Ok(None);
    }
    if le32(&locator, 4) != 0 || le32(&locator, 16) > 1 {
        return Err(ProviderError::Unsupported);
    }
    let record_start = le64(&locator, 8);
    if record_start
        .checked_add(ZIP64_RECORD_LEN as u64)
        .is_none_or(|end| end > locator_start)
    {
        return Err(ProviderError::Corrupt(
            "ZIP64 end record lies outside archive".into(),
        ));
    }
    let mut record = [0u8; ZIP64_RECORD_LEN];
    read_exact_at(source, record_start, &mut record)?;
    if record[..4] != ZIP64_RECORD_SIG {
        return Err(ProviderError::Corrupt(
            "ZIP64 end record signature missing".into(),
        ));
    }
    if le32(&record, 16) != 0 || le32(&record, 20) != 0 {
        return Err(ProviderError::Unsupported);
    }
    let on_disk = le64(&record, 24);
    let total = le64(&record, 32);
    if on_disk != total {
        return Err(ProviderError::Corrupt(
            "ZIP64 end record entry counts disagree".into(),
        ));
    }
    Ok(Some((
        DirectoryLocation {
            entry_count: total,
            size: le64(&record, 40),
            offset: le64(&record, 48),
        },
        record_start,
    )))
}

fn ensure_window(
    source: &dyn ByteSource,
    buffer: &mut Vec<u8>,
    start: &mut usize,
    filled: &mut usize,
    next_read: &mut u64,
    end: u64,
    needed: usize,
) -> Result<(), ProviderError> {
    if *filled - *start >= needed {
        return Ok(());
    }
    buffer.copy_within(*start..*filled, 0);
    *filled -= *start;
    *start = 0;
    let capacity = READ_CHUNK.max(needed);
    if buffer.len() < capacity {
        buffer.resize(capacity, 0);
    }
    let room = buffer.len() - *filled;
    let available = end - *next_read;
    let take = usize::try_from(available).map_or(room, |avail| avail.min(room));
    if take > 0 {
        read_exact_at(source, *next_read, &mut buffer[*filled..*filled + take])?;
        *next_read += take as u64;
        *filled += take;
    }
    if *filled < needed {
        return Err(ProviderError::Corrupt(
            "central directory entry runs past directory end".into(),
        ));
    }
    Ok(())
}

fn parse_central_entry(
    raw: &[u8],
    name_len: usize,
    extra_len: usize,
) -> Result<ZipEntry, ProviderError> {
    let flags = le16(raw, 8);
    let method = le16(raw, 10);
    let crc32 = le32(raw, 16);
    let mut compressed_size = u64::from(le32(raw, 20));
    let mut uncompressed_size = u64::from(le32(raw, 24));
    let mut disk = le16(raw, 34);
    let mut header_offset = u64::from(le32(raw, 42));

    let needs_extra = compressed_size == u64::from(u32::MAX)
        || uncompressed_size == u64::from(u32::MAX)
        || header_offset == u64::from(u32::MAX)
        || disk == u16::MAX;
    if needs_extra {
        let extra = &raw[CENTRAL_FIXED_LEN + name_len..CENTRAL_FIXED_LEN + name_len + extra_len];
        let mut cursor = find_zip64_extra(extra)?;
        if uncompressed_size == u64::from(u32::MAX) {
            uncompressed_size = take_u64(&mut cursor)?;
        }
        if compressed_size == u64::from(u32::MAX) {
            compressed_size = take_u64(&mut cursor)?;
        }
        if header_offset == u64::from(u32::MAX) {
            header_offset = take_u64(&mut cursor)?;
        }
        if disk == u16::MAX {
            disk = u16::try_from(take_u32(&mut cursor)?).unwrap_or(u16::MAX);
        }
    }
    if disk != 0 {
        return Err(ProviderError::Unsupported);
    }

    let raw_name = &raw[CENTRAL_FIXED_LEN..CENTRAL_FIXED_LEN + name_len];
    let is_dir = raw_name.ends_with(b"/") || raw_name.ends_with(b"\\");
    let path = if is_dir {
        None
    } else {
        std::str::from_utf8(raw_name)
            .ok()
            .and_then(normalize_zip_path)
    };

    Ok(ZipEntry {
        path,
        flags,
        method,
        crc32,
        compressed_size,
        uncompressed_size,
        header_offset,
    })
}

fn find_zip64_extra(mut extra: &[u8]) -> Result<&[u8], ProviderError> {
    while extra.len() >= 4 {
        let id = le16(extra, 0);
        let size = usize::from(le16(extra, 2));
        let Some(data) = extra[4..].get(..size) else {
            return Err(ProviderError::Corrupt(
                "ZIP extra field overruns its block".into(),
            ));
        };
        if id == ZIP64_EXTRA_ID {
            return Ok(data);
        }
        extra = &extra[4 + size..];
    }
    Err(ProviderError::Corrupt(
        "ZIP entry sentinel without ZIP64 extra field".into(),
    ))
}

fn take_u64(slice: &mut &[u8]) -> Result<u64, ProviderError> {
    if slice.len() < 8 {
        return Err(ProviderError::Corrupt("ZIP64 extra field too short".into()));
    }
    let val = le64(slice, 0);
    *slice = &slice[8..];
    Ok(val)
}

fn take_u32(slice: &mut &[u8]) -> Result<u32, ProviderError> {
    if slice.len() < 4 {
        return Err(ProviderError::Corrupt("ZIP64 extra field too short".into()));
    }
    let val = le32(slice, 0);
    *slice = &slice[4..];
    Ok(val)
}

/// Reads exactly `buf.len()` bytes starting at `offset`, chunking reads to
/// stay within [`MAX_READ_BYTES`].
pub fn read_exact_at(
    source: &dyn ByteSource,
    mut offset: u64,
    mut buf: &mut [u8],
) -> Result<(), ProviderError> {
    let max_chunk = MAX_READ_BYTES as usize;
    while !buf.is_empty() {
        let want = buf.len().min(max_chunk);
        let n = source.read_at(offset, &mut buf[..want])?;
        if n == 0 {
            return Err(ProviderError::Truncated);
        }
        offset = offset
            .checked_add(n as u64)
            .ok_or_else(|| ProviderError::Corrupt("read offset overflow".into()))?;
        buf = &mut buf[n..];
    }
    Ok(())
}

/// Bounded positional slice reader implementing [`std::io::Read`] for deflate.
struct WindowReader<'a> {
    source: &'a dyn ByteSource,
    offset: u64,
    remaining: u64,
}

impl<'a> WindowReader<'a> {
    const fn new(source: &'a dyn ByteSource, offset: u64, remaining: u64) -> Self {
        Self {
            source,
            offset,
            remaining,
        }
    }
}

impl Read for WindowReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.remaining == 0 || buf.is_empty() {
            return Ok(0);
        }
        let max_chunk = READ_CHUNK.min(MAX_READ_BYTES as usize);
        let want = usize::try_from(self.remaining)
            .map_or(buf.len(), |rem| rem.min(buf.len()))
            .min(max_chunk);
        let n = self
            .source
            .read_at(self.offset, &mut buf[..want])
            .map_err(io::Error::other)?;
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "truncated ZIP member stream",
            ));
        }
        self.offset += n as u64;
        self.remaining -= n as u64;
        Ok(n)
    }
}

fn map_deflate_io_error(err: io::Error) -> ProviderError {
    if let Some(read_err) = err
        .get_ref()
        .and_then(|inner| inner.downcast_ref::<ReadError>())
    {
        return read_err.clone().into();
    }
    if err.kind() == io::ErrorKind::UnexpectedEof {
        return ProviderError::Truncated;
    }
    ProviderError::Corrupt(format!("damaged deflate stream: {err}"))
}

fn le16(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([bytes[at], bytes[at + 1]])
}

fn le32(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

fn le64(bytes: &[u8], at: usize) -> u64 {
    let mut raw = [0u8; 8];
    raw.copy_from_slice(&bytes[at..at + 8]);
    u64::from_le_bytes(raw)
}
