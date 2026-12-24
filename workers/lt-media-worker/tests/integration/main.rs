//! Integration tests for `lt-media-worker`.

#![cfg(target_os = "linux")]

mod backends;
mod common;
#[cfg(feature = "ffmpeg")]
mod ffmpeg;
mod stream;
#[cfg(feature = "ffmpeg")]
mod video;
