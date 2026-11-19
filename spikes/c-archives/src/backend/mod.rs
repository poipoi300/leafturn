//! The candidate archive backends behind one measurement interface.
//!
//! A backend reads only through a shared [`lt_source::ByteSource`], so every
//! measurement sees the same byte counting, progress and cancellation hooks.

#[cfg(feature = "libarchive")]
pub mod libarchive;
pub mod own_zip;
pub mod sevenz;
pub mod zip_crate;

use lt_source::ByteSource;
use std::fmt;
use std::sync::Arc;

/// Bytes handed to a sink per call. Cancellation and progress are checked at
/// this granularity wherever the backend lets them be.
pub const CHUNK: usize = 64 * 1024;

/// One archive entry as a backend reports it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EntryRow {
    /// Position in the archive's own order.
    pub ordinal: u32,
    /// The name as the backend returns it: raw bytes for ZIP backends, UTF-8
    /// for 7z backends, whatever the locale produced for libarchive.
    pub name: Vec<u8>,
    /// Uncompressed size.
    pub size: u64,
    /// Whether the entry is a directory.
    pub is_dir: bool,
}

/// Facts about an opened archive that are not entries.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OpenInfo {
    /// Container format as the backend names it.
    pub format: String,
    /// Whether members share compressed blocks.
    pub solid: bool,
    /// Independently decodable blocks (7z folders); zero for ZIP.
    pub blocks: usize,
    /// Heap bytes the backend says its index uses, when it can say.
    pub resident_hint: Option<usize>,
}

/// Why a backend call failed, in the categories PLAN §6.2 separates.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BackendError {
    /// The cancel token fired.
    Cancelled,
    /// The container or method is not supported.
    Unsupported(String),
    /// The archive is damaged.
    Corrupt(String),
    /// A resource limit stopped the work.
    Limit(String),
    /// Anything else, including IO failures.
    Other(String),
}

impl BackendError {
    /// A short stable label for results files.
    pub fn category(&self) -> &'static str {
        match self {
            Self::Cancelled => "cancelled",
            Self::Unsupported(_) => "unsupported",
            Self::Corrupt(_) => "corrupt",
            Self::Limit(_) => "limit",
            Self::Other(_) => "other",
        }
    }

    /// The message without its category.
    pub fn message(&self) -> &str {
        match self {
            Self::Cancelled => "cancelled",
            Self::Unsupported(text)
            | Self::Corrupt(text)
            | Self::Limit(text)
            | Self::Other(text) => text,
        }
    }
}

impl fmt::Display for BackendError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.category(), self.message())
    }
}

impl std::error::Error for BackendError {}

/// Receives extracted bytes and says when to stop.
pub trait Sink {
    /// Checked between chunks; `true` ends the extraction with
    /// [`BackendError::Cancelled`].
    fn cancelled(&self) -> bool;
    /// A chunk of a requested member, in member order.
    fn data(&mut self, ordinal: u32, chunk: &[u8]);
    /// Bytes of an unrequested member that had to be decoded to reach a later one.
    fn discarded(&mut self, ordinal: u32, bytes: u64);
}

/// An opened archive: the entry index, ready for extraction.
pub trait Opened {
    /// Entries, directories included.
    fn len(&self) -> usize;
    /// Whether the archive has no entries.
    fn is_empty(&self) -> bool {
        self.len() == 0
    }
    /// Entry `ordinal` in archive order, or `None` past the end.
    fn entry(&mut self, ordinal: u32) -> Option<EntryRow>;
    /// Format facts.
    fn info(&self) -> OpenInfo;
    /// Delivers the `wanted` members (ascending, distinct ordinals) to `sink`.
    ///
    /// Solid backends make one forward pass; others read each member directly.
    ///
    /// # Errors
    ///
    /// [`BackendError`], including `Cancelled` when the sink asks to stop.
    fn extract(&mut self, wanted: &[u32], sink: &mut dyn Sink) -> Result<(), BackendError>;
}

/// A way of opening archives.
pub trait Backend: Send + Sync {
    /// Stable identifier used in results.
    fn id(&self) -> &'static str;
    /// Parses the archive index.
    ///
    /// # Errors
    ///
    /// [`BackendError`] when the source is not an archive this backend reads.
    fn open(&self, source: Arc<dyn ByteSource>) -> Result<Box<dyn Opened>, BackendError>;
}

/// Reads `reader` to its end in [`CHUNK`]-sized pieces, checking for
/// cancellation before each, and returns the byte count.
///
/// # Errors
///
/// `Cancelled` when the sink asks to stop, or the reader's error mapped by `map`.
pub fn pump<R: std::io::Read>(
    reader: &mut R,
    sink: &mut dyn Sink,
    mut deliver: impl FnMut(&mut dyn Sink, &[u8]),
    map: impl Fn(std::io::Error) -> BackendError,
) -> Result<u64, BackendError> {
    let mut buffer = vec![0_u8; CHUNK];
    let mut total = 0_u64;
    loop {
        if sink.cancelled() {
            return Err(BackendError::Cancelled);
        }
        let count = reader.read(&mut buffer).map_err(&map)?;
        if count == 0 {
            return Ok(total);
        }
        total += count as u64;
        deliver(sink, &buffer[..count]);
    }
}

/// Maps an IO error to a [`BackendError`], recognising source cancellation.
pub fn io_error(error: &std::io::Error) -> BackendError {
    if lt_source::is_cancelled(error) {
        BackendError::Cancelled
    } else if error.kind() == std::io::ErrorKind::UnexpectedEof {
        BackendError::Corrupt(format!("truncated: {error}"))
    } else if error.kind() == std::io::ErrorKind::InvalidData {
        BackendError::Corrupt(error.to_string())
    } else {
        BackendError::Other(error.to_string())
    }
}

#[cfg(test)]
pub(crate) mod testing {
    use super::*;
    use lt_source::CancelToken;

    /// A sink that keeps what it is given.
    pub struct Collect {
        pub members: Vec<(u32, Vec<u8>)>,
        pub discarded: Vec<(u32, u64)>,
        pub cancel: CancelToken,
        pub cancel_after_chunks: Option<usize>,
        chunks: usize,
    }

    impl Collect {
        pub fn new() -> Self {
            Self {
                members: Vec::new(),
                discarded: Vec::new(),
                cancel: CancelToken::new(),
                cancel_after_chunks: None,
                chunks: 0,
            }
        }

        pub fn bytes_of(&self, ordinal: u32) -> Vec<u8> {
            self.members
                .iter()
                .filter(|(o, _)| *o == ordinal)
                .flat_map(|(_, bytes)| bytes.iter().copied())
                .collect()
        }
    }

    impl Sink for Collect {
        fn cancelled(&self) -> bool {
            self.cancel.is_cancelled()
        }

        fn data(&mut self, ordinal: u32, chunk: &[u8]) {
            self.members.push((ordinal, chunk.to_vec()));
            self.chunks += 1;
            if self.cancel_after_chunks == Some(self.chunks) {
                self.cancel.cancel();
            }
        }

        fn discarded(&mut self, ordinal: u32, bytes: u64) {
            self.discarded.push((ordinal, bytes));
        }
    }

    #[test]
    fn errors_name_their_category_and_message() {
        let error = BackendError::Corrupt("bad".into());
        assert_eq!(error.category(), "corrupt");
        assert_eq!(error.to_string(), "corrupt: bad");
        assert_eq!(BackendError::Cancelled.message(), "cancelled");
        for (error, category) in [
            (BackendError::Unsupported(String::new()), "unsupported"),
            (BackendError::Limit(String::new()), "limit"),
            (BackendError::Other(String::new()), "other"),
        ] {
            assert_eq!(error.category(), category);
        }
    }

    #[test]
    fn io_errors_are_classified_by_kind() {
        use std::io::{Error, ErrorKind};
        assert!(matches!(
            io_error(&Error::from(ErrorKind::UnexpectedEof)),
            BackendError::Corrupt(_)
        ));
        assert!(matches!(
            io_error(&Error::from(ErrorKind::InvalidData)),
            BackendError::Corrupt(_)
        ));
        assert!(matches!(
            io_error(&Error::from(ErrorKind::NotFound)),
            BackendError::Other(_)
        ));
        let token = CancelToken::new();
        token.cancel();
        let cancelled = lt_source::CancellableSource::new(Vec::<u8>::new(), token);
        let error = lt_source::ByteSource::read_at(&cancelled, 0, &mut [0]).unwrap_err();
        assert!(matches!(io_error(&error), BackendError::Cancelled));
    }

    #[test]
    fn pump_stops_between_chunks_when_cancelled() {
        let data = vec![1_u8; CHUNK * 3];
        let mut sink = Collect::new();
        sink.cancel_after_chunks = Some(1);
        let mut reader = std::io::Cursor::new(data);
        let result = pump(
            &mut reader,
            &mut sink,
            |sink, chunk| sink.data(0, chunk),
            |e| io_error(&e),
        );
        assert_eq!(result, Err(BackendError::Cancelled));
        assert_eq!(sink.members.len(), 1);
    }

    #[test]
    fn pump_returns_the_total_when_not_cancelled() {
        let mut sink = Collect::new();
        let mut reader = std::io::Cursor::new(vec![2_u8; CHUNK + 5]);
        let total = pump(
            &mut reader,
            &mut sink,
            |sink, chunk| sink.data(7, chunk),
            |e| io_error(&e),
        )
        .unwrap();
        assert_eq!(total, (CHUNK + 5) as u64);
        assert_eq!(sink.bytes_of(7).len(), CHUNK + 5);
    }
}
