use std::{
    io::Read as _,
    num::NonZeroU32,
    sync::atomic::{AtomicBool, Ordering},
};

use lt_format_api::{
    AlphaMode, ByteSource, DecodeRequest, DecodeTarget, Description, ExpectedSize, Frame, FrameBuf,
    FrameShape, FrameSink, Limit, MemberProgress, OutputContract, PixelFormat, ReadError,
    SampledRegionLimits,
};
use lt_provider_zip::{MemberReader, SeekEntry, SeekPath, ZipError, ZipIndex, ZipProvider};

use crate::source::HeldMemberKey;

use super::solid_spool::SolidSpool;
use super::*;
use crate::{animation::Container, registry::Candidate, source::MemorySource, still::StillPolicy};

/// Positionally addressed local stills may exceed the archive expansion cap.
pub const LOCAL_STILL_BYTES: u64 = 8 << 30;
const FRAME_BYTES: u64 = 64 << 20;
const WORKING_BYTES: u64 = 128 << 20;
const PREVIEW_EDGE: u32 = 1024;
/// The longest edge of a full-size decode.
const FULL_EDGE: u32 = 16_384;
/// Pixels in the largest frame the host accepts: 64 MiB of `Rgba8`.
const FRAME_PIXELS: u64 = FRAME_BYTES / 4;

/// Bytes of the largest decoded frame the host accepts in `format`: 64 MiB,
/// or 16 Mi pixels when a deeper format needs more bytes for the same
/// image, so a 16-bit photo is not refused where its 8-bit twin opens.
#[must_use]
pub const fn frame_limit(format: PixelFormat) -> u64 {
    let pixels = FRAME_PIXELS * format.bytes_per_pixel() as u64;
    if pixels > FRAME_BYTES {
        pixels
    } else {
        FRAME_BYTES
    }
}

/// Bytes of the largest preview frame: 1024 pixels square in `Rgba16`.
pub const PREVIEW_FRAME_BYTES: u64 =
    PREVIEW_EDGE as u64 * PREVIEW_EDGE as u64 * PixelFormat::Rgba16.bytes_per_pixel() as u64;

pub(super) const ARCHIVE_CHUNK: usize = 64 << 10;

/// Output requested by the reader.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DecodeQuality {
    /// At most 1024 pixels on the longest edge.
    Preview,
    /// Native pixels, subject to the reader's source size policy.
    Detail,
    /// Vector render at the requested longest edge, capped by the host's edge
    /// and frame-byte limits. Non-vector pages decode at [`Self::Detail`].
    Scaled(u32),
}

/// Input credit for the admitted job, evaluated after a bounded signature
/// probe has selected a candidate and before opening its decoder.
#[derive(Clone, Copy)]
pub struct CodecInputBudget {
    /// Input bytes held by the current lease.
    pub reserved: u64,
    /// Uses the candidate ID and bounded signature to estimate input bytes.
    pub required: fn(&str, &[u8], u64, bool) -> u64,
}

/// Limits passed from the admitted job to the host and provider.
#[derive(Clone, Copy)]
pub struct DecodeBudget {
    /// Maximum encoded source size.
    pub input: u64,
    /// Provider-open estimate, if this input is governed by the scheduler.
    pub codec_input: Option<CodecInputBudget>,
    /// Provider working set and any temporary full-size preview pixels.
    pub scratch: u64,
    /// Maximum decoded frame allocation for the requested output.
    pub frame: u64,
    /// Store a full-size `Rgba16` frame as `Rgba8`, rounding its rows as
    /// they arrive, so `frame` need cover only 4 bytes a pixel. A preview,
    /// a vector render and a page no deeper than 8 bits decode as they are.
    pub narrow: bool,
}

impl Default for DecodeBudget {
    fn default() -> Self {
        Self {
            input: LOCAL_STILL_BYTES,
            codec_input: None,
            scratch: WORKING_BYTES,
            frame: frame_limit(PixelFormat::Rgba16),
            narrow: false,
        }
    }
}

/// Native sample capability measured while opening the page's preview.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RegionDecode {
    /// Native dimensions before the reader's source size policy and orientation.
    pub size: (u32, u32),
    /// Work and memory limits for one gutter-padded sprite.
    pub limits: SampledRegionLimits,
    orientation: u8,
    format: PixelFormat,
    alpha: AlphaMode,
    provider: String,
}

impl RegionDecode {
    /// Pixel format of the sampled sprites.
    #[must_use]
    pub const fn format(&self) -> PixelFormat {
        self.format
    }

    fn describe(
        candidate: &Candidate,
        still: &dyn Session,
        description: &Description,
    ) -> Option<Self> {
        if !description.modes.region
            || !matches!(description.format, PixelFormat::Rgba8 | PixelFormat::Rgba16)
        {
            return None;
        }
        Some(Self {
            size: (description.width, description.height),
            limits: still.sampled_region_limits()?,
            orientation: description.orientation,
            format: description.format,
            alpha: description.alpha,
            provider: candidate.id.clone(),
        })
    }
}

/// The member of a built-in ZIP that a page reads.
enum ZipMember {
    /// A row of the book's directory index.
    Slot { index: Arc<ZipIndex>, slot: usize },
    /// An entry found by bounded directory windows, before the listing named it.
    Sought(Box<SeekEntry>),
}

impl ZipMember {
    /// Central-directory identity of this member for holding refused bytes.
    fn held_key(&self) -> HeldMemberKey {
        match self {
            Self::Slot { index, slot } => {
                let entry = index.get(*slot).expect("slot is within the index").entry;
                HeldMemberKey {
                    header_offset: entry.header_offset,
                    flags: entry.flags,
                    method: entry.method,
                    crc32: entry.crc32,
                    compressed_size: entry.compressed_size,
                    uncompressed_size: entry.uncompressed_size,
                    raw_name: Arc::from(entry.name),
                    local_name_verified: false,
                }
            }
            Self::Sought(entry) => HeldMemberKey {
                header_offset: entry.header_offset,
                flags: entry.flags,
                method: entry.method,
                crc32: entry.crc32,
                compressed_size: entry.compressed_size,
                uncompressed_size: entry.uncompressed_size,
                raw_name: Arc::from(entry.name.as_slice()),
                local_name_verified: entry.path() == SeekPath::Windowed,
            },
        }
    }

    fn open_in_blocks<'s, S: lt_source::ByteSource + ?Sized>(
        &self,
        source: &'s S,
        block: usize,
    ) -> Result<MemberReader<'s, S>, ZipError> {
        match self {
            Self::Slot { index, slot } => index.open_member_in_blocks(source, *slot, block),
            Self::Sought(entry) => entry.open_member_in_blocks(source, block),
        }
    }
}

enum Input {
    Zip {
        source: Arc<FileSource>,
        member: ZipMember,
    },
    Archive {
        source: Arc<FileSource>,
        session: Arc<Mutex<Box<dyn Session>>>,
        token: u64,
        zip_fallback: Arc<ZipFallbackIndex>,
        raw_name: Arc<[u8]>,
        solid: Option<Arc<SolidSpool>>,
    },
    Folder {
        snapshot: Arc<FolderSnapshot>,
        slot: usize,
    },
    Loose(Arc<FileSource>),
    Nested {
        book: Arc<nested::NestedBook>,
        page_index: usize,
    },
}

/// Why a video page's player did not start.
#[cfg(target_os = "linux")]
#[derive(Debug, thiserror::Error)]
pub enum VideoStartError {
    /// The page's file or member changed, went missing or could not be read.
    #[error(transparent)]
    Source(#[from] BookError),
    /// The media worker did not start, confine itself or open the media.
    #[error(transparent)]
    Stream(#[from] crate::stream::StreamError),
}

/// Immutable, revision-scoped read capability for one still page.
pub struct PageDecode {
    root: RootLocator,
    input: Input,
    member: Option<DecodeMember>,
    size: u64,
    name: String,
}

impl PageDecode {
    pub(super) fn from_page(root: &RootLocator, contents: &Contents, page: &Page) -> Self {
        let (input, root, member, size) = match contents {
            Contents::Folder(snapshot) => {
                let slot = usize::try_from(page.member).expect("folder member is a snapshot slot");
                let file = &snapshot.files()[slot];
                let stamp = file.stamp();
                (
                    Input::Folder {
                        snapshot: Arc::clone(snapshot),
                        slot,
                    },
                    RootLocator {
                        path: root.path.join(file.relative()),
                        stamp,
                    },
                    None,
                    stamp.size,
                )
            }
            Contents::Loose(source) => (
                Input::Loose(Arc::clone(source)),
                root.clone(),
                None,
                root.stamp.size,
            ),
            Contents::Archive {
                session,
                source,
                provider,
                zip_fallback,
                solid,
            } => {
                let PageEvidence::Member { size, .. } = page.locator.evidence else {
                    unreachable!("archive entry has member evidence");
                };
                let PageSelector::Member { ref raw_name, .. } = page.locator.selector else {
                    unreachable!("archive entry has member selector");
                };
                (
                    Input::Archive {
                        source: Arc::clone(source),
                        session: Arc::clone(session),
                        token: page.member,
                        zip_fallback: Arc::clone(zip_fallback),
                        raw_name: Arc::clone(raw_name),
                        solid: page.spoolable.then(|| Arc::clone(solid)),
                    },
                    root.clone(),
                    Some(DecodeMember::Provider {
                        provider: Arc::clone(provider),
                        occurrence: page.locator.selector.clone(),
                    }),
                    size.unwrap_or(u64::from(MEMBER_BYTES)),
                )
            }
            Contents::Nested(book) => {
                let page_index =
                    usize::try_from(page.member).expect("nested page index fits usize");
                let info = &book.pages[page_index];
                (
                    Input::Nested {
                        book: Arc::clone(book),
                        page_index,
                    },
                    info.decode_root.clone(),
                    info.decode_member.clone(),
                    info.size,
                )
            }
            Contents::Zip(_) => unreachable!("ZIP supplies its own page capability"),
        };
        Self {
            root,
            input,
            member,
            size,
            name: page.name.clone(),
        }
    }

    pub(super) fn zip(
        root: RootLocator,
        name: String,
        source: Arc<FileSource>,
        index: Arc<ZipIndex>,
        slot: usize,
        size: u64,
    ) -> Self {
        Self {
            root,
            input: Input::Zip {
                source,
                member: ZipMember::Slot { index, slot },
            },
            member: Some(DecodeMember::ZipSlot(slot as u64)),
            size,
            name,
        }
    }

    /// A page of a ZIP found by [`lt_provider_zip::seek_by_name`] as occurrence
    /// `duplicate` of its raw name. Its slot is not known, so it is named by
    /// that occurrence, as a provider names its members.
    pub(super) fn zip_entry(
        root: RootLocator,
        name: String,
        source: Arc<FileSource>,
        entry: SeekEntry,
        duplicate: u32,
    ) -> Self {
        let member = DecodeMember::Provider {
            provider: Arc::from(format!("{}@{}", ZipProvider::ID, ZipProvider::VERSION)),
            occurrence: PageSelector::Member {
                raw_name: Arc::from(entry.name.as_slice()),
                duplicate,
            },
        };
        Self {
            root,
            size: entry.uncompressed_size,
            input: Input::Zip {
                source,
                member: ZipMember::Sought(Box::new(entry)),
            },
            member: Some(member),
            name,
        }
    }

    /// File identity and revision of the image or its containing archive.
    pub const fn root(&self) -> &RootLocator {
        &self.root
    }

    /// Archive member identity, independent of the reading order.
    pub const fn member(&self) -> Option<&DecodeMember> {
        self.member.as_ref()
    }

    /// Source name also used as the provider's probe hint.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Upper bound on encoded bytes admitted for the page.
    pub const fn encoded_bytes(&self) -> u64 {
        self.size
    }

    /// Opens the exact revision used for the poster as a timed stream source.
    ///
    /// # Errors
    /// The source changed, its ZIP member exceeds the spool cap, playback
    /// was cancelled, or this book has no supported stream source.
    #[cfg(target_os = "linux")]
    pub fn video_stream_source(
        &self,
        cancelled: &AtomicBool,
    ) -> Result<crate::stream::StreamSource, BookError> {
        use crate::stream::StreamSource;

        check_cancel(cancelled)?;
        let name = Some(self.name.clone());
        let result = match &self.input {
            Input::Folder { snapshot, slot } => {
                let file = snapshot.open(*slot)?;
                StreamSource::from_span(
                    file.descriptor().try_clone_to_owned()?.into(),
                    0,
                    self.size,
                    name,
                )?
            }
            Input::Loose(file) => {
                self.validate()?;
                let fd = file.descriptor().expect("a file source has a descriptor");
                StreamSource::from_span(fd.try_clone_to_owned()?.into(), 0, self.size, name)?
            }
            Input::Zip { source, member } => {
                self.validate()?;
                let guarded = FlagSource {
                    inner: source.local(),
                    cancelled,
                };
                let location = match member {
                    ZipMember::Slot { index, slot } => index.locate_member(&guarded, *slot)?,
                    ZipMember::Sought(entry) => entry.locate_member(&guarded)?,
                };
                match location.method {
                    lt_provider_zip::Method::Stored => {
                        let fd = source.descriptor().expect("a file source has a descriptor");
                        StreamSource::from_span(
                            fd.try_clone_to_owned()?.into(),
                            location.data_offset,
                            location.uncompressed_size,
                            name,
                        )?
                    }
                    lt_provider_zip::Method::Deflate => {
                        let cap = u64::from(MEMBER_BYTES);
                        if location.uncompressed_size > cap {
                            return Err(ProviderError::LimitExceeded(Limit::OutputBytes).into());
                        }
                        let reader = member.open_in_blocks(&guarded, ARCHIVE_CHUNK)?;
                        crate::media::spool_reader(reader, name, cap)?
                    }
                }
            }
            Input::Archive { .. } | Input::Nested { .. } => {
                return Err(ProviderError::Unsupported.into());
            }
        };
        check_cancel(cancelled)?;
        self.validate()?;
        Ok(result)
    }

    /// Starts the reader's player for this page: the media worker at
    /// `program` confined, the poster's revision opened and described, and
    /// nothing bound. `cancel` stops the source preparation and wakes the
    /// worker handshake, so a page left while starting gives up at once.
    ///
    /// # Errors
    ///
    /// The source failed as [`Self::video_stream_source`] does, or the
    /// worker did not start, confine itself or open the media.
    #[cfg(target_os = "linux")]
    pub fn prepare_video(
        &self,
        program: std::path::PathBuf,
        cancel: &crate::stream::StreamCancel,
    ) -> Result<crate::stream::PreparedStream, VideoStartError> {
        let source = self.video_stream_source(cancel.flag())?;
        let spec = crate::stream::StreamSpec::player(program);
        Ok(crate::stream::PreparedStream::start_with_cancel(
            &spec,
            &source,
            Some(cancel),
        )?)
    }

    /// The saved-revision identity of a built-in ZIP member.
    #[must_use]
    pub fn zip_evidence(&self) -> Option<PageEvidence> {
        let Input::Zip { member, .. } = &self.input else {
            return None;
        };
        let key = member.held_key();
        Some(PageEvidence::ZipMember {
            size: key.uncompressed_size,
            header_offset: key.header_offset,
            crc32: key.crc32,
        })
    }

    /// Whether `self` and `other` name the same physical built-in ZIP member
    /// with the same decoded page label, whether obtained from a bounded seek
    /// or the finished directory index.
    #[must_use]
    pub fn same_zip_member(&self, other: &Self) -> bool {
        if self.root != other.root || self.name != other.name {
            return false;
        }
        match (&self.input, &other.input) {
            (Input::Zip { member: a, .. }, Input::Zip { member: b, .. }) => {
                a.held_key().same_entry(&b.held_key())
            }
            _ => false,
        }
    }

    /// Whether reads for this page share one seek-sensitive resource: the
    /// archive worker's single cursor, or a ZIP on a mount where a distant
    /// read costs a round trip.
    pub fn serial(&self) -> bool {
        match &self.input {
            Input::Archive { .. } => true,
            Input::Zip { source, .. } => source.seek_class() == lt_source::SeekClass::Sequential,
            Input::Folder { .. } | Input::Loose(_) => false,
            Input::Nested { book, page_index } => match &book.pages[*page_index].source {
                nested::NestedPageSource::FolderFile { .. } => false,
                nested::NestedPageSource::ProviderMember { .. } => true,
                nested::NestedPageSource::ZipMember { container, .. } => {
                    match &book.containers[*container] {
                        nested::Container::Zip { source, .. } => {
                            source.seek_class() == lt_source::SeekClass::Sequential
                        }
                        nested::Container::Provider { .. } => true,
                    }
                }
            },
        }
    }

    /// What a watchdog sees of this page's reads, when they cost round trips
    /// and so can stop answering: a ZIP on a network mount, whose reads share
    /// one serial bucket. Other pages have none. A book opened again has a
    /// fresh guard.
    pub fn read_guard(&self) -> Option<Arc<dyn lt_core::read_guard::ReadGuard>> {
        match &self.input {
            Input::Zip { source, .. } => source.read_guard(),
            Input::Nested { book, .. } => book.read_guard(),
            Input::Archive { .. } | Input::Folder { .. } | Input::Loose(_) => None,
        }
    }

    /// Validates this capability against the filesystem before a cache hit
    /// or a decode can be used.
    ///
    /// # Errors
    ///
    /// Returns the source error or a revision mismatch.
    pub fn validate(&self) -> Result<(), BookError> {
        match &self.input {
            Input::Folder { snapshot, slot } => {
                snapshot.open(*slot)?;
                Ok(())
            }
            Input::Zip { source, .. } | Input::Archive { source, .. } | Input::Loose(source) => {
                zip::check_revision(source, &self.root)
            }
            Input::Nested { book, page_index } => match &book.root_backing {
                nested::RootBacking::File(source) => zip::check_revision(source, &book.book_root),
                nested::RootBacking::Folder(snapshot) => match &book.pages[*page_index].source {
                    nested::NestedPageSource::FolderFile { slot } => {
                        snapshot.open(*slot).map_err(map_folder_open_error)?;
                        Ok(())
                    }
                    nested::NestedPageSource::ZipMember { container, .. }
                    | nested::NestedPageSource::ProviderMember { container, .. } => {
                        let slot = book.containers[*container]
                            .folder_slot()
                            .expect("folder-rooted nested container records its folder slot");
                        snapshot.open(slot).map_err(map_folder_open_error)?;
                        Ok(())
                    }
                },
            },
        }
    }

    /// Decodes under the reservation, checking revision and cancellation
    /// around IO and at provider reads and row writes.
    ///
    /// # Errors
    ///
    /// Returns the source, cancellation, provider or budget error.
    pub fn decode(
        &self,
        stills: &mut Registry,
        quality: DecodeQuality,
        budget: DecodeBudget,
        cancelled: Arc<AtomicBool>,
    ) -> Result<DecodedPage, BookError> {
        self.decode_with_member_progress(stills, quality, budget, cancelled, |_| {})
    }

    /// Decodes a page and reports packed input consumed during an archive seek.
    /// A final `None` ends the seek before the image decoder starts.
    ///
    /// # Errors
    ///
    /// Returns the source, cancellation, provider or budget error.
    pub fn decode_with_member_progress(
        &self,
        stills: &mut Registry,
        quality: DecodeQuality,
        budget: DecodeBudget,
        cancelled: Arc<AtomicBool>,
        progress: impl FnMut(Option<MemberProgress>),
    ) -> Result<DecodedPage, BookError> {
        let policy = stills.still_policy.clone();
        self.with_still(stills, budget, &cancelled, progress, |opened, mut still| {
            decode_image(opened, &mut *still, &policy, quality, budget, &cancelled)
        })
    }

    /// Reads a Cartesian grid of native samples using the preview's provider
    /// and limits. The file or archive occurrence is checked around every job.
    ///
    /// # Errors
    ///
    /// Returns source, cancellation, provider, revision or budget failures.
    pub fn decode_samples(
        &self,
        stills: &mut Registry,
        descriptor: &RegionDecode,
        xs: &[u32],
        ys: &[u32],
        budget: DecodeBudget,
        cancelled: &Arc<AtomicBool>,
    ) -> Result<Frame, BookError> {
        self.with_still(
            stills,
            budget,
            cancelled,
            |_| {},
            |opened, mut still| {
                let description = still.describe()?.checked()?;
                if RegionDecode::describe(&opened.candidate, &*still, &description).as_ref()
                    != Some(descriptor)
                {
                    return Err(BookError::Changed);
                }
                check_workspace(descriptor.limits.workspace, budget)?;
                let contract = OutputContract {
                    size: ExpectedSize::Exact {
                        width: u32::try_from(xs.len())
                            .map_err(|_| ProviderError::LimitExceeded(Limit::OutputBytes))?,
                        height: u32::try_from(ys.len())
                            .map_err(|_| ProviderError::LimitExceeded(Limit::OutputBytes))?,
                    },
                    format: description.format,
                    alpha: description.alpha,
                    max_bytes: budget.frame.min(frame_limit(description.format)),
                };
                let mut sink = CancelSink {
                    frame: FrameBuf::new(contract),
                    cancelled,
                };
                still.decode_samples(xs, ys, &mut sink)?;
                Ok(sink.frame.finish()?)
            },
        )
    }

    /// Opens the page as an animation for playback: frames then decode in
    /// turn from the one session and its canvas, so frame `n + 1` costs one
    /// frame after frame `n`. The session holds the page's source, or the
    /// archive member read into memory, until it is dropped; `cancelled`
    /// stops its reads.
    ///
    /// # Errors
    ///
    /// Source, cancellation, provider or budget failures, and
    /// `Unsupported` when the page opens as anything but an animation of
    /// two or more frames. A session whose working set passes the budget's
    /// scratch is refused with [`BookError::ScratchRequired`].
    pub fn open_animation(
        &self,
        animations: &mut Registry,
        budget: DecodeBudget,
        cancelled: &Arc<AtomicBool>,
    ) -> Result<AnimationSession, BookError> {
        self.with_still(
            animations,
            budget,
            cancelled,
            |_| {},
            |opened, mut session| {
                if opened.candidate.probe.media != MediaClass::AnimatedRaster {
                    return Err(ProviderError::Unsupported.into());
                }
                let description = session.describe()?.checked()?;
                if !description.is_animated() {
                    return Err(ProviderError::Unsupported.into());
                }
                check_workspace(description.peak_working_set, budget)?;
                Ok(AnimationSession {
                    session,
                    description,
                    container: opened.container,
                })
            },
        )
    }

    fn with_still<T>(
        &self,
        stills: &mut Registry,
        budget: DecodeBudget,
        cancelled: &Arc<AtomicBool>,
        mut progress: impl FnMut(Option<MemberProgress>),
        decode: impl FnOnce(&Opened, Box<dyn Session>) -> Result<T, BookError>,
    ) -> Result<T, BookError> {
        check_cancel(cancelled)?;
        let mut read_member = |session: &mut dyn Session, token, cap, show_progress| {
            let mut reported = false;
            let result = session.read_member_with(token, cap, &mut |sample| {
                check_cancel(cancelled)?;
                if show_progress && sample.total != 0 {
                    reported = true;
                    progress(Some(sample));
                }
                check_cancel(cancelled)
            });
            if reported {
                progress(None);
            }
            result
        };
        if self.size > u64::from(MEMBER_BYTES)
            && (matches!(self.input, Input::Zip { .. })
                || matches!(
                    &self.input,
                    Input::Nested { book, page_index }
                        if matches!(
                            book.pages[*page_index].source,
                            nested::NestedPageSource::ZipMember { .. }
                        )
                ))
        {
            // The ZIP producer's declared expansion exceeds its output cap.
            return Err(ProviderError::LimitExceeded(Limit::OutputBytes).into());
        }
        if self.size
            > budget.input.min(if self.member.is_some() {
                u64::from(MEMBER_BYTES)
            } else {
                LOCAL_STILL_BYTES
            })
        {
            return Err(ProviderError::LimitExceeded(Limit::ReadBytes).into());
        }
        let result = (|| match &self.input {
            Input::Folder { snapshot, slot } => {
                let file = Arc::new(FileSource::from_local(snapshot.open(*slot)?));
                self.decode_source(
                    stills,
                    budget,
                    cancelled,
                    self.size,
                    || Box::new(ArcFile::plain(Arc::clone(&file))),
                    decode,
                )
            }
            Input::Loose(file) => {
                self.validate()?;
                self.decode_source(
                    stills,
                    budget,
                    cancelled,
                    self.size,
                    || Box::new(ArcFile::plain(Arc::clone(file))),
                    decode,
                )
            }
            Input::Zip { source, member } => {
                self.validate()?;
                // Reading the member goes through a flag check, so a cancel is
                // seen at every read of the source, not only between output chunks.
                let guarded = FlagSource {
                    inner: source.local(),
                    cancelled,
                };
                // A member the reader refused for want of credit is held for its
                // resubmission, so the retry costs no second fetch of the member.
                let sequential = source.seek_class() == lt_source::SeekClass::Sequential;
                let held_key = sequential.then(|| member.held_key());
                let held = held_key.as_ref().and_then(|key| source.take_refused(key));
                let bytes = if let Some(held) = held {
                    held
                } else {
                    // A chunk is one read, and cancellation is checked between chunks.
                    let chunk = if sequential {
                        source.remote_read()
                    } else {
                        ARCHIVE_CHUNK
                    };
                    let mut reader = member.open_in_blocks(&guarded, chunk)?;
                    let len = usize::try_from(self.size).expect("member size is bounded");
                    let mut bytes = vec![0; len];
                    for chunk in bytes.chunks_mut(chunk) {
                        check_cancel(cancelled)?;
                        reader.read_exact(chunk).map_err(ZipError::from_member_io)?;
                    }
                    // Check empty members and confirm that the stream ended.
                    reader.read(&mut [0]).map_err(ZipError::from_member_io)?;
                    Arc::from(bytes)
                };
                let result =
                    self.decode_memory(stills, budget, cancelled, Arc::clone(&bytes), decode);
                if let Some(key) = held_key
                    && matches!(
                        result,
                        Err(BookError::InputRequired(_) | BookError::ScratchRequired(_))
                    )
                {
                    source.keep_refused(key, bytes);
                }
                result
            }
            Input::Archive {
                source,
                session,
                token,
                zip_fallback,
                raw_name,
                solid,
            } => {
                self.validate()?;
                check_cancel(cancelled)?;
                let cap = u32::try_from(self.size).expect("member size is bounded");
                let key = (0, *token);
                let spooled = match solid {
                    Some(solid) => solid.get(key, cap)?,
                    None => None,
                };
                let bytes = if let Some(spooled) = spooled {
                    spooled
                } else {
                    let mut session = session.lock().unwrap();
                    check_cancel(cancelled)?;
                    // A read that waited for the session may find the member
                    // spooled by the one ahead of it.
                    let spooled = match solid {
                        Some(solid) => solid.get(key, cap)?,
                        None => None,
                    };
                    if let Some(spooled) = spooled {
                        spooled
                    } else {
                        match read_member(&mut **session, *token, cap, solid.is_some()) {
                            Ok(bytes) => {
                                // Published before the lock is released, so a
                                // read waiting on it finds the member.
                                if let Some(solid) = solid
                                    && bytes.len() as u64 <= u64::from(cap)
                                {
                                    solid.store(key, &bytes);
                                }
                                drop(session);
                                bytes
                            }
                            Err(ProviderError::Unsupported) => {
                                drop(session);
                                read_zip_fallback(
                                    source,
                                    zip_fallback,
                                    raw_name,
                                    cap,
                                    cancelled,
                                    None,
                                )?
                            }
                            Err(error) => return Err(error.into()),
                        }
                    }
                };
                self.decode_memory(stills, budget, cancelled, bytes.into(), decode)
            }
            Input::Nested { book, page_index } => match &book.pages[*page_index].source {
                nested::NestedPageSource::FolderFile { slot } => {
                    let nested::RootBacking::Folder(snapshot) = &book.root_backing else {
                        unreachable!("folder file belongs to a folder-rooted nested book");
                    };
                    let file = Arc::new(FileSource::from_local(
                        snapshot.open(*slot).map_err(map_folder_open_error)?,
                    ));
                    self.decode_source(
                        stills,
                        budget,
                        cancelled,
                        self.size,
                        || Box::new(ArcFile::plain(Arc::clone(&file))),
                        decode,
                    )
                }
                nested::NestedPageSource::ZipMember { container, slot } => {
                    self.validate()?;
                    let bytes =
                        nested::read_zip_member(book, *container, *slot, self.size, cancelled)?;
                    self.decode_memory(stills, budget, cancelled, bytes, decode)
                }
                nested::NestedPageSource::ProviderMember {
                    container,
                    token,
                    raw_name,
                    declared_size,
                    spoolable,
                } => {
                    self.validate()?;
                    let nested::Container::Provider {
                        session,
                        budget_hit,
                        fallback,
                        ..
                    } = &book.containers[*container]
                    else {
                        unreachable!("provider member points to a provider container");
                    };
                    check_cancel(cancelled)?;
                    let key = (*container, *token);
                    let solid = spoolable.then_some(&book.solid);
                    // A spooled member decompresses nothing, so a hit is
                    // charged to no expansion or ratio budget and needs none
                    // left. It is still bounded by the member's own size.
                    let member_cap = u32::try_from(
                        declared_size
                            .unwrap_or(self.size)
                            .min(u64::from(MEMBER_BYTES)),
                    )
                    .expect("member size is bounded");
                    let hit_refused = |error| match error {
                        ProviderError::LimitExceeded(Limit::OutputBytes)
                            if declared_size.is_some() =>
                        {
                            ProviderError::OutputRejected(
                                "archive member exceeded declared size".into(),
                            )
                            .into()
                        }
                        error => nested::recover_budget_hit(budget_hit, error),
                    };
                    let spooled = match solid {
                        Some(solid) => solid.get(key, member_cap).map_err(hit_refused)?,
                        None => None,
                    };
                    if let Some(bytes) = spooled {
                        return self.decode_memory(stills, budget, cancelled, bytes.into(), decode);
                    }
                    // What follows is one critical section under the
                    // container's session lock: the second lookup, the budget
                    // check, the read, its charge and the spool entry. A read
                    // ahead of this one has then already charged and published
                    // its member, so this one finds it instead of finding the
                    // budget spent, and none reads a member twice. The spool
                    // never takes the session lock, so the order is fixed.
                    let mut session = session.lock().unwrap();
                    check_cancel(cancelled)?;
                    let spooled = match solid {
                        Some(solid) => solid.get(key, member_cap).map_err(hit_refused)?,
                        None => None,
                    };
                    if let Some(bytes) = spooled {
                        drop(session);
                        return self.decode_memory(stills, budget, cancelled, bytes.into(), decode);
                    }
                    let rem_exp = book.budget.remaining_expanded_bytes();
                    if let Some(declared) = *declared_size
                        && declared > rem_exp
                    {
                        return Err(BookError::LimitExceeded(BudgetLimit::ExpandedBytes {
                            bytes: book.budget.usage().expanded_bytes.saturating_add(declared),
                            limit: book.budget.limits().max_expanded_bytes,
                        }));
                    }
                    let cap_u64 = u64::from(member_cap).min(rem_exp);
                    let cap = u32::try_from(cap_u64).expect("member size is bounded");
                    let bytes = match read_member(&mut **session, *token, cap, solid.is_some()) {
                        Ok(bytes) => bytes,
                        Err(ProviderError::Unsupported) => fallback
                            .as_ref()
                            .ok_or(ProviderError::Unsupported)?
                            .read(&book.budget, raw_name, cap, cancelled)?,
                        Err(ProviderError::LimitExceeded(Limit::OutputBytes))
                            if declared_size.is_some_and(|declared| declared <= rem_exp) =>
                        {
                            return Err(ProviderError::OutputRejected(
                                "archive member exceeded declared size".into(),
                            )
                            .into());
                        }
                        Err(error) => return Err(nested::recover_budget_hit(budget_hit, error)),
                    };
                    if bytes.len() as u64 > cap_u64 {
                        return Err(ProviderError::OutputRejected(
                            "archive member exceeded declared size".into(),
                        )
                        .into());
                    }
                    book.budget.charge_expanded(bytes.len() as u64)?;
                    // Only a member that passed every check is kept.
                    if let Some(solid) = solid {
                        solid.store(key, &bytes);
                    }
                    drop(session);
                    self.decode_memory(stills, budget, cancelled, bytes.into(), decode)
                }
            },
        })();
        check_cancel(cancelled)?;
        self.validate()?;
        result
    }

    fn decode_memory<T>(
        &self,
        stills: &mut Registry,
        budget: DecodeBudget,
        cancelled: &Arc<AtomicBool>,
        bytes: Arc<[u8]>,
        decode: impl FnOnce(&Opened, Box<dyn Session>) -> Result<T, BookError>,
    ) -> Result<T, BookError> {
        check_cancel(cancelled)?;
        let encoded = bytes.len() as u64;
        self.decode_source(
            stills,
            budget,
            cancelled,
            encoded,
            || Box::new(MemorySource(Arc::clone(&bytes))),
            decode,
        )
    }

    fn decode_source<T>(
        &self,
        stills: &mut Registry,
        budget: DecodeBudget,
        cancelled: &Arc<AtomicBool>,
        encoded: u64,
        source: impl Fn() -> Box<dyn ByteSource>,
        decode: impl FnOnce(&Opened, Box<dyn Session>) -> Result<T, BookError>,
    ) -> Result<T, BookError> {
        let (mut container, mut animated) = (Container::Other, None);
        let (candidate, still) = stills.open_using(
            Some(&self.name),
            || {
                Box::new(CancelSource {
                    source: source(),
                    cancelled: Arc::clone(cancelled),
                })
            },
            |candidate, head, provider, source| {
                (container, animated) =
                    (Container::sniff(head), Container::animated(head, encoded));
                if encoded > u64::from(MEMBER_BYTES) && !provider.supports_large_source(head) {
                    return Err(OpenAttempt::Terminal(
                        ProviderError::LimitExceeded(Limit::ReadBytes).into(),
                    ));
                }
                if let Some(credit) = budget.codec_input {
                    let required =
                        (credit.required)(&candidate.id, head, encoded, self.member.is_some());
                    if required > credit.reserved {
                        return Err(OpenAttempt::Terminal(BookError::InputRequired(required)));
                    }
                }
                provider.open(source).map_err(OpenAttempt::Provider)
            },
        )?;
        decode(
            &Opened {
                candidate,
                container,
                animated,
            },
            still,
        )
    }
}

/// A page opened for playback: its session, what the session describes,
/// and the container its first bytes show.
pub struct AnimationSession {
    /// The provider's session, which decodes frames in turn.
    pub session: Box<dyn Session>,
    /// Its checked description: two or more frames, their timing and the
    /// play count.
    pub description: Description,
    /// The container, for the settings that may forbid it.
    pub container: Container,
}

impl std::fmt::Debug for AnimationSession {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AnimationSession")
            .field("description", &self.description)
            .field("container", &self.container)
            .finish_non_exhaustive()
    }
}

/// The provider that opened a page, and what its first bytes show.
struct Opened {
    candidate: Candidate,
    /// The container its signature shows.
    container: Container,
    /// The container, when the first bytes show it animates.
    animated: Option<Container>,
}

pub(super) fn map_folder_open_error(error: std::io::Error) -> BookError {
    if lt_source::is_folder_changed(&error) {
        BookError::Changed
    } else {
        BookError::File(error)
    }
}

fn check_workspace(scratch_bytes: u64, budget: DecodeBudget) -> Result<(), BookError> {
    if scratch_bytes > WORKING_BYTES {
        return Err(ProviderError::LimitExceeded(Limit::Memory).into());
    }
    if scratch_bytes > budget.scratch {
        return Err(BookError::ScratchRequired(scratch_bytes));
    }
    Ok(())
}

fn decode_image(
    opened: &Opened,
    still: &mut dyn Session,
    policy: &StillPolicy,
    quality: DecodeQuality,
    budget: DecodeBudget,
    cancelled: &AtomicBool,
) -> Result<DecodedPage, BookError> {
    let description = still.describe()?.checked()?;
    let native = (description.width, description.height);
    if native.0 == 0 || native.1 == 0 {
        return Err(ProviderError::OutputRejected("empty still image".into()).into());
    }
    let native_bytes = u64::from(native.0)
        .saturating_mul(u64::from(native.1))
        .saturating_mul(u64::from(description.format.bytes_per_pixel()));
    let frame_cap = frame_limit(description.format);
    let maximum = policy.maximum_source_size;
    let detail_size = maximum.map_or(native, |size| crate::still::fitted_size(native, size));
    let preview = quality == DecodeQuality::Preview;
    let vector_scaled = match quality {
        DecodeQuality::Scaled(edge) if description.vector && description.modes.scaled => {
            Some(clamp_vector_edge(
                native,
                edge,
                u64::from(description.format.bytes_per_pixel()),
                budget.frame.min(frame_cap),
            ))
        }
        _ => None,
    };
    let scratch = |target| {
        still
            .working_set(target)
            .unwrap_or(description.peak_working_set)
    };
    let scratch_bytes = scratch(DecodeTarget::Full);
    let full_fits = native.0.max(native.1) <= FULL_EDGE
        && native_bytes <= frame_cap
        && description.modes.full
        && scratch_bytes <= WORKING_BYTES
        // A CMYK JPEG's full decoder holds more than it declares.
        && description.format != PixelFormat::Cmyk8;
    // A scaled decode can hold more than a full one: a progressive JPEG's
    // scaled decoder keeps wider coefficients. The preview then shrinks the
    // full decode's rows instead.
    let scaled = preview
        && native.0.max(native.1) > PREVIEW_EDGE
        && description.modes.scaled
        && (!full_fits || scratch(DecodeTarget::Scaled(PREVIEW_EDGE)) <= WORKING_BYTES);
    let target = if let Some(edge) = vector_scaled {
        DecodeTarget::Scaled(edge)
    } else if scaled {
        DecodeTarget::Scaled(PREVIEW_EDGE)
    } else {
        DecodeTarget::Full
    };
    if target == DecodeTarget::Full
        && (native.0.max(native.1) > FULL_EDGE
            || native_bytes > frame_cap
            || !description.modes.full)
    {
        return Err(ProviderError::LimitExceeded(Limit::OutputBytes).into());
    }
    check_workspace(scratch(target), budget)?;
    let regions = preview
        .then(|| RegionDecode::describe(&opened.candidate, still, &description))
        .flatten()
        .filter(|_| !description.modes.full || scratch_bytes > WORKING_BYTES);
    check_cancel(cancelled)?;
    let request = DecodeRequest { index: 0, target };
    let edge = NonZeroU32::new(PREVIEW_EDGE).unwrap();
    let frame = if preview && !scaled {
        let (width, height) = crate::still::fitted_size(detail_size, (edge, edge));
        let contract = OutputContract::for_request(&description, 0, target, frame_cap)?;
        FrameBuf::preview(contract, width, height, budget.frame)
    } else if target == DecodeTarget::Full
        && budget.narrow
        && description.format == PixelFormat::Rgba16
    {
        let contract = OutputContract::for_request(&description, 0, target, frame_cap)?;
        FrameBuf::narrowed(contract, budget.frame.min(frame_limit(PixelFormat::Rgba8)))
    } else {
        let contract =
            OutputContract::for_request(&description, 0, target, budget.frame.min(frame_cap))?;
        FrameBuf::new(contract)
    };
    let mut sink = CancelSink { frame, cancelled };
    still.decode(&request, &mut sink)?;
    check_cancel(cancelled)?;
    let mut frame = sink.frame.finish()?;
    if vector_scaled.is_none()
        && (!preview || scaled)
        && let Some(maximum) = maximum
    {
        crate::still::fit_frame(&mut frame, maximum);
    }
    if frame.pixels.len() as u64 > budget.frame {
        return Err(ProviderError::LimitExceeded(Limit::OutputBytes).into());
    }
    // A still provider decoded frame 0; whether the page plays is for the
    // reader to find out by opening it as an animation.
    let animation = opened.animated.map(|container| PageAnimation { container });
    let rotated = (5..=8).contains(&description.orientation);
    let mut pixel_aspect = 1.0;
    let (display_width, display_height) = if policy.use_pixel_aspect {
        let sensor_aspect = still.pixel_aspect().map_or(1.0, |(width, height)| {
            f64::from(width.get()) / f64::from(height.get())
        });
        let ratio = sensor_aspect * f64::from(native.0) / f64::from(native.1);
        pixel_aspect = ratio * f64::from(frame.shape.height) / f64::from(frame.shape.width);
        (ratio * f64::from(detail_size.1), f64::from(detail_size.1))
    } else {
        (f64::from(detail_size.0), f64::from(detail_size.1))
    };
    let display_size = if rotated {
        pixel_aspect = 1.0 / pixel_aspect;
        (display_height, display_width)
    } else {
        (display_width, display_height)
    };
    Ok(DecodedPage {
        frame,
        pixel_aspect,
        orientation: description.orientation,
        color: description.color,
        icc_profile: description.icc_profile.map(Arc::from),
        detail_size,
        native_size: native,
        native_frame_bytes: native_bytes,
        display_size,
        scratch_bytes,
        regions,
        animation,
        video: opened.candidate.probe.media == MediaClass::Video,
        vector: description.vector,
    })
}

/// Largest vector edge up to `requested` (and 16,384 px) whose rendered frame
/// fits `max_bytes` at `bpp` bytes per pixel.
pub(crate) fn clamp_vector_edge(
    native: (u32, u32),
    requested: u32,
    bpp: u64,
    max_bytes: u64,
) -> u32 {
    let fits = |edge: u32| {
        let (w, h) = lt_format_api::vector_size(native.0, native.1, edge);
        u64::from(w)
            .saturating_mul(u64::from(h))
            .saturating_mul(bpp)
            <= max_bytes
    };
    let high = requested.clamp(1, 16_384);
    if fits(high) {
        return high;
    }
    let (mut lo, mut hi) = (1u32, high);
    while lo < hi {
        let mid = lo + (hi - lo).div_ceil(2);
        if fits(mid) {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    lo
}

pub(super) fn read_zip_fallback(
    source: &FileSource,
    zip_fallback: &ZipFallbackIndex,
    raw_name: &[u8],
    cap: u32,
    cancelled: &AtomicBool,
    budget: Option<&Arc<lt_source::AncestryBudget>>,
) -> Result<Vec<u8>, BookError> {
    let target = std::str::from_utf8(raw_name).map_err(|_| ProviderError::Unsupported)?;
    let Some(target) = normalize_member_path(target) else {
        return Err(ProviderError::Unsupported.into());
    };
    let index = zip_fallback.get_or_init(|| {
        let metered = budget
            .map(|budget| lt_source::BudgetSource::new(source.local(), Arc::clone(budget), false));
        let input: &dyn lt_source::ByteSource = metered
            .as_ref()
            .map_or_else(|| source.local(), |metered| metered);
        match ZipIndex::open(input, lt_provider_zip::DEFAULT_INDEX_BUDGET) {
            Ok(index) => Ok(Some(Arc::new(index))),
            Err(error) => match nested::from_zip_error(error) {
                BookError::LimitExceeded(limit) => Err(limit),
                _ => Ok(None),
            },
        }
    });
    let Some(index) = index
        .as_ref()
        .map_err(|limit| BookError::LimitExceeded(*limit))?
    else {
        return Err(ProviderError::Unsupported.into());
    };
    let ordinal = (0..index.len())
        .find(|&ordinal| {
            let Some(view) = index.get(ordinal) else {
                return false;
            };
            if view.entry.name.ends_with(b"/") || view.entry.name.ends_with(b"\\") {
                return false;
            }
            std::str::from_utf8(view.entry.name)
                .ok()
                .and_then(normalize_member_path)
                .is_some_and(|path| path == target)
        })
        .ok_or(ProviderError::Unsupported)?;
    let entry = index
        .get(ordinal)
        .expect("ordinal is within the index")
        .entry;
    let size = entry.uncompressed_size;
    if size > u64::from(cap) {
        return Err(ProviderError::LimitExceeded(Limit::OutputBytes).into());
    }
    let metered = budget.map(|budget| {
        lt_source::BudgetSource::new(source.local(), Arc::clone(budget), entry.method == 8)
    });
    let guarded = FlagSource {
        inner: metered
            .as_ref()
            .map_or_else(|| source.local(), |metered| metered),
        cancelled,
    };
    let mut reader = index
        .open_member(&guarded, ordinal)
        .map_err(nested::from_zip_error)?;
    let len = usize::try_from(size).expect("member size is bounded");
    let mut bytes = vec![0; len];
    for chunk in bytes.chunks_mut(ARCHIVE_CHUNK) {
        check_cancel(cancelled)?;
        reader
            .read_exact(chunk)
            .map_err(ZipError::from_member_io)
            .map_err(nested::from_zip_error)?;
    }
    reader
        .read(&mut [0])
        .map_err(ZipError::from_member_io)
        .map_err(nested::from_zip_error)?;
    Ok(bytes)
}

fn normalize_member_path(raw: &str) -> Option<String> {
    if raw.contains('\0') {
        return None;
    }
    let replaced = raw.replace('\\', "/");
    if replaced.starts_with('/') {
        return None;
    }
    let mut parts = Vec::new();
    for segment in replaced.split('/') {
        match segment {
            "" | "." => {}
            ".." => return None,
            part => parts.push(part),
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("/"))
    }
}

pub(super) fn check_cancel(cancelled: &AtomicBool) -> Result<(), ProviderError> {
    if cancelled.load(Ordering::Acquire) {
        Err(ProviderError::Cancelled)
    } else {
        Ok(())
    }
}

/// Fails every read once the flag is set, which stops a deflating reader
/// that takes several compressed reads to produce one output chunk.
pub(super) struct FlagSource<'a> {
    pub(super) inner: &'a dyn lt_source::ByteSource,
    pub(super) cancelled: &'a AtomicBool,
}

impl lt_source::ByteSource for FlagSource<'_> {
    fn len(&self) -> Option<u64> {
        self.inner.len()
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.cancelled.load(Ordering::Acquire) {
            return Err(std::io::Error::other(lt_source::Cancelled));
        }
        self.inner.read_at(offset, buf)
    }

    fn seek_class(&self) -> lt_source::SeekClass {
        self.inner.seek_class()
    }
}

struct CancelSource {
    source: Box<dyn ByteSource>,
    cancelled: Arc<AtomicBool>,
}

impl ByteSource for CancelSource {
    fn len(&self) -> Option<u64> {
        self.source.len()
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize, ReadError> {
        if self.cancelled.load(Ordering::Acquire) {
            return Err(ReadError::Cancelled);
        }
        self.source.read_at(offset, buf)
    }

    #[cfg(unix)]
    fn descriptor(&self) -> Option<std::os::fd::BorrowedFd<'_>> {
        self.source.descriptor()
    }

    #[cfg(windows)]
    fn handle(&self) -> Option<std::os::windows::io::BorrowedHandle<'_>> {
        self.source.handle()
    }
}

struct CancelSink<'a> {
    frame: FrameBuf,
    cancelled: &'a AtomicBool,
}

impl FrameSink for CancelSink<'_> {
    fn reserve(&mut self, shape: FrameShape) -> Result<(), ProviderError> {
        check_cancel(self.cancelled)?;
        self.frame.reserve(shape)
    }

    fn write_rows(&mut self, first_row: u32, pixels: &[u8]) -> Result<(), ProviderError> {
        check_cancel(self.cancelled)?;
        self.frame.write_rows(first_row, pixels)
    }

    fn commit(&mut self) -> Result<(), ProviderError> {
        check_cancel(self.cancelled)?;
        self.frame.commit()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::Registration;
    use lt_format_api::{
        AccessClass, AlphaMode, DecodeModes, Description, Entry, ListPage, PixelFormat,
        ProbeResult, ProviderInfo,
    };

    struct UnmeasuredMember(Vec<u8>);

    impl Session for UnmeasuredMember {
        fn describe(&mut self) -> Result<lt_format_api::Description, ProviderError> {
            Err(ProviderError::Unsupported)
        }

        fn decode(
            &mut self,
            _: &DecodeRequest,
            _: &mut dyn FrameSink,
        ) -> Result<(), ProviderError> {
            Err(ProviderError::Unsupported)
        }

        fn read_member(&mut self, token: u64, max_bytes: u32) -> Result<Vec<u8>, ProviderError> {
            assert_eq!(token, 17);
            assert_eq!(max_bytes, MEMBER_BYTES);
            Ok(self.0.clone())
        }

        fn list(&mut self, cursor: u64, _: u32) -> Result<ListPage, ProviderError> {
            assert_eq!(cursor, 0);
            Ok(ListPage {
                entries: vec![Entry {
                    token: 17,
                    raw_name: b"page.jpg".to_vec(),
                    encoding_hint: None,
                    kind: EntryKind::File,
                    size: None,
                    packed_size: None,
                    access: AccessClass::Forward,
                }],
                next: None,
            })
        }
    }

    type OpenSession = dyn Fn(Box<dyn ByteSource>) -> Box<dyn Session> + Send;

    struct TestProvider {
        info: ProviderInfo,
        open: Box<OpenSession>,
    }

    fn register(
        registry: &mut Registry,
        media: MediaClass,
        open: impl Fn(Box<dyn ByteSource>) -> Box<dyn Session> + Send + 'static,
    ) {
        registry
            .register(Registration {
                provider: Box::new(TestProvider {
                    info: ProviderInfo {
                        id: "leafturn.test".into(),
                        version: "1".into(),
                        media: vec![media],
                        extensions: vec!["test".into()],
                    },
                    open: Box::new(open),
                }),
                executor: Executor::Builtin,
                priority: 0,
            })
            .unwrap();
    }

    impl lt_format_api::FormatProvider for TestProvider {
        fn info(&self) -> &ProviderInfo {
            &self.info
        }

        fn probe(&mut self, _: &[u8], _: Option<&str>) -> Result<ProbeResult, ProviderError> {
            Ok(ProbeResult {
                score: 100,
                media: self.info.media[0],
                access: AccessClass::Forward,
            })
        }

        fn open(&mut self, source: Box<dyn ByteSource>) -> Result<Box<dyn Session>, ProviderError> {
            assert!(source.len().is_some());
            #[cfg(unix)]
            assert!(source.descriptor().is_some());
            Ok((self.open)(source))
        }
    }

    #[test]
    fn codec_input_uses_actual_bytes_for_an_unmeasured_archive_member() {
        let mut jpeg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new(&mut jpeg)
            .encode(&[88], 1, 1, image::ExtendedColorType::L8)
            .unwrap();
        let backing = tempfile::NamedTempFile::new().unwrap();
        let mut registry = Registry::default();
        registry
            .register(Registration {
                provider: Box::new(lt_image::ImageProvider::reader()),
                executor: Executor::Builtin,
                priority: 0,
            })
            .unwrap();
        let mut archives = Registry::default();
        register(&mut archives, MediaClass::Archive, move |_| {
            Box::new(UnmeasuredMember(jpeg.clone()))
        });
        let mut book = Book::open(backing.path(), &mut archives, registry).unwrap();
        let request = book.order().request(0).unwrap();
        let page = book.page_decode(request).unwrap();
        assert!(page.serial());
        assert_eq!(page.encoded_bytes(), u64::from(MEMBER_BYTES));
        assert_eq!(page.name(), "page.jpg");
        assert!(
            matches!(page.member(), Some(DecodeMember::Provider { provider, .. }) if &**provider == "leafturn.test@1")
        );
        let budget = DecodeBudget {
            codec_input: Some(CodecInputBudget {
                reserved: 65536,
                required: |id, head, encoded, member| {
                    assert!(member);
                    assert_eq!(id, lt_image::ImageProvider::ID);
                    assert_eq!(head.len() as u64, encoded);
                    assert!(head.starts_with(&[0xff, 0xd8, 0xff]));
                    8 * encoded
                },
            }),
            ..DecodeBudget::default()
        };
        let page = page.decode(
            &mut book.stills,
            DecodeQuality::Preview,
            budget,
            Arc::new(AtomicBool::new(false)),
        );
        assert_eq!(page.unwrap().display_size, (1.0, 1.0));
    }

    struct ScaledStill {
        scratch: u64,
        cancellation: Option<(Arc<AtomicBool>, Box<dyn ByteSource>)>,
    }

    impl Session for ScaledStill {
        fn describe(&mut self) -> Result<Description, ProviderError> {
            Ok(Description {
                width: 2048,
                height: 64,
                format: PixelFormat::Rgba8,
                alpha: AlphaMode::Straight,
                frames: vec![],
                plays: lt_format_api::PlayCount::ONCE,
                page_count: 0,
                orientation: 6,
                icc_profile: None,
                color: lt_format_api::ColorInfo::default(),
                modes: DecodeModes {
                    full: true,
                    scaled: true,
                    region: false,
                },
                vector: false,
                peak_working_set: self.scratch,
            })
        }

        fn pixel_aspect(&self) -> Option<(NonZeroU32, NonZeroU32)> {
            Some((NonZeroU32::new(2)?, NonZeroU32::new(1)?))
        }

        fn decode(
            &mut self,
            request: &DecodeRequest,
            sink: &mut dyn FrameSink,
        ) -> Result<(), ProviderError> {
            assert_eq!(request.target, DecodeTarget::Scaled(1024));
            sink.reserve(FrameShape {
                width: 1024,
                height: 32,
                format: PixelFormat::Rgba8,
                alpha: AlphaMode::Straight,
            })?;
            let pixels = vec![255; 1024 * 32 * 4];
            if let Some((cancelled, source)) = &self.cancellation {
                cancelled.store(true, Ordering::Release);
                assert!(matches!(
                    source.read_at(0, &mut [0]),
                    Err(ReadError::Cancelled)
                ));
                let write = sink.write_rows(0, &pixels);
                assert!(matches!(write, Err(ProviderError::Cancelled)));
                return write;
            }
            sink.write_rows(0, &pixels)?;
            sink.commit()
        }
    }

    #[test]
    fn a_scaled_preview_obeys_each_budget_and_preserves_display_geometry() {
        let file = tempfile::Builder::new().suffix(".test").tempfile().unwrap();
        std::fs::write(file.path(), b"fixture").unwrap();
        let mut registry = Registry::default();
        register(&mut registry, MediaClass::Still, |_| {
            Box::new(ScaledStill {
                scratch: 128,
                cancellation: None,
            })
        });
        registry.still_policy.use_pixel_aspect = true;
        registry.still_policy.maximum_source_size =
            Some((512.try_into().unwrap(), 512.try_into().unwrap()));
        let mut book = Book::open(file.path(), &mut Registry::default(), registry).unwrap();
        let page = book.page_decode(book.order().request(0).unwrap()).unwrap();
        assert!(!page.serial());
        assert!(page.member().is_none());
        assert_eq!(page.root().stamp.size, 7);
        let mut decode = |budget| {
            page.decode(
                &mut book.stills,
                DecodeQuality::Preview,
                budget,
                Arc::new(AtomicBool::new(false)),
            )
        };
        let default = DecodeBudget::default();
        assert!(matches!(
            decode(DecodeBudget {
                input: 6,
                ..default
            }),
            Err(BookError::Provider(ProviderError::LimitExceeded(
                Limit::ReadBytes
            )))
        ));
        assert!(matches!(
            decode(DecodeBudget {
                scratch: 127,
                ..default
            }),
            Err(BookError::ScratchRequired(128))
        ));
        assert!(matches!(
            decode(DecodeBudget {
                frame: 1024,
                ..default
            }),
            Err(BookError::Provider(ProviderError::LimitExceeded(
                Limit::OutputBytes
            )))
        ));
        let output = decode(default).unwrap();
        assert_eq!(
            (output.frame.shape.width, output.frame.shape.height),
            (512, 16)
        );
        assert_eq!(output.display_size, (16.0, 1024.0));
        assert_eq!(output.pixel_aspect, 0.5);
    }

    #[test]
    fn cancelled_preview_refuses_provider_reads_and_row_output() {
        let cancelled = Arc::new(AtomicBool::new(false));
        let file = tempfile::Builder::new().suffix(".test").tempfile().unwrap();
        std::fs::write(file.path(), b"fixture").unwrap();
        let mut registry = Registry::default();
        let flag = Arc::clone(&cancelled);
        register(&mut registry, MediaClass::Still, move |source| {
            Box::new(ScaledStill {
                scratch: 0,
                cancellation: Some((Arc::clone(&flag), source)),
            })
        });
        let mut book = Book::open(file.path(), &mut Registry::default(), registry).unwrap();
        let page = book.page_decode(book.order().request(0).unwrap()).unwrap();
        let mut decode = || {
            page.decode(
                &mut book.stills,
                DecodeQuality::Preview,
                DecodeBudget::default(),
                Arc::clone(&cancelled),
            )
        };
        assert!(matches!(
            decode(),
            Err(BookError::Provider(ProviderError::Cancelled))
        ));
        assert!(cancelled.load(Ordering::Acquire));
        assert!(matches!(
            decode(),
            Err(BookError::Provider(ProviderError::Cancelled))
        ));
    }

    #[test]
    fn zip_fallback_normalizes_paths_and_rejects_non_zip_or_invalid_paths() {
        assert_eq!(
            normalize_member_path("./OEBPS\\img/page.png").as_deref(),
            Some("OEBPS/img/page.png")
        );
        assert_eq!(normalize_member_path("../escape.png"), None);
        assert_eq!(normalize_member_path("/abs.png"), None);
        assert_eq!(normalize_member_path("a\0b.png"), None);
        assert_eq!(normalize_member_path("./"), None);

        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), b"not a zip").unwrap();
        let source = FileSource::open_through(file.path(), None).unwrap();
        let cache = OnceLock::new();
        let flag = AtomicBool::new(false);
        assert!(matches!(
            read_zip_fallback(&source, &cache, b"page.png", 1024, &flag, None),
            Err(BookError::Provider(ProviderError::Unsupported))
        ));
        assert!(matches!(
            read_zip_fallback(&source, &cache, b"../bad.png", 1024, &flag, None),
            Err(BookError::Provider(ProviderError::Unsupported))
        ));
        assert!(matches!(
            read_zip_fallback(&source, &cache, &[0xff, 0xfe], 1024, &flag, None),
            Err(BookError::Provider(ProviderError::Unsupported))
        ));

        // Real ZIP fallback: skips directory entries with colliding normalized
        // names and handles missing member, oversized cap, and valid member.
        let zip_file = tempfile::NamedTempFile::new().unwrap();
        let mut builder = lt_provider_zip::builder::ZipBuilder::new(zip_file.reopen().unwrap());
        builder
            .add(
                lt_provider_zip::builder::MemberSpec::stored(b"OEBPS/img.png/"),
                b"decoy",
            )
            .unwrap();
        builder
            .add(
                lt_provider_zip::builder::MemberSpec::stored(b"OEBPS/img.png\\"),
                b"decoy2",
            )
            .unwrap();
        builder
            .add(
                lt_provider_zip::builder::MemberSpec::stored(b"OEBPS/img.png"),
                b"0123456789",
            )
            .unwrap();
        builder
            .finish(b"", lt_provider_zip::builder::Zip64::Auto)
            .unwrap();
        let zip_source = FileSource::open_through(zip_file.path(), None).unwrap();
        let zip_cache = OnceLock::new();
        assert_eq!(
            read_zip_fallback(&zip_source, &zip_cache, b"OEBPS/img.png", 64, &flag, None).unwrap(),
            b"0123456789"
        );
        assert!(matches!(
            read_zip_fallback(&zip_source, &zip_cache, b"OEBPS/img.png", 4, &flag, None),
            Err(BookError::Provider(ProviderError::LimitExceeded(
                Limit::OutputBytes
            )))
        ));
        assert!(matches!(
            read_zip_fallback(
                &zip_source,
                &zip_cache,
                b"OEBPS/missing.png",
                64,
                &flag,
                None
            ),
            Err(BookError::Provider(ProviderError::Unsupported))
        ));

        let budget = Arc::new(lt_source::AncestryBudget::new(NestedArchiveLimits::DEFAULT));
        assert_eq!(
            read_zip_fallback(
                &zip_source,
                &OnceLock::new(),
                b"OEBPS/img.png",
                64,
                &flag,
                Some(&budget),
            )
            .unwrap(),
            b"0123456789"
        );
        assert!(budget.usage().read_bytes > 0);
        assert_eq!(budget.usage().compressed_bytes, 0);

        let budget = Arc::new(lt_source::AncestryBudget::new(NestedArchiveLimits {
            max_read_bytes: 1,
            ..NestedArchiveLimits::DEFAULT
        }));
        let cache = OnceLock::new();
        for _ in 0..2 {
            assert!(matches!(
                read_zip_fallback(
                    &zip_source,
                    &cache,
                    b"OEBPS/img.png",
                    64,
                    &flag,
                    Some(&budget)
                ),
                Err(BookError::LimitExceeded(BudgetLimit::ReadBytes { .. }))
            ));
        }
    }

    struct LargeHintListing {
        files: usize,
        toc_hints: usize,
        include_direction: bool,
    }

    impl Session for LargeHintListing {
        fn describe(&mut self) -> Result<Description, ProviderError> {
            Err(ProviderError::Unsupported)
        }

        fn decode(
            &mut self,
            _: &DecodeRequest,
            _: &mut dyn FrameSink,
        ) -> Result<(), ProviderError> {
            Err(ProviderError::Unsupported)
        }

        fn list(&mut self, cursor: u64, limit: u32) -> Result<ListPage, ProviderError> {
            let dir_count = usize::from(self.include_direction);
            let total = self.files + dir_count + self.toc_hints;
            let start = usize::try_from(cursor).unwrap_or(usize::MAX).min(total);
            let end = start.saturating_add(limit as usize).min(total);
            let entries = (start..end)
                .map(|idx| {
                    if idx < self.files {
                        Entry {
                            token: idx as u64,
                            raw_name: b"p.png".to_vec(),
                            encoding_hint: Some("utf-8".into()),
                            kind: EntryKind::File,
                            size: Some(1),
                            packed_size: Some(1),
                            access: AccessClass::Random,
                        }
                    } else if self.include_direction && idx == self.files {
                        Entry {
                            token: idx as u64,
                            raw_name: b"rtl".to_vec(),
                            encoding_hint: Some(EPUB_DIRECTION_HINT.into()),
                            kind: EntryKind::Directory,
                            size: None,
                            packed_size: None,
                            access: AccessClass::Random,
                        }
                    } else {
                        let toc_idx = idx - self.files - dir_count;
                        Entry {
                            token: idx as u64,
                            raw_name: b"ch".to_vec(),
                            encoding_hint: Some(EPUB_TOC_HINT.into()),
                            kind: EntryKind::Directory,
                            size: Some((toc_idx % self.files.max(1)) as u64),
                            packed_size: Some(0),
                            access: AccessClass::Random,
                        }
                    }
                })
                .collect();
            Ok(ListPage {
                entries,
                next: (end > start && end < total).then_some(end as u64),
            })
        }
    }

    #[test]
    fn epub_hint_directories_have_separate_bounded_budget_from_page_entries() {
        let mut stills = Registry::default();
        stills
            .register(Registration {
                provider: Box::new(lt_png::PngProvider::default()),
                executor: Executor::Builtin,
                priority: 0,
            })
            .unwrap();
        let exclusions = FolderOptions::default().exclusions;

        // Full `ENTRIES` page budget + 1 direction + 10,000 TOC hints succeeds.
        let mut at_limit = LargeHintListing {
            files: ENTRIES,
            toc_hints: MAX_HINT_DIRECTORIES - 1,
            include_direction: true,
        };
        let listed = list_pages(
            &mut at_limit,
            &stills,
            &exclusions,
            Names::Provider(&Registry::default()),
        )
        .unwrap();
        assert_eq!(listed.pages.len(), ENTRIES);
        assert_eq!(listed.direction, Some(ReadOrder::RightToLeft));
        assert_eq!(listed.chapters.len(), MAX_HINT_DIRECTORIES - 1);

        // One extra regular entry past `ENTRIES` still fails with `Limit::Entries`.
        let mut too_many_files = LargeHintListing {
            files: ENTRIES + 1,
            toc_hints: 0,
            include_direction: false,
        };
        assert_eq!(
            list_pages(
                &mut too_many_files,
                &stills,
                &exclusions,
                Names::Provider(&Registry::default())
            )
            .err(),
            Some(ProviderError::LimitExceeded(Limit::Entries))
        );

        // Exceeding `MAX_HINT_DIRECTORIES` fails with `Limit::Entries`.
        let mut too_many_hints = LargeHintListing {
            files: 1,
            toc_hints: MAX_HINT_DIRECTORIES,
            include_direction: true,
        };
        assert_eq!(
            list_pages(
                &mut too_many_hints,
                &stills,
                &exclusions,
                Names::Provider(&Registry::default())
            )
            .err(),
            Some(ProviderError::LimitExceeded(Limit::Entries))
        );
    }
}
