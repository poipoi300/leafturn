# Reader benchmark: first preview, warm turns and memory (#54)

See [Linux measurements at `37e15422`](linux-37e15422.md) for the later CBZ and
fixture-cold TIFF results on this desktop. This page keeps the historical
`bc26f41` baseline and its later follow-up results.

This report measures what a reader of a 200-page JPEG comic waits for, end to end
through the shipping reader on one Linux machine:

- launch to first preview;
- opening the book to a readable page and to the full viewport;
- a warm spread turn, and whether the next spread was ready;
- what the process holds.

Every number below was measured in the setup that follows, at the commit it names, or
is marked **not measured**. The budgets come from issue #54 ([§12 of the plan at
`a174ac4`](https://github.com/poipoi300/leafturn/blob/a174ac40ae29462cf683f094ac76a0055ff8677d/PLAN.md#12-performance-budgets)).
That plan names reference machines: a 4-core laptop or a Ryzen 5 5600G with an
integrated GPU, and an Apple M1. The reference machines and the macOS and Windows runs
are **not measured here and remain owed**.

## Verdict

The runs used Linux, a Radeon 610M iGPU, a 2560 × 1440 viewport and one window, at
commit `bc26f41`. Each profile had five turns runs and 30 opens (20 app-cold, 10
OS-cold) of the 200-page JPEG CBZ below. Other work loaded the machine throughout the
series; see [Load](#load).

| Gate (#54) | Budget | Default profile | `--low-memory` (192 MiB) |
| --- | --- | --- | --- |
| Cold launch → first preview p95, app-cold / OS-cold | ≤ 1.2 s | **284 / 714 ms: pass** | **314 / 583 ms: pass** |
| Open → ≥ 1024 px preview p95, app-cold / OS-cold | ≤ 350 ms | **82 / 101 ms: pass** | **106 / 100 ms: pass** |
| Open → full viewport p95, app-cold / OS-cold | ≤ 600 ms | **188 / 203 ms: pass** | **miss: never reached** (0 of 30 opens) |
| Warm spread turn p95 / p99 | ≤ 50 / 85 ms | **miss: 534 / 741 ms** | **miss: never reached** (0 of 570 turns) |
| Next-spread readiness | ≥ 90% | **miss: 0%** (0 of 570) | **miss: 0%** (0 of 570) |
| Zero stale attachments | 0 | **pass: 0** of 2,335 attachments | **pass: 0** of 2,335 |
| Reservations within caps (decode charge; tracked atlas) | caps | **pass**: 346.3 of 416 MiB; 14.0 of 256 MiB | **pass**: 154.5 of 156 MiB; 14.0 of 96 MiB |
| Process tree RSS, baseline reader test | ≤ 900 MiB | **miss: 1,003 MiB** (PSS 758) | **pass: 665 MiB** (PSS 436) |
| Idle CPU, timers at rest | 0%, none | **miss**: ≤ 0.004% CPU and 0 paints, but one or two pool threads wake every 500 ms (1.9–3.9 switches/s) | **miss**: the same (≤ 0.009%, 2.0–4.1/s) |

**Opening is inside budget on this machine. Turning is not, and the 192 MiB profile
never shows these pages at full resolution.** Both bottlenecks are measured below:

1. **The default profile does not keep the next spread decoded.** A turn whose detail is
   already decoded reaches the full viewport in **18–20 ms**, the one frame it takes to
   upload the tiles. The default limits are a 224 MiB decoded cache and 112 MiB of
   prefetch. With them, after the second turn neither the next spread's previews nor
   its details are still resident when the turn comes. So the turn decodes a preview
   and then two 6 MP details on demand. In four of the five runs, most turns took
   **100–200 ms** to the full viewport. Each 1988 × 3056 detail is a 33 MiB pyramid, and its decode
   reserves 94 MiB: 10 input, 48 scratch and 33 output.
2. **Under `--low-memory` the detail of a 6 MP JPEG page is refused.** Its decode needs
   46.35 MiB of provider scratch plus 2 MiB of staging, 48.35 MiB in all. The profile's
   scratch cap is 48 MiB, so the scheduler rejects the decode as too large. The reader
   then shows *"Page 1 detail — Page exceeds the decode budget"* over the 1024 px
   preview. Any JPEG page above about 6.0 MP (≈ 8 bytes of scratch per pixel) is
   affected.

The default profile's process tree peaks at 1,003 MiB RSS, over the 900 MiB budget. A
third of that is the program and the shared libraries it maps (see [Memory](#memory)).
At rest the reader paints nothing, but threads of a dependency's thread pool keep a
500 ms timer.

The second series used smaller 1800 × 2700 pages (4.86 MP). There the low-memory
profile reaches the full viewport, and every open passes in both profiles. Turns
still miss: p95 201 ms in the default profile and 351 ms in the low-memory profile.
Only 4.1% of the default profile's spreads were ready
([Smaller pages](#smaller-pages-1800--2700)).

### Changes since the first report (`a98f454`)

Review fixes changed what the probe counts, and the series above were run again. The
three follow-ups (#195 turns, #196 low-memory detail, #197 RSS and idle wakeups)
stand; the figures they quote change as follows.

- **Readable now means a ≥ 1024 px level was drawn.** A paint's source edge and
  resolution now come from the coarsest pyramid level it drew. Before, they came from
  the level the plan asked for. So a paint that still showed the seed tile (the page's
  top level, 256 px or less) could count as readable or full.
  - Open → readable p50 moves from 37 to 42–43 ms.
  - A turn's readable p50 moves from 39 to 59 ms (default profile).
  - *Preview ready* (readable within one refresh) falls from 4.4% to 0%.
- **On 1800 × 2700 pages, the default profile keeps about 4% of spreads ready, not
  half.** The first report gave 49% ready, 81% preview-ready and a full p50 of 69 ms. Those
  turns counted as full while a coarser level was still on screen. The same three runs
  now give full p50 126–130 ms in every run, 2–7 of 114 turns ready per run, and 4.1%
  in all. This holds in the run that started at a load of 2.9. That makes #195 cover
  smaller pages too.
- **Ready also requires the first paint to arrive within one refresh of the input**,
  not only full within one refresh of that paint. The default profile's 0.2% (1 of
  570) becomes 0%.
- **The tracked atlas is now checked process-wide.** It peaks at 14.0 MiB, both pages
  of a spread. The first report gave 7 MiB, which was one page's atlas.
- **Memory is watched from the launch**, and `peak_rss_mib` includes the kernel's
  high-water mark. The default RSS peak is 1,003 MiB, against 971 MiB, and the opens
  peak at 528 MiB, against 506 MiB. The RSS split now comes from the series itself.
- **Idle activity is measured per thread.** `/proc/<pid>/schedstat` reports only the
  main thread, so the first report's whole-process CPU figure undercounted. Its
  conclusion stands: no thread starts or exits at rest, and no clock tick of CPU is
  charged in the window.
- **Percentiles count every attempt.** A missing run, or a turn that never became
  readable or full, counts as never and fails its gate. No run went missing in either
  series. In the low-memory profile, every turn of the 6 MP book was replaced by the
  next turn before it was full: 580 abandoned generations.

## Results

### Opens (`--probe open:6`, one window)

`exec` is the session script's clock just before it starts the program. `open` is the
reader's creation, which is when the book is asked for. Per run, `pre-main` is exec to
`main`. *Runs* counts the runs with a readable sample out of those made.

| Profile | Cache | Runs | Exec → readable p50 / p95 / max (ms) | Open → readable p50 / p95 / max | Open → full p50 / p95 / max | Pre-main p50 / max | Peak tree RSS (MiB) |
| --- | --- | --- | --- | --- | --- | --- | --- |
| default | app-cold | 20/20 | 176 / 284 / 431 | 43 / 82 / 88 | 112 / 188 / 208 | 3 / 18 | 528 |
| default | OS-cold | 10/10 | 258 / 714 / 714 | 52 / 101 / 101 | 118 / 203 / 203 | 13 / 90 | 521 |
| low | app-cold | 20/20 | 170 / 314 / 442 | 43 / 106 / 120 | never (20 of 20) | 3 / 12 | 411 |
| low | OS-cold | 10/10 | 349 / 583 / 583 | 56 / 100 / 100 | never (10 of 10) | 25 / 89 | 404 |

- The book opens on page 1 alone, in single-page mode until the turns scenario
  switches, so each open sample is one page. Every record of every run reports a
  2560 × 1440 viewport. The probe window opens at its display's size, so the
  compositor's fullscreen does not resize it during the open.
- A median app-cold launch splits into three parts:
  - about 3 ms before `main`;
  - about 130 ms from `main` to the reader's creation, which covers GPUI, Wayland, the
    Vulkan device, the window and the book's open (not split further);
  - 43 ms to the first readable preview.

  OS-cold adds 10–22 ms before `main` and 46–137 ms from `main` to the reader, because
  the program's own pages now fault in from disk. It adds 9–13 ms to the preview, which
  now reads the archive from disk.
- 29 of the 40 app-cold opens were readable at 41–44 ms, as in the first report. Those
  opens took 159–197 ms from exec to readable and, in the default profile, reached the
  full viewport at 109–119 ms. The p95 and max values above are runs that started while
  other work loaded the machine (see [Load](#load)).
- **OS-cold** means the book and the program copy were dropped from the page cache with
  `posix_fadvise(DONTNEED)`, and `fincore` reported 0 bytes resident for both before
  every OS-cold run. Before every app-cold run, `fincore` reported the whole file
  resident. Shared libraries (Mesa, Vulkan, Wayland, libc) stay warm because the
  desktop session maps them. A cold boot was not measured.

### Warm spread turns (`--probe turns:130`, facing pages, one turn a second)

The table pools five runs per profile, with 114 spread turns each. Every turn input was
sampled (*Unsampled* 0). *Ready* is the share of spread turns in which each page
painted within 20 ms of input and reached viewport resolution within 20 ms of its
first paint. *Preview ready* is the share of turns that were readable within one
60 Hz refresh. Both are timing proxies for prefetch readiness.

| Profile | Spread turns | Full p50 / p95 / p99 / max (ms) | Readable p50 / p95 | Ready | Preview ready | Stale attached | Superseded dropped | Abandoned | Peak decode charge (cap) MiB | Peak RSS / PSS MiB |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| default | 570 | 174 / 534 / 741 / 910 | 59 / 258 | 0% | 0% | 0 | 0 | 0 | 346.3 (416) | 1,003 / 758 |
| low | 570 | never (570 of 570) | 54 / 136 | 0% | 0% | 0 | 0 | 580 | 154.5 (156) | 665 / 436 |

**Per run (default profile).** Each run had 114 spread turns:

| Run | Turns in 100–200 ms | Run p95 | Load at start |
| --- | --- | --- | --- |
| 1 | 22 | 701 ms | 18.8 |
| 2 | 83 | 591 ms | 8.3 |
| 3 | 75 | 446 ms | 10.6 |
| 4 | 97 | 279 ms | 30.2 |
| 5 | 69 | 350 ms | 10.4 |

The bulk of turns sits near where the first report found it: p50 157 ms there, and
144–165 ms in four of these runs. The tail is longer here: in the first report, the uncontended
runs had a p95 of 188–191 ms. Every run misses the 50 ms gate by more than five times.

**Why the turns miss (default profile).** Short probe runs at `a98f454` with other
limits, one of them with temporary logging in the loader and the page paint (not
committed), show where a turn's time goes. This change does not touch the loader or
the cache.

- With `--decode-cache-mib 600 --prefetch-mib 400`, the next spread's previews and
  details are decoded during the previous second. At the turn, the loader has both
  details within 2 ms and attaches them before the first paint. The following frame
  uploads the six level-1 tiles of each page: **full at 18–20 ms** on every turn of four
  20 s runs (five turns each). Over 60 s, one turn in three stays at 18 ms and the
  others take ≈ 85 ms, so even 600 MiB of decoded cache does not hold the forecast here.
- With the default limits, the first two turns hit the prefetched previews (full
  ≈ 95–100 ms). Every later turn decodes its previews on demand (≈ 37 ms, or ≈ 75 ms
  when two decode in turn) before its details (full 120–190 ms).
  - `--prefetch-mib 400` alone changes nothing: p50 154–157 against 154 ms, 45 turns
    per run, two runs each.
  - `--decode-cache-mib 600` alone brings the previews back but not the details: full
    85–110 ms.

So decoding the spread on demand bounds the turn latency. Readiness is bounded by the
decoded cache's capacity against 33 MiB detail pyramids. The fix belongs to the
prefetch and cache policy, not to the reader's paint path. The policy could keep the
next spread's pyramids, or prefetch a level that fits the viewport rather than the
full-resolution pyramid.

**Readiness allows the upload frame.** Even a spread whose detail is resident has
missing tiles in its first paint, because the page's sprites are made and uploaded on
the next frame. *Ready* therefore allows one refresh period from the input to the first
paint, and another from there to full.

**Stale and superseded.** No run attached a frame for a replaced input. With one turn a
second, no input was replaced before its frame arrived, so no frame was dropped either
(`superseded_frames` 0). The pages a turn moves out are painted 1,153 times (default)
and 1,155 times (low) under their old generation, and those paints are never counted.
In the low-memory profile, each turn was replaced by the next one after it became
readable but before it was full. Those turns are counted as never full; in all, 580
generations were abandoned this way.

### At rest

The last 8 s of each turns run issue nothing, and the probe's own timer sleeps through
them.

| Profile | Paints at rest | CPU, all threads (6 s window), max | Context switches/s, all threads, range | Threads |
| --- | --- | --- | --- | --- |
| default | 0 | 0.004% | 1.9–3.9 | 25–26 |
| low | 0 | 0.009% | 2.0–4.1 | 25–26 |

The CPU figures are each thread's `schedstat` time, summed per thread. No thread started
or exited inside any window, and the process's `utime` plus `stime` grew by zero clock
ticks. The reader paints nothing at rest, but threads still switch two or four times a
second. The runs at 4 switches/s have 26 threads and the ones at 2/s have 25. The
difference is one more idle pool thread.

The threads were inspected in one default-profile run at `a98f454`, over 6 s of its
rest. Two threads named `blocking-1` and `blocking-2` each woke twice a second, using
21.6 and 11.3 µs of CPU a second. No other thread woke. They are the pool of the
`blocking` 1.7.0 crate. Its idle threads wait on a 500 ms timeout
(`blocking-1.7.0/src/lib.rs`, `wait_timeout(inner, 500 ms)`) and do not exit while
the pool is within its thread limit. **The "no timers at rest" gate misses** by those
waits. Which of the reader's dependencies first used the pool was not traced.

### Memory

- **Process tree.** `lt-app` reads a CBZ in-process, so the tree had one process in
  every run. RSS peaked at 1,003 MiB (PSS 758 MiB) in the default profile's turns runs,
  and at 528 MiB in its opens. With `--low-memory`, RSS peaked at 665 MiB (PSS 436).
  At the default profile's largest sample (992 MiB), the RSS split into:
  - **675 MiB anonymous**: decoded pages, buffers and heap;
  - **314 MiB file-backed**;
  - 3 MiB of shared memory.

  The file-backed part is the 67 MiB program and the shared libraries it maps. Among
  them is Mesa's GL driver (`libgallium`, `libEGL_mesa`). wgpu loads it while it
  enumerates adapters, although the reader renders through Vulkan. Other processes
  share most of it, which is the gap between RSS and PSS. The budget's 900 MiB is RSS,
  so the default profile misses it by 103 MiB at its peak. By PSS it would pass.
- **Reservations.** The decode service's charge (resident plus reserved bytes) peaked
  at 346.3 MiB of its 416 MiB cap in the default profile, and at 154.5 of 156 MiB in the
  low-memory profile. The shared atlas's tracked bytes, across both pages, peaked at
  14.0 MiB against the 256 and 96 MiB caps. At 1440p a spread draws its pages from
  level 1 (994 × 1528), with six 1 MiB sprites each, so one page's atlas peaks at
  7.0 MiB.

### Smaller pages: 1800 × 2700

This series is the same as the main one on a book of 4.86 MP pages (`make-cbz.py
--size 1800x2700`, 228 MiB, sha256 `aeeed7ec…3c62`), with the same binary. Each
profile had 10 app-cold opens, 5 OS-cold opens and three turns runs. The load average
at the starts was 2.9–53.

| Profile | Exec → readable p95, app / OS (ms) | Open → readable p95, app / OS | Open → full p95, app / OS | Spread turns | Full p50 / p95 / p99 / max | Readable p50 / p95 | Ready | Preview ready | Peak RSS (anon / file) / PSS MiB |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| default | 357 / 455 | 103 / 121 | 217 / 245 | 342 | 128 / 201 / 249 / 485 | 44 / 86 | 4.1% | 0% | 951 (619 / 313) / 693 |
| low | 418 / 322 | 150 / 51 | 331 / 116 | 342 | 151 / 351 / 517 / never (1 of 342) | 46 / 119 | 0% | 0% | 790 (457 / 314) / 547 |

- **The low-memory profile works on these pages.** The detail's scratch fits its
  48 MiB cap, and every open passes, full viewport included. It still keeps nothing
  ahead: no turn was ready. One turn was replaced before it was full.
- **The default profile keeps almost no spread ready**, even on smaller pages. Per run,
  full p50 is 126–130 ms and 2–7 of 114 turns are ready. The turn gate misses: p95
  201 ms, p99 249 ms.
- RSS peaks at 951 MiB on these pages too, over 900 MiB.
- Stale attachments were 0, superseded frames 0 and paints at rest 0 in all six turns
  runs.

### Load

The reader is pinned to four cores and their SMT siblings, but other work on the
machine is not kept off them. During both series, other sessions on the machine were
building Rust (cargo and rustc). The 1-minute load average at the start of a run was
7–50 on 32 threads in the main series, and 2.9–53 in the smaller-page series.

The opens show the effect. Runs that started under light load reproduce the first
report's medians. The p95 and max values come from runs that started during a load
burst, for example `open-os-default-7` (load 25, readable 101 ms, exec → readable
714 ms). Load at a run's start is only a rough guide, as the per-run turns table
shows.

No verdict depends on the load:
- the passing gates pass with the contended tails included;
- the missing turn gates miss in every run, by more than five times.

## Not measured here

- **The reference machines** named in #54: a 4-core iGPU laptop or a Ryzen 5 5600G, an
  Apple M1 (Metal) and Windows (DirectX), and their 8 GiB low-memory configurations.
  These numbers come from a 16-core desktop CPU pinned to four cores and an integrated
  Radeon 610M under a headless compositor. They are owed on macOS and Windows.
- **A quiet machine.** The series ran next to other builds (see [Load](#load)).
- **A cold boot**: shared libraries and the GPU driver stay warm in every OS-cold run.
- **Presentation**: times are paint starts on the UI thread. Display latency and
  presentation intervals require compositor or display timestamps.
- **The ZIP, tile and interactive rows** of #54 for this build. The 24k × 16k tiled TIFF
  and the pan/zoom gates were last measured in [the atlas budget
  report](../atlas-budget/README.md) (#33, #103). The ZIP rows were last measured in
  spike C ([archives](../spikes/c-archives.md), [remote ZIP](../spikes/c-remote-zip.md)).
  This change does not touch their code paths, and they were not repeated at
  `bc26f41`.
- **Superseded frames under load.** One turn a second never replaced an input before its
  frame arrived. The test covers the dropping; these runs do not.

## How it is measured

### What the probe counts

`lt-app --probe turns:SECONDS` and `--probe open:SECONDS` are hidden options; see
[the atlas budget report](../atlas-budget/README.md#what-changed) for the probe itself.
They drive the real reader through its own commands and write one JSON line per window
per second, plus a summary.

- **Generations.** Every navigation input the reader queues starts a generation, which
  is its intent number. The reader tags each page it attaches with the generation its
  frame answers. It logs inputs, attachments, and the frames it drops because a later
  input replaced them (`ReaderView::take_frame_log`). Each paint reports its page's
  tag, the long edge of the coarsest pyramid level it drew, and how many of that
  level's pixels it spent per device pixel. `reader::probe::Sampler` folds these
  together.
- **Readable** is the paint by which every page of the newest generation was drawn
  with nothing uncovered, from a level at least as large as the decode service's
  1024 px preview, or from all the pixels a smaller page has. A paint that still shows
  the seed tile does not count.
- **Full viewport** is the paint by which every page was drawn with every visible tile
  at the level the view needs. Its coarsest drawn level is native, or is a preview
  that is not magnified. For a spread, both pages must get there: both-pages ready.
- **Generations that never finish count against the gate.** A generation that a later
  input replaced, or that was still waiting when the run ended, after it was readable
  but before it was full, is recorded with no full time. The probe also counts turn
  inputs, so a turn that was replaced before it was readable is charged as never, as
  well.
- **Stale and superseded.** Paints of an older generation, such as the pages a page
  move carries out, are never samples (`stale_paints`). A frame the reader attached
  although a later input had replaced it is a stale attachment, which must be zero.
  Frames the loader delivered for a replaced input and the reader dropped are counted
  (`superseded_frames`).
- **The reader-level test.**
  `test:lt-app::reader_benchmark_counts_only_the_current_visible_generation` drives the
  shipping reader on a JPEG CBZ through an open, facing pages and two turns queued
  together, and holds these rules. It checks the paint progression:
  - seed paints come first and are never readable;
  - readable is the first paint from a ≥ 1024 px level;
  - both pages of the spread are painted at full detail (`PAGE.1`, level 0) by the time the turn is full.
- **Clocks.** The open is timed from the reader's creation (the book being opened) and
  from the start of `main`. The session script records the Unix time just before it
  starts the program, so **exec → readable** adds the time before `main`: dynamic
  loading and the start of the runtime. A turn is timed from the moment the reader
  queued it. Times end at the start of the qualifying paint on the UI thread.
- **Ready.** Each page has 20 ms from input to its first paint and 20 ms from its
  first paint to viewport resolution. The second window allows time for atlas
  uploads. The probe records paint timing as a proxy for prefetch readiness.
- **The turns scenario.** The reader opens the book and settles for 4 s. It then
  switches to facing pages (`page.mode.facing`, NeeView's `WidePage`), waits 2 s, and
  turns forward (`page.next`) once a second. After the last spread it goes back to the
  first page (`page.first`, a jump, which is not a turn sample). Finally it rests 10 s,
  with nothing issued and the probe's own timer asleep. Paints in the last 8 s of the
  rest count as paints at rest.
- **Memory.** `treewatch.py` starts with the program. Every 0.5 s it sums VmRSS and its
  anonymous, file-backed and shared parts, and PSS, over the process and every
  descendant. For a lone process the peak also takes VmHWM.
- **Idle.** The idle window is 6 s and starts 2 s into the rest. Over it,
  `treewatch.py` takes each thread's on-CPU time (`task/<tid>/schedstat`) and its
  voluntary and involuntary context switches, as deltas per thread. It also records
  the process's clock-tick `utime` and `stime` as a cross-check.
- **Reservations.** The probe reports the decode service's peak charge (resident plus
  reserved bytes) against its cap. It also reports the shared atlas's peak tracked bytes
  against the profile's cap.

`summarize.py` computes nearest-rank percentiles over every attempted run and turn.
`tests/test_reader_benchmark.py` covers its accounting and `treewatch.py`'s per-thread
deltas.

### Setup

The setup is pinned by `meta.json` and each run's `run.json`. These were kept with the
raw records while this was reviewed; `bench.sh` writes them again for every series.

| Item | Value |
| --- | --- |
| Build | `lt-app` release at `bc26f41` (clean tree), sha256 `e919ab878f5d…1c17`, copied into each series before it ran |
| OS | Arch Linux, kernel 7.3.4-zen2 |
| CPU | AMD Ryzen 9 9950X3D (16 cores, 32 threads), 92 GiB. The reader is pinned with `taskset` to cores 0–3 and their SMT siblings 16–19, as in the atlas runs |
| GPU and driver | Radeon 610M iGPU (RDNA2, PCI `1002:13c0`, `/dev/dri/renderD128`), amdgpu, Mesa 26.2.7 (RADV, `vulkan-radeon` 26.2.7); `libvulkan_radeon.so` mapped in the reader |
| Backend | GPUI 0.3.12 on wgpu (Vulkan), Wayland, in a private headless sway 1.12 (wlroots `gles2` renderer on the same iGPU) |
| Viewport | one fullscreen reader window on a 2560 × 1440 output at 60 Hz, scale 1 |
| Book | `make-cbz.py` defaults: 200 stored JPEG pages, 1988 × 3056, quality 90, seed 54; 272 MiB, 1.36 MiB a page, sha256 `bc99f7fb…56d4` (Pillow 11.3.0), on ext4. Regenerating it gave the same bytes |
| Cache states | **app-cold**: a new process with a new, empty `HOME` (no library, settings or thumbnails), and the book and program fully in the page cache. **OS-cold**: the same, with the book and program evicted first (0 bytes resident by `fincore`). Each series has one Mesa shader cache, filled by a discarded first launch per profile |
| Profiles | **default**: 416 MiB decode allocation, 224 MiB decoded cache, 112 MiB prefetch, 256 MiB tracked atlas. **`--low-memory`**: 156, 84, 42 and 96 MiB, the 192 MiB host profile |
| Isolation | `reader-session.sh`: a private `XDG_RUNTIME_DIR` and `HOME`, and an empty environment plus an allow-list. The reader's `/proc/<pid>/environ` and window placement are checked against its own sway before a run counts. Nothing appeared on the user's screens |

The runs were ordered as follows:
1. one discarded prime launch per profile;
2. 20 rounds of an app-cold open per profile, the first 10 also with an OS-cold open per
   profile;
3. five rounds of a turns run per profile.

The profiles alternated which went first each round (ABBA).

The measurements above used an 84 MiB decoded pool in the low-memory
profile. The pool now allows 96 MiB of decoded pixels within the same 156 MiB
combined decode cap. In the #196 follow-up, a low-memory run on the original
200-page fixture reached full viewport resolution on all 114 spread turns.

## Reproduce

For the historical results above, run these commands from a clean checkout of
`bc26f410401980d908f3963aa8ae8b2852878678`.

```sh
cargo build --release --locked -p lt-app
uv run --script docs/reader-benchmark/make-cbz.py target/reader-bench/bench-200.cbz
docs/reader-benchmark/bench.sh /dev/dri/renderD128 0x13c0 2560x1440 \
  target/reader-bench/series target/reader-bench/bench-200.cbz
```

The book and the output directory must be on a disk filesystem, not tmpfs, for the
OS-cold runs, and `bench.sh` refuses tmpfs. `RENDER_NODE` and `DEVICE_ID` name the GPU;
`/sys/class/drm/renderD*/device/uevent` gives the PCI ID. These variables size the
series:

| Variable | Default |
| --- | --- |
| `OPEN_RUNS` | 20 |
| `COLD_RUNS` | 10 |
| `TURN_RUNS` | 5 |
| `TURN_SECONDS` | 130 |

`PIN` sets the CPU list. The series writes `summary.md` and `summary.json`, and
`summarize.py OUT_DIR` rebuilds them from the raw records. The smaller-page series above
is the same command with `make-cbz.py --size 1800x2700` and
`OPEN_RUNS=10 COLD_RUNS=5 TURN_RUNS=3`.

For a look at the reader or a quick check, run a single session:

```sh
MEMWATCH=docs/reader-benchmark/treewatch.py MEMWATCH_INTERVAL=0.5 PROBE_OUT=/tmp/run/probe.jsonl \
  SHOT_AT=3 docs/atlas-budget/reader-session.sh /dev/dri/renderD128 0x13c0 2560x1440 1 /tmp/run -- \
  target/release/lt-app target/reader-bench/bench-200.cbz --probe turns:60 \
  --probe-out /tmp/run/probe.jsonl [--low-memory]
```

The reader-level rules are held by `cargo nextest run -p lt-app -E
'test(reader_benchmark_counts_only_the_current_visible_generation)'` and the sampler's
own tests in `lt-ui` (`reader::probe::sampler`). The script accounting is held by
`uv run --locked pytest -q tests/test_reader_benchmark.py`.
