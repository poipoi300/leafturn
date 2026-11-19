use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use lt_format_api::ProviderError;
use lt_format_api::stream::{
    FrameArena, FrameLayout, FrameMeta, PcmWriter, RingFull, StreamStats, StreamWorker,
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
                    free: (0..slots).collect(),
                }),
                slot_free: Condvar::new(),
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
        let _slots = lock(&self.inner.slots);
        self.inner.slot_free.notify_all();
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
    /// When the caller does not hold `slot`: a backend bug.
    pub fn write_slot<R>(&self, slot: u32, write: impl FnOnce(&mut [u8]) -> R) -> R {
        assert_eq!(
            lock(&self.inner.slots).owner[slot as usize],
            Owner::Writing,
            "slot {slot} written without being acquired"
        );
        self.inner
            .arena
            .with_slot_mut(slot, write)
            .expect("an acquired slot exists")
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
        let delivered = {
            let channel = lock(&self.inner.send);
            meta.generation == self.generation()
                && !self.is_shutdown()
                && self.send(&channel, &StreamWorker::FrameReady(meta))
        };
        if delivered {
            lock(&self.inner.slots).owner[meta.slot as usize] = Owner::Host;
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

    /// Reports the end of `generation`, unless it is stale.
    pub fn ended(&self, generation: u32) {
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
