# Atlas budget for large still pages (#33, #103)

What these changes measure, what they fix and what they leave open. Every number is
**measured** in the setup below or marked **not measured**. Raw per-second records
(`probe.jsonl`, `memwatch.jsonl`) of every run quoted here were kept while the
changes were reviewed; the commands to repeat them are at the end. The hour and the
matrix of #33 ran at `572c6e5`; later commits changed the probe's rest metric, a clock
guard in the pacer and tests, not the paint path. #103 then changed the paint path
(stand-ins, below) and re-measured the 4K cold open and its neighbours beside the
unchanged build: those tables say *before* and *after*, and the older tables keep the
#33 numbers as they were.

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
- **Stand-ins are painted only where they show** (#103, `TileDraw::raster_bounds`).
  A fallback standing in for a missing tile used to be painted over its whole sprite
  and trimmed by a content mask, which GPUI applies in the fragment shader, so each
  one cost the GPU its full bounds. See *The cold 4K reveal*.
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
| `cfg.Performance.IsLoadingPageVisible` | Default true. **46.3 declares it and lists it in settings but nothing reads it**: the loading content is built whenever a page has no data | `ReaderOptions::show_loading`, the user's off switch (#91). Off, the placeholder never appears. It is the `Performance` table of `settings.toml`, in the settings window, and `--hide-page-loading` turns it off for a session |
| `cfg.Notice.NowLoadingShowMessageStyle` | `None`, `Normal`, `NormalIconOnly`, `Tiny`, `TinyIconOnly`, default `Normal`. `NowLoadingView` fades its overlay in **after a 0.5 s delay** (`BeginTime`, then a 0.5 s fade) and out over 0.25 s. `None` skips it. The overlay is not tied to the page: it covers whatever is loading | `ReaderOptions::loading_style`, with the same five looks and the same 0.5 s delay and 0.5 s fade-in. Leafturn adds the rule that the placeholder is for a page with nothing to draw (below) |

### The loading placeholder (#91)

"Loading page" must never flash on an ordinary turn. The reader shows it only
while it has **nothing to draw at any level**: no retained frame from the
previous page, no preview and no tile. The loader publishes a frame only once
its previews are decoded, and the previous frame stays up until then, so that is
the reader holding no visible page: a book still opening, or an error with
nothing under it. A turn from a page that is up never shows the placeholder,
however slow the next page is. Even with nothing to draw, it waits out a grace
period first.

The grace period is `GRACE` in `crates/lt-ui/src/reader/placeholder.rs`, **500
ms**. NeeView 46.3 defines no other delay: `NowLoadingView` animates the
overlay's opacity with `BeginTime = 0.5 s`. It sits well above PLAN §12's
warm-turn budget (p95 ≤ 50 ms, p99 ≤ 85 ms), so a turn inside the budget, and a
cold one that is only a little over it, finishes before the placeholder could
come up. It is also short enough that a page that really is stuck gets its
stand-in within half a second.

One timer serves the wait. It is created when a reader with nothing to draw
starts waiting, restarted by a turn (the new page gets its own grace period
unless the placeholder is already up) and dropped by pixels, an error, the
setting going off and closing the window, so an idle reader holds none. The
placeholder hides the moment pixels arrive, with no fade-out.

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
42–49 ms. Exposure latency is measured to the paint that draws the detail. In
the traced 4K run, the longest GPUI present call took 53 ms. Display
presentation timing was outside this measurement.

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

### Exposed tiles and first preview (32 MiB, probe windows at display rate; before #103)

These are the #33 numbers, before the stand-in change. Two windows each, so two values per row. "Steady" is after the first 10 s.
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

- **Exposed tile p95 ≤ 150 ms** passed for newly exposed tiles at 1440p and at two
  4K windows, steady, and whole-run for every run of 150 s or more. It failed
  when the cold 4K fit view counted: 96 tiles reached full detail 0.9 s after open
  on the Radeon (0.17 s on the RTX 5090), and the 70 s and 100 s 4K runs, where that
  view is 7–11% of the exposures, gave whole-run p95 of 440, 843 and 431 ms for
  the first window. #103 fixed that; its numbers follow in
  [The cold 4K reveal](#the-cold-4k-reveal-103).
- **First preview ≤ 1 s: passes** with the file cached, in all 45 window samples of
  the 30 repeated opens below. It **fails OS-cold**, below.
- The first preview (27–155 ms; p95 99 ms over 15 repeated opens) is on screen
  while the detail arrives, so the page is never blank.

### First preview, repeated opens

The page-cache rows are the #33 numbers, before #103; its repeats are in the next
section. #103 did not touch OS-cold and did not repeat it.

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
of a raw tiled TIFF. #33 did not repeat this on a native Linux filesystem, which
could not hold the file then. The next section separates the provider's read pattern
from the filesystem.

### OS-cold first preview on a native filesystem (#105)

**The change.** A scaled preview of an uncompressed tiled TIFF reads one span per
sampled row of each tile column it crosses, and a cold span costs one storage round
trip whatever its length. The preview now halves its size until it needs at most
8,192 spans (`MAX_PREVIEW_READS` in `providers/lt-image/src/tiled_tiff.rs`).
Compressed tiles keep their decode-work bound. On the fixture, 1024 × 683 crosses 47
tile columns on 683 rows (32,101 spans) and 512 × 341 takes 16,027, so the preview is
256 × 171 (8,037 spans). The same change refuses a planar tiled TIFF whose bottom tile
row is partial, because `tiff` 0.11 panics reading it.

**Setup.** The machine above, ext4 on the NVMe root (`/dev/nvme0n1p3`,
`read_ahead_kb` 128), the fixture from `make-tiff.py` on that filesystem. Before each
open, `posix_fadvise(DONTNEED)` and `fincore` showed 0 resident bytes. Each build was
opened five times, alternating `dec028d` (before) and this change (after). Other
builds shared the machine (load average 1–8), and alternating gave both sides the
same noise. With five opens, p95 is the maximum, and every before/after pair below has
non-overlapping ranges (Mann–Whitney p = 0.008).

The provider alone, from a scratch program: `ImageProvider::reader()` on a counting
source, one `Scaled(1024)` decode, one thread.

| Measure | Before | After |
| --- | --- | --- |
| Preview | 1024 × 683 | 256 × 171 |
| `read_at` calls | 32,104 | 8,040 |
| Bytes returned | 44.9 MiB | 9.6 MiB |
| 4 KiB pages touched | 44,231 (172.8 MiB) | 10,461 (40.9 MiB) |
| Resident afterwards (`fincore`) | 172.9 MiB | 40.9 MiB |
| Open + preview p50 / p95 (ms) | 3123 / 3432 | 788 / 805 |

A cold read costs about 0.1 ms here whatever its size, so the read count sets the
time. The reader, `lt-app` in private headless sway on the Radeon 610M, with the
`open:10` probe:

| Output | Build | Preview p50 / p95 (ms) | Complete p50 / p95 (ms) | Resident after 10 s |
| --- | --- | --- | --- | --- |
| 1440p, 1 window | before | 1048 / 1173 | 1129 / 1255 | 1096 MiB |
| 1440p, 1 window | after | 801 / 817 | 9237 / 9940 | 426 MiB |
| 4K, 2 windows, window 0 | before | 1065 / 1083 | 1194 / 1229 | 1107 MiB |
| 4K, 2 windows, window 0 | after | 870 / 882 | 3033 / 3486 | 1107 MiB |
| 4K, 2 windows, window 1 | before | 1037 / 1054 | 1181 / 1200 | (same opens) |
| 4K, 2 windows, window 1 | after | 796 / 811 | 3015 / 3467 | (same opens) |

- **First preview ≤ 1 s OS-cold passes on this NVMe**, in all 15 window samples
  after the change (maximum 882 ms). Before, 10 of 15 missed.
- **Detail completes later.** In the reader, the old preview did not read the file as
  the counts above suggest. An `LD_PRELOAD` shim on `pread64` counted 138,698 reads
  returning 195 MB, none over 64 KiB. Per-thread IO accounting showed the decoding
  thread pulling all 1.1 GiB from storage in about 0.6 s, about 2 GB/s, and `fincore`
  showed the file resident by the time the preview painted. Its 683 sampled rows land
  about 36 KiB apart, inside the 128 KiB readahead window, and the kernel streamed
  the file, so every detail sprite later read from the page cache. The same reads
  replayed from a fresh descriptor (the scratch program, or Python `pread`) did not
  stream, so the reader state that triggers it was not isolated.
- The bounded preview's rows land about 140 KiB apart and do not stream. The 24
  level-3 sprites of the 1440p fit view then each read cold, about 2.7 sprites/s.
  At 4K the level-2 sprites sample densely enough to stream again: the whole file is
  resident by the end, and detail completes in 2.6–3.5 s.
- On this NVMe, then, the change buys a first preview about 250 ms sooner, but
  coarser (256 px). At 1440p it also leaves 670 MiB less of the file in the page
  cache. It costs slower detail. Cold detail reads (`decode_samples` on raw tiles)
  are bound by read count the same way, and this change does not bound them.
- **Not measured with this change:** the NTFS copy of #33, SATA or spinning disks,
  an SMB share, and the macOS and Windows reference runs, which remain owed (#105).

### The cold 4K reveal (#103)

#### What bound it

**The GPU frame, because of how much it was asked to shade.** Not the upload, the driver
copy, the compositor or the decode. Radeon 610M, two 4K windows, the `open` probe, the file
in the page cache, `lt-app` at `f84e6b0` with temporary instrumentation (the method, the
raw per-frame table and the programs are in [profiling.md](profiling.md)).

At fit, the 24k × 16k page is 96 tiles of level 2 (12 × 8, 96 MiB). For each missing tile
the plan draws the nearest resident coarser sprite as a stand-in, here the one top tile,
masked to the missing tile's rectangle. GPUI does not clip geometry with a content mask: its
shaders discard in the fragment stage (`gpui-pre-wgpu` 0.3.12 `shaders.wgsl`, where the
vertex stage computes `clip_distances` for the fragment stage to test, because Naga lacks
`clip_distance`), so the GPU rasterises each stand-in's **whole** bounds. The top tile scaled over
the fit view covers 17.8 Mpx; 96 of them are **1,713 Mpx** in the first frame. The reader can
present only as fast as the GPU finishes frames, and each frame replaced just the four
stand-ins whose tiles had arrived.

| Candidate | Measured | Verdict |
| --- | --- | --- |
| Tile selection, decode | 96 sprites of level 2; 1.6–3.1 ms each in the worker; two read slots. The trace shows finished tiles waiting 49 ms for the UI thread | not binding |
| Atlas upload bytes, driver copy | A program with no window and no compositor writes the 96 sprites into 24 fresh 1024² textures like GPUI's atlas: 17–19 ms in frames of 1 or 4 sprites and 43–44 ms in one frame on the 610M, 7–10 ms and 11 ms on the RTX 5090. One 3328 × 2176 texture: 4.4–4.9 ms | at most 6% of the 0.8 s |
| Frame cadence | One frame per batch of four tiles, 25 frames. Each is held up in `get_current_texture` for about as long as the GPU takes to finish the one before | a consequence: the cost is per frame |
| Compositor | The main thread is in `ioctl(DRM_IOCTL_SYNCOBJ_TIMELINE_WAIT)` on the render node. With one window and a wait on the reader's **own** submission the frame takes 56 ms, and the GPU reads 99–100% busy at 2200 MHz (it sits at 600 MHz only when idle, so not a clock ramp) | not binding: our own GPU work |
| GPU shading | Each frame's total sprite bounds against that frame's GPU time: **r = 0.9998** over 25 frames, **5.0 ms + 0.030 ms per Mpx** (33 Gpx/s). First frame 1,713 Mpx, 56 ms; last frame 6.7 Mpx, 5 ms | **the bound** |

The same frames take 0.2–1.3 ms of GPU time on the RTX 5090, so the discrete GPU never
noticed: that is the 0.17 s of #103. It also explains the other evidence in the issue. A
128 MiB upload allowance and a lifted 30 fps cap both help because they present fewer,
larger frames; more decode slots, cores and jobs in flight help nothing because decode was
never waiting. #33's traced runs saw draw and present under 1 ms at p95 because those time
the CPU side of the call: the GPU's time is spent in the next frame's `get_current_texture`.

#### The change

`TileDraw::raster_bounds` (`lt-core::frame`) gives the part of a stand-in's interior worth
rasterising: the part that shows, one pixel more, with each edge moved out to a texel
boundary of the sprite. `PageElement` paints a fallback into that rectangle instead of the
whole interior, with the sprite's own bounds as the image bounds, so GPUI still maps whole
texels, and keeps the mask for the exact clip. Detail tiles are unchanged. `FrameReport`
gained `raster_pixels`, the pixels a paint asks the GPU to rasterise, and the probe reports
its per-second maximum as `max_raster_mpx`; the largest frame of a cold 4K open went from
1,713 Mpx to 8.2 Mpx (the 4K viewport is 8.3 Mpx).

What it costs: GPUI snaps the rectangle to whole device pixels, so a stand-in's content can
move by up to half a pixel (the rounding of the interior's own edges already moves it as
much). Each edge is therefore the texel boundary within 32 px of the visible part that lies
nearest a whole pixel. To see it, the same fit view was captured on a 4K output with the
detail withheld, so only stand-ins show, before and after (`grim`, 8,294,400 pixels): the
largest difference is 8 of 255, the mean 0.9, 3.5% of pixels differ by more than 2 and
0.9% by more than 4. Without the search for a pixel-aligned edge, 12.5% differed by more
than 2. A stand-in is a blurred copy that detail replaces within about 100 ms, and the
tiles it stands beside are untouched, so seams between detail tiles are as before.

#### Results

Radeon 610M, two 4K windows, file in the page cache, probe windows at display rate. Each
pair of rows ran in the same session, the unchanged and the changed build alternating
(opens) or one after the other.

**Fifteen cold opens, alternating** (ms):

| Window | Build | First preview p50 / p95 / max | Complete p50 / p95 / max | Exposed-tile p95 per open, median / worst |
| --- | --- | --- | --- | --- |
| 0 | before | 25 / 32 / 32 | 919 / 930 / 939 | 890 / 913 |
| 0 | **after** | 25 / 30 / 30 | **136 / 146 / 151** | **103 / 116** |
| 1 | before | 226 / 227 / 227 | 666 / 704 / 708 | 218 / 257 |
| 1 | **after** | 203 / 205 / 209 | **241 / 266 / 315** | **34 / 99** |

**Exposed-tile latency over whole runs** (ms; two windows, so two values per row). The cold
fit view is included, and all runs had **zero frames with a gap and no stand-in**:

| Run | Exposed tiles | Build | p50 / p95 / p99 / max |
| --- | --- | --- | --- |
| 4K pan 70 s | 851 each | before | 16.5 / **869** / 893 / 893 and 16.2 / 49.5 / 241 / 275 |
| | | **after** | 16.2 / **62.2** / 100 / 109 and 16.6 / 29.4 / 35.0 / 51 |
| 4K churn 150 s | 1742 each | before | 16.3 / 58.6 / 870 / 894 and 16.6 / 49.8 / 104 / 235 |
| | | **after** | 16.3 / 49.4 / 87.5 / 105 and 16.7 / 40.5 / 55.8 / 56 |
| 4K churn 600 s | 6020, 6023 | **after** | 16.7 / 52.3 / 85.6 / 123 and 17.1 / 56.7 / 80.1 / 129 |
| 4K churn 150 s, `--low-memory` | 629 each | **after** | 16.6 / 36.1 / 62.9 / 71 and 16.3 / 35.7 / 57.3 / 69 |

- **The §12 gate, newly exposed tile p95 ≤ 150 ms with the cold fit view counted, now
  passes on the Radeon 610M**: 62 and 29 ms over the 70 s 4K pan, where #33 measured
  440 and 70 ms, and 103 ms for the first window's cold open itself (worst of 15: 116).
  Over 600 s the p99 is 86 and 80 ms and the worst exposure 129 ms, where #33 had p99 440
  and max 758 for the first window.
- **Caps and gaps.** The 600 s run tracked at most 99 MiB per window (two windows, under the
  256 MiB cap); `--low-memory` tracked 46 MiB per window against its 48 MiB share. RSS rose
  from 308 MiB at start to a 505–538 MiB band, peak 550 MiB; GPU memory (resident VRAM
  and GTT) stayed between 837 and 964 MiB. The second half's slope is +6.6 MiB/min
  over 5 minutes, inside the ±60 MiB band of #33's runs. Input-to-paint p95 14.4 and 14.9 ms,
  refinement after rest p95 13.3 and 6.8 ms, paint p95 0.20 and 0.16 ms.
- **Per frame**, the GPU's own time for the cold fit view fell from 56 ms to 4.3–6.9 ms
  (the same instrumented single-window open, `LT_WG_SYNC`, ten frames), and the window
  completes in 163 ms with every frame waited for, against 825 ms.
- **1440p shows no clear change.** Churn 150 s, three runs each, whole-run p95 per window: before
  18.4, 17.2; 17.3, 17.8; 17.8, 19.0 ms; after 22.3, 22.6; 20.7, 21.8; 19.1, 17.4 ms.
  The medians are equal (16.2–16.6 ms) and the after runs have a slightly longer upper
  tail (p99 28–44 ms against 18–35 ms), which is far inside the gate and was not chased.
- **The RTX 5090** is unchanged within the run-to-run spread. Churn 150 s, whole-run p95
  per window: 56.3 and 39.9 ms before; 63.6 and 55.0, then 45.8 and 38.9 ms after (#33's
  table above had 50 and 54 ms).

#### What still misses

- **The second window's first 200 ms.** Window 1 paints its first frame about 200 ms
  after window 0 on the Radeon (203–209 ms in the table; 226 ms before) and gets its detail
  200 ms in on the RTX 5090 (first paint at 3 ms, complete at 205 ms, in both builds). On the Radeon the
  main thread sits in `ep_poll` and the GPU is idle for most of the wait, so it is not GPU work of ours.
  It is not attributed. The exposed-tile latency of window 1 is measured from its
  first paint, so it is 34 ms, but the window's first complete view is
  240 ms after it opens.
- **Detail draws are not trimmed.** A tile partly outside the viewport still rasterises
  whole. At 4K and 100%, a frame is at most 14 Mpx of rasterised bounds (`max_raster_mpx`
  14.0 in the 600 s run) against 8.3 Mpx visible, about 0.4 ms of 610M time at 30 Gpx/s.
- **GPUI would remove the need.** Clip distances in its shaders would make the mask free.
  This repository carries no GPUI patch; an upstream change is not filed from here.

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

- **The OS-cold first preview** of a raw tiled TIFF: 8–10 s on NTFS before #105.
  #105 bounds the preview's reads (0.8–0.9 s on NVMe), but cold detail still takes
  3–10 s, and NTFS, macOS and Windows were not re-measured.

## Not measured here

- Metal and Windows capture, the reference M1 and 4-core iGPU machine, and the
  reference-machine checks of ≤ 8 ms p95 frame work, ≥ 99% of intervals within two
  refresh periods and ≤ 250 ms refinement. They are tracked in #104.
- A real SMB share, and OS-cold on NTFS, macOS or Windows after #105.
- A compressed (LZW, deflate, JPEG) 24k × 16k TIFF.
- ≥ 99% of present intervals within two refresh periods: the reader draws on
  demand, and its input-to-paint latency is reported instead.

## §13 disposition

**Recommendation: still images stay on rung 1. Do not start rung 4 (the external-frame
primitive) for stills, and do not reopen the GPUI decision on account of the cold 4K view.**

- The miss was the reader's own draw pattern meeting GPUI's fragment-stage clip, not a
  limit of the stock atlas path. A change confined to `lt-core::frame` and `PageElement`
  took the cold 4K fit view on the Radeon 610M from 919 to 136 ms (first window, p50 of
  15 opens), the 70 s 4K pan's whole-run exposed-tile p95 from 869 to 62 ms, and the
  600 s churn's p99 from 440 to 86 ms. Detail draws, and with them the seam grid, are
  untouched; stand-ins can move by half a pixel at most. The caps held and no run had a
  frame with a gap and no stand-in.
- The §12 row *24k × 16k tiled TIFF: newly exposed tile p95 ≤ 150 ms* now passes at
  1440p and at two 4K windows with the cold fit view counted, on this machine's Linux
  Wayland lane. Rung 4 costs up to eight engineer-weeks and a patch carried per backend;
  nothing measured here asks for it.
- The slowest GPU measured, the 610M (two compute units), pays 0.03 ms per Mpx rasterised.
  The change cuts the rasterised area of the worst frame about 200×, to 8 Mpx, which costs
  0.25 ms there. A reference iGPU would need to be about 60× slower per Mpx for that to fill
  a 16.7 ms frame, and the reference Vega 7 and M1 are faster than the 610M, not slower.

What this does not settle, and the coordinator should hold open:

- **The reference machines (#104):** Metal and Windows capture, the 4-core iGPU laptop,
  and the CPU-frame, interval and refinement gates. Whether GPUI's Metal and DirectX paths
  pay the same fragment-stage clip was not measured; the change costs nothing where they
  do not.
- **The OS-cold preview (#105)**, which this change does not touch.
- **The second window's 200 ms** (above), which is neither GPU work nor part of the
  exposed-tile gate.

If a reference machine misses with this change in, the cheaper steps come before rung 4:
trim partly visible detail tiles the same way, merge the stand-ins of neighbouring gaps
into one draw, and ask GPUI for clip distances. Two checks keep this change honest:
`TileDraw::raster_bounds`' tests and the page-level test that a cold view's frames
rasterise about the window's own area, and `max_raster_mpx` in every probe record.

## Reproduce

```sh
cargo build --release --locked -p lt-app -p spike-b-atlas-compositor   # memwatch
python3 docs/atlas-budget/make-tiff.py 24000 16000 512 /tmp/huge-24k.tif
MEMWATCH=target/release/memwatch docs/atlas-budget/reader-session.sh \
  /dev/dri/renderD129 0x13c0 3840x2160 2 runs/churn-4k -- \
  target/release/lt-app /tmp/huge-24k.tif --probe churn:150 \
  --probe-out runs/churn-4k/probe.jsonl --probe-windows 2
```

The cold-open comparison of #103 repeats `--probe open:3` fifteen times per build and
reads `first_complete_ms` and `exposure_ms` from the summary lines, with the unchanged
build (`git worktree add` at `f84e6b0`) and the changed one alternating. Its attribution
needs the instrumentation of [profiling.md](profiling.md).

The OS-cold runs of #105 generate the fixture on the filesystem under test, never on
tmpfs, which `posix_fadvise` cannot evict. Before each open they run
`posix_fadvise(fd, 0, 0, POSIX_FADV_DONTNEED)` on the file, check that
`fincore -b -n -o RES` prints 0, run `--probe open:10`, and read `fincore` again
afterwards. The two builds alternate.

`PIN` sets the cpu list. `--low-memory` selects the 96 MiB profile. Add `:trace` to
the scenario for draw and present timings; leave it off for long runs. `SHOT_AT=3`
takes a `grim` capture of each output.

## #156: RAM duplication, filtering, live level-1 seams and inactive windows

Spike B left four renderer questions. Each is answered below from the GPUI source,
with code and a measurement. The source is `gpui-pre` 0.3.12, `gpui-pre-wgpu`
0.3.12 and `wgpu` 30.0.1, the versions in `Cargo.lock`; paths are relative to each
crate. The live runs used this branch at `dec028d` plus the change. They ran on
the Radeon 610M (Wayland) or as noted, in a private headless sway started by
`spikes/b-atlas-compositor/scripts/headless-session.sh`. The churn and rotate runs
had a private `XDG_RUNTIME_DIR` from the script and a private `HOME` from the
caller. The script now makes the `HOME` too, inside its runtime directory, and
checks it, and the seam runs below used that. Every run wrote its verified
environment to `environ.txt`. The 1-minute load average during the churns was 27 median and 52
max on 32 threads, because other builds were running.

### 1. Atlas sprites keep their CPU bytes, and GPUI cannot release them

**What GPUI does.**

- **The image holds its bytes, privately and immutably.** `RenderImage` keeps its
  pixels in a private `data: SmallVec<[Frame; 1]>` (`src/assets.rs:43-49`). Apart
  from the constructor `new`, every method takes `&self` (`as_bytes`, `size`,
  `delay`, `frame_count`; lines 59-107). Nothing can take, clear or swap the frames, and images travel as
  `Arc<RenderImage>`.
- **An upload borrows those bytes, and a later upload borrows them again.**
  `Window::paint_image` passes `data.as_bytes(frame_index)` to
  `sprite_atlas.get_or_insert_with` (`src/window.rs:5327-5337`). The build closure
  runs whenever the window's atlas lacks the key (`AtlasState::get_or_insert_with`,
  `src/platform.rs:1855-1874`).
- **Dropping an image only removes atlas keys.** `drop_image` leaves the caller's
  `Arc` and its bytes alone (`src/window.rs:5425-5436`).
- **The atlas trait has no other way in.** `PlatformAtlas` offers only
  `get_or_insert_with(key, build)` and `remove` (`src/platform.rs:1799-1804`):
  nothing hands the atlas owned bytes, and nothing reports that an upload finished.
- **The bytes are GPUI's only way to upload again:**
  - each window has its own atlas (`src/window.rs:1707`), so a second window
    uploads the same image from the same bytes;
  - `WgpuAtlas::handle_device_lost` and `clear` drop every texture and tile and
    "lazily recreate textures as needed on subsequent frames"
    (`gpui-pre-wgpu src/wgpu_atlas.rs:94-111`). The renderer calls `clear` after
    more than five consecutive GPU errors (`src/wgpu_renderer.rs:1176-1186`). Each
    re-upload then runs the build closure, which reads the `RenderImage` again.
- **The wgpu atlas makes one more copy.** `upload_texture` copies the bytes into a
  `PendingUpload` (`swizzle_upload_data`, `wgpu_atlas.rs:257-266`, `382-393`). The
  copy lives until the next `before_frame` flushes it with `write_texture`
  (lines 74-77 and 268-299).

So releasing the bytes after upload is not possible through GPUI 0.3.12. Freeing
them by other means would break uploads to other windows and recovery after a lost
device. That is a design constraint, not an oversight.

**What Leafturn does instead: count the bytes.**

- **`PageModel::retained_bytes`** counts a page's sprites while anything holds them:
  its CPU cache or any window's atlas. Each sprite carries a guard that adds its bytes
  when it is decoded and removes them when the last clone drops. The difference from
  `cached_bytes` is the duplicate held only for the atlas. A scheduled tile is
  lt-sched's own image, so two reader windows' models of one page each count it,
  and a tile only lt-sched still caches counts in neither; the probe's unscheduled
  pages have neither case. The spike probe reports it
  as `retained_mib` beside `cache_mib` and `atlas_mib`.
- **`AtlasLimits::sprite_ram_ceiling(cpu_cache_bytes)`** bounds the sprite bytes in
  RAM. It is the cache, plus the tracked atlas cap (every tracked sprite also holds its
  bytes), plus one four-frame burst of upload credit staged in `PendingUpload`. For
  the default profile and the spike's 224 MiB cache that is 224 + 256 + 128 MiB. The
  staging term assumes each paint is presented: GPUI skips the flush while the
  surface is lost or occluded. Compositor frames, which the budget does not pace, are
  staged on top.
- **In the reader, the duplicate is inside lt-sched's decoded pool.**
  - **An atlas sprite pins its decode.** A tile's sprite is the lt-sched lease's own
    `RenderImage`, so an atlas that holds a sprite holds its lease.
  - **Pinned results cannot be evicted.** lt-sched evicts only results nobody leases
    (`make_room`, `crates/lt-sched/src/still.rs:1360-1371`).
  - **Leased tiles count against `Limits::decoded`.** Every non-background result counts
    in the decoded residency, which with in-flight output must fit `Limits::decoded`
    (`shortage`): 224 MiB by default and 96 MiB with `--low-memory`. The
    low-memory pool can use bytes freed by decode scratch to hold the visible
    tiles of a full-resolution spread. Thumbnails have their own
    `Limits::background` pool of 32 or 12 MiB.
    `Limits::bytes` (416 or 156 MiB) is input, scratch and decoded together.
  - **The atlas cap covers uploaded tiles.** Its 256 or 96 MiB limit leaves
    source pyramids and fallback previews to the decoded pool.
  - **What keeps it inside.** A scheduled page prunes its window's atlas, and its model's
    sprites, on every paint to what the frame drew, the tiles it still wants over the
    visible area, and the top tile (`PageElement::paint`, `page.rs:1101-1122` and
    `1172-1174`). A reader window's atlas therefore holds one view's working set. The
    level clamp keeps that view's detail within 80% of its share (`level_within_share`),
    which is 205 and 77 MiB across the whole cap, under `decoded`. Stand-ins and top
    tiles come on top, and a page at native size may pass its share by one working set
    (see *What changed*).
- **The test** `page::scheduled_tests::atlas_sprites_keep_their_cpu_bytes_after_the_cache_lets_them_go`
  shows the duplicate and the bound:
  - a page with a two-sprite cache pans away;
  - its window's atlas keeps sprites the cache let go, and every one of them still
    counts in `retained_bytes`;
  - the total never passes `cached + atlas`;
  - `AtlasState::release` brings it back to the cache's bytes.

**Measured.** `lt-render-probe` churn: two 2560×1440 windows, the 24k × 16k page,
`--sprite-work-us 1500`, 300 s each, pinned to 4 cores. The only difference between
the runs is the spike probe's per-window atlas budget. Means are over the second half;
RSS comes from `memwatch` at 5 s:

| Atlas per window | Atlas held, both windows | CPU cache | Retained sprites | Atlas-only duplicate | RSS | RSS − retained |
| --- | --- | --- | --- | --- | --- | --- |
| 256 MiB | 474 MiB | 209 MiB | 499 MiB | 290 MiB | 927 MiB (max 947) | 430 ± 21 MiB |
| 64 MiB | 116 MiB | 206 MiB | 220 MiB | 14 MiB | 622 MiB (max 637) | 400 ± 16 MiB |

- **RSS follows the retained sprites.** Cutting the atlas budget removed 279 MiB of
  retained sprites, and RSS fell by 305 MiB, so 91% of the change in RSS is the
  sprites the atlas keeps in RAM.
- **The rest of the process is steady.** RSS minus retained stays within about
  ±20 MiB within a run, and 30 MiB apart between runs.
- **What the gap is.** The 30 MiB is attributed to the staged upload copies (both runs
  uploaded at most 8 MiB per frame per window) and allocator slack. That attribution
  is not measured.
- **What this means for the 900 MiB process gate.** At 256 MiB per window, the spike
  probe's unpooled budget, the duplicate puts RSS over the gate. The probe's pages are
  unscheduled, so their atlases keep sprites that left the view up to that budget. The
  reader's scheduled pages prune them on every paint, so what their atlases hold is the
  current view, which is lt-sched's leased residents inside `Limits::decoded`.

**Upstream proposal** (not filed from here, like the clip-distance change above). Add
a way for an image's bytes to leave the CPU once every window that will draw it has
uploaded it, without losing re-upload. Two shapes would work:

1. **A re-materialising source.** `RenderImage::from_source(size, Arc<dyn Fn() -> Cow<[u8]>>)`,
   or an `ImageSource` variant, would let the atlas build closure call the app back. The
   app would re-decode, or read its own cache, after a device loss or for another window.
   Leafturn already re-decodes tiles on demand, so it could drop the bytes as soon as the
   paint returns.
2. **An upload acknowledgement.** `Window::paint_image` would return or notify an
   `AtlasTile` once its `PendingUpload` has flushed, and `handle_device_lost` would
   report the keys it dropped. The app could then free the bytes and repaint those keys
   from its own source.

Either would remove the atlas-only duplicate (290 MiB in the first row above). Until
then, Leafturn **keeps the duplicate, counts it** (`retained_bytes`, the ceiling, and
lt-sched's pinned leases in the reader), **and holds it to the atlas cap**.

### 2. The stock atlas filters in gamma space; that darkens fine detail by up to 51%

**What GPUI does.**

- **The atlas is never sRGB.** Colour atlas textures take the context's colour format
  (`wgpu_atlas.rs:200-203`). `select_color_texture_format` returns `Bgra8Unorm` or
  `Rgba8Unorm` (`wgpu_context.rs:687-710`).
- **Neither is the swapchain.** The renderer prefers non-sRGB swapchain formats too
  (`wgpu_renderer.rs:395-411`).
- **So the hardware mixes sRGB codes.** Sprites go through a linear sampler
  (`wgpu_renderer.rs:1263-1266`, `shaders.wgsl:1295-1296`), so every bilinear tap is
  averaged as an sRGB code.

**What was measured.** `spikes/b-atlas-compositor/src/filtering.rs`:

- **Fixtures**, 1024² binary pages:
  - the 2 px checkerboard;
  - 1 px lines;
  - a 45° 5 px dot screen covering 34%: a binarised manga screentone.
- **Methods.** Each page is drawn at 1.25×, 1.5×, 0.75× and 0.4× three ways:
  - **(a) the stock atlas:** bilinear over sRGB codes of the level the reader selects;
  - **(b) the rung-2 compositor:** `lt_raster::viewport::render`, bilinear in linear
    light;
  - **(c) an sRGB atlas:** bilinear over linear light of the same level.
- **The reference** is the exact linear-light area average of level 0 over each output
  pixel. *Energy* is the mean linear light against the reference's: a negative value
  means a darker tone.
- **The models agree with real GPUs.** `gpu-filter` runs (a) and (c) through real
  samplers: a `Bgra8Unorm` texture into a `Bgra8Unorm` target, and a `Bgra8UnormSrgb`
  texture into an sRGB target. On the Radeon 610M and the RTX 5090 the hardware matches
  the CPU model within 1 code (RMSE ≤ 0.9), and within 3 codes once on the RTX 5090's
  sRGB path.
- **The sRGB atlas is the rung-2 compositor.** (c) and (b) agree within 1 code in every
  case, so a single column covers both.

Energy error, in percent, through the RTX 5090's sampler; the 610M is within 0.5
points everywhere, and (b) on the CPU is within 1 code of (c):

| Fixture | Zoom (level) | (a) stock atlas | (c) sRGB atlas, = (b) rung 2 |
| --- | --- | --- | --- |
| checker 2 px | 1.25 (0) | −32.8 | +0.0 |
| | 1.5 (0) | −34.7 | −0.1 |
| | 0.75 (0) | −32.1 | 0.0 |
| | 0.4 (1) | **−51.5** | +0.5 |
| lines 1 px | 1.25 (0) | −39.1 | −0.1 |
| | 1.5 (0) | −40.5 | −0.1 |
| | 0.75 (0) | −40.6 | −0.3 |
| | 0.4 (1) | +0.7 | +0.7 |
| screentone | 1.25 (0) | −14.0 | +0.0 |
| | 1.5 (0) | −14.4 | +0.0 |
| | 0.75 (0) | −14.5 | 0.0 |
| | 0.4 (1) | −11.4 | +0.1 |

- **The colour space shows in tone.** Linear light keeps every fixture's mean light
  within 0.7%; the largest error, for 1 px lines at 0.4×, is level-1 quantisation
  that the stock atlas shares. The stock atlas loses 14% of a screentone's light and 32–41% of a
  checkerboard's or hatching's: a 34% tone is drawn visibly darker, and moiré is drawn
  darker still.
- **Where the pyramid helps, and where it does not.** The linear-light pyramid fixes
  only content that averages to flat at the drawn level: 1 px lines at 0.4×. The 2 px
  checkerboard becomes a 1 px one at level 1, and the atlas then loses half its light.
- **Linear light is closer in light, not always in codes.** Linear-light RMSE is lower
  for (b) and (c) wherever the methods differ: 12.8 against 38.0 for the screentone at
  1.25×. For 1 px lines at 0.4× all three are identical. Measured
  in sRGB codes, magnified (b) and (c) are 0.8–1.6× the stock atlas's error. There the
  difference is the bilinear kernel against the box reference, not the colour space.
- **The deterministic test.**
  `filtering::tests::gamma_space_filtering_darkens_fine_detail_and_linear_light_does_not`
  checks two things. At level 0, every fixture loses more than 12% under (a) and less
  than 1% under (b) and (c). At 0.4× it checks both level-1 behaviours above.
  `the_srgb_atlas_model_matches_the_rung_2_compositor` pins (b) = (c).

**Decision: rung-2 refinement at rest is not enough for stills, and the fix belongs
upstream in GPUI.**

- **The reader keeps axis-aligned stills on the atlas, at rest too.** It composites on
  rung 2 only for rotation, flips and nearest-neighbour (`reader.rs`, `composited`).
- **Refining every fractional-zoom still on rung 2 at rest would cost a lot:**
  - a 1440p compose (47–63 ms on 4 threads) and a 14 MiB upload after every rest;
  - a visible jump of 14–51% in tone on fine detail each time motion starts and stops,
    because the moving view would still be the stock atlas.
- **The upstream change.** An sRGB colour atlas for polychrome sprites would make the
  atlas match rung 2 within a code, as (c) shows. That means a `Bgra8UnormSrgb` texture,
  or a `view_formats` sRGB view of the same texture, with the sprite fragment shader
  encoding the linear sample back to sRGB for the non-sRGB swapchain.
  - It has no memory cost; the hardware decodes the taps.
  - Text and SVG atlases keep their formats.
- **Until GPUI has it, the stock atlas stays.**
  - Pages with screentones are drawn about 14% darker at fractional zoom.
  - Native size (1:1) and exact level scales (0.5, 0.25) are unaffected: they sample
    texel centres.
  - The nearest-neighbour filter (rung 2) remains the exact alternative.

### 3. Live level-1 seams

`lt-render-probe --scenario seams --pattern checker2px` tiles a 2 px checkerboard,
which level 1 point-samples into a 1 px checkerboard. This is the hardest level-1 seam
case; the 1 px checkerboard spike B used is flat there.

- **The analysis.** `seams-live` compares the tiled window with the unsplit reference.
  It now also reports the drawn level, the pattern and `seam_contrast`: the reference's
  largest per-channel contrast over the seam band, at least 2 device pixels inside the
  clip.
  - **Why the inset.** A level's last column and row are clamped to the page's last
    level-0 pixel, and at 150% the background bleeds a pixel into the clip. Either can
    show contrast at the clip's edge when the level is flat across every seam.
  - **When a capture passes.** It needs seam pixels, a seam contrast of at least
    100 codes (the bound `crates/lt-ui/tests/integration/seams.rs` asks of its level-1 cases), no
    crack, and no difference above 3 codes (that test's tolerance).
  - **Failure and usage errors.** The binary exits with failure when any capture does
    not pass, and with a usage error when it is given no run.
  - **The tests.** They pin the failing cases:
    - the level-1 pages of the 1 px checkerboard (fails) and the 2 px one (passes);
    - spike B's two checked-in level-1 captures, which pass by every difference but have
      no contrast across their seams;
    - a clip with no tile edge.
- **The runs.** Two outputs at 2560×1440, at each scale, 4 s captures:

| Output scale, zoom (level), pattern | GPU | Seam max | Interior max | Cracks | Seam contrast | Pass |
| --- | --- | --- | --- | --- | --- | --- |
| 125%, 0.4 (L1), 2 px | 610M | 0 | 0 | 0 | 143 | yes |
| 125%, 0.4 (L1), 2 px | RTX 5090 | 0 | 0 | 0 | 143 | yes |
| 150%, 0.4 (L1), 2 px | 610M | 0 | 0 | 0 | 112 | yes |
| 150%, 0.4 (L1), 2 px | RTX 5090 | 0 | 0 | 0 | 112 | yes |
| 150%, 0.3 (L1), 2 px | 610M | 0 | 0 | 0 | 138 | yes |
| 150%, 0.3 (L1), 2 px | RTX 5090 | 0 | 1 | 0 | 138 | yes |
| 125%, 0.3 (L1), 2 px | 610M | 0 | 0 | 0 | 85 | no: contrast |
| 125%, 0.3 (L1), 2 px | RTX 5090 | 1 | 1 | 0 | 85 | no: contrast |
| 125%, 0.4 (L1), 1 px (control) | 610M | 0 | 0 | 0 | 0 | no: flat |

- **Level-1 seams pass at 125% and 150% on both GPUs at zoom 0.4.** They also pass at
  150% at zoom 0.3: no crack, and at most 1 code of difference anywhere. The seam band
  holds 4,406 and 3,302 pixels at the two zooms.
- **Why 125% at zoom 0.3 falls short.** A seam sits on a whole device pixel and on a
  texel boundary. At zoom 0.3 a level-1 texel is 0.6 device pixels, so the pixel centres
  beside the seam sit 1/3 and 2/3 of a texel in, and bilinear filtering there can show
  at most a third of the pattern's contrast: 85 codes. The same arithmetic gives 143 at
  zoom 0.4, as measured. At 150% the capture lands a fraction of a pixel differently in
  both windows, so the seam sees other phases.
  - Those two captures still show no crack and at most 1 code of difference.
  - They prove less than the bar asks, so they do not pass.
- **The control fails, as it must.** Level 1 of the 1 px checkerboard has no contrast
  across its seams.
- **Spike B's flat captures now fail too.** Its two level-1 captures were taken with
  that pattern; they were "cracks and clip only" there. `run-suite.sh` now draws its
  zoom-0.4 runs with `--pattern checker2px`.

**What the live runs cannot reach.** The probe's first frame selects its level without
hysteresis, so live level 1 is always drawn at or below 1 device pixel per texel.
Level 1 magnified (up to 1.15× under the 0.15 hysteresis) remains covered by the
headless `crates/lt-ui/tests/integration/seams.rs`.

### 4. Inactive windows and compositor-frame uploads

**What GPUI does.**

- **The default cap.** `WindowOptions::default()` caps an inactive window at
  33.333 ms, about 30 fps. Low Power Mode also caps at 33.333 ms, and serious thermal
  pressure at 16.667 ms (`src/platform.rs:2638-2654`, `2806-2808`).
- **When it applies.** A frame is deferred only when the window asked for one, is not
  active, and has no sustained high-rate input (`src/window.rs:1361-1385`, `1944-1999`).
  Mandatory presentations bypass the cap.

**Leafturn's policy** is `lt_ui::pacing::inactive_frame_interval(WindowRole)`, used by
`lt-app`'s reader windows and the spike probe:

| Window | Inactive cap | Why |
| --- | --- | --- |
| Main reader | 30 fps (GPUI default) | An inactive reader is behind the user's work. A still reader asks for no frames at rest, so the cap only touches glides and fades |
| Detached reader | 30 fps | The same window type: whichever reader has focus draws at the display rate, and high-rate input lifts the cap anyway |
| Settings | 30 fps | Static controls; `settings/window.rs` keeps GPUI's default, which the policy test pins |
| Loupe, floating panels (`Companion`) | display rate | They follow another window's pointer and are never the active window while in use: 30 fps would make them lag the cursor |
| Slideshow | display rate | It may run on a second display while another application has focus, and asks for frames only while a transition moves |
| Probe | display rate | A headless compositor never focuses it; it measures the atlas worst case |

**The cap does not slow uploads.** Upload credit is earned by time (`AtlasBudget`), so a
capped window collects two frames of credit per paint, up to the four-frame burst, and
uploads as many bytes per second. What the cap adds is up to one 33 ms paint interval
to the exposure latency. With the cap on, #33's 4K churn measured a steady p95 of
42–49 ms, against 41–57 ms with it lifted.

**Compositor-frame upload allowances at 1440p.**

- **Size.** A full-resolution rung-2 or rung-3 frame is one 2560×1440 `RenderImage`:
  14,745,600 bytes, 14.1 MiB. Cut into atlas sprites it would be 6 × 3 tiles of
  510 px, 18 MiB.
- **Allowance.** `AtlasLimits::refreshes_to_upload` says either takes one refresh of
  the 32 MiB process allowance in both profiles. At the original 8 MiB, which
  `PageSettings::default` and the spike probe still use, they take two and three
  refreshes. A 4K frame (31.6 MiB) still takes one refresh as one image, but 40 sprites
  would take two.
- **The test.**
  `atlas_budget::tests::full_resolution_1440p_frames_spend_one_refresh_of_the_default_allowance`
  pins these numbers.
- **Not charged.** The reader's compositor (`reader/compositor.rs`) paints its frame
  with `paint_image` directly, so a composite is neither admitted nor charged by
  `SharedAtlas`. That is acceptable: a composited page is not drawn by a page element,
  so its tiles and its composite never upload in the same refresh. Only another window's
  tiles can coincide with it, and one composite fits inside a refresh's allowance on its
  own.
- **Measured.** `lt-render-probe --scenario rotate --preview 1.0`: one window, 40 s,
  4 compositor threads, Radeon 610M. Every drag frame is a new full-resolution 1440p
  image, about 16 a second:
  - **painting**, including GPUI's `to_vec` copy of each new image, had a per-second
    p99 of 0.39 ms in the median second and 14.5 ms in the worst;
  - **presenting**, including the 14 MiB `write_texture`, had a per-second p99 of
    1.34 ms in the median second and 9.4 ms in the worst;
  - **intervals:** 3 of 2,009 present intervals exceeded two refresh periods, with p95
    18.3 ms in the median second;
  - **RSS** stayed between 534 and 550 MiB.

  In a typical second the upload costs under a tenth of a refresh period on the
  slowest GPU measured; the worst seconds fell while the machine's load average was
  above 27. The composite itself (63 ms p95 at full resolution on 4 threads) is what limits the rate,
  as spike B found.
