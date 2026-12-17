use crate::directory::RawEntry;
use crate::error::ZipError;
use crate::index::ZipIndex;
use crc32fast::Hasher;
use flate2::read::DeflateDecoder;
use lt_source::{ByteSource, ReadAtCursor, SeekClass, Window, read_exact_at};
use std::io::{self, BufReader, Read};

const LOCAL_SIGNATURE: [u8; 4] = *b"PK\x03\x04";
pub(crate) const LOCAL_FIXED_LEN: usize = 30;
const COMPRESSED_BUFFER: usize = 64 * 1024;
/// How far past its expected end the first read of a remote member may reach.
/// A local extra field often runs longer than the central one (more
/// timestamps, alignment padding); reading this much more keeps a member that
/// fits one read to one read, at the cost of at most this many bytes of the
/// next record.
pub const LOCAL_EXTRA_SLACK: u64 = 1024;

/// Bytes one read takes from a source where every read costs a round trip.
///
/// A larger read amortises the round trip; a smaller one lets a cancelled
/// fetch stop sooner, since a read in flight cannot be interrupted. At the
/// reference share (40 ms, 20 MiB/s) a read of this size ends within 65 ms,
/// and a 2 MiB member takes four of them instead of thirty-two.
pub const REMOTE_READ: usize = 512 * 1024;

/// Compression methods this reader decodes: the two .NET's `ZipArchive` reads and NeeView relies on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    /// Method 0.
    Stored,
    /// Method 8.
    Deflate,
}

/// Where a member's data lies, after its local header has been validated.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MemberLocation {
    /// Absolute offset of the first stored byte.
    pub data_offset: u64,
    /// Bytes stored.
    pub compressed_size: u64,
    /// Bytes after decompression.
    pub uncompressed_size: u64,
    /// How the stored bytes are encoded.
    pub method: Method,
}

impl ZipIndex {
    /// Validates the local header of entry `ordinal` and returns where its data lies.
    ///
    /// Costs one 30-byte read. The span is checked against the source length,
    /// so a corrupt offset fails here instead of at a later read.
    ///
    /// # Errors
    ///
    /// [`ZipError::PasswordRequired`] for encrypted members,
    /// [`ZipError::Unsupported`] for other compression methods,
    /// [`ZipError::Corrupt`] when the local header contradicts the directory
    /// or the source, and [`ZipError::Truncated`] when it is cut short.
    ///
    /// # Panics
    ///
    /// If `ordinal` is not an entry of this index.
    pub fn locate_member<S: ByteSource + ?Sized>(
        &self,
        source: &S,
        ordinal: usize,
    ) -> Result<MemberLocation, ZipError> {
        let view = self.get(ordinal).expect("ordinal is within the index");
        locate_raw_member(source, &view.entry, false)
    }

    /// Opens entry `ordinal` as a reader of its uncompressed bytes.
    ///
    /// The reader refuses to produce more than the directory's uncompressed
    /// size and checks the CRC-32 as soon as that many bytes have been read,
    /// then checks that the stream ends there. A consumer that stops before
    /// the declared size has not verified the member. Failures surface as
    /// `io::Error`; a verification failure repeats on every later read, while
    /// an error of the byte source is reported for that read only and the next
    /// read asks the source again. [`ZipError::from_member_io`] recovers the
    /// cause.
    ///
    /// On a [`SeekClass::Sequential`] source the member is read in blocks of
    /// [`REMOTE_READ`]; see [`Self::open_member_in_blocks`].
    ///
    /// # Errors
    ///
    /// As [`Self::locate_member`].
    ///
    /// # Panics
    ///
    /// If `ordinal` is not an entry of this index.
    pub fn open_member<'s, S: ByteSource + ?Sized>(
        &self,
        source: &'s S,
        ordinal: usize,
    ) -> Result<MemberReader<'s, S>, ZipError> {
        self.open_member_in_blocks(source, ordinal, REMOTE_READ)
    }

    /// [`Self::open_member`], reading a [`SeekClass::Sequential`] source in
    /// blocks of `block` bytes (at least one).
    ///
    /// Blocks start at the member's local header, so the header arrives with
    /// the first of them instead of costing a round trip of its own, and every
    /// read of the source is one block, stored or deflated, whatever sizes the
    /// caller reads in. The first block may reach [`LOCAL_EXTRA_SLACK`] bytes
    /// past the member, in case the local extra field is longer than the
    /// directory's. Other sources are read as the caller asks.
    ///
    /// # Errors
    ///
    /// As [`Self::locate_member`].
    ///
    /// # Panics
    ///
    /// If `ordinal` is not an entry of this index.
    pub fn open_member_in_blocks<'s, S: ByteSource + ?Sized>(
        &self,
        source: &'s S,
        ordinal: usize,
        block: usize,
    ) -> Result<MemberReader<'s, S>, ZipError> {
        let view = self.get(ordinal).expect("ordinal is within the index");
        open_raw_member_in_blocks(source, &view.entry, block, false)
    }
}

/// Checks a central-directory entry's flags, method and header bounds before
/// its local file header is read.
fn check_member_entry<S: ByteSource + ?Sized>(
    source: &S,
    entry: &RawEntry<'_>,
) -> Result<(Method, u64), ZipError> {
    if (entry.flags & 1) != 0 || entry.method == 99 {
        return Err(ZipError::PasswordRequired);
    }
    let method = match entry.method {
        0 => Method::Stored,
        8 => Method::Deflate,
        other => {
            return Err(ZipError::Unsupported(format!("compression method {other}")));
        }
    };
    if method == Method::Stored && entry.compressed_size != entry.uncompressed_size {
        return Err(ZipError::Corrupt("stored member sizes differ"));
    }
    let length = source
        .len()
        .ok_or_else(|| ZipError::Unsupported("ZIP needs a source of known length".into()))?;
    if entry
        .header_offset
        .checked_add(LOCAL_FIXED_LEN as u64)
        .is_none_or(|end| end > length)
    {
        return Err(ZipError::Corrupt(
            "local file header lies past the end of the archive",
        ));
    }
    Ok((method, length))
}

pub(crate) fn locate_raw_member<S: ByteSource + ?Sized>(
    source: &S,
    entry: &RawEntry<'_>,
    verify_local_name: bool,
) -> Result<MemberLocation, ZipError> {
    let (method, length) = check_member_entry(source, entry)?;
    if verify_local_name {
        if entry
            .header_offset
            .checked_add(LOCAL_FIXED_LEN as u64 + entry.name.len() as u64)
            .is_none_or(|end| end > length)
        {
            return Err(ZipError::Corrupt(
                "local file header lies past the end of the archive",
            ));
        }
        let mut buf = vec![0_u8; LOCAL_FIXED_LEN + entry.name.len()];
        read_exact_at(source, entry.header_offset, &mut buf)
            .map_err(|error| ZipError::from_io(error, "local file header"))?;
        let header: &[u8; LOCAL_FIXED_LEN] = buf[..LOCAL_FIXED_LEN]
            .try_into()
            .expect("header slice is 30 bytes");
        let location = local_location(header, entry, method, length)?;
        let local_name_len = usize::from(u16::from_le_bytes([header[26], header[27]]));
        if local_name_len != entry.name.len() || &buf[LOCAL_FIXED_LEN..] != entry.name {
            return Err(ZipError::Corrupt("local and central file names differ"));
        }
        return Ok(location);
    }
    let mut header = [0_u8; LOCAL_FIXED_LEN];
    read_exact_at(source, entry.header_offset, &mut header)
        .map_err(|error| ZipError::from_io(error, "local file header"))?;
    local_location(&header, entry, method, length)
}

pub(crate) fn open_raw_member_in_blocks<'s, S: ByteSource + ?Sized>(
    source: &'s S,
    entry: &RawEntry<'_>,
    block: usize,
    verify_local_name: bool,
) -> Result<MemberReader<'s, S>, ZipError> {
    let (method, length) = check_member_entry(source, entry)?;
    let (location, stored) = if source.seek_class() == SeekClass::Sequential {
        // Every read costs a round trip, so the local header arrives with
        // the first block of data instead of costing a read of its own.
        let expected_end = (LOCAL_FIXED_LEN as u64 + entry.name.len() as u64 + LOCAL_EXTRA_SLACK)
            .checked_add(entry.compressed_size)
            .and_then(|span| entry.header_offset.checked_add(span))
            .map_or(length, |end| end.min(length));
        let mut blocks = Blocks::new(source, block.max(1), entry.header_offset, expected_end);
        let mut header = [0_u8; LOCAL_FIXED_LEN];
        blocks
            .read_exact(&mut header)
            .map_err(|error| ZipError::from_io(error, "local file header"))?;
        let location = local_location(&header, entry, method, length)?;
        if verify_local_name {
            let local_name_len = usize::from(u16::from_le_bytes([header[26], header[27]]));
            if local_name_len != entry.name.len() {
                return Err(ZipError::Corrupt("local and central file names differ"));
            }
            let mut local_name = vec![0_u8; local_name_len];
            blocks
                .read_exact(&mut local_name)
                .map_err(|error| ZipError::from_io(error, "local file header"))?;
            if local_name != entry.name {
                return Err(ZipError::Corrupt("local and central file names differ"));
            }
        }
        blocks.narrow(
            location.data_offset,
            location.data_offset + location.compressed_size,
        );
        (location, Stored::Blocks(blocks))
    } else {
        let location = locate_raw_member(source, entry, verify_local_name)?;
        let window = Window::new(source, location.data_offset, location.compressed_size)
            .map_err(|error| ZipError::from_io(error, "member data"))?;
        (location, Stored::Cursor(ReadAtCursor::new(window)))
    };
    let body = match location.method {
        Method::Stored => Body::Stored(stored),
        Method::Deflate => Body::Deflate(Box::new(DeflateDecoder::new(BufReader::with_capacity(
            COMPRESSED_BUFFER,
            TagSource(stored),
        )))),
    };
    Ok(MemberReader {
        body,
        hasher: Hasher::new(),
        produced: 0,
        expected_size: location.uncompressed_size,
        expected_crc: entry.crc32,
        state: State::Reading,
    })
}

type Compressed<'s, S> = DeflateDecoder<BufReader<TagSource<Stored<'s, S>>>>;

/// Validates a local header against its directory entry and the source
/// length, and returns where the member's data lies.
fn local_location(
    header: &[u8; LOCAL_FIXED_LEN],
    entry: &RawEntry<'_>,
    method: Method,
    length: u64,
) -> Result<MemberLocation, ZipError> {
    if header[..4] != LOCAL_SIGNATURE {
        return Err(ZipError::Corrupt("local file header signature missing"));
    }
    let local_flags = u16::from_le_bytes([header[6], header[7]]);
    if (local_flags & ((1 << 0) | (1 << 6))) != 0 {
        return Err(ZipError::PasswordRequired);
    }
    if u16::from_le_bytes([header[8], header[9]]) != entry.method {
        return Err(ZipError::Corrupt("local and central methods differ"));
    }
    let name_len = u64::from(u16::from_le_bytes([header[26], header[27]]));
    let extra_len = u64::from(u16::from_le_bytes([header[28], header[29]]));
    let data_end = entry
        .header_offset
        .checked_add(LOCAL_FIXED_LEN as u64 + name_len + extra_len)
        .and_then(|data_offset| {
            data_offset
                .checked_add(entry.compressed_size)
                .map(|end| (data_offset, end))
        });
    let Some((data_offset, _)) = data_end.filter(|&(_, end)| end <= length) else {
        return Err(ZipError::Corrupt(
            "member data lies past the end of the archive",
        ));
    };
    Ok(MemberLocation {
        data_offset,
        compressed_size: entry.compressed_size,
        uncompressed_size: entry.uncompressed_size,
        method,
    })
}

enum Body<'s, S: ?Sized> {
    Stored(Stored<'s, S>),
    // Boxed: with flate2's zlib-rs backend, which the PDF provider's hayro
    // enables for the whole workspace, the decoder is a few hundred bytes.
    Deflate(Box<Compressed<'s, S>>),
}

/// The stored bytes of a member, as the source's seek class reads them best.
enum Stored<'s, S: ?Sized> {
    /// Each read asks the source for what the caller asked.
    Cursor(ReadAtCursor<Window<&'s S>>),
    /// Reads of one block each, from the local header on.
    Blocks(Blocks<'s, S>),
}

impl<S: ByteSource + ?Sized> Read for Stored<'_, S> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Cursor(cursor) => cursor.read(buf),
            Self::Blocks(blocks) => blocks.read(buf),
        }
    }
}

/// A span of the source read in fixed blocks, each one read of the source. Started at a member's local header, the header and the start
/// of the data arrive together, and later blocks keep that grid whatever
/// sizes the caller reads in.
struct Blocks<'s, S: ?Sized> {
    source: &'s S,
    /// Bytes per read.
    size: usize,
    block: Vec<u8>,
    /// Source offset of `block[0]`.
    block_start: u64,
    /// Bytes of `block` already returned.
    used: usize,
    /// Source offset where the span ends.
    end: u64,
}

impl<'s, S: ByteSource + ?Sized> Blocks<'s, S> {
    const fn new(source: &'s S, size: usize, start: u64, end: u64) -> Self {
        Self {
            source,
            size,
            block: Vec::new(),
            block_start: start,
            used: 0,
            end,
        }
    }

    /// Continues at `start`, no earlier than the bytes already returned, and
    /// ends at `end`. Buffered bytes outside the new span are dropped unread;
    /// a gap past the buffer is skipped without reading it.
    fn narrow(&mut self, start: u64, end: u64) {
        let buffered_end = self.block_start + self.block.len() as u64;
        if start <= buffered_end {
            self.used = usize::try_from(start - self.block_start).expect("within one block");
        } else {
            self.block.clear();
            self.block_start = start;
            self.used = 0;
        }
        let keep = usize::try_from(end.saturating_sub(self.block_start)).unwrap_or(usize::MAX);
        self.block.truncate(keep);
        self.end = end;
    }
}

impl<S: ByteSource + ?Sized> Read for Blocks<'_, S> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.used == self.block.len() {
            let next = self.block_start + self.block.len() as u64;
            let take = usize::try_from(self.end.saturating_sub(next))
                .map_or(self.size, |left| left.min(self.size));
            // An empty block at `next` keeps a failed read repeatable.
            self.block_start = next;
            self.block.clear();
            self.used = 0;
            if take == 0 {
                return Ok(0);
            }
            self.block.resize(take, 0);
            match self.source.read_at(next, &mut self.block) {
                Ok(count) => self.block.truncate(count),
                Err(error) => {
                    self.block.clear();
                    return Err(error);
                }
            }
        }
        let count = buf.len().min(self.block.len() - self.used);
        buf[..count].copy_from_slice(&self.block[self.used..self.used + count]);
        self.used += count;
        Ok(count)
    }
}

/// Marks an error as coming from the byte source, not from the decoder above it.
///
/// The kind is kept, so an `Interrupted` is still retried by `read_to_end`;
/// [`decoder_error`] unwraps the original.
#[derive(Debug)]
struct SourceFailure(io::Error);

impl std::fmt::Display for SourceFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

impl std::error::Error for SourceFailure {}

/// Reads the compressed bytes and tags every failure as [`SourceFailure`].
struct TagSource<R>(R);

impl<R: Read> Read for TagSource<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.0
            .read(buf)
            .map_err(|error| io::Error::new(error.kind(), SourceFailure(error)))
    }
}

/// Where a [`MemberReader`] is in its life.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Reading,
    /// The stream ended and its size and checksum matched.
    Done,
    /// The member failed verification; every later read fails too, so a caller
    /// that ignores the error cannot mistake the rest of a damaged member for a
    /// clean end.
    Failed,
}

/// The uncompressed bytes of one member, verified as they are read.
pub struct MemberReader<'s, S: ?Sized> {
    body: Body<'s, S>,
    hasher: Hasher,
    produced: u64,
    expected_size: u64,
    expected_crc: u32,
    state: State,
}

impl<S: ByteSource + ?Sized> MemberReader<'_, S> {
    fn checksum_matches(&self) -> bool {
        self.hasher.clone().finalize() == self.expected_crc
    }

    /// Records a verification failure, which every later read repeats.
    fn corrupt(&mut self, what: &'static str) -> io::Error {
        self.state = State::Failed;
        ZipError::Corrupt(what).into()
    }

    /// One read, without the check of the state [`Read::read`] starts from.
    ///
    /// Only failures created here latch. An error of the byte source passes
    /// through untouched, whatever it carries, because the source may recover
    /// (an interrupted read) or have been cancelled.
    fn step(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        // One byte beyond the declared size is enough to notice an overrun.
        let allowed = self.expected_size - self.produced;
        let want =
            usize::try_from(allowed.saturating_add(1)).map_or(buf.len(), |a| a.min(buf.len()));
        let count = match &mut self.body {
            Body::Stored(reader) => reader.read(&mut buf[..want])?,
            Body::Deflate(reader) => match reader.read(&mut buf[..want]) {
                Ok(count) => count,
                Err(error) => {
                    return Err(match source_failure(error) {
                        Ok(original) => original,
                        Err(()) => self.corrupt("deflate stream is damaged"),
                    });
                }
            },
        };
        if count == 0 {
            if self.produced != self.expected_size {
                return Err(self.corrupt("member is shorter than its directory entry says"));
            }
            if !self.checksum_matches() {
                return Err(self.corrupt("member CRC-32 does not match"));
            }
            self.state = State::Done;
            return Ok(0);
        }
        self.hasher.update(&buf[..count]);
        self.produced += count as u64;
        if self.produced > self.expected_size {
            return Err(self.corrupt("member is longer than its directory entry says"));
        }
        // The checksum is decided the moment the declared size is reached, so a
        // caller that reads exactly that many bytes is told about damage.
        if self.produced == self.expected_size && !self.checksum_matches() {
            return Err(self.corrupt("member CRC-32 does not match"));
        }
        Ok(count)
    }
}

/// Splits an error from the deflate decoder: `Ok` holds the original error if
/// the byte source failed underneath it; `Err` means the decoder's own verdict
/// that the stream is damaged, including a stream that ends inside the
/// member's declared span.
fn source_failure(error: io::Error) -> Result<io::Error, ()> {
    let from_source = error
        .get_ref()
        .is_some_and(|inner| inner.is::<SourceFailure>());
    if !from_source {
        return Err(());
    }
    let payload = error.into_inner().expect("a source failure has a payload");
    Ok(payload
        .downcast::<SourceFailure>()
        .expect("the payload was checked to be a SourceFailure")
        .0)
}

impl<S: ByteSource + ?Sized> Read for MemberReader<'_, S> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self.state {
            State::Done => return Ok(0),
            State::Failed => {
                return Err(ZipError::Corrupt(
                    "an earlier read of this member failed verification",
                )
                .into());
            }
            State::Reading if buf.is_empty() => return Ok(0),
            State::Reading => {}
        }
        self.step(buf)
    }
}

impl<S: ?Sized> std::fmt::Debug for MemberReader<'_, S> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MemberReader")
            .field("produced", &self.produced)
            .field("expected_size", &self.expected_size)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use crate::{
        DEFAULT_INDEX_BUDGET, ZipError, ZipIndex,
        builder::{MemberSpec, Zip64, ZipBuilder},
    };

    #[test]
    fn locate_member_rejects_local_encryption_flags_when_central_flag_is_clear() {
        for flag_bit in [0_u16, 6_u16] {
            let mut builder = ZipBuilder::new(Cursor::new(Vec::new()));
            builder
                .add(MemberSpec::stored(b"secret.zip"), b"ciphertext")
                .unwrap();
            let mut zip = builder.finish(b"", Zip64::Auto).unwrap().into_inner();
            // Patch ONLY the local file header's general-purpose bit flags (bytes 6..8)
            // while leaving the central directory entry's encryption flag cleared.
            let local_flags = u16::from_le_bytes([zip[6], zip[7]]) | (1 << flag_bit);
            zip[6..8].copy_from_slice(&local_flags.to_le_bytes());

            let index = ZipIndex::open(&zip, DEFAULT_INDEX_BUDGET).unwrap();
            assert!(!index.get(0).unwrap().is_encrypted());
            let err = index.locate_member(&zip, 0).unwrap_err();
            assert!(
                matches!(err, ZipError::PasswordRequired),
                "local flag bit {flag_bit} must fail with PasswordRequired, got {err:?}"
            );
        }
    }
}
