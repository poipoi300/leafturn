# Reader RSS and idle wakeups (#197)

The #54 benchmark found two misses on the default profile: the process tree
peaked at 971 MiB RSS against a 900 MiB budget, and at rest the reader woke
about four times a second. This note records where both came from, what
Leafturn changed and what is left upstream.

## Results

Linux x86-64, glibc 2.44, Mesa 26.2.7, NVIDIA 620.70.06, sway 1.12 headless at
2560 × 1440 rendering on the Radeon 610M (`/dev/dri/renderD128`,
`ZED_DEVICE_ID=0x13c0`). The machine also has an RTX 5090, so the Vulkan loader
finds two drivers. Each run starts from an empty environment with a private
`HOME` and `XDG_RUNTIME_DIR`, no session bus, and `/proc/<pid>/environ` checked
before sampling. The book is the #54 one: `make-cbz.py`, 200 pages of 1988 ×
3056, sha256 `bc99f7fb…56d4`.

| Run | Before | After |
| --- | --- | --- |
| Turns, pinned like #54 (`--probe turns:135`, CPUs 0-3,16-19), peak RSS | 954, 954, 981 MiB (637–664 anon) | 639, 633, 648 MiB (315–331 anon) |
| Turns, pinned, `--low-memory`, peak RSS | 636 MiB (319 anon) | 467 MiB (150 anon) |
| Turns, unpinned (32 CPUs), peak RSS | 1730 MiB (1413 anon) | 646 MiB (329 anon) |
| One book open at rest, RSS | 493 MiB (177 anon) | 433 MiB (116 anon) |
| Wakeups at rest (all threads, voluntary + involuntary) | 4.00/s | 0.00/s over 30 s |

The turns rows were measured on the #54 benchmark branch (`bc26f41`, which has
`--probe turns`) with this change applied, the rest rows on `main`. Turn
latency stayed within the spread between runs: full viewport p50 145, 146
and 182 ms after against 145, 155 and 154 ms before, p95 200, 199 and 464 ms
against 301, 193 and 370 ms.

## Idle wakeups: `blocking` 1.7.0

At rest every thread was parked except `blocking-1` and `blocking-2`, two
voluntary switches a second each. They belong to the `blocking` crate's pool.
Since 1.7.0 (smol-rs/blocking#75) an idle pool thread exits only when the pool
is over its thread limit:

```rust
// blocking-1.7.0/src/lib.rs:295-304, Executor::main_loop
let timeout = Duration::from_millis(500);
let (lock, res) = self.cvar.wait_timeout(inner, timeout).unwrap();
if (Some(inner.thread_count) > inner.thread_limit.map(NonZeroUsize::get))
    && (res.timed_out() && inner.queue.is_empty())
```

`grow_pool` sets the limit to 500 on first use (`lib.rs:340-343`), so with a
handful of threads the first condition is never true and each thread loops on
its 500 ms timeout for the life of the process. 1.6.2 exits on the timeout
alone (`if res.timed_out() && inner.queue().is_empty()`). Upstream issue
smol-rs/blocking#83 (and #81) reports this. PR #84 fixes it and was still open
on 2026-11-25. 1.7.0 is the newest release.

Who starts the pool: a breakpoint on `blocking::Executor::schedule` in the
release binary hit five times at startup. Every hit was zbus running the
socket connect off-thread
(`zbus-5.19.0/src/address/transport/mod.rs:103`, `Task::spawn_blocking`) for
a connection that GPUI's family opens:

| Thread | Caller |
| --- | --- |
| `smol-1` | `gpui-pre-linux` `LinuxCommon::start_power_listener` → `listen_for_system_power_events` (`linux/platform.rs:164`, `:265`): system bus, logind `PrepareForSleep` |
| `Worker-0` | `gpui-pre-linux` `LinuxPlatform::on_power_mode_change` (`linux/platform.rs:619`): system bus, power profiles |
| `Worker-4` | `gpui-pre-linux` `XDPEventSource::new` (`linux/xdg_desktop_portal.rs:32`): portal settings |
| main | `accesskit_unix` `context::get_or_init_messages`: AT-SPI bus |
| main | `gpui-base` `reduce_motion::platform::follow`: portal settings |

The first three overlap, so the pool grows to two threads. Leafturn calls
none of these itself, and all of them are needed (sleep and wake, power
modes, appearance, accessibility, reduced motion).

**Fix in Leafturn.** Every dependent of `blocking` accepts 1.6 (`zbus` 5.19
asks for `^1.6.0`, `oo7` `^1.5.1`, `async-fs` and `smol` `^1.3.0`, `async-net`
and `async-process` `^1.0.0`), and no crate in the graph calls 1.7.0's one addition, `set_max_blocking_threads`.
`Cargo.lock` now has 1.6.2, and `lt-app` declares `blocking = "~1.6.2"` as a
development dependency, so `cargo update` cannot bring 1.7.0 back while that
line stands. `lt-app/tests/integration/idle_threads.rs` runs eight overlapping jobs on the
pool and requires every `blocking-N` thread to exit within 10 s. Against 1.7.0
it fails with eight threads still alive. Drop the pin once a fixed `blocking`
is released.

## RSS

### Anonymous memory: glibc's dynamic mmap threshold

The anonymous part grew with the number of CPUs: the same turns run peaked at
981 MiB on eight CPUs and 1730 MiB on 32. The decode service's own charge
stays under its 416 MiB cap either way, so the extra memory was held by the
allocator, not by the reader.

glibc's malloc serves a request from its own mapping only above
`M_MMAP_THRESHOLD`, and it raises that threshold to the size of each mapped
block the program frees, up to 32 MiB. The reader's first freed page buffer
(1988 × 3056 RGBA is 23 MiB) moves every later page buffer into a malloc
arena. An arena returns memory to the system only from the top of its heap,
and glibc gives threads that allocate at once separate arenas, up to eight per
CPU, so the high-water marks of the decode and upload threads add up. With the threshold fixed through
`GLIBC_TUNABLES` the pinned run peaked at 649 MiB, and capping the arenas at
two instead gave 709 MiB.

**Fix in Leafturn.** `lt_platform::allocator::fix_mmap_threshold`, the first
call in `main`, sets `M_MMAP_THRESHOLD` to 1 MiB with `mallopt`. A fixed value
also turns off glibc's dynamic adjustment. Page buffers and tiles get their
own mappings and go back to the system when dropped, while small allocations
stay in the arenas. A threshold the user sets through `MALLOC_MMAP_THRESHOLD_`
or `GLIBC_TUNABLES` wins. Where the C library is not glibc the call does
nothing. `lt-platform/tests/allocator.rs` checks through `mallinfo2` that a
4 MiB buffer is still mapped after two earlier ones were freed. Without the
call the second buffer comes from the heap and the test fails.

### File-backed memory: GPU drivers

About 330 MiB of the reader's RSS is mapped code, the same before and after,
measured at rest after one open:

| Mapping | RSS |
| --- | --- |
| NVIDIA's Vulkan driver and its EGL (`libnvidia-gpucomp`, `-glcore`, `-eglcore`, `-rtcore`, `-glvkspirv`, `libGLX_nvidia`, `libEGL_nvidia`) | 151 MiB |
| `libLLVM.so.23.1` (linked by both RADV and `libgallium`) | 92 MiB |
| `lt-app` | 34 MiB |
| Mesa GL (`libgallium`, `libEGL_mesa`, `libGLdispatch`) | 29 MiB |
| RADV and the Vulkan loader | 14 MiB |
| Other libraries and fonts | 12 MiB |

Other processes share most of these pages, which is the gap between RSS and
PSS. Hiding drivers from one run at a time (measurement only, not a fix) shows
what each costs:

| Run | RSS at rest |
| --- | --- |
| Default | 493 MiB |
| Only RADV for Vulkan (`VK_DRIVER_FILES`) | 450 MiB |
| Only Mesa for EGL (`__EGL_VENDOR_LIBRARY_FILENAMES`) | 316 MiB |
| Only RADV and only Mesa EGL | 331 MiB |
| Only RADV and no EGL vendor (wgpu's GL backend finds nothing) | 279 MiB |
| No EGL vendor (NVIDIA's Vulkan driver also fails without EGL) | 302 MiB |

Two loaders cause this, and neither is Leafturn code:

- **GPUI asks wgpu for GL as well as Vulkan.** `gpui-pre-wgpu` 0.3.12
  `WgpuContext::instance` (`src/wgpu_context.rs:480-488`) builds the instance
  with `Backends::VULKAN | Backends::GL`, and `select_adapter_and_device`
  enumerates `Backends::all()` (`:525`). `wgpu::Instance::new` does not read
  `WGPU_BACKEND`; only `Backends::from_env` does, and GPUI never calls it. GPUI
  also creates the instance itself in `WgpuRenderer::new`
  (`src/wgpu_renderer.rs:319`), so Leafturn cannot pass a narrower one. With only
  RADV installed, the GL backend maps 42 MiB of code (`libgallium` 28 MiB and
  14 MiB more of `libLLVM`; the two runs' totals also differ in anonymous
  memory, which varies by about 15 MiB between runs).
- **NVIDIA's Vulkan driver loads EGL.** The Vulkan loader opens every
  installed driver to enumerate devices. `LD_DEBUG=files` shows
  `libGLX_nvidia.so.0`, NVIDIA's Vulkan driver, opening `libEGL.so.1`, and
  glvnd then loading every EGL vendor, Mesa's included. This happens even
  though the reader renders on the Radeon, and it is about 150 MiB here.

Upstream disposition: ask `gpui-pre-wgpu` to honour
`wgpu::Backends::from_env()` and to create its GL instance only when no Vulkan
adapter can configure the surface. That keeps the software and GL fallback and
saves the GL driver wherever Vulkan works. Choosing Vulkan drivers
(`VK_LOADER_DRIVERS_SELECT`) is the user's or the distribution's call, not the
reader's.

## Reproducing

Each run isolates the reader in its own headless sway as
[`reader-session.sh`](../atlas-budget/reader-session.sh) does, with a private
`HOME` as well, then samples
`/proc/<pid>/smaps_rollup` every 50 ms, `/proc/<pid>/smaps` for the split by
mapping, and `voluntary_ctxt_switches` and `nonvoluntary_ctxt_switches` of
every `/proc/<pid>/task/*` before and after the rest window. To find the
pool's users, `gdb -batch` ran the release binary with a Python breakpoint on
the mangled symbol of `blocking::Executor::schedule` (from `nm`) that prints
a backtrace and continues.
