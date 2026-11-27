//! The `lt:stream@1` draft: timed media over a native-worker socket (PLAN §6.5).
//!
//! A media worker is one process per stream. The host starts it like any other
//! worker (the connection on [`crate::wire::WORKER_FD`]), then speaks
//! [`StreamHost`] and [`StreamWorker`] messages in the same length-delimited
//! frames as `lt:format`, with descriptors attached as `SCM_RIGHTS`:
//!
//! 1. `Hello` / `HelloAck` agree the protocol version and backend.
//! 2. `Open` carries the source descriptor and its byte range, and is answered
//!    with the media's tracks and duration.
//! 3. `Bind` carries two host-created memfds: the [`FrameArena`] (BGRA8 slots)
//!    and the [`PcmRing`] (interleaved `s16le`). The worker answers `Bound`.
//! 4. `Play`, `Pause`, `Seek`, `SetRate`, `SelectTrack` and `Release` flow from
//!    the host; `FrameReady`, `Flushed`, `Subtitle`, `Ended` and `Failed` flow
//!    back, and audio travels through the ring without a message.
//!
//! Revision 4 adds three optional exchanges before `Bind`: `Confine` (directly
//! after the hello) asks the worker to confine itself and is answered with
//! what is in force; `Describe` (after `Open`) returns the [`MediaDetails`] of
//! a video page: orientation, square-pixel size, colour, HDR metadata and
//! subtitle forms; `Colour` agrees what the BGRA pixels mean. Bitmap subtitles
//! arrive as [`BitmapCue`]s, and `SetRate` spans 0.25× to 4×.
//!
//! Revision 5 adds the scene backend and its `Tick` / `FrameReady` exchange,
//! plus open-time buffer grants and bounds. Both the native frame header and
//! stream hello require the current revision. Existing message tags retain
//! their values, and timed-media workers continue to use their existing messages.
//!
//! The host owns the clock, the memory and every decision to show or drop a
//! frame. Slots change owner only by message: the worker owns a slot until it
//! sends `FrameReady`, and the host owns it until it sends `Release`. Every
//! frame and audio record carries the generation of the `Seek` or
//! `SelectTrack` that produced it, so output from before a newer seek is
//! recognised and discarded on the host whatever the worker does.
//!
//! This draft has no WIT form: PLAN §6.5 defines `lt:stream@1` as a socket
//! protocol, and shared memory plus unsolicited events do not map onto WIT
//! resources. A Wasm media provider would need its own design.

#[cfg(unix)]
mod arena;
mod layout;
mod message;
pub mod pattern;
#[cfg(unix)]
mod pcm;
mod video;

pub use crate::scene::{SceneBounds, SceneTick};
#[cfg(unix)]
pub use arena::FrameArena;
pub use layout::{FrameLayout, MAX_ARENA_BYTES, SLOTS};
pub use message::{
    AudioFormat, BackendKind, BoundInfo, ClockMaster, FrameMeta, MediaInfo, SeekMode, StreamCaps,
    StreamHost, StreamStats, StreamWorker, TrackInfo, TrackKind,
};
#[cfg(unix)]
pub use pcm::{PcmChunk, PcmReader, PcmRing, PcmWriter, RingCorrupt, RingFull};
pub use video::{
    BitmapCue, BitmapRect, ColourInfo, ColourOutput, ColourTarget, DynamicRange, HdrMetadata,
    MATRIX_IDENTITY, MAX_BITMAP_CUE_BYTES, MAX_RATE_MILLI, MIN_RATE_MILLI, MediaDetails,
    Orientation, PRIMARIES_BT709, PRIMARIES_BT2020, SubtitleDetails, SubtitleForm, TRANSFER_HLG,
    TRANSFER_PQ, TRANSFER_SRGB, ToneMap, UNSPECIFIED, VideoDetails,
};

/// Stream message and shared-memory revision, negotiated at hello.
pub const STREAM_PROTOCOL: u16 = 5;
