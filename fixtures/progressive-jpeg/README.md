# Large progressive JPEG

libjpeg-turbo 3.2.1's `cjpeg` encoded `10mp-444.jpg`: 3,859 × 2,594 pixels,
progressive, without chroma subsampling, blue on the left half and orange on
the right. The generator and its output are available under MIT OR Apache-2.0.

Run `uv run --locked python fixtures/progressive-jpeg/generate.py` with
`cjpeg` on the path to regenerate it. Another libjpeg may write other bytes.

`crates/lt-format-host/tests/integration/stills.rs` checks that its preview
decodes: the scaled decoder would hold more than the host's 128 MiB, while
the full decoder fits.
