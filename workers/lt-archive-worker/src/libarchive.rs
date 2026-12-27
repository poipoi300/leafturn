//! Narrow, read-only libarchive bindings for RAR, TAR, LHA, 7z and streamed ZIP.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr::NonNull;

use lt_format_api::{ByteSource, EntryKind, Limit, ProviderError, ReadError};

const BLOCK_BYTES: usize = 64 << 10;

#[repr(C)]
struct Archive {
    _private: [u8; 0],
}

#[repr(C)]
struct ArchiveEntry {
    _private: [u8; 0],
}

type Open = unsafe extern "C" fn(*mut Archive, *mut c_void) -> c_int;
type Read = unsafe extern "C" fn(*mut Archive, *mut c_void, *mut *const c_void) -> isize;
type Skip = unsafe extern "C" fn(*mut Archive, *mut c_void, i64) -> i64;
type Seek = unsafe extern "C" fn(*mut Archive, *mut c_void, i64, c_int) -> i64;

#[link(name = "archive")]
unsafe extern "C" {
    fn archive_read_new() -> *mut Archive;
    fn archive_read_free(archive: *mut Archive) -> c_int;
    fn archive_read_support_format_rar(archive: *mut Archive) -> c_int;
    fn archive_read_support_format_rar5(archive: *mut Archive) -> c_int;
    fn archive_read_support_format_tar(archive: *mut Archive) -> c_int;
    fn archive_read_support_format_lha(archive: *mut Archive) -> c_int;
    fn archive_read_support_format_7zip(archive: *mut Archive) -> c_int;
    fn archive_read_support_format_zip_streamable(archive: *mut Archive) -> c_int;
    fn archive_read_set_seek_callback(archive: *mut Archive, seek: Seek) -> c_int;
    fn archive_read_open2(
        archive: *mut Archive,
        input: *mut c_void,
        open: Option<Open>,
        read: Read,
        skip: Skip,
        close: Option<Open>,
    ) -> c_int;
    fn archive_read_next_header(archive: *mut Archive, entry: *mut *mut ArchiveEntry) -> c_int;
    fn archive_read_data_skip(archive: *mut Archive) -> c_int;
    fn archive_read_data(archive: *mut Archive, buf: *mut c_void, len: usize) -> isize;
    fn archive_errno(archive: *mut Archive) -> c_int;
    fn archive_error_string(archive: *mut Archive) -> *const c_char;
    fn archive_entry_filetype(entry: *mut ArchiveEntry) -> libc::mode_t;
    fn archive_entry_hardlink(entry: *mut ArchiveEntry) -> *const c_char;
    fn archive_entry_pathname_utf8(entry: *mut ArchiveEntry) -> *const c_char;
    fn archive_entry_pathname(entry: *mut ArchiveEntry) -> *const c_char;
    fn archive_entry_size_is_set(entry: *mut ArchiveEntry) -> c_int;
    fn archive_entry_size(entry: *mut ArchiveEntry) -> i64;
    fn archive_entry_is_encrypted(entry: *mut ArchiveEntry) -> c_int;
}

const OK: c_int = 0;
const EOF: c_int = 1;
/// The header was read, but something about it, such as converting the
/// name's character set, did not succeed.
const WARN: c_int = -20;

struct Input {
    source: Box<dyn ByteSource>,
    position: u64,
    buffer: Vec<u8>,
    error: Option<ReadError>,
}

unsafe extern "C" fn read(
    _: *mut Archive,
    input: *mut c_void,
    output: *mut *const c_void,
) -> isize {
    // SAFETY: Reader owns the Input, and libarchive calls all callbacks serially.
    let input = unsafe { &mut *input.cast::<Input>() };
    match input.source.read_at(input.position, &mut input.buffer) {
        Ok(count) => {
            input.position += count as u64;
            // SAFETY: libarchive supplies a valid out-pointer. The buffer lives
            // until the next read callback or until the archive is freed.
            unsafe { *output = input.buffer.as_ptr().cast() };
            isize::try_from(count).expect("count fits in one block")
        }
        Err(error) => {
            input.error = Some(error);
            -1
        }
    }
}

unsafe extern "C" fn skip(_: *mut Archive, input: *mut c_void, request: i64) -> i64 {
    // SAFETY: same lifetime and exclusivity as the read callback.
    let input = unsafe { &mut *input.cast::<Input>() };
    let Some(len) = input.source.len() else {
        return 0;
    };
    let available = len.saturating_sub(input.position);
    let moved = u64::try_from(request).unwrap_or(0).min(available);
    input.position += moved;
    i64::try_from(moved).expect("movement is at most the requested i64")
}

unsafe extern "C" fn seek(_: *mut Archive, input: *mut c_void, offset: i64, whence: c_int) -> i64 {
    // SAFETY: same lifetime and exclusivity as the read callback.
    let input = unsafe { &mut *input.cast::<Input>() };
    let base = match whence {
        libc::SEEK_SET => Some(0),
        libc::SEEK_CUR => Some(input.position),
        libc::SEEK_END => input.source.len(),
        _ => None,
    };
    let Some(position) = base
        .and_then(|base| base.checked_add_signed(offset))
        .and_then(|position| i64::try_from(position).ok())
    else {
        return -1;
    };
    input.position = u64::try_from(position).expect("position came from u64");
    position
}

/// Sorts libarchive's 7z failures, which carry only a message, into the
/// worker's typed errors.
fn sevenzip_error(message: String) -> ProviderError {
    if message.starts_with("Crypto codec not supported") || message.contains(" is encrypted") {
        ProviderError::PasswordRequired
    } else if message.starts_with("Truncated 7") {
        ProviderError::Truncated
    } else if message.starts_with("No memory")
        || message.starts_with("Can't allocate")
        || message.starts_with("Couldn't allocate")
    {
        ProviderError::LimitExceeded(Limit::Memory)
    } else if message.starts_with("Unknown codec ID")
        || message.starts_with("Unexpected codec ID")
        || message.starts_with("Unsupported")
        || message.contains("codec is unsupported")
        || message.contains("not supported")
    {
        ProviderError::Unsupported
    } else {
        ProviderError::Corrupt(message)
    }
}

/// Which libarchive readers a [`Reader`] enables.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Format {
    /// RAR4 and RAR5.
    Rar,
    /// Uncompressed TAR, including POSIX and GNU variants.
    Tar,
    /// LHA/LZH.
    Lha,
    /// 7z, for members whose coder chains the native decoder rejects.
    SevenZip,
    /// ZIP read from its local headers in sequence, without the central directory.
    ZipStream,
}

pub(crate) struct Header {
    pub kind: Option<EntryKind>,
    pub name: Vec<u8>,
    /// Whether `name` is UTF-8; otherwise it is the bytes as stored.
    pub utf8: bool,
    pub size: Option<u64>,
    pub encrypted: bool,
}

/// Owns both pointers. Input is kept at a stable address without a live Box
/// borrow while C accesses it. The handle is freed first.
pub(crate) struct Reader {
    input: NonNull<Input>,
    archive: Option<NonNull<Archive>>,
    format: Format,
}

// SAFETY: the handle, callback allocation and buffer are uniquely owned.
// No callback runs outside a synchronous libarchive call through &mut self.
unsafe impl Send for Reader {}

impl Reader {
    pub fn new(source: Box<dyn ByteSource>, format: Format) -> Self {
        let input = Box::new(Input {
            source,
            position: 0,
            buffer: vec![0; BLOCK_BYTES],
            error: None,
        });
        Self {
            input: NonNull::from(Box::leak(input)),
            archive: None,
            format,
        }
    }

    pub fn restart(&mut self) -> Result<(), ProviderError> {
        self.close();
        // SAFETY: the old handle is gone, and we own the input.
        let input = unsafe { self.input.as_mut() };
        input.position = 0;
        input.error = None;
        // SAFETY: libarchive allocates a fresh handle.
        let archive = NonNull::new(unsafe { archive_read_new() })
            .ok_or(ProviderError::LimitExceeded(Limit::Memory))?;
        self.archive = Some(archive);
        let raw = archive.as_ptr();
        // SAFETY: raw is live. The callback input lives until close(), and
        // libarchive owns no other alias to the allocation.
        unsafe {
            match self.format {
                Format::Rar => {
                    self.check(archive_read_support_format_rar(raw))?;
                    self.check(archive_read_support_format_rar5(raw))?;
                }
                Format::Tar => self.check(archive_read_support_format_tar(raw))?,
                Format::Lha => self.check(archive_read_support_format_lha(raw))?,
                Format::SevenZip => self.check(archive_read_support_format_7zip(raw))?,
                Format::ZipStream => self.check(archive_read_support_format_zip_streamable(raw))?,
            }
            self.check(archive_read_set_seek_callback(raw, seek))?;
            self.check(archive_read_open2(
                raw,
                self.input.as_ptr().cast(),
                None,
                read,
                skip,
                None,
            ))?;
        }
        Ok(())
    }

    pub fn next(&mut self) -> Result<Option<Header>, ProviderError> {
        let mut raw = std::ptr::null_mut();
        // SAFETY: the handle is open, and raw is a writable out-pointer.
        let status = unsafe { archive_read_next_header(self.raw(), &raw mut raw) };
        if status == EOF {
            return Ok(None);
        }
        // A streamed ZIP can warn when a legacy name has no UTF-8 form.
        // Keep those names as stored.
        if !(status == WARN && self.format == Format::ZipStream) {
            self.check(status)?;
        }
        let entry = NonNull::new(raw)
            .ok_or_else(|| ProviderError::Corrupt("missing archive header".into()))?;
        let raw = entry.as_ptr();
        // SAFETY: next_header owns the entry and keeps it alive until another
        // archive operation. Copy the name before returning.
        unsafe {
            let kind = if self.format == Format::Tar && !archive_entry_hardlink(raw).is_null() {
                None
            } else {
                match archive_entry_filetype(raw) {
                    libc::S_IFREG => Some(EntryKind::File),
                    libc::S_IFDIR => Some(EntryKind::Directory),
                    _ => None,
                }
            };
            // Preserve stored names when libarchive offers no UTF-8 form
            // for ZIP, TAR or LHA and let the host decode them.
            let utf8_name = NonNull::new(archive_entry_pathname_utf8(raw).cast_mut());
            let stored_name = || {
                (self.format != Format::Rar)
                    .then(|| NonNull::new(archive_entry_pathname(raw).cast_mut()))
                    .flatten()
            };
            let (name, utf8) = match (kind, utf8_name) {
                (None, _) => (&[][..], true),
                (Some(_), Some(name)) => (CStr::from_ptr(name.as_ptr()).to_bytes(), true),
                (Some(_), None) => {
                    let name = stored_name()
                        .ok_or_else(|| ProviderError::Corrupt("entry has no name".into()))?;
                    (CStr::from_ptr(name.as_ptr()).to_bytes(), false)
                }
            };
            if name.len() > u16::MAX as usize {
                return Err(ProviderError::LimitExceeded(Limit::Memory));
            }
            let size = (archive_entry_size_is_set(raw) != 0)
                .then(|| u64::try_from(archive_entry_size(raw)).ok())
                .flatten();
            Ok(Some(Header {
                kind,
                name: name.to_vec(),
                utf8,
                size,
                encrypted: archive_entry_is_encrypted(raw) != 0,
            }))
        }
    }

    pub fn skip(&mut self) -> Result<(), ProviderError> {
        // SAFETY: the handle is open and points at an entry.
        let status = unsafe { archive_read_data_skip(self.raw()) };
        self.check(status)
    }

    pub fn member(
        &mut self,
        max_bytes: u32,
        poll: &mut dyn FnMut() -> Result<(), ProviderError>,
    ) -> Result<Vec<u8>, ProviderError> {
        let mut buffer = vec![0; BLOCK_BYTES];
        let mut out = Vec::new();
        loop {
            poll()?;
            let remaining = max_bytes as usize - out.len();
            // Ask for one byte beyond the budget to distinguish EOF from overflow.
            let request = buffer.len().min(remaining.saturating_add(1));
            // SAFETY: the handle is live and the buffer has request writable bytes.
            let read =
                unsafe { archive_read_data(self.raw(), buffer.as_mut_ptr().cast(), request) };
            let count = usize::try_from(read).map_err(|_| self.error())?;
            if count > remaining {
                return Err(ProviderError::LimitExceeded(Limit::OutputBytes));
            }
            if count == 0 {
                return Ok(out);
            }
            out.extend_from_slice(&buffer[..count]);
        }
    }

    /// Reads exactly the next `bytes` of the entry, handing each chunk to
    /// `sink`. No chunk crosses a multiple of `boundary` counted from
    /// `position`, which advances as bytes arrive, so a failure after some
    /// data never discards bytes that were already copied: the caller knows
    /// exactly where the stream stopped. An entry that ends early is truncated.
    pub fn read_exact_with(
        &mut self,
        bytes: u64,
        position: &mut u64,
        boundary: u64,
        mut sink: impl FnMut(&[u8]) -> Result<(), ProviderError>,
    ) -> Result<(), ProviderError> {
        let mut buffer = vec![0; BLOCK_BYTES];
        let mut remaining = bytes;
        while remaining != 0 {
            let request = remaining
                .min(boundary - *position % boundary)
                .min(buffer.len() as u64);
            // SAFETY: the handle is live and the buffer has request writable bytes.
            let read = unsafe {
                archive_read_data(
                    self.raw(),
                    buffer.as_mut_ptr().cast(),
                    usize::try_from(request).expect("a chunk fits the buffer"),
                )
            };
            let count = usize::try_from(read).map_err(|_| self.error())?;
            if count == 0 {
                return Err(ProviderError::Truncated);
            }
            remaining -= count as u64;
            *position += count as u64;
            sink(&buffer[..count])?;
        }
        Ok(())
    }

    fn raw(&self) -> *mut Archive {
        self.archive.expect("reader started").as_ptr()
    }

    fn check(&mut self, status: c_int) -> Result<(), ProviderError> {
        if status == OK {
            Ok(())
        } else {
            Err(self.error())
        }
    }

    fn error(&mut self) -> ProviderError {
        // SAFETY: the call finished so no callback currently borrows the input.
        if let Some(error) = unsafe { self.input.as_mut() }.error.take() {
            return error.into();
        }
        // SAFETY: the reader owns a live archive handle.
        if unsafe { archive_errno(self.raw()) } == libc::ENOMEM {
            return ProviderError::LimitExceeded(Limit::Memory);
        }
        // SAFETY: the error is either null or a NUL-terminated string owned
        // by the open archive. Copy it before the handle is used again.
        let detail = unsafe { archive_error_string(self.raw()) };
        let message = NonNull::new(detail.cast_mut()).map_or_else(
            || "libarchive rejected the archive stream".into(),
            |detail| {
                unsafe { CStr::from_ptr(detail.as_ptr()) }
                    .to_string_lossy()
                    .into_owned()
            },
        );
        match self.format {
            // libarchive reports unavailable LHA codecs as a file-format warning.
            Format::Lha if message.starts_with("Unsupported lzh compression method -") => {
                ProviderError::Unsupported
            }
            Format::SevenZip => sevenzip_error(message),
            _ => ProviderError::Corrupt(message),
        }
    }

    fn close(&mut self) {
        if let Some(archive) = self.archive.take() {
            // SAFETY: this is the unique owner and the callback input is live.
            unsafe { archive_read_free(archive.as_ptr()) };
        }
    }
}

impl Drop for Reader {
    fn drop(&mut self) {
        self.close();
        // SAFETY: reclaim the unique allocation after C can no longer access it.
        drop(unsafe { Box::from_raw(self.input.as_ptr()) });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lt_format_host::source::MemorySource;

    #[test]
    fn input_seek_and_skip_preserve_positions_and_respect_the_end() {
        let mut input = Input {
            source: Box::new(MemorySource(b"abcdefgh".as_slice().into())),
            position: 0,
            buffer: vec![0; BLOCK_BYTES],
            error: None,
        };
        let data = std::ptr::from_mut(&mut input).cast();
        let archive = std::ptr::null_mut();
        // SAFETY: all calls borrow the live, exclusive Input through data.
        // These callbacks do not use the archive argument.
        unsafe {
            assert_eq!(skip(archive, data, 2), 2);
            assert_eq!(seek(archive, data, 0, libc::SEEK_CUR), 2);
            assert_eq!(seek(archive, data, -1, libc::SEEK_END), 7);
            assert_eq!(skip(archive, data, 20), 1);
            assert_eq!(skip(archive, data, -1), 0);
            assert_eq!(seek(archive, data, -9, libc::SEEK_CUR), -1);
            assert_eq!(seek(archive, data, 0, -1), -1);
            assert_eq!(seek(archive, data, 1, libc::SEEK_SET), 1);
        }
    }

    #[test]
    fn sevenzip_messages_map_to_typed_errors() {
        for (message, expected) in [
            (
                "The file content is encrypted, but currently not supported",
                ProviderError::PasswordRequired,
            ),
            (
                "Crypto codec not supported yet (ID: 0x6F10701)",
                ProviderError::PasswordRequired,
            ),
            ("Truncated 7-Zip file body", ProviderError::Truncated),
            (
                "No memory for 7-Zip decompression",
                ProviderError::LimitExceeded(Limit::Memory),
            ),
            (
                "Can't allocate 7zip data",
                ProviderError::LimitExceeded(Limit::Memory),
            ),
            (
                "Couldn't allocate memory",
                ProviderError::LimitExceeded(Limit::Memory),
            ),
            ("Unknown codec ID: 40109", ProviderError::Unsupported),
            ("Unexpected codec ID: 3", ProviderError::Unsupported),
            (
                "Unsupported filter 3030103 for 40108",
                ProviderError::Unsupported,
            ),
            ("LZMA codec is unsupported", ProviderError::Unsupported),
            ("DEFLATE codec is unsupported", ProviderError::Unsupported),
            (
                "The folder is encoded with many filters, but currently not supported",
                ProviderError::Unsupported,
            ),
            (
                "The file content is compressed twice with chained compressors (Deflate and BZip2), which is not supported",
                ProviderError::Unsupported,
            ),
            (
                "Unsupported form of BCJ2 streams",
                ProviderError::Unsupported,
            ),
            (
                "7-Zip bad CRC: 0x1 should be 0x2",
                ProviderError::Corrupt("7-Zip bad CRC: 0x1 should be 0x2".into()),
            ),
        ] {
            assert_eq!(sevenzip_error(message.into()), expected, "{message}");
        }
    }

    #[test]
    fn extraction_counts_real_output_bytes_even_without_a_reported_size() {
        let sample = include_bytes!("../../../fixtures/kill-test/sample.cbr");
        let mut reader = Reader::new(
            Box::new(MemorySource(sample.as_slice().into())),
            Format::Rar,
        );
        reader.restart().unwrap();
        let _header = reader.next().unwrap().unwrap();
        assert_eq!(
            reader.member(1, &mut || Ok(())),
            Err(ProviderError::LimitExceeded(Limit::OutputBytes))
        );
    }
}
