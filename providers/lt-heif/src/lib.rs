//! HEIF/HEIC (and AVIF, where the system libheif has a decoder) through the
//! system libheif, served as a native worker.
//!
//! libheif and its HEVC plugins carry licence and patent exposure, so they
//! stay out of the application and live in this separately shipped worker
//! (PLAN §11). Linux only in spike D.

#[cfg(target_os = "linux")]
mod provider;

#[cfg(target_os = "linux")]
pub use provider::HeifProvider;
