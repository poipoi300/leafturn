//! Shared still-image decode service. Only the actor mutates the scheduler.

use std::{
    collections::HashMap,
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
    locator::{DecodeMember, RootLocator},
    pyramid::{Pyramid, TileKey},
};
use lt_raster::{image::Bgra8Image, source::SpriteSource};
use lt_sched::still::{
    Attempt, Bytes, Demand, Device, Group, Lease, Limits, Scheduler, Subscriber, Subscription, Work,
};

use super::{LoadedPage, PageResult};
use crate::page::render_image;

/// Raster requested from the still-image provider.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Quality {
    /// Coarse drawable page.
    Preview,
    /// Native detail after both previews are drawable.
    Detail,
}

/// Admission policy for a decode request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecodeUrgency {
    /// Speculation under the smaller prefetch allowance.
    Prefetch,
    /// Speculation which can borrow the remaining prefetch allowance.
    PrefetchRetry(u64),
    /// Visible demand with a regular decode lease.
    Visible,
    /// Visible demand that needs the full scratch allowance.
    Retry(u64),
}

/// Why an admitted decode produced no pixels.
#[derive(Clone, Debug)]
pub enum DecodeFailure {
    /// The advertised working set needs a larger scratch lease.
    Scratch {
        /// Exact provider credit needed beyond the parser allowance.
        bytes: u64,
        /// Diagnostic if that credit cannot be admitted.
        error: String,
    },
    /// Read, revision or codec failure to display.
    Page(String),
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
    /// Final oriented pixel extent used for actual-size layout.
    pub oriented_size: (u32, u32),
    /// Full-resolution frame bytes before source resizing.
    pub frame_bytes: u64,
    /// Peak output credit through resizing, orientation and pyramid assembly.
    pub peak_output: u64,
    /// Provider workspace needed by a full decode.
    pub scratch: u64,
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

type DecodeFn = Arc<dyn Fn(Arc<AtomicBool>) -> Result<DecodeOutput, DecodeFailure> + Send + Sync>;

/// Decode prepared from an immutable book snapshot.
pub struct DecodeJob {
    /// Content identity.
    pub key: DecodeKey,
    /// Immutable worker descriptor and lease.
    pub work: Work<DecodeFn>,
}

/// Native still-image book access.
pub trait ScheduledBook: Send + 'static {
    /// Shares the current metadata and order when the book supports page lists.
    fn listing(&self) -> Option<Arc<dyn lt_core::page_order::PageListing>> {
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

    /// Update the provisional listing once the first preview arrives.
    ///
    /// # Errors
    ///
    /// The book error to display if the listing fails.
    fn finish_listing(
        &mut self,
        anchor: usize,
    ) -> Result<Option<(std::num::NonZeroUsize, usize)>, String>;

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

pub(super) type SeedTile = (TileKey, Arc<RenderImage>);

pub(super) struct Decoded {
    output: DecodeOutput,
    top: SeedTile,
}

impl Decoded {
    fn new(output: DecodeOutput) -> (Self, u64) {
        let source = &output.page.sprites;
        let level = source.pyramid().top_level();
        let key = TileKey {
            level,
            col: 0,
            row: 0,
        };
        let sprite = source.sprite(key);
        let bytes = output.bytes + u64::from(sprite.width()) * u64::from(sprite.height()) * 4;
        let top = (key, Arc::new(render_image(sprite)));
        (Self { output, top }, bytes)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum ResourceKey {
    Page(Arc<DecodeKey>),
    Tile(Arc<DecodeKey>, TileKey),
}

enum Pixels {
    Page(Box<Decoded>),
    Tile(Arc<RenderImage>),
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

    fn sprite(&self, key: TileKey) -> Bgra8Image {
        self.lease.as_ref().unwrap().output.page.sprites.sprite(key)
    }
}

enum Message {
    Open(u64, Sender<Ready>),
    Replace(Subscriber, Vec<Fetch>),
    Fetch(Subscriber, Vec<Fetch>),
    Tile {
        owner: u64,
        resource: ResourceKey,
        key: TileKey,
        source: Arc<dyn SpriteSource>,
        reply: Sender<TilePixels>,
    },
    Complete(Box<WorkerCompletion>),
    Close(u64),
    Wake,
}

struct WorkerCompletion {
    attempt: Attempt,
    key: ResourceKey,
    result: Result<(Pixels, u64), DecodeFailure>,
}

#[derive(Clone)]
pub(crate) struct DecodeService {
    inbox: Sender<Message>,
    start: Instant,
    owners: Arc<AtomicU64>,
    pub limits: Limits,
}

impl Global for DecodeService {}

pub(super) struct Client {
    service: DecodeService,
    pub owner: u64,
    pub ready: Receiver<Ready>,
}

impl Drop for Client {
    fn drop(&mut self) {
        let _ = self.service.inbox.try_send(Message::Close(self.owner));
    }
}

impl Client {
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
    pub fn shared(cx: &mut App, limits: Limits) -> Self {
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
        };
        let replies = service.inbox.downgrade();
        cx.background_executor()
            .spawn(async move {
                let mut notices = Notices {
                    windows: HashMap::new(),
                    tiles: HashMap::new(),
                    inbox: replies.clone(),
                };
                let mut dispatched_at = Duration::ZERO;
                while let Ok(message) = next_message(
                    &messages,
                    &executor,
                    scheduler.wake_after(dispatched_at),
                    start,
                )
                .await
                {
                    match message {
                        Message::Open(owner, reply) => {
                            notices.windows.insert(owner, reply);
                        }
                        Message::Close(owner) => {
                            notices.windows.remove(&owner);
                            notices.tiles.retain(|(id, _), _| *id != owner);
                            scheduler.close(owner);
                        }
                        Message::Replace(subscriber, jobs) => {
                            let keys: Vec<_> = jobs
                                .iter()
                                .map(|fetch| ResourceKey::Page(Arc::new(fetch.job.key.clone())))
                                .collect();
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
                            let work = Work {
                                data: Arc::new(move |_: Arc<AtomicBool>| {
                                    Ok((
                                        Pixels::Tile(Arc::new(render_image(source.sprite(key)))),
                                        bytes,
                                    ))
                                }) as Worker,
                                device: Device::Memory,
                                service: 0,
                                cpu: 1,
                                bytes: Bytes {
                                    input: 0,
                                    scratch: 0,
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
                        Message::Complete(completion) => {
                            let WorkerCompletion {
                                attempt,
                                key,
                                result,
                            } = *completion;
                            let (value, error) = match result {
                                Ok(value) => (Some(value), None),
                                Err(error) => (None, Some(error)),
                            };
                            if let Some(completed) =
                                scheduler.complete(attempt, start.elapsed(), value)
                            {
                                let value = completed.value.ok_or_else(|| {
                                    error.unwrap_or_else(|| {
                                        DecodeFailure::Page("Decode exceeded its byte lease".into())
                                    })
                                });
                                for id in completed.subscribers {
                                    notices.notify(id, key.clone(), value.clone());
                                }
                            }
                        }
                        Message::Wake => {}
                    }
                    loop {
                        dispatched_at = start.elapsed();
                        let Some(work) = scheduler.dispatch(dispatched_at) else {
                            break;
                        };
                        let inbox = replies.clone();
                        executor
                            .spawn(async move {
                                let result = if work.cancelled.load(Ordering::Acquire) {
                                    Err(DecodeFailure::Page("Decode cancelled".into()))
                                } else {
                                    (work.data)(work.cancelled)
                                };
                                if let Some(inbox) = inbox.upgrade() {
                                    let _ = inbox.try_send(Message::Complete(Box::new(
                                        WorkerCompletion {
                                            attempt: work.attempt,
                                            key: work.key,
                                            result,
                                        },
                                    )));
                                }
                            })
                            .detach();
                    }
                    while let Some((key, subscribers)) = scheduler.reject_pinned(dispatched_at) {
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
                }
            })
            .detach();
        cx.set_global(service.clone());
        service
    }

    fn owner(&self) -> u64 {
        self.owners.fetch_add(1, Ordering::Relaxed)
    }

    pub fn tiles(&self, page: DecodeKey) -> TileClient {
        TileClient {
            owner: self.owner(),
            service: self.clone(),
            page: Arc::new(page),
        }
    }

    pub(super) fn client(&self) -> Client {
        let owner = self.owner();
        let (reply, ready) = async_channel::unbounded();
        let _ = self.inbox.try_send(Message::Open(owner, reply));
        Client {
            service: self.clone(),
            owner,
            ready,
        }
    }
}

type Worker = Arc<dyn Fn(Arc<AtomicBool>) -> Result<(Pixels, u64), DecodeFailure> + Send + Sync>;
type Table = Scheduler<ResourceKey, Worker, Pixels>;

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
        job: DecodeJob { key, work },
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
            data: Arc::new(move |cancelled| {
                data(cancelled).map(|output| {
                    let (decoded, bytes) = Decoded::new(output);
                    (Pixels::Page(Box::new(decoded)), bytes)
                })
            }) as Worker,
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

fn admit(
    scheduler: &mut Table,
    notices: &mut Notices,
    id: Subscriber,
    key: ResourceKey,
    demand: Demand<ResourceKey>,
    work: Work<Worker>,
) {
    match scheduler.subscribe(id, key.clone(), demand, work) {
        Subscription::Waiting | Subscription::Stale => {}
        Subscription::Resident(value) => notices.notify(id, key, Ok(value)),
        Subscription::TooLarge => notices.notify(
            id,
            key,
            Err(DecodeFailure::Page("Page exceeds the decode budget".into())),
        ),
    }
}

struct Notices {
    windows: HashMap<u64, Sender<Ready>>,
    tiles: HashMap<(u64, ResourceKey), Sender<TilePixels>>,
    inbox: WeakSender<Message>,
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
        }
    }
}
