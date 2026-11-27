//! Optional offscreen GPU acceleration for effects, rotation and 3D.
//! May use lt-core, lt-raster and offscreen wgpu APIs.

pub mod effect;
mod gpu;
pub mod offscreen;

pub use gpu::{FxError, GpuInfo, PassTiming, Ticket};
