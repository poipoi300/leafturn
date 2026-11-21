# Atlas budget for large still pages (#33)

What this change measures, what it fixes, and what it leaves open. Every number
is **measured** in the setup below or marked **not measured**.

## What changed

- **One tracked-sprite cap for the whole process** (`lt-core::atlas_budget`).
  256 MiB by default and 96 MiB with `--low-memory`, as spike B decided. Only the
  window that owns a sprite can drop it, so the cap is split, not pooled: each
  window gets an equal part, and the pages of a facing view split their window's
  part. Shares add up to the cap and change only when a window or page appears or
  goes. A holder shrinks to its share the next time it paints.
- **A frame never draws more tiles than its share holds.** Eviction cannot touch
  what the current frame uses, so `level_within_share` steps to a coarser level
  when the visible tiles at the chosen level would take over 80% of the share.
- **Uploads are paced by time across windows.** The process earns one frame's
  allowance (8 MiB) per 16.7 ms, shared by all windows and pages. A paint after a
  stall collects the credit it missed, up to four frames' worth. A paint always
  gets at least its split of one frame's allowance, so uploads cannot starve.
- **Three counters stay apart.** CPU leases (decoded bytes the scheduler reserves,
  `lt-sched`), tracked atlas sprites (this budget) and driver memory (measured from
  the OS, never capped). A sprite in the atlas still keeps its lease alive, because
  the `RenderImage` keeps its bytes.
- **`lt-app --low-memory`** selects the 96 MiB profile; `ReaderOptions::atlas`
  carries the limits.
- **A measurement driver.** The hidden `lt-app --probe SCENARIO[:SECONDS[:trace]]
  --probe-out FILE [--probe-windows N]` scripts the real reader through its own
  commands (`ActualSize`, `PanView`, `ZoomIn/Out`) and writes one JSON line per
  window per second, plus a summary. Tracing is off unless `:trace` is given.
  `reader-session.sh` runs it in a private headless sway, with the isolation
  checks of spike B's script.

## NeeView 46.3 semantics (source `686a433`)

| Row | Upstream behaviour | Here |
| --- | --- | --- |
| `cfg.Performance.CacheMemorySize` | MB, default 200, clamped to `max(RAM − 2 GB, RAM / 2)`; the bitmap cache | The decoded-bytes lease in `lt-sched` (224 MiB, PLAN §4.4). The atlas is app-owned and has no upstream counterpart |
| `cfg.Performance.MaximumSize` | 4096 × 4096, at least 1024; limits the resize filter, and the loaded source only with `IsLimitSourceSize` (default off) | `--maximum-source-size` (#32). Tiles keep detail up to native size |
| `cfg.Performance.IsLoadingPageVisible` | Default true. **46.3 declares and lists it in settings but nothing reads it**: the loading content is built whenever a page has no data | `ReaderOptions::show_loading`, the user's off switch |

## Setup

| Item | Value |
| --- | --- |
| Machine | AMD Ryzen 9 9950X3D (16 cores, 32 threads), 92 GiB, Linux 7.3.4-zen2, Arch |
| GPUs | Radeon 610M iGPU (RDNA2, Mesa RADV) for every run unless noted; RTX 5090 where noted |
| Display | private headless sway (wlroots `gles2` renderer), two outputs at 2560×1440 or 3840×2160, scale 1, one fullscreen reader window per output |
| CPU | the reader pinned with `taskset` to 4 cores and their SMT siblings, as spike B did |
| Build | release, `lt-app` at this branch |
| Fixture | a generated 24,000 × 16,000 raw 8-bit RGB tiled TIFF (1.10 GiB, 512² tiles), on tmpfs |
| Windows | probe windows draw at the display rate when inactive (a headless compositor never focuses them, and GPUI caps inactive windows at 30 fps); the earlier table shows the effect |

**Limits.** Headless sway is a software-composited, two-output desktop. It is not
the reference machines (PLAN §12): there is no Metal, no Windows capture, no
integrated-GPU laptop. The Radeon 610M is a conservative stand-in for a Vega 7.
The fixture is on tmpfs, so the main runs are app-cold and OS-warm; the OS-cold
runs below use an NTFS copy.

## Results

### Before and after pacing (inactive-window cap on)

70 s of pan at 100% after open, exposure latency (reader sees a visible tile
missing → its detail drawn). "Open" is the first 10 s, which contain the cold
fit view and the switch to actual size.

| Run | Open p95 / max (ms) | Complete viewport (ms) | Steady p95 (ms) |
| --- | --- | --- | --- |
| 1440p, 2 windows, per-window 8 MiB (before) | 111 / 150 and 121 / 187 | 238 and 441 | 43 and 43 |
| 1440p, 2 windows, shared pacing (after) | 84 / 110 and 89 / 89 | 173 and 324 | 42 and 42 |
| 4K, 2 windows (before) | 720 / 758 and 602 / 649 | 828 and 941 | 48 and 49 |
| 4K, 2 windows (after) | 286 / 286 and 255 / 300 | 348 and 604 | 45 and 47 |

Pacing cut the 4K cold-reveal tail by 2.5–3×. Steady exposure did not change. These
runs had GPUI's 30 fps cap on inactive windows in force, which is why their steady
p95 is 42–49 ms; the final numbers below lift it for probe windows.

### Final numbers (probe windows at display rate)

Exposure latency to the paint that draws the detail; presentation adds at most
one refresh period. Two windows each, so two values per row.

| Run | Exposed tiles | Steady p95 (ms) | p95 over the whole run (ms) | First preview (ms) | First complete (ms) |
| --- | --- | --- | --- | --- | --- |
| 1440p pan 70 s, 1 window | 578 | 18 | 20 | 25 | 78 |
| 1440p pan 70 s, 2 windows | 578 each | 21, 23 | 25, 27 | 35, 206 | 90, 243 |
| 1440p churn 150 s, 2 windows | 1598 each | 24, 31 | 27, 31 | 145, 285 | 216, 320 |
| 4K pan 70 s, 2 windows | 850, 846 | 20, 20 | **920, 240** | 29, 385 | 1018, 751 |
| 4K churn 150 s, 2 windows | 1880, 1862 | **182, 234** | **251, 248** | 27, 375 | 1012, 722 |
| 4K churn 150 s, RTX 5090 | 1867, 1887 | **225, 193** | **209, 195** | 55, 3 | 167, 448 |
| 4K churn 150 s, `--low-memory` | 3430, 3495 | 76, 74 | 77, 75 | 30, 206 | 110, 248 |

- **First preview ≤ 1 s: passes** in every run, on both outputs (worst 385 ms,
  from reader creation; process start and window creation are not in it).
- **Exposed tile p95 ≤ 150 ms: passes at 1440p** (steady and whole-run, with zoom
  churn). **Fails at two 4K windows** whenever a whole viewport appears at once:
  the cold fit view (96 tiles) and each zoom step to a finer level. Steady
  panning at 4K passes (20 ms).
- **CPU frame work ≤ 8 ms**: p95 0.8 ms at 1440p and 3.2 ms at 4K (traced runs
  below). The reference-machine gate is still open (#104).
- **Refinement ≤ 250 ms after rest**: 171 rests per window in the hour, p95 0 ms,
  worst 17 ms.

### Frame work (GPUI's own draw and present timings, `:trace` runs of 150 s)

| Run | Draw p95 / p99 / max (ms) | Present p95 / p99 / max (ms) |
| --- | --- | --- |
| 1440p churn, 2 windows | 0.39 / 0.54 / 1.7 and 0.33 / 0.48 / 9.8 | 0.37 / 0.55 / 6.6 and 0.29 / 0.48 / 3.7 |
| 4K churn, 2 windows | 1.18 / 4.4 / 26 and 1.16 / 4.0 / 14 | 2.0 / 4.8 / 52 and 1.6 / 4.1 / 16 |

Draw plus present at p95 is 0.8 ms at 1440p and 3.2 ms at 4K, inside the 8 ms
gate, on this machine. The maxima come from the first frames of a cold open. The
reader draws on demand, not every refresh, so a present-to-present interval is not
the stall measure; the reader's input-to-paint latency is: p95 16 ms, p99 18 ms
over the hour below (one refresh period), worst 132 ms.

### First preview, repeated cold opens (15 per row)

Reader creation to the first paint with every visible tile covered, then to the
first paint with all visible detail drawn. The file was in the page cache.

| Output | Window | Preview p50 / p95 / max (ms) | Complete p50 / p95 / max (ms) |
| --- | --- | --- | --- |
| 1440p, 1 window | 0 | 30 / 304 / 304 | 82 / 368 / 368 |
| 4K, 2 windows | 0 | 27 / 338 / 338 | 1026 / 1194 / 1194 |
| 4K, 2 windows | 1 | 379 / 692 / 692 | 727 / 1142 / 1142 |

**OS-cold fails.** With the file on an NTFS volume (`ntfs3`, the only
filesystem here with room), `posix_fadvise(DONTNEED)` and `fincore` showing zero
resident bytes before each open, five opens at 1440p took **8.5–9.2 s** to the
first preview and 15.1–17.6 s to complete detail, and left 666 MiB (56% of the
file) resident: the preview sampler touches nearly every tile of a raw tiled
TIFF. This was not repeated on a native Linux filesystem, which could not hold the
file. Tracked in #105.

### Sixty minutes of churn, tracing off

`churn:3600`, two 2560×1440 windows, Radeon 610M, 4 pinned cores, no GPUI tracing.
The script pans a serpentine at 1500 px/s over the 24k × 16k page, rests 2 s at the
end of each leg, and zooms out and back in every 40 s.

| Measure | Result |
| --- | --- |
| Exposed tiles | 28,081 and 28,067 |
| Exposure p50 / p95 / p99 / max (ms) | 16.95 / 20.6 / 34.2 / 67 and 16.9 / 19.9 / 23.2 / 67 |
| Exposure p95 by 10 minutes | 20, 20, 21, 20, 20, 20 |
| Frames with a gap and no stand-in | **0 of 280,410** |
| Sprites evicted | 56,100 |
| Largest upload in a frame | 16 MiB (the credit ceiling split across two windows) |
| Sum of both windows' tracked sprites | peak 170 MiB, mean 59, against the 256 MiB cap |
| Input-to-paint p50 / p95 / max (ms) | 4.9 / 16.0 / 132 |
| Refinement after rest | 171 rests per window; p95 0 ms, max 7 and 17 ms |
| Paint p95 | 0.11 and 0.13 ms |

**RSS and GPU memory, 5 s samples** (`memwatch`; resident Radeon VRAM plus GTT):

| Minutes | RSS mean / max (MiB) | GPU mean / max (MiB) |
| --- | --- | --- |
| 0–10 | 446 / 474 | 611 / 648 |
| 10–20 | 403 / 448 | 624 / 712 |
| 20–30 | 381 / 397 | 559 / 712 |
| 30–40 | 372 / 392 | 605 / 648 |
| 40–50 | 393 / 414 | 622 / 712 |
| 50–60 | 380 / 405 | 588 / 712 |

First minute 399 MiB, last minute 382 MiB. A least-squares slope over the second
half is +0.53 MiB/min, but the 10-minute means fall and rise by tens of MiB and
the last ten minutes slope −0.63 MiB/min, so this is a plateau with noise, not a
drift. Spike B measured +0.6–0.8 MiB/min with GPUI's frame-timing buffer on, a
buffer that grows to a 16 MiB cap; with tracing off the series is flat. RSS minus
the tracked sprites (mean 337 MiB) shows the same slope, so none of the swing
comes from the atlas. GPU memory oscillates between about 560 and 710 MiB as atlas
pages are allocated and freed, and ends where it began.

## The stock path at 4K: what misses and what was ruled out

The stock atlas passes every budget at 1440p. At two 4K windows a whole viewport
of detail arrives at about **100–150 tiles per second per window**, so the cold
fit view (96 tiles) and each level change take 0.3–1.0 s and the exposed-tile p95
over a churn is 180–250 ms.

Each of these was changed alone, on the 4K churn (with the inactive-window cap
on, against a 185–320 ms baseline), and **did not move the number**. Each change
was reverted:

| Change | Result |
| --- | --- |
| All 32 hardware threads instead of 8 | same open and churn tail |
| Four local read slots instead of two | same |
| Twelve decode slots with all threads | same |
| Sixteen tile jobs in flight per page instead of four | same |
| Burst credit of 8 frames instead of 4 | same |
| RTX 5090 instead of Radeon 610M | same (195–225 ms) |

So the ceiling is **not** CPU, decode concurrency, read slots, in-flight jobs,
the upload burst or the GPU. After the first second of a cold open, draw and
present stay under 12 ms in the traced burst seconds, and the page's own paint is
under 4 ms. What remains is the path
between a tile request and its reply, which this change did not attribute. It is
tracked as its own issue.

### Measured fallback (PLAN §13)

- **The stock atlas still ships still images (rung 1).** The fault is not in the
  atlas, the sampler or the upload path, and an external-frame primitive (rung 4)
  would not move a ceiling that the same on two unrelated GPUs.
- **The budget-aware level clamp is the measured mitigation.** With
  `--low-memory` (96 MiB, so a 4K window is held to a coarser level at 100%) the
  4K churn p95 is 75 ms with at most 74 MiB tracked. The cost is a coarser level
  while zoomed in: not a free default.
- **Before parity UI work**, #103 should attribute the tile-path ceiling. This
  change does not claim the 4K criterion.

## Not measured here

- Metal and Windows capture, the reference M1 and 4-core iGPU machine, and the
  reference-machine checks of ≤ 8 ms p95 frame work, ≥ 99% of intervals within two
  refresh periods and ≤ 250 ms refinement. They are tracked in #104.
- A compressed (LZW, deflate, JPEG) 24k × 16k TIFF.
- OS-cold on a native Linux filesystem or NVMe (#105), and a real SMB share.
- ≥ 99% of present intervals within two refresh periods: the reader draws on
  demand, and its input-to-paint latency is reported instead.

## Reproduce

```sh
cargo build --release --locked -p lt-app -p spike-b-atlas-compositor   # memwatch
python3 docs/atlas-budget/make-tiff.py 24000 16000 512 /tmp/huge-24k.tif
MEMWATCH=target/release/memwatch docs/atlas-budget/reader-session.sh \
  /dev/dri/renderD129 0x13c0 3840x2160 2 runs/churn-4k -- \
  target/release/lt-app /tmp/huge-24k.tif --probe churn:150 \
  --probe-out runs/churn-4k/probe.jsonl --probe-windows 2
```

`PIN` sets the cpu list. `--low-memory` selects the 96 MiB profile. Add `:trace`
to the scenario for draw and present timings; leave it off for long runs.
