//! Turns navigation into still-image demand snapshots.

use std::{
    collections::{HashMap, VecDeque},
    num::NonZeroUsize,
    sync::Arc,
    time::Duration,
};

use async_channel::{Receiver, Sender};
use futures_lite::future;
use lt_core::{
    book_setting::BookSetting,
    page_order::PageListing,
    reading::Turn,
    spread::{FrameAnchor, Half, PageFrame, TurnUnit},
};
use lt_sched::still::{Demand, Group, Horizon};

use super::{
    Command, FAILED_PAGE_SIZE, LoadedFrame, Navigation, PageSeed, ReaderOptions,
    decode::{
        Client, DecodeFailure, DecodeKey, DecodeUrgency, DetailHint, Fetch, PagePixels, Quality,
        Ready, ScheduledBook, Shown, StartPage,
    },
    jump_anchor,
};

type Pixels = Result<PagePixels, String>;

/// What a command did to the reading position.
#[derive(Clone, Copy)]
enum Navigated {
    Moved,
    /// Nothing changed. A turn names its direction.
    Stayed(Option<Turn>),
}

struct PageDemand {
    index: usize,
    key: Option<DecodeKey>,
    result: Option<Pixels>,
}

struct Forecast {
    indices: Vec<usize>,
    keys: Vec<DecodeKey>,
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
    predicted: HashMap<DecodeKey, usize>,
    prefetched: HashMap<usize, Option<DetailHint>>,
    next: Option<Forecast>,
    current: Vec<PageDemand>,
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
    strip_window: Option<std::ops::Range<usize>>,
    /// Per-page demands for the active strip window.
    strip_pages: Vec<PageDemand>,
}

impl ReadState {
    fn new(mut options: ReaderOptions, count: NonZeroUsize, book: &mut impl ScheduledBook) -> Self {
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
            next: None,
            current: Vec::new(),
            detail: HashMap::new(),
            detail_error: None,
            preview_sent: false,
            edge: None,
            refined: false,
            reported: None,
            strip_window: None,
            strip_pages: Vec::new(),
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

    fn can_navigate(&self, command: Command) -> bool {
        if matches!(command, Command::Jump(..) | Command::StripWindow { .. }) {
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
        if !matches!(input.command, Command::StripWindow { .. }) {
            self.strip_window = None;
            self.strip_pages.clear();
        }
        match input.command {
            Command::StripWindow { start, end } => {
                let len = self.count.get();
                let clamped_start = start.min(len);
                let clamped_end = end
                    .min(len)
                    .min(clamped_start.saturating_add(super::strip::MAX_RESIDENT_STRIP_PAGES));
                self.strip_window = Some(clamped_start..clamped_end);
                if clamped_start < clamped_end {
                    self.anchor = FrameAnchor::at(clamped_start);
                }
                return Navigated::Moved;
            }
            Command::Turn(direction, unit) => {
                if let Some(anchor) = frame.step(direction, unit, self.count) {
                    let target = self.frame(anchor, true);
                    let predicted = (target.first()..=target.last())
                        .all(|page| self.predicted.values().any(|index| *index == page));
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
                    self.anchor = frame.restart();
                    return Navigated::Moved;
                }
            }
            Command::Sort(command) => {
                let current = self.options.book.sort_mode;
                let mode = command.mode(current);
                if self.sortable
                    && mode != current
                    && let Some(index) = book.sort(mode, self.anchor.index())
                {
                    self.options.book.sort_mode = mode;
                    self.anchor = self.anchor.with_index(index);
                    self.listing = book.listing();
                    self.thumbnails = book.thumbnails();
                    // Geometry and forecasts refer to the previous ordinals.
                    self.dimensions.clear();
                    self.predicted.clear();
                    self.prefetched.clear();
                    self.horizon = Horizon::default();
                    return Navigated::Moved;
                }
            }
        }
        Navigated::Stayed(None)
    }

    fn begin(&mut self, client: &Client, book: &impl ScheduledBook) {
        self.epoch += 1;
        self.preview_sent = false;
        self.edge = None;
        self.refined = false;
        self.current.clear();
        self.detail.clear();
        self.detail_error = None;
        self.predicted.clear();
        self.prefetched.clear();
        self.next = None;
        self.strip_pages.clear();
        let now = client.now();
        if let Some(range) = self.strip_window.clone() {
            let mut jobs = Vec::new();
            for (offset, index) in range.enumerate() {
                let urgency = if offset < 4 {
                    DecodeUrgency::Visible
                } else {
                    DecodeUrgency::Prefetch
                };
                let preview = book.job(index, Quality::Preview, None, urgency, client.limits());
                let (key, result) = match preview {
                    Ok(job) => {
                        let key = job.key.clone();
                        let group = if offset < 4 {
                            Group::VisiblePreview
                        } else {
                            Group::Imminent
                        };
                        let distance =
                            u8::try_from(offset.min(usize::from(u8::MAX))).unwrap_or(u8::MAX);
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
                self.strip_pages.push(PageDemand { index, key, result });
            }
            client.submit(self.epoch, true, jobs);
            return;
        }
        let frame = self.frame(self.anchor, true);
        let mut jobs = Vec::new();
        for index in frame.first()..=frame.last() {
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
            self.current.push(PageDemand { index, key, result });
        }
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
                            && !self.predicted.values().any(|other| *other == *index)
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
                    self.predicted.insert(key.clone(), index);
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
        self.dimensions.retain(|index, _| {
            // The neighbor may be omitted from the drawable frame precisely
            // because its known dimensions exclude it from a spread.
            self.anchor.index().abs_diff(*index) <= 1
                || self.predicted.values().any(|other| *other == *index)
        });
        client.submit(self.epoch, true, jobs);
    }

    fn accept(&mut self, ready: Ready, client: &Client, book: &impl ScheduledBook) -> bool {
        if ready.epoch != self.epoch {
            return false;
        }
        if self.strip_window.is_some() {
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
        if let Some(&index) = self.predicted.get(ready.key.as_ref()) {
            match ready.value {
                Ok(value) => {
                    self.dimensions.insert(index, value.dimensions());
                    self.prefetched.insert(index, value.detail());
                    self.prefetch_detail(client, book);
                }
                Err(DecodeFailure::Credit { bytes, .. }) => {
                    if let Ok(job) = book.job(
                        index,
                        Quality::Preview,
                        None,
                        DecodeUrgency::PrefetchRetry(bytes),
                        client.limits(),
                    ) {
                        client.submit(
                            self.epoch,
                            false,
                            vec![Fetch {
                                job,
                                demand: demand(Group::Imminent, client.now(), 1),
                            }],
                        );
                    }
                }
                Err(_) => {}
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
                let mut demand = demand(Group::Imminent, now, 2);
                demand.earliest = self.horizon.detail_after();
                demand.after.clone_from(&next.keys);
                Some(Fetch { job, demand })
            })
            .collect();
        client.submit(self.epoch, false, jobs);
    }

    fn refine(&mut self, client: &Client, book: &impl ScheduledBook, frame: PageFrame) {
        let now = client.now();
        let jobs = self
            .current
            .iter()
            .filter_map(|page| {
                if !(frame.first()..=frame.last()).contains(&page.index) {
                    return None;
                }
                let hint = page.result.as_ref()?.as_ref().ok()?.detail()?;
                let job = match book.job(
                    page.index,
                    Quality::Detail,
                    Some(hint),
                    DecodeUrgency::Visible,
                    client.limits(),
                ) {
                    Ok(job) => job,
                    Err(error) => {
                        self.detail_error =
                            Some(format!("Page {} detail — {error}", page.index + 1));
                        return None;
                    }
                };
                self.detail.insert(job.key.clone(), page.index);
                Some(Fetch {
                    job,
                    demand: demand(Group::VisibleRefinement, now, 0),
                })
            })
            .collect();
        client.submit(self.epoch, false, jobs);
    }

    /// Tells the book what settled on screen, once per change.
    fn remember(&mut self, book: &mut impl ScheduledBook) {
        let (index, half) = self
            .frame(self.anchor, false)
            .remembered(self.options.book.read_order);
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
        if let Some(strip_window) = self.strip_window.clone() {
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
                strip_window: Some(strip_window),
                strip_pages,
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

enum Event {
    Input(Result<Navigation, async_channel::RecvError>),
    Ready(Result<Ready, async_channel::RecvError>),
}

pub(super) async fn run(
    count: NonZeroUsize,
    options: ReaderOptions,
    mut book: impl ScheduledBook,
    client: Client,
    commands: Receiver<Navigation>,
    completed: Sender<Result<LoadedFrame, String>>,
) {
    let mut state = ReadState::new(options, count, &mut book);
    state.begin(&client, &book);
    let mut listing = true;
    let mut pending = VecDeque::<Navigation>::new();
    loop {
        let mut moved = false;
        let mut stayed = false;
        let mut edge = None;
        while pending
            .front()
            .is_some_and(|input| state.can_navigate(input.command))
        {
            let input = pending.pop_front().unwrap();
            match state.navigate(input, client.now(), &mut book) {
                Navigated::Moved => {
                    moved = true;
                    edge = None;
                }
                Navigated::Stayed(turn) => {
                    stayed = true;
                    edge = turn.or(edge);
                }
            }
        }
        if stayed && !moved && state.preview_sent && state.drawable() {
            // A turn that moved nowhere keeps the demands and pixels of the
            // frame it is on. The reader has dropped any frame sent for an
            // earlier intent, so it gets this one again under the new one.
            let mut loaded = state.loaded(&client, false);
            loaded.edge = edge;
            loaded.restated = true;
            loaded.refined = state.refined;
            if completed.send(Ok(loaded)).await.is_err() {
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
                .is_some_and(|input| state.can_navigate(input.command))
            {
                continue;
            }
        }
        if !state.preview_sent && state.drawable() {
            let mut loaded = state.loaded(&client, false);
            loaded.edge = state.edge.take();
            let frame = loaded.frame;
            // The book hears what settled before the reader can say it has,
            // so a close that waits for the reader loses no position.
            state.remember(&mut book);
            if completed.send(Ok(loaded)).await.is_err() {
                return;
            }
            state.preview_sent = true;
            if std::mem::take(&mut listing) {
                match book.finish_listing(state.anchor.index()) {
                    Ok(Some((count, index))) => {
                        state.count = count;
                        state.anchor = state.anchor.with_index(index);
                        state.listing = book.listing();
                        state.thumbnails = book.thumbnails();
                        state.dimensions.clear();
                        state.begin(&client, &book);
                        continue;
                    }
                    Ok(None) => {}
                    Err(error) => {
                        if completed.send(Err(error)).await.is_err() {
                            return;
                        }
                        continue;
                    }
                }
            }
            state.refine(&client, &book, frame);
            if state.detail_error.is_some()
                && completed
                    .send(Ok(state.loaded(&client, true)))
                    .await
                    .is_err()
            {
                return;
            }
        }
        let event = future::or(async { Event::Input(commands.recv().await) }, async {
            Event::Ready(client.ready.recv().await)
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
                        .send(Ok(state.loaded(&client, true)))
                        .await
                        .is_err()
                    {
                        return;
                    }
                }
            }
            _ => return,
        }
    }
}
