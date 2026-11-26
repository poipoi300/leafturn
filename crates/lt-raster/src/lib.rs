//! The reference CPU compositor, resampling, effects and ICC colour pipeline.
//! May use lt-core, colour management and CPU image-processing crates.

pub mod color;
pub mod compose;
pub mod image;
pub mod levels;
pub mod source;
pub mod srgb;
pub mod thumbnail;
pub mod viewport;
