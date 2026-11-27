# Leafturn plugin SDK

A Leafturn format plugin teaches the reader a file format. It is an
`lt:format` provider, usually a Wasm component, shipped as a directory with a
manifest and a license. Leafturn finds plugins without running them, shows
the user what each one asks for and its exact SHA-256, and runs only what the
user approved. [RFC 176](../docs/rfcs/0176-plugin-distribution.md) is the
contract; this guide is the path through it.

The plugin manager and these tools are ready, but the reader does not load
plugins yet: `--plugin-dir` and discovery at startup arrive when the manager
is wired into the application. Until then, `plugin validate` and
`plugin conformance` below run your plugin the way Leafturn will.

| Path | Holds |
| --- | --- |
| [`wit/lt-format@1/format.wit`](wit/lt-format@1/format.wit) | the interface a provider implements, identical to the one Leafturn hosts |
| [`starter-wasm-plugin/`](starter-wasm-plugin/) | a working plugin for binary PGM and PPM images, to copy |

## Build the starter

You need Rust with the `wasm32-unknown-unknown` target:

```sh
rustup target add wasm32-unknown-unknown
cd sdk/starter-wasm-plugin
cargo build --release --target wasm32-unknown-unknown
```

That produces a core Wasm module. Wrap it as a component, from the root of a
Leafturn checkout:

```sh
cargo run -p xtask -- plugin componentize \
  sdk/starter-wasm-plugin/target/wasm32-unknown-unknown/release/starter_wasm_plugin.wasm \
  sdk/starter-wasm-plugin/netpbm.wasm
```

`wasm-tools component new <core.wasm> -o netpbm.wasm` does the same. The
command prints the component's size and SHA-256.

Do not build for `wasm32-wasip2` or with `cargo component`: their
components import WASI, and Leafturn links nothing but `lt:format`, so such a
plugin fails to load.

## Write your own

Copy `starter-wasm-plugin/` and `wit/` out of the repository, keeping them
side by side, or point the `path` in `wit_bindgen::generate!` at your copy of
the WIT. Then:

1. Rename the package and pick a provider ID: reverse DNS you control, such
   as `org.example.myformat`. IDs under `org.leafturn.` are reserved for
   plugins Leafturn's keys sign.
2. Set `ID` in `src/lib.rs` and `plugin.id` in `leafturn-plugin.toml` to it.
   `info` must report exactly that ID and only the media classes the
   manifest lists, or the plugin is not registered.
3. Replace the decoder, keeping the shape:
   - `probe` judges the first bytes alone and must be pure: the same bytes
     always give the same answer, and it must not depend on earlier calls.
   - `open` keeps the source; read it with `read-at`, at most 1 MiB a call.
   - `decode` reserves its output, writes whole rows and commits.
   - Fail with a typed `provider-error`, never a trap: a trap drops the
     instance and its open sessions, and repeated traps disable the plugin.
4. Put your license text in `LICENSE` and its SPDX expression in
   `plugin.license`. Both are required.

Your plugin directory then holds the manifest, `LICENSE` and the component
the manifest's `payload` names, and optionally a signature. Leafturn reads
nothing else from it.

## The manifest

`leafturn-plugin.toml`, as the starter ships it:

```toml
schema = 1

[plugin]
id = "org.example.netpbm"
name = "Netpbm images"
version = "0.1.0"
api = "1.0"
kind = "wasm"
payload = "netpbm.wasm"
license = "MIT"
description = "Opens binary PGM and PPM images (P5 and P6) with up to 8 bits per sample."
authors = ["Leafturn contributors"]

[provides]
media = ["still"]
extensions = ["pgm", "ppm", "pnm"]
```

Unknown tables and keys are errors, so a misspelling fails loudly instead of
being dropped. The optional parts:

- `plugin.sha256` pins the payload's hash. A signed manifest must set it.
- `[capabilities]` asks for more than the default grant:
  `request = [...]` names capabilities, and `memory-mib` sets the memory
  ceiling (Wasm: default 256, at most 1024).
- `[[settings]]` declares flat settings that Leafturn renders and stores.

`extensions` decide which files in a folder or an archive become pages, so
list every extension your format uses. Which provider opens a page is then
decided by its bytes: the user's "Open with" choice first, then the highest
probe score. The [RFC](../docs/rfcs/0176-plugin-distribution.md#leafturn-plugintoml)
gives every field's rules.

### Capabilities

Every plugin may read the file it is given, write its output and log. It
gets no paths, directories, environment, network, clock or randomness. The
`lt:format` 1.0 world links nothing more, so a Wasm plugin that requests
`clock`, `random` or `fs-read` is listed but cannot be enabled until a later
API provides them. `net` is refused outright.

### Settings

| `type` | Takes | Bounds |
| --- | --- | --- |
| `bool` | `true` or `false` | none |
| `int` | a whole number | `min` and `max`, both required |
| `float` | a finite number | `min` and `max`, both required |
| `string` | one line of text | `max-length`, 1-4096, default 256 |
| `enum` | one of `choices` | 1-32 distinct choices |

```toml
[[settings]]
key = "gamma"
label = "Gamma"
help = "Applied to every sample before display."
type = "float"
default = 1.0
min = 0.5
max = 2.0
```

Leafturn checks each edit against the type and bounds and keeps the values
in its own config. Passing values to a running provider needs an addition to
`lt:format` (#174); until then, settings are stored but the provider does not
see them.

## Check it

From the root of a Leafturn checkout:

```sh
cargo run -p xtask -- plugin validate path/to/plugin
```

`validate` reads the directory as Leafturn's discovery does, prints what the
user's review will show (ID, payload size and SHA-256, the request line by
line, the signer), and compiles the component to check its imports and
exports without running any of it. Pass `--key <minisign.pub>` to check a
signature against your key. It exits non-zero on anything that would keep
the plugin disabled.

```sh
cargo run -p xtask -- plugin conformance path/to/plugin page.pgm photo.ppm
```

`conformance` starts the plugin with the grant it requests and runs the
checks Leafturn holds its own providers to, on your sample files: the ID it
reports, its extensions, pure probes, and two decodes of each sample that
must match. A truncated copy of each sample and empty input must decode or
fail with a typed error, never trap, and leave the plugin working. Each
decode prints a frame hash. Pin it to catch regressions:

```sh
cargo run -p xtask -- plugin conformance path/to/plugin page.pgm=<frame hash>
```

## Sign it

Signing is optional. A signed plugin shows as **Signed** with your key's
name instead of **Unsigned Wasm**, once the user trusts your key. It still
waits for the user's review like any other plugin.

1. Set `plugin.sha256` to the payload's hash; `componentize` and `validate`
   print it. The signature covers the manifest's exact bytes, and through
   `sha256` the payload.
2. Sign the manifest with [minisign](https://jedisct1.github.io/minisign/):

   ```sh
   minisign -G                           # once: writes minisign.pub and your secret key
   minisign -S -m leafturn-plugin.toml   # writes leafturn-plugin.toml.minisig
   ```

   Leafturn accepts only prehashed signatures, minisign's default. Do not
   pass `-l`.
3. Publish `minisign.pub` where your users can check it, and run
   `plugin validate path/to/plugin --key minisign.pub`.

Any later change to the manifest or the payload needs a new signature.

## What users see

- **Discovery runs nothing.** Leafturn reads the manifest, the license and
  the signature, and hashes the payload. No code is compiled or started.
- **A new plugin starts disabled**, signed or not. The plugin manager shows
  its trust level, signer, payload SHA-256 and size, and the request. The
  user enables that exact hash and grant; Leafturn copies the payload into a
  private store and loads it only from there.
- **An unsigned plugin keeps a banner** naming it while it runs.
- **Every update waits for review.** A changed payload, or a manifest that
  asks for more (a media class, a capability, more memory), is shown as
  pending with what changed. Until the user accepts it, the previously
  approved payload keeps running with its approved grant. Nothing an update
  adds runs before the user agrees to it, and an update Leafturn cannot
  accept, such as one asking for a capability this version lacks, waits
  for good while the approved payload runs.
- **Open with** lets the user pick your plugin for an extension or a single
  book. It must still recognise the bytes.

## Native plugins

`kind = "native"` plugins are worker executables that serve `lt:format`
over Leafturn's worker protocol; see `workers/lt-codec-worker` and
`providers/conformance/src/bin/example-worker.rs`. **Native plugins are off
by default.** Leafturn cannot yet confine a worker before it runs, so a host
runs them only when it opts in with `ManagerConfig::with_native`; until then
a native plugin is listed as blocked and cannot be enabled, and
`xtask plugin validate` still checks the package itself. Native plugins
must request `fd` and stay off until the user approves their exact hash. The payload must be a
binary the kernel runs directly, not a `#!` script. Leafturn starts it from
a sealed copy of the approved binary, under the granted memory ceiling, and
refuses one that has not confined itself with Landlock and seccomp before
taking work; `lt-codec-worker` does that for you. Because a worker sets its
own limits, users are told to enable native plugins only from publishers
they trust. A system with `vm.memfd_noexec = 2` forbids running programs
from memory, so native plugins fail to start there with "Permission
denied". They run on Linux for now; macOS and Windows follow with #175.
