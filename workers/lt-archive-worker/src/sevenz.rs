//! Indexed 7z sessions over the worker's read-only byte source. Member names
//! are metadata and member data is returned through the worker arena. Blocks
//! with a method or filter chain the native decoders reject fall back to
//! libarchive after the worker checks their work, memory and encryption.

use std::cell::Cell;
use std::io::{self, Read, Seek, SeekFrom};
use std::sync::{Arc, Mutex};

use lt_format_api::{
    AccessClass, ByteSource, DecodeRequest, Description, Entry, EntryKind, FormatProvider,
    FrameSink, Limit, ListPage, MediaClass, MemberCheckpoint, MemberProgress, ProbeResult,
    ProviderError, ProviderInfo, ReadError, Session, SourceReader,
};
use sevenz_rust2::{Archive, Block, BlockDecoder, EncoderMethod, Error, Password};

use super::stream::MAX_HEADERS;

mod cursor;
mod envelope;
mod fallback;
mod member_codec;
#[cfg(test)]
mod solid_tests;
#[cfg(test)]
mod test_archive;

const START_HEADER_LEN: usize = 32;
const SIGNATURE: &[u8] = b"7z\xbc\xaf\x27\x1c";
// The decoder uses signed positions for its bounded seeks.
const MAX_SOURCE_BYTES: u64 = i64::MAX.unsigned_abs();
const READ_CHUNK: u32 = 64 << 10;
const MAX_OPEN_READ_BYTES: u64 = 16 << 20;
const MAX_MEMBER_READ_BYTES: u64 = 64 << 20;
const HEADER_MEMORY_KIB: usize = 16 << 10;
const DECODER_MEMORY_KIB: usize = 96 << 10;
// lzma-rust2 0.25 uses four 256 KiB buffers plus fixed decoder state.
const BCJ2_MEMORY_KIB: usize = 2 << 10;
const MAX_MEMBER_BYTES: u64 = 32 << 20;
// A cursor streams an entire restart group with one dictionary and input
// buffer. Allow 1 GiB plus one member for an archive cut just over 1 GiB.
const MAX_CURSOR_BYTES: u64 = (1 << 30) + MAX_MEMBER_BYTES;
// Charge the entire block conservatively, including predecessors that have to
// be decoded before reaching the target. Other paths may need intermediate
// streams or a packed snapshot, so they have the smaller work and read caps.
const MAX_BLOCK_WORK_BYTES: u64 = 64 << 20;
const MAX_NAME_BYTES: usize = u16::MAX as usize;
const MAX_PAGE_NAMES_BYTES: usize = 2 << 20;
const MAX_PAGE_ENTRIES: usize = 2048;

pub(crate) struct SevenzProvider(ProviderInfo);

impl Default for SevenzProvider {
    fn default() -> Self {
        Self(ProviderInfo {
            id: "org.leafturn.7z".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            media: vec![MediaClass::Archive],
            extensions: vec!["7z".into(), "cb7".into()],
        })
    }
}

impl FormatProvider for SevenzProvider {
    fn info(&self) -> &ProviderInfo {
        &self.0
    }

    fn member_checkpoints(&self) -> bool {
        true
    }

    fn probe(&mut self, head: &[u8], _: Option<&str>) -> Result<ProbeResult, ProviderError> {
        Ok(if head.starts_with(SIGNATURE) {
            ProbeResult {
                score: 100,
                media: MediaClass::Archive,
                access: AccessClass::SolidGroup,
            }
        } else {
            ProbeResult::NOT_MINE
        })
    }

    fn open(&mut self, source: Box<dyn ByteSource>) -> Result<Box<dyn Session>, ProviderError> {
        Ok(Box::new(SevenzSession::open(source)?))
    }
}

// LZMA's sticky IO errors do not retain the source error payload.
struct ArchiveSource<'a> {
    reader: SourceReader<'a>,
    first_error: Option<ReadError>,
    decoder_input: Option<&'a Cell<u64>>,
    /// Where the next read starts, mirrored from the reader.
    position: u64,
    /// The start header exactly as the parser was served it.
    start: [u8; START_HEADER_LEN],
}

impl<'a> ArchiveSource<'a> {
    fn new(source: &'a dyn ByteSource, read_budget: u64) -> Self {
        Self {
            reader: SourceReader::new(source, READ_CHUNK).with_read_budget(read_budget),
            first_error: None,
            decoder_input: None,
            position: 0,
            start: [0; START_HEADER_LEN],
        }
    }

    /// Where the archive's own header starts, from the start header the parser
    /// read. A start header that is all zero is one the parser recovers from by
    /// scanning for the header, so its offset is unknown.
    fn header_start(&self) -> Result<Option<u64>, ProviderError> {
        let crc = &self.start[8..12];
        let next_header = &self.start[12..];
        if crc.iter().chain(next_header).all(|&byte| byte == 0) {
            return Ok(None);
        }
        let offset = u64::from_le_bytes(next_header[..8].try_into().expect("eight bytes"));
        offset
            .checked_add(member_codec::SIGNATURE_HEADER_BYTES)
            .map(Some)
            .ok_or_else(|| ProviderError::Corrupt("header offset is out of range".into()))
    }

    fn finish<T>(self, result: Result<T, Error>) -> Result<T, ProviderError> {
        // A decoder can defer an IO error after yielding bytes. Solid reads
        // can stop early, so surface any source failure even on apparent success.
        if let Some(error) = self.first_error {
            return Err(error.into());
        }
        result.map_err(map_error)
    }
}

impl Read for ArchiveSource<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let count = self.reader.read(buf).inspect_err(|error| {
            if self.first_error.is_none() {
                self.first_error = source_error(error).cloned();
            }
        })?;
        if let Some(start) = usize::try_from(self.position)
            .ok()
            .filter(|&start| start < self.start.len())
        {
            let copied = count.min(self.start.len() - start);
            self.start[start..start + copied].copy_from_slice(&buf[..copied]);
        }
        self.position += count as u64;
        if let Some(input) = self.decoder_input {
            input.set(input.get() + count as u64);
        }
        Ok(count)
    }
}

impl Seek for ArchiveSource<'_> {
    fn seek(&mut self, target: SeekFrom) -> io::Result<u64> {
        self.position = self.reader.seek(target)?;
        Ok(self.position)
    }
}

struct SevenzSession {
    source: SharedSource,
    archive: Archive,
    /// Where the archive's header starts, when the start header says. Packed
    /// streams end before it.
    header_start: Option<u64>,
    cursor: Option<cursor::BlockCursor>,
    #[cfg(test)]
    decoded_for_tests: u64,
}

type SharedSource = Arc<Mutex<Box<dyn ByteSource>>>;

impl SevenzSession {
    fn open(source: Box<dyn ByteSource>) -> Result<Self, ProviderError> {
        let len = source.len().ok_or(ProviderError::Unsupported)?;
        if len > MAX_SOURCE_BYTES {
            return Err(ProviderError::LimitExceeded(Limit::ReadBytes));
        }
        let mut reader = ArchiveSource::new(&*source, MAX_OPEN_READ_BYTES);
        let archive =
            Archive::read_with_memory_limit(&mut reader, &Password::empty(), HEADER_MEMORY_KIB);
        let header_start = reader.header_start();
        let archive = reader.finish(archive)?;
        if archive.files.len() as u64 > MAX_HEADERS {
            return Err(ProviderError::LimitExceeded(Limit::Entries));
        }
        if archive
            .files
            .iter()
            .any(|file| file.name().len() > MAX_NAME_BYTES)
        {
            return Err(ProviderError::LimitExceeded(Limit::Memory));
        }
        Ok(Self {
            source: Arc::new(Mutex::new(source)),
            archive,
            header_start: header_start?,
            cursor: None,
            #[cfg(test)]
            decoded_for_tests: 0,
        })
    }
}

impl Session for SevenzSession {
    fn describe(&mut self) -> Result<Description, ProviderError> {
        Err(ProviderError::Unsupported)
    }

    fn decode(&mut self, _: &DecodeRequest, _: &mut dyn FrameSink) -> Result<(), ProviderError> {
        Err(ProviderError::Unsupported)
    }

    fn list(&mut self, cursor: u64, limit: u32) -> Result<ListPage, ProviderError> {
        let mut page = ListPage::default();
        let limit = (limit as usize).min(MAX_PAGE_ENTRIES);
        if limit == 0 || cursor >= self.archive.files.len() as u64 {
            return Ok(page);
        }
        let start = usize::try_from(cursor).expect("cursor is within the file index");
        let map = &self.archive.stream_map;
        let mut names_bytes = 0;
        for (index, file) in self.archive.files.iter().enumerate().skip(start) {
            if file.is_anti_item() {
                continue;
            }
            let name = file.name().as_bytes();
            if page.entries.len() == limit || names_bytes + name.len() > MAX_PAGE_NAMES_BYTES {
                page.next = Some(index as u64);
                break;
            }
            names_bytes += name.len();
            let solid = file.has_stream()
                && map.file_block_index[index].is_some_and(|block| {
                    index > map.block_first_file_index[block]
                        || map.file_block_index.get(index + 1) == Some(&Some(block))
                });
            page.entries.push(Entry {
                token: index as u64,
                raw_name: name.to_vec(),
                encoding_hint: Some("utf-8".into()),
                kind: if file.is_directory() {
                    EntryKind::Directory
                } else {
                    EntryKind::File
                },
                size: Some(file.size()),
                packed_size: None,
                access: if solid {
                    AccessClass::SolidGroup
                } else {
                    AccessClass::Random
                },
            });
        }
        Ok(page)
    }

    fn read_member(&mut self, token: u64, max_bytes: u32) -> Result<Vec<u8>, ProviderError> {
        self.read_member_with(token, max_bytes, &mut |_| Ok(()))
    }

    fn read_member_with(
        &mut self,
        token: u64,
        max_bytes: u32,
        checkpoint: &mut MemberCheckpoint<'_>,
    ) -> Result<Vec<u8>, ProviderError> {
        let result = checkpoint(MemberProgress::default())
            .and_then(|()| self.read_indexed_member(token, max_bytes, checkpoint));
        if result.is_err() {
            self.cursor = None;
        }
        result
    }
}

impl SevenzSession {
    fn read_indexed_member(
        &mut self,
        token: u64,
        max_bytes: u32,
        checkpoint: &mut MemberCheckpoint<'_>,
    ) -> Result<Vec<u8>, ProviderError> {
        let index = usize::try_from(token).map_err(|_| unknown_member())?;
        let file = self
            .archive
            .files
            .get(index)
            .filter(|file| !file.is_directory() && !file.is_anti_item())
            .ok_or_else(unknown_member)?;
        if file.has_stream() && self.archive.is_file_encrypted(index) {
            return Err(ProviderError::PasswordRequired);
        }
        if file.size() > u64::from(max_bytes).min(MAX_MEMBER_BYTES) {
            return Err(ProviderError::LimitExceeded(Limit::OutputBytes));
        }
        let block = self.archive.stream_map.file_block_index[index];
        if !file.has_stream() {
            self.cursor.take_if(|cursor| !cursor.can_read(block, index));
            return Ok(Vec::new());
        }
        let size = usize::try_from(file.size()).expect("member size is bounded");
        let block = block
            .ok_or_else(|| ProviderError::Corrupt("member has no compression block".into()))?;
        let (work_bytes, read_bytes) = if cursor::Codec::for_block(&self.archive, block).is_some() {
            (MAX_CURSOR_BYTES, MAX_CURSOR_BYTES)
        } else {
            (MAX_BLOCK_WORK_BYTES, MAX_MEMBER_READ_BYTES)
        };
        self.read_block_member_with(block, index, size, work_bytes, read_bytes, checkpoint)
    }

    #[cfg(test)]
    fn read_block_member(
        &mut self,
        block: usize,
        index: usize,
        size: usize,
        work_bytes: u64,
        read_bytes: u64,
    ) -> Result<Vec<u8>, ProviderError> {
        self.read_block_member_with(block, index, size, work_bytes, read_bytes, &mut |_| Ok(()))
    }

    fn read_block_member_with(
        &mut self,
        block: usize,
        index: usize,
        size: usize,
        work_bytes: u64,
        read_bytes: u64,
        checkpoint: &mut MemberCheckpoint<'_>,
    ) -> Result<Vec<u8>, ProviderError> {
        let cursor = self.cursor.take();
        let folder = &self.archive.blocks[block];
        if let Some(codec) = cursor::Codec::for_block(&self.archive, block) {
            let memory_kib = block_decoder_limit(folder, work_bytes)?;
            let mut cursor = match cursor.filter(|cursor| cursor.can_read(Some(block), index)) {
                Some(cursor) => cursor,
                None => cursor::BlockCursor::new(
                    Arc::clone(&self.source),
                    &self.archive,
                    block,
                    codec,
                    memory_kib,
                    read_bytes,
                )?,
            };
            #[cfg(test)]
            let before = cursor.remaining();
            let output = cursor.read_member(&self.archive, index, size, checkpoint)?;
            #[cfg(test)]
            {
                self.decoded_for_tests += before - cursor.remaining();
            }
            if self.archive.stream_map.file_block_index.get(index + 1) == Some(&Some(block)) {
                self.cursor = Some(cursor);
            }
            return Ok(output);
        }
        // Release a cursor before starting any other decoder for this session.
        drop(cursor);
        let source = self.source.lock().expect("archive source lock poisoned");
        let input = Cell::new(0);
        let packed = member_codec::pack_streams(&self.archive, block);
        let total = self.archive.pack_sizes()[packed]
            .iter()
            .copied()
            .fold(0, u64::saturating_add);
        let mut poll = || {
            checkpoint(MemberProgress {
                packed: input.get().min(total),
                total,
            })
        };
        if let Some(codec) = member_codec::Codec::for_block(folder) {
            if folder.get_unpack_size() > work_bytes {
                return Err(ProviderError::LimitExceeded(Limit::OutputBytes));
            }
            let mut reader = ArchiveSource::new(&**source, read_bytes);
            reader.decoder_input = Some(&input);
            let decoded =
                codec.read_member(&mut reader, &self.archive, block, index, size, &mut poll);
            return reader.finish(decoded);
        }

        let memory_kib = match block_decoder_limit(folder, work_bytes) {
            Ok(memory_kib) => memory_kib,
            // The native decoders reject this method or filter chain. Hand the
            // member to the reader-only libarchive decoder after our own checks.
            Err(ProviderError::Unsupported) => {
                drop(source);
                return fallback::read_member(
                    fallback::Source {
                        source: &self.source,
                        archive: &self.archive,
                        header_start: self.header_start,
                    },
                    block,
                    index,
                    size,
                    work_bytes,
                    read_bytes,
                    checkpoint,
                );
            }
            Err(error) => return Err(error),
        };
        let mut reader = ArchiveSource::new(&**source, read_bytes);
        reader.decoder_input = Some(&input);
        let password = Password::empty();
        let decoder = BlockDecoder::new_with_memory_limit(
            1,
            memory_kib,
            block,
            &self.archive,
            &password,
            &mut reader,
        );
        let mut ordinal = self.archive.stream_map.block_first_file_index[block];
        let end = ordinal + decoder.entry_count();
        let mut output = None;
        let decoded = decoder.for_each_entries(&mut |_, data| {
            let current = ordinal;
            ordinal += 1;
            let mut data = CheckedOutput {
                data,
                poll: &mut poll,
            };
            if current != index {
                // This reader already verifies each entry. Drain it here so
                // the library has no unpolled predecessor output left to read.
                io::copy(&mut data, &mut io::sink())?;
                return Ok(true);
            }
            let bytes = read_member_bytes(&mut data, size)?;
            // Finish the member so trailing stream and checksum errors reach the caller.
            if data.read(&mut [0])? != 0 {
                return Err(Error::Other("member exceeds its declared size".into()));
            }
            output = Some(bytes);
            Ok(ordinal == end)
        });
        reader.finish(decoded)?;
        output.ok_or_else(|| ProviderError::Corrupt("compression block omitted its member".into()))
    }
}

const DECODE_CHUNK: usize = 64 << 10;

struct CheckedOutput<'a, R> {
    data: R,
    poll: &'a mut dyn FnMut() -> Result<(), ProviderError>,
}

impl<R: Read> Read for CheckedOutput<'_, R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        (self.poll)().map_err(io::Error::other)?;
        let count = buffer.len().min(DECODE_CHUNK);
        self.data.read(&mut buffer[..count])
    }
}

fn read_member_bytes(data: &mut dyn Read, size: usize) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(size)
        .map_err(|_| io::Error::from(io::ErrorKind::OutOfMemory))?;
    bytes.resize(size, 0);
    data.read_exact(&mut bytes)?;
    Ok(bytes)
}

fn block_decoder_limit(folder: &Block, work_bytes: u64) -> Result<usize, ProviderError> {
    let memory_kib = match folder.coders.as_slice() {
        [coder]
            if matches!(
                coder.encoder_method_id(),
                EncoderMethod::ID_COPY | EncoderMethod::ID_LZMA | EncoderMethod::ID_LZMA2
            ) =>
        {
            DECODER_MEMORY_KIB
        }
        // BCJ2 and raw LZMA respect each coder's declared output size.
        // The locked LZMA2 decoder does not enforce that size for intermediates.
        coders
            if coders.len() <= 4
                && coders.iter().all(|coder| {
                    matches!(
                        coder.encoder_method_id(),
                        EncoderMethod::ID_BCJ2 | EncoderMethod::ID_LZMA
                    )
                })
                && coders
                    .iter()
                    .filter(|coder| coder.encoder_method_id() == EncoderMethod::ID_BCJ2)
                    .count()
                    == 1 =>
        {
            // BlockDecoder checks the limit per dictionary. The parser forbids
            // reused output streams, so at most one decoder is built per coder.
            (DECODER_MEMORY_KIB - BCJ2_MEMORY_KIB) / (coders.len() - 1).max(1)
        }
        _ => return Err(ProviderError::Unsupported),
    };
    charge_block_work(folder, work_bytes)?;
    Ok(memory_kib)
}

/// Charges every coder's declared output, including intermediate streams.
fn charge_block_work(folder: &Block, work_bytes: u64) -> Result<(), ProviderError> {
    (0..folder.coders.len())
        .try_fold(work_bytes, |remaining, index| {
            remaining.checked_sub(folder.get_unpack_size_at_index(index))
        })
        .map(drop)
        .ok_or(ProviderError::LimitExceeded(Limit::OutputBytes))
}

fn unknown_member() -> ProviderError {
    ProviderError::OutputRejected("unknown archive member".into())
}

fn source_error(error: &io::Error) -> Option<&ReadError> {
    error.get_ref()?.downcast_ref()
}

fn map_error(error: Error) -> ProviderError {
    match error {
        Error::PasswordRequired | Error::MaybeBadPassword(_) => ProviderError::PasswordRequired,
        // With the AES feature disabled the library identifies an encrypted
        // header by its unsupported method name.
        Error::UnsupportedCompressionMethod(ref method)
            if method == EncoderMethod::AES256_SHA256.name() =>
        {
            ProviderError::PasswordRequired
        }
        Error::BadSignature(_)
        | Error::UnsupportedVersion { .. }
        | Error::ExternalUnsupported
        | Error::UnsupportedCompressionMethod(_)
        | Error::Unsupported(_) => ProviderError::Unsupported,
        Error::Other(ref message) if message.starts_with("cannot allocate ") => {
            ProviderError::LimitExceeded(Limit::Memory)
        }
        Error::Other(ref message)
            if matches!(
                message.as_ref(),
                "Additional streams unsupported"
                    | "Multi input/output stream coders are not yet supported"
                    | "Not implemented:external != 0"
                    | "kStartPos is unsupported, please report"
            ) || message.starts_with("Alternative methods are unsupported,") =>
        {
            ProviderError::Unsupported
        }
        Error::MaxMemLimited { .. } => ProviderError::LimitExceeded(Limit::Memory),
        Error::Io(io, _) | Error::FileOpen(io, _) => {
            if let Some(error) = io
                .get_ref()
                .and_then(|error| error.downcast_ref::<ProviderError>())
            {
                return error.clone();
            }
            if let Some(error) = source_error(&io) {
                return error.clone().into();
            }
            match io.kind() {
                io::ErrorKind::UnexpectedEof => ProviderError::Truncated,
                io::ErrorKind::OutOfMemory => ProviderError::LimitExceeded(Limit::Memory),
                _ => ProviderError::Corrupt(io.to_string()),
            }
        }
        _ => ProviderError::Corrupt(error.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use std::borrow::Cow;
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    };

    use super::*;
    use sevenz_rust2::Coder;

    /// Counts what the current thread allocates, to catch copies and formatting
    /// that the results alone would not show.
    mod alloc_probe {
        use std::alloc::{GlobalAlloc, Layout, System};
        use std::cell::Cell;

        struct Counting;

        thread_local! {
            static SEEN: Cell<(usize, usize)> = const { Cell::new((0, 0)) };
        }

        pub(super) fn reset() {
            SEEN.with(|seen| seen.set((0, 0)));
        }

        /// The largest single allocation, and the total, since `reset`.
        pub(super) fn seen() -> (usize, usize) {
            SEEN.with(Cell::get)
        }

        fn note(size: usize) {
            SEEN.with(|seen| {
                let (largest, total) = seen.get();
                seen.set((largest.max(size), total + size));
            });
        }

        // SAFETY: every call forwards to the system allocator unchanged.
        unsafe impl GlobalAlloc for Counting {
            unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
                note(layout.size());
                unsafe { System.alloc(layout) }
            }

            unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
                unsafe { System.dealloc(ptr, layout) }
            }

            unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
                note(new_size);
                unsafe { System.realloc(ptr, layout, new_size) }
            }
        }

        #[global_allocator]
        static ALLOCATOR: Counting = Counting;
    }

    const SOLID: &[u8] = include_bytes!("../tests/fixtures/solid.cb7");
    const LZMA2: &[u8] = include_bytes!("../tests/fixtures/lzma2-solid-blocks.7z");
    const COPY: &[u8] = include_bytes!("../tests/fixtures/copy-solid.7z");
    const BCJ2: &[u8] = include_bytes!("../tests/fixtures/bcj2-lzma.7z");
    const PPMD: &[u8] = include_bytes!("../tests/fixtures/ppmd.7z");
    const BZIP2: &[u8] = include_bytes!("../tests/fixtures/bzip2-solid.7z");
    const FIRST: &[u8] =
        include_bytes!("../../../providers/lt-png/tests/fixtures/rgba-64-adam7.png");
    const SECOND: &[u8] =
        include_bytes!("../../../providers/lt-png/tests/fixtures/rgba-41-adam7.png");

    struct CountedSource {
        bytes: Cow<'static, [u8]>,
        len: Option<u64>,
        bytes_read: Arc<AtomicU64>,
    }

    impl CountedSource {
        fn new(bytes: &'static [u8]) -> Self {
            Self {
                bytes: Cow::Borrowed(bytes),
                len: Some(bytes.len() as u64),
                bytes_read: Arc::new(AtomicU64::new(0)),
            }
        }
    }

    impl ByteSource for CountedSource {
        fn len(&self) -> Option<u64> {
            self.len
        }

        fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize, ReadError> {
            assert!(buf.len() <= READ_CHUNK as usize);
            let start = usize::try_from(offset).unwrap().min(self.bytes.len());
            let copied = buf.len().min(self.bytes.len() - start);
            buf[..copied].copy_from_slice(&self.bytes[start..start + copied]);
            self.bytes_read.fetch_add(copied as u64, Ordering::Relaxed);
            Ok(copied)
        }
    }

    fn lzma2_member(index: u64) -> Vec<u8> {
        format!("Leafturn solid member {index}.\n")
            .repeat(100)
            .into_bytes()
    }

    const MULTICHUNK_MEMBER_BYTES: u32 = 40 << 10;

    fn multichunk_copy_archive() -> CountedSource {
        let member = MULTICHUNK_MEMBER_BYTES;
        let solid = member * 3;
        let size = |size: u32| {
            // These sizes use the 7z integer form with two extra bytes.
            let [low, middle, high, _] = size.to_le_bytes();
            [0xc0 | high, low, middle]
        };
        // PackInfo and UnpackInfo for two Copy blocks, with one stream each.
        let mut header = vec![1, 4, 6, 0, 2, 9];
        header.extend(size(solid));
        header.extend([1, 0, 7, 11, 2, 0, 1, 1, 0, 1, 1, 0, 12]);
        header.extend(size(solid));
        // SubStreamsInfo: the first block has three members, the second has one.
        header.extend([1, 0, 8, 13, 3, 1, 9]);
        header.extend(size(member));
        header.extend(size(member));
        // FilesInfo: five files, with an empty file at ordinal 1 inside the solid block.
        header.extend([0, 0, 5, 5, 14, 1, 0x40, 15, 1, 0x80, 17, 21, 0]);
        for name in b"abcde" {
            header.extend([*name, 0, 0, 0]);
        }
        header.extend([0, 0]);

        let mut start = Vec::new();
        start.extend((u64::from(solid) + 1).to_le_bytes());
        start.extend((header.len() as u64).to_le_bytes());
        start.extend(crc32fast::hash(&header).to_le_bytes());
        let mut bytes = b"7z\xbc\xaf\x27\x1c\0\x04".to_vec();
        bytes.extend(crc32fast::hash(&start).to_le_bytes());
        bytes.extend(start);
        for fill in b"abc" {
            bytes.resize(bytes.len() + member as usize, *fill);
        }
        bytes.push(b'd');
        bytes.extend(header);
        CountedSource {
            len: Some(bytes.len() as u64),
            bytes: Cow::Owned(bytes),
            ..CountedSource::new(&[])
        }
    }

    #[test]
    fn archive_length_is_checked_before_reading() {
        for (len, expected) in [
            (None, ProviderError::Unsupported),
            (
                Some(MAX_SOURCE_BYTES + 1),
                ProviderError::LimitExceeded(Limit::ReadBytes),
            ),
        ] {
            let bytes_read = Arc::new(AtomicU64::new(0));
            let source = CountedSource {
                bytes: Cow::Borrowed(SOLID),
                len,
                bytes_read: Arc::clone(&bytes_read),
            };
            assert_eq!(SevenzSession::open(Box::new(source)).err(), Some(expected));
            assert_eq!(bytes_read.load(Ordering::Relaxed), 0);
        }
    }

    #[test]
    fn rejects_short_truncated_and_unrecognized_headers() {
        for (bytes, expected) in [
            (&SOLID[..4], ProviderError::Truncated),
            (&SOLID[..SOLID.len() - 1], ProviderError::Truncated),
            (b"ordinary text".as_slice(), ProviderError::Unsupported),
        ] {
            let source = CountedSource {
                bytes: Cow::Borrowed(bytes),
                len: Some(bytes.len() as u64),
                bytes_read: Arc::new(AtomicU64::new(0)),
            };
            assert_eq!(SevenzSession::open(Box::new(source)).err(), Some(expected));
        }
    }

    #[test]
    fn opening_an_archive_preserves_source_cancellation() {
        struct Cancelled;

        impl ByteSource for Cancelled {
            fn len(&self) -> Option<u64> {
                Some(SOLID.len() as u64)
            }

            fn read_at(&self, _: u64, _: &mut [u8]) -> Result<usize, ReadError> {
                Err(ReadError::Cancelled)
            }
        }

        assert_eq!(
            SevenzSession::open(Box::new(Cancelled)).err(),
            Some(ProviderError::Cancelled)
        );
    }

    #[test]
    fn maps_library_errors_without_source_payloads() {
        for (error, expected) in [
            (Error::PasswordRequired, ProviderError::PasswordRequired),
            (
                Error::MaybeBadPassword(io::ErrorKind::InvalidData.into()),
                ProviderError::PasswordRequired,
            ),
            (
                Error::UnsupportedVersion { major: 1, minor: 0 },
                ProviderError::Unsupported,
            ),
            (Error::ExternalUnsupported, ProviderError::Unsupported),
            (
                Error::UnsupportedCompressionMethod("unknown method".into()),
                ProviderError::Unsupported,
            ),
            (
                Error::Unsupported("unsupported header".into()),
                ProviderError::Unsupported,
            ),
            (
                Error::Other("cannot allocate header buffer".into()),
                ProviderError::LimitExceeded(Limit::Memory),
            ),
            (
                Error::Other("Additional streams unsupported".into()),
                ProviderError::Unsupported,
            ),
            (
                Error::Other("Alternative methods are unsupported, method list".into()),
                ProviderError::Unsupported,
            ),
            (
                Error::MaxMemLimited {
                    max_kb: 1,
                    actaul_kb: 2,
                },
                ProviderError::LimitExceeded(Limit::Memory),
            ),
            (
                Error::from(io::Error::from(io::ErrorKind::OutOfMemory)),
                ProviderError::LimitExceeded(Limit::Memory),
            ),
            (
                Error::FileOpen(io::Error::other("read failed"), "file".into()),
                ProviderError::Corrupt("read failed".into()),
            ),
            (
                Error::NextHeaderCrcMismatch,
                ProviderError::Corrupt("NextHeaderCrcMismatch".into()),
            ),
        ] {
            assert_eq!(map_error(error), expected);
        }
    }

    #[test]
    fn solid_decode_preserves_the_midstream_read_limit() {
        let bytes_read = Arc::new(AtomicU64::new(0));
        let source = CountedSource {
            bytes: Cow::Borrowed(SOLID),
            len: Some(SOLID.len() as u64),
            bytes_read: Arc::clone(&bytes_read),
        };
        let mut session = SevenzSession::open(Box::new(source)).unwrap();
        let open_read_bytes = bytes_read.load(Ordering::Relaxed);
        let read_budget = 100;
        let result =
            session.read_block_member(0, 3, SECOND.len(), MAX_BLOCK_WORK_BYTES, read_budget);
        assert_eq!(
            bytes_read.load(Ordering::Relaxed),
            open_read_bytes + read_budget
        );
        assert_eq!(result, Err(ProviderError::LimitExceeded(Limit::ReadBytes)));
    }

    #[test]
    fn ascending_solid_reads_fetch_the_same_bytes_as_the_last_member_alone() {
        let lzma2 = [lzma2_member(0), lzma2_member(2)];
        for (archive, members, expected) in [
            (SOLID, [2, 3], [FIRST, SECOND]),
            (LZMA2, [0, 2], [lzma2[0].as_slice(), lzma2[1].as_slice()]),
            (
                COPY,
                [0, 2],
                [b"page-0\n".as_slice(), b"page-2\n".as_slice()],
            ),
        ] {
            let read = |requests: &[usize]| {
                let source = CountedSource::new(archive);
                let bytes_read = Arc::clone(&source.bytes_read);
                let mut session = SevenzSession::open(Box::new(source)).unwrap();
                let before = bytes_read.load(Ordering::Relaxed);
                for &request in requests {
                    assert_eq!(
                        session.read_member(members[request], READ_CHUNK).unwrap(),
                        expected[request]
                    );
                }
                assert!(session.cursor.is_none());
                bytes_read.load(Ordering::Relaxed) - before
            };
            let one_pass = read(&[1]);
            assert!(one_pass > 0);
            assert_eq!(read(&[0, 1]), one_pass);
            assert_eq!(read(&[0, 1, 0, 1]), 2 * one_pass);
            assert_eq!(read(&[0, 0, 1]), 2 * one_pass);
        }
    }

    #[test]
    fn switching_solid_blocks_releases_the_previous_cursor() {
        let source = CountedSource::new(LZMA2);
        let bytes_read = Arc::clone(&source.bytes_read);
        let mut session = SevenzSession::open(Box::new(source)).unwrap();
        let [first_pack, second_pack] = session.archive.pack_sizes() else {
            panic!("expected two packed streams");
        };
        let (first_pack, second_pack) = (*first_pack, *second_pack);
        let mut total = bytes_read.load(Ordering::Relaxed);
        for (token, fetched) in [(0, first_pack), (3, second_pack), (1, first_pack), (2, 0)] {
            assert_eq!(
                session.read_member(token, READ_CHUNK).unwrap(),
                lzma2_member(token)
            );
            total += fetched;
            assert_eq!(bytes_read.load(Ordering::Relaxed), total);
        }
    }

    #[test]
    fn forward_copy_reads_cross_source_chunks_and_skip_empty_files() {
        let read = |forward| {
            let source = multichunk_copy_archive();
            let bytes_read = Arc::clone(&source.bytes_read);
            let mut session = SevenzSession::open(Box::new(source)).unwrap();
            assert_eq!(session.archive.stream_map.file_block_index[1], Some(0));
            assert!(!session.archive.files[1].has_stream());
            let before = bytes_read.load(Ordering::Relaxed);
            let size = MULTICHUNK_MEMBER_BYTES as usize;
            if forward {
                assert_eq!(
                    session.read_member(0, READ_CHUNK).unwrap(),
                    vec![b'a'; size]
                );
                assert_eq!(
                    bytes_read.load(Ordering::Relaxed) - before,
                    u64::from(READ_CHUNK)
                );
                assert!(session.read_member(1, READ_CHUNK).unwrap().is_empty());
                assert!(session.cursor.is_some());
                assert_eq!(
                    bytes_read.load(Ordering::Relaxed) - before,
                    u64::from(READ_CHUNK)
                );
            }
            assert_eq!(
                session.read_member(3, READ_CHUNK).unwrap(),
                vec![b'c'; size]
            );
            assert!(session.cursor.is_none());
            bytes_read.load(Ordering::Relaxed) - before
        };
        let one_pass = read(false);
        assert_eq!(one_pass, 3 * u64::from(MULTICHUNK_MEMBER_BYTES));
        assert_eq!(read(true), one_pass);
    }

    #[test]
    fn reading_a_streamless_member_outside_the_block_releases_the_cursor() {
        let mut session = SevenzSession::open(Box::new(CountedSource::new(SOLID))).unwrap();
        assert_eq!(session.read_member(2, READ_CHUNK).unwrap(), FIRST);
        assert!(session.cursor.is_some());
        assert!(session.read_member(1, READ_CHUNK).unwrap().is_empty());
        assert!(session.cursor.is_none());
    }

    #[test]
    fn switching_to_a_single_member_block_releases_the_cursor() {
        let mut session = SevenzSession::open(Box::new(multichunk_copy_archive())).unwrap();
        assert_eq!(
            session.read_member(0, READ_CHUNK).unwrap(),
            vec![b'a'; MULTICHUNK_MEMBER_BYTES as usize]
        );
        assert!(session.cursor.is_some());
        assert_eq!(session.read_member(4, READ_CHUNK).unwrap(), b"d");
        assert!(session.cursor.is_none());
    }

    #[test]
    fn retained_cursor_shares_its_read_budget_and_recovers_after_a_partial_failure() {
        let source = CountedSource::new(SOLID);
        let bytes_read = Arc::clone(&source.bytes_read);
        let mut session = SevenzSession::open(Box::new(source)).unwrap();
        let before = bytes_read.load(Ordering::Relaxed);
        let read_budget = 900;
        assert_eq!(
            session
                .read_block_member(0, 2, FIRST.len(), MAX_BLOCK_WORK_BYTES, read_budget)
                .unwrap(),
            FIRST
        );
        assert_eq!(
            session.read_block_member(0, 3, SECOND.len(), MAX_BLOCK_WORK_BYTES, read_budget),
            Err(ProviderError::LimitExceeded(Limit::ReadBytes))
        );
        assert_eq!(bytes_read.load(Ordering::Relaxed), before + read_budget);
        assert!(session.cursor.is_none());
        assert_eq!(session.read_member(3, READ_CHUNK).unwrap(), SECOND);
    }

    #[test]
    fn resumed_reads_verify_skipped_members_and_the_entire_block_crc() {
        let mut session = SevenzSession::open(Box::new(CountedSource::new(COPY))).unwrap();
        assert!(session.archive.blocks[0].has_crc);
        assert_eq!(session.read_member(0, READ_CHUNK).unwrap(), b"page-0\n");
        assert_eq!(session.read_member(2, READ_CHUNK).unwrap(), b"page-2\n");

        for corrupt_block in [false, true] {
            if corrupt_block {
                session.archive.blocks[0].crc ^= 1;
            } else {
                session.archive.files[1].crc ^= 1;
            }
            assert_eq!(session.read_member(0, READ_CHUNK).unwrap(), b"page-0\n");
            assert!(matches!(
                session.read_member(2, READ_CHUNK),
                Err(ProviderError::Corrupt(ref error)) if error.contains("Checksum")
            ));
            assert!(session.cursor.is_none());
            if !corrupt_block {
                session.archive.files[1].crc ^= 1;
            }
        }
    }

    #[test]
    fn solid_cursor_rejects_members_that_do_not_fill_the_block() {
        let mut session = SevenzSession::open(Box::new(CountedSource::new(COPY))).unwrap();
        assert_eq!(session.read_member(0, READ_CHUNK).unwrap(), b"page-0\n");
        session.archive.files[2].has_crc = false;
        session.archive.files[2].size -= 1;
        assert!(matches!(
            session.read_member(2, READ_CHUNK),
            Err(ProviderError::Corrupt(ref error))
                if error.contains("decoded block size does not match its declared size")
        ));
        assert!(session.cursor.is_none());
    }

    #[test]
    fn truncated_lzma2_block_reports_a_terminal_error_after_a_valid_prefix() {
        let mut bytes = LZMA2.to_vec();
        let end_marker = 32 + 78 - 1;
        assert_eq!(bytes[end_marker], 0);
        bytes[end_marker] = 2; // Advertise another raw chunk without its header.
        let source = CountedSource {
            bytes: Cow::Owned(bytes),
            ..CountedSource::new(LZMA2)
        };
        let mut session = SevenzSession::open(Box::new(source)).unwrap();
        assert_eq!(session.read_member(0, READ_CHUNK).unwrap(), lzma2_member(0));
        assert_eq!(
            session.read_member(2, READ_CHUNK),
            Err(ProviderError::Truncated)
        );
        assert!(session.cursor.is_none());
        assert_eq!(session.read_member(3, READ_CHUNK).unwrap(), lzma2_member(3));
    }

    #[test]
    fn rejected_output_releases_the_cursor_without_exposing_partial_data() {
        let mut session = SevenzSession::open(Box::new(CountedSource::new(SOLID))).unwrap();
        assert_eq!(session.read_member(2, READ_CHUNK).unwrap(), FIRST);
        assert_eq!(
            session.read_member(3, 1),
            Err(ProviderError::LimitExceeded(Limit::OutputBytes))
        );
        assert!(session.cursor.is_none());
        assert_eq!(session.read_member(3, READ_CHUNK).unwrap(), SECOND);
    }

    #[test]
    fn closing_a_partial_cursor_releases_its_source() {
        let source = CountedSource::new(SOLID);
        let reads = Arc::downgrade(&source.bytes_read);
        let mut session = SevenzSession::open(Box::new(source)).unwrap();
        assert_eq!(session.read_member(2, READ_CHUNK).unwrap(), FIRST);
        assert!(session.cursor.is_some());
        drop(session);
        assert!(reads.upgrade().is_none());
    }

    #[test]
    fn a_solid_read_accounts_for_the_block_and_bounds_source_reads() {
        let bytes_read = Arc::new(AtomicU64::new(0));
        let source = CountedSource {
            bytes: Cow::Borrowed(SOLID),
            len: Some(SOLID.len() as u64),
            bytes_read: Arc::clone(&bytes_read),
        };
        let mut session = SevenzSession::open(Box::new(source)).unwrap();
        let open_read_bytes = bytes_read.load(Ordering::Relaxed);
        assert!((1..=MAX_OPEN_READ_BYTES).contains(&open_read_bytes));

        let block_bytes = (FIRST.len() + SECOND.len()) as u64;
        assert_eq!(session.list(0, 4).unwrap().entries.len(), 4);
        assert_eq!(
            session.read_block_member(0, 3, SECOND.len(), block_bytes - 1, MAX_MEMBER_READ_BYTES),
            Err(ProviderError::LimitExceeded(Limit::OutputBytes))
        );
        assert_eq!(bytes_read.load(Ordering::Relaxed), open_read_bytes);

        assert_eq!(
            session.read_block_member(0, 3, SECOND.len(), block_bytes, 1),
            Err(ProviderError::LimitExceeded(Limit::ReadBytes))
        );
        assert_eq!(bytes_read.load(Ordering::Relaxed), open_read_bytes + 1);
        assert_eq!(
            session.read_block_member(0, 3, SECOND.len(), block_bytes, MAX_MEMBER_READ_BYTES),
            Ok(SECOND.to_vec())
        );
        assert_eq!(session.read_member(2, READ_CHUNK).unwrap(), FIRST);
    }

    #[test]
    fn member_codecs_charge_block_work_and_propagate_source_read_limits() {
        for (bytes, block, work_bytes) in [
            (PPMD, 1, SECOND.len() as u64),
            (BZIP2, 0, (FIRST.len() + SECOND.len()) as u64),
        ] {
            let source = CountedSource::new(bytes);
            let bytes_read = Arc::clone(&source.bytes_read);
            let mut session = SevenzSession::open(Box::new(source)).unwrap();
            let open_read_bytes = bytes_read.load(Ordering::Relaxed);
            assert!((1..=MAX_OPEN_READ_BYTES).contains(&open_read_bytes));
            assert_eq!(
                session.read_block_member(
                    block,
                    3,
                    SECOND.len(),
                    work_bytes - 1,
                    MAX_MEMBER_READ_BYTES
                ),
                Err(ProviderError::LimitExceeded(Limit::OutputBytes))
            );
            assert_eq!(bytes_read.load(Ordering::Relaxed), open_read_bytes);

            let read_budget = 100;
            assert_eq!(
                session.read_block_member(block, 3, SECOND.len(), work_bytes, read_budget),
                Err(ProviderError::LimitExceeded(Limit::ReadBytes))
            );
            assert_eq!(
                bytes_read.load(Ordering::Relaxed),
                open_read_bytes + read_budget
            );
            assert_eq!(
                session.read_block_member(
                    block,
                    3,
                    SECOND.len(),
                    work_bytes,
                    MAX_MEMBER_READ_BYTES
                ),
                Ok(SECOND.to_vec())
            );
        }
    }

    #[test]
    fn rejects_unbounded_ppmd_models_and_member_codec_chains_before_reading() {
        let large = include_bytes!("../tests/fixtures/ppmd-large-model.7z");
        let source = CountedSource::new(large);
        let bytes_read = Arc::clone(&source.bytes_read);
        let mut session = SevenzSession::open(Box::new(source)).unwrap();
        let open_read_bytes = bytes_read.load(Ordering::Relaxed);
        assert_eq!(
            session.read_member(2, READ_CHUNK),
            Err(ProviderError::LimitExceeded(Limit::Memory))
        );
        assert_eq!(bytes_read.load(Ordering::Relaxed), open_read_bytes);

        for bytes in [PPMD, BZIP2] {
            let source = CountedSource::new(bytes);
            let bytes_read = Arc::clone(&source.bytes_read);
            let mut session = SevenzSession::open(Box::new(source)).unwrap();
            let open_read_bytes = bytes_read.load(Ordering::Relaxed);
            // A coder libarchive may implement without a bound the worker can
            // check never reaches the fallback.
            session.archive.blocks[0].coders.push(Coder::default());
            assert_eq!(
                session.read_member(2, READ_CHUNK),
                Err(ProviderError::Unsupported)
            );
            assert_eq!(bytes_read.load(Ordering::Relaxed), open_read_bytes);
        }
    }

    #[test]
    fn solid_bzip2_verifies_preceding_members_and_the_full_block_crc() {
        let mut session = SevenzSession::open(Box::new(CountedSource::new(BZIP2))).unwrap();
        let mut crc = crc32fast::Hasher::new();
        crc.update(FIRST);
        crc.update(SECOND);
        session.archive.blocks[0].has_crc = true;
        session.archive.blocks[0].crc = u64::from(crc.finalize());
        assert_eq!(session.read_member(3, READ_CHUNK).unwrap(), SECOND);

        session.archive.blocks[0].crc ^= 1;
        assert!(matches!(
            session.read_member(3, READ_CHUNK),
            Err(ProviderError::Corrupt(_))
        ));
        assert_eq!(session.read_member(2, READ_CHUNK).unwrap(), FIRST);

        session.archive.files[2].crc ^= 1;
        assert!(matches!(
            session.read_member(3, READ_CHUNK),
            Err(ProviderError::Corrupt(_))
        ));
    }

    #[test]
    fn solid_bzip2_rejects_member_sizes_that_do_not_fill_the_block() {
        let mut session = SevenzSession::open(Box::new(CountedSource::new(BZIP2))).unwrap();
        let last = &mut session.archive.files[3];
        last.has_crc = false;
        last.size -= 1;
        assert!(matches!(
            session.read_member(3, READ_CHUNK),
            Err(ProviderError::Corrupt(ref message))
                if message.contains("decoded block size does not match its declared size")
        ));
    }

    #[test]
    fn bcj2_charges_all_coder_outputs_and_preserves_read_errors() {
        let source = CountedSource::new(BCJ2);
        let bytes_read = Arc::clone(&source.bytes_read);
        let mut session = SevenzSession::open(Box::new(source)).unwrap();
        let open_read_bytes = bytes_read.load(Ordering::Relaxed);
        let output_bytes = 384;
        // Three LZMA outputs plus the reconstructed output. The range stream is stored.
        let work_bytes = 124 + 128 + 132 + 384;
        assert_eq!(
            session.read_block_member(0, 0, output_bytes, work_bytes - 1, MAX_MEMBER_READ_BYTES),
            Err(ProviderError::LimitExceeded(Limit::OutputBytes))
        );
        assert_eq!(bytes_read.load(Ordering::Relaxed), open_read_bytes);

        let read_bytes = 60;
        assert_eq!(
            session.read_block_member(0, 0, output_bytes, work_bytes, read_bytes),
            Err(ProviderError::LimitExceeded(Limit::ReadBytes))
        );
        assert_eq!(
            bytes_read.load(Ordering::Relaxed),
            open_read_bytes + read_bytes
        );

        assert_eq!(
            session
                .read_block_member(0, 0, output_bytes, work_bytes, MAX_MEMBER_READ_BYTES)
                .unwrap()
                .len(),
            output_bytes
        );
    }

    #[test]
    fn member_reads_preserve_source_cancellation() {
        struct CancellableSource {
            inner: CountedSource,
            cancelled: Arc<AtomicBool>,
        }

        impl ByteSource for CancellableSource {
            fn len(&self) -> Option<u64> {
                self.inner.len()
            }

            fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize, ReadError> {
                if self.cancelled.load(Ordering::Relaxed) {
                    return Err(ReadError::Cancelled);
                }
                self.inner.read_at(offset, buf)
            }
        }

        for (bytes, index) in [(BCJ2, 0), (PPMD, 3), (BZIP2, 3), (SOLID, 3), (LZMA2, 2)] {
            let cancelled = Arc::new(AtomicBool::new(false));
            let source = CancellableSource {
                inner: CountedSource::new(bytes),
                cancelled: Arc::clone(&cancelled),
            };
            let mut session = SevenzSession::open(Box::new(source)).unwrap();
            cancelled.store(true, Ordering::Relaxed);
            assert_eq!(
                session.read_member(index, READ_CHUNK),
                Err(ProviderError::Cancelled)
            );
        }

        let cancelled = Arc::new(AtomicBool::new(false));
        let source = CancellableSource {
            inner: CountedSource::new(SOLID),
            cancelled: Arc::clone(&cancelled),
        };
        let mut session = SevenzSession::open(Box::new(source)).unwrap();
        assert_eq!(session.read_member(2, READ_CHUNK).unwrap(), FIRST);
        cancelled.store(true, Ordering::Relaxed);
        assert_eq!(
            session.read_member(3, READ_CHUNK),
            Err(ProviderError::Cancelled)
        );
        assert!(session.cursor.is_none());
        cancelled.store(false, Ordering::Relaxed);
        assert_eq!(session.read_member(3, READ_CHUNK).unwrap(), SECOND);
    }

    const DEFLATE: &[u8] = include_bytes!("../tests/fixtures/deflate.7z");
    const BCJ_LZMA2: &[u8] = include_bytes!("../tests/fixtures/bcj-lzma2.7z");
    const DELTA_LZMA2: &[u8] = include_bytes!("../tests/fixtures/delta-lzma2-solid.7z");
    const BCJ2_LZMA2: &[u8] = include_bytes!("../tests/fixtures/bcj2-lzma2.7z");
    const BCJ_LARGE: &[u8] = include_bytes!("../tests/fixtures/bcj-lzma2-large-dictionary.7z");
    const ENCRYPTED: &[u8] = include_bytes!("../tests/fixtures/encrypted-data.7z");

    fn session(bytes: &'static [u8]) -> (SevenzSession, Arc<AtomicU64>) {
        let source = CountedSource::new(bytes);
        let bytes_read = Arc::clone(&source.bytes_read);
        (SevenzSession::open(Box::new(source)).unwrap(), bytes_read)
    }

    fn owned(bytes: Vec<u8>) -> CountedSource {
        CountedSource {
            len: Some(bytes.len() as u64),
            bytes: Cow::Owned(bytes),
            ..CountedSource::new(&[])
        }
    }

    /// The work a fallback read charges: every coder's output, over the block
    /// and, for a target in its final buffer, over the probe's reach as well.
    fn block_work_bytes(session: &SevenzSession, block: usize) -> u64 {
        let folder = &session.archive.blocks[block];
        let total = folder.get_unpack_size();
        let aligned = total - total % (64 << 10);
        folder.coders.len() as u64 * (total + aligned + (64 << 10))
    }

    fn coder_with(archive: &'static [u8], method: &[u8]) -> Coder {
        session(archive)
            .0
            .archive
            .blocks
            .iter()
            .flat_map(|block| &block.coders)
            .find(|coder| coder.encoder_method_id() == method)
            .expect("fixture has the requested coder")
            .clone()
    }

    #[test]
    fn libarchive_decodes_deflate_and_filter_chains_in_any_order() {
        for (bytes, members) in [
            (DEFLATE, vec![(2, FIRST), (3, SECOND)]),
            (BCJ_LZMA2, vec![(2, FIRST), (3, SECOND)]),
            (
                DELTA_LZMA2,
                // Solid: forward, backward, repeated and out-of-order reads.
                vec![
                    (2, FIRST),
                    (3, SECOND),
                    (2, FIRST),
                    (3, SECOND),
                    (3, SECOND),
                    (2, FIRST),
                ],
            ),
        ] {
            let (mut session, _) = session(bytes);
            for (token, expected) in members {
                assert_eq!(session.read_member(token, READ_CHUNK).unwrap(), expected);
                assert!(session.cursor.is_none());
            }
        }
    }

    #[test]
    fn libarchive_fallback_charges_block_work_before_reading() {
        for (bytes, block, token, expected) in [
            (DEFLATE, 1, 3, SECOND),
            (BCJ_LZMA2, 1, 3, SECOND),
            (DELTA_LZMA2, 0, 3, SECOND),
        ] {
            let (mut session, bytes_read) = session(bytes);
            let open_read_bytes = bytes_read.load(Ordering::Relaxed);
            let work = block_work_bytes(&session, block);
            assert_eq!(
                session.read_block_member(
                    block,
                    token,
                    expected.len(),
                    work - 1,
                    MAX_MEMBER_READ_BYTES
                ),
                Err(ProviderError::LimitExceeded(Limit::OutputBytes))
            );
            assert_eq!(bytes_read.load(Ordering::Relaxed), open_read_bytes);
            assert_eq!(
                session.read_block_member(
                    block,
                    token,
                    expected.len(),
                    work,
                    MAX_MEMBER_READ_BYTES
                ),
                Ok(expected.to_vec())
            );
        }
    }

    #[test]
    fn libarchive_fallback_bounds_the_bytes_it_fetches() {
        for (bytes, block) in [(DEFLATE, 1), (BCJ_LZMA2, 1), (DELTA_LZMA2, 0)] {
            let (mut session, bytes_read) = session(bytes);
            let open_read_bytes = bytes_read.load(Ordering::Relaxed);
            let work = block_work_bytes(&session, block);
            let packed = session.archive.pack_sizes()[block];
            // A snapshot that cannot fit the budget is refused before any read.
            for read_budget in [1, packed - 1] {
                assert_eq!(
                    session.read_block_member(block, 3, SECOND.len(), work, read_budget),
                    Err(ProviderError::LimitExceeded(Limit::ReadBytes))
                );
                assert_eq!(bytes_read.load(Ordering::Relaxed), open_read_bytes);
            }
            assert_eq!(
                session.read_block_member(block, 3, SECOND.len(), work, packed),
                Ok(SECOND.to_vec())
            );
            // The packed stream is fetched once and held for both passes.
            assert_eq!(bytes_read.load(Ordering::Relaxed) - open_read_bytes, packed);
        }
    }

    #[test]
    fn a_read_that_streams_the_source_stops_at_its_budget() {
        use test_archive::{Chain, Folder, archive, file};

        // The target ends well before the block's final buffer: no probe.
        let (bytes, _) = archive(
            &[file("a", &[0; 100_000]), file("b", &[0; 200_000])],
            &[Folder::new(Chain::Deflate, 2)],
        );
        let source = owned(bytes);
        let bytes_read = Arc::clone(&source.bytes_read);
        let mut session = SevenzSession::open(Box::new(source)).unwrap();
        let open_read_bytes = bytes_read.load(Ordering::Relaxed);
        for read_budget in [1, 40, 100] {
            assert_eq!(
                session.read_block_member(0, 0, 100_000, MAX_BLOCK_WORK_BYTES, read_budget),
                Err(ProviderError::LimitExceeded(Limit::ReadBytes))
            );
            assert_eq!(
                bytes_read.fetch_sub(read_budget, Ordering::Relaxed) - read_budget,
                open_read_bytes
            );
        }
    }

    #[test]
    fn libarchive_fallback_preserves_source_failures() {
        struct Failing {
            inner: CountedSource,
            error: Arc<Mutex<Option<ReadError>>>,
        }

        impl ByteSource for Failing {
            fn len(&self) -> Option<u64> {
                self.inner.len()
            }

            fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize, ReadError> {
                if let Some(error) = self.error.lock().unwrap().clone() {
                    return Err(error);
                }
                self.inner.read_at(offset, buf)
            }
        }

        for (bytes, token) in [(DEFLATE, 3), (BCJ_LZMA2, 2), (DELTA_LZMA2, 3)] {
            let error = Arc::new(Mutex::new(None));
            let source = Failing {
                inner: CountedSource::new(bytes),
                error: Arc::clone(&error),
            };
            let mut session = SevenzSession::open(Box::new(source)).unwrap();
            for (read, expected) in [
                (ReadError::Cancelled, ProviderError::Cancelled),
                (ReadError::Io("disk".into()), ProviderError::Truncated),
                (
                    ReadError::BudgetExhausted,
                    ProviderError::LimitExceeded(Limit::ReadBytes),
                ),
            ] {
                *error.lock().unwrap() = Some(read);
                assert_eq!(session.read_member(token, READ_CHUNK), Err(expected));
            }
            *error.lock().unwrap() = None;
            assert!(session.read_member(token, READ_CHUNK).is_ok());
        }
    }

    #[test]
    fn filtered_dictionaries_over_the_memory_limit_are_rejected_before_libarchive_reads() {
        let (mut large, bytes_read) = session(BCJ_LARGE);
        let open_read_bytes = bytes_read.load(Ordering::Relaxed);
        assert_eq!(
            large.read_member(2, READ_CHUNK),
            Err(ProviderError::LimitExceeded(Limit::Memory))
        );
        assert_eq!(bytes_read.load(Ordering::Relaxed), open_read_bytes);

        // The same coder swapped in for the main coder of another block.
        let lzma2 = coder_with(BCJ_LARGE, EncoderMethod::ID_LZMA2);
        for (bytes, token, block) in [(DELTA_LZMA2, 2, 0), (BCJ_LZMA2, 2, 0)] {
            let (mut session, bytes_read) = session(bytes);
            let open_read_bytes = bytes_read.load(Ordering::Relaxed);
            session.archive.blocks[block].coders[0] = lzma2.clone();
            assert_eq!(
                session.read_member(token, READ_CHUNK),
                Err(ProviderError::LimitExceeded(Limit::Memory))
            );
            assert_eq!(bytes_read.load(Ordering::Relaxed), open_read_bytes);
        }
    }

    #[test]
    fn chains_libarchive_may_not_bound_never_reach_it() {
        let deflate = coder_with(DEFLATE, EncoderMethod::ID_DEFLATE);
        let delta = coder_with(DELTA_LZMA2, EncoderMethod::ID_DELTA);
        let ppmd = coder_with(
            include_bytes!("../tests/fixtures/ppmd.7z"),
            EncoderMethod::ID_PPMD,
        );
        for (name, bytes, block, mutate) in [
            (
                "an unknown coder",
                DEFLATE,
                1,
                Box::new(|coders: &mut Vec<Coder>| coders.push(Coder::default()))
                    as Box<dyn Fn(&mut Vec<Coder>)>,
            ),
            (
                "Delta behind Deflate",
                DELTA_LZMA2,
                0,
                Box::new(|coders: &mut Vec<Coder>| coders[0] = deflate.clone()),
            ),
            (
                "Delta behind PPMd",
                DELTA_LZMA2,
                0,
                Box::new(|coders: &mut Vec<Coder>| coders[0] = ppmd.clone()),
            ),
            (
                "a main coder that is a filter",
                BCJ_LZMA2,
                1,
                Box::new(|coders: &mut Vec<Coder>| coders.swap(0, 1)),
            ),
            (
                "a branch filter behind Deflate",
                BCJ_LZMA2,
                1,
                Box::new(|coders: &mut Vec<Coder>| coders[0] = deflate.clone()),
            ),
            (
                "a lone filter",
                DEFLATE,
                1,
                Box::new(|coders: &mut Vec<Coder>| coders[0] = delta.clone()),
            ),
            (
                "two compressors",
                DELTA_LZMA2,
                0,
                Box::new(|coders: &mut Vec<Coder>| coders[1] = deflate.clone()),
            ),
            (
                "a coder outside the chain",
                BCJ_LZMA2,
                1,
                Box::new(|coders: &mut Vec<Coder>| coders.push(coders[0].clone())),
            ),
        ] {
            let (mut session, bytes_read) = session(bytes);
            let open_read_bytes = bytes_read.load(Ordering::Relaxed);
            mutate(&mut session.archive.blocks[block].coders);
            assert_eq!(
                session.read_member(3, READ_CHUNK),
                Err(ProviderError::Unsupported),
                "{name}"
            );
            assert_eq!(
                bytes_read.load(Ordering::Relaxed),
                open_read_bytes,
                "{name}"
            );
        }
    }

    #[test]
    fn bcj2_stays_with_the_native_decoder_and_rejects_an_lzma2_intermediate() {
        // BCJ2 with an LZMA2 stream is not decoded by either path: libarchive
        // buffers every BCJ2 side stream in full.
        let (mut real, bytes_read) = session(BCJ2_LZMA2);
        let open_read_bytes = bytes_read.load(Ordering::Relaxed);
        assert_eq!(
            real.read_member(0, READ_CHUNK),
            Err(ProviderError::Unsupported)
        );
        assert_eq!(bytes_read.load(Ordering::Relaxed), open_read_bytes);

        let pages = include_bytes!("../tests/fixtures/pages.7z");
        let lzma2 = SevenzSession::open(Box::new(CountedSource::new(pages))).unwrap();
        let source = CountedSource::new(BCJ2);
        let bytes_read = Arc::clone(&source.bytes_read);
        let mut session = SevenzSession::open(Box::new(source)).unwrap();
        let open_read_bytes = bytes_read.load(Ordering::Relaxed);
        let coder = &lzma2.archive.blocks[0].coders[0];
        assert_eq!(coder.encoder_method_id(), EncoderMethod::ID_LZMA2);
        session.archive.blocks[0].coders[0] = coder.clone();

        assert_eq!(session.read_member(0, 384), Err(ProviderError::Unsupported));
        assert_eq!(bytes_read.load(Ordering::Relaxed), open_read_bytes);
    }

    #[test]
    fn encryption_in_a_coder_chain_is_never_given_to_libarchive() {
        let aes = coder_with(ENCRYPTED, EncoderMethod::ID_AES256_SHA256);
        for (bytes, block, token) in [(DEFLATE, 1, 3), (DELTA_LZMA2, 0, 3), (BCJ_LZMA2, 1, 3)] {
            let (mut session, bytes_read) = session(bytes);
            let open_read_bytes = bytes_read.load(Ordering::Relaxed);
            session.archive.blocks[block].coders.push(aes.clone());
            assert_eq!(
                session.read_block_member(
                    block,
                    token,
                    SECOND.len(),
                    MAX_BLOCK_WORK_BYTES,
                    1 << 20
                ),
                Err(ProviderError::PasswordRequired)
            );
            assert_eq!(
                session.read_member(token as u64, READ_CHUNK),
                Err(ProviderError::PasswordRequired)
            );
            assert_eq!(bytes_read.load(Ordering::Relaxed), open_read_bytes);
        }
    }

    #[test]
    fn libarchive_fallback_selects_the_requested_member_among_lookalikes() {
        use test_archive::{Chain, Folder, Kind, Spec, archive, file};

        let specs = [
            Spec {
                name: "d",
                kind: Kind::Dir,
            },
            file("a", b"AAA"),
            Spec {
                name: "gone",
                kind: Kind::Anti,
            },
            file("e", b""),
            file("a", b"BBBB"),
            Spec {
                name: "gone2",
                kind: Kind::Anti,
            },
            file("\u{9801}", b"Z"),
        ];
        let (bytes, _) = archive(&specs, &[Folder::new(Chain::Deflate, 3)]);
        let open = || SevenzSession::open(Box::new(owned(bytes.clone()))).unwrap();
        let mut session = open();
        assert_eq!(session.archive.stream_map.file_block_index[1], Some(0));
        for (token, expected) in [
            (4, b"BBBB".as_slice()),
            (1, b"AAA"),
            (6, b"Z"),
            (4, b"BBBB"),
            (1, b"AAA"),
            (3, b""),
        ] {
            assert_eq!(session.read_member(token, READ_CHUNK).unwrap(), expected);
        }
        for token in [0, 2, 5, 7] {
            assert!(matches!(
                session.read_member(token, READ_CHUNK),
                Err(ProviderError::OutputRejected(_))
            ));
        }

        // The index must agree with itself and with the caller.
        let work = MAX_BLOCK_WORK_BYTES;
        let mut session = open();
        session.archive.files[4].size = 3;
        assert!(matches!(
            session.read_block_member(0, 4, 3, work, MAX_MEMBER_READ_BYTES),
            Err(ProviderError::Corrupt(ref message)) if message.contains("do not fill")
        ));
        let mut session = open();
        assert!(matches!(
            session.read_block_member(0, 4, 3, work, MAX_MEMBER_READ_BYTES),
            Err(ProviderError::Corrupt(ref message)) if message.contains("disagrees")
        ));
        // Each member is checked against the index's checksum.
        session.archive.files[4].crc ^= 1;
        assert!(matches!(
            session.read_block_member(0, 4, 4, work, MAX_MEMBER_READ_BYTES),
            Err(ProviderError::Corrupt(ref message)) if message.contains("Checksum")
        ));
        session.archive.files[4].has_crc = false;
        assert_eq!(
            session.read_block_member(0, 4, 4, work, MAX_MEMBER_READ_BYTES),
            Ok(b"BBBB".to_vec())
        );
    }

    #[test]
    fn libarchive_never_reads_the_live_header_after_open() {
        use test_archive::{Chain, Folder, archive, file};

        struct Shared(Arc<Mutex<Vec<u8>>>);

        impl ByteSource for Shared {
            fn len(&self) -> Option<u64> {
                Some(self.0.lock().unwrap().len() as u64)
            }

            fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize, ReadError> {
                let bytes = self.0.lock().unwrap();
                let start = usize::try_from(offset).unwrap().min(bytes.len());
                let count = buf.len().min(bytes.len() - start);
                buf[..count].copy_from_slice(&bytes[start..start + count]);
                Ok(count)
            }
        }

        let (bytes, _) = archive(
            &[file("a", b"AAA"), file("b", b"BBBB")],
            &[Folder::new(Chain::Deflate, 2)],
        );
        let header_len =
            usize::try_from(u64::from_le_bytes(bytes[20..28].try_into().unwrap())).unwrap();
        let header_start = bytes.len() - header_len;
        let shared = Arc::new(Mutex::new(bytes));
        let mut session = SevenzSession::open(Box::new(Shared(Arc::clone(&shared)))).unwrap();
        {
            // Another writer replaces the headers with a hostile claim.
            let mut bytes = shared.lock().unwrap();
            bytes[12..32].fill(0xff);
            bytes[header_start..].fill(0xff);
        }
        assert_eq!(session.read_member(1, READ_CHUNK).unwrap(), b"BBBB");
        assert_eq!(session.read_member(0, READ_CHUNK).unwrap(), b"AAA");
        assert_eq!(session.read_member(1, READ_CHUNK).unwrap(), b"BBBB");
        // Damaged packed data still fails on the index's checksum.
        shared.lock().unwrap()[32 + 5] ^= 1;
        assert!(matches!(
            session.read_member(0, READ_CHUNK),
            Err(ProviderError::Corrupt(_))
        ));
    }

    #[test]
    fn libarchive_never_touches_earlier_blocks_or_follows_their_symlinks() {
        use test_archive::{Chain, Folder, Kind, Spec, archive, file};

        struct Spy {
            inner: CountedSource,
            forbidden: std::ops::Range<u64>,
            touched: Arc<AtomicBool>,
        }

        impl ByteSource for Spy {
            fn len(&self) -> Option<u64> {
                self.inner.len()
            }

            fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize, ReadError> {
                let end = offset + buf.len() as u64;
                if offset < self.forbidden.end && end > self.forbidden.start {
                    self.touched.store(true, Ordering::Relaxed);
                }
                self.inner.read_at(offset, buf)
            }
        }

        // Block 0 holds a symlink behind a 128 MiB LZMA2 dictionary, which
        // libarchive would decode to read the link target.
        let specs = [
            Spec {
                name: "link",
                kind: Kind::Symlink("../outside"),
            },
            file("page", b"PAGE"),
        ];
        let mut huge = Folder::new(Chain::Lzma2Bcj, 1);
        huge.dictionary = 0x1e;
        let (bytes, ranges) = archive(&specs, &[huge, Folder::new(Chain::Deflate, 1)]);
        let touched = Arc::new(AtomicBool::new(false));
        let source = Spy {
            inner: owned(bytes),
            forbidden: ranges[0].clone(),
            touched: Arc::clone(&touched),
        };
        let mut session = SevenzSession::open(Box::new(source)).unwrap();
        touched.store(false, Ordering::Relaxed);
        assert_eq!(session.read_member(1, READ_CHUNK).unwrap(), b"PAGE");
        assert!(!touched.load(Ordering::Relaxed));
        // The symlink's own block is checked, not decoded.
        assert_eq!(
            session.read_member(0, READ_CHUNK),
            Err(ProviderError::LimitExceeded(Limit::Memory))
        );
        assert!(!touched.load(Ordering::Relaxed));
    }

    #[test]
    fn overproducing_streams_are_stopped_within_one_buffer_of_the_declared_size() {
        use test_archive::{Chain, Folder, archive, file};

        // Zeros pass through the Delta and BCJ filters unchanged.
        let head = vec![0; 100];
        for chain in [Chain::Deflate, Chain::Lzma2Bcj, Chain::Lzma2Delta] {
            // The surplus is valid for more than a buffer, then the stream
            // breaks. Following it would end in a decoder error instead.
            let mut folder = Folder::new(chain, 1);
            folder.surplus = 200_000;
            folder.garbage = true;
            let (bytes, _) = archive(&[file("a", &head)], &[folder]);
            let mut session = SevenzSession::open(Box::new(owned(bytes))).unwrap();
            assert!(
                matches!(
                    session.read_member(0, READ_CHUNK),
                    Err(ProviderError::Corrupt(ref message))
                        if message.contains("exceeds declared size")
                ),
                "{:?}",
                session.read_member(0, READ_CHUNK)
            );

            // A short surplus is bounded by the buffer and still decodes.
            let mut folder = Folder::new(chain, 1);
            folder.surplus = 1000;
            let (bytes, _) = archive(&[file("a", &head)], &[folder]);
            let mut session = SevenzSession::open(Box::new(owned(bytes))).unwrap();
            assert_eq!(session.read_member(0, READ_CHUNK).unwrap(), head);

            // Members far from the end of a large block never reach the
            // surplus, which is not even valid. Reaching the end is rejected.
            let first = vec![0; 30_000];
            let second = vec![0; 200_000];
            let mut folder = Folder::new(chain, 2);
            folder.surplus = 300_000;
            folder.garbage = true;
            let (bytes, _) = archive(&[file("a", &first), file("b", &second)], &[folder]);
            let mut session = SevenzSession::open(Box::new(owned(bytes))).unwrap();
            assert_eq!(session.read_member(0, 1 << 20).unwrap(), first);
            assert!(matches!(
                session.read_member(1, 1 << 20),
                Err(ProviderError::Corrupt(ref message))
                    if message.contains("exceeds declared size")
            ));
        }
    }

    #[test]
    fn libarchive_fallback_reports_a_damaged_stream() {
        let mut bytes = DEFLATE.to_vec();
        // Break the second block's Deflate data, not the index.
        bytes[40] ^= 0xff;
        let mut session = SevenzSession::open(Box::new(owned(bytes))).unwrap();
        let results = [2, 3].map(|token| session.read_member(token, READ_CHUNK));
        assert!(
            results
                .iter()
                .any(|result| matches!(result, Err(ProviderError::Corrupt(_)))),
            "{results:?}"
        );
    }

    /// Reads the only member of a one-block envelope with libarchive.
    fn read_envelope(
        coders: &[envelope::Coder],
        packed: &[u8],
        size: u64,
    ) -> Result<Vec<u8>, ProviderError> {
        let envelope = envelope::Envelope::new(coders, packed.len() as u64, &[size], 0);
        let source = envelope::EnvelopeSource::new(
            envelope::Packed::Memory(Arc::new(packed.to_vec())),
            packed.len() as u64,
            envelope,
        )
        .unwrap();
        let mut reader =
            crate::libarchive::Reader::new(Box::new(source), crate::libarchive::Format::SevenZip);
        reader.restart()?;
        reader.next()?.expect("one member");
        reader.member(u32::try_from(size).unwrap(), &mut || Ok(()))
    }

    #[test]
    fn libarchive_diagnostics_reach_the_caller_as_typed_errors() {
        let id = |id: &'static [u8], properties: &'static [u8]| envelope::Coder {
            id,
            properties,
            unpack_size: 4,
        };
        let stored = [1, 4, 0, 0xfb, 0xff, b'a', b'b', b'c', b'd'];
        let lzma2 = [1, 0, 3, b'a', b'b', b'c', b'd', 0];
        let deflate = &[4, 1, 8][..];
        let bcj = &[3, 3, 1, 3][..];
        for (coders, packed, expected) in [
            (
                vec![id(&[9, 9, 9], &[])],
                &stored[..],
                Err(ProviderError::Unsupported),
            ),
            (
                vec![id(deflate, &[]), id(bcj, &[]), id(bcj, &[])],
                &stored[..],
                Err(ProviderError::Unsupported),
            ),
            (
                vec![id(&[6, 0xf1, 7, 1], &[])],
                &stored[..],
                Err(ProviderError::PasswordRequired),
            ),
            (
                vec![id(&[0x21], &[63])],
                &lzma2[..],
                Err(ProviderError::Corrupt(
                    "Lzma library error: Invalid options".into(),
                )),
            ),
            (
                vec![id(deflate, &[]), id(&[4, 2, 2], &[])],
                &stored[..],
                Err(ProviderError::Unsupported),
            ),
            (vec![id(deflate, &[])], &stored[..], Ok(b"abcd".to_vec())),
            (vec![id(&[0x21], &[12])], &lzma2[..], Ok(b"abcd".to_vec())),
        ] {
            assert_eq!(read_envelope(&coders, packed, 4), expected);
        }
    }

    const ARM64: &[u8] = include_bytes!("../tests/fixtures/arm64-lzma2.7z");
    const ARM64_OFFSET: &[u8] = include_bytes!("../tests/fixtures/arm64-offset-lzma2.7z");

    #[test]
    fn branch_filters_with_a_start_offset_are_not_decoded() {
        // libarchive ignores the offset, so it would return the wrong bytes.
        let (mut plain, _) = session(ARM64);
        assert_eq!(plain.read_member(0, READ_CHUNK).unwrap(), b"leafturn");
        let (mut offset, bytes_read) = session(ARM64_OFFSET);
        let open_read_bytes = bytes_read.load(Ordering::Relaxed);
        assert_eq!(
            offset.read_member(0, READ_CHUNK),
            Err(ProviderError::Unsupported)
        );
        assert_eq!(bytes_read.load(Ordering::Relaxed), open_read_bytes);
    }

    #[test]
    fn only_coders_with_one_stream_each_way_form_a_chain() {
        assert!(fallback::has_one_stream_each_way(&coder_with(
            DEFLATE,
            EncoderMethod::ID_DEFLATE
        )));
        let bcj2 = coder_with(
            include_bytes!("../tests/fixtures/bcj2-lzma.7z"),
            EncoderMethod::ID_BCJ2,
        );
        assert!(!fallback::has_one_stream_each_way(&bcj2));
    }

    #[test]
    fn unaligned_solid_members_are_each_read_in_full() {
        use test_archive::{Chain, Folder, archive, file};

        // Members that do not end on a buffer boundary, one of them a buffer long.
        let (first, second, third) = (vec![0; 1], vec![0; 65_536], vec![0; 3]);
        for chain in [Chain::Deflate, Chain::Lzma2Bcj, Chain::Lzma2Delta] {
            let (bytes, _) = archive(
                &[file("a", &first), file("b", &second), file("c", &third)],
                &[Folder::new(chain, 3)],
            );
            let mut session = SevenzSession::open(Box::new(owned(bytes))).unwrap();
            for (token, expected) in [
                (0, &first),
                (1, &second),
                (2, &third),
                (1, &second),
                (0, &first),
            ] {
                assert_eq!(&session.read_member(token, 1 << 20).unwrap(), expected);
            }
        }
    }

    #[test]
    fn checksums_are_verified_by_the_worker_even_for_empty_members_and_whole_blocks() {
        use test_archive::{Chain, Folder, Kind, Spec, archive, file};

        let specs = [
            file("a", b"AAA"),
            Spec {
                name: "z",
                kind: Kind::Zero,
            },
            file("b", b"BBBB"),
        ];
        let (bytes, _) = archive(&specs, &[Folder::new(Chain::Deflate, 3)]);
        let mut session = SevenzSession::open(Box::new(owned(bytes))).unwrap();
        assert_eq!(session.archive.files[1].size(), 0);
        assert!(session.archive.files[1].has_stream());
        let bad = |result: Result<Vec<u8>, ProviderError>| matches!(result, Err(ProviderError::Corrupt(ref message)) if message.contains("Checksum"));

        // An empty member's checksum is that of no bytes.
        session.archive.files[1].has_crc = true;
        session.archive.files[1].crc = 0;
        assert_eq!(session.read_member(1, READ_CHUNK), Ok(Vec::new()));
        session.archive.files[1].crc = 1;
        assert!(bad(session.read_member(1, READ_CHUNK)));
        session.archive.files[1].has_crc = false;

        // A block checksum alone covers the block once its last member is read.
        for file in &mut session.archive.files {
            file.has_crc = false;
        }
        let block = &mut session.archive.blocks[0];
        block.has_crc = true;
        block.crc = u64::from(crc32fast::hash(b"AAABBBB"));
        assert_eq!(session.read_member(2, READ_CHUNK).unwrap(), b"BBBB");
        session.archive.blocks[0].crc ^= 1;
        assert!(bad(session.read_member(2, READ_CHUNK)));
        // Earlier members never reach the end of the block.
        assert_eq!(session.read_member(0, READ_CHUNK).unwrap(), b"AAA");
    }

    #[test]
    fn a_packed_range_outside_its_archive_is_refused_before_libarchive_reads() {
        use test_archive::{Chain, Folder, archive, file};

        for claimed in [1 << 20, u64::MAX / 4] {
            let mut folder = Folder::new(Chain::Deflate, 1);
            folder.claimed_extra = claimed;
            let (bytes, _) = archive(&[file("a", b"AAA")], &[folder]);
            let source = owned(bytes);
            let bytes_read = Arc::clone(&source.bytes_read);
            let mut session = SevenzSession::open(Box::new(source)).unwrap();
            let open_read_bytes = bytes_read.load(Ordering::Relaxed);
            assert!(matches!(
                session.read_member(0, READ_CHUNK),
                Err(ProviderError::Corrupt(ref message)) if message.contains("outside its archive")
            ));
            assert_eq!(bytes_read.load(Ordering::Relaxed), open_read_bytes);
        }
    }

    #[test]
    fn the_header_offset_is_the_one_the_parser_was_served() {
        use test_archive::{Chain, Folder, archive, file};

        // After its first read, this source garbles any read of the start header.
        struct Garbling {
            inner: CountedSource,
            served: std::sync::atomic::AtomicBool,
            late_reads: Arc<AtomicU64>,
        }

        impl ByteSource for Garbling {
            fn len(&self) -> Option<u64> {
                self.inner.len()
            }

            fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize, ReadError> {
                let count = self.inner.read_at(offset, buf)?;
                if self.served.swap(true, Ordering::Relaxed) && offset < 32 {
                    self.late_reads.fetch_add(1, Ordering::Relaxed);
                    for (position, byte) in buf[..count].iter_mut().enumerate() {
                        if (12..32).contains(&(usize::try_from(offset).unwrap() + position)) {
                            *byte = 0xff;
                        }
                    }
                }
                Ok(count)
            }
        }

        let (bytes, _) = archive(
            &[file("a", &[0; 100]), file("b", &[0; 100])],
            &[Folder::new(Chain::Deflate, 2)],
        );
        let honest = u64::from_le_bytes(bytes[12..20].try_into().unwrap()) + 32;
        let late_reads = Arc::new(AtomicU64::new(0));
        let source = Garbling {
            inner: owned(bytes),
            served: std::sync::atomic::AtomicBool::new(false),
            late_reads: Arc::clone(&late_reads),
        };
        let mut session = SevenzSession::open(Box::new(source)).unwrap();
        assert_eq!(session.header_start, Some(honest));
        assert_eq!(late_reads.load(Ordering::Relaxed), 0);
        // The packed stream still passes the span check against that offset.
        assert_eq!(session.read_member(1, READ_CHUNK).unwrap(), [0; 100]);
    }

    #[test]
    fn a_recovered_start_header_decodes_natively_and_refuses_the_fallback() {
        // Nine empty files and no start header: the parser finds the header by
        // scanning back from the end for its first byte.
        let mut header = vec![1, 5, 9, 14, 2, 0xff, 0x80, 15, 2, 0xff, 0x80, 17, 37, 0];
        for name in b"abcdefghi" {
            header.extend([*name, 0, 0, 0]);
        }
        header.extend([0, 0]);
        let mut bytes = b"7z\xbc\xaf\x27\x1c\0\x04".to_vec();
        bytes.extend([0; 24]);
        bytes.extend(header);
        let mut session = SevenzSession::open(Box::new(owned(bytes))).unwrap();
        assert_eq!(session.archive.files.len(), 9);
        assert_eq!(session.header_start, None);
        assert_eq!(session.read_member(3, READ_CHUNK), Ok(Vec::new()));

        // Where the header is unknown no packed range can be checked against it.
        let (mut session, bytes_read) = session_for_fallback();
        let open_read_bytes = bytes_read.load(Ordering::Relaxed);
        session.header_start = None;
        assert_eq!(
            session.read_member(3, READ_CHUNK),
            Err(ProviderError::Unsupported)
        );
        assert_eq!(bytes_read.load(Ordering::Relaxed), open_read_bytes);
    }

    fn session_for_fallback() -> (SevenzSession, Arc<AtomicU64>) {
        session(DEFLATE)
    }

    #[test]
    fn the_packed_snapshot_is_charged_with_the_decoder_before_it_is_reserved() {
        use test_archive::{Chain, Folder, archive, file};

        // A 64 MiB dictionary leaves about 32 MiB of the decoder limit.
        let with_snapshot = |bytes: usize| {
            let mut folder = Folder::new(Chain::Lzma2Bcj, 2);
            folder.dictionary = 0x1c;
            let (archive, _) = archive(
                &[file("big", &vec![0; bytes]), file("tail", b"tail\0\0\0\0")],
                &[folder],
            );
            let source = owned(archive);
            let bytes_read = Arc::clone(&source.bytes_read);
            let mut session = SevenzSession::open(Box::new(source)).unwrap();
            let open_read_bytes = bytes_read.load(Ordering::Relaxed);
            // The tail member needs the probe, hence the snapshot.
            let result = session.read_block_member(0, 1, 8, u64::MAX, MAX_MEMBER_READ_BYTES);
            let read = bytes_read.load(Ordering::Relaxed) - open_read_bytes;
            (result, read == session.archive.pack_sizes()[0])
        };
        // The dictionary fits alone, as does a small snapshot beside it.
        assert_eq!(with_snapshot(1 << 20), (Ok(b"tail\0\0\0\0".to_vec()), true));
        let (result, read) = with_snapshot(33 << 20);
        assert_eq!(result, Err(ProviderError::LimitExceeded(Limit::Memory)));
        // Nothing of the packed stream was read.
        assert!(!read);
    }

    #[test]
    fn filters_must_keep_the_size_of_their_compressors_output() {
        use test_archive::{Chain, Folder, archive, file};

        let mut folder = Folder::new(Chain::Lzma2Bcj, 1);
        folder.first_coder_size = Some(1);
        let (bytes, _) = archive(&[file("a", &[0; 100_000])], &[folder]);
        let source = owned(bytes);
        let bytes_read = Arc::clone(&source.bytes_read);
        let mut session = SevenzSession::open(Box::new(source)).unwrap();
        let open_read_bytes = bytes_read.load(Ordering::Relaxed);
        assert!(matches!(
            session.read_member(0, 1 << 20),
            Err(ProviderError::Corrupt(ref message)) if message.contains("filter's size")
        ));
        assert_eq!(bytes_read.load(Ordering::Relaxed), open_read_bytes);
    }

    #[test]
    fn the_probes_round_up_is_charged_as_work() {
        use test_archive::{Chain, Folder, archive, file};

        // 30,000 bytes: twice the block would fit, the probe's reach does not.
        let (bytes, _) = archive(
            &[file("a", &[0; 30_000])],
            &[Folder::new(Chain::Deflate, 1)],
        );
        let source = owned(bytes);
        let bytes_read = Arc::clone(&source.bytes_read);
        let mut session = SevenzSession::open(Box::new(source)).unwrap();
        let open_read_bytes = bytes_read.load(Ordering::Relaxed);
        let reach = 30_000 + (64 << 10);
        assert_eq!(
            session.read_block_member(0, 0, 30_000, reach - 1, MAX_MEMBER_READ_BYTES),
            Err(ProviderError::LimitExceeded(Limit::OutputBytes))
        );
        assert_eq!(bytes_read.load(Ordering::Relaxed), open_read_bytes);
        assert_eq!(
            session.read_block_member(0, 0, 30_000, reach, MAX_MEMBER_READ_BYTES),
            Ok(vec![0; 30_000])
        );
        // Without a probe the block is charged once: the first of two members
        // ends well before the final buffer.
        let (bytes, _) = archive(
            &[file("a", &[0; 100_000]), file("b", &[0; 200_000])],
            &[Folder::new(Chain::Deflate, 2)],
        );
        let mut session = SevenzSession::open(Box::new(owned(bytes))).unwrap();
        assert_eq!(
            session.read_block_member(0, 0, 100_000, 299_999, MAX_MEMBER_READ_BYTES),
            Err(ProviderError::LimitExceeded(Limit::OutputBytes))
        );
        assert_eq!(
            session.read_block_member(0, 0, 100_000, 300_000, MAX_MEMBER_READ_BYTES),
            Ok(vec![0; 100_000])
        );
    }

    #[test]
    fn a_u64_max_solid_block_refuses_without_overflow_panic() {
        use test_archive::{Chain, Folder, archive, file};

        // Solid Deflate block declaring unpack size u64::MAX with a 1-byte
        // final member (passes member-size cap, triggers probe boundary check).
        let mut folder = Folder::new(Chain::Deflate, 2);
        folder.claimed_first_member_extra = u64::MAX - 2;
        let (bytes, _) = archive(&[file("a", b"A"), file("b", b"B")], &[folder]);
        let source = owned(bytes);
        let bytes_read = Arc::clone(&source.bytes_read);
        let mut session = SevenzSession::open(Box::new(source)).unwrap();
        assert_eq!(session.archive.blocks[0].get_unpack_size(), u64::MAX);
        assert_eq!(session.archive.files[1].size(), 1);
        let open_read_bytes = bytes_read.load(Ordering::Relaxed);
        assert_eq!(
            session.read_member(1, READ_CHUNK),
            Err(ProviderError::LimitExceeded(Limit::OutputBytes))
        );
        assert_eq!(bytes_read.load(Ordering::Relaxed), open_read_bytes);
    }

    #[test]
    fn long_coder_properties_are_never_formatted_in_full() {
        use test_archive::{Chain, Folder, archive, file};

        let mut folder = Folder::new(Chain::Lzma2Bcj, 1);
        folder.padded_properties = 3 << 20;
        let (bytes, _) = archive(&[file("a", &[0; 100])], &[folder]);
        let source = owned(bytes);
        let bytes_read = Arc::clone(&source.bytes_read);
        let mut session = SevenzSession::open(Box::new(source)).unwrap();
        let open_read_bytes = bytes_read.load(Ordering::Relaxed);
        let coder = session.archive.blocks[0].coders[0].clone();
        assert!(coder.properties().len() > 3 << 20);

        alloc_probe::reset();
        let admitted = fallback::has_one_stream_each_way(&coder);
        let (largest, _) = alloc_probe::seen();
        assert!(admitted);
        assert!(largest < 4096, "formatted into a {largest} byte allocation");
        // The whole read refuses the chain without touching the source.
        assert_eq!(
            session.read_member(0, READ_CHUNK),
            Err(ProviderError::Unsupported)
        );
        assert_eq!(bytes_read.load(Ordering::Relaxed), open_read_bytes);
    }

    #[test]
    fn a_snapshot_is_allocated_once_and_shared() {
        let bytes = vec![7_u8; 1 << 20];
        let source: SharedSource = Arc::new(Mutex::new(Box::new(owned(bytes))));
        let budget = AtomicU64::new(u64::MAX);
        alloc_probe::reset();
        let snapshot = envelope::fetch(&source, &budget, 0, 1 << 20, || Ok(())).unwrap();
        let (_, total) = alloc_probe::seen();
        assert_eq!(snapshot.len(), 1 << 20);
        // One reservation of the snapshot, plus the fetch's buffer and bookkeeping.
        assert!(total < (1 << 20) + (256 << 10), "allocated {total} bytes");
    }
}
