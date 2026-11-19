//! The system libarchive, reader only, fed through seek-capable callbacks.
//!
//! No maintained binding was usable: `libarchive3-sys` (2018) declares the
//! callback setters with the wrong types, and `libarchive2` can supply only a
//! `Read` callback, which would force a 7z reader to read the whole file to
//! reach its end header. The functions below are the reader subset of
//! `archive.h` 3.x, declared as the header declares them.

use super::{Backend, BackendError, CHUNK, EntryRow, OpenInfo, Opened, Sink};
use lt_source::{ByteSource, is_cancelled};
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::io;
use std::ptr;
use std::sync::Arc;

#[repr(C)]
struct Archive {
    _private: [u8; 0],
}

#[repr(C)]
struct ArchiveEntry {
    _private: [u8; 0],
}

type ReadCallback = unsafe extern "C" fn(*mut Archive, *mut c_void, *mut *const c_void) -> isize;
type SkipCallback = unsafe extern "C" fn(*mut Archive, *mut c_void, i64) -> i64;
type SeekCallback = unsafe extern "C" fn(*mut Archive, *mut c_void, i64, c_int) -> i64;

const ARCHIVE_OK: c_int = 0;
const ARCHIVE_EOF: c_int = 1;
const ARCHIVE_WARN: c_int = -20;
const S_IFMT: u32 = 0o170_000;
const S_IFDIR: u32 = 0o040_000;

#[link(name = "archive")]
unsafe extern "C" {
    fn archive_read_new() -> *mut Archive;
    fn archive_read_free(archive: *mut Archive) -> c_int;
    fn archive_read_support_format_all(archive: *mut Archive) -> c_int;
    fn archive_read_set_options(archive: *mut Archive, options: *const c_char) -> c_int;
    fn archive_read_set_read_callback(archive: *mut Archive, callback: ReadCallback) -> c_int;
    fn archive_read_set_seek_callback(archive: *mut Archive, callback: SeekCallback) -> c_int;
    fn archive_read_set_skip_callback(archive: *mut Archive, callback: SkipCallback) -> c_int;
    fn archive_read_set_callback_data(archive: *mut Archive, data: *mut c_void) -> c_int;
    fn archive_read_open1(archive: *mut Archive) -> c_int;
    fn archive_read_next_header(archive: *mut Archive, entry: *mut *mut ArchiveEntry) -> c_int;
    fn archive_read_data(archive: *mut Archive, buffer: *mut c_void, length: usize) -> isize;
    fn archive_read_data_skip(archive: *mut Archive) -> c_int;
    fn archive_error_string(archive: *mut Archive) -> *const c_char;
    fn archive_format_name(archive: *mut Archive) -> *const c_char;
    fn archive_entry_pathname(entry: *mut ArchiveEntry) -> *const c_char;
    fn archive_entry_pathname_utf8(entry: *mut ArchiveEntry) -> *const c_char;
    fn archive_entry_size(entry: *mut ArchiveEntry) -> i64;
    fn archive_entry_filetype(entry: *mut ArchiveEntry) -> u32;
    fn archive_version_details() -> *const c_char;
}

unsafe extern "C" {
    fn setlocale(category: c_int, locale: *const c_char) -> *mut c_char;
}

/// `LC_CTYPE` on glibc.
const LC_CTYPE: c_int = 0;

/// libarchive converts header names through the process locale, which a Rust
/// program leaves as `C` (ASCII): without this, any non-ASCII name that needs
/// conversion comes back as NULL. A worker process calls it once at start.
///
/// Returns whether a UTF-8 locale was installed.
pub fn use_utf8_locale() -> bool {
    static ONCE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ONCE.get_or_init(|| {
        ["C.UTF-8", "en_US.UTF-8", "C.utf8"].iter().any(|name| {
            let Ok(name) = CString::new(*name) else {
                return false;
            };
            // SAFETY: `name` is NUL-terminated and setlocale copies it. Called
            // once, before the archive is opened, as libarchive requires.
            !unsafe { setlocale(LC_CTYPE, name.as_ptr()) }.is_null()
        })
    })
}

/// The libarchive version string, for the report.
pub fn version() -> String {
    // SAFETY: returns a NUL-terminated static string.
    unsafe { CStr::from_ptr(archive_version_details()) }
        .to_string_lossy()
        .into_owned()
}

/// What libarchive's read callbacks see.
struct Client {
    source: Arc<dyn ByteSource>,
    position: u64,
    buffer: Vec<u8>,
    failure: Option<io::Error>,
}

unsafe extern "C" fn read_callback(
    _archive: *mut Archive,
    data: *mut c_void,
    out: *mut *const c_void,
) -> isize {
    // SAFETY: `data` is the `Client` registered by `Reader::open`, alive until
    // the archive is freed, and libarchive calls its callbacks serially.
    let client = unsafe { &mut *data.cast::<Client>() };
    match client.source.read_at(client.position, &mut client.buffer) {
        Ok(count) => {
            client.position += count as u64;
            // SAFETY: `out` is a valid out-pointer supplied by libarchive.
            unsafe { *out = client.buffer.as_ptr().cast() };
            isize::try_from(count).unwrap_or(-1)
        }
        Err(error) => {
            client.failure = Some(error);
            -1
        }
    }
}

unsafe extern "C" fn skip_callback(_archive: *mut Archive, data: *mut c_void, request: i64) -> i64 {
    // SAFETY: as in `read_callback`.
    let client = unsafe { &mut *data.cast::<Client>() };
    let length = client.source.len().unwrap_or(u64::MAX);
    let target = client.position.saturating_add_signed(request).min(length);
    let moved = i64::try_from(target - client.position).unwrap_or(0);
    client.position = target;
    moved
}

unsafe extern "C" fn seek_callback(
    _archive: *mut Archive,
    data: *mut c_void,
    offset: i64,
    whence: c_int,
) -> i64 {
    // SAFETY: as in `read_callback`.
    let client = unsafe { &mut *data.cast::<Client>() };
    let base = match whence {
        0 => Some(0),
        1 => Some(client.position),
        2 => client.source.len(),
        _ => None,
    };
    match base.and_then(|base| base.checked_add_signed(offset)) {
        Some(target) => {
            client.position = target;
            i64::try_from(target).unwrap_or(-1)
        }
        None => -1,
    }
}

/// One libarchive read handle and the client state its callbacks use.
struct Reader {
    raw: *mut Archive,
    client: Box<Client>,
}

// SAFETY: a `Reader` is only used by one thread at a time; libarchive handles
// are not tied to the creating thread.
unsafe impl Send for Reader {}

impl Reader {
    fn open(
        source: &Arc<dyn ByteSource>,
        charset: Option<&str>,
        block: usize,
    ) -> Result<Self, BackendError> {
        use_utf8_locale();
        // SAFETY: plain constructor.
        let raw = unsafe { archive_read_new() };
        if raw.is_null() {
            return Err(BackendError::Other("archive_read_new failed".into()));
        }
        let mut client = Box::new(Client {
            source: Arc::clone(source),
            position: 0,
            buffer: vec![0; block],
            failure: None,
        });
        let mut reader = Self {
            raw,
            client: Box::new(Client {
                source: Arc::clone(source),
                position: 0,
                buffer: Vec::new(),
                failure: None,
            }),
        };
        std::mem::swap(&mut reader.client, &mut client);
        let data: *mut Client = &mut *reader.client;
        // SAFETY: `raw` is a live handle; `data` outlives it because `Reader`
        // frees the archive before dropping the client.
        let status = unsafe {
            archive_read_support_format_all(raw);
            archive_read_set_read_callback(raw, read_callback);
            archive_read_set_seek_callback(raw, seek_callback);
            archive_read_set_skip_callback(raw, skip_callback);
            archive_read_set_callback_data(raw, data.cast());
            if let Some(charset) = charset {
                let options = CString::new(format!("hdrcharset={charset}"))
                    .map_err(|error| BackendError::Other(error.to_string()))?;
                archive_read_set_options(raw, options.as_ptr());
            }
            archive_read_open1(raw)
        };
        if status != ARCHIVE_OK {
            return Err(reader.error());
        }
        Ok(reader)
    }

    fn error(&mut self) -> BackendError {
        if self.client.failure.as_ref().is_some_and(is_cancelled) {
            return BackendError::Cancelled;
        }
        // SAFETY: `raw` is live; the returned string is owned by libarchive.
        let text = unsafe {
            let message = archive_error_string(self.raw);
            if message.is_null() {
                String::from("no message")
            } else {
                CStr::from_ptr(message).to_string_lossy().into_owned()
            }
        };
        let lower = text.to_lowercase();
        if lower.contains("passphrase") || lower.contains("encrypted") {
            BackendError::Unsupported(format!("password required: {text}"))
        } else if lower.contains("unsupported")
            || lower.contains("unknown")
            || lower.contains("not supported")
        {
            BackendError::Unsupported(text)
        } else if self.client.failure.is_some() {
            BackendError::Other(format!("{text} (source: {:?})", self.client.failure))
        } else {
            BackendError::Corrupt(text)
        }
    }

    /// The next header, or `None` at the end of the archive.
    fn next(&mut self) -> Result<Option<*mut ArchiveEntry>, BackendError> {
        let mut entry = ptr::null_mut();
        // SAFETY: `raw` is live and `entry` is a valid out-pointer.
        let status = unsafe { archive_read_next_header(self.raw, &mut entry) };
        match status {
            ARCHIVE_EOF => Ok(None),
            ARCHIVE_OK | ARCHIVE_WARN => Ok(Some(entry)),
            _ => Err(self.error()),
        }
    }

    fn format(&mut self) -> String {
        // SAFETY: `raw` is live; the string is owned by libarchive.
        unsafe {
            let name = archive_format_name(self.raw);
            if name.is_null() {
                String::new()
            } else {
                CStr::from_ptr(name).to_string_lossy().into_owned()
            }
        }
    }

    fn read(&mut self, buffer: &mut [u8]) -> Result<usize, BackendError> {
        // SAFETY: `buffer` is valid for `buffer.len()` bytes.
        let count =
            unsafe { archive_read_data(self.raw, buffer.as_mut_ptr().cast(), buffer.len()) };
        usize::try_from(count).map_err(|_| self.error())
    }

    fn skip(&mut self) -> Result<(), BackendError> {
        // SAFETY: `raw` is live.
        match unsafe { archive_read_data_skip(self.raw) } {
            ARCHIVE_OK | ARCHIVE_EOF => Ok(()),
            _ => Err(self.error()),
        }
    }
}

impl Drop for Reader {
    fn drop(&mut self) {
        // SAFETY: `raw` is live and freed exactly once, before `client`.
        unsafe { archive_read_free(self.raw) };
    }
}

fn entry_row(entry: *mut ArchiveEntry, ordinal: u32) -> EntryRow {
    // SAFETY: `entry` came from `archive_read_next_header` and stays valid until the next call.
    unsafe {
        let utf8 = archive_entry_pathname_utf8(entry);
        let raw = if utf8.is_null() {
            archive_entry_pathname(entry)
        } else {
            utf8
        };
        let name = if raw.is_null() {
            Vec::new()
        } else {
            CStr::from_ptr(raw).to_bytes().to_vec()
        };
        EntryRow {
            ordinal,
            name,
            size: u64::try_from(archive_entry_size(entry)).unwrap_or(0),
            is_dir: archive_entry_filetype(entry) & S_IFMT == S_IFDIR,
        }
    }
}

/// Reads any format libarchive knows through its callbacks.
#[derive(Clone, Copy, Debug)]
pub struct Libarchive {
    /// Header character set for names without a UTF-8 declaration, for example `CP932`.
    pub header_charset: Option<&'static str>,
    /// Bytes requested from the source per read callback.
    pub read_block: usize,
    /// Skip unrequested members with `archive_read_data_skip` instead of
    /// decoding and discarding them in chunks. Skipping lets libarchive jump
    /// over whole 7z blocks, but a skip cannot report progress or be cancelled
    /// except through the source.
    pub skip_unwanted: bool,
}

impl Backend for Libarchive {
    fn id(&self) -> &'static str {
        "libarchive"
    }

    fn open(&self, source: Arc<dyn ByteSource>) -> Result<Box<dyn Opened>, BackendError> {
        let mut reader = Reader::open(&source, self.header_charset, self.read_block)?;
        let mut rows = Vec::new();
        while let Some(entry) = reader.next()? {
            let ordinal = u32::try_from(rows.len())
                .map_err(|_| BackendError::Limit("too many entries".into()))?;
            rows.push(entry_row(entry, ordinal));
        }
        let format = reader.format();
        Ok(Box::new(OpenedLibarchive {
            settings: *self,
            source,
            rows,
            format,
        }))
    }
}

struct OpenedLibarchive {
    settings: Libarchive,
    source: Arc<dyn ByteSource>,
    rows: Vec<EntryRow>,
    format: String,
}

impl Opened for OpenedLibarchive {
    fn len(&self) -> usize {
        self.rows.len()
    }

    fn entry(&mut self, ordinal: u32) -> Option<EntryRow> {
        self.rows.get(ordinal as usize).cloned()
    }

    fn info(&self) -> OpenInfo {
        OpenInfo {
            format: self.format.clone(),
            solid: false,
            blocks: 0,
            resident_hint: None,
        }
    }

    fn extract(&mut self, wanted: &[u32], sink: &mut dyn Sink) -> Result<(), BackendError> {
        let Some(&last) = wanted.last() else {
            return Ok(());
        };
        let skip_cheaply = self.format.starts_with("ZIP") || self.settings.skip_unwanted;
        let mut reader = Reader::open(
            &self.source,
            self.settings.header_charset,
            self.settings.read_block,
        )?;
        let mut buffer = vec![0_u8; CHUNK];
        let mut ordinal = 0_u32;
        while reader.next()?.is_some() {
            let wanted_here = wanted.binary_search(&ordinal).is_ok();
            if wanted_here || !skip_cheaply {
                loop {
                    if sink.cancelled() {
                        return Err(BackendError::Cancelled);
                    }
                    let count = reader.read(&mut buffer)?;
                    if count == 0 {
                        break;
                    }
                    if wanted_here {
                        sink.data(ordinal, &buffer[..count]);
                    } else {
                        sink.discarded(ordinal, count as u64);
                    }
                }
            } else {
                reader.skip()?;
            }
            if ordinal == last {
                return Ok(());
            }
            ordinal += 1;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::testing::Collect;
    use super::*;
    use crate::fixtures::content::member_bytes;
    use crate::fixtures::manifest::testing::ScratchDir;
    use crate::fixtures::sevenz::{Blocks, SolidParams, build_in_process, member_name};
    use lt_provider_zip::builder::{MemberSpec, Zip64, ZipBuilder};
    use lt_source::FileSource;
    use std::io::Cursor;

    fn backend() -> Libarchive {
        Libarchive {
            header_charset: None,
            read_block: 64 * 1024,
            skip_unwanted: false,
        }
    }

    #[test]
    fn the_linked_library_is_libarchive_three() {
        assert!(version().starts_with("libarchive 3."), "{}", version());
    }

    #[test]
    fn a_solid_7z_lists_in_archive_order_and_extracts_in_one_pass() {
        let dir = ScratchDir::new("la-7z");
        let path = dir.path().join("solid.7z");
        let params = SolidParams {
            members: 6,
            member_len: 100_000,
            seed: 4,
            freshness: 8,
            skewed: false,
            blocks: Blocks::Whole,
        };
        build_in_process(&path, &params).unwrap();
        let source: Arc<dyn ByteSource> = Arc::new(FileSource::open(&path).unwrap());
        let mut opened = backend().open(source).unwrap();
        let members: Vec<_> = (0..crate::ordinal(opened.len()))
            .filter_map(|n| opened.entry(n))
            .filter(|row| !row.is_dir)
            .collect();
        let names: Vec<_> = members
            .iter()
            .map(|row| String::from_utf8(row.name.clone()).unwrap())
            .collect();
        assert_eq!(names, (0..6).map(member_name).collect::<Vec<_>>());
        let first = members[0].ordinal;
        let mut sink = Collect::new();
        opened.extract(&[first + 1, first + 4], &mut sink).unwrap();
        assert_eq!(sink.bytes_of(first + 1), member_bytes(4, 1, 100_000, 8));
        assert_eq!(sink.bytes_of(first + 4), member_bytes(4, 4, 100_000, 8));
        assert!(!sink.discarded.is_empty());
    }

    #[test]
    fn a_zip_with_shift_jis_names_decodes_under_a_header_charset() {
        let mut zip = ZipBuilder::new(Cursor::new(Vec::new()));
        let name = crate::fixtures::names::encode_shift_jis("第01巻/表.png");
        zip.add(MemberSpec::stored(&name), b"x").unwrap();
        let bytes = zip.finish(b"", Zip64::Auto).unwrap().into_inner();
        let source: Arc<dyn ByteSource> = Arc::new(bytes);
        let with = Libarchive {
            header_charset: Some("CP932"),
            read_block: 4096,
            skip_unwanted: false,
        };
        let mut opened = with.open(source).unwrap();
        assert_eq!(opened.entry(0).unwrap().name, "第01巻/表.png".as_bytes());
        assert!(opened.info().format.starts_with("ZIP"));
    }

    #[test]
    fn cancellation_from_the_sink_and_garbage_input_are_reported() {
        let mut zip = ZipBuilder::new(Cursor::new(Vec::new()));
        zip.add(MemberSpec::stored(b"a"), &vec![1_u8; 300_000])
            .unwrap();
        let source: Arc<dyn ByteSource> =
            Arc::new(zip.finish(b"", Zip64::Auto).unwrap().into_inner());
        let mut opened = backend().open(source).unwrap();
        let mut sink = Collect::new();
        sink.cancel_after_chunks = Some(1);
        assert_eq!(
            opened.extract(&[0], &mut sink).unwrap_err(),
            BackendError::Cancelled
        );
        opened.extract(&[], &mut sink).unwrap();
        let junk: Arc<dyn ByteSource> = Arc::new(vec![5_u8; 200]);
        assert!(backend().open(junk).is_err());
        assert_eq!(backend().id(), "libarchive");
    }
}
