use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use lt_format_api::ProviderError;
use lt_format_api::stream::{
    BitmapCue, FrameArena, FrameLayout, FrameMeta, PcmWriter, RingFull, StreamStats, StreamWorker,
};
use lt_format_api::transport::Channel;

/// The generation moved on or the stream is closing: stop what you were
/// doing for the old one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cancelled;

/// Who may touch a slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Owner {
    /// In the free list; a decoder may take it.
    Free,
    /// A decoder is writing it.
    Writing,
    /// Delivered; the host owns it until it releases it.
    Host,
}

#[derive(Debug)]
struct Slots {
    owner: Vec<Owner>,
    /// A slice of the slot is lent out right now (see `write_slot`).
    leased: Vec<bool>,
    free: VecDeque<u32>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

struct Inner {
    /// Serialises sends with generation changes: a frame is sent only if its
    /// generation is the current one at the moment of sending.
    send: Mutex<Channel>,
    generation: AtomicU32,
    shutdown: AtomicBool,
    slots: Mutex<Slots>,
    slot_free: Condvar,
    /// Whether the runtime has sent `Bound`. Events wait for it: the host
    /// accepts nothing but the `Bound` reply until then.
    open: Mutex<bool>,
    opened: Condvar,
    arena: FrameArena,
    audio: Mutex<Option<PcmWriter>>,
    stats: Mutex<StreamStats>,
}

/// Where a backend puts what it decodes.
///
/// Cheap to clone and safe to use from any decoding thread. The methods
/// enforce the protocol: slots are written only while owned, and frames,
/// audio and cues from a generation that is no longer current are discarded
/// without being sent.
#[derive(Clone)]
pub struct Output {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for Output {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Output")
            .field("generation", &self.generation())
            .finish_non_exhaustive()
    }
}

impl Output {
    pub(crate) fn new(
        send: Channel,
        arena: FrameArena,
        audio: Option<PcmWriter>,
        generation: u32,
    ) -> Self {
        let slots = arena.layout().slots();
        Self {
            inner: Arc::new(Inner {
                send: Mutex::new(send),
                generation: AtomicU32::new(generation),
                shutdown: AtomicBool::new(false),
                slots: Mutex::new(Slots {
                    owner: vec![Owner::Free; slots as usize],
                    leased: vec![false; slots as usize],
                    free: (0..slots).collect(),
                }),
                slot_free: Condvar::new(),
                open: Mutex::new(false),
                opened: Condvar::new(),
                arena,
                audio: Mutex::new(audio),
                stats: Mutex::new(StreamStats::default()),
            }),
        }
    }

    /// The generation output must carry to be sent.
    #[must_use]
    pub fn generation(&self) -> u32 {
        self.inner.generation.load(Ordering::Acquire)
    }

    /// The bound arena's layout.
    #[must_use]
    pub fn layout(&self) -> &FrameLayout {
        self.inner.arena.layout()
    }

    /// Whether the host connection is gone or the stream is closing.
    #[must_use]
    pub fn is_shutdown(&self) -> bool {
        self.inner.shutdown.load(Ordering::Acquire)
    }

    /// Counters for `StatsRequest`.
    #[must_use]
    pub fn stats(&self) -> StreamStats {
        *lock(&self.inner.stats)
    }

    /// Records pictures a backend decoded or discarded before delivery.
    pub fn count(&self, decoded: u64, skipped: u64) {
        let mut stats = lock(&self.inner.stats);
        stats.decoded += decoded;
        stats.skipped += skipped;
    }

    /// Sends one message, or marks the stream shut down when the host is
    /// gone. Returns whether it was sent.
    fn send(&self, channel: &Channel, message: &StreamWorker) -> bool {
        let sent = channel.send(message, &[]).is_ok();
        if !sent {
            self.shutdown();
        }
        sent
    }

    /// Sends a reply that is not backend output, through the one writer
    /// every message of the stream uses.
    pub(crate) fn reply(&self, message: &StreamWorker) {
        let channel = lock(&self.inner.send);
        self.send(&channel, message);
    }

    /// Lets events through: the runtime calls it right after it has sent
    /// `Bound`, so no `FrameReady`, cue, clock or end can come first.
    pub(crate) fn open_stream(&self) {
        *lock(&self.inner.open) = true;
        self.inner.opened.notify_all();
    }

    /// Waits until the stream is open. Returns `false` when it shuts down
    /// first.
    fn wait_open(&self) -> bool {
        let mut open = lock(&self.inner.open);
        while !*open {
            if self.is_shutdown() {
                return false;
            }
            // A timeout bounds how long a shutdown can be missed between
            // the check above and the wait.
            open = self
                .inner
                .opened
                .wait_timeout(open, Duration::from_millis(50))
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
        true
    }

    /// Makes `generation` current and tells the host. From here on nothing
    /// older is sent; decoders waiting on a slot or audio space for an older
    /// generation wake and return [`Cancelled`].
    pub(crate) fn begin_generation(&self, generation: u32) {
        {
            let channel = lock(&self.inner.send);
            self.inner.generation.store(generation, Ordering::Release);
            self.send(&channel, &StreamWorker::Flushed { generation });
        }
        let _slots = lock(&self.inner.slots);
        self.inner.slot_free.notify_all();
    }

    /// Stops the stream: every waiting decoder returns [`Cancelled`].
    pub fn shutdown(&self) {
        self.inner.shutdown.store(true, Ordering::Release);
        {
            let _slots = lock(&self.inner.slots);
            self.inner.slot_free.notify_all();
        }
        let _open = lock(&self.inner.open);
        self.inner.opened.notify_all();
    }

    /// Waits for a free slot for a frame of `generation`.
    ///
    /// # Errors
    ///
    /// [`Cancelled`] when the generation is no longer current or the stream
    /// is closing.
    pub fn acquire_slot(&self, generation: u32) -> Result<u32, Cancelled> {
        let mut slots = lock(&self.inner.slots);
        let mut waited = false;
        loop {
            if self.is_shutdown() || self.generation() != generation {
                return Err(Cancelled);
            }
            if let Some(slot) = slots.free.pop_front() {
                slots.owner[slot as usize] = Owner::Writing;
                if waited {
                    lock(&self.inner.stats).slot_waits += 1;
                }
                return Ok(slot);
            }
            waited = true;
            // A timeout bounds how long a generation change can be missed
            // between the check above and the wait.
            slots = self
                .inner
                .slot_free
                .wait_timeout(slots, Duration::from_millis(50))
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }

    /// Lends the whole of a slot acquired with [`Output::acquire_slot`].
    ///
    /// # Panics
    ///
    /// When the caller does not hold `slot`, or another call is already
    /// writing it: a backend bug. Only one slice of a slot exists at a time.
    pub fn write_slot<R>(&self, slot: u32, write: impl FnOnce(&mut [u8]) -> R) -> R {
        /// Ends the lease even when `write` panics.
        struct Lease<'a>(&'a Output, u32);
        impl Drop for Lease<'_> {
            fn drop(&mut self) {
                lock(&self.0.inner.slots).leased[self.1 as usize] = false;
            }
        }
        {
            let mut slots = lock(&self.inner.slots);
            assert_eq!(
                slots.owner[slot as usize],
                Owner::Writing,
                "slot {slot} written without being acquired"
            );
            assert!(
                !slots.leased[slot as usize],
                "slot {slot} is already being written"
            );
            slots.leased[slot as usize] = true;
        }
        let _lease = Lease(self, slot);
        // SAFETY: the slot is `Writing`, so this worker owns it and the host
        // has not been told about it; the lease above makes this the only
        // slice of it in the process.
        unsafe { self.inner.arena.with_slot_mut(slot, write) }.expect("an acquired slot exists")
    }

    /// Gives an acquired slot back unused.
    pub fn abandon_slot(&self, slot: u32) {
        let mut slots = lock(&self.inner.slots);
        if slots.owner[slot as usize] == Owner::Writing {
            slots.owner[slot as usize] = Owner::Free;
            slots.free.push_back(slot);
            self.inner.slot_free.notify_one();
        }
    }

    /// Hands a written slot to the host. Returns `false` when the frame was
    /// stale or the host is gone, in which case the slot is free again.
    ///
    /// # Panics
    ///
    /// When the caller does not hold `meta.slot`: a backend bug.
    pub fn frame_ready(&self, meta: FrameMeta) -> bool {
        assert_eq!(
            lock(&self.inner.slots).owner[meta.slot as usize],
            Owner::Writing,
            "slot {} delivered without being acquired",
            meta.slot
        );
        let open = self.wait_open();
        let delivered = {
            let channel = lock(&self.inner.send);
            let current = open && meta.generation == self.generation() && !self.is_shutdown();
            if current {
                // The host may release the slot the moment it has the
                // message, so ownership moves first and returns if the send
                // fails.
                lock(&self.inner.slots).owner[meta.slot as usize] = Owner::Host;
            }
            let sent = current && self.send(&channel, &StreamWorker::FrameReady(meta));
            if current && !sent {
                lock(&self.inner.slots).owner[meta.slot as usize] = Owner::Writing;
            }
            sent
        };
        if delivered {
            lock(&self.inner.stats).delivered += 1;
        } else {
            self.abandon_slot(meta.slot);
        }
        delivered
    }

    /// The host released `slot`.
    ///
    /// # Errors
    ///
    /// [`ProviderError::OutputRejected`] when the host did not own it.
    pub(crate) fn release(&self, slot: u32) -> Result<(), ProviderError> {
        let mut slots = lock(&self.inner.slots);
        match slots.owner.get(slot as usize) {
            Some(Owner::Host) => {
                slots.owner[slot as usize] = Owner::Free;
                slots.free.push_back(slot);
                self.inner.slot_free.notify_one();
                Ok(())
            }
            _ => Err(ProviderError::OutputRejected(format!(
                "host released slot {slot}, which it does not own"
            ))),
        }
    }

    /// Appends audio, waiting for ring space.
    ///
    /// # Errors
    ///
    /// [`Cancelled`] when the generation is no longer current, the stream is
    /// closing or the stream has no audio.
    pub fn write_audio(
        &self,
        generation: u32,
        pts_us: i64,
        samples: &[u8],
    ) -> Result<(), Cancelled> {
        loop {
            if self.is_shutdown() || self.generation() != generation {
                return Err(Cancelled);
            }
            let result = {
                let mut audio = lock(&self.inner.audio);
                // Hold the send lock so a generation change cannot slip in
                // between the check and the write.
                let _gate = lock(&self.inner.send);
                if self.generation() != generation {
                    return Err(Cancelled);
                }
                match audio.as_mut() {
                    Some(writer) => writer.try_write(generation, pts_us, samples),
                    None => return Err(Cancelled),
                }
            };
            match result {
                Ok(()) => return Ok(()),
                Err(RingFull::Wait) => std::thread::sleep(Duration::from_millis(1)),
                Err(error) => {
                    self.fail(ProviderError::OutputRejected(error.to_string()));
                    return Err(Cancelled);
                }
            }
        }
    }

    /// Sends a subtitle cue of `generation`, unless it is stale.
    pub fn subtitle(&self, generation: u32, start_us: i64, end_us: i64, text: String) {
        if !self.wait_open() {
            return;
        }
        let channel = lock(&self.inner.send);
        if generation == self.generation() {
            self.send(
                &channel,
                &StreamWorker::Subtitle {
                    generation,
                    start_us,
                    end_us,
                    text,
                },
            );
        }
    }

    /// Reports the playback position of a worker-master stream, unless
    /// `generation` is stale.
    pub fn clock(&self, generation: u32, media_us: i64) {
        if !self.wait_open() {
            return;
        }
        let channel = lock(&self.inner.send);
        if generation == self.generation() {
            self.send(
                &channel,
                &StreamWorker::Clock {
                    generation,
                    media_us,
                },
            );
        }
    }

    /// Reports completion only while this seek is still current.
    #[cfg(feature = "ffmpeg")]
    pub(crate) fn flush_complete(&self, generation: u32) {
        let channel = lock(&self.inner.send);
        if self.generation() == generation {
            self.send(&channel, &StreamWorker::FlushComplete { generation });
        }
    }

    /// Says no more audio will come for `generation`, unless it is stale, so
    /// the host stops waiting for PCM and runs the clock on host time.
    pub fn audio_ended(&self, generation: u32) {
        self.audio_clock_event(generation, StreamWorker::AudioEnded { generation });
    }

    /// Lets the host run through a possible gap without declaring audio EOF.
    #[cfg(feature = "ffmpeg")]
    pub(crate) fn audio_gap(&self, generation: u32) {
        self.audio_clock_event(generation, StreamWorker::AudioGap { generation });
    }

    /// Sends a bitmap subtitle cue, unless its generation is stale.
    pub fn bitmap_subtitle(&self, cue: BitmapCue) {
        let generation = cue.generation;
        self.audio_clock_event(generation, StreamWorker::BitmapSubtitle(cue));
    }

    /// Sends `event` of `generation` once the stream is open, unless the
    /// generation is stale by then.
    fn audio_clock_event(&self, generation: u32, event: StreamWorker) {
        if !self.wait_open() {
            return;
        }
        let channel = lock(&self.inner.send);
        if generation == self.generation() {
            self.send(&channel, &event);
        }
    }

    /// Reports the end of `generation`, unless it is stale.
    pub fn ended(&self, generation: u32) {
        if !self.wait_open() {
            return;
        }
        let channel = lock(&self.inner.send);
        if generation == self.generation() {
            self.send(&channel, &StreamWorker::Ended { generation });
        }
    }

    /// Reports a fatal error and shuts the stream down.
    pub fn fail(&self, error: ProviderError) {
        {
            let channel = lock(&self.inner.send);
            self.send(&channel, &StreamWorker::Failed(error));
        }
        self.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::net::UnixStream;
    use std::time::Instant;

    use lt_format_api::stream::{FrameLayout, SLOTS, StreamHost};

    use super::*;

    fn unopened() -> (Output, Channel, Channel) {
        let (worker, host) = UnixStream::pair().unwrap();
        let layout = FrameLayout::new(16, 16, SLOTS).unwrap();
        let (_fd, arena) = FrameArena::create(layout).unwrap();
        let output = Output::new(Channel::new(worker.try_clone().unwrap()), arena, None, 0);
        (output, Channel::new(worker), Channel::new(host))
    }

    fn output() -> (Output, Channel, Channel) {
        let (output, runtime, host) = unopened();
        output.open_stream();
        (output, runtime, host)
    }

    /// A backend that starts decoding at bind and delivers at once must not
    /// get its `FrameReady` ahead of the `Bound` the host is waiting for.
    #[test]
    fn events_wait_for_the_stream_to_open_so_bound_is_first() {
        let (output, _runtime, host) = unopened();
        let backend = output.clone();
        let decoder = std::thread::spawn(move || {
            let slot = backend.acquire_slot(0).unwrap();
            backend.subtitle(0, 0, 1, "early".into());
            backend.ended(0);
            backend.clock(0, 7);
            backend.frame_ready(meta(0, slot))
        });
        let quiet = host.recv::<StreamWorker>(Some(Instant::now() + Duration::from_millis(150)));
        assert!(
            matches!(quiet, Err(lt_format_api::wire::WireError::Timeout)),
            "an event escaped before the stream opened: {quiet:?}"
        );
        output.reply(&StreamWorker::Bound(Ok(lt_format_api::stream::BoundInfo {
            slots: SLOTS,
            row_stride: 64,
        })));
        output.open_stream();
        let (first, _) = host.recv::<StreamWorker>(None).unwrap();
        assert!(matches!(first, StreamWorker::Bound(Ok(_))), "{first:?}");
        assert!(decoder.join().unwrap());
        let mut kinds = Vec::new();
        for _ in 0..4 {
            kinds.push(std::mem::discriminant(
                &host.recv::<StreamWorker>(None).unwrap().0,
            ));
        }
        assert_eq!(kinds.len(), 4);
    }

    #[test]
    fn waiting_events_give_up_when_the_stream_shuts_down_unopened() {
        let (output, _runtime, _host) = unopened();
        let slot = output.acquire_slot(0).unwrap();
        let backend = output.clone();
        let waiter = std::thread::spawn(move || backend.frame_ready(meta(0, slot)));
        std::thread::sleep(Duration::from_millis(60));
        output.shutdown();
        assert!(!waiter.join().unwrap());
    }

    #[test]
    #[should_panic(expected = "already being written")]
    fn a_slot_is_lent_to_one_writer_at_a_time() {
        let (output, _runtime, _host) = output();
        let slot = output.acquire_slot(0).unwrap();
        output.write_slot(slot, |_| output.write_slot(slot, |_| ()));
    }

    #[test]
    fn a_panic_while_writing_ends_the_lease() {
        let (output, _runtime, _host) = output();
        let slot = output.acquire_slot(0).unwrap();
        let failed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            output.write_slot(slot, |_| panic!("decoder bug"));
        }));
        assert!(failed.is_err());
        output.write_slot(slot, |bytes| bytes[0] = 1);
    }

    fn meta(generation: u32, slot: u32) -> FrameMeta {
        FrameMeta {
            generation,
            slot,
            pts_us: 0,
            duration_us: 1,
            width: 16,
            height: 16,
        }
    }

    /// A host that releases every slot the instant it sees it, as it does for
    /// a frame it finds stale, must never find the worker still thinking it
    /// owns the slot.
    #[test]
    fn a_release_that_races_the_delivery_finds_the_slot_owned_by_the_host() {
        let (output, runtime, host) = output();
        let host_thread = std::thread::spawn(move || {
            while let Ok((message, _)) = host.recv::<StreamWorker>(None) {
                if let StreamWorker::FrameReady(meta) = message
                    && host
                        .send(&StreamHost::Release { slot: meta.slot }, &[])
                        .is_err()
                {
                    // The worker closed its socket: the test is over.
                    break;
                }
            }
        });
        let runtime_output = output.clone();
        let runtime_thread = std::thread::spawn(move || {
            let mut failures = Vec::new();
            while let Ok((message, _)) = runtime.recv::<StreamHost>(None) {
                if let StreamHost::Release { slot } = message
                    && let Err(error) = runtime_output.release(slot)
                {
                    failures.push(error);
                }
            }
            failures
        });
        for _ in 0..20_000 {
            let slot = output.acquire_slot(0).unwrap();
            assert!(output.frame_ready(meta(0, slot)));
        }
        // Shutting the socket down wakes both helper threads' blocked reads.
        output
            .inner
            .send
            .lock()
            .unwrap()
            .stream()
            .shutdown(std::net::Shutdown::Both)
            .unwrap();
        host_thread.join().unwrap();
        let failures = runtime_thread.join().unwrap();
        assert!(failures.is_empty(), "{failures:?}");
    }

    #[test]
    fn frames_of_a_superseded_generation_are_not_sent_and_free_their_slot() {
        let (output, _runtime, host) = output();
        let slot = output.acquire_slot(0).unwrap();
        output.begin_generation(1);
        assert!(!output.frame_ready(meta(0, slot)));
        // The slot is free again: all three can be acquired for the new
        // generation.
        let mut all: Vec<u32> = (0..SLOTS)
            .map(|_| output.acquire_slot(1).unwrap())
            .collect();
        all.sort_unstable();
        assert_eq!(all, vec![0, 1, 2]);
        assert!(all.contains(&slot));
        assert_eq!(
            host.recv::<StreamWorker>(None).unwrap().0,
            StreamWorker::Flushed { generation: 1 }
        );
        assert_eq!(output.stats().delivered, 0);
    }

    #[test]
    fn a_release_of_a_slot_the_host_does_not_hold_is_refused() {
        let (output, _runtime, _host) = output();
        assert!(output.release(0).is_err());
        assert!(output.release(99).is_err());
        let slot = output.acquire_slot(0).unwrap();
        assert!(output.release(slot).is_err(), "still being written");
    }

    #[test]
    fn waiting_for_a_slot_ends_when_the_generation_moves_or_the_stream_stops() {
        let (output, _runtime, _host) = output();
        let held: Vec<u32> = (0..SLOTS)
            .map(|_| output.acquire_slot(0).unwrap())
            .collect();
        assert_eq!(held.len(), SLOTS as usize);
        let waiter = {
            let output = output.clone();
            std::thread::spawn(move || output.acquire_slot(0))
        };
        std::thread::sleep(Duration::from_millis(60));
        output.begin_generation(1);
        assert_eq!(waiter.join().unwrap(), Err(Cancelled));
        let waiter = {
            let output = output.clone();
            std::thread::spawn(move || output.acquire_slot(1))
        };
        std::thread::sleep(Duration::from_millis(60));
        output.shutdown();
        assert_eq!(waiter.join().unwrap(), Err(Cancelled));
        assert!(output.is_shutdown());
    }
}
