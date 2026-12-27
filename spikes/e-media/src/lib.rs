//! Phase 0 spike E: the media path. Measurement scenarios for the three
//! media backends behind `lt:stream@1`; the report is `docs/spikes/e-media.md`.
//!
//! Media measurement is Linux-only, like the media worker. Real windows are
//! measured by `lt-media-probe` in `lt-app`; this crate measures what needs
//! no window (the decode and host path, seeks, stale frames, A/V sync,
//! container matrix). Statistics and summary tools build on every platform.

#[cfg(target_os = "linux")]
pub mod avsync;
#[cfg(target_os = "linux")]
pub mod cli;
#[cfg(target_os = "linux")]
pub mod headless;
#[cfg(target_os = "linux")]
pub mod isolation;
#[cfg(target_os = "linux")]
pub mod matrix;
#[cfg(target_os = "linux")]
pub mod procstat;
#[cfg(target_os = "linux")]
pub mod seek;
pub mod stats;
pub mod summarize;
