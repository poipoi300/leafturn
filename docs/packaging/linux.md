# Linux packaging

Leafturn ships two Linux artifacts. [`packaging/linux/release.toml`](../../packaging/linux/release.toml)
is the inventory for both. It lists the artifact names, what each holds, the file modes, the signature
and checksum files, the licence notices, the Flatpak permissions and the formats the desktop entry
advertises.

| Artifact | Status | What it is |
| --- | --- | --- |
| Flatpak `io.github.poipoi300.Leafturn` | Primary | Sandboxed install. Files and folders come in through the document and file chooser portals. |
| `leafturn-<version>-x86_64-linux.tar.gz` | Offered | Signed tarball laid out as an install prefix, for systems without Flatpak. |
| AppImage | Not offered for the MVP | The Flatpak and the tarball cover every user. A third format would need its own signing and update path. |

The app ID `io.github.poipoi300.Leafturn` is `lt_platform::APP_ID`. The desktop entry, the AppStream
`<id>`, the Flatpak `id`, the Wayland `app_id` of every window and the X11 `WM_CLASS` all use it, so
shells match windows to the launcher.

## What the checks hold

`test:xtask::linux_release_inventory_matches_signed_reader_artifacts` (also run by
`cargo run -p xtask -- linux-check`) fails when any of the following drift:

- **Desktop entry.** `Exec=lt-app %U`, `TryExec`, `Icon` and `StartupWMClass` must match the app ID.
  `MimeType` must equal the inventory's formats, in order.
- **AppStream metainfo.** The `<id>`, the `desktop-id` launchable and the `project_license` (taken from
  the workspace `Cargo.toml`) must match. So must the `lt-app` binary, the media types, and a newest
  `<release>` equal to the workspace version.
- **Flatpak manifest.** The `id`, `command` and `runtime` must match. `finish-args` must be exactly the
  inventory's permissions, each with a reason. No `--filesystem=`, `--share=network`, `--socket=x11`,
  session or system bus, `--device=all`, `--talk-name=org.freedesktop.Flatpak`, `--allow=devel` or
  `--persist=` is allowed. Every tarball file must be installed to `/app/<same path>`, every cargo
  command must use `--locked`, and the module must list the generated `cargo-sources.json`.
- **Formats.** The `still` extensions must equal the PNG and image providers' own lists, the `zip`
  extensions must equal `ZipOptions::default()`, and `cbr` goes to `lt-archive-worker`. A new decoder
  therefore cannot ship without a MIME type.
- **Tarball.** The test builds a tarball of fake programs with the real third-party notices in a
  temporary directory, signs it, verifies it by fingerprint and installs it into a clean prefix. Then
  it checks every name, every mode (755 for programs, 644 for everything else), the licence notices
  against the checked-in files, and that a second build is byte-identical.

On every lane the test signs with a stand-in that records the file's SHA-256 and answers with
GnuPG-shaped status lines, which go through the same strict status check as real signatures. On Linux
it repeats the whole round trip with a throwaway GnuPG key in a short directory under `/tmp`, which
keeps `gpg-agent`'s sockets inside the Unix socket path limit. The other tests that run `gpg` are
Linux-only too. macOS and Windows lanes therefore need no GnuPG, and the test still runs there.

Other tests cover what verification rejects: a changed tarball, a checksum file signed after
tampering or naming a file twice, a wrong signer, stray or missing files, wrong modes, a changed
desktop file, links, `.`, `..`, empty, absolute, backslash or colon member paths, numbers too large for
a header field, and a non-empty install prefix.

## Flatpak

[`io.github.poipoi300.Leafturn.json`](../../packaging/linux/io.github.poipoi300.Leafturn.json) builds
against `org.freedesktop.Platform` 25.08 with the `rust-stable` SDK extension. It needs no network:

```sh
cargo run -p xtask -- linux-flatpak-sources   # writes packaging/linux/cargo-sources.json from Cargo.lock
flatpak-builder --user --install --force-clean build-dir packaging/linux/io.github.poipoi300.Leafturn.json
```

The sandbox holds only these permissions:

| Permission | Why |
| --- | --- |
| `--share=ipc` | X11 shared memory under Xwayland and X11 sessions |
| `--socket=wayland` | Native Wayland windows |
| `--socket=fallback-x11` | X11 only when no Wayland compositor runs |
| `--device=dri` | Vulkan rendering |
| `--socket=pulseaudio` | Sound for animated and media pages |

There is no `--filesystem` grant. A book opened from a file manager arrives as a document-portal path.
The file and folder dialogs are the portal's file chooser (GPUI's `prompt_for_paths`). A picture opened
from a listable folder outside the document portal (for example via a user `--filesystem` override)
opens with its folder directly; a document-portal path still asks through `lt_platform::grant`.

Warm activation uses a Unix-domain socket under
`$XDG_RUNTIME_DIR/app/io.github.poipoi300.Leafturn` (which Flatpak 1.14+ exposes via the
`$XDG_RUNTIME_DIR/app -> ../../flatpak/app` symlink to `/run/flatpak/app/io.github.poipoi300.Leafturn`).
Flatpak mounts that app-specific runtime directory into each invocation, so launches of the same
profile can hand arguments to the running reader while keeping separate network namespaces. The
manifest grants no host network access.

## Signed tarball

The tarball's top directory `leafturn-<version>-x86_64-linux/` is an install prefix:

```text
bin/lt-app                                           0755
bin/lt-archive-worker                                0755  (beside lt-app for RAR/CBR, 7z/CB7, TAR/CBT, and LHA/LZH)
share/applications/io.github.poipoi300.Leafturn.desktop
share/metainfo/io.github.poipoi300.Leafturn.metainfo.xml
share/icons/hicolor/scalable/apps/io.github.poipoi300.Leafturn.svg
share/licenses/io.github.poipoi300.Leafturn/{NOTICE,LICENSE-MIT,LICENSE-APACHE,THIRD-PARTY-NOTICES.txt}
```

`THIRD-PARTY-NOTICES.txt` is generated from `cargo metadata` for the Linux target. It lists every
crate linked into `lt-app` and `lt-archive-worker` (normal dependencies, excluding workspace crates and
procedural macros) with its licence expression, followed by each licence text the crates ship,
printed once. The measured build lists 645 crates and the file is about 1 MB. It covers Rust crates
only. System libraries are linked dynamically and not shipped.

The tarball is deterministic: members are sorted, owners are root, every time is `SOURCE_DATE_EPOCH`
(or `--mtime`), and the gzip header carries no time or name. A release directory holds exactly four
files: the tarball, `SHA256SUMS`, and an ASCII-armoured detached signature (`.asc`) of each.

```sh
cargo build --locked --release --bin lt-app --bin lt-archive-worker
cargo run -p xtask -- linux-package --bin-dir target/release --out dist --key <release key fingerprint>
cargo run -p xtask -- linux-verify dist --fingerprint <release key fingerprint> --install <empty prefix>
```

A user verifies and installs it with standard tools:

```sh
gpg --verify SHA256SUMS.asc SHA256SUMS
gpg --verify leafturn-<version>-x86_64-linux.tar.gz.asc leafturn-<version>-x86_64-linux.tar.gz
sha256sum --check SHA256SUMS
tar -xzf leafturn-<version>-x86_64-linux.tar.gz --strip-components=1 -C ~/.local
```

### Compatibility floor

The tarball needs at least the glibc of the machine that built it. On the measurement host (Arch
Linux, glibc 2.44), `objdump -T` shows that the release `lt-app` needs `GLIBC_2.44`, set by `libm`
symbols such as `cosh`. `lt-archive-worker` needs `GLIBC_2.34`.

`lt-app` links `libxcb`, `libxkbcommon`, `libxkbcommon-x11`, `libgcc_s`, `libm` and `libc`. It loads
`libvulkan.so.1`, `libwayland-client.so.0` and `libEGL.so.1` at run time. `lt-archive-worker` links
`libarchive.so.13`. A release tarball with a useful floor must therefore be built on the oldest
distribution it promises to support. That build host is not chosen yet (see below).

### Signing identity

`linux-verify` requires `--fingerprint`, a full 40- or 64-digit key fingerprint. A signature counts
only when GnuPG's status output holds exactly one `NEWSIG`, one `GOODSIG` and one `VALIDSIG` whose
primary-key field is that fingerprint, and no `REVKEYSIG`, `KEYREVOKED`, `EXPKEYSIG`, `KEYEXPIRED`,
`EXPSIG`, `SIGEXPIRED`, `BADSIG`, `ERRSIG`, `NODATA` or `UNEXPECTED`. The smoke script applies the same
rule to plain `gpg --verify`. Every `gpg` call puts `--` before file paths. The project's release key has not been created yet, so no fingerprint is
published here. Everything below was verified with a throwaway key made for each run. That proves the
chain from build to installed reader, not the release identity.

## Locked-build recipe

The programs are built from a clean export of one commit with the toolchain in
`rust-toolchain.toml`. The machine's own cargo configuration (sccache wrapper, mold linker,
incremental builds) is switched off with environment variables:

```sh
git archive <commit> | tar -x -C <clean source dir>
cd <clean source dir>
export SOURCE_DATE_EPOCH=$(git -C <repo> log -1 --format=%ct <commit>)
export RUSTC_WRAPPER= CARGO_BUILD_RUSTC_WRAPPER= RUSTFLAGS= CARGO_INCREMENTAL=0
export CONST_RANDOM_SEED=leafturn-<commit>
export CARGO_TARGET_DIR=<fresh empty directory>
cargo build --locked --release --bin lt-app --bin lt-archive-worker
```

`CONST_RANDOM_SEED` is needed because `zed-xim`, which GPUI's X11 input method uses, enables
`ahash`'s `compile-time-rng` feature. `const-random` then writes a fresh 64-byte seed into
`lt-app`'s `.rodata` on every build, unless the variable fixes it. Runtime hash seeding still comes
from the operating system. The Flatpak manifest sets the variable too.

### Measured reproducibility (2026-11-25)

All builds were clean, from commit `1e29f87f2beb414b8a2f574295a3d4abb82ebd9a`, with rustc
1.100.0 (0ef1bc386 2026-11-09) on x86_64 Arch Linux. Each took about 60 s.

| Builds | `lt-app` SHA-256 | `lt-archive-worker` SHA-256 | Same? |
| --- | --- | --- | --- |
| A, same path, no seed | `aba8aecd66cd48f5533e232ed865a6c0fb52f2960c77cefca1f38c65732d2e39` | `7233e7107d631e446f315797b2b79e35087f341f339093e6ea8dca8fd96b59cc` | |
| B, same path, no seed | `176fc5ade71f1dbd47811d28970b9976cd5ac443204d686892fd7410aaf96de7` | `7233e710…59cc` | `lt-app` differs, worker identical |
| C, same path, seeded | `f065e5b1d010a3379505248e28de8803a12886460f6aeea316eff561841d30f0` | `7233e710…59cc` | |
| D, same path, seeded | `f065e5b1d010a3379505248e28de8803a12886460f6aeea316eff561841d30f0` | `7233e710…59cc` | identical to C |
| E, other source and target path, seeded | `b6576c707ccf332bc8d49e060725f9efa5e401ba117d48c3b379c93d8fc9e709` | `7233e710…59cc` | `lt-app` differs from C |

Builds A and B differ only in two copies of the 64-byte `const-random` seed in `.rodata` and,
following from that, `.note.gnu.build-id`. With the seed fixed, two clean builds at the same paths are
bit-identical. A build from another directory is not: `lt-app` embeds absolute paths, including the
build user's `~/.cargo/registry` (1,398 strings) and the target directory. Leafturn therefore does
**not** claim reproducible builds yet. Path-independent builds (`--remap-path-prefix` or
`trim-paths`, and a reproducibility check in release CI) are tracked in
[#183](https://github.com/poipoi300/leafturn/issues/183). Remapping is also needed so release
binaries do not carry the builder's home directory.

## Verified on this host (2026-11-25)

[`scripts/check-linux-release.sh`](../../scripts/check-linux-release.sh) `<bin dir> <empty output
dir>` runs everything below on the release binaries of build C. Sway runs in a private
`XDG_RUNTIME_DIR` and `HOME` under `/dev/shm`. The reader runs under `env -i`, and each launch's
`/proc/<pid>/environ` is checked, so nothing reached the desktop session.

- **Signed tarball smoke.** The script packages the binaries with a throwaway ed25519 key. It
  verifies with `xtask linux-verify --fingerprint`, then again with plain `gpg --verify` under the
  same strict status rule and `sha256sum --check --strict`. It installs with
  `tar --strip-components=1` into a clean prefix and diffs that against xtask's install. All modes
  match the inventory, the licence notices equal the repository's, `desktop-file-validate` and
  `appstreamcli validate` pass, and `ldd` finds every library.
- **Native Wayland: headless sway 1.12 (wlroots 0.20.2), output scale 1.5.** The installed `lt-app`
  opens the folder in a window with `app_id` `io.github.poipoi300.Leafturn`. A second launch passes
  the CBZ as a `file://` URI, as `%U` does. It exits 0 in 2 ms, still with one reader process, and
  the selected window turns to `pages.cbz`. A `--new-window` launch adds a second window. GPUI
  receives `wp_fractional_scale_v1.preferred_scale(180)` (1.5) and creates 1350×1080 buffers for its
  900×720 logical window, so the page renders at the fractional scale instead of being upscaled.
- **X11: Xwayland 24.1.15 on the same sway, output scale 1, `GPUI_X11_SCALE_FACTOR=1.5`.** The same
  folder, CBZ hand-off and `--new-window` sequence passes: the second launch exits 0 in 3 ms, and the
  windows carry `WM_CLASS` `io.github.poipoi300.Leafturn`. X11 has no per-window fractional scale,
  and Xwayland under sway draws X clients at scale 1. The fixed-scale equivalent is
  `GPUI_X11_SCALE_FACTOR` (or `Xft.dpi`, 144 for 1.5). With it the 900×720 window maps at 1350×1080
  and matches the Wayland screenshot.
- **Inventory tests.** `cargo nextest run -p xtask` passes, including the inventory test, the
  tamper tests and the notices over the real workspace metadata.

### Flatpak warm activation without `--share=network` (2026-12-16)

Tested separately from `scripts/check-linux-release.sh` with Flatpak 1.18.6, bubblewrap 0.13.1, and
`org.freedesktop.Platform//25.08` using the manifest's `finish-args` (`--share=ipc`,
`--socket=wayland`, `--socket=fallback-x11`, `--device=dri`, `--socket=pulseaudio`). Two
`flatpak run` launches of a probe calling `lt_platform::instance::claim` ran in distinct network
and PID namespaces: the primary bound
`/run/flatpak/app/io.github.poipoi300.Leafturn/inst-<hash>.sock` (mode `0600`, visible on the host
under `$XDG_RUNTIME_DIR/app/io.github.poipoi300.Leafturn/`), the second launch delivered its
arguments and exited 0, stale lock and socket files left by `flatpak kill` recovered cleanly, and
long `$HOME` paths whose fallback config socket exceeds `sun_path` still succeeded.

## Still owed

- **Flatpak build and install.** `flatpak-builder` is not installed on this host, so it has not
  yet built the manifest, checked the `rust-stable` SDK extension against `rust-toolchain.toml`, or
  exercised full `lt-app` warm activation inside a `flatpak-builder` package.
- **Portal grants in the sandbox.** Opening a document-portal file, granting a folder through the
  file chooser, and revoking it need a Flatpak install of the full reader with xdg-desktop-portal.
- **GNOME (Mutter) and KDE (KWin)**, Wayland and X11 sessions, including their fractional scaling
  and portal backends. Only wlroots (sway) was tested.
- **A release build host** on the oldest supported glibc, and the tarball's floor measured there.
- **The release signing key** and its published fingerprint.
- **Flathub metadata**: screenshots in the metainfo.
