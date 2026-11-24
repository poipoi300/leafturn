//! Demand-driven thumbnails for the filmstrip and slider.
//!
//! Thumbnails are [`Group::Background`] demand on the one shared
//! [`Scheduler`], never a second scheduler with its own threads:
//!
//! * One job serves every window that shows the same page. The key names the
//!   source, page, source revision and scale-and-encoding generation, so a
//!   thumbnail is never confused with another revision's or size's.
//! * A thumbnail never takes the last CPU slot or a second read of a local
//!   device, ranks below every foreground group, and is asked to stop when a
//!   foreground demand needs the slot it holds. See [`Scheduler::subscribe`].
//! * Resident thumbnails live in their own pool, capped in bytes and in pages
//!   (see [`ThumbnailBudget`]), so a long filmstrip never evicts a page the
//!   reader is looking at. The disk cache beside it takes its cap from the same
//!   budget.
//! * A job reuses a page that is already decoded, or a thumbnail already on
//!   disk, before decoding the page again, and reserves only what its way of
//!   making the thumbnail needs ([`Source`]).
//! * A changed source revision drops its queued, running and resident results
//!   ([`Scheduler::invalidate`]) and a late result is never published.

use std::time::Duration;

use crate::still::{
    Bytes, Demand, Device, Group, Lease, Limits, Scheduler, Subscriber, Subscription, Work,
};

const MIB: u64 = 1 << 20;

/// Memory and disk caps for thumbnails (PLAN §4.4).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ThumbnailBudget {
    /// Resident bytes: 32 MiB of the 512 MiB host-managed budget.
    pub memory: u64,
    /// Resident pages, NeeView's `ThumbnailPageCapacity`.
    pub pages: usize,
    /// Profile-private disk cache, the low end of the plan's 1–2 GiB.
    pub disk: u64,
}

impl Default for ThumbnailBudget {
    fn default() -> Self {
        Self {
            memory: 32 * MIB,
            pages: 100,
            disk: 1024 * MIB,
        }
    }
}

impl ThumbnailBudget {
    /// The 8 GiB low-memory profile: the memory share scales with the 192 MiB
    /// host budget, and the disk cache is 512 MiB.
    #[must_use]
    pub const fn low_memory() -> Self {
        Self {
            memory: 12 * MIB,
            pages: 100,
            disk: 512 * MIB,
        }
    }

    /// `limits` with the background pool set to this budget.
    #[must_use]
    pub const fn limits(self, limits: Limits) -> Limits {
        Limits {
            background: self.memory,
            background_entries: self.pages,
            ..limits
        }
    }
}

/// What makes a thumbnail unique. Every field is part of the cache key.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ThumbnailKey<S, P> {
    /// The book or file the page belongs to.
    pub source: S,
    /// The page occurrence inside it.
    pub page: P,
    /// Increases whenever the source's content evidence changes.
    pub revision: u64,
    /// The scale and encoding, from `ThumbnailPolicy::generation`.
    pub generation: u32,
}

impl<S: PartialEq, P> ThumbnailKey<S, P> {
    /// Whether this key names an older revision of `source`.
    pub fn is_stale(&self, source: &S, current: u64) -> bool {
        self.source == *source && self.revision != current
    }
}

/// The room a thumbnail's own scaling and encoding needs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScaleCost {
    /// Averaging accumulators and the encoder's buffers.
    pub scratch: u64,
    /// The largest thumbnail's pixels.
    pub output: u64,
}

/// The room a fresh decode of the page needs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DecodeCost {
    /// Encoded bytes and staging.
    pub input: u64,
    /// Decoder workspace.
    pub scratch: u64,
    /// The decoded plane, which the job drops once it has scaled it.
    pub output: u64,
}

/// How a thumbnail will be made. Choose the cheapest way available.
#[derive(Debug)]
pub enum Source<V> {
    /// The page is decoded and resident. Scale it: no read, no decode.
    Reuse(Lease<V>),
    /// The disk cache holds the thumbnail. Read the JPEG and decode it.
    Stored {
        /// Size of the stored JPEG.
        jpeg: u64,
    },
    /// Decode the page from its source.
    Decode(DecodeCost),
}

impl<V> Source<V> {
    /// Picks reuse of a resident decode, else a stored thumbnail, else a fresh
    /// decode. Looking at a resident page changes neither its eviction order
    /// nor its protection.
    pub fn choose<K, W>(
        table: &Scheduler<K, W, V>,
        decoded: Option<&K>,
        stored: Option<u64>,
        decode: DecodeCost,
    ) -> Self
    where
        K: Clone + Eq + std::hash::Hash,
        W: Clone,
    {
        if let Some(lease) = decoded.and_then(|key| table.peek(key)) {
            Self::Reuse(lease)
        } else if let Some(jpeg) = stored {
            Self::Stored { jpeg }
        } else {
            Self::Decode(decode)
        }
    }

    /// The credit the job reserves in one decision.
    #[must_use]
    pub fn bytes(&self, scale: ScaleCost) -> Bytes {
        match self {
            Self::Reuse(_) => Bytes {
                input: 0,
                scratch: scale.scratch,
                output: scale.output,
            },
            Self::Stored { jpeg } => Bytes {
                input: *jpeg,
                scratch: scale.scratch,
                output: scale.output,
            },
            Self::Decode(decode) => Bytes {
                input: decode.input,
                scratch: decode
                    .scratch
                    .saturating_add(decode.output)
                    .saturating_add(scale.scratch),
                output: scale.output,
            },
        }
    }

    /// The read bucket. Reuse touches no file. A stored thumbnail reads the
    /// cache's volume, and a decode reads the source's.
    #[must_use]
    pub const fn device(&self, cache: Device, source: Device) -> Device {
        match self {
            Self::Reuse(_) => Device::Memory,
            Self::Stored { .. } => cache,
            Self::Decode(_) => source,
        }
    }

    /// A service-time bucket, so each way of making a thumbnail learns its own
    /// p90 and a cheap one never borrows a slow one's estimate.
    #[must_use]
    pub const fn service(&self) -> u32 {
        match self {
            Self::Reuse(_) => 0x7468_0000,
            Self::Stored { .. } => 0x7468_0001,
            Self::Decode(_) => 0x7468_0002,
        }
    }
}

/// Where a thumbnail sits relative to what the reader is looking at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Visible {
    /// Pages from the viewport. Nearer thumbnails are kept when room runs out.
    pub distance: u8,
    /// When the filmstrip would like it, on the coordinator's clock.
    pub deadline: Duration,
}

/// The scheduler demand for a thumbnail: always the background group.
#[must_use]
pub fn demand<K>(visible: Visible) -> Demand<K> {
    Demand {
        group: Group::Background,
        deadline: visible.deadline,
        earliest: Duration::ZERO,
        after: Vec::new(),
        distance: visible.distance,
    }
}

/// The scheduler work for a thumbnail made in the given way.
#[must_use]
pub fn work<W, V>(
    data: W,
    source: &Source<V>,
    devices: (Device, Device),
    scale: ScaleCost,
) -> Work<W> {
    Work {
        data,
        device: source.device(devices.0, devices.1),
        service: source.service(),
        cpu: 1,
        bytes: source.bytes(scale),
    }
}

/// Asks for a thumbnail on behalf of one window. Windows that ask for the same
/// key share one job and one resident result.
pub fn request<K, W, V>(
    table: &mut Scheduler<K, W, V>,
    subscriber: Subscriber,
    key: K,
    visible: Visible,
    work: Work<W>,
) -> Subscription<V>
where
    K: Clone + Eq + std::hash::Hash,
    W: Clone,
{
    table.subscribe(subscriber, key, demand(visible), work)
}

#[cfg(test)]
#[path = "thumbnail/tests.rs"]
mod tests;
