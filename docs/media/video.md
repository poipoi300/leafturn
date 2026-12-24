# Video pages and playback

A video in a book is a page. It opens showing its poster, like a still, and nothing plays until the reader
asks: no stream worker, decoder thread, audio output or timer exists for it before then. Playing starts an
`lt:stream@1` session on demand; leaving the page stops it. This page describes how that works on Linux,
what it measured, and what is left. The protocol draft and the spike that chose FFmpeg are in
[the spike E report](../spikes/e-media.md); the LGPL FFmpeg build is in
[ffmpeg-lgpl-recipe.md](ffmpeg-lgpl-recipe.md).

## The page: `lt:format` and the poster

`lt-media-worker` builds a second executable, `lt-media-format`, that serves `lt:format` through
`lt-codec-worker` like the other native packs, confined the same way. Its provider,
`org.leafturn.media.ffmpeg` ([`ffmpeg/page.rs`](../../workers/lt-media-worker/src/ffmpeg/page.rs)):

| Call | What it does |
| --- | --- |
| `probe` | Recognises the containers from their first bytes without IO ([`sniff.rs`](../../workers/lt-media-worker/src/sniff.rs)): ISO BMFF by major brand (HEIF and AVIF brands are left to image providers, M4A to audio), Matroska and WebM by document type, AVI, ASF, FLV, MPEG-PS, and MPEG-TS with a `.ts`-family name |
| `open` | Opens the container through a custom AVIO context over the host's positional reads, so a file, a spooled archive member and bytes in memory open alike. Audio alone is `unsupported`: it is not a page |
| `describe` | The displayed size: square pixels and the display matrix applied, so a phone clip shot upright is tall. `Rgba8`, opaque, no EXIF orientation (the worker turns the pixels), full and scaled decodes, and a working set from the decoder's frames and the conversions this video needs |
| `decode` | The poster: the keyframe at or before a tenth of the way in, at most 5 s, converted like the stream's pictures (turned, square, tone-mapped to sRGB), but decoded, scaled and colour-mapped on the calling thread. One keyframe costs one picture's decode however long the group of pictures is. The decoded picture is kept for the next size the host asks for |

A book lists a file as a page when a registered provider lists its extension for stills or for video
([`book::is_page`](../../crates/lt-format-host/src/book.rs)). The app registers one shared page worker in every
still registry when the pack is present: `LEAFTURN_MEDIA_WORKER`, or `lt-media-format` beside the
executable. The worker is started on first use and marked as reading large sources in place
(`WorkerSpec::large_sources`), so a video file is never staged in host memory. Without the pack, videos are
simply not pages.

## Playback: the reader's state machine

[`reader/video.rs`](../../crates/lt-ui/src/reader/video.rs) is the page's playback, independent of GPUI and of
the media host:

```text
Poster --play--> Playing <--pause/play--> Paused
   ^                |  \--end of media--> Ended --play: from the start--> Playing
   |                |                       \--seek--> Paused
   +--- play <-- Failed (stream gone, poster shown, position kept)
any state --close or drop--> Closed (tick cancelled, then the stream and its worker stopped)
```

Rate, volume, mute and track choices are kept across streams and applied to each new one, with the
position it resumes from. Only a playing page holds a tick. The tick is cancelled before the stream
stops, whether the page is closed or dropped. `MediaStreams` adapts `lt:stream@1` sessions: it prepares
the stream (worker started, confined, container opened and described, colour agreed, nothing bound) and
binds it on play. Its tests count live streams and ticks after every transition and join the scripted
workers after `close`.

## Playback on the reader's canvas

[`reader/video/playback.rs`](../../crates/lt-ui/src/reader/video/playback.rs) drives the machine from the
reader on Linux. The app gives every video page whose poster is final a `PageVideo`
([`lt-app`](../../crates/lt-app/src/main.rs)): `prepare` runs `PageDecode::prepare_video`, which opens the
poster's own revision as the stream's source (a loose or folder file in place, a stored ZIP member as a span
of the archive, a deflated one spooled into a sealed memfd up to the 32 MiB member cap) and starts
`lt-media-worker`, found beside `lt-media-format`, with `StreamSpec::player`: FFmpeg, confined, no per-frame
records, at most 64 MiB of subtitles queued. `sink` opens the default PulseAudio output.

- **Controls.** While a video page is visible, a transport bar along the bottom of the reader drives the
  first one: play and pause, the position and length, a seek bar (a press seeks exactly to that point) and
  mute. Tab reaches each control; Enter or Space presses a button, and Left or Right moves the seek bar five
  seconds. Pressing play while the stream starts gives the start up.
- **Starting.** The press charges the stream's shared slots and one picture copy to the decode service as a
  motion lease, like an animation, then prepares and binds the stream on a background thread, opening the
  audio output only for media with sound. Pictures fit the poster's size, at most 2048 pixels on the longer
  side.
- **Pictures.** While a stream exists a loop copies the due picture off the UI thread and offers it to the
  page's atlas, which draws it over the poster as it draws an animation's frames, and forgets the picture
  before. A paused seek keeps the loop running until the seek's own picture shows or the stream ends or
  fails; a pause with nothing to show stops it. A playback left without a stream drops its last picture.
- **Back to the still.** Every session lives in a `Player` whose drop interrupts the worker and stops the
  session on a thread of its own (stopping joins threads and reaps the worker). A page turn retires the
  playback and the next preview waits for its charge, as for animations; the strip, a rotated, flipped or
  nearest-neighbour view, a page move, a failure and closing the window drop it. The poster shows again, and
  play starts a fresh stream. The end of the media holds the last picture; play replays it.

No command plays a video yet: `ToggleMediaPlay`, `PrevMediaPosition` and `NextMediaPosition` stay deferred
until their command IDs and script facade change (an RFC).

## `lt:stream@1` revision 4

Additive to revision 3; a revision-3 worker refuses the new hello by version.

| Message | Meaning |
| --- | --- |
| `Confine` → `Confined(Confinement)` | Only as the first message after the hello: the worker confines itself while it is single-threaded and reports what is in force |
| `Describe` → `Described(MediaDetails)` | After `Open`: the video's coded size, sample aspect, normalised orientation, displayed size, colour (primaries, transfer, matrix, range), HDR metadata, and each subtitle track's form |
| `Colour(ColourTarget)` → `ColourSet(ColourOutput)` | Before `Bind`: sRGB with a named tone map (BT.2390 by default, Hable, or clip), or the source's own colour. The answer says what the BGRA pixels will mean |
| `BitmapSubtitle(BitmapCue)` | A bitmap cue: straight-alpha BGRA rectangles on the video's canvas, at most 3 MiB, empty to clear |
| `SetRate{milli}` | Now 250 to 4000. `MediaSession::set_playback_rate` clamps, sets the clock and restarts at the current position, so no PCM at the old rate stays queued |

`PreparedStream` runs `Hello`, `Confine`, `Open`, `Describe` and `Colour` and stops there; `bind` attaches the
memory and starts decoding.

## What the worker does to pictures, sound and subtitles

| Feature | How |
| --- | --- |
| Turns | The display matrix is normalised to a mirror and quarter turns. Upright pictures convert straight into the slot; turned ones convert into scratch and turn into place. The integration tests compare every turn and mirror against the ffmpeg command line's own upright picture |
| Square pixels | The sample aspect ratio stretches the picture before it is fitted into the host's box |
| HDR and wide gamut | PQ and HLG pictures, and BT.2020 ones, convert to 16-bit RGB, then linear light (203 nits reference white), the BT.2020 to BT.709 matrix, a tone curve on the maximum channel up to the content's peak (MaxCLL, else the mastering peak, else 1000 nits), and the sRGB curve, through lookup tables on several threads |
| Rates | Audio passes through an `atempo` chain, each stage within 0.5× to 2×, so 0.25× to 4× keep their pitch; stretched PCM is labelled in media time so the clock follows the rate |
| Volume and mute | Scaled in the host's audio pump, so a change applies within one chunk and needs no worker message |
| Text subtitles | SubRip, ASS/SSA, WebVTT and MP4 text as plain-text cues |
| Bitmap subtitles | DVD, DVB and PGS rectangles become straight-alpha BGRA on the video's canvas, halved until a cue fits 3 MiB; the host checks every cue and keeps at most 64 ahead. A cue whose rectangles would expand past 12 MiB (a 2160p PGS picture, or a hostile size) is sampled down while it expands, and a cue carries at most 64 rectangles |
| Archive members | [`media::zip_member`](../../crates/lt-format-host/src/media.rs): a stored member is a span of the archive file the worker reads in place; a deflated one is spooled once into a sealed memfd, up to a cap the caller sets |

## Confinement

On Linux both workers confine themselves before reading media, while they are still single-threaded, so
every decoder thread inherits it: no new privileges, Landlock handling every filesystem and network right
with no rules (and the scope restrictions), and a seccomp allow-list of IO on held descriptors, memory,
threads, clocks and signals to itself. The stream worker also gets `fcntl(F_DUPFD_CLOEXEC)` and nothing
else from `fcntl`, to hand its socket and shared memory to its threads. The host does not trust the report
alone: a worker it started must also show `NoNewPrivs: 1` and `Seccomp: 2` in `/proc/<pid>/status`, or
the start fails with `StreamError::Unconfined`. The host only hands a worker a source descriptor opened
read-only, or a memfd sealed against writes and against dropping that seal
(`StreamError::WritableSource` otherwise). Decoders refuse pictures over 16384 × 16384 before allocating
them, and picture buffers are reserved fallibly, so a hostile size ends in a typed error rather than an
abort under the address-space cap. GStreamer and libmpv load plugins from disk and stay
unconfined; FFmpeg and the synthetic backend are confined by default.

The timed stream and the media pack are Linux-only (#175). The common `lt:format` supervisor also has
launch paths for bundled codec workers on macOS and Windows. The macOS path uses Seatbelt and an unlinked
POSIX shared-memory arena. The Windows path uses a local named pipe, section objects, a restricted token
and a Job Object. Third-party native plugins require verified confinement and remain disabled on both
platforms. Testing in signed installed packages is tracked in [#175](https://github.com/poipoi300/leafturn/issues/175).

The intended timed-stream parity, per the spike D design:

| Platform | Transport | Confinement |
| --- | --- | --- |
| macOS | A socket pair and shared memory (`shm_open`, or Mach memory entries over XPC) | A sandbox profile denying file, network and process access after start, or an XPC service with an App Sandbox entitlement set of nothing |
| Windows | A named pipe with handle duplication, and section objects for the arena and ring | An AppContainer or less-privileged AppContainer token, a job object (kill on close, no UI, one process), and only the inherited handles |

## Checking VA-API on Linux

The media worker defaults to CPU decoding. FFmpeg callers can opt in through `HwPolicy::Auto` or select
a render node with `HwPolicy::Vaapi`. VA-API surfaces are downloaded to system memory for BGRA output.
The worker falls back to CPU when the hardware path is unavailable, including when confinement denies
access to the render node.

To require hardware in the long-GOP seek test, select a DRM render node accessible to the test process.
The worker must link against FFmpeg with H.264 VA-API support, and the fixture generator uses an
`ffmpeg` executable with `libx264`. Substitute the node you want to verify in this command.

```sh
LEAFTURN_TEST_VAAPI_DEVICE=/dev/dri/renderD129 \
  cargo test --locked -p lt-media-worker --no-default-features --features ffmpeg --test integration \
  ffmpeg::hw_policy_auto_and_vaapi_decode_or_fall_back_cleanly_matching_software_frames -- --exact
```

This mode uses the selected node for an exact seek to the last frame of a synthetic, silent H.264 clip.
The test checks the frame counter and BGRA pixels against CPU decode and requires VA-API at the seek
target. With the variable unset, the test also exercises automatic selection and CPU fallback.

The check covers the unconfined Linux FFmpeg backend for that build, codec and driver. The checked-in
LGPL recipe builds for CPU decode. VideoToolbox on macOS, D3D11VA/DXVA on Windows, and native platform
measurements remain open in #15.

## Measured

On the spike E machine (Ryzen 9 9950X3D, Arch Linux, FFmpeg 9.0.2), release builds, other agents sharing
the machine:

**Playback, seeks and archive members** (the spike's `e-media` harness, FFmpeg backend, confined worker,
1920×1080 box, 60 Hz presenter). The clip is 1080p30 H.264 with temporal noise and AAC, 60 s at 15.0 Mbps.
Audio goes to the `clocked` sink, which plays nothing but drains PCM in real time, so the audio-driven
clock runs as it would on a device and no sound reaches a real output. The machine's load average swung
between 8 and 30 during the runs, from other agents.

| Run | Result |
| --- | --- |
| Playback, 30 s | 900 of 900 pictures shown, none missing, none dropped late. Lateness against the audio clock: median 15.2 ms, p99 15.3 ms, worst 32.5 ms (a picture waits for the next 60 Hz tick after it is due). Host and worker together: 6.6 CPU-seconds, 270 MiB peak RSS |
| Exact seeks while playing, 300 ms apart | 100 of 100 land on the target frame; first picture after the seek at a median of 17.7 ms, p95 30.1 ms, worst 36.3 ms |
| Seek storm, 20 seeks 8 ms apart | no picture of a superseded seek shown; settles on the last target |
| Stored ZIP member | playback 450 of 450 shown, lateness median 15.2 ms, worst 32.9 ms; 50 of 50 seeks exact, median 16.8 ms, worst 29.3 ms |
| Deflated ZIP member (spooled into a sealed memfd) | playback 450 of 450 shown, lateness median 15.2 ms, worst 32.5 ms; seeks as for a plain file. Run alternately on the same 50 targets: plain 50/50 (p95 30, 37 ms), deflated 50/50 (p95 25, 39 ms) |

Under the heaviest load (average 28), the plain file and the deflated member each had runs where 2 and 6
of 50 seeks showed the frame after the target. Each such run had a seek whose first picture came later
than one frame period (96 and 207 ms worst), so the clock had passed the target before the picture arrived.
The generation check rules out a stale picture.

**Posters** through the confined page worker, release build, one run per clip (load average about 20).
Every decode succeeded; "full size" is the first full-size decode after the preview, from the kept picture:

| Clip | Open and describe | First poster (1024 px preview) | Full size | Worker RSS growth | Reported working set | Worker address-space peak |
| --- | --- | --- | --- | --- | --- | --- |
| 1080p H.264, 60 s | 25 ms | 80 ms | 4 ms | 30 MiB | 32 MiB | 591 MiB |
| 2160p H.264, 10 s | 88 ms | 262 ms | 16 ms | 91 MiB | 83 MiB | 635 MiB |
| 2160p HEVC 10-bit PQ | 1 ms | 59 ms | 93 ms | 141 MiB | 166 MiB | 684 MiB |

RSS growth includes the shared output arena the full-size picture is written into (32 MiB at 2160p), which
is host memory, so the decode's own memory stays under the reported working set. A 2160p HDR poster used to
run the worker out of its 1 GiB address-space cap, peaking at 1018 MiB: eight colour-mapping threads each
reserved a malloc arena, beside the stacks of the pool of up to 16 threads libswscale starts for a
converter sized to the CPUs. A poster now decodes, scales and maps colour on the calling thread
(`Pictures::single_threaded`), and each worker above had one thread left after its decodes. One test
decodes a 2160p HDR poster at preview and full size under the default cap; another checks that a poster's
converter runs on one thread.

**Rates** (integration tests, FFmpeg backend, host-captured PCM): at 0.25×, 0.5×, 2× and 4× the pictures
advance within 15% of the rate, their median distance from the audio clock stays under 50 ms, and the
fixture's 440 Hz tone keeps its pitch.

## Limits and follow-ups

- The reader plays videos on Linux only, to the default audio output (no output setting yet), and only from
  its transport bar: no reader command or shortcut drives playback, and a video in a nested archive or a
  non-ZIP archive keeps its poster and shows why it does not play. A stored member or loose file rewritten in
  place during play is not checked again; the worker reads the live bytes. A deflated member's memfd copy
  (at most 32 MiB) lives as long as its stream but is not part of the stream's charge.
- Playback in the reader has not been measured on the §12 reference machines (1080p30 drops, A/V offset,
  seek latency); the numbers above are the spike harness's.
- A ZIP member larger than 32 MiB cannot be a page: books stage members in memory. Playback of any member
  size works through `media::zip_member`.
- A 2160p HDR poster reports a 166 MiB working set, above the 128 MiB a book allows one decode, so books
  refuse it. Converting the 16-bit intermediate in bands would bring it under.
- AV1 has no software decoder in the LGPL build (dav1d is the follow-up).
- macOS and Windows transport and confinement: #175. Cross-platform audio output
  (`cpal`) and display-latency runs remain open.
