# Spike D · Provider boundary

## Question

Can one format-provider contract (`lt:format@1`, WIT plus a Rust mirror) serve
built-in Rust providers, Wasmtime components and supervised native worker
processes safely and with acceptable overhead before the public plugin ABI is
frozen? The answer decides what changes before the WIT freeze, whether Wasm runs
in-process or in a worker, and which hot formats stay compiled in (PLAN §6.1,
§6.4, §13).

**Outcome: pass on every measured criterion, with one substitution.** PDFium is
not packaged here, so the native worker is libheif. The paged-document worker
that PLAN §6.4 requires before a freeze is still owed, so the WIT is a draft and
is not ready to freeze.

## What was built

| Piece | Where | Notes |
| --- | --- | --- |
| Draft contract | [`wit/lt-format@1/format.wit`](../../wit/lt-format@1/format.wit) | `lt:format@1.0.0`: `types`, `source` (host `byte-source` resource, bounded `read-at`), `output` (host `frame-sink`: `reserve` → `write-rows` → `commit`), `log`, and `provider` (exports `info`, `probe`, `open`; guest `session` resource with `describe`, `decode`, `list`) |
| Rust mirror | [`crates/lt-format-api`](../../crates/lt-format-api) | `FormatProvider`, `Session`, `ByteSource`, `FrameSink`, shared `FrameBuf` validation, wire schema and SCM_RIGHTS transport. [`tests/wit_mirror.rs`](../../crates/lt-format-api/tests/wit_mirror.rs) parses the WIT with `wit-parser`, traces the Rust types with `serde-reflection`, and fails on any field, case or function drift. The bindgen conversions on both sides match exhaustively, so drift also breaks the build |
| Host | [`crates/lt-format-host`](../../crates/lt-format-host) | registry with deterministic selection, Wasmtime executor, worker supervisor, sources and metering, and the §6.7 conformance harness |
| Worker runtime | [`workers/lt-codec-worker`](../../workers/lt-codec-worker) | serves any `FormatProvider` over the wire protocol and confines itself with Landlock and seccomp |
| Providers | [`providers/`](../../providers) | `lt-png` (built-in), `lt-png-guest` (the same code as a component), `lt-heif` + `lt-heif-worker` (system libheif), `lt-fault` / `lt-fault-guest` (fault injection), `lt-format-guest` (guest SDK: `export_provider!(T)`) |
| Conformance in CI | [`providers/conformance`](../../providers/conformance) | `build.rs` builds the guests for `wasm32-unknown-unknown` and wraps them with `wit-component`. The Wasm and worker suites run under nextest on every CI run; the worker suite is Linux-only |
| Harness | [`spikes/d-provider-boundary`](../../spikes/d-provider-boundary) | measurement scenarios plus the raw results in [`d-provider-boundary/`](d-provider-boundary/) |

Tooling: `cargo component` is not installed. Guests are built with
`wit-bindgen` 0.63 macros for `wasm32-unknown-unknown` (added with `rustup
target add`, and now listed in `rust-toolchain.toml` so CI installs it), then
wrapped with `wit-component` 0.263. `wasm32-wasip2` was not used: its std
imports WASI, which the host deliberately refuses to link.

`lt-source` seam: spike C owns `lt-source`, so it was not touched.
`ByteSource` in `lt-format-api` is the seam, and `lt-format-host::source`
provides `FileSource` and `MemorySource` meanwhile.

Spike C has since merged its own `lt_source::ByteSource`: `io::Result`
reads, a seek class, `Send + Sync`, no descriptor. It does **not** implement
the provider-facing trait. Two traits are right, because one is the host IO
layer and the other mirrors the WIT, but they need an adapter in
`lt-format-host::source`. The adapter maps IO errors to `ReadError` and
forwards a read-only descriptor, which `lt_source::FileSource` does not expose
yet. That adapter is listed below as a follow-up.

## Setup

| Item | Value |
| --- | --- |
| Measured revision | `de400c3` (branch `spike/d-provider-boundary`) |
| CPU | AMD Ryzen 9 9950X3D, 16 cores / 32 threads |
| RAM | 92 GiB |
| OS | Arch Linux, kernel 7.3.4-zen2-2-zen, Landlock ABI 9 |
| Toolchain | Rust 1.100.0, release profile |
| Runtime and libraries | Wasmtime 50.0.2 (Cranelift, `OptLevel::Speed`, epoch interruption), wit-bindgen 0.63.0, wit-component 0.263.0, png 0.18.1, libheif 1.23.7 via libheif-rs 3.0.0 (libde265 1.1.3 decoder), landlock 0.4.7, seccompiler 0.5.0 |
| GPU, display | not involved |
| Machine state | shared with other Phase 0 builds; load average 3.8–4.5 on 32 threads during the reported runs |
| Fixtures | `conformance::fixtures::png(512)` and `png(4096)`: a gradient with per-pixel noise (32 MB PNG at 4096²). `lt-fault` `tile` mode is a 512² frame with no decode. `gradient-512.heic` is the same pixels through `heif-enc -q 90` |
| Cache state | app-warm: providers loaded and sessions open before timing. Sources are in memory (`MemorySource`), so worker sources are spooled into a sealed memfd at open. Page cache warm |
| Command | `cargo build --release --locked -p d-provider-boundary --bins && target/release/d-provider-boundary docs/spikes/d-provider-boundary/run-N.json` |
| Runs | 3 full runs ([run-1](d-provider-boundary/run-1.json), [run-2](d-provider-boundary/run-2.json), [run-3](d-provider-boundary/run-3.json)); each rewrites its file after every scenario |

Per-tile samples are interleaved pairs: a built-in decode, then the executor's
decode of the same bytes into fresh host memory, after 20 warm-up pairs.
*Overhead* is the per-pair difference. Each timing ends when the committed
frame is in the caller's `FrameBuf`.

## Pass criteria (PLAN §13, spike D)

| Criterion | Threshold | Statistic |
| --- | --- | --- |
| Adapter overhead per 512 px tile | ≤ 2 ms | p95 of per-pair overhead, per executor |
| Throughput of the same algorithm | ≥ 70% of native | median MP/s on a 4096² PNG |
| Wasm PNG guest built against the draft WIT | builds and passes conformance | — |
| Native worker built against the draft WIT | PDFium named; libheif substituted | — |
| Reload | component reload works, cached | load time |
| Invalid-output rejection | bad stride, dims, oversize rejected | typed error, provider survives |
| CPU / memory / time cutoffs | runaway calls stopped, host survives | time to typed error |
| Worker crash or restart | no host state lost | sessions keep working |

Fail response (PLAN §13): keep the semantic contract and adjust buffers before
freezing the WIT, keep hot formats compiled in, and delay public native
installs.

## Results

Values are the three runs as run-1 / run-2 / run-3. Times are in µs unless
marked.

### Adapter overhead per 512 px tile

| Workload and executor | Samples per run | Built-in p50 | Executor p95 | Overhead p50 | **Overhead p95** | Threshold | Result |
| --- | --- | --- | --- | --- | --- | --- | --- |
| Null tile (fault `tile`, no decode), Wasm in-process | 500 | 43 / 44 / 44 | 145 / 146 / 153 | 94 / 93 / 94 | **101 / 102 / 109** | 2000 | pass |
| Null tile, native worker | 500 | 43 / 43 / 44 | 100 / 122 / 117 | 51 / 52 / 53 | **57 / 75 / 70** | 2000 | pass |
| Null tile, Wasm in a worker | 500 | 44 / 43 / 44 | 218 / 200 / 219 | 145 / 142 / 149 | **168 / 155 / 165** | 2000 | pass |
| PNG 512², Wasm in-process | 500 | 2228 / 2195 / 2205 | 2758 / 2784 / 2727 | 511 / 498 / 499 | **536 / 548 / 524** | 2000 | pass |
| PNG 512², native worker | 500 | 2187 / 2181 / 2186 | 2785 / 2870 / 2505 | 178 / 202 / 211 | **586 / 599 / 307** | 2000 | pass |
| PNG 512², Wasm in a worker | 500 | 2207 / 2218 / 2217 | 3129 / 3082 / 3122 | 619 / 622 / 624 | **896 / 800 / 921** | 2000 | pass |
| HEIC 512², libheif worker vs libheif in-process | 100 | 21959 / 21812 / 22257 | 23197 / 23191 / 23298 | 107 / 121 / 102 | **1061 / 1434 / 1070** | 2000 | pass |

The null tile isolates the crossing: host-owned memory, eight 128 KiB
`write-rows` calls, validation and one copy into the caller's frame. The PNG
rows add the codec running slower as Wasm. Open plus describe, at p50: Wasm
12–13 µs, worker 91–120 µs including the spool of a 0.6 MB source.

### Throughput (4096² PNG, 16.8 MP, 64 MiB output; 7 decodes per executor per run)

| Executor | MP/s | Relative to built-in | Threshold | Result |
| --- | --- | --- | --- | --- |
| Built-in | 132.2 / 141.8 / 142.8 | 1.000 | — | — |
| Wasm in-process | 110.4 / 113.6 / 114.8 | **0.835 / 0.801 / 0.804** | ≥ 0.70 | pass |
| Native worker (same Rust code) | 124.0 / 133.0 / 133.3 | 0.938 / 0.938 / 0.933 | ≥ 0.70 | pass |
| Wasm in a worker | 100.9 / 109.2 / 107.9 | 0.763 / 0.770 / 0.755 | ≥ 0.70 | pass |

SIMD A/B, same idle machine, two runs each. With `-Ctarget-feature=+simd128`
the guest reached 0.718–0.730 of native, against 0.806 without it, and the
512² tile was about 0.2 ms slower. Rust's autovectorised PNG filters lower
poorly to Wasm SIMD under Cranelift, so guests build without `simd128`
(commit `de400c3`). A first run with SIMD under load average ~28 gave noisy
tails; those numbers are not used.

### Reload and compile cache (PNG component, 201,610 bytes)

| Measure | p50 | p95 |
| --- | --- | --- |
| Uncached compile (4 per run) | 16.7 / 16.3 / 16.5 ms | 17.0 / 17.3 / 17.3 ms |
| Load from precompile cache, keyed by SHA-256 and engine compatibility hash (20 per run) | 126 / 124 / 124 | 161 / 147 / 141 |
| Instantiation plus `info` | 13 / 13 / 12 | 42 / 17 / 21 |

The first load misses the cache and every later one hits. Compilation stays off
the page-turn path (PLAN §6.3): it costs 17 ms once per component and Wasmtime
version.

### Per-session reads (`MeteredSource`, open + describe + one full decode)

| Source | Executor | `read_at` calls | Bytes read / file bytes |
| --- | --- | --- | --- |
| PNG 512² (581 KB) | built-in, Wasm | 5 | 1.45 |
| PNG 2048² (8.2 MB) | built-in, Wasm | 34 | 1.03 |

The two executors issue identical reads. The excess is the 256 KiB header read
at open, which decode repeats because PNG is not random access. Worker reads go
straight to the descriptor and are not metered on the host.

### Cutoffs and recovery (10 samples per run, 100 ms deadline)

| Scenario | p50 | max | Result |
| --- | --- | --- | --- |
| Looping Wasm guest → `limit-exceeded(deadline)` | 104.4 / 104.5 / 104.2 ms | 110.5 / 110.6 / 110.6 ms | pass; host survives, instance poisoned |
| Over-allocating Wasm guest → `limit-exceeded(memory)` | 41 / 33 / 46 µs | 99 / 38 / 71 µs | pass; fresh instance probes |
| Hung worker → killed, `limit-exceeded(deadline)` | 106.8 / 107.4 / 107.3 ms | 108.8 / 108.6 / 107.9 ms | pass; process reaped |
| Worker crash (`abort`) → next probe on a new worker, zero backoff | 3.0 / 3.0 / 2.9 ms | 3.2 / 3.4 / 3.5 ms | pass |
| Confined worker start (spawn, hello, confine) | 2.7 / 2.9 / 2.8 ms | 3.5 / 4.1 / 3.8 ms | — |

These Wasm cutoffs were measured when a deadline was a count of 10 ms epoch
ticks (deadline/10 + 1). On the macOS CI runner under coverage the ticker's
10 ms sleeps stretched about threefold, and a 200 ms deadline cut off after
663 ms. The epoch now only schedules a check: each tick compares a
wall-clock deadline and either traps or runs one more tick. A cutoff can no
longer land early, and it lands within one actual tick after the deadline
however slowly the ticker runs. On an idle Linux machine the bound is the
same 10 ms or so. The Wasm cutoff row was not re-measured after this
change; the conformance suite pins the new bound, and a review reproduced it
with sleeps stretched 3× and 6×.

Behaviour pinned by tests (CI, not timed):

- **Invalid output:** bad stride, wrong dimensions, oversize, rows past the
  end and missing commit return `output-rejected`, and output above the arena
  returns `limit-exceeded(output-bytes)`. This holds for both Wasm and worker,
  and the provider keeps serving. A format other than the described one is
  rejected by the shared `FrameBuf` (unit-tested, not driven through an
  executor).
- **Untrusted metadata:** a listing page above its limit returns
  `limit-exceeded(entries)`, a cursor that does not advance and an orientation
  outside 0..=8 return `output-rejected`. These checks run at the Wasm and
  worker boundary.
- **Poisoning:** three poisons disable a Wasm provider for the session.
- **Worker failures:** four failures disable a worker. Restarts follow 100 ms,
  400 ms and 1.6 s by default.
- **Memory cap:** a worker over its `RLIMIT_AS` aborts and is replaced, with
  its stderr tail kept.
- **No host state lost:** a session opened before a worker crash keeps its
  handle and reopens on the replacement worker.

### Limits and memory

| Measure | Value |
| --- | --- |
| Smallest caps the `wit-component` Rust guest instantiates under | 3 core instances, 2 tables, 1 memory |
| Peak guest linear memory, 2048² PNG decode | 2.4 MiB (rows stream to the host) |
| 10,000-entry listing, 256 per page | constant guest memory and worker RSS (< 1 MiB growth on a second full listing) |

### Confinement (Linux, measured)

The worker sets no-new-privs. It enforces Landlock ABI 9 with every filesystem
and network right handled, no path or port rules, and the abstract-socket and
signal scopes. A seccomp allow-list returns `EPERM` for everything else:
`socket`, `connect`, `execve`, `kill`, `clone` without `CLONE_THREAD`,
`tgkill` outside the worker's own process, and `prctl` other than
`PR_SET_NAME`. `openat` is allowed only when Landlock is enforced. `clone3`
answers `ENOSYS`, so libc falls back to `clone`. Workers are non-dumpable and
start with `RLIMIT_CORE=0`, `PR_SET_PDEATHSIG` and an `RLIMIT_AS` cap. They are
forked from one process-lifetime spawner thread, because the death signal
follows the forking thread.

A spec that requires confinement (the default) refuses a worker unless
`/proc/<pid>/status` shows no-new-privs and seccomp mode 2 and the worker
reports a Landlock ABI. A worker that can only offer process isolation must
be started with `confine: false`, explicitly.

Measured in tests: `open` of a readable file gets `EACCES`, TCP connect gets
`EPERM`, spawning a process fails, raw fork gets `EPERM`, and threads and held
descriptors still work. libheif and libde265 decode under full confinement,
bit-identical to in-process.

Known gaps, measured:

- **Path metadata stays visible.** `stat` of any path succeeds, because Landlock
  does not govern it and glibc's `fstat` is `newfstatat`. Contents stay
  unreadable.
- **Wasm in a worker cannot confine today.** Wasmtime starts its compile and
  epoch threads before the hello, and the worker confines only while
  single-threaded, so the host refuses it under the default spec. The harness
  measures it with `confine: false`. `RLIMIT_AS` would also stop
  instantiation, because Wasmtime reserves gigabytes of address space per
  memory.

macOS (Seatbelt or an XPC helper, `shm_open` arena, `SO_NOSIGPIPE`) and Windows
(restricted token, Job Object, `DuplicateHandle`) are design-only. The worker
executor and transport are compiled for Linux only.

## Decision

| Criterion | Result |
| --- | --- |
| Adapter overhead p95 ≤ 2 ms per 512 px tile | **pass** for every executor (worst: Wasm in a worker, 0.92 ms for a full PNG tile) |
| Throughput ≥ 70% of native | **pass**: Wasm 80–84%, worker 93–94%, Wasm in a worker 76–77% |
| Wasm PNG guest built independently | **pass**, through the guest SDK. `cargo component` was not needed |
| Native PDFium worker | **substituted** with libheif, which passes. PDFium is a follow-up |
| Reload, invalid output, cutoffs, restart without state loss | **pass** |

**Before the WIT freeze**

- **Keep:** the semantic contract, host-owned output and the session resource.
- **Change:**
  1. Add container member access (`open-member` returning a child
     `byte-source`). Archives cannot be expressed without it.
  2. Keep `lt:stream@1` (video and 3D) as its own package.
  3. Write down the typed `limit` enum and `output-rejected`, which this draft
     adds to PLAN's error list.
  4. Make PLAN state that `probe` is infallible for providers but fallible
     through executors.
  5. Give `open` and worker start their own deadlines. Start covers
     provider initialisation (plugin loading, compiling a hosted component)
     and defaults to 15 s. A worker restarts inside the next call, under the
     supervisor lock, so a probe on a crashed worker can take start plus
     probe: 17 s at the defaults, against PLAN's 2 s probe. Before shipping,
     restart in the background and fail fast with `worker-gone` meanwhile.
  6. Add an error for a host precondition breach: a writable source
     descriptor is reported as `dependency-missing` today.
  7. `probe` may call `log` (the guest SDK reports provider probe errors that
     way); the WIT now says so, and listing cursors must strictly increase.
  8. Replace "one instance, one table" in PLAN §6.3 with the measured 3
     instances, 2 tables, 1 memory.
- **Buffers:** `write-rows` copies the batch twice: the canonical-ABI lift,
  then the frame copy. That costs about 0.1 ms per 1 MiB tile, so no
  buffer-sharing redesign is warranted.
- **Before freezing:** the paged native worker (PDFium) and an animated provider
  must exist (PLAN §6.4).

**Where Wasm runs.** The PLAN default stands: Wasm runs inside a codec worker
process. The process boundary costs 0.06–0.15 ms per tile on top of in-process
Wasm, and throughput drops from about 81% to 76% of native; both stay well
inside budget. It buys containment of Wasmtime or Cranelift faults.

Two worker changes must land before it ships:

- Confine first, then start Wasmtime. The component bytes arrive by
  descriptor, and executable mappings come through the `mprotect` seccomp
  already allows.
- Replace `RLIMIT_AS` for Wasm workers with Wasmtime's own limits plus a cgroup
  `memory.max`.

Until then, and on macOS and Windows, run in-process Wasm only for first-party
or signed components. In-process Wasm already survived every runaway case
measured here.

**Hot formats stay compiled in.** JPEG, PNG, GIF, WebP and ZIP stay built-in.
Wasm costs 0.5 ms per 512 px tile and about 20% throughput on PNG, which a page
turn should not pay. HEIF and AVIF ship as the separately packaged, confined
libheif worker (PLAN §11 licence and patent exposure). Its overhead is 0.1 ms
p50 on a 22 ms decode.

**Phase 1 can start** on the provider trait as drafted: built-ins implement
`FormatProvider` directly, and the registry and conformance harness are
product code. The public plugin ABI stays unfrozen.

## Follow-ups

| Owner | Next step | Closes when |
| --- | --- | --- |
| Formats | PDFium worker on a machine with PDFium (paged `list` + page `decode`), against this WIT | the worker passes `providers/conformance` and the per-tile budget |
| Formats | animated provider (GIF/APNG frames, host clock) | a third provider shape exists, so the freeze criterion is met |
| Plugins | adapter from `lt_source::ByteSource` to `lt_format_api::ByteSource` in `lt-format-host::source`, with `lt_source::FileSource` exposing its descriptor; then `open-member` / child sources in the WIT | the archive conformance case pages and extracts through it |
| Plugins | Wasm worker that confines before starting Wasmtime and caps memory with a cgroup | `confinement.seccomp` reads true for the Wasm worker in the harness |
| Platforms | macOS worker (`shm_open`, `SO_NOSIGPIPE`, Seatbelt or XPC) and Windows (`DuplicateHandle`, Job Object, restricted token) | the worker suite runs on those CI lanes |
| Plugins | trust levels, manifest and hash enablement (PLAN §6.3): not built in this spike | an unsigned plugin starts disabled in the registry |
| Release | repeat the tile and throughput runs on the idle §12 reference machines (5600G, M1) | numbers recorded per lane |

Repeat on every Wasmtime upgrade: compile time, cache-hit load, the per-tile
and throughput tables, and the guest limit search. Wasmtime's component
lowering decides both crossing cost and instance counts.

Coverage note: guest-side glue in `lt-format-guest` runs only inside Wasm,
where LLVM cannot measure it. The conformance suites exercise it end to end,
and only its import-free exports are measured natively. The `pre_exec` body of
the worker spawn runs between fork and exec and is likewise unmeasured.
