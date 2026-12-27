//! Shared still-image decode service. Only the actor mutates the scheduler.

use std::{
    collections::{HashMap, HashSet},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use async_channel::{Receiver, Sender, WeakSender};
use futures_lite::future;
use gpui_kit::{App, BackgroundExecutor, Global, RenderImage};
use lt_core::{
    book_setting::BookSetting,
    locator::{DecodeMember, RootLocator},
    pyramid::{Pyramid, TileKey},
    read_guard::ReadGuard,
    spread::Half,
};
use lt_format_api::MemberProgress;
use lt_raster::{
    image::Bgra8Image,
    source::{SpriteSource, TileRead},
};
use lt_sched::still::{
    Attempt, Bytes, Demand, Device, Dispatch, Group, Lease, Limits, Scheduler, Subscriber,
    Subscription, Work,
};

use super::{LoadedPage, PageResult, animation::MotionPixels};
use crate::page::{render_image, render_top_sprite};

/// Raster requested from the still-image provider.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Quality {
    /// Coarse drawable page.
    Preview,
    /// Native detail after both previews are drawable.
    Detail,
    /// SVG raster at the requested long edge.
    Scaled(u32),
}

impl DecodeKey {
    pub(super) fn same_page(&self, other: &Self) -> bool {
        self.source == other.source
            && self.member == other.member
            && self.provider == other.provider
            && self.name == other.name
    }
}

/// Admission policy for a decode request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecodeUrgency {
    /// Speculation under the smaller prefetch allowance.
    Prefetch,
    /// Speculation which can borrow the remaining prefetch allowance.
    PrefetchRetry(DecodeCredit),
    /// Visible demand with a regular decode lease.
    Visible,
    /// Visible demand that needs the full scratch allowance.
    Retry(DecodeCredit),
}

/// Input and scratch credit requested after the decoder's budget checks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DecodeCredit {
    /// Input credit including provider-open allocations.
    pub input: u64,
    /// Total scratch credit after the provider has reported its requirement.
    pub scratch: Option<u64>,
}

impl DecodeCredit {
    pub(super) fn exceeds(self, reserved: Bytes) -> bool {
        self.input > reserved.input
            || self
                .scratch
                .is_some_and(|scratch| scratch > reserved.scratch)
    }

    pub(super) fn merge(self, other: Self) -> Self {
        Self {
            input: self.input.max(other.input),
            scratch: self.scratch.max(other.scratch),
        }
    }
}

/// Why an admitted decode produced no pixels.
#[derive(Clone, Debug)]
pub enum DecodeFailure {
    /// Provider-open or pixel decode needs a larger lease.
    Credit {
        /// Required input and scratch credit.
        bytes: DecodeCredit,
        /// Diagnostic if that credit cannot be admitted.
        error: String,
    },
    /// Read, revision or codec failure to display.
    Page(String),
    /// The page's mount stopped answering reads and is quarantined. The failure
    /// is recoverable: the user can retry, which asks the mount again, or open
    /// the book from elsewhere.
    Blocked,
}

/// What the reader says when a page's mount stopped answering.
pub const MOUNT_BLOCKED_NOTICE: &str =
    "This book's mount is not answering. Reload the book to retry, or open it from elsewhere.";

impl DecodeFailure {
    /// The message to show for a page that did not decode.
    pub(super) fn into_message(self) -> String {
        match self {
            Self::Credit { error, .. } | Self::Page(error) => error,
            Self::Blocked => MOUNT_BLOCKED_NOTICE.into(),
        }
    }
}

/// How long the service lets a read wait on a mount before it calls the mount
/// blocked and quarantines it. Reads are watched only where a mount can stop
/// answering them: a ZIP or image on a network mount.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MountPolicy {
    /// How long after its demand was cancelled a read may stay in flight.
    pub cancel_grace: Duration,
    /// How long a read may wait while its page is still wanted. A slow link
    /// must not read as a dead one, so this is far above one chunk's time.
    pub stall_limit: Duration,
    /// How often the service looks at the reads in flight.
    pub poll: Duration,
}

impl Default for MountPolicy {
    fn default() -> Self {
        Self {
            cancel_grace: Duration::from_millis(250),
            stall_limit: Duration::from_secs(5),
            poll: Duration::from_millis(50),
        }
    }
}

/// Identity of the pixels shared between reader windows.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct DecodeKey {
    /// Revision of the source file or containing archive.
    pub source: RootLocator,
    /// Archive member key scoped to that revision.
    pub member: Option<DecodeMember>,
    /// Version of the provider registry and pixel-affecting policy.
    pub provider: Arc<str>,
    /// Name hint used by provider selection.
    pub name: Arc<str>,
    /// Requested raster.
    pub quality: Quality,
}

/// Description carried forward from the preview for full-resolution admission.
#[derive(Clone, Copy, Debug)]
pub struct DetailHint {
    /// Input credit proved when opening the preview's provider.
    pub input: u64,
    /// Final oriented pixel extent used for actual-size layout.
    pub oriented_size: (u32, u32),
    /// Full-resolution frame bytes before source resizing.
    pub frame_bytes: u64,
    /// Largest full-resolution frame the host decodes in the page's pixel
    /// format; a larger frame keeps the preview.
    pub frame_limit: u64,
    /// Peak output credit through resizing, orientation and pyramid assembly.
    pub peak_output: u64,
    /// Provider workspace needed by a full decode.
    pub scratch: u64,
    /// The cheaper reserve of a page deeper than 8 bits decoded narrowed
    /// to `Rgba8`, for when its own does not fit; `None` for an 8-bit page.
    pub narrowed: Option<NarrowedDetail>,
}

/// The output of a deep page's detail decoded narrowed to `Rgba8`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NarrowedDetail {
    /// Full-resolution frame bytes at 4 bytes a pixel.
    pub frame_bytes: u64,
    /// Peak output credit through resizing, orientation and pyramid assembly.
    pub peak_output: u64,
}

/// Result supplied by a still worker.
pub struct DecodeOutput {
    /// Raster and name for presentation.
    pub page: LoadedPage,
    /// Exact retained raster bytes.
    pub bytes: u64,
    /// Oriented display size at full quality, before preview sampling.
    pub display_size: (f64, f64),
    /// Lease estimate for detail, if the preview does not already have it.
    pub detail: Option<DetailHint>,
}

type DecodeFn = Arc<
    dyn Fn(Arc<AtomicBool>, ArchiveProgress) -> Result<DecodeOutput, DecodeFailure> + Send + Sync,
>;

/// Reports actual packed reads for the scheduler's active archive attempt.
#[derive(Default)]
pub struct ArchiveProgress(Option<(Attempt, WeakSender<Message>)>);

impl ArchiveProgress {
    /// Publishes a worker sample, or ends the seek with `None`.
    pub fn report(&self, sample: Option<MemberProgress>) {
        if let Some((attempt, inbox)) = &self.0
            && let Some(inbox) = inbox.upgrade()
        {
            let _ = inbox.try_send(Message::ArchiveProgress(*attempt, sample));
        }
    }
}

/// A thumbnail's identity in the shared scheduler: the page, named as its
/// preview decode is (source revision, member, provider and name), and the
/// scale and encoding that make it (`ThumbnailPolicy::generation`). Windows
/// and controls that ask for the same key share one job and one resident
/// result.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ThumbnailKey {
    /// The page, with [`Quality::Preview`].
    pub page: DecodeKey,
    /// The thumbnail policy's generation.
    pub generation: u32,
}

/// Makes a thumbnail's opaque pixels, checking the cancel flag between steps.
pub type ThumbnailWork =
    Arc<dyn Fn(Arc<AtomicBool>) -> Result<Bgra8Image, DecodeFailure> + Send + Sync>;

/// A thumbnail prepared from an immutable book snapshot: its identity and
/// its scheduler work, which reserves what its way of making it needs.
pub struct ThumbnailJob {
    /// Content identity.
    pub key: ThumbnailKey,
    /// Worker, device, service bucket and byte lease.
    pub work: Work<ThumbnailWork>,
    /// What a watchdog sees of the reads it makes, if its mount can stop
    /// answering them.
    pub guard: Option<Arc<dyn ReadGuard>>,
}

/// Decode prepared from an immutable book snapshot.
pub struct DecodeJob {
    /// Content identity.
    pub key: DecodeKey,
    /// Immutable worker descriptor and lease.
    pub work: Work<DecodeFn>,
    /// What a watchdog sees of the reads it makes, if its mount can stop
    /// answering them.
    pub guard: Option<Arc<dyn ReadGuard>>,
}

/// Where a reopened book starts, in the order the book is in when the reader
/// asks. The reader keeps that page through its own sort.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StartPage {
    /// The page ordinal.
    pub index: usize,
    /// The physical half to show if that page divides.
    pub half: Option<Half>,
}

/// What a reader has on screen, reported once it settles.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shown<'a> {
    /// The lowest page ordinal in the frame, in the current order.
    pub index: usize,
    /// The half of a divided page, if the frame is one.
    pub half: Option<Half>,
    /// The settings of the open book.
    pub setting: &'a BookSetting,
}

/// Result of settling a book's listing once the first preview has been shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SettledListing {
    /// Complete page count of the book.
    pub count: std::num::NonZeroUsize,
    /// Anchor ordinal in the completed, sorted listing.
    pub index: usize,
    /// Half of a divided page to resume on when `reset_half` is set.
    pub half: Option<Half>,
    /// Whether `half` replaces the anchor's current half.
    pub reset_half: bool,
    /// Whether the settled page at `index` is the same physical page and
    /// decoded label that was shown provisionally at index `0`.
    pub same_page: bool,
}

/// Native still-image book access.
pub trait ScheduledBook: Send + 'static {
    /// Initial settings recovered by the book opener off the UI thread, if any.
    fn initial_settings(&mut self) -> Option<BookSetting> {
        None
    }

    /// The page to reopen on, for a book remembered from an earlier session.
    /// `None` opens on the first page of the order the reader asks for.
    fn start(&self) -> Option<StartPage> {
        None
    }

    /// The window title for the book that opened, when it is not the one the
    /// reader was made with, such as the folder opened for one of its
    /// pictures. `None` keeps the title.
    fn title(&self) -> Option<String> {
        None
    }

    /// Called off the foreground thread whenever the frame on screen or the
    /// book's settings change, so the book can be remembered.
    fn shown(&mut self, _shown: Shown<'_>) {}

    /// Shares the current metadata and order when the book supports page lists.
    fn listing(&self) -> Option<Arc<dyn lt_core::page_order::PageListing>> {
        None
    }

    /// Thumbnails for the occurrences of the current listing, when the book
    /// makes them. Asked for with each listing.
    fn thumbnails(&self) -> Option<Arc<dyn super::ThumbnailSource>> {
        None
    }

    /// Changes traversal order and returns the anchor's new ordinal, if supported.
    fn sort(
        &mut self,
        _mode: lt_core::book_setting::PageSortMode,
        _anchor: usize,
    ) -> Option<usize> {
        None
    }

    /// Whether this book is showing a provisional page outside its full
    /// listing until [`Self::settle_listing`] completes.
    fn is_provisional(&self) -> bool {
        false
    }

    /// Whether [`Self::settle_listing`] performs blocking I/O and should run
    /// off the executor thread so UI updates and window close are not blocked.
    fn listing_pending(&self) -> bool {
        self.is_provisional()
    }

    /// Update the provisional listing once the first preview arrives.
    ///
    /// # Errors
    ///
    /// The book error to display if the listing fails.
    fn finish_listing(
        &mut self,
        anchor: usize,
    ) -> Result<Option<(std::num::NonZeroUsize, usize)>, String>;

    /// Settle the provisional listing once the first preview arrives, using
    /// `book_setting` when reconciling a provisional remembered resume.
    ///
    /// # Errors
    ///
    /// The book error to display if the listing fails.
    fn settle_listing(
        &mut self,
        anchor: usize,
        _book_setting: &lt_core::book_setting::BookSetting,
        _cancelled: &Arc<AtomicBool>,
    ) -> Result<Option<SettledListing>, String> {
        self.finish_listing(anchor).map(|settled| {
            settled.map(|(count, index)| SettledListing {
                count,
                index,
                half: None,
                reset_half: false,
                same_page: false,
            })
        })
    }

    /// Prepare one decode and its lease without allocating raster pixels.
    ///
    /// # Errors
    ///
    /// The page error to display when a visible job cannot be prepared.
    fn job(
        &self,
        index: usize,
        quality: Quality,
        detail: Option<DetailHint>,
        urgency: DecodeUrgency,
        limits: Limits,
    ) -> Result<DecodeJob, String>;
}

pub(super) struct Fetch {
    pub job: DecodeJob,
    pub demand: Demand<DecodeKey>,
}

pub(super) struct Ready {
    pub epoch: u64,
    pub key: Arc<DecodeKey>,
    pub value: Result<PagePixels, DecodeFailure>,
}

pub(super) struct ArchiveUpdate {
    pub epoch: u64,
    pub key: Arc<DecodeKey>,
    pub sample: Option<MemberProgress>,
}

struct ArchiveNotices {
    sender: lt_sched::Latest<ArchiveUpdate>,
    active: Option<(u64, Attempt)>,
}

impl ArchiveNotices {
    fn report(&mut self, attempt: Attempt, update: ArchiveUpdate) {
        let active = Some((update.epoch, attempt));
        if update.sample.is_some() {
            self.active = active;
        } else if self.active == active {
            self.active = None;
        } else {
            return;
        }
        self.sender.request(update);
    }
}

pub(super) type SeedTile = (TileKey, Arc<RenderImage>);

pub(super) struct Decoded {
    output: DecodeOutput,
    top: SeedTile,
}

impl Decoded {
    fn new(output: DecodeOutput) -> (Self, u64) {
        let top = render_top_sprite(output.page.sprites.as_ref());
        let bytes = output.bytes + top.1.as_bytes(0).expect("sprite has a frame").len() as u64;
        (Self { output, top }, bytes)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum ResourceKey {
    Page(Arc<DecodeKey>),
    Tile(Arc<DecodeKey>, TileKey),
    Thumbnail(Arc<ThumbnailKey>),
    Motion(u64),
}

enum Pixels {
    Page(Box<Decoded>),
    /// A tile or a thumbnail: one image ready to draw.
    Tile(Arc<RenderImage>),
    Motion(MotionPixels),
}

pub(super) type MotionWork =
    Arc<dyn Fn(Arc<AtomicBool>) -> Result<(MotionPixels, u64), DecodeFailure> + Send + Sync>;

struct MotionOwner {
    id: u64,
    inbox: WeakSender<Message>,
    cancel: Option<Arc<AtomicBool>>,
}

impl Drop for MotionOwner {
    fn drop(&mut self) {
        if let Some(cancel) = &self.cancel {
            cancel.store(true, Ordering::Release);
        }
        if let Some(inbox) = self.inbox.upgrade() {
            let _ = inbox.try_send(Message::CloseMotion(self.id));
        }
    }
}

/// A private animation result. Drop its residency pin before invalidating
/// the scheduler entry so the last holder returns the charge immediately.
pub(crate) struct MotionLease {
    pixels: Lease<Pixels>,
    _owner: MotionOwner,
}

impl MotionLease {
    pub(super) fn pixels(&self) -> &MotionPixels {
        let Pixels::Motion(pixels) = &*self.pixels else {
            unreachable!("animation result has animation pixels")
        };
        pixels
    }
}

#[derive(Clone)]
pub(super) struct PagePixels {
    pixels: Lease<Pixels>,
    key: Arc<DecodeKey>,
}

impl std::ops::Deref for PagePixels {
    type Target = Decoded;

    fn deref(&self) -> &Decoded {
        let Pixels::Page(page) = &*self.pixels else {
            unreachable!("page result has page pixels")
        };
        page
    }
}

impl PagePixels {
    pub(super) fn key(&self) -> &DecodeKey {
        &self.key
    }

    pub(super) fn ptr_eq(&self, other: &Self) -> bool {
        self.pixels.ptr_eq(&other.pixels)
    }
}

pub(crate) struct TilePixels {
    lease: Option<Lease<Pixels>>,
    inbox: WeakSender<Message>,
}

/// A resident thumbnail, held as a resident tile is: while a window holds
/// it, the background pool keeps it.
pub(crate) type ThumbnailPixels = TilePixels;

/// What a thumbnail request is answered with.
pub(crate) type ThumbnailReply = Result<ThumbnailPixels, DecodeFailure>;

impl TilePixels {
    pub(crate) fn image(&self) -> &Arc<RenderImage> {
        let Some(Pixels::Tile(image)) = self.lease.as_deref() else {
            unreachable!("tile result has tile pixels")
        };
        image
    }
}

impl Drop for TilePixels {
    fn drop(&mut self) {
        self.lease.take();
        if let Some(inbox) = self.inbox.upgrade() {
            let _ = inbox.try_send(Message::Wake);
        }
    }
}

pub(crate) struct TileClient {
    service: DecodeService,
    owner: u64,
    page: Arc<DecodeKey>,
}

impl TileClient {
    pub(crate) fn request(
        &self,
        source: Arc<dyn SpriteSource>,
        key: TileKey,
    ) -> Receiver<TilePixels> {
        let (reply, output) = async_channel::bounded(1);
        let resource = ResourceKey::Tile(Arc::clone(&self.page), key);
        let _ = self.service.inbox.try_send(Message::Tile {
            owner: self.owner,
            resource,
            key,
            source,
            reply,
        });
        output
    }

    /// The decoded bytes every lease of the service shares, tiles included.
    pub(crate) const fn decoded_bytes(&self) -> u64 {
        self.service.limits.decoded
    }

    pub(crate) fn cancel_tile(&self, key: TileKey) {
        let _ = self.service.inbox.try_send(Message::CancelTile {
            owner: self.owner,
            resource: ResourceKey::Tile(Arc::clone(&self.page), key),
        });
    }

    pub(crate) fn cancel(&mut self) {
        let owner = std::mem::replace(&mut self.owner, self.service.owner());
        let _ = self.service.inbox.try_send(Message::Close(owner));
    }
}

impl Drop for TileClient {
    fn drop(&mut self) {
        let _ = self.service.inbox.try_send(Message::Close(self.owner));
    }
}

/// One window's thumbnail demand. Each request is a [`Group::Background`]
/// subscription of its own, so dropping one cell's request leaves the others.
pub(crate) struct ThumbnailClient {
    service: DecodeService,
    owner: u64,
}

impl ThumbnailClient {
    /// Asks for a thumbnail. `distance` counts cells from the visible ones,
    /// so nearer thumbnails win when room runs out.
    pub(crate) fn request(&self, job: ThumbnailJob, distance: u8) -> Receiver<ThumbnailReply> {
        let (reply, output) = async_channel::bounded(1);
        let ThumbnailJob {
            key,
            work:
                Work {
                    data,
                    device,
                    service,
                    cpu,
                    bytes,
                },
            guard,
        } = job;
        let work = Work {
            data: Worker::new(
                device,
                guard,
                Arc::new(move |cancelled| {
                    let image = data(cancelled)?;
                    let bytes = u64::try_from(image.as_bytes().len()).expect("fits u64");
                    Ok((Pixels::Tile(Arc::new(render_image(image))), bytes))
                }),
            ),
            device,
            service,
            cpu,
            bytes,
        };
        let _ = self.service.inbox.try_send(Message::Thumbnail {
            owner: self.owner,
            resource: ResourceKey::Thumbnail(Arc::new(key)),
            distance,
            work,
            reply,
        });
        output
    }

    /// The limits the shared scheduler runs under.
    pub(crate) const fn limits(&self) -> Limits {
        self.service.limits
    }

    /// Withdraws this window's request. A job no one else wants stops.
    pub(crate) fn cancel(&self, key: &ThumbnailKey) {
        let _ = self.service.inbox.try_send(Message::CancelThumbnail {
            owner: self.owner,
            resource: ResourceKey::Thumbnail(Arc::new(key.clone())),
        });
    }
}

impl Drop for ThumbnailClient {
    fn drop(&mut self) {
        let _ = self.service.inbox.try_send(Message::Close(self.owner));
    }
}

struct PinnedSprites {
    lease: Option<PagePixels>,
    inbox: WeakSender<Message>,
}

impl Drop for PinnedSprites {
    fn drop(&mut self) {
        self.lease.take();
        if let Some(inbox) = self.inbox.upgrade() {
            let _ = inbox.try_send(Message::Wake);
        }
    }
}

impl SpriteSource for PinnedSprites {
    fn pyramid(&self) -> &Pyramid {
        self.lease.as_ref().unwrap().output.page.sprites.pyramid()
    }

    fn layout_size(&self) -> Option<(u32, u32)> {
        self.lease
            .as_ref()
            .unwrap()
            .output
            .page
            .sprites
            .layout_size()
    }

    fn sprite(&self, key: TileKey) -> Bgra8Image {
        self.lease.as_ref().unwrap().output.page.sprites.sprite(key)
    }

    fn uses_bitmap_preview(&self) -> bool {
        self.lease
            .as_ref()
            .unwrap()
            .output
            .page
            .sprites
            .uses_bitmap_preview()
    }

    fn read_guard(&self) -> Option<Arc<dyn ReadGuard>> {
        self.lease
            .as_ref()
            .unwrap()
            .output
            .page
            .sprites
            .read_guard()
    }

    fn color_diagnostics(&self) -> Option<&lt_raster::color::ColorDiagnostics> {
        self.lease
            .as_ref()
            .unwrap()
            .output
            .page
            .sprites
            .color_diagnostics()
    }

    fn tile_read(&self, key: TileKey) -> Option<TileRead> {
        self.lease
            .as_ref()
            .unwrap()
            .output
            .page
            .sprites
            .tile_read(key)
    }

    fn decode_sprite(
        &self,
        key: TileKey,
        cancelled: &Arc<AtomicBool>,
    ) -> Result<Bgra8Image, String> {
        self.lease
            .as_ref()
            .unwrap()
            .output
            .page
            .sprites
            .decode_sprite(key, cancelled)
    }
}

enum Message {
    Open(u64, Sender<Ready>, lt_sched::Latest<ArchiveUpdate>),
    Replace(Subscriber, Vec<Fetch>),
    Fetch(Subscriber, Vec<Fetch>),
    Tile {
        owner: u64,
        resource: ResourceKey,
        key: TileKey,
        source: Arc<dyn SpriteSource>,
        reply: Sender<TilePixels>,
    },
    CancelTile {
        owner: u64,
        resource: ResourceKey,
    },
    Thumbnail {
        owner: u64,
        resource: ResourceKey,
        distance: u8,
        work: Work<Worker>,
        reply: Sender<ThumbnailReply>,
    },
    CancelThumbnail {
        owner: u64,
        resource: ResourceKey,
    },
    Motion {
        owner: u64,
        work: Work<Worker>,
        reply: Sender<Result<Lease<Pixels>, DecodeFailure>>,
    },
    CloseMotion(u64),
    Complete(Box<WorkerCompletion>),
    ArchiveProgress(Attempt, Option<MemberProgress>),
    /// The user asked to retry: reopen the mounts `owner` reads from.
    Retry(u64),
    Close(u64),
    Wake,
}

struct WorkerCompletion {
    attempt: Attempt,
    key: ResourceKey,
    bytes: Bytes,
    result: Result<(Pixels, u64), DecodeFailure>,
}

#[derive(Clone)]
pub(crate) struct DecodeService {
    inbox: Sender<Message>,
    start: Instant,
    owners: Arc<AtomicU64>,
    pub limits: Limits,
    /// The bytes the scheduler charges, resident and reserved, now and at
    /// most since a probe last took the peak.
    charged: Arc<[AtomicU64; 2]>,
}

impl Global for DecodeService {}

pub(super) struct Client {
    service: DecodeService,
    pub owner: u64,
    pub ready: Receiver<Ready>,
    pub archive_updates: Receiver<ArchiveUpdate>,
}

impl Drop for Client {
    fn drop(&mut self) {
        let _ = self.service.inbox.try_send(Message::Close(self.owner));
    }
}

/// A window's way to ask the shared service to reopen the mounts it reads
/// from, once the user retries.
#[derive(Clone)]
pub(super) struct MountRetry {
    service: DecodeService,
    owner: u64,
}

impl MountRetry {
    /// Lets the quarantined mounts this window reads from take work again,
    /// as far as their stuck workers allow.
    pub(super) fn request(&self) {
        let _ = self.service.inbox.try_send(Message::Retry(self.owner));
    }
}

impl Client {
    pub fn retry(&self) -> MountRetry {
        MountRetry {
            service: self.service.clone(),
            owner: self.owner,
        }
    }

    pub fn now(&self) -> Duration {
        self.service.start.elapsed()
    }

    pub const fn limits(&self) -> Limits {
        self.service.limits
    }

    pub fn submit(&self, epoch: u64, replace: bool, jobs: Vec<Fetch>) {
        let subscriber = Subscriber {
            owner: self.owner,
            epoch,
        };
        let message = if replace {
            Message::Replace(subscriber, jobs)
        } else {
            Message::Fetch(subscriber, jobs)
        };
        let _ = self.service.inbox.try_send(message);
    }

    pub fn tile_service(&self) -> DecodeService {
        self.service.clone()
    }

    pub fn page(&self, value: &PagePixels) -> (PageResult, SeedTile) {
        let page = &value.output.page;
        let sprites = Arc::new(PinnedSprites {
            lease: Some(value.clone()),
            inbox: self.service.inbox.downgrade(),
        });
        (
            Ok(LoadedPage {
                animation: page.animation.clone(),
                video: page.video.clone(),
                vector: page.vector.clone(),
                name: page.name.clone(),
                pixel_aspect: page.pixel_aspect,
                sprites,
            }),
            value.top.clone(),
        )
    }
}

impl Decoded {
    pub(super) fn dimensions(&self) -> (f64, f64) {
        self.output.display_size
    }

    pub(super) const fn detail(&self) -> Option<DetailHint> {
        self.output.detail
    }
}

impl DecodeService {
    pub(super) async fn motion(
        &self,
        work: Work<MotionWork>,
        guard: Option<Arc<dyn ReadGuard>>,
        cancel: Arc<AtomicBool>,
    ) -> Result<Arc<MotionLease>, DecodeFailure> {
        let mut owner = MotionOwner {
            id: self.owner(),
            inbox: self.inbox.downgrade(),
            cancel: Some(cancel),
        };
        let (reply, answer) = async_channel::bounded(1);
        let Work {
            data,
            device,
            service,
            cpu,
            bytes,
        } = work;
        let run = Arc::new(move |cancelled| {
            data(cancelled).map(|(pixels, resident)| (Pixels::Motion(pixels), resident))
        });
        self.inbox
            .try_send(Message::Motion {
                owner: owner.id,
                work: Work {
                    data: Worker::new(device, guard, run),
                    device,
                    service,
                    cpu,
                    bytes,
                },
                reply,
            })
            .map_err(|_| DecodeFailure::Page("Decode service stopped".into()))?;
        let pixels = answer
            .recv()
            .await
            .map_err(|_| DecodeFailure::Page("Animation request was cancelled".into()))??;
        owner.cancel = None;
        Ok(Arc::new(MotionLease {
            pixels,
            _owner: owner,
        }))
    }

    pub fn shared(cx: &mut App, limits: Limits) -> Self {
        Self::start(cx, limits, MountPolicy::default())
    }

    /// The process-wide service, started under `limits` and `policy` if no
    /// window has started it yet.
    pub fn start(cx: &mut App, limits: Limits, policy: MountPolicy) -> Self {
        if let Some(service) = cx.try_global::<Self>() {
            return service.clone();
        }
        let (inbox, messages) = async_channel::unbounded();
        let start = Instant::now();
        let executor = cx.background_executor().clone();
        let mut scheduler = Scheduler::new(limits);
        let service = Self {
            inbox,
            start,
            owners: Arc::new(AtomicU64::new(1)),
            limits: scheduler.limits(),
            charged: Arc::new([AtomicU64::new(0), AtomicU64::new(0)]),
        };
        let replies = service.inbox.downgrade();
        let charged = Arc::clone(&service.charged);
        cx.background_executor()
            .spawn(async move {
                let mut notices = Notices {
                    windows: HashMap::new(),
                    archive_updates: HashMap::new(),
                    hints: CreditHints::default(),
                    tiles: HashMap::new(),
                    thumbnails: HashMap::new(),
                    motion: HashMap::new(),
                    inbox: replies.clone(),
                    reads: HashMap::new(),
                };
                let mut watched = HashMap::<Attempt, Watched>::new();
                let mut dispatched_at = Duration::ZERO;
                loop {
                    // Reads in flight are looked at every `poll` while any
                    // could be stuck, besides when a job becomes eligible.
                    let watchdog = (!watched.is_empty()).then(|| start.elapsed() + policy.poll);
                    let wake = [scheduler.wake_after(dispatched_at), watchdog]
                        .into_iter()
                        .flatten()
                        .min();
                    let Ok(message) = next_message(&messages, &executor, wake, start).await else {
                        break;
                    };
                    match message {
                        Message::Open(owner, reply, archive_updates) => {
                            notices.windows.insert(owner, reply);
                            notices.archive_updates.insert(
                                owner,
                                ArchiveNotices {
                                    sender: archive_updates,
                                    active: None,
                                },
                            );
                        }
                        Message::Close(owner) => {
                            notices.windows.remove(&owner);
                            notices.archive_updates.remove(&owner);
                            notices.reads.remove(&owner);
                            notices.hints.close(owner);
                            notices.tiles.retain(|(id, _), _| *id != owner);
                            notices.thumbnails.retain(|(id, _), _| *id != owner);
                            scheduler.close(owner);
                        }
                        Message::Replace(subscriber, jobs) => {
                            let keys: Vec<_> = jobs
                                .iter()
                                .map(|fetch| ResourceKey::Page(Arc::new(fetch.job.key.clone())))
                                .collect();
                            notices.hints.retarget(subscriber, &keys);
                            scheduler.retarget(subscriber, &keys);
                            subscribe(&mut scheduler, &mut notices, subscriber, jobs);
                        }
                        Message::Fetch(subscriber, jobs) => {
                            subscribe(&mut scheduler, &mut notices, subscriber, jobs)
                        }
                        Message::Tile {
                            owner,
                            resource,
                            key,
                            source,
                            reply,
                        } => {
                            let id = Subscriber { owner, epoch: 0 };
                            scheduler.advance(id);
                            let bytes = source.pyramid().grid().sprite_bytes();
                            notices.tiles.insert((owner, resource.clone()), reply);
                            let read = source.tile_read(key);
                            let device = read.map_or(Device::Memory, |read| {
                                if read.serial {
                                    Device::Serial(read.volume)
                                } else {
                                    Device::Local(read.volume)
                                }
                            });
                            let guard = source.read_guard();
                            let work = Work {
                                data: Worker::new(
                                    device,
                                    guard,
                                    Arc::new(move |cancelled: Arc<AtomicBool>| {
                                        let sprite = source
                                            .decode_sprite(key, &cancelled)
                                            .map_err(DecodeFailure::Page)?;
                                        Ok((Pixels::Tile(Arc::new(render_image(sprite))), bytes))
                                    }),
                                ),
                                device,
                                service: u32::from(read.is_some()),
                                cpu: 1,
                                bytes: Bytes {
                                    input: read.map_or(0, |read| read.input),
                                    scratch: read.map_or(0, |read| read.scratch),
                                    output: bytes,
                                },
                            };
                            admit(
                                &mut scheduler,
                                &mut notices,
                                id,
                                resource,
                                Demand {
                                    group: Group::VisibleRefinement,
                                    deadline: start.elapsed(),
                                    earliest: Duration::ZERO,
                                    after: Vec::new(),
                                    distance: 0,
                                },
                                work,
                            );
                        }
                        Message::CancelTile { owner, resource } => {
                            scheduler.cancel(Subscriber { owner, epoch: 0 }, &resource);
                            notices.tiles.remove(&(owner, resource));
                        }
                        Message::Thumbnail {
                            owner,
                            resource,
                            distance,
                            work,
                            reply,
                        } => {
                            let id = Subscriber { owner, epoch: 0 };
                            scheduler.advance(id);
                            notices.thumbnails.insert((owner, resource.clone()), reply);
                            let demand =
                                lt_sched::thumbnail::demand(lt_sched::thumbnail::Visible {
                                    distance,
                                    deadline: start.elapsed(),
                                });
                            admit(&mut scheduler, &mut notices, id, resource, demand, work);
                        }
                        Message::CancelThumbnail { owner, resource } => {
                            scheduler.cancel(Subscriber { owner, epoch: 0 }, &resource);
                            notices.thumbnails.remove(&(owner, resource));
                        }
                        Message::Motion { owner, work, reply } => {
                            let id = Subscriber { owner, epoch: 0 };
                            scheduler.advance(id);
                            notices.motion.insert(owner, reply);
                            admit(
                                &mut scheduler,
                                &mut notices,
                                id,
                                ResourceKey::Motion(owner),
                                Demand {
                                    group: Group::VisibleRefinement,
                                    deadline: start.elapsed(),
                                    earliest: Duration::ZERO,
                                    after: Vec::new(),
                                    distance: 0,
                                },
                                work,
                            );
                        }
                        Message::CloseMotion(owner) => {
                            notices.motion.remove(&owner);
                            notices.reads.remove(&owner);
                            scheduler.close(owner);
                            let _ = scheduler.invalidate(|key| *key == ResourceKey::Motion(owner));
                        }
                        Message::Complete(completion) => {
                            watched.remove(&completion.attempt);
                            complete(&mut scheduler, &mut notices, *completion, start.elapsed());
                        }
                        Message::ArchiveProgress(attempt, sample) => {
                            if let Some((ResourceKey::Page(key), subscribers)) =
                                scheduler.visible_previews(attempt)
                            {
                                for subscriber in subscribers {
                                    if let Some(window) =
                                        notices.archive_updates.get_mut(&subscriber.owner)
                                    {
                                        window.report(
                                            attempt,
                                            ArchiveUpdate {
                                                epoch: subscriber.epoch,
                                                key: Arc::clone(key),
                                                sample,
                                            },
                                        );
                                    }
                                }
                            }
                        }
                        Message::Retry(owner) => {
                            // A mount that is still stuck stays closed: its demand is
                            // refused with the notice again, so the result needs no report.
                            for device in notices.reads.get(&owner).into_iter().flatten() {
                                let _reopened = scheduler.retry_device(*device);
                            }
                        }
                        Message::Wake => {}
                    }
                    quarantine_stuck_reads(
                        &mut scheduler,
                        &mut notices,
                        &mut watched,
                        policy,
                        Instant::now(),
                    );
                    loop {
                        dispatched_at = start.elapsed();
                        let Some(work) = scheduler.dispatch(dispatched_at) else {
                            break;
                        };
                        let Dispatch {
                            key,
                            attempt,
                            data,
                            bytes,
                            cancelled,
                            ..
                        } = work;
                        let guard = data.guard.clone();
                        if let Some(guard) = &guard {
                            watched.insert(
                                attempt,
                                Watched {
                                    guard: Arc::clone(guard),
                                    cancelled: Arc::clone(&cancelled),
                                    cancelled_at: None,
                                },
                            );
                        }
                        let inbox = replies.clone();
                        let finish: Arc<dyn Fn(WorkerResult) + Send + Sync> =
                            Arc::new(move |result| {
                                if let Some(inbox) = inbox.upgrade() {
                                    let _ = inbox.try_send(Message::Complete(Box::new(
                                        WorkerCompletion {
                                            attempt,
                                            key: key.clone(),
                                            bytes,
                                            result,
                                        },
                                    )));
                                }
                            });
                        let refused = Arc::clone(&finish);
                        let progress = ArchiveProgress(Some((attempt, replies.clone())));
                        let run = move || {
                            let result = if cancelled.load(Ordering::Acquire) {
                                Err(DecodeFailure::Page("Decode cancelled".into()))
                            } else {
                                (data.run)(cancelled, progress)
                            };
                            // A frame worker can hold the session lease.
                            // Release its captures before ending its attempt.
                            drop(data);
                            finish(result);
                        };
                        if guard.is_some() {
                            // A read that never returns keeps its thread for good, so
                            // it must not be one the executor's pool, or this actor, needs.
                            if let Err(error) = std::thread::Builder::new()
                                .name("lt-mount-read".into())
                                .spawn(run)
                            {
                                refused(Err(DecodeFailure::Page(format!(
                                    "Could not start a read — {error}"
                                ))));
                            }
                        } else {
                            executor.spawn(async move { run() }).detach();
                        }
                    }
                    while let Some((key, subscribers)) = scheduler.reject_quarantined() {
                        for id in subscribers {
                            notices.notify(id, key.clone(), Err(DecodeFailure::Blocked));
                        }
                    }
                    while let Some((key, subscribers)) = scheduler
                        .reject_pinned(dispatched_at, |key| {
                            matches!(key, ResourceKey::Page(_) | ResourceKey::Motion(_))
                        })
                    {
                        for id in subscribers {
                            notices.notify(
                                id,
                                key.clone(),
                                Err(DecodeFailure::Page(
                                    "Shared decoded memory is pinned by visible pages".into(),
                                )),
                            );
                        }
                    }
                    // Dispatch is where reservations grow, so this is the peak.
                    let [now, peak] = &*charged;
                    now.store(scheduler.charged_bytes(), Ordering::Relaxed);
                    peak.fetch_max(scheduler.charged_bytes(), Ordering::Relaxed);
                }
            })
            .detach();
        cx.set_global(service.clone());
        service
    }

    fn owner(&self) -> u64 {
        self.owners.fetch_add(1, Ordering::Relaxed)
    }

    /// The most bytes the scheduler charged since the last call, counting
    /// what it still charges.
    pub fn take_charged_peak(&self) -> u64 {
        let [now, peak] = &*self.charged;
        let now = now.load(Ordering::Relaxed);
        peak.swap(now, Ordering::Relaxed).max(now)
    }

    pub fn tiles(&self, page: DecodeKey) -> TileClient {
        TileClient {
            owner: self.owner(),
            service: self.clone(),
            page: Arc::new(page),
        }
    }

    pub(crate) fn thumbnails(&self) -> ThumbnailClient {
        ThumbnailClient {
            owner: self.owner(),
            service: self.clone(),
        }
    }

    pub(super) fn client(&self) -> Client {
        let owner = self.owner();
        let (reply, ready) = async_channel::unbounded();
        let (report, archive_updates) = lt_sched::Latest::channel();
        let _ = self.inbox.try_send(Message::Open(owner, reply, report));
        Client {
            service: self.clone(),
            owner,
            ready,
            archive_updates,
        }
    }
}

type WorkerResult = Result<(Pixels, u64), DecodeFailure>;

/// What a worker thread runs, and what a watchdog may ask of its reads.
#[derive(Clone)]
struct Worker {
    /// Reports the reads the work makes, if its mount can stop answering them.
    guard: Option<Arc<dyn ReadGuard>>,
    run: Arc<dyn Fn(Arc<AtomicBool>, ArchiveProgress) -> WorkerResult + Send + Sync>,
}

impl Worker {
    /// Work that reads `device`. Only a serial bucket's reads are watched: the
    /// scheduler runs one execution of it at a time, so a read in flight is
    /// that execution's, which a guard shared by several could not tell.
    fn new(
        device: Device,
        guard: Option<Arc<dyn ReadGuard>>,
        run: Arc<dyn Fn(Arc<AtomicBool>) -> WorkerResult + Send + Sync>,
    ) -> Self {
        let guard = guard.filter(|_| matches!(device, Device::Serial(_)));
        Self {
            guard,
            run: Arc::new(move |cancelled, _| run(cancelled)),
        }
    }
}

type Table = Scheduler<ResourceKey, Worker, Pixels>;

/// An execution whose reads a watchdog follows until it returns or its
/// mount is quarantined.
struct Watched {
    guard: Arc<dyn ReadGuard>,
    cancelled: Arc<AtomicBool>,
    /// When the service first saw the demand cancelled.
    cancelled_at: Option<Instant>,
}

/// Quarantines the mount of every execution stuck in a read: one still
/// reading `cancel_grace` after its demand was cancelled, or `stall_limit`
/// into a read the reader still waits on. The scheduler frees the stuck
/// worker's slots and fails its subscribers, who are told so at once, along
/// with the demand that waits on the mount.
fn quarantine_stuck_reads(
    scheduler: &mut Table,
    notices: &mut Notices,
    watched: &mut HashMap<Attempt, Watched>,
    policy: MountPolicy,
    now: Instant,
) {
    let stuck: Vec<Attempt> = watched
        .iter_mut()
        .filter_map(|(attempt, watch)| {
            if watch.cancelled_at.is_none() && watch.cancelled.load(Ordering::Acquire) {
                watch.cancelled_at = Some(now);
            }
            let reading = watch.guard.stalled_for(now)?;
            // A read that began after the cancel is another's, not a stuck one:
            // the stuck read has been in flight since before it.
            let stuck = match watch.cancelled_at {
                Some(at) => {
                    now.saturating_duration_since(at) >= policy.cancel_grace
                        && reading >= policy.cancel_grace
                }
                None => reading >= policy.stall_limit,
            };
            stuck.then_some(*attempt)
        })
        .collect();
    for attempt in stuck {
        let Some(watch) = watched.remove(&attempt) else {
            continue;
        };
        if let Some(blocked) = scheduler.quarantine(attempt) {
            // Later reads of the book fail at once, and the stuck read's bytes
            // are discarded when it returns.
            watch.guard.abandon();
            for id in blocked.subscribers {
                notices.notify(id, blocked.key.clone(), Err(DecodeFailure::Blocked));
            }
        }
    }
}

async fn next_message(
    messages: &Receiver<Message>,
    executor: &BackgroundExecutor,
    wake: Option<Duration>,
    start: Instant,
) -> Result<Message, async_channel::RecvError> {
    if let Some(wake) = wake {
        future::race(messages.recv(), async {
            executor.timer(wake.saturating_sub(start.elapsed())).await;
            Ok(Message::Wake)
        })
        .await
    } else {
        messages.recv().await
    }
}

fn subscribe(scheduler: &mut Table, notices: &mut Notices, id: Subscriber, jobs: Vec<Fetch>) {
    for Fetch {
        job: DecodeJob { key, work, guard },
        demand,
    } in jobs
    {
        let Work {
            data,
            device,
            service,
            cpu,
            bytes,
        } = work;
        let work = Work {
            data: Worker {
                guard: guard.filter(|_| matches!(device, Device::Serial(_))),
                run: Arc::new(move |cancelled, progress| {
                    data(cancelled, progress).map(|output| {
                        let (decoded, bytes) = Decoded::new(output);
                        (Pixels::Page(Box::new(decoded)), bytes)
                    })
                }),
            },
            device,
            service,
            cpu,
            bytes,
        };
        let Demand {
            group,
            deadline,
            earliest,
            after,
            distance,
        } = demand;
        let demand = Demand {
            group,
            deadline,
            earliest,
            distance,
            after: after
                .into_iter()
                .map(|key| ResourceKey::Page(Arc::new(key)))
                .collect(),
        };
        admit(
            scheduler,
            notices,
            id,
            ResourceKey::Page(Arc::new(key)),
            demand,
            work,
        );
    }
}

fn complete(
    scheduler: &mut Table,
    notices: &mut Notices,
    completion: WorkerCompletion,
    now: Duration,
) {
    let WorkerCompletion {
        attempt,
        key,
        bytes,
        result,
    } = completion;
    let (value, error) = match result {
        Ok(value) => (Some(value), None),
        Err(error) => (None, Some(error)),
    };
    let Some(completed) = scheduler.complete(attempt, now, value) else {
        return;
    };
    let value = completed.value.ok_or_else(|| match error {
        Some(DecodeFailure::Credit {
            bytes: requested,
            error,
        }) if requested.exceeds(bytes) => {
            let requested = notices.hints.learn(&key, requested, &completed.subscribers);
            DecodeFailure::Credit {
                bytes: requested,
                error,
            }
        }
        Some(DecodeFailure::Credit { error, .. } | DecodeFailure::Page(error)) => {
            DecodeFailure::Page(error)
        }
        Some(DecodeFailure::Blocked) => DecodeFailure::Blocked,
        None => DecodeFailure::Page("Decode exceeded its byte lease".into()),
    });
    for id in completed.subscribers {
        notices.notify(id, key.clone(), value.clone());
    }
}

fn admit(
    scheduler: &mut Table,
    notices: &mut Notices,
    id: Subscriber,
    key: ResourceKey,
    demand: Demand<ResourceKey>,
    work: Work<Worker>,
) {
    if !scheduler.is_current(id) {
        return;
    }
    if work.device != Device::Memory {
        notices
            .reads
            .entry(id.owner)
            .or_default()
            .insert(work.device);
    }
    if let ResourceKey::Page(page) = &key
        && let Some(hint) = notices.hints.pages.get_mut(page)
        && hint.bytes.exceeds(work.bytes)
        && !scheduler.is_resident(&key)
    {
        hint.waiting.insert(id);
        if scheduler.promote_waiting(id, &key, &demand) {
            return;
        }
        let bytes = hint.bytes;
        scheduler.cancel(id, &key);
        notices.notify(
            id,
            key,
            Err(DecodeFailure::Credit {
                bytes,
                error: "Page requires more input or scratch credit".into(),
            }),
        );
        return;
    }
    match scheduler.subscribe(id, key.clone(), demand, work) {
        Subscription::Waiting => {
            if let ResourceKey::Page(page) = &key
                && let Some(hint) = notices.hints.pages.get_mut(page)
            {
                hint.waiting.insert(id);
            }
        }
        Subscription::Stale => {}
        Subscription::Resident(value) => notices.notify(id, key, Ok(value)),
        Subscription::TooLarge => notices.notify(
            id,
            key,
            Err(DecodeFailure::Page("Page exceeds the decode budget".into())),
        ),
    }
}

struct CreditHint {
    bytes: DecodeCredit,
    waiting: HashSet<Subscriber>,
}

// Credit belongs to outstanding interests. It survives activity on other
// keys and retires when those readers get a terminal reply or leave.
#[derive(Default)]
struct CreditHints {
    pages: HashMap<Arc<DecodeKey>, CreditHint>,
}

impl CreditHints {
    fn learn(
        &mut self,
        key: &ResourceKey,
        requested: DecodeCredit,
        ids: &[Subscriber],
    ) -> DecodeCredit {
        let ResourceKey::Page(page) = key else {
            return requested;
        };
        let hint = self
            .pages
            .entry(Arc::clone(page))
            .or_insert_with(|| CreditHint {
                bytes: requested,
                waiting: HashSet::new(),
            });
        hint.bytes = hint.bytes.merge(requested);
        hint.waiting.extend(ids.iter().copied());
        hint.bytes
    }

    fn finish(&mut self, page: &Arc<DecodeKey>, id: Subscriber) {
        if let Some(hint) = self.pages.get_mut(page) {
            hint.waiting.remove(&id);
            if hint.waiting.is_empty() {
                self.pages.remove(page);
            }
        }
    }

    fn retarget(&mut self, id: Subscriber, keys: &[ResourceKey]) {
        self.pages.retain(|key, hint| {
            let had_older = hint
                .waiting
                .iter()
                .any(|other| other.owner == id.owner && other.epoch < id.epoch);
            hint.waiting
                .retain(|other| other.owner != id.owner || other.epoch >= id.epoch);
            if had_older && keys.contains(&ResourceKey::Page(Arc::clone(key))) {
                hint.waiting.insert(id);
            }
            !hint.waiting.is_empty()
        });
    }

    fn close(&mut self, owner: u64) {
        self.pages.retain(|_, hint| {
            hint.waiting.retain(|id| id.owner != owner);
            !hint.waiting.is_empty()
        });
    }
}

struct Notices {
    hints: CreditHints,
    windows: HashMap<u64, Sender<Ready>>,
    archive_updates: HashMap<u64, ArchiveNotices>,
    tiles: HashMap<(u64, ResourceKey), Sender<TilePixels>>,
    thumbnails: HashMap<(u64, ResourceKey), Sender<ThumbnailReply>>,
    motion: HashMap<u64, Sender<Result<Lease<Pixels>, DecodeFailure>>>,
    inbox: WeakSender<Message>,
    /// The read buckets each window has asked for, which a retry reopens.
    reads: HashMap<u64, HashSet<Device>>,
}

impl Notices {
    fn notify(
        &mut self,
        id: Subscriber,
        resource: ResourceKey,
        value: Result<Lease<Pixels>, DecodeFailure>,
    ) {
        match resource {
            ResourceKey::Page(key) => {
                if !matches!(value, Err(DecodeFailure::Credit { .. })) {
                    self.hints.finish(&key, id);
                }
                if let Some(window) = self.windows.get(&id.owner) {
                    let page = value.map(|pixels| PagePixels {
                        pixels,
                        key: key.clone(),
                    });
                    let _ = window.try_send(Ready {
                        epoch: id.epoch,
                        key,
                        value: page,
                    });
                }
            }
            key @ ResourceKey::Tile(..) => {
                if let Some(reply) = self.tiles.remove(&(id.owner, key))
                    && let Ok(lease) = value
                {
                    let _ = reply.try_send(TilePixels {
                        lease: Some(lease),
                        inbox: self.inbox.clone(),
                    });
                }
            }
            key @ ResourceKey::Thumbnail(_) => {
                if let Some(reply) = self.thumbnails.remove(&(id.owner, key)) {
                    let _ = reply.try_send(value.map(|lease| TilePixels {
                        lease: Some(lease),
                        inbox: self.inbox.clone(),
                    }));
                }
            }
            ResourceKey::Motion(owner) => {
                if let Some(reply) = self.motion.remove(&owner) {
                    let _ = reply.try_send(value);
                }
            }
        }
    }
}

#[cfg(test)]
mod archive_progress_tests;

#[cfg(test)]
mod quarantine_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_second_window_cannot_restart_a_jpeg_with_stale_credit() {
        let mut scheduler = Table::new(Limits::default());
        let a = Subscriber { owner: 1, epoch: 0 };
        let b = Subscriber { owner: 2, epoch: 0 };
        let (send_a, ready_a) = async_channel::unbounded();
        let (send_b, ready_b) = async_channel::unbounded();
        let (inbox, _) = async_channel::unbounded();
        let mut notices = Notices {
            hints: CreditHints::default(),
            windows: HashMap::from([(a.owner, send_a), (b.owner, send_b)]),
            archive_updates: HashMap::new(),
            tiles: HashMap::new(),
            thumbnails: HashMap::new(),
            motion: HashMap::new(),
            inbox: inbox.downgrade(),
            reads: HashMap::new(),
        };
        scheduler.advance(a);
        scheduler.advance(b);
        let key = ResourceKey::Page(Arc::new(DecodeKey {
            source: RootLocator {
                path: "shared.jpg".into(),
                stamp: lt_core::locator::FileStamp {
                    id: None,
                    size: 1,
                    links: None,
                    modified: None,
                    changed: None,
                },
            },
            member: None,
            provider: "image@1".into(),
            name: "shared.jpg".into(),
            quality: Quality::Preview,
        }));
        let add = |scheduler: &mut Table, notices: &mut Notices, id, input, scratch| {
            admit(
                scheduler,
                notices,
                id,
                key.clone(),
                Demand {
                    group: Group::VisiblePreview,
                    deadline: Duration::ZERO,
                    earliest: Duration::ZERO,
                    after: vec![],
                    distance: 0,
                },
                Work {
                    data: Worker::new(
                        Device::Local(0),
                        None,
                        Arc::new(|_| unreachable!("the test controls completion")),
                    ),
                    device: Device::Local(0),
                    service: 0,
                    cpu: 1,
                    bytes: Bytes {
                        input,
                        scratch,
                        output: 1,
                    },
                },
            )
        };
        add(&mut scheduler, &mut notices, a, 1, 24);
        let probe = scheduler.dispatch(Duration::ZERO).unwrap();
        assert_eq!(probe.subscribers, [a]);
        let credit = DecodeCredit {
            input: 16,
            scratch: None,
        };
        complete(
            &mut scheduler,
            &mut notices,
            WorkerCompletion {
                attempt: probe.attempt,
                key: key.clone(),
                bytes: probe.bytes,
                result: Err(DecodeFailure::Credit {
                    bytes: credit,
                    error: "input".into(),
                }),
            },
            Duration::ZERO,
        );
        assert!(matches!(
            ready_a.try_recv().unwrap().value,
            Err(DecodeFailure::Credit { .. })
        ));
        for id in 3..=260 {
            let ResourceKey::Page(page) = &key else {
                unreachable!()
            };
            let mut other = (**page).clone();
            other.member = Some(lt_core::locator::DecodeMember::ZipSlot(id));
            notices.hints.learn(
                &ResourceKey::Page(Arc::new(other)),
                credit,
                &[Subscriber {
                    owner: id,
                    epoch: 0,
                }],
            );
        }

        // B arrives after the first failure but before A has issued its retry.
        add(&mut scheduler, &mut notices, b, 1, 24);
        assert!(scheduler.dispatch(Duration::ZERO).is_none());
        assert!(
            matches!(ready_b.try_recv().unwrap().value, Err(DecodeFailure::Credit { bytes, .. }) if bytes == credit)
        );

        add(&mut scheduler, &mut notices, a, 16, 24);
        let opened = scheduler.dispatch(Duration::ZERO).unwrap();
        add(&mut scheduler, &mut notices, b, 16, 24);
        let credit = DecodeCredit {
            input: 16,
            scratch: Some(32),
        };
        complete(
            &mut scheduler,
            &mut notices,
            WorkerCompletion {
                attempt: opened.attempt,
                key: key.clone(),
                bytes: opened.bytes,
                result: Err(DecodeFailure::Credit {
                    bytes: credit,
                    error: "scratch".into(),
                }),
            },
            Duration::ZERO,
        );
        for ready in [ready_a, ready_b] {
            assert!(
                matches!(ready.try_recv().unwrap().value, Err(DecodeFailure::Credit { bytes, .. }) if bytes == credit)
            );
        }

        add(&mut scheduler, &mut notices, a, 16, 32);
        add(&mut scheduler, &mut notices, b, 16, 32);
        let pixels = scheduler.dispatch(Duration::ZERO).unwrap();
        assert_eq!(pixels.subscribers, [a, b]);
        assert_eq!(pixels.bytes.scratch, 32);

        complete(
            &mut scheduler,
            &mut notices,
            WorkerCompletion {
                attempt: pixels.attempt,
                key: key.clone(),
                bytes: pixels.bytes,
                result: Err(DecodeFailure::Page("completed".into())),
            },
            Duration::ZERO,
        );
        let ResourceKey::Page(page) = &key else {
            unreachable!()
        };
        assert!(!notices.hints.pages.contains_key(page));
    }

    #[test]
    fn valid_interests_keep_credit_and_promote_the_running_prefetch() {
        let mut scheduler = Table::new(Limits::default());
        let (inbox, _) = async_channel::unbounded();
        let (send, ready) = async_channel::unbounded();
        let a = Subscriber { owner: 1, epoch: 0 };
        let b = Subscriber { owner: 2, epoch: 0 };
        let mut notices = Notices {
            hints: CreditHints::default(),
            windows: HashMap::from([(b.owner, send)]),
            archive_updates: HashMap::new(),
            tiles: HashMap::new(),
            thumbnails: HashMap::new(),
            motion: HashMap::new(),
            inbox: inbox.downgrade(),
            reads: HashMap::new(),
        };
        scheduler.advance(a);
        scheduler.advance(b);
        let key = ResourceKey::Page(Arc::new(DecodeKey {
            source: RootLocator {
                path: "retry.jpg".into(),
                stamp: lt_core::locator::FileStamp {
                    id: None,
                    size: 1,
                    links: None,
                    modified: None,
                    changed: None,
                },
            },
            member: None,
            provider: "image@1".into(),
            name: "retry.jpg".into(),
            quality: Quality::Preview,
        }));
        let occupied = ResourceKey::Page(Arc::new(DecodeKey {
            source: RootLocator {
                path: "occupied.jpg".into(),
                stamp: lt_core::locator::FileStamp {
                    id: None,
                    size: 1,
                    links: None,
                    modified: None,
                    changed: None,
                },
            },
            member: None,
            provider: "image@1".into(),
            name: "occupied.jpg".into(),
            quality: Quality::Preview,
        }));
        let request = |key, group, scratch| {
            (
                key,
                Demand {
                    group,
                    deadline: Duration::ZERO,
                    earliest: Duration::ZERO,
                    after: vec![],
                    distance: 0,
                },
                Work {
                    data: Worker::new(
                        Device::Local(0),
                        None,
                        Arc::new(|_| -> Result<(Pixels, u64), DecodeFailure> {
                            unreachable!("the test controls completion")
                        }),
                    ),
                    device: Device::Serial(0),
                    service: 0,
                    cpu: 1,
                    bytes: Bytes {
                        input: 1,
                        scratch,
                        output: 1,
                    },
                },
            )
        };
        let call = |scheduler: &mut Table, notices: &mut Notices, id, (key, demand, work)| {
            admit(scheduler, notices, id, key, demand, work);
        };
        let credit = DecodeCredit {
            input: 1,
            scratch: Some(32),
        };
        notices.hints.learn(&key, credit, &[a]);
        call(
            &mut scheduler,
            &mut notices,
            a,
            request(occupied, Group::VisiblePreview, 24),
        );
        let blocking = scheduler.dispatch(Duration::ZERO).unwrap();
        call(
            &mut scheduler,
            &mut notices,
            b,
            request(key.clone(), Group::VisiblePreview, 32),
        );
        assert!(scheduler.dispatch(Duration::ZERO).is_none());
        notices.hints.close(a.owner);
        scheduler.close(a.owner);
        let b = Subscriber {
            owner: b.owner,
            epoch: 1,
        };
        notices.hints.retarget(b, std::slice::from_ref(&key));
        scheduler.retarget(b, std::slice::from_ref(&key));
        call(
            &mut scheduler,
            &mut notices,
            b,
            request(key.clone(), Group::Imminent, 24),
        );
        assert!(
            matches!(ready.try_recv().unwrap().value, Err(DecodeFailure::Credit { bytes, .. }) if bytes == credit)
        );
        scheduler.complete(blocking.attempt, Duration::ZERO, None);
        assert!(scheduler.dispatch(Duration::ZERO).is_none());

        call(
            &mut scheduler,
            &mut notices,
            b,
            request(key.clone(), Group::Imminent, 32),
        );
        let old = scheduler.dispatch(Duration::ZERO).unwrap();
        let b = Subscriber {
            owner: b.owner,
            epoch: 2,
        };
        notices.hints.retarget(b, std::slice::from_ref(&key));
        scheduler.retarget(b, std::slice::from_ref(&key));
        call(
            &mut scheduler,
            &mut notices,
            b,
            request(key.clone(), Group::VisiblePreview, 24),
        );
        assert!(!old.cancelled.load(Ordering::Acquire));
        complete(
            &mut scheduler,
            &mut notices,
            WorkerCompletion {
                attempt: old.attempt,
                key: key.clone(),
                bytes: old.bytes,
                result: Err(DecodeFailure::Page("original completion".into())),
            },
            Duration::ZERO,
        );
        let result = ready.try_recv().unwrap();
        assert_eq!(result.epoch, b.epoch);
        assert!(
            matches!(result.value, Err(DecodeFailure::Page(message)) if message == "original completion")
        );
        let ResourceKey::Page(page) = &key else {
            unreachable!()
        };
        assert!(!notices.hints.pages.contains_key(page));
    }
}
