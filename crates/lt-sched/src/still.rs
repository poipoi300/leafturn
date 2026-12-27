//! Still-image admission. The coordinator owns the tables. Workers get
//! immutable work and an attempt token and return pixels to the coordinator.

mod horizon;
pub use horizon::Horizon;

use std::{
    cmp::Reverse,
    collections::HashMap,
    hash::Hash,
    ops::Deref,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

const MIB: u64 = 1 << 20;

/// Worker threads one mount may leave stuck in reads before retries stop.
/// The first stuck worker quarantines the mount's volume; one probe may
/// follow a user's retry, and a second stuck worker closes the volume to
/// replacements until a stuck one returns. The cap holds from the first
/// quarantine on and across a volume's read-slot classes. Before it, each
/// class fills its own slots (one serial and two local reads), so up to
/// three reads of a volume that has both can be in flight, and stuck, at once.
pub const MAX_BLOCKED_PER_DEVICE: usize = 2;

/// Stuck worker threads across all mounts that retries may add to. A retry
/// is granted only if the stuck workers, the reads in flight that could get
/// stuck, and the slot it opens fit within it, and a reopened mount closes
/// again, refusing its demand, while the stuck workers fill it. It limits
/// retries only: fresh demand on a mount that has no stuck worker is never
/// refused, so a mount can still get its first worker stuck after a retry
/// began, and across all mounts the stuck workers are bounded by
/// [`MAX_BLOCKED_PER_DEVICE`] per mount, not by this total.
pub const MAX_BLOCKED_TOTAL: usize = 4;

/// Dispatch priority groups.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Group {
    /// First drawable pixels in the current view.
    VisiblePreview,
    /// Better pixels in the current view.
    VisibleRefinement,
    /// Expected next turn or playback.
    Imminent,
    /// Filmstrip and other background consumers.
    Background,
}

impl Group {
    fn foreground(self) -> bool {
        self <= Self::VisibleRefinement
    }
}

/// All credits a worker needs before it starts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Bytes {
    /// Encoded input and staging.
    pub input: u64,
    /// Decoder and conversion workspace.
    pub scratch: u64,
    /// Peak output, including derivatives built by this attempt.
    pub output: u64,
}

impl Bytes {
    /// Combined credit, or no total if the request overflows.
    #[must_use]
    pub fn total(self) -> Option<u64> {
        self.input
            .checked_add(self.scratch)?
            .checked_add(self.output)
    }

    fn reserved(self) -> u64 {
        self.total().expect("admitted byte total fits u64")
    }
}

/// Shared read bucket.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Device {
    /// Local filesystem volume.
    Local(u64),
    /// Seek-sensitive mount or solid group.
    Serial(u64),
    /// CPU-only work which consumes no filesystem read permit.
    Memory,
}

impl Device {
    /// The volume a read bucket lives on. A mount that stops answering stops
    /// every bucket on it, whatever its read-slot class.
    const fn volume(self) -> Option<u64> {
        match self {
            Self::Local(volume) | Self::Serial(volume) => Some(volume),
            Self::Memory => None,
        }
    }

    fn slots(self) -> usize {
        match self {
            Self::Local(_) => 2,
            Self::Serial(_) => 1,
            Self::Memory => 4,
        }
    }
}

/// Machine-wide limits for the decode coordinator.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// Combined input, scratch and decoded bytes.
    pub bytes: u64,
    /// Input and staging reservations.
    pub input: u64,
    /// Provider scratch reservations.
    pub scratch: u64,
    /// Decoded residency plus in-flight output.
    pub decoded: u64,
    /// Aggregate credit for speculation.
    pub prefetch: u64,
    /// Decode slots, including codec-internal threads.
    pub workers: usize,
    /// Resident bytes of results made for [`Group::Background`], the filmstrip's
    /// thumbnails. This pool is separate from `decoded`: PLAN §4.4 gives
    /// thumbnails their own 32 MiB beside the decode allocation, so a full
    /// filmstrip never evicts a page the reader is looking at.
    pub background: u64,
    /// Most results [`Group::Background`] may keep resident at once, NeeView's
    /// `ThumbnailPageCapacity`.
    pub background_entries: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            // The other 96 MiB are for index and thumbnails.
            bytes: 416 * MIB,
            input: 64 * MIB,
            scratch: 128 * MIB,
            decoded: 224 * MIB,
            prefetch: 112 * MIB,
            workers: 4,
            background: 32 * MIB,
            background_entries: 100,
        }
    }
}

impl Limits {
    /// Whether a job needing `bytes` and `cpu` slots can ever run in
    /// `group`. A scheduler refuses one that cannot as too large.
    #[must_use]
    pub fn admits(&self, bytes: Bytes, cpu: usize, group: Group) -> bool {
        let Some(total) = bytes.total() else {
            return false;
        };
        cpu > 0
            && cpu <= self.workers
            && total <= self.bytes
            && bytes.input <= self.input
            && bytes.scratch <= self.scratch
            && bytes.output <= self.decoded
            && (group.foreground()
                || (cpu < self.workers
                    && total <= self.prefetch
                    && (group != Group::Background
                        || (bytes.output <= self.background && self.background_entries > 0))))
    }

    /// Decode allocation under the 192 MiB host profile.
    #[must_use]
    pub const fn low_memory() -> Self {
        Self {
            bytes: 156 * MIB,
            input: 24 * MIB,
            scratch: 48 * MIB,
            // Once decode scratch is released, both pages of a spread can
            // keep their pyramids, their fallback previews and visible tiles.
            // The combined cap still applies while a decode is in flight.
            decoded: 96 * MIB,
            prefetch: 42 * MIB,
            workers: 4,
            // 32 MiB scaled by 192/512, the low-memory share of the host budget.
            background: 12 * MIB,
            background_entries: 100,
        }
    }
}

/// One demand generation for one consumer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Subscriber {
    /// Stable consumer identity.
    pub owner: u64,
    /// Increases on each replacement demand.
    pub epoch: u64,
}

/// Queue policy specific to a subscriber.
#[derive(Clone, Debug)]
pub struct Demand<K> {
    /// Scheduling priority.
    pub group: Group,
    /// Absolute time in the coordinator's monotonic clock.
    pub deadline: Duration,
    /// Earliest eligibility, used for speculative detail after a jump.
    pub earliest: Duration,
    /// Preview keys that must be resident before this demand starts.
    pub after: Vec<K>,
    /// Reading distance for cache eviction.
    pub distance: u8,
}

/// Immutable work shared by subscribers to a content key.
#[derive(Clone)]
pub struct Work<W> {
    /// Worker input.
    pub data: W,
    /// Read bucket.
    pub device: Device,
    /// Method and size bucket within the device, for service estimates.
    pub service: u32,
    /// Total CPU slots the codec consumes.
    pub cpu: usize,
    /// Peak reservation.
    pub bytes: Bytes,
}

/// Admission result for a subscriber.
#[derive(Debug)]
pub enum Subscription<V> {
    /// Already decoded. Clones pin its charged allocation.
    Resident(Lease<V>),
    /// Queued or joined a job.
    Waiting,
    /// This demand cannot fit the configured limits.
    TooLarge,
    /// The subscriber's generation has been superseded.
    Stale,
}

/// Unique execution identity, independent of the content key.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Attempt(u64);

/// One admitted execution. Its reservation survives cancellation until the
/// worker returns, including during a blocked device read.
pub struct Dispatch<K, W> {
    /// Content identity including revision and provider version.
    pub key: K,
    /// Unique execution identity.
    pub attempt: Attempt,
    /// Initial subscribers, including their demand epochs.
    pub subscribers: Vec<Subscriber>,
    /// Worker input.
    pub data: W,
    /// Credit held until this execution returns.
    pub bytes: Bytes,
    /// Cancellation flag checked by the worker.
    pub cancelled: Arc<AtomicBool>,
}

/// Result publication to the still-current subscribers.
pub struct Publication<V> {
    /// Subscribers to this attempt that still want its result.
    pub subscribers: Vec<Subscriber>,
    /// Shared result, or no value on failure or lease overflow.
    pub value: Option<Lease<V>>,
}

/// What a quarantine took from the tables.
#[derive(Debug)]
pub struct Blocked<K> {
    /// Content the stuck execution was producing.
    pub key: K,
    /// Subscribers that still wanted it. Fail their demand with a recoverable
    /// error that offers retry or opening the book elsewhere. Empty when the
    /// demand had already been cancelled.
    pub subscribers: Vec<Subscriber>,
}

/// A pin on a charged decoded allocation. The last external pin must go
/// away before its cache row can be reclaimed.
#[derive(Debug)]
pub struct Lease<V>(Arc<V>);

impl<V> Clone for Lease<V> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl<V> Deref for Lease<V> {
    type Target = V;

    fn deref(&self) -> &V {
        &self.0
    }
}

impl<V> Lease<V> {
    /// Whether two handles pin the same allocation.
    pub fn ptr_eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

struct Interest<K, W> {
    id: Subscriber,
    demand: Demand<K>,
    work: Work<W>,
}

struct Job<K, W> {
    key: K,
    attempt: Option<Attempt>,
    subscribers: Vec<Interest<K, W>>,
    sequence: u64,
}

struct Running<K> {
    key: K,
    bytes: Bytes,
    device: Device,
    service: u32,
    cpu: usize,
    speculative: bool,
    /// Made for the background group: its output is charged to that pool's
    /// in-flight total, not to the decode allocation.
    background: bool,
    started: Duration,
    cancelled: Arc<AtomicBool>,
    /// Stuck in a read: it holds its byte credit but no CPU or read slot.
    blocked: bool,
}

/// A mount with workers stuck in reads.
#[derive(Default)]
struct Quarantine {
    /// Stuck workers that have not returned.
    blocked: usize,
    /// A retry was granted and replacement work may run.
    open: bool,
}

struct Resident<K, V> {
    key: K,
    value: Lease<V>,
    bytes: u64,
    touched: u64,
    distance: u8,
    speculative: bool,
    detail: bool,
    protected: bool,
    /// Counted in the background pool, outside `resident`.
    background: bool,
    /// Its content changed. A lease may still read it; nothing new may.
    stale: bool,
    /// The demand generations that asked for it, at most one per owner, each
    /// with the reading distance it asked at. A current one that asked from
    /// beyond the view makes it a forecast: the next spread a reader expects.
    /// Once every one is superseded, it is what a reader left behind, and
    /// goes before any forecast, however speculative.
    wanted: Vec<(Subscriber, u8)>,
}

impl<K, V> Resident<K, V> {
    /// Eviction order among residents alike in staleness and forecast.
    /// Speculative detail goes before speculative preview: a turn that finds
    /// its preview missing shows nothing until it decodes again, and one that
    /// finds only its detail missing shows the preview meanwhile.
    fn tier(&self) -> u8 {
        match (self.protected, self.speculative, self.detail) {
            (true, _, _) => 4,
            (false, true, true) => 0,
            (false, true, false) => 1,
            (false, false, true) => 2,
            (false, false, false) => 3,
        }
    }
}

/// Dense job and cache tables. Hash maps resolve identity. The caller
/// serializes transitions and supplies a monotonic clock.
pub struct Scheduler<K, W, V> {
    limits: Limits,
    epochs: HashMap<u64, u64>,
    jobs: Vec<Job<K, W>>,
    job_index: HashMap<K, usize>,
    active: HashMap<Attempt, Running<K>>,
    cache: Vec<Resident<K, V>>,
    cache_index: HashMap<K, usize>,
    service: HashMap<(Device, u32), ServiceTimes>,
    serial: u64,
    resident: u64,
    reserved: u64,
    input: u64,
    scratch: u64,
    output: u64,
    speculation: u64,
    speculative_resident: u64,
    /// Output reserved by running background executions.
    background_output: u64,
    background_resident: u64,
    background_count: usize,
    /// Keyed by volume, so a loose file and a ZIP on one mount share a verdict.
    quarantine: HashMap<u64, Quarantine>,
}

#[derive(Default)]
struct ServiceTimes {
    next: usize,
    samples: Vec<Duration>,
}

impl ServiceTimes {
    fn observe(&mut self, sample: Duration) {
        const WINDOW: usize = 16;
        if self.samples.len() < WINDOW {
            self.samples.push(sample);
        } else {
            self.samples[self.next] = sample;
        }
        self.next = (self.next + 1) % WINDOW;
    }

    fn p90(&self) -> Duration {
        let mut samples = [Duration::ZERO; 16];
        let samples = &mut samples[..self.samples.len()];
        samples.copy_from_slice(&self.samples);
        let nth = (samples.len() * 9).div_ceil(10) - 1;
        *samples.select_nth_unstable(nth).1
    }
}

impl<K: Clone + Eq + Hash, W: Clone, V> Scheduler<K, W, V> {
    /// Creates an empty coordinator.
    #[must_use]
    pub fn new(limits: Limits) -> Self {
        Self {
            limits: Limits {
                workers: limits.workers.clamp(1, 4),
                ..limits
            },
            epochs: HashMap::new(),
            jobs: Vec::new(),
            job_index: HashMap::new(),
            active: HashMap::new(),
            cache: Vec::new(),
            cache_index: HashMap::new(),
            service: HashMap::new(),
            serial: 0,
            resident: 0,
            reserved: 0,
            input: 0,
            scratch: 0,
            output: 0,
            speculation: 0,
            speculative_resident: 0,
            background_output: 0,
            background_resident: 0,
            background_count: 0,
            quarantine: HashMap::new(),
        }
    }

    /// Limits after clamping the worker range.
    pub const fn limits(&self) -> Limits {
        self.limits
    }

    /// Sum of charged resident allocations and in-flight reservations.
    pub const fn charged_bytes(&self) -> u64 {
        self.reserved + self.resident
    }

    /// Whether this subscriber still owns the active demand generation.
    pub fn is_current(&self, subscriber: Subscriber) -> bool {
        self.epochs.get(&subscriber.owner) == Some(&subscriber.epoch)
    }

    /// The visible previews still waiting for progress from this execution.
    pub fn visible_previews(
        &self,
        attempt: Attempt,
    ) -> Option<(&K, impl Iterator<Item = Subscriber> + '_)> {
        let running = self
            .active
            .get(&attempt)
            .filter(|running| !running.blocked)?;
        let job = &self.jobs[*self.job_index.get(&running.key)?];
        (job.attempt == Some(attempt)).then(|| {
            (
                &running.key,
                job.subscribers
                    .iter()
                    .filter(|interest| interest.demand.group == Group::VisiblePreview)
                    .map(|interest| interest.id),
            )
        })
    }

    /// Whether this content can satisfy demand without a new execution.
    pub fn is_resident(&self, key: &K) -> bool {
        self.cache_index
            .get(key)
            .is_some_and(|&row| !self.cache[row].stale)
    }

    /// A pin on resident content without touching its eviction order or its
    /// protection, so work that builds on a decode, such as a thumbnail, can
    /// reuse it without making it look wanted by the reader.
    pub fn peek(&self, key: &K) -> Option<Lease<V>> {
        let entry = &self.cache[*self.cache_index.get(key)?];
        (!entry.stale).then(|| entry.value.clone())
    }

    /// Resident bytes and results of the background pool.
    pub const fn background_resident(&self) -> (u64, usize) {
        (self.background_resident, self.background_count)
    }

    /// Changes the background pool's byte and result caps, evicting what no
    /// longer fits. Leased results stay until released.
    pub fn set_background(&mut self, bytes: u64, entries: usize) {
        self.limits.background = bytes;
        self.limits.background_entries = entries;
        while self.background_resident > bytes || self.background_count > entries {
            if !self.evict_background() {
                break;
            }
        }
    }

    /// Drops everything whose content is no longer valid, for example every
    /// result of a source whose revision changed, or of a closed book.
    ///
    /// Waiting and running jobs for stale keys leave the tables, and a running
    /// one is cancelled, so a late result is never published or cached. Each
    /// dropped demand is returned so its subscribers can be told. Unleased
    /// residents go at once. A leased one stays readable by its holders but
    /// can no longer be requested, and is the first to go when released.
    pub fn invalidate(&mut self, stale: impl Fn(&K) -> bool) -> Vec<(K, Vec<Subscriber>)> {
        let mut dropped = Vec::new();
        for row in (0..self.jobs.len()).rev() {
            if !stale(&self.jobs[row].key) {
                continue;
            }
            if let Some(attempt) = self.jobs[row].attempt {
                self.active[&attempt]
                    .cancelled
                    .store(true, Ordering::Release);
            }
            let job = self.remove_job(row);
            dropped.push((
                job.key,
                job.subscribers
                    .into_iter()
                    .map(|interest| interest.id)
                    .collect(),
            ));
        }
        let mut row = 0;
        while row < self.cache.len() {
            if !stale(&self.cache[row].key) {
                row += 1;
            } else if Arc::strong_count(&self.cache[row].value.0) == 1 {
                self.remove_resident(row);
            } else {
                let entry = &mut self.cache[row];
                entry.stale = true;
                entry.protected = false;
                // Nobody may ask for it again, so nobody forecasts it.
                entry.wanted.clear();
                row += 1;
            }
        }
        dropped
    }

    /// Starts a demand generation and removes older subscriptions. Closed owner
    /// IDs must never be reused.
    pub fn advance(&mut self, subscriber: Subscriber) {
        if self
            .epochs
            .get(&subscriber.owner)
            .is_some_and(|old| *old >= subscriber.epoch)
        {
            return;
        }
        self.epochs.insert(subscriber.owner, subscriber.epoch);
        self.detach(subscriber.owner);
    }

    /// Replaces a generation and carries work still wanted at the new cursor.
    pub fn retarget(&mut self, subscriber: Subscriber, keep: &[K]) {
        if self
            .epochs
            .get(&subscriber.owner)
            .is_some_and(|old| *old >= subscriber.epoch)
        {
            return;
        }
        self.epochs.insert(subscriber.owner, subscriber.epoch);
        for row in (0..self.jobs.len()).rev() {
            let job = &mut self.jobs[row];
            let retain = keep.contains(&job.key);
            job.subscribers.retain_mut(|interest| {
                if interest.id.owner != subscriber.owner {
                    return true;
                }
                if retain {
                    interest.id = subscriber;
                }
                retain
            });
            self.remove_or_cancel_empty(row);
        }
    }

    /// Releases the demand of a closed window.
    pub fn close(&mut self, owner: u64) {
        self.epochs.remove(&owner);
        self.detach(owner);
    }

    fn detach(&mut self, owner: u64) {
        for row in (0..self.jobs.len()).rev() {
            self.jobs[row]
                .subscribers
                .retain(|interest| interest.id.owner != owner);
            self.remove_or_cancel_empty(row);
        }
    }

    /// Drops one subscription without changing the owner's other demands.
    pub fn cancel(&mut self, subscriber: Subscriber, key: &K) {
        if let Some(&row) = self.job_index.get(key) {
            self.jobs[row]
                .subscribers
                .retain(|interest| interest.id != subscriber);
            self.remove_or_cancel_empty(row);
        }
    }

    fn remove_or_cancel_empty(&mut self, row: usize) {
        let job = &self.jobs[row];
        if job.subscribers.is_empty() {
            if let Some(attempt) = job.attempt {
                self.active[&attempt]
                    .cancelled
                    .store(true, Ordering::Release);
            }
            self.remove_job(row);
        } else {
            self.reconcile_running(row);
        }
    }

    fn reconcile_running(&mut self, row: usize) {
        let job = &self.jobs[row];
        let Some(attempt) = job.attempt else { return };
        let speculative = job
            .subscribers
            .iter()
            .all(|interest| !interest.demand.group.foreground());
        let running = &self.active[&attempt];
        if running.speculative == speculative {
            return;
        }
        let bytes = running.bytes.reserved();
        if speculative {
            let cpu: usize = self
                .active
                .values()
                .filter(|run| run.speculative && !run.blocked)
                .map(|run| run.cpu)
                .sum();
            let shared_device = matches!(running.device, Device::Local(_))
                && self
                    .active
                    .values()
                    .any(|run| run.speculative && !run.blocked && run.device == running.device);
            if cpu + running.cpu >= self.limits.workers
                || shared_device
                || bytes > self.limits.prefetch - self.speculation - self.speculative_resident
            {
                running.cancelled.store(true, Ordering::Release);
                self.jobs[row].attempt = None;
                return;
            }
            self.speculation += bytes;
        } else {
            self.speculation -= bytes;
        }
        self.active
            .get_mut(&attempt)
            .expect("job owns its execution")
            .speculative = speculative;
    }

    /// Promotes carried work to foreground priority without replacing its lease
    /// or worker descriptor. Returns false when this subscriber has no job.
    pub fn promote_waiting(&mut self, id: Subscriber, key: &K, demand: &Demand<K>) -> bool {
        if !demand.group.foreground() || !self.is_current(id) {
            return false;
        }
        let Some(&row) = self.job_index.get(key) else {
            return false;
        };
        let Some(interest) = self.jobs[row]
            .subscribers
            .iter_mut()
            .find(|entry| entry.id == id)
        else {
            return false;
        };
        interest.demand = demand.clone();
        let (device, cpu, bytes) = (interest.work.device, interest.work.cpu, interest.work.bytes);
        self.reconcile_running(row);
        if self.jobs[row].attempt.is_none() {
            self.preempt_background(device, cpu, bytes);
        }
        true
    }

    /// Adds a demand or updates its priority. Keys must fully describe the
    /// pixels, including revision, provider version and quality.
    pub fn subscribe(
        &mut self,
        subscriber: Subscriber,
        key: K,
        demand: Demand<K>,
        work: Work<W>,
    ) -> Subscription<V> {
        if !self.is_current(subscriber) {
            return Subscription::Stale;
        }
        if let Some(&row) = self.cache_index.get(&key) {
            if self.cache[row].stale {
                return Subscription::Stale;
            }
            let now = self.next_serial();
            let epochs = &self.epochs;
            let entry = &mut self.cache[row];
            entry.wanted.retain(|(id, _)| {
                id.owner != subscriber.owner && epochs.get(&id.owner) == Some(&id.epoch)
            });
            entry.wanted.push((subscriber, demand.distance));
            if demand.group.foreground() && !entry.background {
                if entry.speculative {
                    self.speculative_resident -= entry.bytes;
                    entry.speculative = false;
                }
                entry.protected = true;
            }
            entry.touched = now;
            entry.distance = demand.distance;
            let value = entry.value.clone();
            self.balance_protected();
            return Subscription::Resident(value);
        }
        if !self.limits.admits(work.bytes, work.cpu, demand.group) {
            self.cancel(subscriber, &key);
            return Subscription::TooLarge;
        }
        let (device, cpu, bytes, foreground) =
            (work.device, work.cpu, work.bytes, demand.group.foreground());
        let interest = Interest {
            id: subscriber,
            demand,
            work,
        };
        // A job that already runs has its resources. Only one that waits
        // may take them back from background work.
        let waiting;
        if let Some(&row) = self.job_index.get(&key) {
            let job = &mut self.jobs[row];
            if let Some(current) = job.subscribers.iter_mut().find(|old| old.id == subscriber) {
                *current = interest;
            } else {
                job.subscribers.push(interest);
            }
            self.reconcile_running(row);
            waiting = self.jobs[row].attempt.is_none();
        } else {
            waiting = true;
            let sequence = self.next_serial();
            self.job_index.insert(key.clone(), self.jobs.len());
            self.jobs.push(Job {
                key,
                attempt: None,
                subscribers: vec![interest],
                sequence,
            });
        }
        if foreground && waiting {
            self.preempt_background(device, cpu, bytes);
        }
        Subscription::Waiting
    }

    /// Asks background executions to stop when a foreground demand needs the
    /// CPU or the read slot they hold. Workers check the flag between read
    /// chunks, so the resource returns promptly. Their jobs stay queued
    /// for later. Imminent prefetch is left alone: it serves the next turn.
    fn preempt_background(&mut self, device: Device, cpu: usize, bytes: Bytes) {
        let live = || self.active.values().filter(|running| !running.blocked);
        let cpu_short =
            live().map(|running| running.cpu).sum::<usize>() + cpu > self.limits.workers;
        let read_short = live()
            .filter(|running| self.same_reads(running.device, device))
            .count()
            >= self.device_slots(device);
        // Executions in flight hold input, scratch and total credit that
        // eviction cannot return, so a foreground job short of them waits
        // on the executions unless the background ones stop.
        // Leased pages cannot be evicted either, so they count with the
        // executions against the total.
        let pinned: u64 = self
            .cache
            .iter()
            .filter(|entry| !entry.background && Arc::strong_count(&entry.value.0) > 1)
            .map(|entry| entry.bytes)
            .sum();
        let credit_short = bytes.input > self.limits.input - self.input
            || bytes.scratch > self.limits.scratch - self.scratch
            || bytes.total().is_some_and(|total| {
                total > self.limits.bytes.saturating_sub(self.reserved + pinned)
            });
        if !cpu_short && !read_short && !credit_short {
            return;
        }
        let preempted: Vec<usize> = self
            .jobs
            .iter()
            .enumerate()
            .filter(|(_, job)| {
                job.attempt.is_some_and(|attempt| {
                    let running = &self.active[&attempt];
                    !running.blocked
                        && (cpu_short || credit_short || self.same_reads(running.device, device))
                        && job
                            .subscribers
                            .iter()
                            .all(|interest| interest.demand.group == Group::Background)
                })
            })
            .map(|(row, _)| row)
            .collect();
        for row in preempted {
            let attempt = self.jobs[row]
                .attempt
                .take()
                .expect("selected with an attempt");
            self.active[&attempt]
                .cancelled
                .store(true, Ordering::Release);
        }
    }

    /// Earliest time eligibility may change after a failed dispatch. Pass the
    /// same time sampled for that dispatch so a deadline crossing cannot be lost.
    pub fn wake_after(&self, now: Duration) -> Option<Duration> {
        self.jobs
            .iter()
            .filter(|job| job.attempt.is_none())
            .flat_map(|job| &job.subscribers)
            .map(|interest| interest.demand.earliest)
            .filter(|earliest| *earliest > now)
            .min()
    }

    /// Starts the highest priority job that can obtain all its resources now.
    pub fn dispatch(&mut self, now: Duration) -> Option<Dispatch<K, W>> {
        let mut candidates = Vec::new();
        let occupied: usize = self
            .active
            .values()
            .filter(|running| !running.blocked)
            .map(|running| running.cpu)
            .sum();
        // While a foreground job that could start is waiting for resources,
        // nothing from the background group starts: the resources background
        // work gave back are the foreground job's.
        let foreground_waiting = self.jobs.iter().any(|job| {
            job.attempt.is_none()
                && job.subscribers.iter().any(|interest| {
                    let demand = &interest.demand;
                    demand.group.foreground()
                        && demand.earliest <= now
                        && !self.is_quarantined(interest.work.device)
                        && demand.after.iter().all(|key| self.is_resident(key))
                })
        });
        for (row, job) in self.jobs.iter().enumerate() {
            if job.attempt.is_some()
                || self
                    .active
                    .values()
                    .any(|running| !running.blocked && running.key == job.key)
            {
                continue;
            }
            for (index, interest) in job.subscribers.iter().enumerate() {
                let demand = &interest.demand;
                let work = &interest.work;
                let reads = self
                    .active
                    .values()
                    .filter(|active| !active.blocked && self.same_reads(active.device, work.device))
                    .count();
                if reads >= self.device_slots(work.device)
                    || self.reopened_read_would_exceed_the_total(work.device)
                    || occupied + work.cpu > self.limits.workers
                    || work.bytes.input > self.limits.input - self.input
                    || work.bytes.scratch > self.limits.scratch - self.scratch
                    || demand.earliest > now
                    || !demand.after.iter().all(|key| self.is_resident(key))
                    || (demand.group == Group::Background && foreground_waiting)
                    || (!demand.group.foreground()
                        && (occupied + work.cpu == self.limits.workers
                            || (matches!(work.device, Device::Local(_)) && reads != 0)))
                {
                    continue;
                }
                let service = self
                    .service
                    .get(&(work.device, work.service))
                    .map_or(Duration::from_millis(20), ServiceTimes::p90);
                let slack = i128::try_from(demand.deadline.as_nanos()).expect("Duration fits i128")
                    - i128::try_from(service.as_nanos()).expect("Duration fits i128");
                candidates.push((demand.group, slack, job.sequence, row, index));
            }
        }
        candidates.sort_unstable();
        for (group, _, _, row, index) in candidates {
            let interest = &self.jobs[row].subscribers[index];
            let bytes = interest.work.bytes;
            let keep = interest.demand.after.clone();
            let distance = interest.demand.distance;
            let speculative = !group.foreground();
            // A background job waits for room. It never evicts a decoded page
            // or imminent prefetch to start, and its output is bounded by the
            // background pool, so a full decode allocation cannot starve it.
            let background = group == Group::Background;
            let admitted = if background {
                let (total_short, _, prefetch_short) = self.shortage(bytes, true);
                total_short == 0
                    && prefetch_short == 0
                    && self.limits.background_entries > 0
                    && bytes.output
                        <= self
                            .limits
                            .background
                            .saturating_sub(self.background_output)
            } else {
                self.make_room(bytes, speculative.then_some(distance), &keep)
            };
            if !admitted {
                continue;
            }
            let attempt = Attempt(self.next_serial());
            let job = &mut self.jobs[row];
            let work = job.subscribers[index].work.clone();
            job.attempt = Some(attempt);
            let cancelled = Arc::new(AtomicBool::new(false));
            self.reserved += bytes.reserved();
            self.input += bytes.input;
            self.scratch += bytes.scratch;
            if background {
                self.background_output += bytes.output;
            } else {
                self.output += bytes.output;
            }
            if speculative {
                self.speculation += bytes.reserved();
            }
            self.active.insert(
                attempt,
                Running {
                    key: job.key.clone(),
                    bytes,
                    device: work.device,
                    service: work.service,
                    cpu: work.cpu,
                    speculative,
                    background,
                    started: now,
                    cancelled: Arc::clone(&cancelled),
                    blocked: false,
                },
            );
            return Some(Dispatch {
                key: job.key.clone(),
                attempt,
                data: work.data,
                bytes,
                cancelled,
                subscribers: job.subscribers.iter().map(|interest| interest.id).collect(),
            });
        }
        None
    }

    /// Rejects a foreground job pinned out of the budget when no executions
    /// remain to free credit. Call after dispatch has exhausted runnable work.
    /// The predicate can keep demand queued when the caller has a drawable fallback.
    pub fn reject_pinned(
        &mut self,
        now: Duration,
        reject: impl Fn(&K) -> bool,
    ) -> Option<(K, Vec<Subscriber>)> {
        // A stuck worker never frees its credit on its own, so only the others can.
        if self.active.values().any(|running| !running.blocked) {
            return None;
        }
        let row = self.jobs.iter().position(|job| {
            reject(&job.key)
                && job.subscribers.iter().any(|interest| {
                    // A subscriber on a stuck mount failed because of the
                    // mount, not the budget: `reject_quarantined` owns it.
                    let demand = &interest.demand;
                    !self.is_quarantined(interest.work.device)
                        && demand.group.foreground()
                        && demand.earliest <= now
                        && demand.after.iter().all(|key| self.is_resident(key))
                })
        })?;
        let stuck: Vec<bool> = self.jobs[row]
            .subscribers
            .iter()
            .map(|interest| self.is_quarantined(interest.work.device))
            .collect();
        if stuck.iter().any(|&stuck| stuck) {
            let job = &mut self.jobs[row];
            let mut flags = stuck.into_iter();
            let mut refused = Vec::new();
            let mut kept = Vec::new();
            for interest in std::mem::take(&mut job.subscribers) {
                if flags.next().expect("one flag per subscriber") {
                    kept.push(interest);
                } else {
                    refused.push(interest.id);
                }
            }
            job.subscribers = kept;
            return Some((job.key.clone(), refused));
        }
        let job = self.remove_job(row);
        Some((
            job.key,
            job.subscribers
                .into_iter()
                .map(|interest| interest.id)
                .collect(),
        ))
    }

    /// Retires an execution exactly once and publishes only to its current
    /// subscribers. The result includes the actual resident allocation size.
    pub fn complete(
        &mut self,
        attempt: Attempt,
        now: Duration,
        result: Option<(V, u64)>,
    ) -> Option<Publication<V>> {
        let running = self.active.remove(&attempt)?;
        self.reserved -= running.bytes.reserved();
        self.input -= running.bytes.input;
        self.scratch -= running.bytes.scratch;
        if running.background {
            self.background_output -= running.bytes.output;
        } else {
            self.output -= running.bytes.output;
        }
        if running.speculative {
            self.speculation -= running.bytes.reserved();
        }
        if running.blocked {
            // The read finally returned. Its demand was failed when it was
            // quarantined, so nothing is published and no service time is learned.
            if let Some(volume) = running.device.volume()
                && let Some(record) = self.quarantine.get_mut(&volume)
            {
                record.blocked -= 1;
                if record.blocked == 0 {
                    self.quarantine.remove(&volume);
                }
            }
            return None;
        }
        let row = *self.job_index.get(&running.key)?;
        if self.jobs[row].attempt != Some(attempt) {
            return None;
        }
        let job = self.remove_job(row);
        let wanted: Vec<(Subscriber, u8)> = job
            .subscribers
            .iter()
            .map(|interest| (interest.id, interest.demand.distance))
            .collect();
        let subscribers: Vec<Subscriber> = wanted.iter().map(|&(id, _)| id).collect();
        let demand = job
            .subscribers
            .iter()
            .map(|interest| &interest.demand)
            .min_by_key(|demand| (demand.group, demand.distance))
            .expect("live job has subscribers");
        let value = result
            .filter(|(_, bytes)| {
                *bytes <= running.bytes.output
                    // A turn's output was reserved in the decode allocation at
                    // dispatch, unless the execution began as background work
                    // and was joined by a turn since: that one must find room.
                    && ((demand.group.foreground() && !running.background)
                        || (demand.group == Group::Background && self.make_background_room(*bytes))
                        || (demand.group != Group::Background
                            && self.make_room(
                                Bytes {
                                    input: 0,
                                    scratch: 0,
                                    output: *bytes,
                                },
                                (!demand.group.foreground()).then_some(demand.distance),
                                &demand.after,
                            )))
            })
            .map(|(value, bytes)| {
                self.service
                    .entry((running.device, running.service))
                    .or_default()
                    .observe(now.saturating_sub(running.started));
                let background = demand.group == Group::Background;
                let speculative = !demand.group.foreground() && !background;
                let touched = self.next_serial();
                let value = Lease(Arc::new(value));
                if background {
                    self.background_resident += bytes;
                    self.background_count += 1;
                } else {
                    self.resident += bytes;
                    if speculative {
                        self.speculative_resident += bytes;
                    }
                }
                self.cache_index.insert(job.key.clone(), self.cache.len());
                self.cache.push(Resident {
                    key: job.key,
                    value: value.clone(),
                    bytes,
                    touched,
                    distance: demand.distance,
                    speculative,
                    detail: demand.group == Group::VisibleRefinement || !demand.after.is_empty(),
                    protected: false,
                    background,
                    stale: false,
                    wanted,
                });
                value
            });
        Some(Publication { subscribers, value })
    }

    /// Quarantines the mount of an execution stuck inside a read.
    ///
    /// The caller knows the execution is stuck, not merely busy decoding: a
    /// cancelled worker that has not returned, or a read that has run past
    /// the mount's patience. The execution keeps its byte credit, which a
    /// kernel read may still be writing into, but gives up its CPU and read
    /// slots so foreground work elsewhere runs. Its job leaves the tables, so
    /// a late result is dropped, never published. The mount takes no new
    /// work until [`Self::retry_device`] grants a probe or the stuck worker
    /// returns. Returns `None` for an unknown, finished or CPU-only execution.
    pub fn quarantine(&mut self, attempt: Attempt) -> Option<Blocked<K>> {
        let running = self.active.get_mut(&attempt)?;
        if running.blocked || running.device == Device::Memory {
            return None;
        }
        running.blocked = true;
        let key = running.key.clone();
        let device = running.device;
        let volume = device.volume().expect("a read bucket has a volume");
        let record = self.quarantine.entry(volume).or_default();
        record.blocked += 1;
        record.open = false;
        let mut wanted = Vec::new();
        if let Some(&row) = self.job_index.get(&key)
            && self.jobs[row].attempt == Some(attempt)
        {
            // Only the subscribers who read this mount fail. One that can
            // run the content on a healthy device keeps its place in the
            // queue, with the stuck execution detached from the job.
            let job = &mut self.jobs[row];
            job.subscribers.retain(|interest| {
                let stuck = interest.work.device.volume() == device.volume();
                if stuck {
                    wanted.push(interest.id);
                }
                !stuck
            });
            if job.subscribers.is_empty() {
                self.remove_job(row);
            } else {
                job.attempt = None;
            }
        }
        Some(Blocked {
            key,
            subscribers: wanted,
        })
    }

    /// Read slots a device offers now. A mount with stuck workers offers
    /// none until a retry opens it, and then only as many as would keep its
    /// stuck workers within [`MAX_BLOCKED_PER_DEVICE`] if every execution
    /// started on it got stuck too.
    fn device_slots(&self, device: Device) -> usize {
        match device
            .volume()
            .and_then(|volume| self.quarantine.get(&volume))
        {
            None => device.slots(),
            Some(record) if record.open && self.blocked_workers() < MAX_BLOCKED_TOTAL => device
                .slots()
                .min(MAX_BLOCKED_PER_DEVICE.saturating_sub(record.blocked)),
            Some(_) => 0,
        }
    }

    /// Whether starting a read on a reopened mount could, if it and every
    /// read now in flight got stuck, put more than [`MAX_BLOCKED_TOTAL`]
    /// workers out of service. The demand waits for a read to return.
    fn reopened_read_would_exceed_the_total(&self, device: Device) -> bool {
        self.record(device).is_some_and(|record| record.open)
            && self.blocked_workers()
                + self
                    .active
                    .values()
                    .filter(|running| !running.blocked && running.device != Device::Memory)
                    .count()
                + 1
                > MAX_BLOCKED_TOTAL
    }

    /// Whether the mount takes no new work because a worker is stuck on it,
    /// or because stuck workers elsewhere already fill the total a retry
    /// may add to.
    pub fn is_quarantined(&self, device: Device) -> bool {
        self.record(device)
            .is_some_and(|record| !record.open || self.blocked_workers() >= MAX_BLOCKED_TOTAL)
    }

    fn record(&self, device: Device) -> Option<&Quarantine> {
        self.quarantine.get(&device.volume()?)
    }

    /// Whether two buckets share one mount's reads: the same bucket, or
    /// another on a volume that has a stuck worker.
    fn same_reads(&self, a: Device, b: Device) -> bool {
        a == b || (a.volume().is_some() && a.volume() == b.volume() && self.record(a).is_some())
    }

    /// Stuck workers that still hold byte credit.
    pub fn blocked_workers(&self) -> usize {
        self.quarantine.values().map(|record| record.blocked).sum()
    }

    /// Lets one replacement run on a quarantined mount after the user asked
    /// to retry. Refused once the mount already has
    /// [`MAX_BLOCKED_PER_DEVICE`] stuck workers or [`MAX_BLOCKED_TOTAL`] are
    /// stuck anywhere, so a mount that never answers cannot consume threads
    /// without limit. Returns whether work for the mount may now start.
    pub fn retry_device(&mut self, device: Device) -> bool {
        // Every worker that may yet get stuck counts against the total: the
        // stuck ones, every read now in flight that could get stuck, and the
        // slots a reopened mount may still fill.
        let in_flight = |volume: u64| {
            self.active
                .values()
                .filter(|running| !running.blocked && running.device.volume() == Some(volume))
                .count()
        };
        let reading = self
            .active
            .values()
            .filter(|running| !running.blocked && running.device != Device::Memory)
            .count();
        let reopened: usize = self
            .quarantine
            .iter()
            .filter(|(_, record)| record.open)
            .map(|(&volume, _)| {
                self.device_slots(Device::Local(volume))
                    .saturating_sub(in_flight(volume))
            })
            .sum();
        let committed = self.blocked_workers() + reading + reopened;
        let Some(record) = device
            .volume()
            .and_then(|volume| self.quarantine.get_mut(&volume))
        else {
            return true;
        };
        if record.open {
            // Already reopened, but closed again once the total is full.
            return self.blocked_workers() < MAX_BLOCKED_TOTAL;
        }
        // Opening the mount lets as many reads start as its cap leaves.
        let added = device
            .slots()
            .min(MAX_BLOCKED_PER_DEVICE.saturating_sub(record.blocked));
        if record.blocked >= MAX_BLOCKED_PER_DEVICE || committed + added > MAX_BLOCKED_TOTAL {
            return false;
        }
        record.open = true;
        true
    }

    /// Takes the demand that waits on a quarantined mount, so its
    /// subscribers can be told at once instead of waiting behind a read that
    /// may never return. A job another subscriber can still run on a healthy
    /// device stays queued for them. Call after dispatch has exhausted
    /// runnable work.
    pub fn reject_quarantined(&mut self) -> Option<(K, Vec<Subscriber>)> {
        let row = self.jobs.iter().position(|job| {
            job.attempt.is_none()
                && job
                    .subscribers
                    .iter()
                    .any(|interest| self.is_quarantined(interest.work.device))
        })?;
        let blocked: Vec<bool> = self.jobs[row]
            .subscribers
            .iter()
            .map(|interest| self.is_quarantined(interest.work.device))
            .collect();
        if blocked.iter().all(|&blocked| blocked) {
            let job = self.remove_job(row);
            return Some((
                job.key,
                job.subscribers
                    .into_iter()
                    .map(|interest| interest.id)
                    .collect(),
            ));
        }
        let job = &mut self.jobs[row];
        let mut flags = blocked.into_iter();
        let mut refused = Vec::new();
        job.subscribers.retain(|interest| {
            let drop = flags.next().expect("one flag per subscriber");
            if drop {
                refused.push(interest.id);
            }
            !drop
        });
        Some((job.key.clone(), refused))
    }

    fn next_serial(&mut self) -> u64 {
        self.serial = self
            .serial
            .checked_add(1)
            .expect("scheduler sequence exhausted");
        self.serial
    }

    fn remove_job(&mut self, row: usize) -> Job<K, W> {
        let job = self.jobs.swap_remove(row);
        self.job_index.remove(&job.key);
        if let Some(moved) = self.jobs.get(row) {
            self.job_index.insert(moved.key.clone(), row);
        }
        job
    }

    /// Bytes an execution is short of the shared pools, and of the prefetch
    /// allowance when it is speculative. `total` and `output` are the two
    /// shortages whose larger one eviction must cover.
    fn shortage(&self, bytes: Bytes, speculative: bool) -> (u64, u64, u64) {
        let total_short = bytes
            .reserved()
            .saturating_sub(self.limits.bytes - self.charged_bytes());
        let output_short = bytes
            .output
            .saturating_sub(self.limits.decoded - self.resident - self.output);
        let prefetch_short = if speculative {
            bytes
                .reserved()
                .saturating_sub(self.limits.prefetch - self.speculation - self.speculative_resident)
        } else {
            0
        };
        (total_short, output_short, prefetch_short)
    }

    /// The nearest reading distance beyond the view at which a current demand
    /// generation asked for it ahead of need, if one did: its forecast. A
    /// page on screen is kept by its lease instead, a tile client never
    /// changes generation and asks from distance 0, and a stale page cannot
    /// be asked for again, so none of them is forecast.
    fn forecast(&self, entry: &Resident<K, V>) -> Option<u8> {
        if entry.stale {
            return None;
        }
        entry
            .wanted
            .iter()
            .filter(|&&(id, distance)| distance > 0 && self.is_current(id))
            .map(|&(_, distance)| distance)
            .min()
    }

    /// Whether eviction may take `entry` to admit work. `speculation` is the
    /// reading distance of speculative work, and `None` for a turn's own.
    fn evictable(&self, entry: &Resident<K, V>, speculation: Option<u8>, keep: &[K]) -> bool {
        // Lease does not expose Weak handles, so once the table is the
        // only owner, no other thread can acquire a new pin.
        Arc::strong_count(&entry.value.0) == 1
            && !entry.background
            && !keep.contains(&entry.key)
            // Speculation never displaces a forecast at least as near as its
            // own: a farther spread must not evict the next one.
            && speculation.is_none_or(|distance| {
                self.forecast(entry).is_none_or(|forecast| forecast > distance)
            })
    }

    /// Makes room for an execution, or for a result that needs room after
    /// all. What no current demand forecasts goes first, so a page the
    /// reader left gives way to the next spread; among forecasts, the
    /// farthest from the reader goes first. Room beyond the shortage is
    /// taken only from what is not forecast, so the margin that spares the
    /// next admission an eviction never costs the next spread its pixels.
    fn make_room(&mut self, bytes: Bytes, speculation: Option<u8>, keep: &[K]) -> bool {
        let (total_short, output_short, prefetch_short) =
            self.shortage(bytes, speculation.is_some());
        let required = total_short.max(output_short);
        if required == 0 && prefetch_short == 0 {
            return true;
        }
        let (available, speculative_available) = self
            .cache
            .iter()
            .filter(|entry| self.evictable(entry, speculation, keep))
            .fold((0, 0), |(all, prefetch), entry| {
                (
                    all + entry.bytes,
                    prefetch + if entry.speculative { entry.bytes } else { 0 },
                )
            });
        if available < required || speculative_available < prefetch_short {
            return false;
        }
        let mut target = required;
        if total_short > 0 {
            target = target.max(total_short.saturating_add(self.limits.bytes / 100 * 15));
        }
        if output_short > 0 {
            target = target.max(output_short.saturating_add(self.limits.decoded / 100 * 15));
        }
        let mut reclaimed = 0;
        let mut reclaimed_prefetch = 0;
        while reclaimed < target || reclaimed_prefetch < prefetch_short {
            let short = reclaimed < required || reclaimed_prefetch < prefetch_short;
            let Some(row) = self
                .cache
                .iter()
                .enumerate()
                .filter_map(|(row, entry)| {
                    let forecast = self.forecast(entry);
                    (self.evictable(entry, speculation, keep)
                        && (reclaimed_prefetch >= prefetch_short || entry.speculative)
                        && (short || forecast.is_none()))
                    .then_some((row, entry, forecast))
                })
                .min_by_key(|(_, entry, forecast)| {
                    (
                        !entry.stale,
                        forecast.is_some(),
                        forecast.map(Reverse),
                        entry.tier(),
                        Reverse(entry.distance),
                        entry.touched,
                    )
                })
                .map(|(row, ..)| row)
            else {
                break;
            };
            let entry = self.remove_resident(row);
            if entry.speculative {
                reclaimed_prefetch += entry.bytes;
            }
            reclaimed += entry.bytes;
        }
        reclaimed >= required && reclaimed_prefetch >= prefetch_short
    }

    /// Takes one resident out of the tables and its bytes out of its pool.
    fn remove_resident(&mut self, row: usize) -> Resident<K, V> {
        let entry = self.cache.swap_remove(row);
        self.cache_index.remove(&entry.key);
        if let Some(moved) = self.cache.get(row) {
            self.cache_index.insert(moved.key.clone(), row);
        }
        if entry.background {
            self.background_resident -= entry.bytes;
            self.background_count -= 1;
        } else {
            self.resident -= entry.bytes;
            if entry.speculative {
                self.speculative_resident -= entry.bytes;
            }
        }
        entry
    }

    /// Evicts one unleased background result: stale ones first, then those
    /// farthest from the viewport, then the least recently used.
    fn evict_background(&mut self) -> bool {
        let Some((row, _)) = self
            .cache
            .iter()
            .enumerate()
            .filter(|(_, entry)| entry.background && Arc::strong_count(&entry.value.0) == 1)
            .min_by_key(|(_, entry)| (!entry.stale, Reverse(entry.distance), entry.touched))
        else {
            return false;
        };
        self.remove_resident(row);
        true
    }

    /// Makes room in the background pool for one more result of `bytes`.
    /// Leased results cannot be evicted, so the answer can be no.
    fn make_background_room(&mut self, bytes: u64) -> bool {
        if bytes > self.limits.background || self.limits.background_entries == 0 {
            return false;
        }
        while self.background_resident > self.limits.background - bytes
            || self.background_count >= self.limits.background_entries
        {
            if !self.evict_background() {
                return false;
            }
        }
        true
    }

    fn balance_protected(&mut self) {
        let mut protected: u64 = self
            .cache
            .iter()
            .filter(|entry| entry.protected)
            .map(|entry| entry.bytes)
            .sum();
        while protected > self.limits.decoded / 4 * 3 {
            let entry = self
                .cache
                .iter_mut()
                .filter(|entry| entry.protected)
                .min_by_key(|entry| entry.touched)
                .expect("protected bytes have rows");
            entry.protected = false;
            protected -= entry.bytes;
        }
    }
}

#[cfg(test)]
#[path = "still/tests.rs"]
mod tests;
