# Security Policy

Leafturn opens untrusted images, archives, books, themes, and media files on
users' workstations. We treat parser hardening, worker confinement, plugin
isolation, and local IPC boundaries as first-class security surfaces.

## Supported Versions

Leafturn is currently in pre-1.0 development. Security fixes are applied to the
default branch (`main`) and included in the next release.

| Version | Supported |
| --- | --- |
| `main` (pre-1.0 development) | Yes |
| Latest tagged release (once published) | Yes |
| Older snapshots or pre-releases | No |

## Reporting a Vulnerability

**Please do not open a public GitHub issue for suspected security
vulnerabilities.**

Report vulnerabilities privately through **GitHub Private Vulnerability
Reporting** on the Leafturn repository:

- <https://github.com/poipoi300/leafturn/security/advisories/new>

Include as much of the following as you can so we can reproduce and assess the
issue quickly:

- Affected crate, worker, or release version and commit SHA
- Operating system, architecture, and packaging format (native build, Flatpak,
  macOS bundle, Windows installer)
- Minimal proof-of-concept file or reproduction steps (e.g., malformed archive,
  image, theme, keymap, or CLI hand-off payload)
- Expected security boundary versus observed behavior and impact assessment

## Response and Disclosure SLA

| Milestone | Target |
| --- | --- |
| Initial acknowledgement | Within 72 hours (3 business days) |
| Triage and severity assessment | Within 7 calendar days |
| Progress updates during remediation | At least every 14 calendar days |
| Coordinated public disclosure | 90 days from report, or earlier by mutual agreement once a fix is released |

Critical vulnerabilities under active exploitation are prioritized for
expedited remediation and coordinated release. Credit in the security advisory
is offered to reporters by default unless anonymity is requested.

## Security Scope

The following surfaces are explicitly in scope for security reports:

### 1. Untrusted File and Archive Parsing

- Archive probing, directory traversal, symlink escapes, decompression bombs,
  and memory exhaustion in `providers/zip`, `workers/lt-archive-worker`, and
  `crates/lt-source`.
- Image, animation, and media decoding flaws (memory safety, integer or stride
  overflow, unbounded allocation, or infinite loops) across `providers/*`,
  `workers/lt-codec-worker`, `workers/lt-media-worker`, `crates/lt-raster`, and
  `crates/lt-fx`.
- Bounded parsing of user-edited JSON/JSON5/TOML and imported NeeView profiles
  in `crates/lt-json`, `crates/lt-settings`, `crates/lt-theme`, and
  `crates/lt-input`.

### 2. Worker Confinement Boundaries

- Out-of-process native workers (`crates/lt-format-host/src/worker.rs`,
  `workers/lt-codec-worker/src/confine.rs`) run with a sealed shared-memory
  arena, receive sources as read-only file descriptors rather than paths, and
  enforce `RLIMIT_AS` caps and per-call deadlines with kill and backoff
  disablement.
- On 64-bit little-endian x86 and Arm Linux, the host confines installed native
  plugins before executing their sealed payload. It sets `PR_SET_NO_NEW_PRIVS`,
  applies Landlock (ABI V1 or later) and seccomp-bpf, and passes only stdio,
  the protocol connection and its environment setting at entry. Dynamic GNU
  payloads receive file-level Landlock grants for the system interpreter and
  selected system libraries.
- Bundled Linux workers apply their own no-new-privileges, Landlock and
  seccomp-bpf restrictions before serving media. Access outside the applicable
  file, process, network, memory or time limits is in scope for both launch paths.
- Planned macOS Seatbelt and Windows Job Object confinement surfaces will fall
  under the same scope as they land.

### 3. Plugin and Script Trust Model

- **WASM format providers** (`crates/lt-format-host/src/wasm/mod.rs`) run in
  Wasmtime and may import only `lt:format/types`, `lt:format/source`,
  `lt:format/output`, and `lt:format/log` — never WASI filesystem, sockets, or
  environment variables — with per-store memory limits, a 10 ms epoch tick
  (`EPOCH_TICK`) enforcing per-call deadlines (2 s for `probe`; 15 s for
  `start`, `open`, `decode`, and `list` in `crates/lt-format-host/src/deadline.rs`),
  and poison-count disablement. Any sandbox escape, unauthorized host import,
  or resource-limit bypass is in scope.
- **Optional native codec packs** (such as `lt-archive-worker`, `lt-heif`, and
  `lt-media-worker` FFmpeg/GStreamer/libmpv backends) are untrusted-input
  parsers that must remain isolated behind worker boundaries.
- **Scripting** (`crates/lt-script`): the headless Luau host runs reviewed
  source in a fresh sandboxed VM with per-script grants, a heap cap and
  cooperative deadlines and cancellation. The opt-in Unix headless worker
  adds parent-enforced deadlines and validates replies before effects
  reach the coordinator. On Linux it requires `no_new_privs`, Landlock,
  seccomp and a 256 MiB process address-space cap (`RLIMIT_AS`) before it
  reads any request. If setup fails the worker refuses to start. Sandbox
  escapes, confinement failures, resource-limit bypasses and effects outside
  the approved grants are in scope. Reader integration, confinement on other
  platforms and packaged worker qualification are pending. Legacy NeeView
  `.nvjs` files are read as data for migration.
  See [RFC 0009](docs/rfcs/0009-luau-scripting.md).

### 4. Single-Instance Hand-Off and Local Privacy

- **Single-instance IPC** (`crates/lt-platform/src/instance.rs`): the primary
  process listens on `127.0.0.1` and requires a 16-byte random authentication
  token written to the profile's `instance.lock`, enforcing a 4 MiB message
  cap, a 100,000-argument cap, and a 2-second receive deadline while forwarding
  raw arguments verbatim (preventing `-`-prefixed flag injection and URI/path
  confusion). Token leakage, authentication bypass, cross-user hijacking, or
  argument injection is in scope.
- **Profile privacy and portals**: per-profile thumbnail caches must not leak
  private or encrypted books into shared OS caches without explicit opt-in, and
  Flatpak directory grants (`crates/lt-platform/src/grant.rs`) must respect
  portal boundaries.

## Out of Scope

The following are generally outside the security policy (though ordinary bug
reports are welcome in public issues):

- Issues that require the attacker to already execute arbitrary code as the
  local user (for example, modifying the installed `lt-app` binary or
  supplying a malicious native executable explicitly chosen by the user).
- UI layout glitches, visual artifacts, or ordinary crashes caused by
  malformed local state that have no confidentiality, integrity, or persistent
  availability impact.
- Vulnerabilities exclusively in upstream operating systems, Wayland/X11
  compositors, or GPU drivers unless Leafturn triggers them through unsafe
  input handling.
- Social engineering, phishing, or attacks requiring physical access to an
  unlocked workstation.
