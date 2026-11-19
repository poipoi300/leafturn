# HEIF fixtures

`gradient-512.heic` is `conformance::fixtures::pixels(512, 512)` (a gradient
with per-pixel noise and a noisy alpha channel) encoded by `heif-enc` from
libheif 1.23.7 with the x265 plugin:

```sh
heif-enc -q 90 -o gradient-512.heic gradient-512.png
```

The encode is lossy (YCbCr 4:2:0), so tests compare decodes to the source
pixels by PSNR and to each other exactly.

Licence: CC0-1.0 (generated test data).
