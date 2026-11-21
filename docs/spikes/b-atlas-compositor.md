# Spike B · Atlas and compositor

## Question

Can GPUI Kit 0.10.0 (`gpui-pre =0.3.12`) draw a fast, correct, huge-image reader
through its stock sprite atlas? Where it cannot, which rung of the escape ladder
(PLAN §5.2) is needed? This is the plan's highest-ranked risk (PLAN §14 #1). The answer
decides four things:

- whether still images ship on rung 1;
- which modes need rungs 2 and 3;
- whether rung 4, an upstreamable external-frame primitive with an 8 engineer-week cap, is
  required;
- whether the stack decision must reopen.

**First-week CBZ/CBR result:** none from this spike. The template asks spikes A and B for
it, but no archive provider existed on this branch. This spike draws procedural tiles at
a measured JPEG decode cost. The CBZ/CBR-on-Wayland kill test is owed by the first branch
that has both spike A's windowing and spike C's providers (spike C has merged).

## Setup

| Item | Value |
| --- | --- |
| Leafturn | branch `spike/b-atlas-compositor`; probe and harness built at `574d25c`, verification churns at `037c4dd`; both were built before the rebase onto main `19d6e07`, which changed no spike B file |
| Stack | GPUI Kit 0.10.0; `gpui-pre` 0.3.12; `wgpu` 30.0.1 (GPUI's Linux renderer and `lt-fx`); Rust 1.100.0; release profile |
| OS | Arch Linux, kernel 7.3.4-zen2 |
| Window system | headless sway 1.12 (wlroots `gles2` renderer), two outputs at 2560×1440@60 Hz or 3840×2160@60 Hz. X11 lane: sway's own Xwayland 24.1.15. Wayland 1.26.0 |
| CPU | AMD Ryzen 9 9950X3D, 16 cores / 32 threads, up to 5.76 GHz |
| GPU A (reference-like) | AMD Radeon 610M iGPU (RDNA2, 2 CUs), Mesa 26.2.7 RADV, `/dev/dri/renderD129`, PCI `0x13c0` |
| GPU B (upper bound) | NVIDIA GeForce RTX 5090, driver 620.70.06, `/dev/dri/renderD128`, PCI `0x2b85` |
| RAM | 92 GiB |
| Storage | not exercised: tiles are procedural, with an injected decode cost (below) |
| CPU budget | the GPUI probe runs under `taskset -c 0-3,16-19` (4 cores, 8 threads), approximating PLAN §12's 4-core reference. Single-thread speed is still roughly twice a Ryzen 5 5600G's. |
| Machine load | 1-minute load average during the measurement suite: median 2.0, p95 4.2, max 9.2 on 32 threads (`data/loadavg.txt.gz`) |

Each GPU lane runs sway and the probe on the same GPU, so presentation never crosses
devices. The Radeon 610M is weaker than a 5600G's Vega 7 iGPU, which makes it a
conservative stand-in for the integrated reference GPU.

**Isolation.** Every window ran in a private headless sway started by
`spikes/b-atlas-compositor/scripts/headless-session.sh`:

- a private `XDG_RUNTIME_DIR` with mode 700;
- the command starts from an empty environment plus an allow-list (no inherited display,
  session bus or X authority);
- the probe's `/proc/<pid>/environ` and its window's presence in that sway's own tree are
  verified before any capture;
- everything is torn down afterwards.

Nothing appeared on the user's screens, and no audio was played.

### Fixtures and workload

- **Huge page:** a 24,000 × 16,000 pyramid of `TestCard`'s `Scene` pattern (smooth ramps,
  a 32 px and a 256 px grid, an XOR texture). It has 7 levels and 48 × 32 tiles at
  level 0.
- **16 MP pages:** a 4896 × 3264 pyramid, a common 3:2 camera size.
- **Seam page:** a 2263 × 1627 1 px checkerboard, deliberately not a whole number of tiles.
- **Tiles:** 510 px interiors with a 1 px gutter. Every sprite, partial edge tiles
  included, is exactly 512² BGRA (1 MiB), four to a GPUI 1024² atlas page.
- **Decode cost:** JPEG q90 decode of a 512² sprite with photo-like grain (148 kB per
  sprite) measures 1.40 / 1.55 ms p50 / p95 on one core at load 6
  (`decode-cost-load6.jsonl`), or 2.01 / 2.41 ms at load 25 (`decode-cost-load25.jsonl`).
  The probe spins `--sprite-work-us 1500` after generating each sprite procedurally, so the
  costs add. Each sprite measured 6.4–6.9 ms p95 per second in the churns. That is above
  the reference-CPU JPEG decode, assumed at about 3 ms (twice this core), so latency
  results are conservative.
- **Budgets:** the defaults of `PageSettings`: one 224 MiB CPU sprite cache and four sprite
  jobs per page, shared by every window showing it; 256 MiB of atlas per window; an
  8 MiB/frame upload cap; 0.15 level hysteresis; previews two levels above detail; the top
  level always requested first.

## Pass criteria

From PLAN §13 (spike B row) and §12, fixed before the runs:

| # | Criterion | Threshold, statistic |
| --- | --- | --- |
| C1 | 24k × 16k tiled page, first preview | ≤ 1 s from open to every visible tile covered |
| C2 | 24k × 16k, newly exposed tile | p95 ≤ 150 ms from exposure to detail on screen |
| C3 | interactive pan and zoom on a huge page | p95 CPU frame work ≤ 8 ms (≤ 4 ms stretch); ≥ 99% of present intervals ≤ 2 refresh periods |
| C4 | 16 MP pages | first readable page (≥ 1024 px long edge) p95 ≤ 350 ms; first full viewport ≤ 600 ms |
| C5 | 10-minute tile churn across two windows | GPU and process memory plateau: no growth over the second half |
| C6 | seams | an alternating 1 px grid shows no crack or seam at 125%, 150% and non-integer zoom |
| C7 | nearest-neighbour | exact at fractional zoom |
| C8 | drag-rotate via rung 2 | ≥ 99% of present intervals within 2 refresh periods while dragging; compose p95 ≤ 33 ms; refined ≤ 250 ms after rest |
| C9 | rung 3 | an offscreen wgpu pass with readback at 1440p ≤ 4 ms |
| C10 | all four lanes | Wayland, X11, macOS and Windows |

**Deviations, recorded before running:**

- PLAN §13 asks for the churn across two 4K windows, while the spike brief said two
  2560×1440 windows. Both were run.
- PLAN §12's C3 names a 32k² page; the brief named 24k × 16k. Frame work depends on the
  visible tiles, not on the page's total size, because planning enumerates only the
  tiles covering the viewport. So the smaller page does not flatter C3.

**If it fails** (PLAN §13): ship the stock atlas modes for early milestones and spend up
to 8 engineer-weeks on rung 4. If that also fails, reopen the stack or scope decision
before any parity UI work. The time box is 3–4 engineer-weeks.

"CPU frame work" is GPUI's `Window::draw` (layout, prepaint and paint) plus its present
(scene submission, including the atlas `write_texture` of new sprites). Both come from
GPUI's own profiler (`FrameTimingCollector`) in the same process. Tile latencies are
measured to the paint that draws the detail; presentation adds at most one refresh
period (16.7 ms), which the C2 verdict includes.

## What the pinned stack does (read in its source)

Verified in `gpui-pre` 0.3.12, `gpui-pre-wgpu`, `gpui-pre-apple` and `gpui-pre-windows`:

- `Window::paint_image` uploads the whole `RenderImage` the first time a window paints
  its id. The wgpu atlas copies the bytes twice on the UI thread: `to_vec` in paint, then
  `write_texture` before the frame. Uploads are per window, so two windows upload the
  same tile twice.
- **A `RenderImage` keeps its CPU bytes after upload,** and `drop_image` needs the `Arc`.
  Every sprite resident in an atlas therefore also costs its bytes of RSS.
- Atlas pages are at least 1024² on wgpu, Metal and DirectX alike. A 514² sprite (512 +
  2 px gutter) would take a whole page; a 512² sprite packs four to a page.
- All three backends sample the atlas with a linear sampler, a single mip level and no
  clamp to the sprite rectangle. Magnified edges read the neighbouring allocation unless
  the sprite carries a gutter.
- The wgpu atlas format is `Bgra8Unorm`, not sRGB, so GPU filtering mixes encoded values.
  The CPU reference filters in linear light.
- `paint_image` rounds the destination by edge, and rounds the atlas sub-rectangle to
  whole texels whenever the paint bounds differ from the image bounds. Content masks are
  floored and ceiled in f32, which can grow a mask by a pixel at some scales (110% and
  175% measured). An empty content mask uploads a sprite and draws nothing.
- Inactive windows are limited to about 30 fps by default (`inactive_frame_interval`), and
  the profiler reports animation intervals only for the active window. The probe turns
  the limit off (the atlas worst case) and measures present-to-present intervals itself.

## What was built

- `lt-core`: pyramid geometry with exact 2^k level scales and whole-span tile footprints;
  level selection with hysteresis; the frame plan; byte-budgeted LRU residency; and the
  per-frame upload meter.
  - The plan draws detail tiles. Each gap gets resident finer-then-coarser fallbacks,
    clipped to it, and names the gap they stand in for. Requests go top tile, previews,
    centre-out detail, then prefetch.
  - `View::snapped_to_tiles` quantises zoom so a tile span is a whole number of device
    pixels (steps ≤ 1/255 of the zoom) and rounds the pan.
- `lt-raster`: BGRA buffers; exact sRGB coding; a linear-light 2× downsample; whole-span
  gutter sprites; a procedural test card whose injected cost adds to generation.
  - The CPU reference compositor (rung 2): any affine map, exact nearest or premultiplied
    linear-light bilinear, threaded bands, reading straight from the sprites.
- `lt-fx`: an offscreen wgpu pass (rung 3) that filters exactly like the reference. It has
  four premultiplied taps, composites over a premultiplied background, uses a
  three-buffer readback ring with distinct refusals, and records timestamp queries.
- `lt-ui`: `PageElement` and its model.
  - The element: stable sprite ids; upload admission under the cap, with fallback ranges
    admitted whole; planning with only drawable sprites; inset content masks; per-window
    atlas residency with a resident top tile; explicit `drop_image`; opt-in recording.
  - `PageModel`: four sprite jobs on GPUI's background executor, one job per tile for
    every window.
  - The `probe` scenarios. `lt-app` gains the thin `lt-render-probe` binary; only UI
    crates may reach GPUI, so the probe cannot live in `spikes/`.
- `spikes/b-atlas-compositor`: `memwatch`, `decode-cost`, `rung2`, `rung3`, `summarize`
  and `seams-live`, plus `scripts/headless-session.sh` and `scripts/run-suite.sh`.

## Results

Raw data sits beside this report in [`b-atlas-compositor/`](b-atlas-compositor/):

- the benchmark and seam records, and `summary.jsonl` from `summarize`;
- under `data/`, the gzipped per-second probe records (with raw exposure samples),
  memwatch samples and load averages of every run;
- the live seam captures.

Where per-second percentiles cannot be merged, the table gives the median and worst
seconds; exposure-latency percentiles are exact. **Measured** means measured in this
setup; **assumed** marks every number that depends on other hardware.

### Seams and nearest-neighbour (C6, C7)

`crates/lt-ui/tests/seams.rs` draws every case twice through GPUI's real wgpu renderer
and reads both back pixel for pixel.

- **Tiled:** the 2263 × 1627 page through the page element.
- **Unsplit:** the same level texels as one image, padded like the sprites, with the same
  transform and the same clip.

Every difference is therefore an artefact of tiling. Image edges and partial tiles are
included, and zooms 0.4 and 0.3 draw level 1. Level-1 seams rest on the scene pattern:
level pixels point-sample level-0 centres, so the 1 px checkerboard is one flat colour at
level 1 and its level-1 cases check only cracks and the clip. The seam band is the two
pixels at each tile edge. The headless window's scale factor is fixed at 2.0.

| Variant (both GPUs, both patterns, zooms 0.3–2.0) | Seam max | Interior max | Cracks |
| --- | --- | --- | --- |
| **510 + 1 px gutter, snapped view (shipped)** | **2** (RTX 5090), **1** (610M) | **2** | **0** |
| 510 + 1 gutter, unsnapped | 110 at 1.37 | 120 | 0 |
| 512, no gutter, snapped | 72 at 1.5 | 2 | 0 |
| 512, no gutter, unsnapped | 170 | 255 | 0 |

Values are 8-bit codes (`seams-0x2b85.jsonl`, `seams-0x13c0.jsonl`, 72 configurations
each). The test now asserts the shipped row stays within 3 codes everywhere.

- **Without the snap**, each tile's content shifts by up to half a device pixel wherever a
  tile spans a fractional number of pixels.
- **Without the gutter**, magnified edges blend in whichever sprite sits next to it in the
  atlas.
- **Before the whole-span fix** (review R3), partial edge tiles were stretched even in
  snapped views. The test now covers them.

**Live, at real output scales.** The probe's `seams` scenario draws the tiled page in one
window and the unsplit reference in the other, on a headless sway output at 125% or 150%
(the fractional-scale path). `seams-live` then compares the `grim` captures
(`seams-live.jsonl`):

| Output scale, zoom (level) | GPU | Seam max | Interior max | Cracks | Pixels |
| --- | --- | --- | --- | --- | --- |
| 125%, 1.37 (L0) | 610M | 1 | 2 | 0 | 3,686,400 |
| 125%, 1.37 (L0) | RTX 5090 | 2 | 2 | 0 | 3,686,400 |
| 150%, 1.37 (L0) | 610M | 1 | 2 | 0 | 3,684,960 |
| 125%, 0.4 (L1), cracks and clip only | 610M | 0 | 0 | 0 | 589,155 |
| 150%, 0.4 (L1), cracks and clip only | 610M | 0 | 0 | 0 | 589,155 |

The live scenario draws the checkerboard, which is flat at level 1, so the two L1 rows
show only that no tile left a crack and that both windows clip alike. Live level-1 seams
with the scene pattern are a follow-up; the headless test above covers them.

Under X11, sway scales Xwayland clients from 1×, so fractional seams are only a Wayland
question.

**Nearest-neighbour.** At 1.37× through the CPU compositor, drawn 1:1, the readback is
**bit-identical** (0 of 921,600 pixels differ). The stock atlas cannot do nearest at all,
because its only sampler is linear.

**C6 pass, C7 pass via rung 2 (measured, Linux wgpu, both GPUs).**

### Rung 2: CPU compositor drag-rotate (C8)

Headless benchmark: the 24k × 16k page fitted to 2560×1440, turning 1.5° per frame,
bilinear in linear light, 120 frames per configuration (`rung2.jsonl`).

| Output | Level | 4 threads p50 / p95 / max (ms) | 32 threads p50 / p95 (ms) |
| --- | --- | --- | --- |
| 2560×1440 (refine) | 3 | 47.2 / 51.4 / 52.7 | 9.6 / 11.2 |
| 1280×720 (preview ½) | 4 | 11.8 / 13.1 / 13.6 | 2.6 / 2.9 |
| 854×480 (preview ⅓) | 5 | 5.2 / 5.9 / 6.5 | 1.2 / 1.5 |

In a real window (`rotate-half-amd`: Wayland, AMD, 4 compositor threads, probe pinned to
4 cores):

- about 62 composites per second while dragging;
- per-second compose p95 of 15.6 ms median and 17.4 ms worst over 48 drag seconds;
- 0 of 3,420 present intervals over 2 refresh periods (worst 22.1 ms);
- refine after rest: 60.0 ms p50 and 60.7 ms max (11 rests);
- painting each new 3.5 MiB frame: present p95 0.26 ms median, 0.30 ms worst.

At ⅓ scale, compose p95 was 7.3 ms (median second) and refine 60.5 ms max.

**C8 pass at ½ preview (measured).** Assumed for a reference 4-core CPU at about half the
single-thread speed: preview compose ≈ 31–35 ms, which is at the 2-period edge, so the ⅓
preview is the reference fallback; refine ≈ 120 ms, under 250 ms.

### Rung 3: offscreen wgpu pass with readback (C9)

Same workload; 120 frames after a warm-up. Latency runs from submission until the pixels
are in CPU memory (`rung3-*.jsonl`).

| Adapter | Output | GPU pass p95 | Pass + readback p50 / p95 / max | Pipelined interval p95 |
| --- | --- | --- | --- | --- |
| RTX 5090 (Vulkan) | 2560×1440 | 0.01 ms | 0.77 / **0.88** / 0.99 ms | 0.67 ms |
| Radeon 610M (RADV) | 2560×1440 | 1.05 ms | 2.23 / **2.50** / 3.78 ms | 1.84 ms |
| RTX 5090 | 1280×720 | 0.004 ms | 0.24 / 0.27 ms | 0.20 ms |
| Radeon 610M | 1280×720 | 0.27 ms | 0.56 / 0.76 ms | 0.45 ms |

Output matches the CPU reference within 3 codes on more than 99.5% of pixels, for opaque
and translucent sources over a translucent background (`crates/lt-fx/tests`). The only
other differences are where f32 and f64 disagree on an edge pixel.

**C9 pass on both GPUs (measured).** A readback re-enters GPUI as a new `RenderImage`:
14 MiB per 1440p frame, more than the 8 MiB upload cap. A full-resolution rung-3 frame
therefore takes two frames to appear unless that path gets its own allowance.

### Huge and 16 MP pages (C1, C2, C4)

Cold opens repeat for the run's duration: each one gets a new model, an empty CPU cache
and an empty atlas, at fit-to-window (`data/open-*`). The latency columns show p50 / p95 /
max.

| Scenario | Opens | First preview (ms) | First full viewport (ms) |
| --- | --- | --- | --- |
| 24k × 16k, 610M | 399 | 16 / **17** / 21 | 64 / **65** / 68 |
| 24k × 16k, RTX 5090 | 264 | 17 / 17 / 22 | 65 / 65 / 69 |
| 16 MP, 610M | 430 | 16 / 16 / 22 | 48 / **49** / 53 |
| 16 MP, RTX 5090 | 284 | 17 / 17 / 21 | 49 / 49 / 65 |

Newly exposed tiles during the two-window churns, measured exactly from the raw samples,
to paint:

| Churn | Exposed tiles | p50 | p95 | max |
| --- | --- | --- | --- | --- |
| 2560×1440, Wayland, 610M (30 min) | 25,385 | 33 ms | **97 ms** | 169 ms |
| 2560×1440, Wayland, RTX 5090 | 8,345 | 34 ms | **98 ms** | 130 ms |
| 2560×1440, X11, 610M | 8,334 | 35 ms | **101 ms** | 150 ms |
| **3840×2160, Wayland, 610M** | 14,788 | 49 ms | **177 ms** | 273 ms |

In the serpentine pan at 100% and 1,500 px/s, prefetch stayed ahead after the cold open:
the first second had 7 frames missing detail (5 of them with uncovered gaps), and the
remaining 89 s had none.

- **C1 pass (measured)** for a pyramidal tiled source.
- **C2 pass at 2560×1440** (≤ 118 ms including the frame to present). **C2 fails at two
  4K windows:** p95 177 ms to paint.
  - The 4K churn deferred about 25,600 uploads, against about 8,800 at 1440p. The 8 MiB
    cap and the four shared sprite jobs both saturate.
  - PLAN §5.1 already anticipates adapting the cap ("start at 8 MiB and 2 ms, then
    adapt"). That adaptation, and a per-display-size decode allowance, are follow-ups.
- **C4:** the atlas path passes, with the full viewport at 49 ms p95 (measured). But an
  ordinary 16 MP JPEG must decode whole before any tile exists: a grainy 4896×3264 q90
  page takes 147 ms p50 and 160 ms max on this core, at load 25.
  - Here the full viewport arrives around 200 ms (measured components).
  - Assumed for the reference CPU's roughly 2× decode time: about 350 ms. That passes
    "full viewport ≤ 600 ms" and sits at the 350 ms "readable" line.
  - The preview here (the top level, then level 3 at 612 px) is below §12's 1024 px
    "readable", so the readable view arrives with full detail.
  - Decode-time scaling or region decode (spike C), or a preview one level finer, is
    needed for margin. The atlas is not the bottleneck.

### CPU frame work and pacing (C3)

GPUI's profiler, per window-second, after a 5 s warm-up:

| Churn | Window-seconds | Draw p95, median / worst second | Draw max, worst | Present p95, worst | Seconds with draw + present p95 > 8 ms | Intervals > 2 refresh periods |
| --- | --- | --- | --- | --- | --- | --- |
| 2560, Wayland, 610M (30 min) | 3,590 | 0.10 / 3.68 ms | 11.3 ms | 3.1 ms | 0 | 2 of 223,093 |
| 2560, Wayland, RTX 5090 | 1,190 | 0.11 / 1.34 ms | 2.0 ms | 0.8 ms | 0 | 0 of 73,418 |
| 2560, X11, 610M | 1,190 | 0.11 / 7.33 ms | 10.6 ms | 3.9 ms | 1 | 0 of 71,363 |
| 3840, Wayland, 610M | 1,190 | 0.14 / 1.68 ms | 3.0 ms | 0.8 ms | 0 | 0 of 73,983 |

Each 10-minute 1440p churn uploaded about 24 GiB in roughly 24,800 sprites, never more
than 8.0 MiB in a frame. Every window's atlas peaked at its 256 MiB budget.

**Holes.** In the suite runs, background showed through 0.56–0.68% of frames. In those
frames a gap had no drawable stand-in, and the probe records them as uncovered frames.
Pinning the top tile in each window's atlas removed them. Two verification churns on the
final build (`data/verify-churn-*`: 10 minutes each, AMD Wayland, 1440p and 4K) drew
**0 uncovered frames in 74,000 and 74,045**. Exposure p95 (97 ms and 177 ms), pacing (0
late intervals) and GPU memory (flat) matched the suite.

**C3 pass (measured).** Every second's median meets the 4 ms stretch. On the AMD lanes, 6
and 9 seconds out of 3,590 and 1,190 exceeded 4 ms for draw plus present.

### Memory under churn (C5)

memwatch sampled every 5 s: resident amdgpu VRAM plus GTT from DRM fdinfo; NVIDIA
per-process graphics memory from `nvidia-smi`.

| Churn | GPU memory: first minute → rest | GPU slope, second half | RSS: first → last minute (peak) | RSS slope, second half |
| --- | --- | --- | --- | --- |
| 2560, Wayland, 610M, 30 min | 842 → 922 MiB (922–930 after minute 3) | 0 MiB/min | 698 → 807 MiB (824) | +0.8 MiB/min |
| 2560, Wayland, RTX 5090 | 799 → 884 MiB (peak 892) | 0 MiB/min | 707 → 814 MiB (841) | +3.8 MiB/min |
| 2560, X11, 610M | 804 → 888 MiB | 0 MiB/min | 690 → 781 MiB (798) | +2.5 MiB/min |
| 3840, Wayland, 610M | 1,235 → 1,252 MiB (peak 1,315) | 0 MiB/min | 719 → 802 MiB (815) | +1.4 MiB/min |

- **GPU memory plateaus** within the first minutes on every lane and stays within a few
  MiB thereafter.
  - The driver total (0.9 GiB for two 1440p windows, 1.25 GiB at 4K) is far above the
    2 × 256 MiB of sprites the page tracks. The rest is swapchains, partially filled 1024²
    atlas pages and driver allocations: the gap PLAN §4.4 said needs separate
    measurement.
- **RSS stays bounded but drifts.** In the 30-minute run it stayed within 764–824 MiB
  after minute 3, with 3-minute means rising from 787 to 813 MiB. The slope is
  +0.6–0.8 MiB/min from minute 10 on.
  - GPUI's frame-timing ring buffer, enabled for the probe, grows to its 16 MiB cap over
    this time and explains part of it.
  - RSS sits near §12's 900 MiB process gate because atlas-resident sprites are also
    held in RAM.

**C5: GPU memory plateaus, at 1440p and at 4K (measured). RSS is bounded over 30 minutes
but not shown to be flat** (follow-up).

### All lanes (C10)

Linux Wayland and Linux X11 (via Xwayland) were measured on two GPUs. macOS and Windows
were not run: no hardware was available here. The design below covers them.

- **Windows:** `cargo check --locked --target x86_64-pc-windows-msvc --all-targets` passes
  locally for lt-app, lt-ui, lt-fx and the harness.
- **macOS:** the same check stops in GPUI's own `gpui-pre-apple` build script, which needs
  the Apple SDK to stitch its Metal shaders. Only the macOS runner can build it.
- CI's portable job builds and tests both platforms on the pull request.

## Decision

| # | Criterion | Outcome |
| --- | --- | --- |
| C1 | first preview ≤ 1 s | **Pass** on Linux (p95 17 ms, pyramidal source) |
| C2 | newly exposed tile p95 ≤ 150 ms | **Pass** at 2560×1440 (97–101 ms to paint); **fail** at two 4K windows (177 ms) |
| C3 | CPU frame work p95 ≤ 8 ms; ≥ 99% of intervals within 2 periods | **Pass** (≥ 99.999%) |
| C4 | 16 MP pages | **Pass** for the atlas path (49 ms); the reference-CPU "readable ≤ 350 ms" depends on decode (spike C) |
| C5 | churn plateau | **Pass** for GPU memory at 1440p and 4K; RSS bounded, about 1 MiB/min drift not yet closed |
| C6 | seams at 125%, 150% and non-integer zoom | **Pass**, headless and live, provided views are snapped and sprites carry a gutter |
| C7 | exact nearest-neighbour | **Pass via rung 2**; impossible on the stock atlas |
| C8 | drag-rotate via rung 2 | **Pass** at ½ preview on this CPU; ⅓ preview is the reference-CPU fallback |
| C9 | offscreen pass ≤ 4 ms at 1440p | **Pass** (p95 0.88 ms RTX 5090, 2.50 ms Radeon 610M) |
| C10 | four lanes | **Inconclusive:** Wayland and X11 measured; macOS and Windows not run |

**Rung 1, the stock atlas, ships** still images, axis-aligned pan and zoom, and spreads
(two placements in one plan, unmeasured as such). Each condition below is measured
above; dropping either of the first two produces visible seams:

- 512² whole-span sprites (510 px interiors plus a 1 px gutter);
- power-of-two levels, with views snapped to the tile grid;
- inset content masks;
- an always-resident top tile;
- app-owned per-window residency with explicit `drop_image`, under an upload cap.

At two 4K windows the fixed 8 MiB cap and four sprite jobs miss the exposure budget. The
mechanism is sound; the cap needs the adaptation PLAN §5.1 already plans.

**Rung 2, the CPU compositor in `lt-raster`, is required** for:

- free rotation: a ½ or ⅓ preview while dragging, refined at rest;
- exact nearest at fractional zoom, presented 1:1;
- final sampling filtered in linear light, which the gamma-space atlas cannot do;
- export and print.

**Rung 3 is viable** as the accelerator for effects and 3D, and as an alternative for
rotation on machines with a GPU. It agrees with rung 2 within filter precision, including
alpha. Sustained full-resolution results still pay an upload through the atlas each
frame.

**Rung 4 is not required for still images.** Nothing in spike B's scope needed an
external-frame primitive. It stays reserved for sustained video, 4K and smooth animated
full-resolution transforms (spike E). None of its 8 weeks is spent now.

**The stack decision does not reopen.** The stock paths meet the still-image budgets on
Linux at 1440p with margin. The open risks are:

- macOS and Windows, whose renderers (Metal, DirectX 11) are separate code. The snapping
  and clipping they need is in GPUI's shared `window.rs`; their atlas pages and samplers
  match wgpu.
- Upload pacing at 4K.

**GPU budget (PLAN §4.4 asked spike B to decide):**

- default: 256 MiB of tracked sprites, shared across windows;
- low-memory profile: 96 MiB;
- the driver adds 0.36–0.40 GiB for two 2560×1440 windows and about 0.72 GiB for two 4K
  windows on top of the 512 MiB of tracked sprites, and every resident sprite also costs
  its bytes of RSS, so 256 MiB per window, as measured here, is the upper end.

Phase 1 may build the page element on rung 1, with rung 2 behind it.

## Measurement still owed on macOS and Windows

Run the same probe and scenarios: `lt-render-probe` has no platform code. Use PLAN §12's
reference machines: an Apple M1 with 16 GiB, and a Windows machine with a 4-core CPU and
integrated GPU (Ryzen 5 5600G class).

1. **Seams.** Enable `crates/lt-ui/tests/seams.rs` on macOS: GPUI's headless renderer
   there is Metal (`MetalHeadlessRenderer`), so the same tiled-versus-unsplit comparison
   runs as is. Windows has no headless renderer in `gpui-pre` 0.3.12. Run the probe's
   `seams` scenario in a real window and capture it with Windows.Graphics.Capture, or
   upstream a DirectX headless renderer.
2. **Memory.** Replace memwatch's Linux sources:
   - macOS: `footprint` or `proc_pid_rusage` for RSS, and `MTLDevice.currentAllocatedSize`
     logged by the probe;
   - Windows: the `\GPU Process Memory(pid_*)\Dedicated Usage` and `Shared Usage` counters
     and the working set.
3. **Isolation.** macOS: a dedicated user session or a VM display, never the user's
   desktop. Windows: a VM or a second desktop.
4. **Backend-specific questions.**
   - The Metal and DirectX atlases also use 1024² pages and linear samplers (verified in
     source), so the gutter and the snap carry over. Upload paths (`replaceRegion`,
     `UpdateSubresource`) and atlas texture formats differ and must be timed.
   - Windows: test DPI changes mid-drag (PLAN §10), which re-snap every tile.
5. **Pass rule.** The same criteria C1–C9, recording hardware, driver and OS build as in
   the setup table.

## Follow-ups

| Item | Owner | Close when |
| --- | --- | --- |
| Run the probe suite on macOS (M1) and Windows (4-core iGPU) | platform owners | C1–C9 measured on both; this report gains two lanes |
| Exposure p95 at two 4K windows (177 ms) | renderer owner | an adaptive upload cap and decode allowance meet 150 ms at 4K in `churn-4k`. **Steady part met on Linux (#33):** through the reader on a real 24k × 16k TIFF the 8 MiB per-frame allowance was the limit; at 32 MiB, spent from a credit that refills with time and is shared by the windows, the 600 s 4K churn is p95 50 and 46 ms. **Still open:** the cold 4K fit view takes 0.9 s to reach full detail on the Radeon 610M (#103); macOS and Windows in #104. See [atlas-budget](../atlas-budget/README.md) |
| RSS drifts about 1 MiB/min during churn | renderer owner | a 60-minute churn with GPUI tracing off shows a flat RSS, or a heap profile finds the source. **Measured on Linux (#33):** two one-hour churns with tracing off stay within about −50 / +60 MiB of their means after minute 10, with second-half slopes of +0.53 and −0.81 MiB/min, so bounded but not flat in sign; the tracing-buffer explanation was not tested; macOS and Windows in #104 |
| RSS duplicates atlas-resident sprites, because `RenderImage` keeps its bytes | renderer owner | an upstream GPUI API that uploads from a callback or releases CPU bytes, or the budget split recorded in §4.4 |
| The atlas filters in gamma space (`Bgra8Unorm`) | renderer owner | rung-2 refine is the quality path; or upstream an sRGB atlas option |
| 16 MP "readable ≤ 350 ms" on the reference CPU | spike C | scaled or region JPEG decode measured; or a preview level ≥ 1024 px |
| Full-resolution rung-2 or rung-3 frames exceed the 8 MiB upload cap | renderer owner | a separate allowance for compositor frames, measured at 1440p |
| GPUI throttles inactive windows to 30 fps by default | UI owner | decide per window kind; the probe runs with the limit off |
| Live level-1 seams use the checkerboard, which is flat at level 1 | renderer owner | the probe's `seams` scenario takes the scene pattern and `seams-live` reports level 1 at 125% and 150%. **Headless (#33):** `Pattern::Checker2px` is visible at level 1 and `seams.rs` and the reader test cover 125% and 150%; the live capture is still open |
| CBZ/CBR on screen on Wayland in week one (template kill test) | Phase 1 owner | a CBZ and a CBR page drawn through this page element from spike C's providers |
| Rerun on every Kit upgrade (PLAN §13) | release owner | `run-suite.sh`, the seam test and the mask characterisation test pass on the new pin |

Repeat on a Kit upgrade:

- the seam test and `seams-live`;
- the churn and open scenarios on both GPUs;
- the source facts above: atlas page size, sampler, `paint_image` and content-mask
  rounding, `RenderImage` byte retention, and empty-mask uploads.

## Reproduce

```sh
cargo build --release --locked -p lt-app -p spike-b-atlas-compositor
LT_SPIKE_SEAMS_OUT=seams.jsonl cargo nextest run --locked -p lt-ui --test seams   # ZED_DEVICE_ID=0x… picks the GPU
target/release/decode-cost decode-cost.jsonl
target/release/rung2 rung2.jsonl
target/release/rung3 rung3.jsonl 13c0
spikes/b-atlas-compositor/scripts/run-suite.sh target/release runs/spike-b/suite 1500
target/release/summarize runs/spike-b/suite/churn-* runs/spike-b/suite/open-* runs/spike-b/suite/pan-* runs/spike-b/suite/rotate-* > summary.jsonl
target/release/seams-live runs/spike-b/suite/seams-* > seams-live.jsonl
```

`run-suite.sh` expects sway, grim, swaymsg, Xwayland and taskset, and two render nodes;
edit `amd` and `nvidia` at its top for other machines. Keep its output off a
quota-limited tmpfs.
