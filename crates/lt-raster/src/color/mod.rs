//! ICC and CICP colour management and SDR sRGB presentation pipeline.
//!
//! Converts tagged sources (sRGB, Display P3, Adobe RGB, grayscale, and CMYK)
//! through premultiplied linear sRGB light ([`LinearRgbaImage`]) for resampling
//! and effects, then encodes once to the presentation surface contract
//! ([`PresentationSurface::CompositorManagedSrgb`]) to prevent double
//! conversion on compositor-managed surfaces.

mod diagnostics;
mod pipeline;

pub use diagnostics::{
    ColorDiagnostics, ColorWarning, ConflictResolution, PresentationSurface, SourceTagKind,
    alpha_mode_label, cicp_label, cicp_matrix_name, cicp_primaries_name, cicp_transfer_name,
    color_model_label,
};
pub use pipeline::{CONVERSION_CHUNK_BYTES, ColorMetadata, ColorPipeline, LinearRgbaImage};
pub(crate) use pipeline::{Turn, passthrough_rgba8};
