# RFC 176 · Plugin distribution, trust and review

Issue [#176](https://github.com/poipoi300/leafturn/issues/176) · Implements
PLAN §§6.3 and 6.7 on the provider boundary that
[Spike D](../spikes/d-provider-boundary.md) measured. Adds four config
schemas: the plugin manifest, the plugin manager's state file, the flat
settings a plugin declares, and the signed plugin index.

A format plugin is code someone else wrote, handed every book the reader
opens. Leafturn finds plugins without running them, shows the user what each
asks for and its exact hash, runs only what the user approved, and holds a
running plugin to that approval. `lt-format-host::plugins` implements all of
it; `sdk/` is what a plugin author needs.

## A plugin package

A plugin is a directory:

| File | Required | Holds |
| --- | --- | --- |
| `leafturn-plugin.toml` | yes | the manifest, at most 64 KiB |
| the payload | yes | the file the manifest names, at most 512 MiB |
| `LICENSE` | yes | the license text, not empty, at most 1 MiB |
| `leafturn-plugin.toml.minisig` | no | a minisign signature of the manifest's exact bytes |

Every file must be a regular file inside the directory: a symlink, device,
FIFO or directory in its place makes the plugin invalid, and the file is not
read. The directory is opened once and its files are opened relative to that
handle, so renaming or replacing the directory meanwhile cannot mix two
plugins, and a name that leaves the directory is refused. Each file is
opened without following a link or waiting on a FIFO and checked once open,
so a file swapped in after a check is still refused. On Windows, a cloud or
deduplicated file, a reparse point that is still the same file, is reopened
to be read.
Nothing else in the directory is read or installed.

## Discovery

Plugins are searched for in this order (PLAN §6.7):

1. each `--plugin-dir`, in the order given; such a directory may also be one
   plugin itself,
2. `plugins/` beside the program, in portable mode,
3. `plugins/` in the user's data directory,
4. the read-only system directory: `/usr/lib/leafturn/plugins` on Linux,
   `/Library/Application Support/Leafturn/Plugins` on macOS and
   `%ProgramData%\Leafturn\Plugins` on Windows.

Each immediate subdirectory not starting with `.` is a plugin directory. A
provider ID found in an earlier root shadows the same ID later on; the
shadowed copy is listed but never used. Two directories with one ID in the
same root conflict: neither is used, and neither are copies of that ID in
later roots. A plugin with a built-in provider's ID is listed apart and never
runs; the built-in keeps its ID. Installs go to the portable directory in
portable mode and to the user directory otherwise.

**Nothing runs on discovery or install.** Discovery opens regular files,
reads them within their size limits and hashes the payload with SHA-256.
Installing checks a directory the same way, copies the four files into a
hidden folder beside the target, checks that copy as discovery would, and
only then swaps it in by rename. The target is the folder the install
directory already holds for that provider ID, whatever its name, or else
`<root>/<provider ID>/`, which an install also repairs when discovery
refuses the copy there but its manifest names the ID. An install directory
that holds the ID twice, another folder in the way at
`<root>/<provider ID>/`, or a target that holds anything besides its four
files refuses the install, as does a hidden folder left by an earlier
install that holds anything else, which stays as it is. Installing deletes
only the four files of the copy it replaces, or of such a leftover, and
then the empty folder; a target that is a symbolic link is replaced as a
link, and what it points to is left alone. No payload is compiled, mapped
as code or started until the user approves it.

## `leafturn-plugin.toml`

```toml
schema = 1

[plugin]
id = "org.example.netpbm"          # reverse DNS: 2+ labels of a-z, 0-9 and inner '-'
name = "Netpbm images"             # 1-64 characters, one line
version = "0.1.0"                  # 1-32 of letters, digits, '.', '+', '-'
api = "1.0"                        # the lt:format major.minor it was built against
kind = "wasm"                      # "wasm" or "native"
payload = "netpbm.wasm"            # one file name inside the directory
sha256 = "6f1e…"                   # optional; required for a signed manifest
license = "MIT"                    # the SPDX expression shown beside LICENSE
description = "Opens binary PGM and PPM images."   # optional, may span lines
authors = ["A. Author <a@example.org>"]             # optional, at most 16
homepage = "https://example.org/netpbm"            # optional, shown as text

[provides]
media = ["still"]                  # lt:format media-class names, at least one
extensions = ["pgm", "ppm"]        # lower case, no dot; which files become pages

[capabilities]
request = []                       # named capabilities, below
memory-mib = 256                   # optional ceiling, below

[[settings]]                       # optional flat settings, below
key = "gamma"
label = "Gamma"
type = "float"
default = 1.0
min = 0.5
max = 2.0
```

- `schema` is the integer `1`; any other value fails. Unknown tables and
  keys fail, so a misspelled request is never silently dropped.
- `api` loads when its major equals the host's and its minor is at most the
  host's (PLAN §6.4). A manifest for another API is invalid on this host.
- `payload` may not contain `/`, `\` or `:`, be `.` or `..`, or name one of
  the package's other files.
- When `sha256` is present the payload must hash to it, or the plugin is
  invalid.
- A loaded provider must report `id` from `info`, and only `provides.media`.
  Its extensions are the manifest's, whatever it reports: they decide which
  files in a folder or archive become pages, and never which provider opens
  one.

## Capabilities and grants

Every plugin gets the default grant (PLAN §6.3): positional reads of the
source it is handed, its output sink and rate-limited logging. No path,
directory listing, second file, environment, network, process or clipboard.
A Wasm plugin can reach nothing more, because its world links nothing more.
For installed native workers, the Linux host applies confinement before
execution. It passes only the worker descriptor setting in the environment.
Anything more is a named capability in `capabilities.request`:

| Name | Grants | Kinds | Provided in API 1.0 |
| --- | --- | --- | --- |
| `clock` | a monotonic clock | both | no |
| `random` | random bytes | both | no |
| `fs-read` | one host-picked read-only directory | both | no |
| `fd` | the opened source as a read-only descriptor | native | yes, and required |
| `present` | a host-created `lt:stream` | native | no |
| `hwdec` | frames from the host decode service | native | no |

`net` is reserved and refused. A capability that does not apply to the
plugin's kind fails the manifest, and a native manifest must request `fd`,
because a worker always receives its source as a descriptor. A plugin that
asks for a capability this host does not provide is listed but cannot be
enabled: the `lt:format` 1.0 world links no clock, random, directory, stream
or hardware interface yet.

`memory-mib` is a ceiling: a Wasm plugin's linear memory per instance
(default 256, at most 1024) or a native worker's address space (default
1024, at most 4096, since it includes code and thread stacks).

A **grant** is the media classes, the named capabilities and the memory
ceiling together. The manifest requests one; the user approves one. A loaded
plugin runs inside the approved grant:

- it starts only from the approved payload, which is re-hashed on the way;
- a Wasm instance's memory cap is the granted ceiling, and only the
  `lt:format` world is linked, so an import outside it fails the load;
- a native worker starts from a sealed in-memory copy of the approved
  payload, made and re-hashed at load, and a restart after a crash reuses
  that copy, so replacing the stored file changes nothing that runs. The
  payload must be a little-endian x86-64 or AArch64 ELF64 executable for its
  Linux host. Before loading it, the host caps its address space (`RLIMIT_AS`),
  sets no-new-privileges and applies Landlock and seccomp. The worker starts with
  stdio, the protocol connection and only its descriptor setting in the
  environment. The host requires Landlock ABI V1 filesystem rights and applies
  newer restrictions where supported. A setup error prevents execution. The
  launch reserves a temporary descriptor numbered at least 512, which the
  host's descriptor limit must accommodate.
  The hello exchange uses the existing `confine = false` setting because the
  host has already applied confinement. Bundled workers still apply and
  report their own confinement during hello;
- statically linked payloads start with no filesystem grants. For dynamic
  GNU SDK payloads the host grants execute and read access to the exact
  system ELF interpreter, plus read access to individual system files for
  libc, libgcc, libm, libdl, libpthread and librt in standard library roots.
  A read-only `/usr` runtime supplied by the host namespace can provide these
  same files when the namespace maps away root's UID. Custom interpreters,
  other shared libraries and libraries in nonstandard locations can prevent
  startup. Reload a plugin after system runtime files change so the host can
  rebuild its file rules. Landlock still allows some path metadata operations,
  such as `stat`;
- `ManagerConfig::new` runs Wasm plugins only. An application opts in to
  native plugins with `ManagerConfig::with_native`. An installed native
  payload still requires approval for its exact hash;
- a provider whose `info` reports another ID or an ungranted media class is
  not registered, and a probe that claims an ungranted media class is
  refused as `output-rejected`.

## Trust levels

Each provider has one level (PLAN §6.3):

- **`builtin`**: compiled into the application. Listed, and the user can turn
  it off; there is no payload to review.
- **`signed`**: `leafturn-plugin.toml.minisig` is a valid prehashed minisign
  signature of the manifest's exact bytes by a trusted key, and the manifest
  pins `sha256`, so the signature covers the payload, ID, version and
  request. Trusted keys are those the application bundles and those the user
  pins in the plugin manager. Only plugins signed by a key the application
  bundles may use `org.leafturn` or IDs under `org.leafturn.`; an unsigned
  plugin may use neither, and a key the user pins for a
  publisher cannot pass its plugins off as Leafturn's own. A pinned key that
  a later release bundles is trusted as bundled, and the next save drops the
  pin.
- **`user-wasm`**: an unsigned component. While it runs, a banner names it.
- **`user-native`**: an unsigned worker, off unless its exact hash is
  approved. While it runs, a banner names it.

The banner names each running plugin with the level of the payload that
runs. While an update waits, that is the approved copy's level when it was
approved; its signature cannot be checked again, so when the files on disk
are unsigned, or their key is no longer trusted, the approved copy counts as
unsigned and the banner names it.

A signature by a key Leafturn does not trust, whatever its form, leaves the
plugin at its unsigned level and says so. A signature by a trusted key that
does not verify or is legacy (not prehashed), an unreadable signature file,
or a trusted signature over a manifest without `sha256` blocks the plugin.
Where the system allows it, Wasm components, user-wasm or signed, run in
the confined Linux Wasm worker (RFC 174): a separate process under
Landlock and seccomp. Each instance's linear memory is still capped at the
grant. Where the systemd user manager grants one, the worker runs in a
transient scope whose `memory.max` is the grant plus the 256 MiB output
arena, four times the component's size and 256 MiB for the helper,
Wasmtime and the compiler, with swap off. Elsewhere, as in the Flatpak,
which must not reach the user manager, the reader starts the helper as its
own child under an address-space limit (`RLIMIT_AS`, soft and hard) of the
grant, the arena, four times the component's size and 512 MiB for the
helper's code, stacks and allocator, the guard regions around linear memory,
Wasmtime and the compiler; there each linear memory reserves only its grant,
and the component compiles on one thread. Such a worker shares the reader's cgroup, so it
is the kernel's first choice when memory runs out (`oom_score_adj` 1000),
and, like an installed native worker, its kernel memory (thread stacks
in the kernel, page tables) is not counted against the limit (#423). The reader
decides at each start, from the system alone, whether and how the worker
runs plugins: `lt-wasm-worker` must sit beside the reader, and a probe asks
at once for a capped scope from the user manager and for the helper under
the smallest address-space limit any plugin gets; the helper must confine
itself in either, and the scope wins when both pass. A plugin whose worker
then fails to start does not run; it never falls back to the reader's
process. Where the worker cannot run either way (a kernel without Landlock
or seccomp, a missing helper, macOS and Windows), Wasm components run in the
reader's process within their memory grant, as before; Spike D measured
every runaway case survived there. The reader then says why on standard
error, and the banner says which unsigned plugins run inside Leafturn.

Only definite answers both ways let Wasm components run in the reader's
process: the helper is missing, or `systemd-run` or the helper in its scope
exits with a failure and so does the helper under the address-space limit.
A probe that runs out of time, is killed by a signal, cannot start
`systemd-run` or the helper for want of processes, descriptors or memory,
or whose helper runs short of them while it checks its bound (it then
exits 75) got no answer, and a loaded machine or a user manager too slow
to answer must not decide confinement. A user manager that does not answer
while the helper confines itself under the address-space limit leaves the
worker there for the session. When neither way passes and one got no
answer, Wasm plugins stay off, with the reason on
standard error and the banner saying so, while the reader asks four more
times in the background, for up to about three minutes. If the worker
answers, they start in it for books opened from then on, and every open
window's banner changes. Otherwise they stay off until the reader
restarts, even if a later probe gets a refusal, since that can still be
about timing. A user manager that refuses outright, as when it is not yet
listening, is a definite answer.

## Review and updates

A discovered plugin starts **disabled**, whatever its trust level:
discovering a plugin is not enabling it. Its review shows the payload's
SHA-256, its size, its signer if any, and its request line by line.

Enabling applies a review: the provider ID, the exact hash and the exact
grant the user was shown. If the plugin changed in between, the review is
stale and nothing happens. Otherwise the payload is copied into the
approved-payload store, a directory of payloads named by their hash that
is created private to the user (mode 0700 on Unix), and the approval is
saved. Plugins load only from the store.

When an enabled plugin's payload changes, or its manifest requests anything
beyond the approved grant (a media class, a capability or more memory), it
waits for review. Meanwhile the approved copy keeps serving within the
approved grant, so a capability-expanding update never runs and never gains
anything until the user accepts it. If the approved copy is no longer stored,
or the application no longer runs its kind, nothing runs. A manifest that
asks for less than the approval runs with what it asks for. Every payload
change waits, at every level: native code never updates itself (PLAN §6.7),
and this host does not yet apply signed updates unattended.

Turning a plugin off keeps its approval, so turning the same payload back on
needs no second review; forgetting it drops the approval. Payloads no
approval names can be removed from the store.

A plugin with problems (a broken signature, a reserved ID, an unprovided
capability, or a kind the application does not run) is listed as blocked and cannot
be enabled or loaded. That includes an approved payload that gains a
problem, such as a signature that no longer verifies: it stops running. An
update with problems waits for review like any other change, and its
problems keep it from being accepted, while the approved copy keeps serving.

## `plugins.toml`

The plugin manager's file sits beside the other config files. A file that
does not load stops the manager and is never overwritten. Saves write a
sibling file, sync it, rename it over the old one and sync the directory, as
the store does for each payload it admits, so an approval revoked before a
crash stays revoked. Each sibling is a new file no other save or admission
shares, named with the process ID and a counter and created private to the
user (0600 for the state file; 0700 or 0600 for a payload), so concurrent
writers in one process never write the same file. A state file that
records a trust level that does not fit its plugin's kind, or an empty book
key, does not load.

```toml
schema = 1
disabled-builtins = ["org.leafturn.png"]

[index]
interval-days = 7                  # absent: fetch only when asked
last-serial = 12
last-fetch = 1764115200            # seconds since the Unix epoch

[open-with.extensions]
ppm = "org.example.netpbm"

[open-with.books]
"/books/scan.cbz" = "org.example.netpbm"

[[approval]]
id = "org.example.netpbm"
kind = "wasm"
trust = "user-wasm"                # signed, user-wasm or user-native, when approved
sha256 = "6f1e…"
enabled = true
media = ["still"]
capabilities = []
memory-mib = 256

[[trusted-key]]
name = "Example Co"
key = "RWQf6LRCGA9i53mlYecO4IzT51TGPpvWucNSCh1CBM0QTaLn73Y7GFO3"

[settings."org.example.netpbm"]
gamma = 1.5
```

Unknown tables and keys fail. Provider IDs, extensions and approval requests
follow the manifest's rules.

## Flat settings

Providers draw no UI (PLAN §6.6). A manifest declares at most 64
`[[settings]]`, each with a `key` (1-64 of `a-z`, `0-9`, `-`, unique), a
`label` (1-64 characters, one line), an optional `help` (up to 256), a
`type` and a `default` the setting itself accepts:

| `type` | Takes | Bounds |
| --- | --- | --- |
| `bool` | `true` or `false` | none |
| `int` | a whole number | `min` and `max`, both required |
| `float` | a finite number; whole numbers are read as floats | `min` and `max`, both required |
| `string` | one line of text | `max-length`, 1-4096, default 256 |
| `enum` | one of `choices` | 1-32 distinct choices of 1-64 characters |

A field that does not belong to the type fails. The host renders each
setting, checks every edit against its type and bounds, and stores values in
`plugins.toml`. A stored value the schema no longer accepts is ignored and
reported, and the default applies. Handing values to a running provider
needs an `lt:format` addition, which the frozen `lt:format@1` lacks
(#335).

## "Open with"

A user may choose the provider for an extension, or for one book under a key
the application gives it (its path). Choices route through the registry's
deterministic order: the book's choice first, then the extension's, then the
probe scores. A chosen provider must still claim the bytes; one that does
not, or that is not running, is skipped like any other, so the next in that
order opens the page. Choices are stored in `plugins.toml`. "Open with"
offers the active providers, those listing the extension first, says what a
book without a choice of its own falls back to, and keeps showing a choice
whose provider is off.

## The plugin index

The optional index is a catalog of installable plugins as JSON, with a
detached minisign signature:

```json
{
  "schema": 1,
  "serial": 12,
  "plugins": [
    {
      "id": "org.example.netpbm",
      "name": "Netpbm images",
      "version": "0.1.0",
      "kind": "wasm",
      "api": "1.0",
      "summary": "Opens binary PGM and PPM images.",
      "license": "MIT",
      "homepage": "https://example.org/netpbm",
      "url": "https://plugins.example.org/netpbm-0.1.0.zip",
      "sha256": "6f1e…",
      "size": 27713,
      "media": ["still"],
      "capabilities": [],
      "memory-mib": 256
    }
  ]
}
```

- The signature is checked first, offline, against the keys the application
  bundles as index keys; a key bundled only to sign plugins, or one the user
  pinned, cannot sign the index. Only then is the JSON parsed, at most 4 MiB
  of it.
- `serial` only grows, up to 2^53 - 1, and keeps growing across a change of
  key. An index older than the last one accepted is refused, so an old
  signed index cannot be replayed.
- Each bundled index key carries a floor: the serial of the newest index
  published when its release was cut. An index older than the highest
  floor among the bundled index keys is refused, whichever of them signed
  it, so a profile that has never accepted an index, or one an older
  release fetched with, cannot be handed an index older than its release.
  The floor is not saved; the next index accepted saves a serial at least
  as high.
- Entries follow the manifest's rules; `url` must be `https`, name a host
  and carry no user name, password or fragment, and `size` is at most
  512 MiB. An entry for another API is listed and not installable.
- A staged download is installed only if its manifest's ID, version, kind
  and API, its payload's hash and size, and its request all equal the
  entry's, and only as the plugin it was asked for. The copy being
  installed is what is checked, not the staging folder, which could change
  in between. It is then an ordinary installed plugin: disabled until
  reviewed. An update of an enabled plugin waits for review while the
  approved copy keeps serving, as any other update does.
- The index pins the payload and the request, not the rest of the package:
  the manifest's name, description and extensions, the license and the
  manifest's own signature are whatever the download holds, and the review
  shows them as such.

A release sets every index key's floor to the serial of the newest
published index when it is cut, and never above a published serial: a
floor ahead of the live index refuses every fetch until the index catches
up. The first official index carries serial 1, so a release cut before any
index is published sets the floor to 1, and `lt-app` refuses a floor of 0. A retired key is dropped from the release: while bundled, it could
still sign a new index with any serial above the floor.

The index is fetched only when the user asks, or on an interval of 1 to 90
days the user opts into; the default is manual. A fetch requests the index
and its signature and sends nothing else: no account, identifier, cookie or
usage data. An index already on disk, such as one the user downloaded, is
verified exactly as a fetched one.

The application names one index: its URL, the index keys that alone may
sign it, each with its floor, and any keys that sign only plugins. Every
key it bundles, index keys included, also signs plugins, so a plugin such a
key signs is `signed` and may use the `org.leafturn` IDs. Where the
official index is hosted and who keeps its key are not decided yet (#368):
until they are, `lt-app` names no index and bundles no key, so no index can
be fetched or trusted. Naming them later adds one URL and at least one
index key to `lt-app`; a URL without an index key is refused by a test.

### Fetching over HTTPS

`lt-plugin-fetch` fetches the index, its signature (by default the index URL
with `.minisig` added to its path) and the packages entries list. It is a
crate of its own, so the format host and the workers that link it carry no
network code.

- A request is a `GET` with a `Host` header and nothing else: no user agent,
  accepted types or encodings, cookie, credentials or body. A host name is
  sent in the TLS handshake (SNI). The proxy environment is ignored. Each
  request uses a client of its own, so no connection, cookie or TLS session
  links one request to the next.
- The server must prove its name to the system's root certificates, or to
  roots the application gives instead. Redirects are followed only to
  `https` URLs, to any host, at most five times.
- The index is read up to 4 MiB and its signature up to 4 KiB, and the
  signature must be UTF-8. Resolving the host and connecting may take 30
  seconds each, and fetching the index or its signature two minutes in all.
  A download has no overall deadline, but is dropped once the server stalls
  for a minute, and is refused once it passes its limit: the entry's
  `size`, plus 1/1024 of it for compression that does not shrink the
  payload, plus the other package files at their caps and 64 KiB of
  archive headers. The plugin manager enforces the limit too, whatever the
  source does.

A **package** is a ZIP archive, stored or deflated, whose root holds the
plugin directory's files. The manifest, the payload it names, `LICENSE` and
the optional signature are written into a hidden folder beside the install
target, each as a new file private to the user, within its cap; the payload
must be exactly the entry's `size`. Each member is read to its end, so its
CRC-32 and length are checked. A name twice, or a missing manifest, payload
or license, refuses the package. Everything else in the archive, such as a
folder or a README, is ignored. The download and the folder are removed
when the install ends, whether it succeeded or not.

## The SDK

`sdk/` is what a third party needs without the rest of this repository:

- `sdk/wit/lt-format@1/format.wit`, kept identical to `wit/` by a test;
- `sdk/starter-wasm-plugin/`, a standalone crate that depends only on
  `wit-bindgen` and builds a working Netpbm plugin with its manifest and
  license;
- the guide in `sdk/README.md`.

Plugins build for `wasm32-unknown-unknown` and are wrapped as components
with `wit-component` (`cargo run -p xtask -- plugin componentize`, or
`wasm-tools component new`). `wasm32-wasip2` and `cargo component` produce
components that import WASI, which the host refuses to link.

`cargo run -p xtask -- plugin validate <dir>` checks a package as discovery
and review would and compiles a Wasm payload to check its world without
running it. `cargo run -p xtask -- plugin conformance <dir> <sample>...`
starts the plugin with its requested grant and runs the PLAN §6.7 checks that
apply to a third party: identity, pure probes, deterministic decodes that
match pinned frame hashes, and typed failures on truncated and empty input
that leave the provider working.

## The reader

A reader launch with a profile searches each `--plugin-dir`, then
`plugins/` in the profile's data directory (beside the program in portable
mode, where no user directory is searched), then the system directory. The
store is `plugin-store/` in the data directory and `plugins.toml` sits beside
`settings.toml`. A launch without a profile, whose `--settings` and
`--library` name files of their own, finds and runs no plugin.

A launch only reads the plugin directories, so that the books named on its
command line may be a plugin's type. It starts plugins only once it is the
program that will run and holds the profile lock: a launch that hands its
books to a running program, or is refused, runs no plugin. A launch given
`--plugin-dir` never hands off, since the running program would open its
books without those plugins: it takes the profile lock first, so it is
refused while another reader holds the profile, and otherwise becomes the
program that later launches hand their books to.

Each active plugin whose grant is still images alone starts once, and every
registry the reader builds shares that instance, after the built-in
providers; the reader starts no other plugin (#333). On an equal score a
first-party provider outranks a plugin, including the SVG, scene and video
page providers that run as workers on Linux, so a plugin takes a page from
them only by scoring strictly higher or by an "Open with" choice.
A registry keeps each provider's identity beside it, so asking what a registry handles never waits
for a plugin call in progress, and a plugin that panics is not called again.
Because the instance is shared, a trap or deadline that restarts a Wasm
plugin ends the open session of every page it serves, not only the one that
failed. Decoded pages are cached under the started plugins' IDs and payload
hashes, so a page is not reused from another set of plugins. While an
unsigned plugin runs, each reader window shows a banner under its toolbar
naming each one's name, ID and level, and "inside Leafturn" for one that
runs in the reader's process rather than the confined worker; the ID is
always shown because the name is the plugin's own text. Wherever a front end shows text from a
plugin's files, its folder name or its own answers, such as an error or the
ID it reports, control, bidirectional and invisible formatting characters
are written as `\u{…}` escapes. If `plugins.toml` does not load, the reader
reports it, starts no plugin and leaves the file as it is. A plugin that fails to start is reported and
skipped. Native workers run on 64-bit x86 and Arm Linux, confined before
exec; elsewhere they are blocked (#175).

`lt-app plugins (--profile DIR | --native | --portable) [--plugin-dir DIR]...`
manages plugins without the reader:

- `list` prints each plugin's ID, version, level and whether it runs, and
  each approval whose plugin is no longer found;
- `show ID` prints what the plugin manager window shows: ID, version, level,
  signature, payload kind and size, SHA-256, license, folder and root, the
  request, for an update what changed since approval, and the problems that
  block it. Unless the plugin already runs as shown, it ends with a review
  code: 32 hexadecimal digits of the SHA-256 of the ID, payload hash and
  grant;
- `enable ID --review CODE` enables the plugin, or accepts its update, only
  if the code matches the plugin as it is now, so a plugin that changed after
  `show` is refused;
- `disable ID` turns it off and keeps its approval, and `forget ID` drops it;
- `fetch` fetches and verifies the index, records its serial and the time,
  and prints each entry's ID, version, kind, whether it is installable here,
  not installable here (a kind this host does not run) or for another
  Leafturn API, and its summary;
- `install ID` fetches the index and installs the package it lists for
  `ID`, then prints its status: a new plugin is off until it is reviewed
  and enabled, and an update waits for review while the approved version
  keeps running, as any other update does;
- `interval DAYS` lets the reader fetch the index once the last fetch is
  `DAYS` old, 1 to 90, and `interval manual` turns that off; `interval`
  alone prints the setting.

The changing commands, including `fetch`, take the profile lock, so they
never write `plugins.toml` while a reader runs, and take effect from the
reader's next start.

A reader that holds its profile and is not a measurement run checks the
interval once its plugins start. When a fetch is due, it runs on a thread of
its own, so the reader never waits for it. The thread downloads the index
and its signature first, and only then reads `plugins.toml`, verifies the
index and saves its serial and the time. A save therefore cannot undo a
change made while the download ran. That holds while nothing else in the
reader writes `plugins.toml` after its plugins start; the plugin manager
window (#333) must fetch through the reader's own manager. A failed fetch is
one line on standard error and saves nothing, so the next start tries
again. The reader does not show what a background fetch finds yet;
`fetch` lists it. The plugin manager window, "Open with" pins, other media
classes and changes without a restart are #333.

## Not in this RFC

- The plugin manager window in the reader, applying "Open with" pins, plugins
  for other media classes and stopping a revoked plugin without a restart
  (#333).
- Native workers on macOS and Windows (#175).
- The official index's URL and key, and who holds the key (#368).
- An index that stops changing: a source may keep serving the newest index
  it holds that is no older than the floor (#369).
- Delivering setting values to providers (#335).
- The per-page cost of probing every enabled plugin, and thumbnail keys
  without the provider set (#336).
