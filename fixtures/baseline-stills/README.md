# Baseline still pages

The red and blue panels, animation frames, and archive are original work
dedicated to the public domain under [CC0 1.0](https://creativecommons.org/publicdomain/zero/1.0/).
The generator uses the repository's MIT OR Apache-2.0 licence.

Run `uv run --locked python fixtures/baseline-stills/generate.py` to regenerate
the stored CBZ. Its 16 × 8 pages have a red left half and a blue right half.
The JPEG and TIFF request a clockwise quarter turn. The GIF and PNG specify
pixels twice as wide as tall (PNG density is rounded to pixels per metre).
The animated GIF and WebP have a green second frame. The archive also includes
a PNG with a custom extension and a truncated PNG followed by a readable page.

## Observed memory

On Linux x86-64 with Rust 1.100.0 and the debug test profile, Valgrind 3.25.1
DHAT observed 572,917 bytes of live heap at the high-water mark while the
baseline acceptance test opened this archive with default and custom settings.
That figure includes the registry, archive reader and Rust test harness.
Each native 16 × 8 RGBA page occupies 512 output bytes.

To reproduce, run `cargo test --locked -p lt-format-host --no-default-features
--test integration --no-run`, then run the printed test executable under
`valgrind --tool=dhat` with `--exact
stills::baseline_stills_open_with_bounded_correct_orientation_and_aspect`. DHAT
reports the peak under `At t-gmax`.
