//! Indexed 7z sessions over the worker's read-only byte source. Member names
//! are metadata and member data is returned through the worker arena.

use std::io::{self, Read, Seek, SeekFrom};
use std::sync::{Arc, Mutex};

use lt_format_api::{
    AccessClass, ByteSource, DecodeRequest, Description, Entry, EntryKind, FormatProvider,
    FrameSink, Limit, ListPage, MediaClass, ProbeResult, ProviderError, ProviderInfo, ReadError,
    Session, SourceReader,
};
use sevenz_rust2::{Archive, Block, BlockDecoder, EncoderMethod, Error, Password};

use super::stream::MAX_HEADERS;

mod cursor;
mod member_codec;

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
// Charge the entire block conservatively, including predecessors that have to
// be decoded before reaching the target.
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
}

impl<'a> ArchiveSource<'a> {
    fn new(source: &'a dyn ByteSource, read_budget: u64) -> Self {
        Self {
            reader: SourceReader::new(source, READ_CHUNK).with_read_budget(read_budget),
            first_error: None,
        }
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
        self.reader.read(buf).inspect_err(|error| {
            if self.first_error.is_none() {
                self.first_error = source_error(error).cloned();
            }
        })
    }
}

impl Seek for ArchiveSource<'_> {
    fn seek(&mut self, target: SeekFrom) -> io::Result<u64> {
        self.reader.seek(target)
    }
}

struct SevenzSession {
    source: SharedSource,
    archive: Archive,
    cursor: Option<cursor::BlockCursor>,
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
            cursor: None,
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
        let result = self.read_indexed_member(token, max_bytes);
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
        self.read_block_member(
            block,
            index,
            size,
            MAX_BLOCK_WORK_BYTES,
            MAX_MEMBER_READ_BYTES,
        )
    }
    fn read_block_member(
        &mut self,
        block: usize,
        index: usize,
        size: usize,
        work_bytes: u64,
        read_bytes: u64,
    ) -> Result<Vec<u8>, ProviderError> {
        let cursor = self.cursor.take();
        let folder = &self.archive.blocks[block];
        if let Some(codec) = cursor::Codec::for_block(&self.archive, block) {
            let memory_kib = block_decoder_limit(folder, work_bytes)?;
            let mut cursor = match cursor.filter(|cursor| cursor.can_read(Some(block), index)) {
                Some(cursor) => {
                    cursor.check_source()?;
                    cursor
                }
                None => cursor::BlockCursor::new(
                    Arc::clone(&self.source),
                    &self.archive,
                    block,
                    codec,
                    memory_kib,
                    read_bytes,
                )?,
            };
            let output = cursor.read_member(&self.archive, index, size)?;
            if self.archive.stream_map.file_block_index.get(index + 1) == Some(&Some(block)) {
                self.cursor = Some(cursor);
            }
            return Ok(output);
        }
        // Release a cursor before starting any other decoder for this session.
        drop(cursor);
        let source = self.source.lock().expect("archive source lock poisoned");
        if let Some(codec) = member_codec::Codec::for_block(folder) {
            if folder.get_unpack_size() > work_bytes {
                return Err(ProviderError::LimitExceeded(Limit::OutputBytes));
            }
            let mut reader = ArchiveSource::new(&**source, read_bytes);
            let decoded = codec.read_member(&mut reader, &self.archive, block, index, size);
            return reader.finish(decoded);
        }

        let memory_kib = block_decoder_limit(folder, work_bytes)?;
        let mut reader = ArchiveSource::new(&**source, read_bytes);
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
            if current != index {
                // The decoder drains and verifies preceding entries before it advances.
                return Ok(true);
            }
            let bytes = read_member_bytes(data, size)?;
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
    let remaining = (0..folder.coders.len()).try_fold(work_bytes, |remaining, index| {
        remaining.checked_sub(folder.get_unpack_size_at_index(index))
    });
    if remaining.is_none() {
        return Err(ProviderError::LimitExceeded(Limit::OutputBytes));
    }
    Ok(memory_kib)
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
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    };

    use super::*;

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
            let coders = &mut session.archive.blocks[0].coders;
            coders.push(coders[0].clone());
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

    #[test]
    fn bcj2_rejects_an_lzma2_intermediate_before_decoding() {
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
}
