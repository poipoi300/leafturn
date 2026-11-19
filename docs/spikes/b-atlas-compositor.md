# Spike B · Atlas and compositor

## Question

Can GPUI Kit 0.10.0 (`gpui-pre =0.3.12`) draw a fast, correct, huge-image reader
through its stock sprite atlas, and where it cannot, which rung of the escape ladder
(PLAN §5.2) is needed? This is the plan's highest-ranked risk (PLAN §14 #1). The
decision informs whether still images ship on rung 1, which modes need rungs 2–3,
whether rung 4 (an upstreamable external-frame primitive, 8 engineer-week cap) is
required, and whether the stack decision must reopen.

The first-week CBZ/CBR kill test belongs to spike A and spike C; this spike draws
procedural and JPEG-cost-equivalent tiles, not archive members.

## Setup

| Item | Value |
| --- | --- |
| Leafturn | branch `spike/b-atlas-compositor`; probe and harness binaries built from the commit "Add the spike B real-window suite" |
| Stack | GPUI Kit 0.10.0, `gpui-pre` 0.3.12, `wgpu` 30.0.1 (GPUI's Linux renderer and `lt-fx`), Rust 1.100.0, release profile |
| OS | Arch Linux, kernel 7.3.4-zen2 |
| Window system | headless sway 1.12 (wlroots, `gles2` renderer), two 2560×1440@60 Hz outputs; X11 lane through sway's own Xwayland 24.1.15; Wayland 1.26.0 |
| CPU | AMD Ryzen 9 9950X3D, 16 cores / 32 threads, up to 5.76 GHz |
| GPU A (reference-like) | AMD Radeon 610M iGPU (RDNA2, 2 CUs), Mesa 26.2.7 RADV, `/dev/dri/renderD129`, PCI `0x13c0` |
| GPU B (upper bound) | NVIDIA GeForce RTX 5090, driver 620.70.06, `/dev/dri/renderD128`, PCI `0x2b85` |
| RAM | 92 GiB |
| Storage | not exercised: tiles are procedural; decode cost is injected (below) |
| CPU budget | the GPUI probe runs under `taskset -c 0-3,16-19` (4 cores, 8 threads), approximating PLAN §12's 4-core reference. Single-thread speed is still roughly twice a Ryzen 5 5600G's. |
| Machine load | shared with other agents' builds; 1-, 5- and 15-minute load averages are logged every 5 s next to each run (`loadavg.txt`) |

Each GPU lane runs sway and the probe on the same GPU, so presentation never crosses
devices. The Radeon 610M is weaker than a Ryzen 5 5600G's Vega 7 iGPU, which makes it a
conservative stand-in for the integrated reference GPU.

**Isolation.** Every window ran in a private headless sway started by
`spikes/b-atlas-compositor/scripts/headless-session.sh`. That script uses a private
`XDG_RUNTIME_DIR` (mode 700), unsets all inherited display variables, verifies the
probe's `/proc/<pid>/environ` and that its windows appear in that sway's own tree, and
tears everything down afterwards. Nothing appeared on the user's screens, and no audio
was played.

### Fixtures and workload

- **Huge page:** a 24,000 × 16,000 pyramid (7 levels, 48 × 32 tiles at level 0) of
  `TestCard`'s `Scene` pattern: smooth ramps, a 32 px and a 256 px grid and an XOR texture.
- **16 MP pages:** a 4896 × 3264 pyramid, a common 3:2 camera size.
- **Tiles:** 510 px interiors with a 1 px gutter. Each sprite is exactly 512² BGRA (1 MiB),
  four to a GPUI 1024² atlas page.
- **Decode cost:** JPEG q90 decode of a 512² sprite carrying photo-like grain (148 kB per
  sprite) measures 1.40 ms p50 and 1.55 ms p95 per sprite on one core at load 6
  (`decode-cost-load6.jsonl`), or 2.01 / 2.41 ms at load 25 (`decode-cost-load25.jsonl`).
  The probe adds `--sprite-work-us 1500` of busy CPU to its own ~2 ms procedural
  generation, so each sprite costs about 3.5 ms. That approximates a reference-CPU JPEG
  tile decode, which is assumed to be about 2× slower than this core.
- **Budgets:** the defaults of `PageSettings`: 224 MiB CPU sprite cache, 256 MiB atlas per
  window, an 8 MiB/frame upload cap, four sprite jobs in flight, 0.15 level hysteresis, and
  previews two levels above detail.

## Pass criteria

From PLAN §13 (spike B row) and §12, fixed before the runs:

| # | Criterion | Threshold, statistic |
| --- | --- | --- |
| C1 | 24k × 16k tiled page, first preview | ≤ 1 s from open to every visible tile covered |
| C2 | 24k × 16k, newly exposed tile | p95 ≤ 150 ms from exposure to detail drawn |
| C3 | Interactive pan and zoom on a huge page | p95 CPU frame work ≤ 8 ms (≤ 4 ms stretch); ≥ 99% of present intervals ≤ 2 refresh periods |
| C4 | 16 MP pages | first readable page (≥ 1024 px long edge) p95 ≤ 350 ms; first full viewport ≤ 600 ms |
| C5 | 10-minute tile churn across two 2560×1440 windows | GPU and process memory plateau: no growth over the second half of the run |
| C6 | Seams | an alternating 1 px grid shows no crack or seam at 125%, 150% and non-integer zoom |
| C7 | Nearest-neighbour | exact at fractional zoom |
| C8 | Drag-rotate through rung 2 | interactive at preview resolution (≥ 99% of frames within 2 refresh periods, compose p95 ≤ 33 ms), refined ≤ 250 ms after rest |
| C9 | Rung 3 | an offscreen wgpu pass with readback at 1440p ≤ 4 ms |
| C10 | All four lanes | Wayland, X11, macOS and Windows |

**If it fails** (PLAN §13): ship stock atlas modes for early milestones and spend up to
8 engineer-weeks on rung 4. If that also fails, reopen the stack or scope decision
before any parity UI work. The time box is 3–4 engineer-weeks.

"CPU frame work" is GPUI's `Window::draw` (layout, prepaint and paint) plus its present
(scene submission, including the atlas `write_texture` of new sprites). Both come from
GPUI's own profiler (`FrameTimingCollector`) in the same process.

## What the pinned stack does (read in its source)

These facts set the design and are verified in `gpui-pre` 0.3.12, `gpui-pre-wgpu`,
`gpui-pre-apple` and `gpui-pre-windows`:

- `Window::paint_image` uploads the whole `RenderImage` on the first paint of its id in a
  window. The wgpu atlas copies the bytes twice on the UI thread: `to_vec` in paint, then
  `write_texture` before the frame. Uploads are per window: two windows upload the same
  tile twice.
- **A `RenderImage` keeps its CPU bytes after upload.** `drop_image` needs the `Arc`, so
  every sprite resident in an atlas also costs the same bytes of RSS.
- Atlas pages are at least 1024² on wgpu, Metal and DirectX alike. A 514² sprite (512 +
  2 px gutter) would take a whole page; a 512² sprite packs four per page.
- All three backends sample the atlas with a linear sampler, one mip level and no clamp to
  the sprite rectangle. Magnified edges therefore read the neighbouring allocation unless
  the sprite carries a gutter.
- The wgpu atlas format is `Bgra8Unorm`, not sRGB, so GPU filtering mixes encoded values.
  The CPU reference filters in linear light.
- `paint_image` rounds both the destination (by edge) and, when the paint bounds clip the
  image, the atlas sub-rectangle (to whole texels). Content masks are rounded outward and
  clip in the shader. The page element clips with content masks only.
- Inactive windows are limited to about 30 fps by default (`inactive_frame_interval`), and
  the profiler reports animation intervals only for the active window. The probe disables
  the limit (the atlas worst case) and measures present-to-present intervals itself.

## What was built

- `lt-core`: pyramid geometry with exact 2^k level scales, level selection with
  hysteresis, the frame plan, byte-budgeted LRU residency and the per-frame upload meter.
  The frame plan draws detail tiles, clips resident finer-then-coarser fallbacks to each
  gap, and orders requests previews first, then centre-out, then prefetch.
  `View::snapped_to_tiles` quantises zoom so a tile span is a whole number of device
  pixels (steps ≤ 1/255 of the zoom) and rounds the pan.
- `lt-raster`: BGRA buffers, exact sRGB coding, a linear-light 2× downsample, gutter
  sprites, a procedural test card and the CPU reference compositor (rung 2). The
  compositor takes any affine map, does exact nearest or premultiplied linear-light
  bilinear sampling, splits work into threaded bands and reads straight from the gutter
  sprites.
- `lt-fx`: an offscreen wgpu pass (rung 3) with sRGB textures, a three-buffer readback
  ring and timestamp queries.
- `lt-ui`: `PageElement`, which does stable sprite ids, upload admission under the cap,
  planning with only drawable sprites, content-mask clipping, per-window atlas residency
  and explicit `drop_image`. Also `PageModel` (four sprite jobs on GPUI's background
  executor, one job per tile for every window) and the `probe` scenarios. `lt-app` gains
  the thin `lt-render-probe` binary. Only UI crates may reach GPUI, so the probe cannot
  live in `spikes/`.
- `spikes/b-atlas-compositor`: `memwatch`, `decode-cost`, `rung2`, `rung3` and
  `summarize`, plus `scripts/headless-session.sh` and `scripts/run-suite.sh`.

## Results

Raw data is in [`b-atlas-compositor/`](b-atlas-compositor/): the benchmark and seam
records, `summary.jsonl`, and under `data/` the gzipped per-second probe records and
memwatch samples of every run, plus load averages. The probe records
percentiles within each one-second window. Where a run-level percentile cannot be merged
exactly, the table reports the median and worst seconds, or an exact upper bound.

**Measured** means measured in this setup. **Assumed** marks every number that depends
on an assumption about other hardware.

### Seams and nearest-neighbour (C6, C7)

`crates/lt-ui/tests/seams.rs` draws every case twice through GPUI's real wgpu renderer
and reads both back pixel for pixel: once as tiles, once as one unsplit `RenderImage`
with the same transform. Any difference is therefore an artefact of tiling. The window
scale factor is 2.0 (the headless platform's fixed value); device magnifications cover
the 125%, 150% and non-integer cases. The seam band is the two pixels at each tile edge.

| Variant (both GPUs, both patterns, zooms 0.6, 0.8, 1.0, 1.25, 1.37, 1.5, 2.0) | Seam max | Interior max | Cracks |
| --- | --- | --- | --- |
| **510 + 1 px gutter, snapped view (shipped)** | **2** (RTX 5090), **1** (610M) | 2 | **0** |
| 510 + 1 gutter, unsnapped | 102 at 1.25, 93 at 1.37 | 108 | 0 |
| 512, no gutter, snapped | 60 at 2.0, 59 at 1.37, 46 at 1.25 | 2 | 0 |
| 512, no gutter, unsnapped | 179 | 237 | 0 |

Values are 8-bit codes on a 1 px checkerboard and the smooth scene
(`seams-0x2b85.jsonl`, `seams-0x13c0.jsonl`, 56 configurations each).

- Without the snap, each tile's content shifts by up to half a device pixel wherever a
  tile spans a fractional number of pixels (1.25×, 1.37×). That breaks tile interiors
  too, not just seams.
- Without the gutter, magnified edges blend in whichever sprite sits next to it in the
  atlas.
- Live sway outputs at 125% and 150% (fractional-scale protocol, AMD) showed zero
  background pixels inside the page in their captures.

Nearest-neighbour at 1.37× through the CPU compositor, drawn 1:1, reads back
**bit-identical** (0 of 921,600 pixels differ). The stock atlas cannot do nearest at all,
because its only sampler is linear.

**C6 pass, C7 pass via rung 2 (measured, Linux wgpu).**

### Rung 2: CPU compositor drag-rotate (C8)

Headless benchmark: 24k × 16k page fitted to 2560×1440, turning 1.5° per frame, bilinear
in linear light, 120 frames per row (`rung2.jsonl`).

| Output | Level | 4 threads p50 / p95 / max (ms) | 32 threads p50 / p95 (ms) |
| --- | --- | --- | --- |
| 2560×1440 (refine) | 3 | 49.1 / 55.3 / 58.2 | 12.7 / 14.8 |
| 1280×720 (preview ½) | 4 | 12.2 / 13.7 / 16.0 | 3.1 / 3.6 |
| 854×480 (preview ⅓) | 5 | 5.4 / 6.1 / 6.7 | 1.5 / 1.9 |

In a real window (`rotate-half-amd`, Wayland, AMD, 4 compositor threads, probe pinned to
4 cores):

- About 60 composites per second during the drag; per-second compose p95 was 14.5–18.5 ms
  in drag seconds.
- 0 of 3,398 present intervals exceeded two refresh periods; the worst interval was
  28.8 ms.
- Refine after rest: p50 56.6 ms, max 104.6 ms (11 rests).
- Painting each new 3.5 MiB frame: paint p95 0.07 ms, present p95 0.28 ms (median
  seconds).

At ⅓ scale, refine max was 57.8 ms and compose p95 7.5 ms.

**C8 pass at ½ preview on this CPU (measured).** Assumed for the reference 4-core CPU at
about half the single-thread speed: preview compose ≈ 28 ms, which still lands within two
refresh periods; refine ≈ 110–210 ms, under 250 ms. The ⅓ preview leaves margin.

### Rung 3: offscreen wgpu pass with readback (C9)

Same workload; 120 frames after a warm-up; latency is from submission until the pixels are
in CPU memory (`rung3-*.jsonl`).

| Adapter | Output | GPU pass p95 | Pass + readback p50 / p95 / max | Pipelined interval p95 |
| --- | --- | --- | --- | --- |
| RTX 5090 (Vulkan) | 2560×1440 | 0.01 ms | 0.82 / **0.96** / 1.06 ms | 0.97 ms |
| Radeon 610M (RADV) | 2560×1440 | 0.63 ms | 1.85 / **2.50** / 3.42 ms | 1.61 ms |
| RTX 5090 | 1280×720 | 0.004 ms | 0.25 / 0.33 ms | 0.31 ms |
| Radeon 610M | 1280×720 | 0.15 ms | 0.44 / 0.56 ms | 0.41 ms |

Output agrees with the CPU reference to within 3 codes on more than 99.5% of pixels.
Nearest disagrees only where f32 and f64 split a boundary (`crates/lt-fx/tests`).

**C9 pass on both GPUs (measured).** The readback then re-enters GPUI as a new
`RenderImage`: 14 MiB per 1440p frame, more than the 8 MiB upload cap. A full-resolution
rung-3 frame therefore takes two frames to appear unless that path gets its own allowance.

### Huge and 16 MP pages (C1, C2, C4)

Cold opens repeat for the run's whole duration: each one gets a new model, an empty CPU
cache and an empty atlas, at fit-to-window (`open-*`). Each sprite costs about 3.5 ms: the
test card's ~2 ms plus 1.5 ms of injected work, the measured p95 JPEG q90 decode of a
grainy 512² sprite on this CPU.

| Scenario | Opens | First preview p50 / p95 / max | First full viewport p50 / p95 / max |
| --- | --- | --- | --- |
| 24k × 16k, AMD | 389 | 17 / **49** / 65 ms | 65 / 88 / 132 ms |
| 24k × 16k, NVIDIA | 266 | 17 / 49 / 65 ms | 65 / 65 / 67 ms |
| 16 MP, AMD | 446 | 33 / 34 / 49 ms | 33 / **67** / 118 ms |
| 16 MP, NVIDIA | 302 | 33 / 33 / 37 ms | 33 / 50 / 83 ms |

Newly exposed tiles during the two-window churn (8,347–8,370 tiles per 10-minute run):

- Per-second p95 had a median of 48–49 ms; the 95th percentile of per-second p95s was
  113–117 ms.
- At most 1.4% (AMD Wayland), 0.3% (NVIDIA) and 2.5% (X11) of tiles took longer than
  150 ms. That is an exact upper bound: it counts every tile in any second whose maximum
  exceeded 150 ms.
- In the 1,500 px/s pan at 100%, prefetch kept ahead: 8 of 3,728 frames had any missing
  detail.

- **C1 pass (measured)** for a pyramidal tiled source. **C2 pass (measured).**
- **C4:** the atlas path itself passes, at 67 ms p95 to the full viewport (measured). But
  an ordinary 16 MP JPEG must decode whole before any tile exists. That takes 147 ms p50
  and 160 ms max on this core, at load 25, for a grainy 4896×3264 q90 page
  (`decode-cost-load25.jsonl`), so
  the full viewport arrives around 230 ms here (measured components).
  - Assumed at the reference CPU's ~2× decode time: about 390 ms. That passes "first full
    viewport ≤ 600 ms" but misses "first readable ≤ 350 ms".
  - The preview level here is 612 px, below §12's 1024 px "readable", so the readable view
    arrives with full detail.
  - Decode-time scaling or region decode (spike C), or a preview one level finer, is
    needed. The atlas is not the bottleneck.

### CPU frame work and pacing (C3)

From the three 10-minute two-window churns (`Window::draw` and present from GPUI's
profiler; 1,190 window-seconds each after a 5 s warm-up):

| Lane | Draw p95, median / worst second | Draw max, worst | Present p95, worst second | Seconds with draw + present p95 > 8 ms | Intervals > 2 refresh periods |
| --- | --- | --- | --- | --- | --- |
| Wayland, 610M | 0.11 / 4.50 ms | 15.3 ms | 3.9 ms | 0 | 1 of 73,850 |
| Wayland, RTX 5090 | 0.11 / 3.20 ms | 11.4 ms | 5.3 ms | 0 | 4 of 73,323 |
| X11 (Xwayland), 610M | 0.11 / 4.46 ms | 10.7 ms | 4.0 ms | 1 | 1 of 71,369 |

Each churn uploaded about 24 GiB: roughly 24,600 sprites, at most 8.0 MiB in any frame.
The cap deferred about 11,900 uploads and residency evicted about 24,300 sprites. Each
window's atlas peaked at its 256 MiB budget.

**C3 pass, including the 4 ms stretch in every second's median and in all but a few
worst seconds (measured).**

### Ten-minute churn memory (C5)

memwatch sampled every 5 s: resident amdgpu VRAM plus GTT from DRM fdinfo; NVIDIA
per-process graphics memory from `nvidia-smi`.

| Lane | GPU memory, minute 1 → minutes 2–10 | GPU slope, second half | RSS band after minute 1 | RSS slope, second half |
| --- | --- | --- | --- | --- |
| Wayland, 610M | 846 → **922 MiB flat** | 0 MiB/min | minute means 841–868, peak 884 MiB | +4.3 MiB/min |
| Wayland, RTX 5090 | 804 → **884 MiB flat** | 0 MiB/min | minute means 781–814, peak 866 MiB | +4.9 MiB/min |
| X11, 610M | 809 → **884 MiB flat** | 0 MiB/min | minute means 769–843, peak 859 MiB | +1.7 MiB/min |

To separate drift from a leak, a 30-minute run on the AMD Wayland lane
(`data/churn-30min-wayland-amd`) used the same settings:

- Resident GPU memory stayed at exactly 922 MiB from minute 3 to minute 30.
- RSS stayed between 754 and 849 MiB; its 3-minute means went from 775 MiB (minutes 3–6) to
  809 MiB (minutes 27–30).
- The RSS slope over minutes 10–30 is +0.8 MiB/min, and +1.1 MiB/min over minutes 15–30:
  about 34 MiB in 24 minutes.

GPUI's frame-timing ring buffer, enabled for the probe, grows to its 16 MiB cap over this
time and accounts for at most half of that. The rest is unexplained, plausibly allocator
fragmentation from about 2.4 sprite-sized allocations per frame.

GPU memory plateaus within the first minute and stays flat to the byte. The driver total
(about 0.9 GiB) is larger than the 2 × 256 MiB of sprites the page tracks. The difference
is swapchains, partially filled 1024² atlas pages and driver allocations: the gap PLAN §4.4
said needs measuring separately.

RSS sits at about 0.8–0.87 GiB because atlas-resident sprites are also held in RAM (see
above). That is near §12's 900 MiB process gate, from one 24k × 16k page in two windows
alone.

**C5: GPU memory plateaus (measured).** RSS stays bounded within a 95 MiB band over 30 minutes
but drifts by about 1 MiB/min; that is not yet shown to be a plateau (follow-up below).

### All lanes (C10)

Linux Wayland and Linux X11 (via Xwayland) were measured on two GPUs. macOS and Windows
were not run: no hardware was available here. The design below covers them. CI builds the
probe on both through the existing portable job once this branch is on a pull request.

## Decision

| # | Criterion | Outcome |
| --- | --- | --- |
| C1 | 24k × 16k first preview ≤ 1 s | **Pass** on Linux (p95 49 ms, pyramidal source) |
| C2 | newly exposed tile p95 ≤ 150 ms | **Pass** on Linux (≤ 2.5% of tiles over 150 ms) |
| C3 | CPU frame work p95 ≤ 8 ms; ≥ 99% of intervals within 2 periods | **Pass** on Linux (≥ 99.99%) |
| C4 | 16 MP pages | **Pass** for the atlas path; the reference-machine "readable ≤ 350 ms" depends on decode (spike C) |
| C5 | 10-minute churn plateaus | **Pass** for GPU memory (flat to the byte over 30 min); RSS bounded but drifting about 1 MiB/min, not yet closed |
| C6 | seams at 125%, 150% and non-integer zoom | **Pass**, provided views are snapped and sprites carry a gutter |
| C7 | exact nearest-neighbour | **Pass via rung 2**; impossible on the stock atlas |
| C8 | drag-rotate interactive via rung 2 | **Pass** at ½ preview on this CPU; the ⅓ preview is the reference-CPU fallback |
| C9 | offscreen wgpu pass ≤ 4 ms at 1440p | **Pass** (0.96 ms RTX 5090, 2.50 ms Radeon 610M, p95) |
| C10 | four lanes | **Inconclusive**: Wayland and X11 measured; macOS and Windows not run |

What ships where:

- **Rung 1, the stock atlas, ships** still images, axis-aligned pan and zoom, and spreads,
  under four conditions:
  - 512² sprites (510 px interiors plus a 1 px gutter);
  - exact power-of-two levels with views snapped to the tile grid;
  - content-mask clipping;
  - app-owned per-window residency with explicit `drop_image`, under an 8 MiB per-frame
    upload cap.

  Each condition is measured above; dropping either of the first two produces visible
  seams.
- **Rung 2, the CPU compositor in `lt-raster`, is required** for:
  - free rotation: a ½ or ⅓ preview while dragging, refined at rest;
  - exact nearest at fractional zoom, presented 1:1;
  - final sampling filtered in linear light, which the gamma-space atlas cannot do;
  - export and print.
- **Rung 3 is viable** as the accelerator for effects and 3D, and as an alternative for
  rotation on machines with a GPU. Its pass meets the 4 ms gate with room to spare.
  Sustained full-resolution results still pay a full upload through the atlas each frame.
- **Rung 4 is not required for still images.** Nothing in spike B's scope needed an
  external-frame primitive. It stays reserved for sustained video, 4K and smooth animated
  full-resolution transforms (spike E). Under PLAN §13 none of its 8 weeks is spent now.
- **The stack decision does not reopen.** The stock paths meet the still-image budgets on
  Linux with margin. The open risk moves to macOS and Windows, whose renderers (Metal,
  DirectX 11) are separate code. The snapping and clipping they need is shared in GPUI's
  `window.rs`.
- **GPU budget (PLAN §4.4 asked spike B to decide):**
  - 256 MiB of tracked sprites, shared across windows, as the default; 96 MiB in the
    low-memory profile.
  - The driver adds about 0.35 GiB per two windows on top of the tracked sprites, and
    every resident sprite also costs the same RSS. So 256 MiB per window, as measured
    here, is the upper end.

Phase 1 may build the page element on rung 1 with rung 2 behind it.

## Measurement still owed on macOS and Windows

Run the same probe and scenarios: `lt-render-probe` has no platform code. Use the
reference machines from PLAN §12: an Apple M1 with 16 GiB, and a Windows machine with a
4-core CPU and integrated GPU (Ryzen 5 5600G class).

1. **Seams.** Enable `crates/lt-ui/tests/seams.rs` on macOS: GPUI's headless renderer
   there is Metal (`MetalHeadlessRenderer`), so the same tiled-versus-unsplit comparison
   runs as-is. Windows has no headless renderer in `gpui-pre` 0.3.12. Use a real window
   and capture it with Windows.Graphics.Capture, or upstream a DirectX headless renderer.
2. **Memory.** Replace memwatch's Linux sources: on macOS, `footprint` or
   `proc_pid_rusage` for RSS and `MTLDevice.currentAllocatedSize` logged by the probe; on
   Windows, the `\GPU Process Memory(pid_*)\Dedicated Usage` and `Shared Usage` counters
   and the working set.
3. **Isolation.** On macOS use a dedicated user session or a VM display, never the
   user's desktop. On Windows use a VM or a second desktop.
4. **Backend-specific questions.**
   - The Metal and DirectX atlases also use 1024² pages and linear samplers (verified in
     source), so the gutter and snap carry over. Upload paths (`replaceRegion`,
     `UpdateSubresource`) and atlas texture formats differ and must be timed.
   - On Windows, check DPI changes mid-drag (PLAN §10); they re-snap every tile.
5. **Pass rule.** The same criteria C1–C9. Record hardware, driver and OS build as in the
   setup table.

## Follow-ups

| Item | Owner | Close when |
| --- | --- | --- |
| Run the probe suite on macOS (M1) and Windows (4-core iGPU) | platform owners | C1–C9 measured on both; this report gains two lanes |
| Build the probe on macOS and Windows in CI | this PR | the portable job is green once the branch is on a pull request |
| RSS doubles atlas-resident sprites, because `RenderImage` keeps its bytes | renderer owner | an upstream GPUI API that uploads from a callback or releases CPU bytes, or the budget split recorded in §4.4 |
| The atlas filters in gamma space (`Bgra8Unorm`) | renderer owner | rung-2 refine is the quality path; or upstream an sRGB atlas format option |
| 16 MP "readable ≤ 350 ms" on the reference CPU | spike C | scaled or region JPEG decode measured; or a preview level ≥ 1024 px |
| Full-resolution rung-3 or rung-2 frames exceed the 8 MiB upload cap | renderer owner | a separate allowance for compositor frames measured at 1440p |
| GPUI throttles inactive windows to 30 fps by default | UI owner | decide per window kind; the probe runs with the limit off |
| RSS drifts about 1 MiB/min during churn | renderer owner | a 60-minute churn with GPUI tracing off shows a flat RSS, or the source is found with a heap profiler |
| Rerun on every Kit upgrade (PLAN §13) | release owner | `run-suite.sh` and the seam test pass on the new pin |

Repeat on a Kit upgrade: the seam test, the four churn and open scenarios on both GPUs,
and the source facts listed above (atlas page size, sampler, `paint_image` rounding,
`RenderImage` byte retention).

## Reproduce

```sh
cargo build --release --locked -p lt-app -p spike-b-atlas-compositor
LT_SPIKE_SEAMS_OUT=seams.jsonl cargo nextest run --locked -p lt-ui --test seams   # ZED_DEVICE_ID=0x… picks the GPU
target/release/decode-cost decode-cost.jsonl
target/release/rung2 rung2.jsonl
target/release/rung3 rung3.jsonl 13c0
spikes/b-atlas-compositor/scripts/run-suite.sh target/release runs/spike-b/suite 1500
target/release/summarize runs/spike-b/suite/* > summary.jsonl
```

`run-suite.sh` expects sway, grim, swaymsg, Xwayland and taskset, and two render nodes;
edit `amd` and `nvidia` at its top for other machines. Keep its output directory off a
quota-limited tmpfs.
