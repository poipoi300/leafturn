//! Process-side hosting for timed media.
//! May use lt-format-api, lt-source and media libraries.
//!
//! A media worker serves the `lt:stream@1` protocol for one stream. The host
//! starts it with the connection on descriptor
//! [`lt_format_api::wire::WORKER_FD`]; [`run`] answers the hello, opens the
//! source the host passes as a descriptor, binds the host's shared memory and
//! then lets a [`Backend`] decode into it.
//!
//! The runtime, not the backend, enforces the protocol rules that make
//! output safe whatever the media library does: a slot is written only while
//! the worker owns it, and a frame or audio chunk of a superseded generation
//! is discarded before it is sent. Backends are the thin layer over a media
//! library; [`synthetic`] is the one without a library.
//!
//! The FFmpeg backend also serves `lt:format` through
//! [`ffmpeg::VideoProvider`], so a video opens as a page showing its poster
//! without starting playback; the `lt-media-format` executable runs it
//! under `lt-codec-worker`'s confinement. [`sniff`] recognises the
//! containers it opens without IO.
//! Linux only, like the other native workers.

#[cfg(target_os = "linux")]
mod backend;
#[cfg(all(target_os = "linux", feature = "ffmpeg"))]
pub mod ffmpeg;
#[cfg(all(target_os = "linux", feature = "gstreamer"))]
pub mod gstreamer;
#[cfg(all(target_os = "linux", feature = "mpv"))]
pub mod mpv;
#[cfg(target_os = "linux")]
mod output;
#[cfg(target_os = "linux")]
mod runtime;
#[cfg(target_os = "linux")]
pub mod sniff;
#[cfg(target_os = "linux")]
pub mod source;
#[cfg(target_os = "linux")]
pub mod synthetic;

#[cfg(target_os = "linux")]
pub use backend::{Backend, FpsCap, HwFallback, HwPolicy, HwStatus, backend_for, backend_for_hw};
#[cfg(target_os = "linux")]
pub use output::{Cancelled, Output};
#[cfg(target_os = "linux")]
pub use runtime::{run, run_with, serve};
