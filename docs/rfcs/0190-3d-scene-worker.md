# RFC 0190 · 3D scene (GLB/glTF) native worker

Issue [#190](https://github.com/poipoi300/leafturn/issues/190) · Extends the
native-worker wire contracts (`lt:format` and `lt:stream@1`) and
[RFC 0001 · Stable command IDs](0001-command-ids.md).

Leafturn opens `.glb` and `.gltf` 3D scenes as pages without pulling a 3D engine
or untrusted parser into the host process, and without ever opening an OS window
or audio device from the worker.

## Architecture and process isolation

Two Linux native-worker binaries live in `workers/lt-scene-worker`, reusing
`lt-format-api`, `lt-format-host`, and `lt-codec-worker` confinement:

- `lt-scene-worker` speaks `lt:format` through `WorkerProvider` to probe
  (`MediaClass::Model3d`), report scene bounds, and render a bounded still
  preview (`DecodeTarget::Full` at `96×96` or `DecodeTarget::Scaled(edge)`
  clamped to `512×512`).
- `lt-scene-stream` speaks `lt:stream@1` with `BackendKind::Scene` through
  `lt_format_host::scene::SceneStream` to render interactive camera views into a
  host-owned shared-memory `FrameArena` (BGRA8, bounded to `512×512`).

Before parsing any document bytes, the worker disables dumps
(`PR_SET_DUMPABLE=0`, `RLIMIT_CORE=0`), receives its address-space cap
(`RLIMIT_AS`), and confines itself with `lt_codec_worker::confine()` (no new
privileges, empty Landlock ruleset, and the seccomp allow-list). The host
verifies kernel confinement in `/proc/<pid>/status` (`NoNewPrivs: 1`,
`Seccomp: 2`) before sending any scene data. Any crash, abort, panic, or
malformed input kills only the worker and returns a typed error to the host.

Offscreen rendering supports headless `wgpu` (surface-less `Instance` with
`display: None`, `Rgba8Unorm` + `Depth32Float` textures, readback to CPU buffer)
with a deterministic pure-Rust CPU software rasterizer fallback when no adapter
is available, `LT_SCENE_CPU` is set, or seccomp confinement blocks GPU `ioctl`
submissions. Both paths share the same camera framing, perspective projection,
and Lambert shading model.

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
3. **Strict credit counter and immediate kill:** `SceneStream` maintains an
   outstanding tick credit starting at `0`.
   - Before incrementing credit for a new `Tick`, the supervisor polls the
     socket non-blockingly for any unsolicited pending message.
   - Sending `Tick` increments credit by `1`; receiving `FrameReady` decrements
     it by `1`, after which the supervisor checks briefly that no second frame
     follows.
   - If the worker emits **any** `FrameReady` while credit is `0` — during
     handshake, while idle (`expect_silent`), queued before a `Tick`, or as a
     second frame for one `Tick` — the supervisor **immediately kills the worker
     process** (`SIGKILL` + reap) and returns `SceneError::TicklessFrame`.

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
   - Safe relative paths (up to 1024 chars) normalise `.` segments into a
     canonical `/`-separated key (e.g. `./cube.bin` → `cube.bin`).
3. On the host, `lt_format_host::scene::grant_source` validates the relative URI
   and spools a host-owned `ByteSource` into a sealed read-only `memfd`. The
   supervisor re-validates every incoming `GrantRequest` URI before looking it
   up in the pre-granted table and sends a duplicated read-only descriptor over
   `SCM_RIGHTS` only on an exact match. Ungranted URIs receive `Grant { ok: false }`
   and fail scene open with a typed error.

## Resource bounds

The parser enforces strict budgets before admitting geometry or returning
`SceneBounds` (axis-aligned bounding box in millimetres plus counts):

| Budget | Constant | Limit |
| --- | --- | --- |
| JSON chunk / `.gltf` document | `MAX_JSON` | 1 MiB |
| Inline `data:` URI decoded bytes | `MAX_DATA_URI` | 1 MiB |
| Total buffer + granted image bytes | `MAX_BUFFERS` | 8 MiB |
| Total GLB/glTF source file | `FILE_CAP` | 9 MiB (`MAX_JSON + MAX_BUFFERS`) |
| Buffer entries per document | `MAX_BUFFER_COUNT` | 32 |
| `POSITION` vertices across scene | `MAX_VERTICES` | 65,536 |
| Index scalars across scene | `MAX_INDICES` | 196,608 |
| Admitted triangles | `MAX_TRIANGLES` | 65,536 |
| Meshes per document | `MAX_MESHES` | 32 |
| Images / textures per document | `MAX_TEXTURES` | 8 |
| Nodes per document | `MAX_NODES` | 128 |
| Still preview default edge | `PREVIEW_EDGE` | 96 px (scaled max 512 px) |
| Interactive stream viewport | `SceneTick::is_bounded` | `1..=512` × `1..=512` |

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
