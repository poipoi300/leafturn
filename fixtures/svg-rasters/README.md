# Embedded raster JPEGs

libjpeg-turbo 3.2.1's `cjpeg` encoded `wide-progressive.jpg` (16,384 × 1,
luma sampled 2 × 4) and `tall-progressive.jpg` (1 × 16,384, luma sampled
4 × 2), and libjpeg-turbo through Pillow 13.0.0 encoded `tall-cmyk.jpg`
(1 × 16,384 CMYK), all progressive and of one flat colour. The generator and
its output are available under MIT OR Apache-2.0.

Run `uv run --locked python fixtures/svg-rasters/generate.py` with `cjpeg` on
the path to regenerate them. Another libjpeg may write other bytes.

`providers/lt-image/tests/svg_raster_memory.rs` checks that rendering an SVG
declares what zune-jpeg holds decoding them, as it pads a one-pixel edge to
the tallest or widest block row and keeps every component's coefficients.
