use crate::error::ZipError;
use lt_source::{ByteSource, read_exact_at};

const EOCD_SIGNATURE: [u8; 4] = *b"PK\x05\x06";
const EOCD_LEN: usize = 22;
const MAX_COMMENT: usize = 0xFFFF;
const ZIP64_LOCATOR_SIGNATURE: [u8; 4] = *b"PK\x06\x07";
const ZIP64_LOCATOR_LEN: usize = 20;
const ZIP64_RECORD_SIGNATURE: [u8; 4] = *b"PK\x06\x06";
const ZIP64_RECORD_LEN: usize = 56;

/// Largest tail span [`locate_directory`] reads when searching for the end record.
pub(crate) const EOCD_WINDOW_LEN: u64 = (EOCD_LEN + MAX_COMMENT) as u64;

/// The smallest a central-directory entry can be.
pub(crate) const MIN_ENTRY_LEN: usize = 46;

/// Where the central directory lies and how many entries it claims.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DirectoryLocation {
    /// Entries the end record announces; each takes at least 46 bytes of directory.
    pub entry_count: u64,
    /// Offset of the first directory entry.
    pub offset: u64,
    /// Bytes of directory.
    pub size: u64,
    /// Whether the ZIP64 end records supplied the values.
    pub zip64: bool,
}

/// What to call a source with no end record: a truncated archive if it begins
/// the way every ZIP does, otherwise something that is not a ZIP.
fn missing_end_record<S: ByteSource + ?Sized>(source: &S, len: u64) -> ZipError {
    let mut start = [0_u8; 4];
    if len < start.len() as u64 {
        return ZipError::NotZip;
    }
    match read_exact_at(source, 0, &mut start) {
        Ok(()) if start == *b"PK\x03\x04" => ZipError::Truncated(
            "end of central directory is missing from a file that starts like a ZIP",
        ),
        Ok(()) => ZipError::NotZip,
        Err(error) => ZipError::from_io(error, "start of archive"),
    }
}

pub(crate) fn le16(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([bytes[at], bytes[at + 1]])
}

pub(crate) fn le32(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

pub(crate) fn le64(bytes: &[u8], at: usize) -> u64 {
    let mut raw = [0_u8; 8];
    raw.copy_from_slice(&bytes[at..at + 8]);
    u64::from_le_bytes(raw)
}

/// Finds and validates the central directory using bounded reads from the end of `source`.
///
/// # Errors
///
/// [`ZipError::NotZip`] without an end record, or [`ZipError::Truncated`] when
/// the source starts with a local file header but has none,
/// [`ZipError::Unsupported`] for
/// multi-disk archives, [`ZipError::Corrupt`] when the records contradict each
/// other or the source length, and [`ZipError::Truncated`] when a ZIP64 record
/// is cut short.
pub fn locate_directory<S: ByteSource + ?Sized>(source: &S) -> Result<DirectoryLocation, ZipError> {
    let Some(len) = source.len() else {
        return Err(ZipError::Unsupported(
            "ZIP needs a source of known length".into(),
        ));
    };
    if len < EOCD_LEN as u64 {
        return Err(missing_end_record(source, len));
    }
    let window_len = len.min((EOCD_LEN + MAX_COMMENT) as u64);
    let window_start = len - window_len;
    let mut window = vec![0_u8; usize::try_from(window_len).expect("window is at most 64 KiB")];
    read_exact_at(source, window_start, &mut window)
        .map_err(|error| ZipError::from_io(error, "end of archive"))?;

    // The last signature whose comment fits in the file wins, as in .NET's
    // ZipArchive (NeeView) and the Rust `zip` crate. A comment that embeds a
    // plausible end record is ambiguous for every reader.
    let found = (0..=window.len() - EOCD_LEN).rev().find(|&at| {
        window[at..at + 4] == EOCD_SIGNATURE
            && at + EOCD_LEN + usize::from(le16(&window, at + 20)) <= window.len()
    });
    let Some(at) = found else {
        return Err(missing_end_record(source, len));
    };
    let record_start = window_start + at as u64;

    let this_disk = le16(&window, at + 4);
    let directory_disk = le16(&window, at + 6);
    let count = le16(&window, at + 10);
    let size = le32(&window, at + 12);
    let offset = le32(&window, at + 16);
    let needs_zip64 =
        count == u16::MAX || size == u32::MAX || offset == u32::MAX || this_disk == u16::MAX;

    if needs_zip64 && let Some(location) = read_zip64(source, record_start)? {
        return validate(location.location, location.record_start);
    }
    if this_disk != 0 || directory_disk != 0 {
        return Err(ZipError::Unsupported("multi-disk archive".into()));
    }
    if size == u32::MAX || offset == u32::MAX {
        return Err(ZipError::Corrupt(
            "directory fields are 0xFFFFFFFF without ZIP64 end records",
        ));
    }
    validate(
        DirectoryLocation {
            entry_count: u64::from(count),
            offset: u64::from(offset),
            size: u64::from(size),
            zip64: false,
        },
        record_start,
    )
}

/// A directory location together with where its end records begin.
struct Located {
    location: DirectoryLocation,
    record_start: u64,
}

fn validate(
    location: DirectoryLocation,
    records_start: u64,
) -> Result<DirectoryLocation, ZipError> {
    let Some(end) = location.offset.checked_add(location.size) else {
        return Err(ZipError::Corrupt("directory span overflows"));
    };
    if end > records_start {
        return Err(ZipError::Corrupt(
            "directory extends into or past the end records",
        ));
    }
    if location.entry_count > location.size / MIN_ENTRY_LEN as u64 {
        return Err(ZipError::Corrupt(
            "entry count cannot fit in the directory size",
        ));
    }
    Ok(location)
}

/// Reads the ZIP64 locator and record that precede the end record at `eocd_start`.
fn read_zip64<S: ByteSource + ?Sized>(
    source: &S,
    eocd_start: u64,
) -> Result<Option<Located>, ZipError> {
    let Some(locator_start) = eocd_start.checked_sub(ZIP64_LOCATOR_LEN as u64) else {
        return Ok(None);
    };
    let mut locator = [0_u8; ZIP64_LOCATOR_LEN];
    read_exact_at(source, locator_start, &mut locator)
        .map_err(|error| ZipError::from_io(error, "ZIP64 locator"))?;
    if locator[..4] != ZIP64_LOCATOR_SIGNATURE {
        return Ok(None);
    }
    if le32(&locator, 4) != 0 || le32(&locator, 16) > 1 {
        return Err(ZipError::Unsupported("multi-disk archive".into()));
    }
    let record_start = le64(&locator, 8);
    if record_start
        .checked_add(ZIP64_RECORD_LEN as u64)
        .is_none_or(|end| end > locator_start)
    {
        return Err(ZipError::Corrupt("ZIP64 record lies outside the archive"));
    }
    let mut record = [0_u8; ZIP64_RECORD_LEN];
    read_exact_at(source, record_start, &mut record)
        .map_err(|error| ZipError::from_io(error, "ZIP64 end record"))?;
    if record[..4] != ZIP64_RECORD_SIGNATURE {
        return Err(ZipError::Corrupt("ZIP64 end record signature missing"));
    }
    if le32(&record, 16) != 0 || le32(&record, 20) != 0 {
        return Err(ZipError::Unsupported("multi-disk archive".into()));
    }
    let on_disk = le64(&record, 24);
    let total = le64(&record, 32);
    if on_disk != total {
        return Err(ZipError::Corrupt(
            "ZIP64 end record disagrees about the entry count",
        ));
    }
    Ok(Some(Located {
        location: DirectoryLocation {
            entry_count: total,
            size: le64(&record, 40),
            offset: le64(&record, 48),
            zip64: true,
        },
        record_start,
    }))
}
