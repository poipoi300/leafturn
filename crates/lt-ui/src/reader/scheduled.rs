//! Turns navigation into still-image demand snapshots.

use std::{
    collections::{HashMap, VecDeque},
    num::NonZeroUsize,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use async_channel::{Receiver, Sender};
use futures_lite::future;
use lt_core::{
    book_setting::{BookSetting, PageSortMode},
    page_order::PageListing,
    reading::Turn,
    spread::{FrameAnchor, Half, PageFrame, TurnUnit},
};
use lt_sched::still::{Demand, Group, Horizon, Limits};

use super::{
    Command, FAILED_PAGE_SIZE, LoadedFrame, LoaderUpdate, Navigation, OpeningPreview, PageSeed,
    ReaderOptions,
    decode::{
        ArchiveUpdate, Client, DecodeCredit, DecodeFailure, DecodeKey, DecodeUrgency, DetailHint,
        Fetch, PagePixels, Quality, Ready, ScheduledBook, Shown, StartPage,
    },
    jump_anchor,
    strip::StripDemand,
};

type Pixels = Result<PagePixels, String>;

/// What a command did to the reading position.
#[derive(Clone, Copy)]
enum Navigated {
    Moved,
    /// Nothing changed. A turn names its direction.
    Stayed(Option<Turn>),
    /// The on-screen settings or strip position changed without a new frame.
    Kept(Option<u64>),
}

struct PageDemand {
    index: usize,
    key: Option<DecodeKey>,
    result: Option<Pixels>,
    blocked: bool,
}

struct Forecast {
    indices: Vec<usize>,
    keys: Vec<DecodeKey>,
}

/// A page preview asked for ahead of need.
#[derive(Clone, Copy)]
pub(super) struct Predicted {
    pub(super) index: usize,
    /// Spreads from the frame on screen.
    pub(super) distance: u8,
}

/// The detail of a page on screen, asked for when the frame began because
/// the last frame had prefetched it. Its pixels wait here until the frame's
/// previews are drawn and refinement takes them.
struct Carried {
    index: usize,
    pixels: Option<PagePixels>,
}

struct ReadState {
    options: ReaderOptions,
    sortable: bool,
    listing: Option<Arc<dyn PageListing>>,
    thumbnails: Option<Arc<dyn super::ThumbnailSource>>,
    count: NonZeroUsize,
    anchor: FrameAnchor,
    direction: Turn,
    intent: u64,
    epoch: u64,
    horizon: Horizon,
    dimensions: HashMap<usize, (f64, f64)>,
    predicted: HashMap<DecodeKey, Predicted>,
    prefetched: HashMap<usize, Option<DetailHint>>,
    /// The next spread's pages whose detail the frame asked for, with the
    /// hint it asked under. A turn onto them carries that decode along.
    prefetched_detail: HashMap<usize, DetailHint>,
    next: Option<Forecast>,
    current: Vec<PageDemand>,
    carried: HashMap<DecodeKey, Carried>,
    detail: HashMap<DecodeKey, usize>,
    detail_error: Option<String>,
    preview_sent: bool,
    /// The turn the loader could not make, until a frame reports it.
    edge: Option<Turn>,
    /// Whether a page of the current frame holds detail pixels.
    refined: bool,
    /// What the book was last told is on screen.
    reported: Option<(usize, Option<Half>, BookSetting)>,
    /// Active virtualised strip window being decoded, when in strip mode.
    strip_window: Option<StripDemand>,
    /// Per-page demands for the active strip window.
    strip_pages: Vec<PageDemand>,
    /// Whether the current frame shows a provisional remembered page outside
    /// the completed listing.
    provisional: bool,
}

impl ReadState {
    fn new(mut options: ReaderOptions, count: NonZeroUsize, book: &mut impl ScheduledBook) -> Self {
        if let Some(setting) = book.initial_settings() {
            options.book = setting;
        }
        options.book.sort_mode = options.book.sort_mode.reader_mode();
        let start = book.start().map(|start| StartPage {
            index: start.index.min(count.get() - 1),
            ..start
        });
        let moved = book.sort(options.book.sort_mode, start.map_or(0, |start| start.index));
        let sortable = moved.is_some();
        // Sorting keeps a remembered page; a fresh book opens on the first
        // page of the order it was asked for.
        let anchor = start.map_or(FrameAnchor::at(0), |start| {
            FrameAnchor::resume(
                moved.unwrap_or(start.index),
                start.half,
                options.book.read_order,
            )
        });
        Self {
            options,
            sortable,
            listing: book.listing(),
            thumbnails: book.thumbnails(),
            count,
            anchor,
            direction: Turn::Next,
            intent: 0,
            epoch: 0,
            horizon: Horizon::default(),
            dimensions: HashMap::new(),
            predicted: HashMap::new(),
            prefetched: HashMap::new(),
            prefetched_detail: HashMap::new(),
            next: None,
            current: Vec::new(),
            carried: HashMap::new(),
            detail: HashMap::new(),
            detail_error: None,
            preview_sent: false,
            edge: None,
            refined: false,
            reported: None,
            strip_window: None,
            strip_pages: Vec::new(),
            provisional: book.is_provisional(),
        }
    }

    fn resolve(&self, anchor: FrameAnchor, fallback: Option<(f64, f64)>) -> PageFrame {
        PageFrame::resolve_display(
            anchor,
            self.count,
            &self.options.book,
            self.options.frames,
            |index| self.dimensions.get(&index).copied().or(fallback),
        )
        .expect("anchor stays in the current order")
    }

    fn frame(&self, anchor: FrameAnchor, optimistic: bool) -> PageFrame {
        self.resolve(anchor, optimistic.then_some((0.0, 1.0)))
    }

    fn note_failure(&mut self, index: usize) {
        let (w, h) = FAILED_PAGE_SIZE;
        self.dimensions
            .entry(index)
            .or_insert((f64::from(w), f64::from(h)));
    }

    fn can_navigate(&self, command: &Command) -> bool {
        if self.provisional
            && matches!(
                command,
                Command::Turn(..) | Command::Jump(..) | Command::StripWindow { .. }
            )
        {
            return false;
        }
        if self.strip_window.is_some()
            || matches!(
                command,
                Command::Jump(..)
                    | Command::Profile(_)
                    | Command::BaseScale(_)
                    | Command::StripWindow { .. }
                    | Command::StripPosition { .. }
            )
        {
            return true;
        }
        // If unknown dimensions can still change pairing or a divided half,
        // wait for those dimensions before reducing the next key.
        self.frame(self.anchor, true) == self.resolve(self.anchor, Some((f64::MAX, 1.0)))
    }

    /// Applies a command and says whether it changed the reading position or
    /// order. A turn past either end of the book changes nothing, and the
    /// frame on screen is then left as it is.
    fn navigate(
        &mut self,
        input: Navigation,
        now: Duration,
        book: &mut impl ScheduledBook,
    ) -> Navigated {
        let frame = self.frame(self.anchor, false);
        self.intent = input.intent;
        match input.command {
            Command::StripWindow {
                mut demand,
                active,
                occurrence,
            } => {
                if let Some(order) = self.listing.as_deref().map(PageListing::order)
                    && let Some(request) = occurrence
                    && !order.owns(request)
                {
                    self.anchor = FrameAnchor::at(
                        order
                            .ordinal(request.handle())
                            .unwrap_or(self.anchor.index()),
                    );
                    self.strip_window = None;
                    return Navigated::Moved;
                }
                let len = self.count.get();
                demand.start = demand.start.min(len);
                demand.end = demand.end.min(len).min(
                    demand
                        .start
                        .saturating_add(super::strip::MAX_RESIDENT_STRIP_PAGES),
                );
                self.strip_window = Some(demand);
                self.anchor = FrameAnchor::at(active.min(len - 1));
                return Navigated::Moved;
            }
            Command::StripPosition { active, revision } => {
                if self.strip_window.is_some() {
                    self.anchor = FrameAnchor::at(active.min(self.count.get() - 1));
                }
                return Navigated::Kept(Some(revision));
            }
            Command::Turn(direction, unit) => {
                if let Some(anchor) = frame.step(direction, unit, self.count) {
                    let target = self.frame(anchor, true);
                    let predicted = (target.first()..=target.last())
                        .all(|page| self.predicted.values().any(|other| other.index == page));
                    let ready = (target.first()..=target.last())
                        .all(|page| self.prefetched.contains_key(&page));
                    self.horizon.turn(now, predicted, ready);
                    self.anchor = anchor;
                    self.direction = direction;
                    return Navigated::Moved;
                }
                return Navigated::Stayed(Some(direction));
            }
            Command::Jump(index, occurrence) => {
                if let Some(anchor) =
                    jump_anchor(self.count, self.listing.as_deref(), index, occurrence)
                {
                    self.direction = if anchor.index() < self.anchor.index() {
                        Turn::Previous
                    } else {
                        Turn::Next
                    };
                    self.anchor = anchor;
                    self.horizon.turn(now, false, false);
                    return Navigated::Moved;
                }
            }
            Command::Book(edit) => {
                if edit.apply(&mut self.options.book) {
                    if self.strip_window.is_none() {
                        self.anchor = frame.restart();
                    }
                    return Navigated::Moved;
                }
            }
            Command::ResetPageSettings(defaults) => {
                if self.strip_window.is_none() {
                    self.anchor = frame.restart();
                }
                self.sort(defaults.sort_mode.reader_mode(), book);
                let mode = self.options.book.sort_mode;
                self.options.book = *defaults;
                self.options.book.sort_mode = mode;
                return Navigated::Moved;
            }
            Command::Profile(id) => {
                self.options.book.effect_profile_id = id;
                return Navigated::Kept(None);
            }
            Command::BaseScale(base_scale) => {
                self.options.book.base_scale = base_scale;
                return Navigated::Kept(None);
            }
            Command::Sort(command) => {
                if self.sort(command.mode(self.options.book.sort_mode), book) {
                    return Navigated::Moved;
                }
            }
        }
        Navigated::Stayed(None)
    }

    fn sort(&mut self, mode: PageSortMode, book: &mut impl ScheduledBook) -> bool {
        if !self.sortable || mode == self.options.book.sort_mode {
            return false;
        }
        let Some(index) = book.sort(mode, self.anchor.index()) else {
            return false;
        };
        self.options.book.sort_mode = mode;
        self.anchor = self.anchor.with_index(index);
        self.listing = book.listing();
        self.thumbnails = book.thumbnails();
        // Geometry and forecasts refer to the previous ordinals.
        self.dimensions.clear();
        self.forget_prefetch();
        self.horizon = Horizon::default();
        true
    }

    fn begin(&mut self, client: &Client, book: &impl ScheduledBook) {
        self.begin_with_preview(client, book, None);
    }

    fn begin_with_preview(
        &mut self,
        client: &Client,
        book: &impl ScheduledBook,
        mut preview: Option<(usize, Pixels)>,
    ) {
        self.epoch += 1;
        self.preview_sent = false;
        self.edge = None;
        self.refined = false;
        self.current.clear();
        self.carried.clear();
        self.detail.clear();
        self.detail_error = None;
        self.predicted.clear();
        self.prefetched.clear();
        // The detail decodes the last frame started for the pages now on
        // screen. This frame carries them instead of starting them again.
        let hints = std::mem::take(&mut self.prefetched_detail);
        self.next = None;
        self.strip_pages.clear();
        let now = client.now();
        if let Some(strip) = self.strip_window {
            let mut jobs = Vec::new();
            for index in strip.range() {
                let visible = strip.visible(index);
                let (urgency, group) = if visible {
                    (DecodeUrgency::Visible, Group::VisiblePreview)
                } else {
                    (DecodeUrgency::Prefetch, Group::Imminent)
                };
                let preview = book.job(index, Quality::Preview, None, urgency, client.limits());
                let (key, result) = match preview {
                    Ok(job) => {
                        let key = job.key.clone();
                        let distance = if visible {
                            0
                        } else {
                            u8::try_from(index.abs_diff(self.anchor.index())).unwrap_or(u8::MAX)
                        };
                        jobs.push(Fetch {
                            job,
                            demand: demand(group, now, distance),
                        });
                        (Some(key), None)
                    }
                    Err(error) => {
                        self.note_failure(index);
                        (None, Some(Err(error)))
                    }
                };
                self.strip_pages.push(PageDemand {
                    index,
                    key,
                    result,
                    blocked: false,
                });
            }
            self.dimensions
                .retain(|index, _| strip.range().contains(index));
            client.submit(self.epoch, true, jobs);
            return;
        }
        let frame = self.frame(self.anchor, true);
        let mut jobs = Vec::new();
        for index in frame.first()..=frame.last() {
            if let Some((_, result)) = preview.take_if(|(reused, _)| *reused == index) {
                self.current.push(PageDemand {
                    index,
                    key: None,
                    result: Some(result),
                    blocked: false,
                });
                continue;
            }
            let preview = book.job(
                index,
                Quality::Preview,
                None,
                DecodeUrgency::Visible,
                client.limits(),
            );
            let (key, result) = match preview {
                Ok(job) => {
                    let key = job.key.clone();
                    jobs.push(Fetch {
                        job,
                        demand: demand(Group::VisiblePreview, now, 0),
                    });
                    (Some(key), None)
                }
                Err(error) => {
                    self.note_failure(index);
                    (None, Some(Err(error)))
                }
            };
            self.current.push(PageDemand {
                index,
                key,
                result,
                blocked: false,
            });
        }
        // Each carried detail waits for every preview of the frame, as
        // refinement would, so no page waits on another's detail to draw.
        let previews: Vec<DecodeKey> = self
            .current
            .iter()
            .filter_map(|page| page.key.clone())
            .collect();
        for page in &self.current {
            if page.key.is_none() {
                continue;
            }
            let Some(&hint) = hints.get(&page.index) else {
                continue;
            };
            let Some(fetch) =
                carried_detail(book, client.limits(), page.index, hint, &previews, now)
            else {
                continue;
            };
            self.carried.insert(
                fetch.job.key.clone(),
                Carried {
                    index: page.index,
                    pixels: None,
                },
            );
            jobs.push(fetch);
        }
        self.append_prefetch(client, book, frame, now, &mut jobs);
        self.dimensions.retain(|index, _| {
            // The neighbor may be omitted from the drawable frame precisely
            // because its known dimensions exclude it from a spread.
            self.anchor.index().abs_diff(*index) <= 1
                || self.predicted.values().any(|other| other.index == *index)
        });
        client.submit(self.epoch, true, jobs);
    }

    fn append_prefetch(
        &mut self,
        client: &Client,
        book: &impl ScheduledBook,
        frame: PageFrame,
        now: Duration,
        jobs: &mut Vec<Fetch>,
    ) {
        let (behind, ahead) = self.horizon.reach();
        let backward = match self.direction {
            Turn::Next => Turn::Previous,
            Turn::Previous => Turn::Next,
        };
        let mut available = client.limits().prefetch;
        for (direction, reach) in [(self.direction, ahead), (backward, behind)] {
            let mut spread = frame;
            for distance in 1..=reach {
                let Some(anchor) = spread.step(direction, TurnUnit::Frame, self.count) else {
                    break;
                };
                spread = self.frame(anchor, true);
                let indices = (spread.first()..=spread.last())
                    .filter(|index| {
                        !self.current.iter().any(|page| page.index == *index)
                            && !self.predicted.values().any(|other| other.index == *index)
                    })
                    .collect::<Vec<_>>();
                let prefetch = indices
                    .iter()
                    .map(|&index| {
                        book.job(
                            index,
                            Quality::Preview,
                            None,
                            DecodeUrgency::Prefetch,
                            client.limits(),
                        )
                    })
                    .collect::<Result<Vec<_>, _>>();
                let Ok(prefetch) = prefetch else { break };
                let bytes = prefetch
                    .iter()
                    .map(|job| job.work.bytes.output)
                    .sum::<u64>();
                if bytes > available {
                    break;
                }
                available -= bytes;
                let mut keys = Vec::new();
                for (index, job) in indices.iter().copied().zip(prefetch) {
                    let key = job.key.clone();
                    self.predicted
                        .insert(key.clone(), Predicted { index, distance });
                    keys.push(key);
                    jobs.push(Fetch {
                        job,
                        demand: demand(Group::Imminent, now, distance),
                    });
                }
                if direction == self.direction && distance == 1 && !keys.is_empty() {
                    self.next = Some(Forecast { indices, keys });
                }
            }
        }
    }

    fn accept(&mut self, ready: Ready, client: &Client, book: &impl ScheduledBook) -> bool {
        if ready.epoch != self.epoch {
            return false;
        }
        if let Some(strip) = self.strip_window {
            if let Some(index) = self.detail.remove(ready.key.as_ref()) {
                if let Ok(value) = ready.value
                    && let Some(page) = self.strip_pages.iter_mut().find(|page| page.index == index)
                {
                    page.result = Some(Ok(value));
                    return true;
                }
                return false;
            }
            let Some(page) = self
                .strip_pages
                .iter_mut()
                .find(|page| page.key.as_ref() == Some(ready.key.as_ref()))
            else {
                return false;
            };
            match ready.value {
                Ok(value) => {
                    self.dimensions.insert(page.index, value.dimensions());
                    // Region-backed previews already expose their native
                    // pyramid through the tile service and have no detail hint.
                    if strip.visible(page.index)
                        && let Some(hint) = value.detail()
                        && let Ok(job) = book.job(
                            page.index,
                            Quality::Detail,
                            Some(hint),
                            DecodeUrgency::Visible,
                            client.limits(),
                        )
                    {
                        self.detail.insert(job.key.clone(), page.index);
                        client.submit(
                            self.epoch,
                            false,
                            vec![Fetch {
                                job,
                                demand: demand(Group::VisibleRefinement, client.now(), 0),
                            }],
                        );
                    }
                    page.result = Some(Ok(value));
                }
                Err(error) => {
                    if strip.visible(page.index)
                        && let DecodeFailure::Credit { bytes, .. } = &error
                        && let Ok(job) = book.job(
                            page.index,
                            Quality::Preview,
                            None,
                            DecodeUrgency::Retry(*bytes),
                            client.limits(),
                        )
                    {
                        page.key = Some(job.key.clone());
                        client.submit(
                            self.epoch,
                            false,
                            vec![Fetch {
                                job,
                                demand: demand(Group::VisiblePreview, client.now(), 0),
                            }],
                        );
                        return false;
                    }
                    let (w, h) = FAILED_PAGE_SIZE;
                    self.dimensions
                        .entry(page.index)
                        .or_insert((f64::from(w), f64::from(h)));
                    page.result = Some(Err(error.into_message()));
                }
            }
            return true;
        }
        if let Some(&predicted) = self.predicted.get(ready.key.as_ref()) {
            let index = predicted.index;
            match ready.value {
                Ok(value) => {
                    self.dimensions.insert(index, value.dimensions());
                    self.prefetched.insert(index, value.detail());
                    self.prefetch_detail(client, book);
                }
                Err(DecodeFailure::Credit { bytes, .. }) => {
                    if let Some(fetch) =
                        prefetch_retry(book, client.limits(), predicted, bytes, client.now())
                    {
                        client.submit(self.epoch, false, vec![fetch]);
                    }
                }
                Err(_) => {}
            }
            return false;
        }
        if let Some(carried) = self.carried.get_mut(ready.key.as_ref()) {
            // Held until refinement, so its pixels stay resident. One that
            // failed leaves refinement to ask for the detail itself.
            match ready.value {
                Ok(value) => carried.pixels = Some(value),
                Err(_) => {
                    self.carried.remove(ready.key.as_ref());
                }
            }
            return false;
        }
        if let Some(&index) = self.detail.get(ready.key.as_ref()) {
            match ready.value {
                Ok(value) => {
                    let page = self
                        .current
                        .iter_mut()
                        .find(|page| page.index == index)
                        .unwrap();
                    page.result = Some(Ok(value));
                    self.refined = true;
                }
                Err(error) => {
                    let error = error.into_message();
                    self.detail_error = Some(format!("Page {} detail — {error}", index + 1));
                }
            }
            return true;
        }
        let Some(page) = self
            .current
            .iter_mut()
            .find(|page| page.key.as_ref() == Some(ready.key.as_ref()))
        else {
            return false;
        };
        match ready.value {
            Ok(value) => {
                self.dimensions.insert(page.index, value.dimensions());
                page.result = Some(Ok(value));
            }
            Err(error) => {
                if let DecodeFailure::Credit { bytes, .. } = &error
                    && let Ok(job) = book.job(
                        page.index,
                        Quality::Preview,
                        None,
                        DecodeUrgency::Retry(*bytes),
                        client.limits(),
                    )
                {
                    // A promoted prefetch may have started under a smaller
                    // lease. Reissue with the measured foreground credit.
                    client.submit(
                        self.epoch,
                        false,
                        vec![Fetch {
                            job,
                            demand: demand(Group::VisiblePreview, client.now(), 0),
                        }],
                    );
                    return false;
                }
                let (w, h) = FAILED_PAGE_SIZE;
                self.dimensions
                    .entry(page.index)
                    .or_insert((f64::from(w), f64::from(h)));
                page.blocked = matches!(error, DecodeFailure::Blocked);
                page.result = Some(Err(error.into_message()));
            }
        }
        false
    }

    fn prefetch_detail(&mut self, client: &Client, book: &impl ScheduledBook) {
        let Some(next) = &self.next else { return };
        if !next
            .indices
            .iter()
            .all(|index| self.prefetched.contains_key(index))
        {
            return;
        }
        let next = self.next.take().unwrap();
        let now = client.now();
        let jobs = next
            .indices
            .into_iter()
            .filter_map(|index| {
                let hint = self.prefetched[&index]?;
                let job = book
                    .job(
                        index,
                        Quality::Detail,
                        Some(hint),
                        DecodeUrgency::Prefetch,
                        client.limits(),
                    )
                    .ok()?;
                // The detail is the next spread's, as near the reader as its
                // previews: farther previews must not displace it.
                let mut demand = demand(Group::Imminent, now, 1);
                demand.earliest = self.horizon.detail_after();
                demand.after.clone_from(&next.keys);
                self.prefetched_detail.insert(index, hint);
                Some(Fetch { job, demand })
            })
            .collect();
        client.submit(self.epoch, false, jobs);
    }

    /// Forgets what was asked for ahead of need, once the pages it names may
    /// be other pages.
    fn forget_prefetch(&mut self) {
        self.predicted.clear();
        self.prefetched.clear();
        self.prefetched_detail.clear();
    }

    /// Asks for the detail of the drawn frame's pages. A carried detail is
    /// not asked for again: one already here is shown, and one still on its
    /// way is awaited. Says whether a page took detail pixels.
    fn refine(&mut self, client: &Client, book: &impl ScheduledBook, frame: PageFrame) -> bool {
        let now = client.now();
        let mut carried: HashMap<usize, (DecodeKey, Option<PagePixels>)> = self
            .carried
            .drain()
            .map(|(key, carried)| (carried.index, (key, carried.pixels)))
            .collect();
        let mut refined = false;
        let mut jobs = Vec::new();
        for page in &mut self.current {
            if !(frame.first()..=frame.last()).contains(&page.index) {
                continue;
            }
            let Some(Ok(preview)) = &page.result else {
                continue;
            };
            let Some(hint) = preview.detail() else {
                continue;
            };
            match carried.remove(&page.index) {
                Some((_, Some(pixels))) => {
                    page.result = Some(Ok(pixels));
                    refined = true;
                    continue;
                }
                Some((key, None)) => {
                    self.detail.insert(key, page.index);
                    continue;
                }
                None => {}
            }
            let job = match book.job(
                page.index,
                Quality::Detail,
                Some(hint),
                DecodeUrgency::Visible,
                client.limits(),
            ) {
                Ok(job) => job,
                Err(error) => {
                    self.detail_error = Some(format!("Page {} detail — {error}", page.index + 1));
                    continue;
                }
            };
            self.detail.insert(job.key.clone(), page.index);
            jobs.push(Fetch {
                job,
                demand: demand(Group::VisibleRefinement, now, 0),
            });
        }
        self.refined |= refined;
        if !jobs.is_empty() {
            client.submit(self.epoch, false, jobs);
        }
        refined
    }

    /// Tells the book what settled on screen, once per change.
    fn remember(&mut self, book: &mut impl ScheduledBook) {
        let (index, half) = if self.strip_window.is_some() {
            (self.anchor.index(), None)
        } else {
            self.frame(self.anchor, false)
                .remembered(self.options.book.read_order)
        };
        let current = (index, half, self.options.book.clone());
        if self.reported.as_ref() != Some(&current) {
            book.shown(Shown {
                index,
                half,
                setting: &current.2,
            });
            self.reported = Some(current);
        }
    }

    fn drawable(&self) -> bool {
        if self.strip_window.is_some() {
            return self.strip_pages.is_empty()
                || self.strip_pages.iter().any(|page| page.result.is_some());
        }
        self.current.iter().all(|page| page.result.is_some())
    }

    fn loaded(&self, client: &Client, refinement: bool) -> LoadedFrame {
        let frame = self.frame(self.anchor, false);
        let mut seeds = Vec::new();
        if let Some(strip_window) = self.strip_window {
            let mut strip_pages = Vec::new();
            for page in &self.strip_pages {
                let Some(result) = page.result.as_ref() else {
                    continue;
                };
                let loaded_result = match result {
                    Ok(value) => {
                        let (result, top) = client.page(value);
                        seeds.push(PageSeed {
                            index: page.index,
                            tile: top,
                            lease: value.clone(),
                            tile_service: client.tile_service(),
                            detail_size: value.detail().map(|hint| hint.oriented_size),
                            display_size: value.dimensions(),
                        });
                        result
                    }
                    Err(error) => Err(error.clone()),
                };
                strip_pages.push((page.index, loaded_result));
            }
            return LoadedFrame {
                frame,
                book: self.options.book.clone(),
                anchor: self.anchor.index(),
                count: self.count,
                pages: Vec::new(),
                sort_mode: self.sortable.then_some(self.options.book.sort_mode),
                listing: self.listing.clone(),
                thumbnails: self.thumbnails.clone(),
                intent: Some(self.intent),
                answers: None,
                refinement,
                edge: None,
                restated: false,
                refined: false,
                epoch: self.epoch,
                seeds,
                detail_error: self.detail_error.clone(),
                strip_window: Some(strip_window.range()),
                strip_pages,
                provisional: self.provisional,
                settled_same_page: false,
            };
        }
        let pages = frame
            .placements(self.options.book.read_order)
            .map(|placement| {
                let page = self
                    .current
                    .iter()
                    .find(|page| page.index == placement.index)
                    .expect("frame page was demanded");
                let result = match page.result.as_ref().expect("frame has finished") {
                    Ok(value) => {
                        let (result, top) = client.page(value);
                        seeds.push(PageSeed {
                            index: placement.index,
                            tile: top,
                            lease: value.clone(),
                            tile_service: client.tile_service(),
                            detail_size: value.detail().map(|hint| hint.oriented_size),
                            display_size: value.dimensions(),
                        });
                        result
                    }
                    Err(error) => Err(error.clone()),
                };
                (placement, result)
            })
            .collect();
        LoadedFrame {
            frame,
            book: self.options.book.clone(),
            anchor: self.anchor.index(),
            count: self.count,
            pages,
            sort_mode: self.sortable.then_some(self.options.book.sort_mode),
            listing: self.listing.clone(),
            thumbnails: self.thumbnails.clone(),
            intent: Some(self.intent),
            answers: None,
            refinement,
            edge: None,
            restated: false,
            refined: false,
            epoch: self.epoch,
            seeds,
            detail_error: self.detail_error.clone(),
            strip_window: None,
            strip_pages: Vec::new(),
            provisional: self.provisional,
            settled_same_page: false,
        }
    }
}

fn demand(group: Group, now: Duration, distance: u8) -> Demand<DecodeKey> {
    Demand {
        group,
        deadline: now + Duration::from_millis(35 + u64::from(distance) * 80),
        earliest: Duration::ZERO,
        after: Vec::new(),
        distance,
    }
}

/// A predicted preview again, with the credit its decode measured, at the
/// distance it was forecast from.
pub(super) fn prefetch_retry(
    book: &impl ScheduledBook,
    limits: Limits,
    predicted: Predicted,
    credit: DecodeCredit,
    now: Duration,
) -> Option<Fetch> {
    let job = book
        .job(
            predicted.index,
            Quality::Preview,
            None,
            DecodeUrgency::PrefetchRetry(credit),
            limits,
        )
        .ok()?;
    Some(Fetch {
        job,
        demand: demand(Group::Imminent, now, predicted.distance),
    })
}

/// The detail of a page the last frame prefetched, now on screen. It joins
/// the replacement demand, so a prefetch decode still running is promoted
/// to visible work rather than cancelled and started over, and one already
/// resident stays wanted. It waits for the frame's previews as `refine`
/// does, and `refine` takes its result after the preview frame.
pub(super) fn carried_detail(
    book: &impl ScheduledBook,
    limits: Limits,
    index: usize,
    hint: DetailHint,
    previews: &[DecodeKey],
    now: Duration,
) -> Option<Fetch> {
    // The same lease the prefetch asked for, so the work matches it.
    let job = book
        .job(
            index,
            Quality::Detail,
            Some(hint),
            DecodeUrgency::Prefetch,
            limits,
        )
        .ok()?;
    let mut demand = demand(Group::VisibleRefinement, now, 0);
    demand.after = previews.to_vec();
    Some(Fetch { job, demand })
}

enum Event {
    Input(Result<Navigation, async_channel::RecvError>),
    Ready(Result<Ready, async_channel::RecvError>),
    Archive(Result<ArchiveUpdate, async_channel::RecvError>),
}

enum SettleEvent<B> {
    Done(B, Result<Option<super::SettledListing>, String>),
    Input(Result<Navigation, async_channel::RecvError>),
}

#[derive(Default)]
struct CancelListing(Arc<AtomicBool>);

impl Drop for CancelListing {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

/// Runs a blocking `settle_listing` off the GPUI background executor so the UI
/// stays responsive, incoming commands buffer into `pending`, and closing the
/// window returns immediately instead of waiting on a slow or stalled mount.
async fn settle_on_thread<B: ScheduledBook>(
    mut book: B,
    anchor: usize,
    setting: BookSetting,
    commands: &Receiver<Navigation>,
    pending: &mut VecDeque<Navigation>,
) -> Option<(B, Result<Option<super::SettledListing>, String>)> {
    let (tx, rx) = async_channel::bounded(1);
    let cancel = CancelListing::default();
    let cancelled = Arc::clone(&cancel.0);
    std::thread::Builder::new()
        .name("lt-settle-listing".into())
        .spawn(move || {
            let result = book.settle_listing(anchor, &setting, &cancelled);
            let _ = tx.send_blocking((book, result));
        })
        .ok()?;
    loop {
        match future::or(
            async {
                rx.recv()
                    .await
                    .ok()
                    .map(|(book, result)| SettleEvent::Done(book, result))
            },
            async { Some(SettleEvent::Input(commands.recv().await)) },
        )
        .await
        {
            Some(SettleEvent::Done(book, result)) => return Some((book, result)),
            Some(SettleEvent::Input(Ok(input))) => {
                pending.push_back(input);
                while let Ok(input) = commands.try_recv() {
                    pending.push_back(input);
                }
            }
            Some(SettleEvent::Input(Err(_))) | None => return None,
        }
    }
}

/// Waits for the selected opening page using the normal preview jobs,
/// credit retries and mount watchdog. Leave listing settlement to the
/// reader, including when it shows a provisional ZIP page.
pub(super) async fn check_opening_preview(
    count: NonZeroUsize,
    options: ReaderOptions,
    book: &mut impl ScheduledBook,
    client: &Client,
) -> Result<OpeningPreview, String> {
    let mut state = ReadState::new(options, count, book);
    state.begin(client, book);
    let index = state.anchor.index();
    loop {
        let page = state
            .current
            .iter_mut()
            .find(|page| page.index == index)
            .ok_or("The opening page is outside the current frame")?;
        if let Some(result) = page.result.take() {
            return result.map(|pixels| OpeningPreview { index, pixels });
        }
        let ready = client
            .ready
            .recv()
            .await
            .map_err(|error| error.to_string())?;
        state.accept(ready, client, book);
    }
}

pub(super) async fn run(
    count: NonZeroUsize,
    options: ReaderOptions,
    mut book: impl ScheduledBook,
    preview: Option<OpeningPreview>,
    client: Client,
    commands: Receiver<Navigation>,
    completed: Sender<LoaderUpdate>,
) {
    let mut state = ReadState::new(options, count, &mut book);
    let preview = preview.map(|preview| {
        state
            .dimensions
            .insert(preview.index, preview.pixels.dimensions());
        (preview.index, Ok(preview.pixels))
    });
    state.begin_with_preview(&client, &book, preview);
    let mut listing = true;
    let mut pending = VecDeque::<Navigation>::new();
    loop {
        let mut moved = false;
        let mut stayed = false;
        let mut kept = false;
        let mut strip_position = None;
        let mut edge = None;
        while pending
            .front()
            .is_some_and(|input| state.can_navigate(&input.command))
        {
            let mut input = pending.pop_front().unwrap();
            // The outgoing playback's cached bytes can pin out the next
            // preview. Wait until the cancelled actors drop their leases.
            for retired in input.retired_animations.drain(..) {
                let _ = retired.recv().await;
            }
            let strip_window = matches!(input.command, Command::StripWindow { .. });
            match state.navigate(input, client.now(), &mut book) {
                Navigated::Moved => {
                    if !strip_window {
                        state.strip_window = None;
                    }
                    moved = true;
                    edge = None;
                }
                Navigated::Stayed(turn) => {
                    stayed = true;
                    edge = turn.or(edge);
                }
                Navigated::Kept(revision) => {
                    kept = true;
                    strip_position = revision.or(strip_position);
                }
            }
        }
        if (state.strip_window.is_some() && (moved || kept))
            || (kept && !moved && state.preview_sent)
        {
            // The book hears the frame it shows with the setting as it is
            // now; a frame still to come tells it then.
            state.remember(&mut book);
        }
        // The close command may flush as soon as it sees this answer.
        if let Some(revision) = strip_position
            && completed
                .send(LoaderUpdate::StripPositionRecorded(revision))
                .await
                .is_err()
        {
            return;
        }
        if stayed && !moved && state.preview_sent && state.drawable() {
            // A turn that moved nowhere keeps the demands and pixels of the
            // frame it is on. The reader has dropped any frame sent for an
            // earlier intent, so it gets this one again under the new one.
            let mut loaded = state.loaded(&client, false);
            loaded.edge = edge;
            loaded.restated = true;
            loaded.refined = state.refined;
            if completed.send(LoaderUpdate::frame(loaded)).await.is_err() {
                return;
            }
        } else if !moved && edge.is_some() {
            // The frame it is on has not been sent yet. It carries the edge.
            state.edge = edge;
        }
        if moved {
            state.begin(&client, &book);
            state.edge = edge;
            // A rejected job can supply dimensions without sending a Ready event.
            if pending
                .front()
                .is_some_and(|input| state.can_navigate(&input.command))
            {
                continue;
            }
        }
        if !state.preview_sent && state.drawable() {
            let mut loaded = state.loaded(&client, false);
            loaded.edge = state.edge.take();
            let mut frame = loaded.frame;
            // The book hears what settled before the reader can say it has,
            // so a close that waits for the reader loses no position. A
            // provisional remembered page is not persisted until settlement.
            if !state.provisional {
                state.remember(&mut book);
            }
            if completed.send(LoaderUpdate::frame(loaded)).await.is_err() {
                return;
            }
            state.preview_sent = true;
            if std::mem::take(&mut listing) {
                if commands.is_closed()
                    || (state.provisional && state.current.iter().any(|page| page.blocked))
                {
                    return;
                }
                let outcome = if book.listing_pending() {
                    let Some((returned, outcome)) = settle_on_thread(
                        book,
                        state.anchor.index(),
                        state.options.book.clone(),
                        &commands,
                        &mut pending,
                    )
                    .await
                    else {
                        return;
                    };
                    book = returned;
                    if commands.is_closed() {
                        return;
                    }
                    outcome
                } else {
                    book.settle_listing(state.anchor.index(), &state.options.book, &Arc::default())
                };
                match outcome {
                    Ok(Some(settled)) => {
                        let was_provisional = state.provisional;
                        state.count = settled.count;
                        state.anchor = if settled.reset_half {
                            FrameAnchor::resume(
                                settled.index,
                                settled.half,
                                state.options.book.read_order,
                            )
                        } else {
                            state.anchor.with_index(settled.index)
                        };
                        state.listing = book.listing();
                        state.thumbnails = book.thumbnails();
                        state.provisional = false;
                        state.reported = None;
                        let provisional_dims = was_provisional
                            .then(|| state.dimensions.remove(&0))
                            .flatten();
                        state.dimensions.clear();
                        if settled.same_page
                            && let Some(dims) = provisional_dims
                        {
                            state.dimensions.insert(settled.index, dims);
                        }
                        // Ordinals moved: what was prefetched names other pages.
                        state.forget_prefetch();
                        let settled_frame = state.frame(state.anchor, true);
                        let reused = was_provisional
                            && settled.same_page
                            && state.current.len() == 1
                            && matches!(state.current[0].result, Some(Ok(_)))
                            && (settled_frame.first()..=settled_frame.last())
                                .contains(&settled.index);
                        if reused && settled_frame.first() == settled_frame.last() {
                            state.current[0].index = settled.index;
                            state.current[0].key = None;
                            state.remember(&mut book);
                            let mut settled_loaded = state.loaded(&client, false);
                            settled_loaded.settled_same_page = true;
                            frame = settled_loaded.frame;
                            if completed
                                .send(LoaderUpdate::frame(settled_loaded))
                                .await
                                .is_err()
                            {
                                return;
                            }
                            let mut prefetch = Vec::new();
                            state.append_prefetch(
                                &client,
                                &book,
                                settled_frame,
                                client.now(),
                                &mut prefetch,
                            );
                            if !prefetch.is_empty() {
                                client.submit(state.epoch, false, prefetch);
                            }
                        } else if reused {
                            let existing = state.current.pop().expect("reused page exists");
                            state.begin_with_preview(
                                &client,
                                &book,
                                existing.result.map(|result| (settled.index, result)),
                            );
                            continue;
                        } else {
                            state.begin(&client, &book);
                            continue;
                        }
                    }
                    Ok(None) => {
                        state.provisional = false;
                    }
                    Err(error) => {
                        if completed.send(LoaderUpdate::Error(error)).await.is_err() {
                            return;
                        }
                        if state.provisional {
                            return;
                        }
                        continue;
                    }
                }
            }
            let refined = state.strip_window.is_none() && state.refine(&client, &book, frame);
            if (refined || state.detail_error.is_some())
                && completed
                    .send(LoaderUpdate::frame(state.loaded(&client, true)))
                    .await
                    .is_err()
            {
                return;
            }
            if pending
                .front()
                .is_some_and(|input| state.can_navigate(&input.command))
            {
                continue;
            }
        }
        let event = future::or(async { Event::Input(commands.recv().await) }, async {
            future::or(async { Event::Ready(client.ready.recv().await) }, async {
                Event::Archive(client.archive_updates.recv().await)
            })
            .await
        })
        .await;
        match event {
            Event::Input(Ok(input)) => {
                pending.push_back(input);
                while let Ok(input) = commands.try_recv() {
                    pending.push_back(input);
                }
            }
            Event::Ready(Ok(ready)) => {
                if state.accept(ready, &client, &book) && state.preview_sent {
                    state.remember(&mut book);
                    if completed
                        .send(LoaderUpdate::frame(state.loaded(&client, true)))
                        .await
                        .is_err()
                    {
                        return;
                    }
                }
            }
            Event::Archive(Ok(update)) => {
                if update.epoch == state.epoch
                    && state.current.iter().chain(&state.strip_pages).any(|page| {
                        (update.sample.is_none() || page.result.is_none())
                            && state
                                .strip_window
                                .is_none_or(|strip| strip.visible(page.index))
                            && page.key.as_ref() == Some(update.key.as_ref())
                    })
                    && completed
                        .send(LoaderUpdate::ArchiveProgress(state.intent, update.sample))
                        .await
                        .is_err()
                {
                    return;
                }
            }
            _ => return,
        }
    }
}
