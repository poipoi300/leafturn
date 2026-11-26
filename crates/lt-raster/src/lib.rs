//! The reference CPU compositor, resampling, effects and ICC colour pipeline.
//! May use lt-core, colour management and CPU image-processing crates.

pub mod compose;
pub mod effect;
pub mod image;
pub mod levels;
pub mod source;
pub mod srgb;
pub mod thumbnail;
pub mod viewport;
