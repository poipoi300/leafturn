# Atlas budget for large still pages (#33)

What this change measures, what it fixes and what it leaves open. Every number is
**measured** in the setup below or marked **not measured**. Raw per-second records
(`probe.jsonl`, `memwatch.jsonl`) of every run quoted here were kept while the
change was reviewed; the commands to repeat them are at the end. The hour and the
matrix ran at `572c6e5`; later commits changed the probe's rest metric, a clock
guard in the pacer and tests, not the paint path.

## What changed

- **One tracked-sprite cap for the whole process** (`lt-core::atlas_budget`).
  256 MiB by default and 96 MiB with `--low-memory`, as spike B decided. Only the
  window that owns a sprite can drop it, so the cap is split, not pooled: each
  window gets an equal part, and the pages of a facing view split their window's
  part. Shares add up to the cap and change only when a window or page appears or
  goes. A holder shrinks to its share the next time it paints, so a window that
  stays idle or hidden keeps its bytes until then.
- **A frame does not draw more tiles than its share holds**, with one exception.
  Eviction cannot touch what the current frame uses, so `level_within_share` steps
  to a coarser level when the visible tiles at the chosen level would take over
  80% of the share. A level given up is drawn again only when the finer one fits in
  60%, so a pan cannot flip it every frame. The exception is a page shown at its
  native size with no detail decode (`pixel_exact`): it has one level to draw. Its
  tiles still count against the share and eviction takes the rest, but a frame can
  pass the share by its own working set.
- **Uploads are paced by time across windows.** The process earns one frame's
  allowance per 16.7 ms, shared by all windows and pages. A paint after a stall
  collects the credit it missed, up to four frames' worth. A paint always gets at
  least its split of one frame's allowance, so uploads cannot starve. **The
  allowance is 32 MiB** (PLAN §5.1 started at 8 MiB and said to adapt): see below.
- **Three counters stay apart.** CPU leases (decoded bytes the scheduler reserves,
  `lt-sched`), tracked atlas sprites (this budget) and driver memory (measured from
  the OS, never capped). A sprite in the atlas still keeps its lease alive, because
  the `RenderImage` keeps its bytes. A page that was released while another view
  covered it leaves the budget and enrols again when it paints.
- **`lt-app --low-memory`** selects the 96 MiB profile; `ReaderOptions::atlas`
  carries the limits.
- **A measurement driver.** The hidden `lt-app --probe SCENARIO[:SECONDS[:trace]]
  --probe-out FILE [--probe-windows N]` scripts the real reader through its own
  commands (`ActualSize`, `PanView`, `ZoomIn/Out`) and writes one JSON line per
  window per second, plus a summary. Tracing is off unless `:trace` is given.
  Probe windows draw at the display rate even when inactive, as the spike B probe
  did. `reader-session.sh` runs it in a private headless sway with spike B's
  isolation checks.

## NeeView 46.3 semantics (source `686a433`)

| Row | Upstream behaviour | Here |
| --- | --- | --- |
| `cfg.Performance.CacheMemorySize` | MB, default 200, clamped to `max(RAM − 2 GB, RAM / 2)`; the bitmap cache | The decoded-bytes lease in `lt-sched` (224 MiB, PLAN §4.4). The atlas is app-owned and has no upstream counterpart. The row's own test, `lt-sched::shared_decode_uses_one_lease…`, still covers the lease; the ledger adds this change's atlas-cap tests beside it because the issue ties the two, and they do not assert the separation themselves |
| `cfg.Performance.MaximumSize` | 4096 × 4096, at least 1024; limits the resize filter, and the loaded source only with `IsLimitSourceSize` (default off) | `--maximum-source-size` (#32). Tiles keep detail up to native size |
| `cfg.Performance.IsLoadingPageVisible` | Default true. **46.3 declares it and lists it in settings but nothing reads it**: the loading content is built whenever a page has no data | `ReaderOptions::show_loading`, the user's off switch |

## Setup

| Item | Value |
| --- | --- |
| Machine | AMD Ryzen 9 9950X3D (16 cores, 32 threads), 92 GiB, Linux 7.3.4-zen2, Arch |
| GPUs | Radeon 610M iGPU (RDNA2, Mesa RADV) for every run unless noted; RTX 5090 where noted |
| Display | private headless sway (wlroots `gles2` renderer), two outputs at 2560×1440 or 3840×2160, scale 1, one fullscreen reader window per output |
| CPU | the reader pinned with `taskset` to 4 cores and their SMT siblings, as spike B did |
| Build | release, `lt-app` at this branch |
| Fixture | a generated 24,000 × 16,000 raw 8-bit RGB tiled TIFF (1.10 GiB, 512² tiles) on tmpfs; an NTFS copy for the OS-cold runs |

**Limits.** Headless sway is a software-composited desktop. It is not the
reference machines (PLAN §12): there is no Metal, no Windows capture, no
integrated-GPU laptop. The Radeon 610M is a conservative stand-in for a Vega 7.
GPUI caps windows that are not active at 30 fps and a headless compositor never
focuses them, so probe windows lift that cap; with it on, steady p95 sits at
42–49 ms. Exposure latency is measured to the paint that draws the detail;
presentation adds one refresh period, and more in the first frames of a cold
open (present max 53 ms in the traced 4K run).

## Results

### The upload allowance was the 4K limit

At two 4K windows the churn deferred hundreds of decoded tiles per second, so the
fixed 8 MiB per frame was binding: PLAN §5.1 said to start there and adapt. The
first pacing change, which shared the 8 MiB across windows by time, cut the
cold-reveal tail of a 4K open by 2.5–3× (measured with GPUI's 30 fps cap on
inactive windows; the final configuration lifts it), but exposure during zoom
steps stayed at 180–230 ms. Raising the allowance to 32 MiB is what moved it.

4K churn, 150 s, two windows (exposed-tile p95 in ms, one value per window):

| Allowance per frame | Steady (after 10 s) | Whole run |
| --- | --- | --- |
| 8 MiB | 182, 234 | 251, 248 |
| **32 MiB** | **57, 57** | **114, 65** |

Two 100 s runs at 32 MiB gave whole-run p95 843 / 68 and 431 / 69 ms: the cold fit
view is 7–11% of the exposures of a short run (below). A 100 s run at 128 MiB gave 52–81 ms
steady, no better than 32 MiB, so 32 MiB is the default. At 8 MiB, 100–150 s churns
with more decode slots, more tile jobs in flight or the RTX 5090 did not move the
steady result. The burst ceiling, read slots and CPU pinning were tried only on
31 s pans, where the 8 MiB allowance was not binding, so those runs say nothing
about it.

### Exposed tiles and first preview (32 MiB, probe windows at display rate)

Two windows each, so two values per row. "Steady" is after the first 10 s.
**First preview** is reader creation to the first paint with every visible tile
covered; **complete** is the first paint with all visible detail drawn. The file
was in the page cache.

| Run | Exposed tiles | Steady p95 (ms) | Whole run p95 (ms) | First preview (ms) | Complete (ms) |
| --- | --- | --- | --- | --- | --- |
| 1440p pan 70 s, 1 window | 578 | 23 | 23 | 150 | 269 |
| 1440p pan 70 s, 2 windows | 578 each | 19, 19 | 19, 19 | 28, 205 | 65, 226 |
| 1440p churn 150 s, 2 windows | 1824, 1829 | 20, 20 | 20, 20 | 26, 205 | 63, 224 |
| 4K pan 70 s, 2 windows | 851 each | 23, 21 | **440**, 70 | 27, 380 | 894, 545 |
| 4K churn 150 s, 2 windows | 1738 each | 57, 57 | 114, 65 | 42, 386 | 913, 549 |
| **4K churn 600 s, 2 windows** | 6015, 6033 | 44, 41 | **50, 46** | 155, 496 | 916, 665 |
| 4K churn 150 s, RTX 5090 | 1742, 1748 | 49, 54 | 50, 54 | 54, 4 | 174, 206 |
| 4K churn 150 s, `--low-memory` | 629 each | 23, 21 | 66, 41 | 27, 205 | 104, 231 |

- **Exposed tile p95 ≤ 150 ms: passes for newly exposed tiles** at 1440p and at two
  4K windows, steady, and whole-run for every run of 150 s or more. **It fails
  when the cold 4K fit view counts**: 96 tiles reach full detail 0.9 s after open
  on the Radeon (0.17 s on the RTX 5090), and the 70 s and 100 s 4K runs, where that
  view is 7–11% of the exposures, give whole-run p95 of 440, 843 and 431 ms for
  the first window (it sets the p95 once it passes 5%; 5.5% of the 150 s run gave
  114 ms). Over 600 s it is 1.6% (p99 440 ms, max 758 ms).
  The issue does not exempt the cold open; #103 tracks it.
- **First preview ≤ 1 s: passes** with the file cached, in all 45 window samples of
  the 30 repeated opens below. It **fails OS-cold**, below.
- The cold 4K viewport takes 0.9 s to reach full detail in the first window and
  0.5–0.6 s in the second. The first preview (27–155 ms; p95 99 ms over 15 repeated opens) is on screen by then, so
  the page is never blank.

### First preview, repeated opens

| Output | File | Runs | Preview p50 / p95 / max (ms) | Complete p50 / p95 / max (ms) |
| --- | --- | --- | --- | --- |
| 1440p, 1 window | page cache | 15 | 33 / 97 / 97 | 69 / 250 / 250 |
| 4K, 2 windows, window 0 | page cache | 15 | 34 / 99 / 99 | 913 / 946 / 946 |
| 4K, 2 windows, window 1 | page cache | 15 | 382 / 435 / 435 | 552 / 598 / 598 |
| 1440p, 1 window | OS-cold | 5 | 9312 / 9880 / 9880 | 17113 / 18850 / 18850 |
| 4K, 2 windows, window 0 | OS-cold | 5 | 8230 / 8839 / 8839 | 12108 / 12879 / 12879 |
| 4K, 2 windows, window 1 | OS-cold | 5 | 8205 / 8813 / 8813 | 12083 / 12848 / 12848 |

**OS-cold fails, at 1440p and at 4K.** The cold file is an NTFS copy (`ntfs3`, the
only filesystem here with room), `posix_fadvise(DONTNEED)` before each open, and
`fincore` showed zero resident bytes every time. An earlier five opens left 666 MiB,
56% of the file, resident afterwards: the preview sampler touches nearly every tile
of a raw tiled TIFF. This was not repeated on a native Linux filesystem, which
could not hold the file, so it is not separated into provider read pattern and
filesystem. Tracked in #105.

### Frame work (GPUI's own draw and present timings, `:trace` runs of 150 s)

| Run | Draw p95 / p99 / max (ms) | Present p95 / p99 / max (ms) |
| --- | --- | --- |
| 1440p churn, 2 windows | 0.33 / 0.52 / 3.4 and 0.38 / 0.59 / 4.2 | 0.32 / 0.59 / 48 and 0.35 / 0.64 / 9.5 |
| 4K churn, 2 windows | 0.32 / 0.54 / 12 and 0.37 / 0.64 / 11 | 0.31 / 0.57 / 53 and 0.33 / 0.58 / 13 |

Draw plus present at p95 is under 1 ms at both sizes, inside the 8 ms gate on this
machine. The maxima come from the first frames of a cold open. The reader draws on
demand, so a present-to-present interval is not the stall measure; its
input-to-paint latency is: p95 15.7 ms and p99 16.7 ms over the hour below (one
refresh period), worst 107 ms.

### Sixty minutes of churn, tracing off

`churn:3600`, two 2560×1440 windows, Radeon 610M, four pinned cores, no GPUI
tracing. The script pans a serpentine at 1500 px/s over the 24k × 16k page, rests
2 s at the end of each leg, and zooms out and back in every 40 s.

| Measure | Result |
| --- | --- |
| Exposed tiles | 28,382 and 28,379 |
| Exposure p50 / p95 / p99 / max (ms) | 16.9 / 19.6 / 20.5 / 148 and 16.9 / 19.5 / 21.3 / 125 |
| Exposure p95 by 10 minutes | 20, 20, 20, 19, 19, 20 |
| Frames with a gap and no stand-in | **0 of 282,212** |
| Sprites evicted | 56,713 |
| Largest upload in a frame | 24 MiB |
| Sum of both windows' tracked sprites | peak 170 MiB, mean 60, against the 256 MiB cap |
| Input-to-paint p50 / p95 / max (ms) | 4.6 / 15.7 / 107 |
| Refinement after rest | not reported: this run's rest metric was wrong and was fixed afterwards; see the next section |
| Paint p95 | 0.12 and 0.10 ms |

**RSS and GPU memory, 5 s samples** (`memwatch`; resident Radeon VRAM plus GTT):

| Minutes | RSS mean / max (MiB) | GPU mean / max (MiB) |
| --- | --- | --- |
| 0–10 | 508 / 534 | 634 / 728 |
| 10–20 | 465 / 507 | 639 / 728 |
| 20–30 | 474 / 492 | 607 / 728 |
| 30–40 | 467 / 480 | 621 / 664 |
| 40–50 | 448 / 459 | 639 / 728 |
| 50–60 | 454 / 471 | 617 / 728 |

First minute 447 MiB, last minute 427 MiB. A least-squares slope over the second
half is **−0.81 MiB/min** here and +0.53 MiB/min in the earlier hour, so the sign
is not stable: RSS is bounded within about −50 / +60 MiB of its mean after the first ten
minutes and shows no steady growth in either run. Spike B measured +0.6–0.8 MiB/min
and blamed part of it on GPUI's frame-timing buffer; both hours here ran with
tracing off, but no run with tracing on was repeated to test that attribution. RSS
minus the tracked sprites (mean 410 MiB) has the same slope as RSS (−0.63 MiB/min),
so none of the movement comes from the atlas. GPU memory oscillates between about 600 and
730 MiB as atlas pages are allocated and freed, and ends where it began. A
previous hour at the 8 MiB build, also with tracing off, gave RSS 372–446 MiB
(10-minute means) and a second-half slope of **+0.53 MiB/min**.

A 600 s run at two 4K windows (tracing off) held RSS at 511 → 563 MiB (peak 579,
slope −0.39 MiB/min over the second half), GPU memory at 1.13–1.21 GiB, a tracked
sum of at most 198 MiB and no frame with a gap.

### Refinement after rest

Time from the last step of a pan to the first paint at or after it that has every
visible tile at detail. The probe was fixed after the hour, so these come from two
later runs of the final paint path (tracing off, two windows each):

| Run | Rests per window | p50 / p95 / max (ms) |
| --- | --- | --- |
| 1440p churn, 900 s | 40 | 2.8 / 16.2 / 29.6 and 0.9 / 16.4 / 33.3 |
| 4K churn, 600 s | 26 | 0.2 / 15.6 / 16.0 and 0.7 / 7.7 / 8.5 |

Both are inside the 250 ms gate on this machine, within about one refresh period.
Exposure p95 in the same runs: 19.6 ms at 1440p and 39.6 and 43.2 ms at 4K.

### The cap

With `--low-memory`, the two-window 4K churn tracked at most **74 MiB** against the
96 MiB cap, and its steady p95 was 23 and 21 ms: the level clamp drew a coarser
level where a window's 48 MiB share did not hold a full 4K view of level 0. The
default profile tracked at most 198 MiB at 4K and 170 MiB at 1440p against 256.
A window that stays idle while a second window opens keeps its old bytes until it
paints, and a native-size page can pass its share by one working set (see the
first section), so the cap is a bound with those two exceptions, not an invariant.

## What still misses

- **The cold 4K fit view** on the Radeon iGPU: 96 tiles, 0.9 s to full detail (#103).
- **The OS-cold first preview** of a raw tiled TIFF: 8–10 s on NTFS (#105).

## Not measured here

- Metal and Windows capture, the reference M1 and 4-core iGPU machine, and the
  reference-machine checks of ≤ 8 ms p95 frame work, ≥ 99% of intervals within two
  refresh periods and ≤ 250 ms refinement. They are tracked in #104.
- OS-cold on a native Linux filesystem or NVMe (#105), and a real SMB share.
- A compressed (LZW, deflate, JPEG) 24k × 16k TIFF.
- ≥ 99% of present intervals within two refresh periods: the reader draws on
  demand, and its input-to-paint latency is reported instead.

## §13 disposition

Still images stay on rung 1 for now. 1440p passes every measured budget. At two 4K
windows the steady stream of newly exposed tiles passes once the upload allowance
is 32 MiB, but **the cold 4K fit view misses**: 0.9 s to full detail on the
Radeon 610M, against 0.17 s on the RTX 5090, with a preview on screen at 27–155 ms.
Because the same view is fast on a discrete GPU, an external-frame primitive
(rung 4) is not indicated by this evidence, but it has not been ruled out for
integrated GPUs either. This change does not claim the 4K criterion: #103 holds the
attribution and the decision, and PLAN §13 asks that it be settled before parity UI
work. The other open items are the OS-cold preview (#105) and the reference
machines (#104).

## Reproduce

```sh
cargo build --release --locked -p lt-app -p spike-b-atlas-compositor   # memwatch
python3 docs/atlas-budget/make-tiff.py 24000 16000 512 /tmp/huge-24k.tif
MEMWATCH=target/release/memwatch docs/atlas-budget/reader-session.sh \
  /dev/dri/renderD129 0x13c0 3840x2160 2 runs/churn-4k -- \
  target/release/lt-app /tmp/huge-24k.tif --probe churn:150 \
  --probe-out runs/churn-4k/probe.jsonl --probe-windows 2
```

`PIN` sets the cpu list. `--low-memory` selects the 96 MiB profile. Add `:trace` to
the scenario for draw and present timings; leave it off for long runs. `SHOT_AT=3`
takes a `grim` capture of each output.
