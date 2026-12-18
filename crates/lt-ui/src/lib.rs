//! Reader views, page elements, panels, bars, palette and editors.
//! May use GPUI Kit and headless Leafturn model and service crates.

pub mod dock;
pub mod export;
pub mod i18n;
pub mod import_wizard;
#[cfg(target_os = "linux")]
pub mod media_probe;
pub mod pacing;
pub mod page;
pub mod probe;
pub mod reader;
#[cfg(target_os = "linux")]
pub mod video;
pub mod window;
