# Large still fixtures

`tiled_tiff.rs` generates an 8-bit RGB tiled TIFF from coordinates. The test
source materializes only bytes that a decoder requests, so a 24,000 × 16,000
test requires neither a large checked-in image nor a full in-memory plane.

The generator and its output are available under MIT OR Apache-2.0.
