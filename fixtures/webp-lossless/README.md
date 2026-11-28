# Lossless WebP stills

libwebp 1.6.0, through Pillow 13.0.0, encoded these lossless WebPs from
deterministic patterns. The generator and its output are available under
MIT OR Apache-2.0.

Run `uv run --locked python fixtures/webp-lossless/generate.py` to regenerate
them. Another libwebp may choose other tools and write other bytes.

`providers/lt-image/tests/webp_lossless_memory.rs` checks that the still
provider declares exactly what image-webp's lossless decoder allocates for
each lossless file, and `providers/lt-image/tests/webp_lossy_memory.rs`
that the still and animated providers cover what decoding
`lossy-alpha.webp`, a 512 × 384 lossy image with lossless alpha, holds.
Between them the lossless files use:

| File | Size | Transforms | Colour cache | Groups |
| --- | --- | --- | --- | --- |
| `texture.webp` | 96 × 64 | predictor, colour | none | 3 |
| `texture-fast.webp` | 96 × 64 | subtract green, predictor | none | 1 |
| `alpha.webp` | 64 × 48, alpha ramp | predictor, colour | 9 bits | 1 |
| `four-colours.webp` | 50 × 30 | colour indexing, 4 pixels a byte | none | 1 |
| `many-colours.webp` | 40 × 40 | colour indexing, 200 colours | none | 1 |
| `mosaic.webp` | 256 × 256 | subtract green, predictor, colour | 5 bits | 9 |

Between them, their prefix codes include one- and two-symbol simple codes
and code lengths with each of the three repeat codes, and four of them have
transform images with backward references.
