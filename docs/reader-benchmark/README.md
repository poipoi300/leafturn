# Reader benchmark: first preview, warm turns and memory (#54)

What a reader of a 200-page JPEG comic waits for, measured end to end through the
shipping reader on this Linux machine: launch to first preview, opening the book to a
readable page and to the full viewport, a warm spread turn, whether the next spread was
ready, and what the process holds. Every number below was measured in the setup that
follows, at the commit it names, or is marked **not measured**. The reference machines
of PLAN §12 (a 4-core laptop or Ryzen 5 5600G with an integrated GPU, and an Apple M1)
and the macOS and Windows runs are **not measured here and remain owed**.

## Verdict

Linux, Radeon 610M iGPU, 2560 × 1440, one window, commit `a98f454`. Five turns runs and
30 opens per profile (20 app-cold, 10 OS-cold) of the 200-page JPEG CBZ below.

| Gate (PLAN §12) | Budget | Default profile | `--low-memory` (192 MiB) |
| --- | --- | --- | --- |
| Cold launch → first preview p95, app-cold / OS-cold | ≤ 1.2 s | **181 / 227 ms: pass** | **175 / 251 ms: pass** |
| Open → ≥ 1024 px preview p95, app-cold / OS-cold | ≤ 350 ms | **38 / 44 ms: pass** | **39 / 43 ms: pass** |
| Open → full viewport p95, app-cold / OS-cold | ≤ 600 ms | **122 / 127 ms: pass** | **miss: never reached** (0 of 30 opens) |
| Warm spread turn p95 / p99 | ≤ 50 / 85 ms | **miss: 322 / 452 ms** (189 / 205 ms without the contended run) | **miss: never reached** (0 of 570 turns) |
| Next-spread readiness | ≥ 90% | **miss: 0.2%** (1 of 570) | **miss: 0%** |
| Zero stale attachments | 0 | **pass: 0** of 2,335 attachments | **pass: 0** of 2,335 |
| Reservations within caps (decode charge; tracked atlas) | caps | **pass**: 346 of 416 MiB; 7 of 256 MiB | **pass**: 154.5 of 156 MiB; 7 of 96 MiB |
| Process tree RSS, baseline reader test | ≤ 900 MiB | **miss: 971 MiB** (PSS 745) | **pass: 638 MiB** (PSS 413) |
| Idle CPU, timers at rest | 0%, none | **miss**: 0.006% CPU and 0 paints, but two pool threads wake every 500 ms (~4 switches/s) | **miss**: the same |

**Opening is well inside budget on this machine; turning is not, and the 192 MiB profile
never shows these pages at full resolution.** Two bottlenecks, both measured below:

1. **The default profile does not keep the next spread decoded.** A turn whose detail is
   already decoded reaches the full viewport in **18–20 ms** (one frame to upload the
   tiles). With the default limits (224 MiB decoded cache, 112 MiB prefetch), after the
   second turn neither the next spread's previews nor its details are still resident when
   the turn comes, so the turn decodes a preview (≈ 37 ms) and then two 6 MP details on
   demand (≈ 120–190 ms). Each 1988 × 3056 detail is a 33 MiB pyramid and its decode
   reserves 94 MiB (10 input, 48 scratch, 33 output).
2. **Under `--low-memory` the detail of a 6 MP JPEG page is refused.** Its decode needs
   46.35 MiB of provider scratch plus 2 MiB of staging, 48.35 MiB, against the profile's
   48 MiB scratch cap, so the scheduler rejects it as too large and the reader shows
   *"Page 1 detail — Page exceeds the decode budget"* over the 1024 px preview. Any JPEG
   page above about 6.0 MP (≈ 8 bytes of scratch per pixel) is affected.

The default profile's process tree peaks at 971 MiB RSS, over the 900 MiB budget; a
third of that is the program and shared libraries (below). At rest the reader paints
nothing, but two threads of a dependency's thread pool keep a 500 ms timer.

On smaller 1800 × 2700 pages (4.86 MP) the low-memory profile does reach the full
viewport and every open passes in both profiles; turns still miss (p95 141 ms default,
317 ms low memory) and the default profile has half the spreads ready
([Smaller pages](#smaller-pages-1800--2700)).

## Results

### Opens (`--probe open:6`, one window)

`exec` is the session script's clock just before it starts the program; `open` is the
reader's creation, which is when the book is asked for. Per run, `pre-main` is exec to
`main`. *Runs* counts the runs with a readable sample out of those made.

| Profile | Cache | Runs | Exec → readable p50 / p95 / max (ms) | Open → readable p50 / p95 / max | Open → full p50 / p95 / max | Pre-main p50 / max | Peak tree RSS (MiB) |
| --- | --- | --- | --- | --- | --- | --- | --- |
| default | app-cold | 20/20 | 170 / 181 / 190 | 37 / 38 / 38 | 120 / 122 / 122 | 3 / 4 | 506 |
| default | OS-cold | 10/10 | 220 / 227 / 227 | 41 / 44 / 44 | 124 / 127 / 127 | 10 / 21 | 502 |
| low | app-cold | 20/20 | 169 / 175 / 176 | 37 / 39 / 39 | never (20 of 20) | 3 / 4 | 406 |
| low | OS-cold | 10/10 | 221 / 251 / 251 | 41 / 43 / 43 | never (10 of 10) | 10 / 10 | 400 |

- The book opens on page 1 alone (single-page mode until the turns scenario switches),
  so each open sample is one page. Every record of every run reports a 2560 × 1440
  viewport: the probe window opens at its display's size, so the compositor's fullscreen
  does not resize it during the open.
- Of the 170 ms app-cold launch, about 3 ms is before `main`, 131 ms (p50) is `main` to
  the reader's creation, which covers GPUI, Wayland, the Vulkan device, the window and
  the book's open (not split further), and 37 ms the first readable preview. OS-cold adds
  about 7 ms before `main`, 40 ms to `main` → reader, where the program's own pages now
  fault in from disk, and 4 ms to the preview, which now reads the archive from disk.
- OS-cold here means the book and the program copy were dropped from the page cache with
  `posix_fadvise(DONTNEED)` and `fincore` reported 0 bytes resident for both before every
  OS-cold run (and the whole file resident before every app-cold run). Shared libraries
  (Mesa, Vulkan, Wayland, libc) stay warm because the desktop session maps them. A cold
  boot was not measured.

### Warm spread turns (`--probe turns:130`, facing pages, one turn a second)

Pooled over five runs per profile, 114 spread turns each; *Ready* and *Preview ready*
are the shares of spread turns whose spread was decoded before the turn (full within one
refresh of the first paint) and whose previews were (readable within one 60 Hz refresh).

| Profile | Spread turns | Full p50 / p95 / p99 / max (ms) | Readable p50 / p95 / p99 | Ready | Preview ready | Stale attached | Superseded dropped | Peak decode charge (cap) MiB | Peak RSS / PSS MiB |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| default | 570 | 157 / 322 / 452 / 578 | 39 / 120 / 190 | 0.2% | 4.4% | 0 | 0 | 346 (416) | 971 / 745 |
| low | 570 | never (570 of 570) | 40 / 107 / 155 | 0% | 0% | 0 | 0 | 154.5 (156) | 638 / 413 |

**Runs and load.** The reader is pinned to four cores and their SMT siblings, but other
work on the machine is not kept off them. The load average was 0.3–4 at the start of
most runs and 15–24 at the start of `turns-default-2`, `turns-low-2` and
`turns-default-3`. `turns-default-2` is the slow run: full p50 274 ms and 44 turns over
300 ms, against p50 150–163 ms, p95 188–191 ms and max 195–252 ms in the other four.
Without it, the default profile's spread turns are **p50 156, p95 189, p99 205, max
252 ms (456 turns)**: still a miss.

**Why the turns miss (default profile).** Short probe runs with other limits, and one
with temporary logging in the loader and the page paint (not committed), show where a
turn's time goes:

- With `--decode-cache-mib 600 --prefetch-mib 400`, the next spread's previews and
  details are decoded during the previous second; at the turn the loader has both
  details within 2 ms, attaches them before the first paint, and the following frame
  uploads the six level-1 tiles of each page: **full at 18–20 ms** on every turn of four
  20 s runs (five turns each). Over 60 s, one turn in three stays at 18 ms and the
  others take ≈ 85 ms, so even 600 MiB of decoded cache does not hold the forecast here.
- With the default limits, the first two turns hit the prefetched previews (readable in
  2 ms, full ≈ 95–100 ms) and every later one decodes its previews on demand (≈ 37 ms,
  or ≈ 75 ms when two decode in turn) before its details (full 120–190 ms).
  `--prefetch-mib 400` alone changes nothing (p50 154–157 against 154 ms, 45 turns per
  run, two runs each); `--decode-cache-mib 600` alone brings the previews back
  (readable 2 ms) but not the details (full 85–110 ms).

So the turn latency is bound by decoding the spread on demand, and readiness by the
decoded cache's capacity against 33 MiB detail pyramids. The fix belongs to the
prefetch and cache policy (keep the next spread's pyramids, or prefetch a level that fits
the viewport rather than the full-resolution pyramid), not to the reader's paint path.

**Readiness never counts the upload frame against a spread.** Even a spread whose detail
is resident has missing tiles in its first paint, because the page's sprites are made and
uploaded on the next frame. *Ready* therefore allows one refresh period; it is 0.2% by
that measure and would be 0% by first paint alone.

**Stale and superseded.** No run attached a frame for a replaced input. With one turn a
second no input was replaced before its frame arrived, so no frame was dropped either
(`superseded_frames` 0). The pages a turn moves out are painted 1,155 times per profile
under their old generation and never counted.

### At rest

The last 8 s of each turns run issue nothing; the probe's own timer sleeps through them.

| Profile | Paints at rest | CPU (6 s window) max | Context switches/s, all threads, max |
| --- | --- | --- | --- |
| default | 0 | 0.006% | 4.2 |
| low | 0 | 0.006% | 3.9 |

The reader paints nothing at rest and its CPU is a few microseconds a second, but its
threads still switch about four times a second. Per thread, over 6 s of a
separate default-profile run's rest: two threads named `blocking-1` and `blocking-2` wake
twice a second each (21.6 and 11.3 µs of CPU a second) and no other thread wakes. They are
the `blocking` 1.7.0 crate's pool, whose idle threads wait on a 500 ms timeout
(`blocking-1.7.0/src/lib.rs`, `wait_timeout(inner, 500 ms)`) and do not exit while the pool
is within its thread limit. **The "no timers at rest" gate misses** by those two waits;
which of the reader's dependencies first used the pool was not traced.

### Memory

- **Process tree.** `lt-app` reads a CBZ in-process: the tree had one process in every
  run. RSS peaked at 971 MiB in the default profile's turns runs (PSS 745 MiB) and 506 MiB
  in its opens; 638 MiB (PSS 413) with `--low-memory`. The series did not split RSS; a later
default-profile turns run on the same book and build peaked at 889 MiB, of which
**572 MiB anonymous** (decoded pages, buffers and heap), **313 MiB file-backed** and
3 MiB shared memory (PSS 663 MiB). The file-backed part is the 67 MiB program and the
shared libraries it maps, among them Mesa's GL driver (`libgallium`, `libEGL_mesa`),
which wgpu loads while it enumerates adapters although the reader renders through
Vulkan; other processes share most of it, which is the gap between RSS and PSS. The
budget's 900 MiB is RSS, so the default profile misses it by 71 MiB at its peak; by PSS
it would pass.
- **Reservations.** The decode service's charge (resident plus reserved bytes) peaked at
  346 MiB of its 416 MiB cap (default) and 154.5 of 156 MiB (low memory). The tracked
  atlas of a page peaked at 7 MiB, so a spread at most 14 MiB, against the 256 and 96 MiB
  caps: at 1440p a spread draws its pages from level 1 (994 × 1528), six 1 MiB sprites
  each.

### Smaller pages: 1800 × 2700

The same series on a book of 4.86 MP pages (`make-cbz.py --size 1800x2700`, 228 MiB,
sha256 `aeeed7ec…3c62`), same binary (sha256 `ac999654…`; the tree was dirty only by the
watcher's RSS split, committed with this report), 10 app-cold and 5 OS-cold opens and
three turns runs per profile, load average below 1.3 at every start:

| Profile | Exec → readable p95, app / OS (ms) | Open → readable p95, app / OS | Open → full p95, app / OS | Spread turns | Full p50 / p95 / p99 / max | Readable p50 / p95 | Ready | Preview ready | Peak RSS (anon / file) / PSS MiB |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| default | 188 / 234 | 33 / 38 | 106 / 112 | 342 | 69 / 141 / 151 / 159 | 2 / 33 | 49.4% | 81.0% | 960 (644 / 313) / 735 |
| low | 187 / 225 | 33 / 39 | 107 / 114 | 342 | 162 / 317 / 359 / 378 | 32 / 81 | 0% | 0% | 742 (425 / 313) / 516 |

- **The low-memory profile works on these pages**: the detail's scratch fits its 48 MiB cap,
  and every open passes, full viewport included. It still keeps nothing ahead: no turn's
  preview or detail was decoded before the turn.
- **The default profile keeps half the spreads ready** on smaller pages (49% ready, 81% of
  previews) but still misses the turn gate: p95 141 ms, p99 151 ms.
- RSS peaks at 960 MiB on these pages too, over 900 MiB.
- Stale attachments 0, superseded frames 0 and paints at rest 0 in all six turns runs.

## Not measured here

- **The reference machines** of PLAN §12: a 4-core iGPU laptop or Ryzen 5 5600G, an Apple
  M1 (Metal) and Windows (DirectX), and their 8 GiB low-memory configurations. These
  numbers come from a 16-core desktop CPU pinned to four cores and an integrated Radeon
  610M under a headless compositor; they are owed on macOS and Windows.
- **A cold boot**: shared libraries and the GPU driver stay warm in every OS-cold run.
- **Presentation**: times are paint starts on the UI thread. The compositor adds up to
  one refresh period before a frame is on screen.
- **The ZIP, tile and interactive rows** of PLAN §12 for this build. The 24k × 16k tiled
  TIFF and the pan/zoom gates were last measured in [the atlas budget
  report](../atlas-budget/README.md) (#33, #103), and the ZIP rows in spike C
  ([archives](../spikes/c-archives.md), [remote ZIP](../spikes/c-remote-zip.md));
  this change does not touch their code paths, and they were not repeated at `a98f454`.
- **Superseded frames under load.** One turn a second never replaced an input before its
  frame arrived; the dropping is covered by the test, not by these runs.

## How it is measured

### What the probe counts

`lt-app --probe turns:SECONDS` and `--probe open:SECONDS` (hidden options; see
[the atlas budget report](../atlas-budget/README.md#what-changed) for the probe itself)
drive the real reader through its own commands and write one JSON line per window per
second plus a summary.

- **Generations.** Every navigation input the reader queues starts a generation: its
  intent number. The reader tags each page it attaches with the generation its frame
  answers, and logs inputs, attachments and the frames it drops because a later input
  replaced them (`ReaderView::take_frame_log`). Each paint reports its page's tag, the
  long edge of the pixels it drew from and how many source pixels it spent per device
  pixel. `reader::probe::Sampler` folds these together.
- **Readable** is the paint by which every page of the newest generation was drawn
  with nothing uncovered from at least the decode service's 1024 px preview, or from all
  the pixels a smaller page has. **Full viewport** is the paint by which every page was
  drawn with every visible tile at the level the view needs, from native pixels or from
  a preview that is not magnified. For a spread both pages must get there: both-pages
  ready. A generation that a later input replaced, or that was still waiting when the
  run ended, after it was readable but before it was full is recorded with no full time
  and counts against the gate.
- **Stale and superseded.** Paints of an older generation, such as the pages a page move
  carries out, are never samples (`stale_paints`). A frame the reader attached although a
  later input had replaced it is a stale attachment, which must be zero. Frames the
  loader delivered for a replaced input and the reader dropped are counted
  (`superseded_frames`). `test:lt-app::reader_benchmark_counts_only_the_current_visible_generation`
  drives the shipping reader on a JPEG CBZ through an open, facing pages and two turns
  queued together, and holds these rules.
- **Clocks.** The open is timed from the reader's creation (the book being opened) and
  from the start of `main`; the session script records the Unix time just before it
  starts the program, so **exec → readable** adds the time before `main` (dynamic
  loading and the start of the runtime). A turn is timed from the moment the reader
  queued it. Times are paint starts on the UI thread; presentation adds up to one
  refresh period.
- **Ready.** A turn's next spread was ready when every page reached the full viewport
  within one 60 Hz refresh (20 ms with slack) of its first paint: the page's pixels were
  decoded before the turn and only the next frame's atlas uploads were left. A page whose
  detail is decoded after the turn takes a decode (85 ms or more here).
- **The turns scenario.** The reader opens the book, settles for 4 s, switches to facing
  pages (`page.mode.facing`, NeeView's `WidePage`), waits 2 s, then turns forward
  (`page.next`) once a second, back to the first page after the last spread
  (`page.first`, a jump, which is not a turn sample), and finally rests 10 s with nothing
  issued and the probe's own timer asleep. Paints in the last 8 s of the rest count as
  paints at rest.
- **Memory.** `treewatch.py` sums VmRSS and PSS over the process and every descendant
  every 0.5 s. During the rest it sums the on-CPU time (`schedstat`) and the voluntary
  and involuntary context switches of every thread over a 6 s window that starts 2 s into
  the rest. The probe reports the decode service's peak charge (resident plus reserved
  bytes) against its cap and each window's peak tracked atlas bytes.

### Setup

Pinned by `meta.json` and each run's `run.json` (kept with the raw records while this was
reviewed; `bench.sh` writes them again for every series).

| Item | Value |
| --- | --- |
| Build | `lt-app` release at `a98f454` (clean tree), sha256 `ac999654c57c…a1c1`, copied out of the shared target directory before the series |
| OS | Arch Linux, kernel 7.3.4-zen2 |
| CPU | AMD Ryzen 9 9950X3D (16 cores, 32 threads), 92 GiB; the reader pinned with `taskset` to cores 0–3 and their SMT siblings 16–19, as in the atlas runs |
| GPU and driver | Radeon 610M iGPU (RDNA2, PCI `1002:13c0`, `/dev/dri/renderD128`), amdgpu, Mesa 26.2.7 (RADV, `vulkan-radeon` 26.2.7); `libvulkan_radeon.so` mapped in the reader |
| Backend | GPUI 0.3.12 on wgpu (Vulkan), Wayland, in a private headless sway 1.12 (wlroots `gles2` renderer on the same iGPU) |
| Viewport | one fullscreen reader window on a 2560 × 1440 output at 60 Hz, scale 1 |
| Book | `make-cbz.py` defaults: 200 stored JPEG pages, 1988 × 3056, quality 90, seed 54; 272 MiB, 1.36 MiB a page, sha256 `bc99f7fb…56d4` (Pillow 11.3.0), on ext4 |
| Cache states | app-cold: a new process with a new, empty `HOME` (no library, settings or thumbnails), the book and program fully in the page cache; OS-cold: the same, with the book and program evicted first (0 bytes resident by `fincore`). One Mesa shader cache per series, filled by a discarded first launch per profile |
| Profiles | default (416 MiB decode allocation, 224 MiB decoded cache, 112 MiB prefetch, 256 MiB tracked atlas) and `--low-memory` (156, 84, 42 and 96 MiB: the 192 MiB host profile) |
| Isolation | `reader-session.sh`: a private `XDG_RUNTIME_DIR` and `HOME`, an empty environment plus an allow-list, and the reader's `/proc/<pid>/environ` and window placement checked against its own sway before a run counts. Nothing appeared on the user's screens. |

Order: one discarded prime launch per profile, then 20 rounds of an app-cold open per
profile, the first 10 also with an OS-cold open per profile, then five rounds of a turns
run per profile, the profiles alternating which goes first each round (ABBA).

## Reproduce

```sh
cargo build --release --locked -p lt-app
uv run --script docs/reader-benchmark/make-cbz.py target/reader-bench/bench-200.cbz
docs/reader-benchmark/bench.sh /dev/dri/renderD128 0x13c0 2560x1440 \
  target/reader-bench/series target/reader-bench/bench-200.cbz
```

The book must be on a disk filesystem, not tmpfs, for the OS-cold runs; `bench.sh`
refuses tmpfs. `RENDER_NODE` and `DEVICE_ID` name the GPU (`/sys/class/drm/renderD*/device/uevent`
gives the PCI ID). `OPEN_RUNS`, `COLD_RUNS`, `TURN_RUNS` and `TURN_SECONDS` size the
series (defaults 20, 10, 5 and 130); `PIN` sets the CPU list. The series writes
`summary.md` and `summary.json`; `summarize.py OUT_DIR` rebuilds them from the raw
records. The smaller-page series above is the same command with
`make-cbz.py --size 1800x2700`, `OPEN_RUNS=10 COLD_RUNS=5 TURN_RUNS=3`.

A single run, for a look at the reader or a quick check:

```sh
MEMWATCH=docs/reader-benchmark/treewatch.py MEMWATCH_INTERVAL=0.5 PROBE_OUT=/tmp/run/probe.jsonl \
  SHOT_AT=3 docs/atlas-budget/reader-session.sh /dev/dri/renderD128 0x13c0 2560x1440 1 /tmp/run -- \
  target/release/lt-app target/reader-bench/bench-200.cbz --probe turns:60 \
  --probe-out /tmp/run/probe.jsonl [--low-memory]
```

The reader-level rules are held by `cargo nextest run -p lt-app -E
'test(reader_benchmark_counts_only_the_current_visible_generation)'` and the sampler's
own tests in `lt-ui` (`reader::probe::sampler`).
