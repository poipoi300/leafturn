# Large still fixtures

`tiled_tiff.rs` generates an 8-bit or 16-bit RGB tiled TIFF from
coordinates. The test
source materializes only bytes that a decoder requests, so a 24,000 × 16,000
test requires neither a large checked-in image nor a full in-memory plane.

The generator and its output are available under MIT OR Apache-2.0.

The format-host acceptance test generates a 4896 × 3264 JPEG with a red and
a blue panel and coordinate-derived texture under the same licence.

## JPEG preview measurement

The release format-host test opens the book and provider afresh on each sample.
The OS-cold run evicts that fixture's cache pages with `fadvise --advice dontneed`
and checks zero resident bytes with `fincore`. The app-cold run leaves those file
pages cached. Both stop at provider output, before any GPU upload.

Each fixture was measured 15 times per cache condition on Linux 7.3.4, Ryzen 9
9950X3D, with the corpus on an ext4 NVMe volume. Times are in milliseconds.
Both fixtures produced a 1024 × 683 preview. The color fixture independently
produced a 4896 × 3264 refinement in 66.1 ms on the warm file.

| Fixture | Encoded bytes | OS-cold p50 / p95 | App-cold p50 / p95 |
| --- | ---: | ---: | ---: |
| Textured RGB panels | 3,811,550 | 42.5 / 47.4 | 39.7 / 45.1 |
| Grayscale blocks | 511,241 | 11.5 / 18.3 | 10.8 / 11.3 |

To reproduce on Linux, point `LEAFTURN_JPEG_BENCH_DIR` at a private disk-backed
scratch directory and run:

```sh
cargo test --release --locked -p lt-format-host --no-default-features \
  --test integration stills::large_jpeg_preview_is_readable_before_full_refinement -- --nocapture
```

The TIFF provider uses direct sampled rows for raw 8-bit and 16-bit tiled
RGB and grayscale. For supported compressed tiles, the preview reduces its sample grid
when the chunks would exceed the source-work cap. At intermediate zoom,
expensive tiles keep exact edge and gutter samples and thin the interior
until the required chunks fit the same cap.
