//! The provider traits mirrored from `interface provider`, `source` and `output`.
//!
//! WIT resources become trait objects: `session` is [`Session`] (dropping it
//! closes the session), `byte-source` is [`ByteSource`] and `frame-sink` is
//! [`FrameSink`]. Adapters may fail where a WIT function cannot (a trapped
//! guest, a dead worker), so `info` is cached at load and `probe` returns a
//! `Result`.

use crate::document::{OutlinePage, PageGeometry, PageView};
use crate::types::{
    DecodeRequest, DecodeTarget, Description, FrameShape, ListPage, ProbeResult, ProviderError,
    ProviderInfo, ReadError,
};

/// The largest `read-at` a provider may request.
pub const MAX_READ_BYTES: u32 = 1 << 20;

/// The largest head passed to `probe`.
pub const MAX_PROBE_HEAD: usize = 64 << 10;

/// Packed input consumed in the restart group of an active member read.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct MemberProgress {
    /// Bytes fetched by the decoder, including buffered input.
    pub packed: u64,
    /// Packed size of the group, or zero when the decoder cannot report it.
    pub total: u64,
}

/// Called during a native archive read. An error tells the reader to stop.
/// Return promptly. The callback runs inside the active request and must not
/// call back into the same worker, including through another handle to it.
pub type MemberCheckpoint<'a> = dyn FnMut(MemberProgress) -> Result<(), ProviderError> + 'a;

/// Host-provided input with bounded positional reads.
///
/// `lt-source` owns the host's real sources behind its own IO-level trait;
/// `lt-format-host::source` adapts sources to this provider-facing one. A
/// worker executor needs an OS descriptor, so sources expose one when they
/// have it.
#[expect(
    clippy::len_without_is_empty,
    reason = "mirrors WIT `len`, which may be unknown"
)]
pub trait ByteSource: Send {
    /// Total length when known.
    fn len(&self) -> Option<u64>;

    /// Reads up to `buf.len()` bytes at `offset`. `buf.len()` must not exceed
    /// [`MAX_READ_BYTES`]. A short read means end of input.
    ///
    /// # Errors
    ///
    /// [`ReadError::TooLarge`] for an oversized buffer, otherwise the
    /// host's failure.
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize, ReadError>;

    /// A read-only descriptor for the same bytes, when the source is backed
    /// by one. Workers receive a duplicate; others never see it.
    #[cfg(unix)]
    fn descriptor(&self) -> Option<std::os::fd::BorrowedFd<'_>> {
        None
    }

    /// A file handle for the same bytes, when the source is backed by one.
    /// The host duplicates it with read-only rights. Positional reads on the
    /// worker can move the file cursor, so this grant is for offset-based I/O.
    #[cfg(windows)]
    fn handle(&self) -> Option<std::os::windows::io::BorrowedHandle<'_>> {
        None
    }
}

/// Host-owned output: `reserve`, then `write_rows`, then `commit`.
pub trait FrameSink {
    /// Declares the output once per decode.
    ///
    /// # Errors
    ///
    /// [`ProviderError::OutputRejected`] or [`ProviderError::LimitExceeded`]
    /// when the shape breaks the request or the budget.
    fn reserve(&mut self, shape: FrameShape) -> Result<(), ProviderError>;

    /// Writes whole, tightly packed rows starting at `first_row`.
    ///
    /// # Errors
    ///
    /// [`ProviderError::OutputRejected`] for a write that is not whole rows
    /// or lies outside the reservation.
    fn write_rows(&mut self, first_row: u32, pixels: &[u8]) -> Result<(), ProviderError>;

    /// Seals the frame.
    ///
    /// # Errors
    ///
    /// [`ProviderError::OutputRejected`] when rows are missing.
    fn commit(&mut self) -> Result<(), ProviderError>;
}

/// A format provider, whatever executes it.
pub trait FormatProvider: Send {
    /// Static identity.
    fn info(&self) -> &ProviderInfo;

    /// Whether native sessions can observe checkpoints during archive reads.
    fn member_checkpoints(&self) -> bool {
        false
    }

    /// Classifies at most [`MAX_PROBE_HEAD`] bytes. Pure: performs no IO;
    /// only logging may happen.
    ///
    /// # Errors
    ///
    /// Only executor failures; a provider that does not recognise the bytes
    /// returns [`ProbeResult::NOT_MINE`].
    fn probe(&mut self, head: &[u8], name_hint: Option<&str>)
    -> Result<ProbeResult, ProviderError>;

    /// Whether the native provider can open a large source without staging
    /// the encoded file in memory. Archive expansion limits still apply.
    fn supports_large_source(&self, _head: &[u8]) -> bool {
        false
    }

    /// Opens a session that owns `source` until it is dropped.
    ///
    /// # Errors
    ///
    /// Typed open failures; [`ProviderError::Unsupported`] lets the host try
    /// the next candidate.
    fn open(&mut self, source: Box<dyn ByteSource>) -> Result<Box<dyn Session>, ProviderError>;
}

/// Native limits for a Cartesian grid up to 512 × 512 samples.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SampledRegionLimits {
    /// Scratch bytes needed by one job.
    pub workspace: u64,
    /// Maximum chunk work for compressed sources.
    pub chunks: Option<RegionChunks>,
}

/// The native chunk geometry and decode limit for one sampled region.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RegionChunks {
    /// Width of each native chunk.
    pub width: u32,
    /// Height of each native chunk.
    pub height: u32,
    /// Number of chunks a job can expand.
    pub count: u64,
}

impl RegionChunks {
    /// Whether these nondecreasing sampling axes fit the chunk budget.
    #[must_use]
    pub fn fits(self, xs: &[u32], ys: &[u32]) -> bool {
        let distinct = |axis: &[u32], step: u32| {
            let mut previous = None;
            axis.iter()
                .filter(|&&coordinate| {
                    let chunk = coordinate / step;
                    previous.replace(chunk) != Some(chunk)
                })
                .count() as u64
        };
        self.width != 0
            && self.height != 0
            && distinct(xs, self.width).saturating_mul(distinct(ys, self.height)) <= self.count
    }
}

/// An open source. Dropping it closes the session.
pub trait Session: Send {
    /// Reports dimensions, frames, pages and decode modes.
    ///
    /// # Errors
    ///
    /// Typed failures.
    fn describe(&mut self) -> Result<Description, ProviderError>;

    /// A native provider's workspace for a particular target. Other executors
    /// use the conservative peak reported by the description.
    fn working_set(&self, _target: DecodeTarget) -> Option<u64> {
        None
    }

    /// Peak workspace for native Cartesian sampling up to 512 × 512 pixels.
    /// Only adapters implementing `decode_samples` advertise this capability.
    fn sampled_region_limits(&self) -> Option<SampledRegionLimits> {
        None
    }

    /// Writes the Cartesian product of these nondecreasing native x and y
    /// sample coordinates. This is a native extension of region decode.
    ///
    /// # Errors
    ///
    /// Returns a typed failure for unsupported sampling, invalid coordinates,
    /// source errors, or output the sink cannot admit.
    fn decode_samples(
        &mut self,
        _xs: &[u32],
        _ys: &[u32],
        _sink: &mut dyn FrameSink,
    ) -> Result<(), ProviderError> {
        Err(ProviderError::Unsupported)
    }

    /// Physical pixel width and height in source coordinates, when provided
    /// by a native decoder. The current component contract assumes square pixels.
    fn pixel_aspect(&self) -> Option<(std::num::NonZeroU32, std::num::NonZeroU32)> {
        None
    }

    /// Writes the requested output into `sink`.
    ///
    /// # Errors
    ///
    /// Typed failures, including any error `sink` returned.
    fn decode(
        &mut self,
        request: &DecodeRequest,
        sink: &mut dyn FrameSink,
    ) -> Result<(), ProviderError>;

    /// How page `index` of a document renders. Documents only: a native
    /// extension (RFC 0160) the component interface does not carry.
    ///
    /// # Errors
    ///
    /// [`ProviderError::Unsupported`] unless the session is a document, and a
    /// typed failure for a page that does not exist or cannot be measured.
    fn page_geometry(&mut self, index: u32) -> Result<PageGeometry, ProviderError> {
        let _ = index;
        Err(ProviderError::Unsupported)
    }

    /// Renders `view.window` of page `view.index` scaled so its longest edge
    /// is `view.edge`. A native extension of region decode that follows zoom.
    ///
    /// # Errors
    ///
    /// [`ProviderError::Unsupported`] unless the session is a document, and
    /// typed failures for a bad view, a source error or output the sink refuses.
    fn decode_view(
        &mut self,
        view: &PageView,
        sink: &mut dyn FrameSink,
    ) -> Result<(), ProviderError> {
        let _ = (view, sink);
        Err(ProviderError::Unsupported)
    }

    /// Lists up to `limit` outline entries starting at `cursor`, in document
    /// order. Documents only; a document without an outline answers with an
    /// empty page.
    ///
    /// # Errors
    ///
    /// [`ProviderError::Unsupported`] unless the session is a document.
    fn outline(&mut self, cursor: u64, limit: u32) -> Result<OutlinePage, ProviderError> {
        let _ = (cursor, limit);
        Err(ProviderError::Unsupported)
    }

    /// Lists up to `limit` members starting at `cursor`; containers only.
    ///
    /// # Errors
    ///
    /// [`ProviderError::Unsupported`] unless the session is a container or
    /// document.
    fn list(&mut self, cursor: u64, limit: u32) -> Result<ListPage, ProviderError> {
        let _ = (cursor, limit);
        Err(ProviderError::Unsupported)
    }

    /// Reads a listed member by token, with a strict cap on unpacked bytes.
    ///
    /// The component executor collects the child source returned by WIT
    /// `open-member` into this bounded result.
    ///
    /// # Errors
    ///
    /// A typed read failure, or `Unsupported` if member reads are unavailable.
    fn read_member(&mut self, token: u64, max_bytes: u32) -> Result<Vec<u8>, ProviderError> {
        let _ = (token, max_bytes);
        Err(ProviderError::Unsupported)
    }

    /// Reads a member with request-scoped progress and cancellation.
    /// Legacy sessions check before calling their ordinary member reader.
    ///
    /// # Errors
    ///
    /// The member-read error or an error from `checkpoint`.
    fn read_member_with(
        &mut self,
        token: u64,
        max_bytes: u32,
        checkpoint: &mut MemberCheckpoint<'_>,
    ) -> Result<Vec<u8>, ProviderError> {
        checkpoint(MemberProgress::default())?;
        self.read_member(token, max_bytes)
    }
}
