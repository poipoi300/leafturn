use crate::error::ZipError;
use crate::index::ZipIndex;
use crc32fast::Hasher;
use flate2::read::DeflateDecoder;
use lt_source::{ByteSource, ReadAtCursor, Window, read_exact_at};
use std::io::{self, BufReader, Read};

const LOCAL_SIGNATURE: [u8; 4] = *b"PK\x03\x04";
const LOCAL_FIXED_LEN: usize = 30;
const COMPRESSED_BUFFER: usize = 64 * 1024;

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
        let entry = view.entry;
        if view.is_encrypted() || entry.method == 99 {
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
        let mut header = [0_u8; LOCAL_FIXED_LEN];
        read_exact_at(source, entry.header_offset, &mut header)
            .map_err(|error| ZipError::from_io(error, "local file header"))?;
        if header[..4] != LOCAL_SIGNATURE {
            return Err(ZipError::Corrupt("local file header signature missing"));
        }
        if u16::from_le_bytes([header[8], header[9]]) != entry.method {
            return Err(ZipError::Corrupt("local and central methods differ"));
        }
        let name_len = u64::from(u16::from_le_bytes([header[26], header[27]]));
        let extra_len = u64::from(u16::from_le_bytes([header[28], header[29]]));
        let data_offset = entry.header_offset + LOCAL_FIXED_LEN as u64 + name_len + extra_len;
        let length = source
            .len()
            .ok_or_else(|| ZipError::Unsupported("ZIP needs a source of known length".into()))?;
        if data_offset
            .checked_add(entry.compressed_size)
            .is_none_or(|end| end > length)
        {
            return Err(ZipError::Corrupt(
                "member data lies past the end of the archive",
            ));
        }
        Ok(MemberLocation {
            data_offset,
            compressed_size: entry.compressed_size,
            uncompressed_size: entry.uncompressed_size,
            method,
        })
    }

    /// Opens entry `ordinal` as a reader of its uncompressed bytes.
    ///
    /// The reader refuses to produce more than the directory's uncompressed
    /// size and, at the end of the stream, checks the size and CRC-32. A
    /// consumer that stops early has not verified the member. Failures
    /// surface as `io::Error`; [`ZipError::from_member_io`] recovers the cause.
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
        let location = self.locate_member(source, ordinal)?;
        let crc32 = self
            .get(ordinal)
            .expect("ordinal is within the index")
            .entry
            .crc32;
        let stored = Window::new(source, location.data_offset, location.compressed_size)
            .map_err(|error| ZipError::from_io(error, "member data"))?;
        let cursor = ReadAtCursor::new(stored);
        let body = match location.method {
            Method::Stored => Body::Stored(cursor),
            Method::Deflate => Body::Deflate(DeflateDecoder::new(BufReader::with_capacity(
                COMPRESSED_BUFFER,
                cursor,
            ))),
        };
        Ok(MemberReader {
            body,
            hasher: Hasher::new(),
            produced: 0,
            expected_size: location.uncompressed_size,
            expected_crc: crc32,
            finished: false,
        })
    }
}

enum Body<'s, S: ?Sized> {
    Stored(ReadAtCursor<Window<&'s S>>),
    Deflate(DeflateDecoder<BufReader<ReadAtCursor<Window<&'s S>>>>),
}

/// The uncompressed bytes of one member, verified as they are read.
pub struct MemberReader<'s, S: ?Sized> {
    body: Body<'s, S>,
    hasher: Hasher,
    produced: u64,
    expected_size: u64,
    expected_crc: u32,
    finished: bool,
}

impl<S: ByteSource + ?Sized> MemberReader<'_, S> {
    /// Checks the totals once the stream has ended.
    fn verify(&mut self) -> Result<(), ZipError> {
        self.finished = true;
        if self.produced != self.expected_size {
            return Err(ZipError::Corrupt(
                "member is shorter than its directory entry says",
            ));
        }
        if self.hasher.clone().finalize() != self.expected_crc {
            return Err(ZipError::Corrupt("member CRC-32 does not match"));
        }
        Ok(())
    }
}

impl<S: ByteSource + ?Sized> Read for MemberReader<'_, S> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() || self.finished {
            return Ok(0);
        }
        // One byte beyond the declared size is enough to notice an overrun.
        let allowed = self.expected_size - self.produced;
        let want =
            usize::try_from(allowed.saturating_add(1)).map_or(buf.len(), |a| a.min(buf.len()));
        let count = match &mut self.body {
            Body::Stored(reader) => reader.read(&mut buf[..want])?,
            Body::Deflate(reader) => reader.read(&mut buf[..want])?,
        };
        if count == 0 {
            self.verify()?;
            return Ok(0);
        }
        self.hasher.update(&buf[..count]);
        self.produced += count as u64;
        if self.produced > self.expected_size {
            self.finished = true;
            return Err(ZipError::Corrupt("member is longer than its directory entry says").into());
        }
        Ok(count)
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
