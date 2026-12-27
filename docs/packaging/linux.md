# Linux packaging

[`packaging/linux/release.toml`](../../packaging/linux/release.toml) defines the two Linux packages.
It lists the artifact names, what each holds, the file modes, the signature and checksum files, the
licence notices, the Flatpak permissions and the formats the desktop entry advertises.

| Artifact | Status | What it is |
| --- | --- | --- |
| Flatpak `io.github.poipoi300.Leafturn` | Primary | Sandboxed install. Files and folders come in through the document and file chooser portals. |
| `leafturn-<version>-x86_64-linux.tar.gz` | Secondary | Signed tarball laid out as an install prefix, for systems without Flatpak. |
| AppImage | Not offered for the MVP | A third format would need its own signing and update path. |

The app ID `io.github.poipoi300.Leafturn` is `lt_platform::APP_ID`. The desktop entry, the AppStream
`<id>`, the Flatpak `id`, and every window’s Wayland `app_id` and X11 `WM_CLASS` use it, so shells
match Leafturn’s windows to the launcher. Windows open through `lt_ui::window`, which sets it; the
workspace `clippy.toml` refuses GPUI’s own openers elsewhere.

## What the checks hold

`test:xtask::linux_release_inventory_matches_signed_reader_artifacts` covers the following checks.
`cargo run --locked -p xtask -- linux-check` checks the installation metadata without building a
tarball.

- **Desktop entry.** `Exec=lt-app %U`, `TryExec`, `Icon` and `StartupWMClass` must match the app ID.
  `MimeType` must equal the inventory's formats, in order.
- **AppStream metainfo.** The `<id>`, the `desktop-id` launchable and the `project_license` (taken from
  the workspace `Cargo.toml`) must match. So must the `lt-app` binary, the media types, and a newest
  `<release>` equal to the workspace version.
- **Flatpak manifest.** The `id`, `command` and `runtime` must match. `finish-args` must be exactly the
  inventory's permissions, each with a reason. Every permission must also be on the allow-list in
  `xtask/src/linux/mod.rs` (`ALLOWED_PERMISSIONS`), written there exactly as the manifest writes it.
  Everything else is refused, however it is spelled, so a new permission needs its reason in the
  inventory and a reviewed change to the allow-list. Each manifest object `linux-check` reads is
  typed: the top level, `build-options`, the single `leafturn` module and its `dir` checkout source
  may hold only the keys this manifest uses. So `metadata`, `metadata-platform`, `add-extensions`,
  `build-args`, per-architecture options, extra, nested or file-name modules, `extra-data` or other
  source types, extra source files, a repeated key, and a `finish-args` entry that isn't a string
  are refused. Every tarball file must be installed to `/app/<same path>`, every cargo
  command must use `--locked`, and the module must list only the generated `cargo-sources.json`.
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
bin/lt-svg-worker                                    0755  (beside lt-app for SVG)
bin/lt-wasm-worker                                   0755  (beside lt-app for Wasm plugins)
share/applications/io.github.poipoi300.Leafturn.desktop
share/metainfo/io.github.poipoi300.Leafturn.metainfo.xml
share/icons/hicolor/scalable/apps/io.github.poipoi300.Leafturn.svg
share/licenses/io.github.poipoi300.Leafturn/{NOTICE,LICENSE-MIT,LICENSE-APACHE,THIRD-PARTY-NOTICES.txt}
```

`THIRD-PARTY-NOTICES.txt` is generated from `cargo metadata` for the Linux target. It lists every
crate from the `lt-app` package (which also builds `lt-svg-worker`, and holds every crate
`lt-wasm-worker` uses) and `lt-archive-worker`
(normal dependencies, excluding workspace crates and
procedural macros) with its licence expression, followed by each licence text the crates ship,
printed once. The measured build lists 645 crates and the file is about 1 MB. It covers Rust crates
only. System libraries are linked dynamically and not shipped.

The tarball is deterministic: members are sorted, owners are root, every time is `SOURCE_DATE_EPOCH`
(or `--mtime`), and the gzip header carries no time or name. A release directory holds exactly four
files: the tarball, `SHA256SUMS`, and an ASCII-armoured detached signature (`.asc`) of each.

Build the binaries in `target/release` using the [locked-build recipe](#locked-build-recipe), then
package and verify them:

```sh
cargo run --locked -p xtask -- linux-package --bin-dir target/release --out dist --key <release key fingerprint>
cargo run --locked -p xtask -- linux-verify dist --fingerprint <release key fingerprint> --install <empty prefix>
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

The tarball and Flatpak render SVG through `lt-svg-worker` beside `lt-app`.
SVG rendering requires a kernel that permits the worker's Landlock and
seccomp setup.

Wasm plugins run in `lt-wasm-worker` beside `lt-app`, a separate process
under Landlock and seccomp. Its memory is capped by a systemd user scope
when the user's systemd manager grants one, and otherwise by an
address-space limit the reader sets as it starts the helper as its own
child. The Flatpak always takes the second way: the sandbox cannot reach the
user manager, and `linux-check` refuses
`--talk-name=org.freedesktop.systemd1`, which would let the app start any
host command. Only where the helper cannot confine itself either way, as on
a kernel without Landlock, do Wasm plugins run inside the reader, which
says so in its plugin banner and on standard error. The release smoke runs
the installed helper and checks that it refuses a malformed launch.

### Signing identity

`linux-verify` requires `--fingerprint`, a full 40- or 64-digit key fingerprint. A signature counts
only when GnuPG's status output holds exactly one `NEWSIG`, one `GOODSIG` and one `VALIDSIG` whose
primary-key field is that fingerprint, and no `REVKEYSIG`, `KEYREVOKED`, `EXPKEYSIG`, `KEYEXPIRED`,
`EXPSIG`, `SIGEXPIRED`, `BADSIG`, `ERRSIG`, `NODATA` or `UNEXPECTED`. The smoke script applies the same
rule to plain `gpg --verify`. Every `gpg` call puts `--` before file paths. The release fingerprint is pending. The tarball and Flatpak checks below used disposable test
identities.

## Locked-build recipe

Use the [reproducible build recipe](../reproducible-builds.md) for a release build. It pins the Rust
toolchain and dependencies, seeds `const-random`, and uses `xtask repro-env` to set path remaps and
the commit timestamp. To compare two clean builds from different checkout paths, run:

```sh
cargo run --locked -p xtask -- repro-check --rev <commit> --jobs 4 --work-dir <fresh directory>
```

On 2026-12-17 UTC, two clean x86-64 Arch Linux builds of
[`37e15422`](https://github.com/poipoi300/leafturn/commit/37e1542258f97998b78d2f52e22441ab74f1f1c3)
with Rust 1.100.0 and GNU ld 2.47 matched byte for byte. The checkout paths were 61 and 81 characters
long. `repro-check` and a separate `cmp` and SHA-256 comparison agreed on all three executables:

| Executable | Bytes | SHA-256 in both builds |
| --- | ---: | --- |
| `lt-app` | 55,910,080 | `ab9fd42a27c68b482c0c47f0bec5d7e74a0b732f85438b731fc6c44c4f91beff` |
| `lt-archive-worker` | 1,053,184 | `0d157ccad011c85038811bbf3651d63ac3b0179e334f8a1009306879589b470d` |
| `lt-media-worker` | 1,065,584 | `a0007caf7f4f0b83d3b84d1a3b2059c50ceaae472b81d0597ba0ba9eaaf48025` |

The tarball inventory includes the first two executables. These hashes describe the measured Linux
toolchain and target. See the recipe for the scope of the reproducibility claim.

## Test results from 2026-12-17 UTC

### Signed tarball

Run [`scripts/check-linux-release.sh`](../../scripts/check-linux-release.sh) `<bin dir> <empty output
dir>` to verify a signed tarball and launch both display paths. It uses a disposable key and clean
install prefixes. Headless sway and the reader run with a private runtime directory and home. The
smoke creates the same dismissal marker as **Skip for Now** in its temporary XDG data directory so
the installed reader can open the supplied folder. It disables audio and verifies that the Xwayland
server serves the private runtime. The separate
[`first_run_dismissal_opens_the_book_and_is_remembered`](../../crates/lt-app/tests/integration/x11.rs#L925) test
starts with an empty profile, dismisses the wizard, and checks that the reader remembers the choice.

On `37e15422`, the original smoke verified and installed the signed tarball, then timed out while the
fresh profile showed the import wizard. A second run dismissed the wizard with Escape inside the
private compositor. Both `xtask linux-verify` and `gpg --verify` accepted the test signer,
`sha256sum --check --strict` passed, and the clean-prefix installations from `xtask` and `tar`
matched. The modes, notices, desktop entry, AppStream metadata and shared libraries passed their
checks.

- **Native Wayland:** headless sway 1.12 at scale 1.5 opened the 12-page folder, handed a `file://`
  CBZ to the running reader and opened a second window with `--new-window`. The reader reported
  `app_id` `io.github.poipoi300.Leafturn`. GPUI received `preferred_scale(180)` and produced
  1350 × 1080 buffers for a 900 × 720 logical window.
- **X11:** Xwayland 24.1.15 on the same sway, with output scale 1 and `GPUI_X11_SCALE_FACTOR=1.5`,
  passed the same folder, CBZ and second-window sequence. The reader had `WM_CLASS`
  `io.github.poipoi300.Leafturn` and mapped a 1350 × 1080 window. `Xft.dpi` at 144 is another way
  to set this fixed X11 scale.

### Flatpak

The checked-in manifest at `37e15422` built with flatpak-builder 1.4.12 and the Freedesktop SDK
25.08 Rust extension (Rust 1.98.1). The standalone builds used the repository’s pinned Rust 1.100.0.
Flatpak 1.18.6 verified the exported commit with a one-day test key and installed it into a
disposable user installation. The reader ran on headless sway with native Wayland and Xwayland
fallback. Both display paths opened a granted folder, handed off a CBZ to one running reader and
opened a second window with `--new-window`. Xwayland mapped the reader at 1350 × 1080 with the same
fixed 1.5 scale. The Flatpak binaries required `GLIBC_2.39` for `lt-app` and `GLIBC_2.34` for
`lt-archive-worker` inside the runtime.

The GTK portal’s file and directory pickers granted a CBZ and a folder. The sandbox could read both
through the portal and the file digests matched. The direct host paths were inaccessible. Revoking
the picker grants and separate read-only document grants denied subsequent reads. The earlier
[Flatpak warm activation probe](https://github.com/poipoi300/leafturn/pull/297) also covered stale
socket recovery and long home paths without granting host network access.

## Remaining release verification

Publish the release key fingerprint and verify a production-signed artifact on a clean supported
target. Choose the oldest supported glibc build target and measure the tarball’s compatibility floor
there. The desktop matrix still needs physical display tests and GNOME (Mutter) and KDE (KWin)
Wayland and X11 checks, including scaling and portal runs. The Flathub metainfo still needs screenshots.
