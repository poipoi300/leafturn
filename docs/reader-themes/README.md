# Reader theme verification

The goldens show the same original page from `fixtures/kill-test/sample.cbz`
with keyboard focus on **Light**. The active theme and canvas source have an
underline.

![Light reader theme](light.png)

![Dark reader theme](dark.png)

## Reproduce the captures

With the repository's dev dependencies installed, build `lt-app` and run the
checker from the repository root. It requires sway, grim, xkbcli and an
available GL/Vulkan renderer.

```sh
cargo build --locked -p lt-app
uv run --locked python scripts/check-reader-themes-wayland.py \
  "${CARGO_TARGET_DIR:-target}/debug/lt-app" /tmp/leafturn-theme-captures \
  --goldens docs/reader-themes
```

The checker starts a private headless sway, verifies the reader's process
environment and window ownership, then captures both 1280×800 compositions.
The comparison allows a per-channel delta of 12, with at most 0.3% of pixels
outside that tolerance for font rasterization and resampling.

To measure warm interactions at the PLAN §12 viewport, replace the
`--goldens` argument with `--size 2560x1440 --samples 30`. The checker
times a virtual keyboard event or atomic file replacement through the first
matching canvas pixel returned by grim. Each measurement includes compositor
and capture time. Raw samples and summary statistics go to `timings.json`.

## Recorded results

Linux Wayland, sway 1.12, Radeon 610M integrated graphics, Ryzen 9 9950X3D
restricted to four physical cores and a 16 GiB process-group memory limit.
The app ran from SSD at 2560×1440 and 60 Hz for timings. This is a local
approximation of the PLAN §12 reference profile.

| Interaction | Samples | p95 | Maximum | Budget |
| --- | ---: | ---: | ---: | ---: |
| Built-in switch | 30 | 33.27 ms | 33.41 ms | ≤50 ms |
| Hot reload | 30 | 50.51 ms | 50.72 ms | <100 ms |

Both 1280×800 goldens passed. The light chrome foreground and surface reach
10.58:1, dark reaches 12.14:1 and safe mode reaches 21:1. The resolver checks
the same combinations with each canvas override. The sample CBZ SHA-256 is
`28316de48c7ac03c1e6c927e7a2ab47d082d2dd34d3e5684b93cc3c70c47705b`.
