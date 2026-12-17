# RFC 0190 · 3D scene (GLB/glTF) native worker

Issue [#190](https://github.com/poipoi300/leafturn/issues/190) · Extends the
native-worker wire contracts (`lt:format` and `lt:stream@1`) and
[RFC 0001 · Stable command IDs](0001-command-ids.md).

The scene workers render `.glb` and `.gltf` offscreen without pulling a 3D engine
or untrusted parser into the host process. Scene files open in the reader as
pages that show the worker's still preview (see
[Scene pages in the reader](#scene-pages-in-the-reader)). Driving the stream
worker's interactive views from the reader, granting a `.gltf` its sibling
files in a book, shipping the workers as trusted components of a release, and
GPU rendering under confinement remain part of issue #190.

## Architecture and process isolation

Two Linux native-worker binaries live in `workers/lt-scene-worker`, reusing
`lt-format-api`, `lt-format-host`, and `lt-codec-worker` confinement:

- `lt-scene-worker` speaks `lt:format` through `WorkerProvider` to probe
  (`MediaClass::Model3d`), report scene bounds, and render a bounded still
  preview (`DecodeTarget::Full` at native `512×512` and
  `DecodeTarget::Scaled(edge)` up to that size). The preview is index zero
  and its non-document description reports no pages.
- `lt-scene-stream` speaks `lt:stream@1` with `BackendKind::Scene` through
  `lt_format_host::scene::SceneStream` to render interactive camera views into a
  host-owned shared-memory `FrameArena` (BGRA8, bounded to `512×512`).

The test-only `fixtures` Cargo feature enables `lt-scene-fault`, a mock peer
used to verify host supervision over the socket. The conformance crate enables
it for workspace tests, lint and coverage through a Linux dev-dependency.

Before parsing any document bytes, the worker disables dumps
(`PR_SET_DUMPABLE=0`, `RLIMIT_CORE=0`), receives its address-space cap
(`RLIMIT_AS`), and confines itself with `lt_codec_worker::confine()` (no new
privileges, empty Landlock ruleset, and the seccomp allow-list). On the stream
socket this is the required `Confine` / `Confined` exchange after `HelloAck`.
Before sending scene data the host checks the worker's confinement report
and verifies kernel confinement in `/proc/<pid>/status` (`NoNewPrivs: 1`,
`Seccomp: 2`). A crash or panic terminates the worker while the host
returns a typed error. Malformed input also returns a typed error.

The headless `wgpu` renderer uses a surface-less `Instance` with
`display: None`, `Rgba8Unorm` and `Depth32Float` textures, and readback to a
CPU buffer. The confined format and stream workers select the deterministic
Rust CPU rasterizer because the seccomp filter disallows GPU `ioctl`
submissions. Unconfined format runs can use `wgpu` when an adapter is
available and `LT_SCENE_CPU` is unset. Both renderers share the same camera
framing, perspective projection and Lambert shading model.

## Scene pages in the reader

`lt-app` finds the page worker as `LEAFTURN_SCENE_WORKER`, or as
`lt-scene-worker` beside its own executable, and starts it once, the first
time it builds a still registry, like the media pack's video page worker. The variable names only the
`lt:format` executable. When the worker is missing or does not start, scenes
are not pages. `lt_format_host::scene::ScenePages` wraps the worker for every
still registry:

- **Spec:** `page_worker_spec` keeps confinement required at hello and at
  every restart, sizes the output arena to one `512×512` RGBA preview
  (`PAGE_ARENA_BYTES`, 1 MiB), keeps the default 1 GiB address-space cap, and
  gives open and decode `PAGE_CALL_DEADLINE` (5 s) instead of 15 s.
- **Identity:** the wrapper refuses a program that does not report
  `org.leafturn.scene` with exactly `[Model3d]`. The host caps a worker's
  source at `MAX_SCENE_SOURCE_BYTES` (9 MiB) only for that media class.
- **Probe filter:** a still registry probes every provider for every page,
  and a worker answers one call at a time. Only a page named `.glb` or
  `.gltf`, or one whose head starts with the binary `glTF` magic, reaches
  the worker. Every other page is answered `not mine` in the host, so its
  bytes never reach the worker and its probe never waits behind a scene draw.
- **Pages:** `lt_format_host::book::is_page` accepts `MediaClass::Model3d`,
  so scenes are pages in folders, ZIP and worker archives, nested archives
  and adjacent-book listings, and a loose scene opens its folder. As for
  videos, the still policy's extension exclusions do not apply to scenes.
- **Grants:** the still path opens a scene with an empty grant table. A
  `.gltf` whose buffers or images live in other files is listed but its
  page fails with `Corrupt("buffer was not granted")`; the worker reads
  nothing beside the page. `.glb` files and `.gltf` files with `data:` URIs
  show their preview.
- **Host cost:** the description's `peak_working_set` is the draw's colour
  and depth planes (2 MiB), which fits the reader's still scratch without a
  credit retry. The source, buffers and triangles stay in the worker under
  the parser's budgets and its address-space cap.
- **Draw budget:** a small file of stacked screen-filling triangles could
  hold the worker, and with it every scene page, for many seconds. The CPU
  rasterizer walks each row of a triangle between its edges, so a draw costs
  the pixels it covers plus its rows, and a fan of thin slivers costs its
  area rather than its bounding boxes. Before drawing, both renderers sum
  that work and refuse a view past `MAX_RASTER_WORK` (64 layers of a
  `512×512` view) with `LimitExceeded(Deadline)`. The stream worker draws
  through the same renderer. A refused or malformed scene is a typed error
  and costs no restart.
- **Failure policy:** a crash or a missed deadline kills the worker. The
  page that was decoding fails, and a replacement starts after the
  supervisor's backoff (100 ms, 400 ms, 1.6 s). After one more failure than
  the backoff allows, the worker stays down until the reader restarts: scene
  files are still listed, and each fails to decode. Other pages are
  unaffected, because the probe filter keeps them from the worker.

## Wire revisions

The native frame header and `lt:format` hello require revision 4. The
`lt:stream@1` hello requires stream revision 5. Both sides require an exact
match, so deploy the host and native workers together. Existing message
discriminants stay fixed. Scene grants and metadata use newly appended tags.

## Host-driven `Tick` protocol and tick-less frame kill

Interactive scene streams never run an autonomous render loop.

1. **Current-page gating:** `SceneStream` tracks whether the scene page is
   current (`is_current()` / `set_current(bool)`). `dispatch_command()` sends a
   `StreamHost::Tick(SceneTick)` **only while the page is current**; when
   inactive or hidden, zero ticks are sent (`Ok(None)`), and direct `tick()`
   calls return `SceneError::Inactive`.
2. **Wire message (`SceneTick`):** Uses exact integer units so frames are
   deterministic and `Eq`:
   - `dt_ms: u32` (`0..=10_000`)
   - `orbit_yaw: i32`, `orbit_pitch: i32` (millidegrees, `-180_000..=180_000`)
   - `pan_x: i32`, `pan_y: i32` (thousandths of scene radius, `-4_000..=4_000`)
   - `zoom: i32` (thousandths, `-900..=900`; positive moves closer)
   - `viewport_w: u32`, `viewport_h: u32` (`1..=512`)
   - `reset: bool` (restores default framing before applying deltas)
3. **One outstanding tick:** `SceneStream` completes each tick before accepting
   another.
   - Before each `Tick`, the supervisor polls the socket without blocking for
     any queued unsolicited message.
   - The host checks for an already queued second frame after each response
     without waiting. It validates the frame's exact viewport and timing and
     sends `Release` after copying the slot.
   - If the supervisor observes a `FrameReady` during handshake or when it
     checks an idle socket, it kills and reaps the worker and reports
     `SceneError::TicklessFrame`. Idle checks run before each tick, after
     each response and during explicit `expect_silent` calls.
   - The worker accepts one successful open of a source span and one arena bind. Queries use the
     standard `Described`, `ColourSet` and `Stats` replies. Playback controls
     `Play` and `Pause` are quiet since only ticks produce frames. The closest
     camera distance keeps the near plane outside the scene's bounding sphere.

## External-buffer `ByteSource` grant model

A scene worker never resolves filesystem paths or opens files directly.

1. Both `lt:format` (`WorkerMessage::GrantRequest { uri }` /
   `HostMessage::Grant { ok }`) and `lt:stream@1`
   (`StreamWorker::GrantRequest { uri }` / `StreamHost::Grant { ok }`) allow the
   worker to request external `.bin` or image bytes **only during `Open`** (at
   most 64 grant requests per open; any request outside `Open` is a protocol
   violation).
2. `lt_format_api::classify_buffer_uri` classifies every URI:
   - Inline `data:<media>;base64,...` URIs decode in memory up to `MAX_DATA_URI`
     (`1 MiB`); non-base64 `data:` URIs fail with `Corrupt`, and oversized
     payloads fail with `LimitExceeded(Limit::ReadBytes)`.
   - Any other URI scheme (`file://`, `http://`, `https://`, etc.), absolute
     path (`/etc/passwd`, `\...`), backslash, colon, NUL byte, or `..` traversal
     (including percent-encoded `%2e%2e` / `%2f`) is rejected with `Corrupt`.
   - Safe relative paths (up to 1024 bytes) normalise `.` segments into a
     canonical `/`-separated key (e.g. `./cube.bin` → `cube.bin`).
3. On the host, `lt_format_host::scene::grant_source` validates the relative URI
   and spools a host-owned `ByteSource` into a sealed read-only `memfd`. The
   supervisor checks each incoming `GrantRequest` as an already decoded path
   and sends a descriptor over `SCM_RIGHTS` only on an exact match.
   `WorkerProvider::open_with_grants` assigns the table to one logical session.
   Its grants survive worker replacement and its bounds update on successful
   opens. Ungranted names receive `Grant { ok: false }` and fail scene open
   with a typed error.

## Resource bounds

The parser enforces strict budgets before admitting geometry or returning
`SceneBounds` (axis-aligned bounding box in millimetres plus counts):

| Budget | Constant | Limit |
| --- | --- | --- |
| JSON chunk / `.gltf` document | `MAX_JSON` | 1 MiB |
| Inline `data:` URI decoded bytes | `MAX_DATA_URI` | 1 MiB |
| Total buffer + granted image bytes | `MAX_BUFFERS` | 8 MiB |
| Total GLB/glTF source file | `FILE_CAP` | 9 MiB, including GLB headers |
| Buffer entries per document | `MAX_BUFFER_COUNT` | 32 |
| `POSITION` vertices across scene | `MAX_VERTICES` | 65,536 |
| Index scalars across scene | `MAX_INDICES` | 196,608 |
| Admitted triangles | `MAX_TRIANGLES` | 65,536 |
| Meshes per document | `MAX_MESHES` | 32 |
| Images / textures per document | `MAX_TEXTURES` | 8 |
| Nodes per document | `MAX_NODES` | 128 |
| Native still preview edge | `MAX_SCENE_EDGE` | 512 px |
| Interactive stream viewport | `SceneTick::is_bounded` | `1..=512` × `1..=512` |
| Raster work per drawn view (rows plus pixels tested) | `MAX_RASTER_WORK` | 64 × 512² |

Non-finite floats (`NaN`, `±inf`), unbounded coordinates or transform components
(`|v| > 10^6`), cyclic node graphs, multi-parent DAGs, duplicate scene roots,
sparse accessors, non-triangle primitives, and unsupported `extensionsRequired`
are rejected with `ProviderError::Corrupt`.

## Standard command IDs

Eleven Leafturn-native command IDs are registered in `lt-command` and published
in [RFC 0001](0001-command-ids.md):

- `scene.orbit.left`, `scene.orbit.right`, `scene.orbit.up`, `scene.orbit.down`
- `scene.pan.left`, `scene.pan.right`, `scene.pan.up`, `scene.pan.down`
- `scene.zoom.in`, `scene.zoom.out`
- `scene.camera.reset`

Directional commands repeat when held; `scene.camera.reset` runs once.
`CommandId::scene_camera()` maps each ID to a `SceneCameraDelta`, and
`lt_format_host::scene::scene_tick()` / `SceneStream::dispatch_command()` turn
it into a single `SceneTick` while the scene page is current.
