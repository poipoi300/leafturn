# RFC 0174 · The `lt:format@1` component boundary

Issue [#174](https://github.com/poipoi300/leafturn/issues/174) carries the
pre-freeze changes from [Spike D](../spikes/d-provider-boundary.md). The
interface is a draft pending the release decision for the confined Wasm
executor.

## Reading a container member

The provider lists members with opaque, session-local tokens. The host
passes one token and an unpacked-byte ceiling to `session.open-member`.
The provider returns an owned `member-byte-source` with a fixed length and
positional reads at up to 1 MiB per call. A member may be empty. Dropping the
source releases it. A component trap discards the instance and its resources.

The WIT `source.byte-source` is an imported resource supplied by the host.
`provider.member-byte-source` is exported so the component can implement
reads against its own unpacked data. The Rust SDK implements that resource
over the bytes returned by `Session::read_member`. In turn, the Wasmtime
executor implements the same Rust operation by opening the resource,
checking its reported length, collecting its bytes and dropping it. Each
step runs under a single open deadline. A call that fails yields no partial
bytes. Still and document providers can return `unsupported`. A member
over the caller's ceiling returns `limit-exceeded(output-bytes)`. An
inconsistent read returns `output-rejected`.

Components built against the earlier draft need to be rebuilt against the
updated WIT, including still providers. The SDK starter demonstrates the
`unsupported` implementation. The native worker wire version and its
bounded `ReadMember` exchange continue to serve native archive providers.
PDF geometry, zoom and outlines retain the native extension in [RFC
0160](0160-document-provider-extensions.md).

## Host source adapter

The IO-level `lt_source::ByteSource` admits short reads before EOF. The
adapter fills an in-bounds request, retrying interrupted reads and
reporting IO failures as `read-error.io`. Provider reads therefore report a
short result only at EOF. A plain local file can forward a native
attachment for the same bytes. An injected medium uses its routed bytes,
including when the worker supervisor must spool the source. The file
identity used for book history comes from the open backing file.

## Errors and deadlines

The typed `limit` cases identify which budget expired. `output-rejected`
reports a frame, listing, description or member response that violates the
contract. WIT `probe` returns a verdict and can log, and executor `probe`
also reports traps, worker failures and deadlines.

Worker startup gets 15 seconds for the hello. Ordinary probe exchanges get
2 seconds. Open, describe, decode and list each get 15 seconds by default.
Once an exchange detects a transport or protocol failure, the supervisor
launches a replacement after backoff and validates its hello in the background.
Requests during backoff and startup return `worker-gone`. The supervisor
resumes the backoff sequence if a replacement fails, and publishes a new
generation after a successful hello. Existing logical sessions keep their
source attachments and can reopen using the open deadline on that generation.
A component session that has issued member tokens returns `session-expired`
after replacement. Relisting in a fresh session gives the caller valid tokens.
PDF recovery waits for the replacement's hello before spending its retry.

The Wasmtime epoch check bounds guest execution. A synchronous host input
read runs on the caller's thread and depends on the source returning.

## Linux Wasm worker

The launcher starts the trusted `lt-wasm-worker` helper with its memory
held one of two ways (`WorkerBound`). In a scope, it runs the helper through
`systemd-run` in a transient systemd user scope with a finite cgroup v2
`memory.max` and zero `memory.swap.max`. Under an address-space limit, it
starts the helper as its own child with `RLIMIT_AS` soft and hard at the
cap and `oom_score_adj` at 1000, and passes `--address-space` first. Before
either exec, the launch marks every descriptor above the protocol
connection close-on-exec, so the helper holds only stdio and that
connection, never a descriptor the reader left open. The helper checks its
caps and installs Landlock and seccomp while single-threaded. It then reads
raw component bytes from the sealed attachment, starts Wasmtime, and
compiles with the configured guest memory limit; under an address-space
limit, each linear memory reserves exactly its grant, never moves, and the
component compiles on the helper's own thread. The worker cap covers the
compiler and the rest of the worker process. The worker also limits a
component member to the smaller of the arena size and the caller's
ceiling. The supervisor requires the helper's confinement report and
checks the kernel's seccomp, no-new-privileges and cgroup or address-space
state before publishing the worker. A failed check fails the launch.

The plugin loader starts every Wasm plugin through this launcher when
the application gives it the helper (`Loader::with_wasm_worker`). The
reader does so when it finds `lt-wasm-worker` beside itself and
`Loader::probe_wasm_worker` finds a bound: the helper, started with
`--probe <cap>` both in the same kind of scope and under the smallest
address-space limit a plugin gets, checks that cap, confines itself and
exits. A scope is preferred when its probe passes in time; one that gets
no answer while the address-space probe passes yields to the address-space
limit for the session. When the system answers that it cannot run
the helper either way, Wasm plugins run in the reader's process and its
banner says so; when neither probe passes and one gets no answer in time,
they wait for the worker instead (RFC 176). The Linux tarball and the
Flatpak ship the helper. The Flatpak's manifest may not reach the systemd
user manager, so there the helper runs under an address-space limit.
`lt:stream` remains a separate contract for long-running media.

## Conformance

The WIT mirror checks the exported resource and SDK copy. The EPUB
conformance test reads stored and deflated members through the component
using a routed host source. The worker tests hold a replacement before its
hello, exercise the probe latency and confirm that the original session
can reopen. PNG, the native PDFium worker and the GIF, APNG and WebP
tests preserve their still, paged and animated conformance paths.
The Linux scope test runs the same helper entry point, checks confinement
and the kernel cap, compares PNG pixels and exercises replacement after
the worker's memory cutoff. The plugin tests enable the SDK starter as a
user would, decode through the worker, check its scope's cap and swap or
its address-space limit and OOM score, its seccomp and no-new-privileges
state, kill it and decode again. The EPUB guest starts under the address
space its grant gives it. The probe tests check that the probe prefers a
scope exactly where the user manager grants one, and finds the
address-space limit when the user manager is out of reach. Without a user
manager the scope tests report why and pass, unless `LT_REQUIRE_WASM_SCOPE`
is set; the address-space tests always run.
