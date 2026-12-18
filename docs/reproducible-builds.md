# Reproducible release builds

Two clean release builds of the same commit, from checkouts at different
paths, produce the same bytes. This is the closure of
[issue #183](https://github.com/poipoi300/leafturn/issues/183), which began
with the Spike A finding that two builds differed (C1 in
[a-windows-input.md](spikes/a-windows-input.md)).

The claim is **per toolchain and target**: the pinned Rust toolchain
(`rust-toolchain.toml`), the host linker, and the target. It holds on Linux
x86-64, measured below and rechecked by
[`reproducible-build.yml`](../.github/workflows/reproducible-build.yml). macOS
and Windows carry the documented linker flags (`/Brepro`, `ZERO_AR_DATE`) but
have **not** been measured; do not call those builds reproducible yet. The
native libraries (FFmpeg, GStreamer, libmpv, libarchive, libxcb and the rest)
are linked dynamically, so their bytes are not in the binaries; their versions
are the packager's to pin.

## What made builds differ

| Cause | How it shows | Fix |
| --- | --- | --- |
| ahash's `compile-time-rng` feature (enabled by `zed-xim` under GPUI) draws its hash keys through `const-random` while rustc runs, so each compile embeds new constants (two 64-byte constant tables and the code that inlines them). LLVM names a promoted local symbol `<name>.llvm.<hash of its module>`, so every module holding those constants also renames its symbols, and the ELF build-id changes | the only difference left once paths are remapped: 3 497 bytes of `lt-app` with the default profile (197 `.llvm.<hash>` names, the build-id, two 64-byte tables), 116 bytes with one codegen unit and fat LTO | `CONST_RANDOM_SEED` in `.cargo/config.toml` `[env]`, which `const-random` reads |
| Absolute paths of the checkout, `CARGO_HOME` and the sysroot in panic locations and symbols | rustc embeds them as given | `--remap-path-prefix` for each, from `xtask repro-env` |

The seed is public and constant. That is the price of identical bytes: the
compile-time keys in `zed-xim`'s hash maps (X11 input-method bookkeeping) are
the same in every build instead of unique to one. ahash still mixes an
ASLR-dependent address and a counter into each `RandomState` at run time.

### Profile choice, measured on lt-app

`lt-app` from two checkouts whose paths differ in length (40 to 61
characters), the remaps below, `CARGO_BUILD_JOBS=4`. Only the profile and the
seed differ. The default-profile and fat-profile rows without a seed, and the
default row with one, ran through `repro-check` against throwaway commits; the
thin rows and the fat row with a seed ran through a hand-written loop with the
same remaps:

| Profile | Seed | Build time | Peak process RSS | Size | Result |
| --- | --- | --- | --- | --- | --- |
| default (16 codegen units, thin-local LTO) | unset | 217 s, 215 s | not measured | 71 710 312 | **3 497 bytes differ** |
| default | set | 215 s, 215 s | not measured | 71 710 312 | identical |
| `codegen-units = 1`, thin LTO | unset | 212 s, 214 s | not measured | 55 278 680 | **369 bytes differ** |
| `codegen-units = 1`, thin LTO | set | 208 s, 200 s | 2.3 GiB | 55 278 680 | identical |
| `codegen-units = 1`, fat LTO | unset | 302 s, 317 s | not measured | 48 288 560 | **116 bytes differ** |
| `codegen-units = 1`, fat LTO | set | 313 s, 331 s | 4.2 GiB | 48 288 560 | identical |

The seed is the fix; the profile is hardening. With the seed, the default
profile already reproduces here. The release profile still uses one codegen
unit and fat LTO because that removes the partitioning of a crate across 16
units from what has to stay deterministic, and it makes the shipped `lt-app`
a third smaller. It costs about 1.5× the build time and 4.2 GiB at the largest
process. To go back, delete `[profile.release]`; the seed keeps the hashes
equal, and `repro-check` will say if that stops being true.

## The recipe

| Setting | Where | Purpose |
| --- | --- | --- |
| `codegen-units = 1`, `lto = "fat"` | `Cargo.toml` `[profile.release]` | hardening and a smaller binary; not required (above) |
| `CONST_RANDOM_SEED` | `.cargo/config.toml` `[env]` | removes the build-time randomness above |
| `--remap-path-prefix=<checkout>=/leafturn`, `<CARGO_HOME>=/cargo`, `<sysroot>=/rustup`, and `<target dir>=/target` when it is outside the checkout | `RUSTFLAGS` from `xtask repro-env` | paths in the binary are the same everywhere |
| `SOURCE_DATE_EPOCH=<commit time>`, `TZ=UTC`, `LC_ALL=C`, `CARGO_INCREMENTAL=0` | `xtask repro-env` | pinned clock, locale and no incremental state |
| `RUSTC_WRAPPER=` and `CARGO_BUILD_RUSTC_WRAPPER=` (empty) | `xtask repro-env` | the reference build runs rustc itself |
| `--locked` | every command | the lockfile is the dependency set |

The remaps need the absolute paths of the machine they run on, so they cannot
live in `.cargo/config.toml`. A release job builds under them with:

```sh
cargo run -q --locked -p xtask -- repro-env >> "$GITHUB_ENV"
cargo build --locked --release --bin lt-app --bin lt-archive-worker --bin lt-svg-worker --bin lt-wasm-worker
```

`repro-env` refuses a path with whitespace, which `RUSTFLAGS` cannot carry;
`repro-check` passes the flags through `CARGO_ENCODED_RUSTFLAGS` and has no
such limit. Both set `RUSTFLAGS`-level flags, which Cargo gives precedence
over `build.rustflags` and `target.<triple>.rustflags` in any config file, so
a machine-wide `~/.cargo/config.toml` (a faster linker, split debuginfo) does
not change the reference build. A debug-info flag or a linker choice added in
a release job must go into `repro-env` or the hashes stop being comparable.

### sccache and `RUSTC_WRAPPER`

The reference build clears `RUSTC_WRAPPER`. Many developer machines set it to
`sccache` in `~/.cargo/config.toml`; `repro-env` and `repro-check` override
that with an empty value. To check a wrapper does not change the bytes, pass it
explicitly: `repro-check --rustc-wrapper sccache`.

Measured: `repro-check --bin lt-app --rustc-wrapper sccache` with sccache
0.19.0, checkouts of 40 and 60 characters, gave `lt-app`
`ee812685772247faeccc7cd252ba32afb4958174e14ead2a0cdca3c36b305c10` in both:
the same hash as the unwrapped builds below. Each build took about 5 minutes,
so this was a check of the bytes, not a cache-hit measurement.

## Verify

```sh
export CARGO_INCREMENTAL=0 CARGO_BUILD_JOBS=4
cargo run --locked -p xtask -- repro-check --jobs 4 --work-dir /dev/shm/lt-repro
```

`repro-check` exports `HEAD` (or `--rev`) with `git archive` into
`<work-dir>/short` and `<work-dir>/much-longer-checkout-path`, builds
`lt-app`, `lt-archive-worker`, `lt-media-worker`, `lt-svg-worker` and `lt-wasm-worker` in each with the recipe
above, copies the binaries to `<work-dir>/artifacts/<checkout>/`, and deletes
each checkout before the next build so peak disk is one build (`--keep`
retains them). It exits non-zero if any SHA-256 differs or a binary embeds the
checkout path or `CARGO_HOME`. A mismatch prints, per binary: both sizes and
digests, the first differing byte, how many differ and where (as regions to
place with `readelf -S` and `nm -n`), the printable strings found in only one
build, and, when `diffoscope` is installed, the path of its
`diffoscope-<binary>.txt` report. `--bin` narrows the set; the release set
lives in `xtask/src/repro/env.rs`.

The cost is two release builds: about 5 minutes each at four jobs, 48 MiB of
binaries, and a few GiB of target directory per build.

## Evidence

Measured on Arch Linux (kernel 7.3.4), x86-64, 32 hardware threads,
`CARGO_BUILD_JOBS=4`, rustc and cargo 1.100.0, GNU ld 2.47 through GCC 16.2.1,
no `RUSTC_WRAPPER`, tmpfs work directory. Source: commit
`811789e80dc4ce402192ce60dcb705031ad47757`; the next commit adds only the
workflow, tests and documentation.

```sh
cargo run --locked -q -p xtask -- repro-check --jobs 4 --work-dir /dev/shm/lt-repro-183/work
```

| Checkout | Path length | Build time |
| --- | --- | --- |
| `/dev/shm/lt-repro-183/work/short` | 32 | 286 s |
| `/dev/shm/lt-repro-183/work/much-longer-checkout-path` | 52 | 300 s |

| Binary | Bytes | SHA-256, `short` | SHA-256, `much-longer-checkout-path` |
| --- | --- | --- | --- |
| `lt-app` | 48288560 | `ee812685772247faeccc7cd252ba32afb4958174e14ead2a0cdca3c36b305c10` | `ee812685772247faeccc7cd252ba32afb4958174e14ead2a0cdca3c36b305c10` |
| `lt-archive-worker` | 483584 | `aeb01ac2eadcaaec6bbd4eb0396f1bcdc9f94e9d077cc1a7f3aedbcc23da81c9` | `aeb01ac2eadcaaec6bbd4eb0396f1bcdc9f94e9d077cc1a7f3aedbcc23da81c9` |
| `lt-media-worker` | 909064 | `1f3e2fd7ce498cc44d28a3f55c6b89098db15e6648a1805d5428decb600b87ab` | `1f3e2fd7ce498cc44d28a3f55c6b89098db15e6648a1805d5428decb600b87ab` |

Both runs of this command (the first against a tool that still let the
caller's seed through, the second against the final one) printed these
digests: `reproducible: 3 binaries are bit-identical across checkouts of 32 and
52 characters`. Wall time of the second run, both builds and the comparison:
9 min 50 s. The binaries link system libraries dynamically (`ldd` lists them);
those libraries' bytes are not part of the hash.

### The check fails when it should

The same command against a throwaway commit equal to the one above but without
the seed (`lt-app` only, checkouts of 40 and 60 characters) exits with status 1:
`lt-app` is 48 288 560 bytes in both, `a301856c…b647f` against
`95a9d1f4…22e37`, and 116 bytes differ. Against `dec028d`, the commit before
this change (default profile, no seed), `8e6a1380…c817` and `8a267b63…5cc1`
differ in 3 497 bytes in 200 regions. A fake-`cargo` test in
`xtask/src/repro/check.rs` covers the failure path on every lane.

## Build-script audit

Every package with a `build.rs`, and the dependencies that run code at build
time, were checked for paths, timestamps, directory order and randomness:

| Build-time code | Finding |
| --- | --- |
| `providers/conformance/build.rs` | Builds the PNG and fault Wasm guests for the test providers; not a normal or build dependency of any release binary, directly or through another crate, on any platform (`test_no_release_binary_builds_the_conformance_guests` in `tests/test_reproducible_build.py` holds that). Tests may use the guests through dev-dependencies, as `lt-app` does to run the SDK starter plugin, because `cargo build --release --bin` never builds dev-dependencies. The PNG guest built from checkouts of different lengths hashes identically, so the script is checkout-independent. It does carry `CARGO_HOME` paths in panic locations, because the script clears `RUSTFLAGS` on purpose; add a remap before any guest ships. |
| `const-random-macro` (via ahash) | Random keys per compile. Fixed with `CONST_RANDOM_SEED`. |
| Native `-sys` build scripts in the release set (`libmpv2-sys`, `ffmpeg-sys-next`, `gstreamer-sys` through `system-deps`) | Locate system libraries with pkg-config and emit link arguments. No embedded path or time appears in the three release binaries, which the checkout-path scan in `repro-check` and the equal hashes show. |

A new `build.rs` fails `test_workspace_has_one_build_script_and_it_builds_test_guests_only`
until someone reviews it.

## When the hashes differ

1. Read the `repro-check` report: strings only one build holds usually name
   the cause (a path, a hash suffix, a timestamp).
2. A string with the checkout path means a remap is missing: add it to
   `xtask/src/repro/env.rs`.
3. Differing constants in machine code point at build-time randomness in a
   dependency. Find the proc macro or build script (`cargo tree -i <crate>`)
   and see whether it reads a seed or timestamp variable, as `const-random`
   does.
4. Install `diffoscope` for a section-by-section diff of the two artifacts the
   run leaves in `<work-dir>/artifacts/`.
