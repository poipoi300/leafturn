# Spike E · Media path

**Outcome: pass on every §13 criterion, on this machine. FFmpeg driven directly is the backend.** All three
candidates play 1080p30 with audio for ten minutes inside §12 while the UI scrolls and a settings panel
opens, never show a stale frame after a newer seek, and play archive members. They differ in what they cost
and in how well they fit the contracts. Only FFmpeg and GStreamer let the host own the clock. libmpv cannot,
seeks about 17 times slower on a clean 1080p clip and 3 times slower on 4K30 (where its p95 of 356 ms is
just over the 350 ms line), fails 4K60 in a window, and costs up to twice the CPU. FFmpeg does it with the least CPU, builds LGPL-only (measured: the
whole suite passes against it) and opens all six container families; GStreamer cannot open ASF or WMV
without `gst-plugins-ugly`. Three limits stand: the numbers come from a 16-core desktop pinned to four
cores, not the §12 reference machines; the test content is synthetic; and macOS and Windows were not run.

## Question

Which media backend can play NeeView's video and animation workloads through Leafturn's provider and
renderer contracts, and what does it cost? The contracts are PLAN §6.5's `lt:stream@1` (a host-owned
clock with audio as master, a three-slot BGRA frame queue, late frames dropped, seeks flushed) and §5.4's
CPU BGRA path into GPUI's sprite atlas. The candidates are the three PLAN §7 names: libmpv's software
render API, a GStreamer pipeline ending in `appsink`s, and FFmpeg driven directly. The decision informs
the media pack's backend, the licence-clean build flags, where hardware decode fits, and the CPU-path
resolution ceiling (PLAN §13, spike E).

## What was built

| Piece | Where | Notes |
| --- | --- | --- |
| Protocol draft | [`crates/lt-format-api/src/stream`](../../crates/lt-format-api/src/stream) | `lt:stream@1` messages, the BGRA slot arena (sealed memfd, 64-byte rows, page-aligned slots), the PCM ring (single-producer single-consumer records of generation, frame count, pts and samples), the conformance picture (a 24-bit frame counter and a flash in the pixels) |
| Clock and scheduler | [`crates/lt-sched/src/media.rs`](../../crates/lt-sched/src/media.rs) | pure, driven by caller-supplied time: `MediaClock` (audio-following with smoothing, steps over 100 ms errors), `FrameScheduler` (newest due frame shows, older due frames drop, a seek flushes and refuses older generations) |
| Host session | [`crates/lt-format-host/src/stream.rs`](../../crates/lt-format-host/src/stream.rs) | supervised worker, slot ownership, reader thread, PCM pump that makes the sink the master clock, seek and track generations, kills a worker that breaks the protocol; `PulseSink`, `CaptureSink`, `ClockedSink`, and an in-process scripted worker for tests |
| Worker runtime | [`workers/lt-media-worker`](../../workers/lt-media-worker) | the protocol loop, `Output` (slot ownership and generation filtering that every backend gets for free), the synthetic backend, and the three backends behind cargo features |
| Backends | `src/ffmpeg*`, `src/gstreamer*`, `src/mpv*` in the worker | written by three parallel forks against one shared conformance suite |
| Conformance suite | [`workers/lt-media-worker/tests`](../../workers/lt-media-worker/tests) | 12 behaviours expanded per backend: six container families open, frames in order with the right tone, exact seeks, a seek storm never shows a stale picture, tracks and subtitles switch, archive members play in place, bad sources fail typed, scaling into the box, end of stream, pause and resume, workers exit |
| Fixtures | [`providers/media-fixtures`](../../providers/media-fixtures) | clips for MP4, MKV, MOV, AVI, ASF and WMV from `ffmpeg` lavfi sources; stored and deflated ZIP members |
| Presentation | [`crates/lt-ui/src/video.rs`](../../crates/lt-ui/src/video.rs), [`media_probe.rs`](../../crates/lt-ui/src/media_probe.rs), [`crates/lt-app/src/bin/lt-media-probe.rs`](../../crates/lt-app/src/bin/lt-media-probe.rs) | a GPUI view that copies each presented slot into a `RenderImage`, paints it and drops the previous one; a window with a scrolling list and a settings panel on a timer; one JSON record per second |
| Harness | [`spikes/e-media`](../../spikes/e-media) | the `e-media` command: playback, seeks, storms, A/V sync, container matrix, process sampling, and the two scripts that run everything in a private headless sway with a null audio sink |


## The `lt:stream@1` draft, and where it departs from PLAN §6.5

PLAN §6.5 sketches the protocol as `Bind{w,h,format,colorspace,max_fps}` → `Bound{buffers: 3}`, then
`Play | Pause | Seek | SetRate`, `FrameReady{buffer, pts}`, `Release{buffer}` and PCM in a ring. The
draft implements that shape and changes the following. The WIT is not involved: `lt:stream@1` is a socket
protocol (PLAN's own words) and shared memory plus unsolicited events do not map onto WIT resources.

| Change | Why |
| --- | --- |
| **One worker process and one socket per stream**, no `StreamId`. Messages are the `lt:format` framing (length, version, postcard) with `SCM_RIGHTS` for the source, the arena and the ring | Supervision, kill and restart stay per stream; `lt:format` `probe`/`open` on the same worker is **not wired**, so a `.mp4` does not yet become a video page through `lt:format` (follow-up) |
| **Generation on every frame and audio record.** The host assigns a strictly increasing generation to each `Seek` and `SelectTrack`; frames, PCM records, cues and `Ended` carry the generation that produced them | "Stale frames never overwrite a newer seek" must hold whatever a library does. The host drops and releases any frame of an older generation; the worker runtime refuses to *send* one. Both layers are tested |
| **Slot ownership by message**: the worker owns a slot until `FrameReady`, the host until `Release`. The host checks the slot, the generation and the picture size against the arena layout on every frame and kills a worker that breaks them | No atomics in shared pixel memory; a misbehaving worker can tear pixels but nothing else |
| **`Bind` carries `StreamCaps{max_width, max_height, max_fps, audio, audio_lead_ms, clock}`** instead of `w,h,format,colorspace`. Pixels are always BGRA8 with alpha 255; the worker fits the picture inside the box, never enlarges it, and the host scales at paint. Colourspace is **not** negotiated (the backends' default conversions apply) | Above 1080p "the worker scales during decode" is PLAN's rule; colour handling is a follow-up |
| **PCM ring records** (`generation`, `frames`, `pts_us`, samples) instead of a bare ring; the worker writes ahead of the host's consumption by at most `audio_lead_ms` | The host drops records of older generations and needs each chunk's media time to set the clock |
| **`ClockMaster::Worker` and `StreamWorker::Clock`** (new) | libmpv's render API is video only; its audio goes to mpv's own output, so the host cannot own the clock. The host follows the worker's reported position instead. This is a deviation from "host owns the clock" and is the main finding about libmpv |
| `Flushed{generation}` (new) | acknowledges that the worker adopted the seek's generation (it is not a statement that the flush has finished downstream); the host uses it for latency accounting |
| `FlushComplete{generation}` (FFmpeg, wire revision 2) | the demuxer has completed the seek and every running video, audio and subtitle decoder has cleared its old state. Superseded seeks may be coalesced |
| `AudioEnded{generation}` (new) | the worker has delivered the last PCM record of the generation. Without it a host that waits on audio to start the clock stalls on a clip whose audio is shorter than its video |
| `AudioGap{generation}` (FFmpeg, wire revision 3) | a full video packet queue can prevent the demuxer from finding further PCM or EOF for an audio track of unknown duration. The host may advance on monotonic time for this generation. Subsequent PCM still drives the clock |
| `SelectTrack`, `Subtitle{start,end,text}`, `Stats` (new) | track switching, host-painted subtitle cues, diagnostics |

Not implemented: `SetRate` for streams with audio (the host clock scales, but no backend resamples audio),
hardware decode (FFmpeg has a `HwPolicy::Software` seam only), bitmap subtitles, colourspace, HDR, rotation
metadata, a Windows or macOS transport (the arena and ring are `memfd`/`mmap`; `lt-format-api::stream` is
`cfg(unix)`, the worker and host are Linux-only like spike D's).


## Setup

All numbers are **measured** unless a sentence says **assumed**.

| Item | Value |
| --- | --- |
| Leafturn | branch `spike/e-media`. The gate and first-pass binaries were built at `6150133`; the follow-up and windowed-4K binaries at `e9fa101` (same code plus the mid-frame seeks, the noise option and `memsummary`) |
| Toolchain, libraries | Rust 1.100.0, release profile. FFmpeg 9.0.2 (libavcodec 63.1.102) through `ffmpeg-next` 9.1.0; GStreamer 1.28.9 (base, good, libav; no ugly, no bad) through `gstreamer` 0.25.4; libmpv 0.42.0 through `libmpv2-sys` 4.0.1; libpulse 17.0 |
| CPU | AMD Ryzen 9 9950X3D, 16 cores / 32 threads, up to 5.76 GHz |
| RAM, OS | 92 GiB; Arch Linux, kernel 7.3.4-zen2-2-zen |
| GPU, driver | The windowed runs render on the Radeon 610M iGPU (RADV, Mesa 26.2.7, `/dev/dri/renderD129`, GPUI pinned with `ZED_DEVICE_ID=0x13c0`); an RTX 5090 (620.70.06) is also in the machine and was not used |
| Window system | headless sway 1.12 (wlroots `gles2`), Wayland, one output: 2560×1440@60 Hz for the gate, 3840×2160@60 Hz for the 4K runs. The window is full-screen on that output. There is no physical display, so display latency is not in any number |
| Audio | PipeWire 1.6.11 with its PulseAudio server. A null sink `agent-test` (48 kHz stereo) took every stream; the harness records its monitor source |
| CPU budget | windowed runs: `taskset -c 0-3,16-19` on the probe and its worker, four cores and their SMT siblings, after spike B's approximation of PLAN §12's 4-core reference. Window-less runs pin only the worker (`StreamSpec.cpus`) and also run unpinned. This CPU's single-thread speed is roughly twice a Ryzen 5 5600G's (**assumed**, spike B's estimate) |
| Machine load | 1-minute load average during the gate pass: median 1.3, p95 2.9, max 5.0; during the follow-up pass: median 1.8, p95 6.1, max 10.2 (the clip encodes and the matrix). Other agents shared the machine. Per-5-s samples are in `data/load-*.txt.gz` |
| Content | Every clip is generated by `ffmpeg` lavfi (`testsrc2` plus the frame counter and flash, a tone with a click each second) into tmpfs, so every run is **page-cache warm and not OS-cold**. The clean clips decode far faster than real footage, so the CPU ceilings were repeated on noisy clips: 1080p30 at 30.6 Mbps, 4K30 at 47.1 Mbps, 4K60 at 34.3 Mbps (x264 `crf` 22–24 with temporal noise, one audio track). Real 4K footage at those bitrates would still differ |
| Runs | one 10-minute run per backend for the gate; one run per cell elsewhere. Nothing was repeated, so there are no variances; the 100-seek and 200-seek samples give distributions |

Commands (all in [`spikes/e-media/scripts`](../../spikes/e-media/scripts)): `run-suite.sh` (matrix, seeks, storms, archive, easy-clip
ceilings, the windowed gate), `run-followup.sh` (the repeat with mid-frame seeks and the noisy clips),
`run-4k-gui.sh` (windowed 4K); `headless-session.sh` is the private sway and null-sink wrapper they share.
Raw per-second records, process samples, click logs, the seek and storm results and one screenshot per
backend are in [`e-media/data/`](e-media/data/) (gzipped where large). Coverage of the branch's changed
lines against `origin/main`, from the push-stage gate: 93% of 10,962 lines (the 90% gate passes).

**Isolation.** Every window ran in a private headless sway started by `headless-session.sh`: a private
`XDG_RUNTIME_DIR`, an allow-listed environment for the command, its `/proc/<pid>/environ` and its window
checked against that sway before the run was trusted. Audio went only to `agent-test`:
`e-media check-audio` listed every playback stream of the command's process tree through `pactl` at the
start and again before teardown and required each to sit on that sink (`audio-check*.json` in the data;
one stream, on `agent-test`, in every run). Nothing appeared on the user's screens or played on a speaker.
The runs in `data/` predate two hardening steps added after review, which the script now applies: the sink
must be a null sink (`e-media check-sink`: PipeWire's `support.null-audio-sink` or PulseAudio's
`module-null-sink`; `agent-test` was confirmed to be one, and the first HDMI device refused), and the same
check repeats every 2 s during the run and kills the command if a stream leaves the sink. A subsequent
hardening pass (issue #12) replaced the ambient audio server with a private PipeWire/PulseAudio server
started per run inside the test's own `XDG_RUNTIME_DIR` (`spikes/e-media/scripts/private-audio.sh` and
`lt_format_host::stream::pulse::PrivateAudioServer`), loading zero hardware SPA libraries or D-Bus access
and pairing it with a stateless, hardware-disabled policy-only WirePlumber profile so dynamic streams link
only to the virtual `agent-test` sink; `e-media check-sink` and `check-audio` also reject any server that
exposes a non-null sink, closing both the 2 s guard window and any forwarding-sink risk (requires
`pipewire`, `wireplumber` and `pactl` on Linux).
The check exists because **PipeWire plays a stream addressed to a missing sink on its default sink**, which
was measured here with 0.2 s of silence: `PulseSink` therefore refuses a sink the server does not list.

## Pass criteria (PLAN §13 spike E, with §12 for the numbers)

| # | Criterion | Threshold, statistic |
| --- | --- | --- |
| E1 | 1080p30 + audio for 10 minutes while the UI scrolls and a settings panel opens | due-frame drops < 1%; p95 A/V offset ≤ 50 ms |
| E2 | seek on a local indexed file | p95 ≤ 350 ms |
| E3 | stale frames never overwrite a newer seek | zero shown after a newer seek, in a seek storm |
| E4 | an archive-member path works | a stored and a deflated ZIP member play and seek |
| E5 | media backend chosen | a decision with evidence |
| E6 | host-owned clock, bounded frame queue, CPU BGRA frames through the atlas (the brief's question) | what each backend can and cannot do |
| E7 | CPU-path ceiling: 4K30 and 4K60 | PLAN: 4K60 is a fast-path goal only |

**Definitions.** *Due-frame drop*: the scheduler's late drops over frames that came due; independently,
*missing* counts gaps in the frame counter read from the pictures' pixels, so a frame lost anywhere shows
up. *A/V offset*: when each flash frame was handed to GPUI's `paint_image` minus when its click was heard on
the null sink's monitor, both on `CLOCK_MONOTONIC`, flashes matched to the nearest click within 400 ms.
It excludes the display's own latency, **assumed** to be at most two frames (33 ms) on a 60 Hz output.
*Lateness*: the host clock minus the frame's timestamp at the moment it was handed to the presenter. *Seek
latency*: from the `seek` call to the first picture of the new generation reaching the presenter, polled at
1 ms. *Exact*: the first picture is the frame covering the target (the first frame at or after it for
libmpv, see below).

The FFmpeg seek command also times host receipt of `FlushComplete` from the issue time of the
same generation. The `flush_complete_ms` distribution must cover every seek and its nearest-rank
p95 must be ≤ 350 ms (PLAN §13, E2). A missing sample, empty run or over-budget p95 fails the
command. `flush_ms` still measures generation adoption for all backends. Completion covers stale
worker packets and decoder state. Audio-device drain and presentation are separate events.

A follow-up run on a generated, indexed 12 s 1080p30 MP4 with one audio track (100 exact seeks,
seed 3, 25 ms settle, null sink, debug build) measured p95 **0.099 ms** to adopt the generation,
**2.363 ms** to complete the flush, and **11.661 ms** to present the first picture. All 100 seeks
landed on the target frame. [Raw seek output](e-media/data/rerun-after-review/ffmpeg/flush-completion.json).

To reproduce with debug binaries on `PATH` and `PULSE_SINK` pointing to the test null sink:

```sh
clip=$(e-media clips --dir "$TMPDIR" --seconds 12 --gop 60 --audio 1 | jq -r .clip)
e-media seek --worker "$(command -v lt-media-worker)" --backend ffmpeg --clip "$clip" \
  --seed 3 --count 100 --settle-ms 25 --sink "$PULSE_SINK"
```

## Results

### E1 · The gate: 1080p30 with audio, 10 minutes, UI load, four cores, 2560×1440 window

| | FFmpeg | GStreamer | libmpv |
| --- | --- | --- | --- |
| Frames shown / expected | 17,997 / 18,000 | 17,998 / 18,000 | 17,999 / 18,000 |
| Missing (counter gaps) | 1 | 0 | 1 |
| **Due-frame drops** (scheduler) | **0.017%** | **0.011%** | **0.006%** |
| Flash/click pairs matched | 599 / 599 | 599 / 599 | 599 / 600 |
| **\|A/V offset\| p50 / p95 / max** (ms) | **4.9 / 12.5 / 18.5** | **4.7 / 11.7 / 15.3** | **4.4 / 10.2 / 15.0** |
| Lateness p95 / max (ms) | 15.3 / 61 | 15.3 / 35 | 40.4 / 47 (see note) |
| GPUI `draw`, worst second's p95 (ms) | 2.14 | 2.31 | 1.99 |
| GPUI `present`, worst second's p95 (ms) | 0.64 | 0.64 | 0.75 |
| Present intervals over two refresh periods | 0 / 37,326 | 0 / 37,308 | 0 / 37,327 |
| Copy of a slot into a `RenderImage`, p50 / worst second's p95 (ms) | 0.31 / 1.34 | 0.38 / 1.34 | 0.30 / 1.01 |
| CPU, app + worker (cores) | **0.157** (0.078 + 0.079) | 0.189 (0.085 + 0.104) | 0.295 (0.075 + 0.220) |
| Peak resident, app + worker (MiB) | 387 | 471 | 409 |
| Settings panel opened | 75 times | 75 times | 75 times |

All three pass E1 by a wide margin. Lateness for FFmpeg and GStreamer is the 60 Hz polling grid (about 8
ms on average, up to 16.7). libmpv's 40 ms is by construction: the host follows mpv's clock while mpv
labels a frame with the position read just before it renders, one frame behind, so lateness says nothing
about mpv's real sync, which the click measurement does: 10.2 ms. Adding the assumed 33 ms of display
latency to the worst p95 (12.5 ms) gives about 46 ms, under the 50 ms line but not by much; that sum is not
measured. Copy bandwidth at 1080p30: 8.3 MB per frame, 249 MB/s for the shared-memory-to-`RenderImage`
copy, about three times that through GPUI's own two copies (spike B, **not re-measured here**).

### E2 and E3 · Seeks and stale frames (1080p30, GOP 60, mid-frame targets, 100 seeks, 300 ms settle between)

| | FFmpeg | GStreamer | libmpv |
| --- | --- | --- | --- |
| Seek latency, four cores: p50 / p95 / max (ms) | 10.0 / 15.3 / 16.1 | 9.7 / 16.5 / 18.2 | 264.0 / 265.1 / 268.2 |
| Seek latency, unpinned: p50 / p95 / max (ms) | 9.1 / 14.4 / 15.1 | 10.7 / 14.8 / 15.6 | 263.9 / 268.1 / 269.0 |
| Lands on the frame covering the target | 100 / 100, both | 100 / 100, both | 0 / 100 (first frame at or after: one frame later) |
| Generation acknowledged by the worker (ms, p95) | 0.05 | not recorded separately | not recorded separately |
| Stored ZIP member, 30 seeks: p95 (ms), exact | 14.0, 30 / 30 | 17.1, 30 / 30 | 264.9, 0 / 30 |
| Deflated ZIP member (spooled), 30 seeks: p95 (ms), exact | 14.7, 30 / 30 | 16.9, 30 / 30 | 264.3, 0 / 30 |
| **Storm**, first run (random targets, 4 s acceptance window): 200 seeks 8 ms apart; pictures shown while it ran, violations, settled on the target | 34, **0**, yes | 18, **0**, yes | 0, 0, one frame late |
| **Storm**, rerun after review (disjoint one-second windows, `data/rerun-after-review/`): pictures shown, violations, final frame (target 463) and its generation (last seek 200) | 30, **0**, 463, 200 | 14, **0**, 463, 200 | 0, 0, 464, 200 |

Seeks on the noisy clips, where decoding up to a keyframe interval is real work (60 seeks, four cores,
`data/hardseek/`; p50 / p95 / max in ms):

| Clip (keyframe interval) | FFmpeg | GStreamer | libmpv |
| --- | --- | --- | --- |
| 1080p30, 31 Mbps (60 frames) | 30.5 / 43.3 / 53.8 | 27.9 / 40.9 / 50.0 | 272.9 / 290.7 / 302.2 |
| 4K30, 47 Mbps (60 frames) | 72.6 / 117.4 / 119.5 | 72.0 / 81.5 / 127.4 | 303.8 / **355.8** / 373.1 |
| 4K60, 34 Mbps (120 frames) | 47.5 / 64.3 / 87.9 | 51.8 / 66.3 / 71.2 | 265.5 / 283.1 / 305.2 |

FFmpeg and GStreamer landed on the covering frame 60 / 60 times in every row; libmpv on the frame after,
60 / 60 times.

E2 passes at 1080p for all three. The 15 ms figures above are small because the clean clips decode
cheaply. On the noisy clips FFmpeg and GStreamer stay under 120 ms even at 4K, and **libmpv misses the line
at 4K30 by 6 ms** (p95 355.8 ms, max 373). Its 264 ms floor is almost constant, which says it is a wait,
not decoding: its first frame after a seek is held until its display time, so the margin shrinks as decode
cost grows. E3: during the storm the host's queue was flushed at every seek and the worker filtered by generation, so
no picture of an older seek was ever shown by any backend. The host tests drive stale frames from a
scripted worker, and the GStreamer fork checked that its gate's test fails when the guard is removed.
libmpv showed nothing during the storm because each seek takes 264 ms and the
next arrived 8 ms later; it landed on the last target one frame after, as above.
**What the storm proves, and what it does not.** The first run accepted a picture up to four seconds after
the target, so a nearby stale picture relabelled with the current generation could have passed. The rerun
gives each seek its own slot of the clip (visited in a seeded order), accepts one second, and records the
final frame and its generation. For libmpv that means *no picture of any seek was shown during the
storm*, so the storm says nothing about libmpv's stale-frame behaviour beyond the final landing; its
guarantee rests on the generation gate and the host's tests. For FFmpeg and GStreamer the storm shows that
every shown picture carried the latest generation and came from its own second of the clip.

The first pass aimed seeks at frame starts rounded down to the microsecond; GStreamer reads a target
just before a frame start as the previous frame, so it scored 26 / 100 and the storm reported 14
off-by-one "violations" (`data/firstpass/gstreamer/`). That was the harness: the follow-up aims at the
middle of a frame, and all backends' results above use it. **A related timeline caveat**: in the AVI, ASF
and WMV test files FFmpeg and GStreamer land on frame 59 for a target inside frame 60 and libmpv on 60,
because the muxer put each video frame's timestamp one frame (AVI) or about 43 ms (ASF) later than the
counter assumes. The three disagree about nothing; the fixture's timeline is shifted. It is ±1 frame.

### E4 · Archive members

A stored ZIP member is read in place as a span of the archive file (`lt_source::Window` semantics, a
descriptor plus a range handed to the worker); a deflated member is decompressed once into an anonymous
file. Both play and seek on all three backends (rows above); playback over 20 s of a 1080p clip showed
600 of 600 frames (FFmpeg, GStreamer) and 593 with one missing (libmpv, which starts about 200 ms after
`play`), at 0.09, 0.11 and 0.22 CPU cores. The ZIP side is spike C's `lt-provider-zip`; the adapter to `lt_source::ByteSource` that spike D
listed as a follow-up is exercised through `media-fixtures::archive` and is still not in `lt-format-host`.

### E6 · What each backend can do behind the contracts

| Contract rule | FFmpeg | GStreamer | libmpv |
| --- | --- | --- | --- |
| Host owns the clock, audio is master | **yes**: the worker writes PCM to the ring and the host's sink paces it | **yes**, through an audio `appsink` | **no.** The render API is video only; mpv plays its own audio (`ao=null` by default, `pulse` to a named device only when asked) and the host follows its reported position (`ClockMaster::Worker`) |
| Bounded frame queue, late frames dropped by the host | yes | yes | yes, but timing is mpv's; frames are labelled one frame behind |
| Seek flushes; stale frames never shown | yes: one request restarts the demuxer; generation on every output | yes: sinks gated until the `FLUSH_STOP` with the seek's seqnum | yes: a frame is new only after mpv's seek event |
| CPU BGRA with alpha 255 | swscale to BGRA | `videoconvertscale` | `bgr0` with the pad byte forced to 255: 0.10 ms per 1080p frame, 0.41 ms per 4K frame |
| Fit inside the box, never enlarge | yes | yes | yes |
| `max_fps` thinning in the worker | yes | yes (`videorate`) | **no** |
| Audio track and subtitle selection, text cues | yes; video track switching no | yes; track change rebuilds the pipeline | yes via `aid`/`sid`; video track switching no |
| `SetRate` with audio | no | no | `speed` exists but the protocol does not use it |
| Source without paths (archive member, span) | custom AVIO | `appsrc` in random-access mode | `stream_cb`, hand-declared FFI (the sys crate lacks it) |
| Start to a bound stream, then `play` to the first picture (matrix, 640×360) | 36–44 ms, then 3–4 ms | 54–69 ms warm, then under 1 ms; **629 ms for the first start with a cold plugin registry** | 39–61 ms (one run 250 ms), then about 200 ms |
| Code | 2.6 kLOC with tests | 3.2 kLOC | 2.4 kLOC |

**libmpv's audio tap experiment** (the libmpv fork's time-boxed attempt to get PCM into the ring and so
make mpv host-clocked): `ao=pcm` into a pipe with `ao-pcm-waveheader=no` plus the global `untimed`
option makes mpv pull-driven: a 10 s clip played in 10.0 s, 5.0 s and 16.0 s against consumers at 1×, 2×
and 0.6× real time with mpv's `avsync` steady near −30 ms. It was not built, for two reasons: the pipe has
no markers, so PCM from before a seek cannot be told from new PCM within one pipe buffer (21 ms at the
4 KiB minimum, 340 ms by default), and frame timestamps are good to only a frame around seeks, which
becomes a direct A/V error once the host clock rules. A tap mode is plausible with a 4 KiB pipe and exact
per-frame timestamps; mpv does not provide the latter today.

### E7 · CPU-path ceilings

Window-less (a presenter polling at 60 Hz and copying each picture; worker pinned to four cores or free),
noisy clips, 30 s each; the table shows the pinned run, the unpinned one is within 10% except where noted
(`data/followup/`). CPU is app plus worker, in cores.

| Clip → box | FFmpeg: cores / RSS MiB / late drops | GStreamer | libmpv |
| --- | --- | --- | --- |
| 1080p30 → 1080p | 0.38 / 235 / 0 | 0.40 / 295 / 0 | 0.50 / 222 / 1 |
| 4K30 → 4K | 0.60 / 577 / 0 | 0.79 / 847 / 0 | 1.30 / 599 / 1 |
| 4K30 → 1080p (worker scales) | 0.61 / 416 / 0 | 1.24 / 636 / 0 | 0.91 / 434 / 1 |
| 4K60 → 4K | 0.69 / 566 / 1 | 1.01 / 818 / 0 | 1.99 / 585 / 2 |
| 4K60 → 1080p (worker scales) | 0.70 / 402 / 1 | 1.92 / 606 / 0 | 1.23 / 422 / 2 |

(Drops are per 900 or 1,800 frames.) With a window, on a 3840×2160 output, the box at full 4K, the UI load
and four cores, 50 s each, which adds the copy into a `RenderImage` (33 MiB per frame, p50 2.4 ms) and
GPUI's upload:

| | FFmpeg 4K30 | FFmpeg 4K60 | GStreamer 4K30 | GStreamer 4K60 | libmpv 4K30 | libmpv 4K60 |
| --- | --- | --- | --- | --- | --- | --- |
| Frames shown (50 s) | 1,503 | 3,009 | 1,504 | 3,018 | 1,497 | **2,046 of ~3,000** |
| Missing | 1 | 8 | 0 | 8 | 1 | **952** |
| Due-frame drops | 0.20% | 0.33% | 0.13% | 0.33% | 0.07% | **26.4%** |
| `draw` p95, worst second (ms) | 6.3 | 10.1 | 7.6 | 10.7 | 6.6 | 11.5 |
| `present` p95, worst second (ms) | 3.6 | 4.0 | 4.5 | 4.7 | 3.9 | **18.3** |
| Intervals over two refresh periods | 2 / 3,113 | 0 / 3,120 | 2 / 3,117 | 0 / 3,133 | 3 / 3,111 | **376 / 2,605** |
| CPU cores / peak RSS MiB | 0.88 / 830 | 1.20 / 817 | 1.16 / 1,102 | 1.90 / 1,066 | 1.65 / 865 | 2.91 / 852 |

On this machine the CPU path carries 4K30 on every backend and 4K60 on FFmpeg and GStreamer with 0.3%
drops, but 4K60 leaves `draw` at 10 ms of a 16.7 ms frame on the foreground thread, and libmpv cannot
hold it. The reference machines are **assumed** about twice as slow per thread, which would put `draw` past
the frame period: 4K60 is a strong-desktop result, not a promise, as PLAN §12 says. Scaling a 4K source to
the window's size costs the worker no more than native 4K for FFmpeg (0.61 against 0.60 cores) and cuts the
host's copy from 1.7–2.1 ms to 0.3–0.4 ms, so PLAN's rule of scaling in the worker stays right.

## Codec and licence matrix

Only what this machine can show is marked **measured**; everything else is **assumed** from upstream
documentation and must be reviewed per release channel (PLAN §11). None of it is legal advice.

### What each backend is, licence-wise

| | FFmpeg, direct | GStreamer, `appsink` | libmpv, software render API |
| --- | --- | --- | --- |
| Core licence | LGPL-2.1+; `--enable-gpl` (libx264, libx265, xvid, zimg, vidstab, …) makes it GPL, `--enable-version3` makes it (L)GPLv3, `--enable-nonfree` (libfdk-aac) makes it unredistributable (assumed, [FFmpeg LICENSE](https://ffmpeg.org/doxygen/8.0/md_LICENSE.html)) | LGPL-2.1+ core and plugins; `gst-plugins-ugly` and parts of `-bad` carry patent or GPL exposure (assumed). **Measured:** `isomp4`, `matroska`, `avi`, `libav`, `playback`, `app`, `audioconvert`, `audioresample`, `videoconvertscale`, `subparse` all report `License: LGPL` | GPL-2.0+ by default; `-Dgpl=false` builds an LGPL-2.1+ libmpv, best with `-Dcplayer=false`, and loses some features; the mpv Copyright file says the switch alone is not a licence grant and that linked libraries (a GPL FFmpeg) still decide the result (assumed, [mpv Copyright](https://raw.githubusercontent.com/mpv-player/mpv/master/Copyright)) |
| This machine's build | **Measured:** Arch `ffmpeg 9.0.2` is `--enable-gpl --enable-version3` with libx264, libx265 and more: GPLv3, not redistributable inside an MIT/Apache app | **Measured:** Arch `gstreamer 1.28.9` with base, good and libav; `gst-libav` is only as clean as the FFmpeg it wraps | **Measured:** Arch `mpv 0.42.0` lists the `gpl` feature: GPL |
| Rust binding | `ffmpeg-next`, `ffmpeg-sys-next`: WTFPL | `gstreamer*` crates: MIT OR Apache-2.0 | `libmpv2-sys`: LGPL-2.1 (and it lacks `stream_cb`, declared by hand) |
| Binding vs `deny.toml` | per-crate exception for WTFPL | passes as is | per-crate exception for LGPL-2.1; replaceable by a short hand-written FFI |
| LGPL build **measured here** | **Yes.** FFmpeg 9.0.2 from source with `--disable-gpl --disable-nonfree --disable-version3 --disable-everything --disable-autodetect --disable-x86asm --enable-shared` plus the decoders (h264, hevc, mpeg4, msmpeg4v1-3, wmv1-3, vc1, vp8, vp9, aac, mp3, opus, vorbis, flac, ac3, eac3, wmav1, wmav2, wmapro, pcm, subrip, ass, ssa, movtext, webvtt), demuxers (mov, matroska, avi, asf, …), parsers and the `scale`, `aresample` and `format` filters ("License: LGPL version 2.1 or later"). The backend passes **all 12 conformance tests against it unchanged**. Its libraries total 9.7 MB (libavcodec 6.3 MB) against 20.9 MB for the system libavcodec. It was built without `nasm`, so its speed was not measured | Not built. A build of base, good and libav against an LGPL FFmpeg is the assumed route | Not built. Needs `-Dgpl=false` and an LGPL FFmpeg |
| Footprint | the smallest: libraries only, no plugin registry | GLib, GObject and the plugin set; **measured** first start 629 ms with a cold registry against 54–86 ms warm | libmpv with its option, property and event machinery; **measured** about 260 ms from `play` to a first picture with a worker-clock wait |

The first LGPL run failed one test because I had spelled the subtitle decoder `mov_text` in the configure
line; FFmpeg's component is `movtext`, so MP4 text subtitles had no decoder. The corrected build passes.

### The six container families (measured: system builds, 640×360 30 fps clips, two audio tracks, SubRip or `mov_text`)

| Container (codecs in the clip) | FFmpeg | GStreamer | libmpv |
| --- | --- | --- | --- |
| MP4 (H.264, AAC) | opens, exact seek | opens, exact seek | opens, lands one frame after |
| MKV (H.264, Opus) | opens, exact seek | opens, exact seek | opens, lands one frame after |
| MOV (H.264, AAC) | opens, exact seek | opens, exact seek | opens, lands one frame after |
| AVI (MPEG-4 part 2, MP3) | opens; fixture timeline off by one | opens; same | opens |
| ASF (WMV1, WMA2) | opens | **fails: `DependencyMissing`, no `asfdemux` (gst-plugins-ugly not installed)** | opens |
| WMV (WMV2, WMA2) | opens | **fails, same** | opens |

All opened files play in order, with two audio tracks listed, and SubRip (MKV) and `mov_text` (MP4, MOV)
subtitles listed where the container can carry them (AVI, ASF and WMV carry none). The conformance suite
exercises track switching and cue timing on MKV and MP4 for every backend: the second audio track's tone
is heard (host-clocked backends), subtitle cues name the clock's second, and turning audio off keeps the
picture running.

### Codecs and patents (assumed)

Every codec in the six families has a native LGPL decoder in FFmpeg (H.264, MPEG-4 part 2, WMV1/2, AAC,
MP3, Opus, WMA), which the LGPL build above confirms for the clips used. HEVC, VP9 and AV1 decoders are in
FFmpeg's native set too (HEVC and VP9 enabled in that build, not exercised). Licence-clean *source* is not
patent-clean *use*: H.264, HEVC and AAC decoding carries pool or licensor exposure that platform decoders
(VideoToolbox, Media Foundation, VAAPI and NVDEC through the OS driver) shift to the OS vendor, which is
one reason hardware decode matters beyond speed. PLAN §11 already requires a per-channel review.

## Decision

| Criterion | Result |
| --- | --- |
| E1 gate: drops < 1%, p95 A/V ≤ 50 ms, 10 min, scrolling and settings panel | **pass** for all three on this machine (0.006–0.017%; 10.2–12.5 ms, about 46 ms with the assumed display latency). Not run on the §12 reference machines |
| E2 seek p95 ≤ 350 ms | **pass** for FFmpeg (15 ms clean, 117 ms on the 4K30 noisy clip) and GStreamer (17, 82 ms); libmpv passes at 1080p (268, 291 ms) and **misses on 4K30 (356 ms)** |
| E3 stale frames | **pass**: 0 violations in 200-seek storms; two guard layers (worker and host), each tested |
| E4 archive member | **pass**: stored in place and deflated spooled, on all three |
| E5 backend | **FFmpeg, driven directly** |
| E6 contract fit | FFmpeg and GStreamer fit; libmpv fits only with a worker-owned clock |
| E7 ceiling | 4K30 on every backend; 4K60 on FFmpeg and GStreamer on this machine only; libmpv fails 4K60 |

**Backend: FFmpeg driven directly, as the media pack's worker.** It is the only candidate with every
property PLAN §6.5 wants, and it is cheapest on the gate's CPU and memory: the host owns the clock and the
audio, CPU at the gate is 0.16 cores against 0.19 and 0.30, resident memory is the smallest, seeks take
15 ms on the clean clip (GStreamer is lower at 4K30 on the noisy clip, p95 81.5 against 117.4 ms, and libmpv
has the lowest A/V offset, 10.2 against 12.5 ms; none of these decides the choice), all six containers open, and an LGPL-2.1-only build with nothing but the needed decoders and demuxers
passes the whole suite at under half the size of the system libraries. It also leaves hardware decode and
colour handling in our hands. The price is code we own: the demux, decode, scale, resample and queue
threading is 2.6 kLOC with its tests (GStreamer and libmpv are no smaller, their glue differs), plus an
LGPL FFmpeg build recipe per operating system and per channel, with `nasm` for the assembly (the measured
build had none).

**Where hardware decode fits later.** Inside the FFmpeg worker, through libavcodec's hardware contexts
(VAAPI on Linux, D3D11VA on Windows, VideoToolbox on macOS), behind the `HwPolicy` seam the backend already
has (only `Software` exists). On the CPU path it saves decode time and nothing else: the frame is
downloaded and converted to BGRA, and at 4K the measured cost is the copy (2.4 ms) and GPUI's draw
and upload (10 ms at 60 fps), not the decoder. Zero-copy exists only through Apple's `CVPixelBuffer`
(spike B) or a future GPUI external-frame primitive (PLAN §5.2 rung 4). **Not measured.**

**CPU-path ceiling.** 1080p60 and 4K30 are comfortable; 4K60 passes on this machine with 0.33% drops and
a 10 ms `draw`, and is assumed to fail on the reference machines. Scale 4K sources to the window's size
in the worker, and treat 4K60 as the fast path PLAN says it is. A frame-rate cap (`max_fps`) in the worker
is implemented for FFmpeg and GStreamer.

**Fallback.** GStreamer is the qualified second backend (PLAN §13's fail response asks for one): it passes
every test and the gate, with 0.19 cores and a one-time 0.6 s plugin scan, and its container coverage is
whatever plugins ship, so ASF and WMV need `gst-plugins-ugly` and its patent exposure. libmpv stays out of
the player and in the "open in external player" role PLAN names for beta: it cannot let the host own the
clock, its seeks cost a quarter second and miss the 350 ms line at 4K30, it fails 4K60 and its LGPL form
needs `-Dgpl=false` and an LGPL FFmpeg of its own.

**What this permits Phase 1 to start.** Nothing in Phase 1 depends on media; Phase 3's media pack can start
from the protocol, the worker runtime, the host session and the FFmpeg backend as they are. The wire is a
draft and not for freezing: `lt:format` probe/open for video pages, `SetRate` with audio and colour
handling are open.

## Follow-ups

| Owner | Next step | Closes when |
| --- | --- | --- |
| Media | Repeat the gate and the 4K windowed runs on the §12 reference machines (a Ryzen 5 5600G, an M1) and an OS-cold, disk-backed run | numbers recorded per lane |
| Media | Windows and macOS: the arena and ring are `memfd` and `mmap`, the audio sink is PulseAudio, the worker runs only on Linux; choose the cross-platform audio output (for example `cpal`) and the transport per OS | the worker suite runs on those CI lanes |
| Media | Wire `lt:format` `probe`/`open` and `describe` (duration, tracks) for video pages on the media worker | a `.mp4` opens as a video page without a stream |
| Media | An LGPL FFmpeg build recipe per OS with assembly, measured for speed and size, with a per-channel patent review (PLAN §11) | an SBOM entry and a recipe checked in CI |
| Media | Hardware decode behind `HwPolicy`, measured on VAAPI, D3D11VA and VideoToolbox | a CPU and latency comparison against the software path at 4K |
| Media | Confinement: the media workers run with process isolation only; D's Landlock and seccomp filters were tuned for libheif | the worker confines itself and the suite passes under it |
| Media | `SetRate` with audio (time stretch), bitmap subtitles, colourspace and HDR, rotation metadata | each has a conformance case |
| Plugins | The adapter from `lt_source::ByteSource` to a worker source in `lt-format-host`, used by the archive path | the archive conformance case runs through it |
| Platforms | Real-display present latency and the 60 Hz versus other refresh rates, which this headless setup cannot show | a measured display latency for the A/V sum |
| Release | Check the CI lanes: the workflow now installs FFmpeg, GStreamer, libmpv, libpulse and GPUI's libraries, and GitHub Actions has not started jobs on this account, so none of it has run there. Ubuntu's FFmpeg is older than the 9.x `ffmpeg-next` targets | a green Linux, macOS and Windows run |

Repeat on every FFmpeg, GStreamer or Kit upgrade: the suite, the gate, the seek and storm runs and the 4K
tables; they take about an hour in total on this machine.

**Mistakes and dead ends, kept.** The first launch of the suite aborted: it passed `0-3,16-19` and the
parsers took only single CPU numbers. The first windowed run showed one frame because the probe never
called `play`. The first pass's seek exactness was a harness rounding artefact (above). A first LGPL
build lacked the MP4 subtitle decoder (above). All three backend forks found and fixed the same
ownership race in `Output::frame_ready` (a prompt host could release a slot before the worker had marked it
delivered, killing the worker once in every few runs); one fix was kept and the duplicates dropped. A
coverage build and the debug builds together filled the disk to under 3 GB twice; I stopped the run both
times and deleted build output, and the full coverage run was repeated with a free-space watchdog.

**Independent review and its fixes.** A reviewer from another model family found sixteen defects after the
measurements; all were checked before acting (details in the PR). Fixed in code, each with a regression
test: the host trusted worker-writable ring cursors and record lengths (`PcmReader` keeps a private cursor
and rejects a lying ring); pixel access is now `unsafe` with a documented contract and the worker allows one
writer per slot; replies and events share one send lock and events wait for `Bound`; a seek past the end of
the audio no longer stalls the clock (`AudioEnded`); post-bind writes time out; generations are assigned and
sent under one lock; timestamps saturate; queued cues are bounded; decoded subtitles are freed; libmpv's
handle drops before its callbacks; and FFmpeg refuses to open files named by a playlist inside a source (a
mutation check showed an HLS playlist did open them before the fix). A second review round found two more: the reader's starting cursor, copied from shared memory before `Bound`, was not checked for alignment (now rejected as corruption), and the FFmpeg worker noticed the audio's end only at the container's end of file, which a seek into a long video-only tail never reaches while the video waits for the clock (a test with a 4 s audio track under 60 s of video stood still before the fix; the worker now sends `AudioEnded` at the seek when the container gives the audio stream's end, and the case runs against every backend; a container that gives no stream duration still relies on end of file, which was addressed in the follow-up below). Declined: copying peer-writable pixels
into host memory before exposing them (they are only pixels, nothing is derived from them) and treating the
sink's 100 ms buffered tail after a pause as a sound leak. After the fixes the three backends were rerun for
120 s each, windowed, in the private sway (`data/rerun-after-review/`): due-frame drops 0.083% (FFmpeg), 0.055%
(GStreamer) and 0.139% (libmpv), every audio check on `agent-test`. These are short smoke runs, not a
repeat of the 10-minute gate, whose numbers above predate the fixes and stand as measured then.


### Audio tracks without a declared duration

FFmpeg waits for PCM when playback starts or seeks. If the selected audio track has no declared end
and the bounded video packet queue fills, the worker sends one `AudioGap` for the current generation
before blocking on the queue. The host can then advance video on monotonic time through the gap.
Pause still freezes playback, and a new seek or track selection starts its own wait for audio.
Any subsequent PCM drives the clock again. The file reaches `Ended` through the normal decoder drain at EOF.

The regression fixture is generated from FFmpeg lavfi geometry and a sine wave under the workspace's
MIT OR Apache-2.0 licence. It has 9 s of 300 fps video and 1 s of PCM starting at 3 s in Matroska.
The test checks `ffprobe` reports the audio stream duration as `N/A`, seeks into the silent tail,
plays back across the initial gap to the tone, and seeks near EOF to check termination. Both gaps
exceed the 600-packet video queue, so the test exercises backpressure on a small local file.
