# Phase 1 reader kill test

On Linux, build the reader and its separate CBR worker from the repository root.

```sh
export CARGO_PROFILE_DEV_DEBUG=line-tables-only CARGO_PROFILE_TEST_DEBUG=line-tables-only CARGO_INCREMENTAL=0
cargo build --locked -p lt-app -p lt-archive-worker
target/debug/lt-app fixtures/kill-test/sample.cbz
target/debug/lt-app fixtures/kill-test/sample.cbr
```

Substitute a comic path to try your own archive. **Left** and **Page Up** go back a frame.
**Right** and **Page Down** advance a frame. Press **S** to switch between single and facing pages.
Facing pages are laid out right to left. Hold **Shift** with a navigation key to shift the
spread by one page. JPEG, PNG, GIF, BMP, TIFF, WebP, ICO, DDS and QOI pages appear in
NeeView 46.3's **Entry** order. Exact duplicate names keep separate positions.
ZIP names use UTF-8 when flagged or valid throughout the archive and Windows-1252
as the legacy fallback.

The reader uses the first frame or fallback image for animated files.
`--add-extension scan` admits renamed images to the listing, and
`--exclude-extension gif` skips GIF names. The provider probes the bytes
before opening either a standard or an added extension. Use `--pixel-aspect`
to honour non-square pixels, and `--maximum-source-size 2048x1536` to fit
the loaded page within a pixel budget while preserving its proportions.

CBR uses the optional `lt-archive-worker` executable and libarchive. The
reader looks for the worker beside its own executable or at the path in
`LEAFTURN_RAR_WORKER`. The native worker host currently requires Linux with
Landlock and seccomp. Encrypted and multivolume RAR are outside this slice.
The file member cap is 32 MiB unpacked and the decoded frame cap is 64 MiB.

Open a folder path to read its images in natural filename order. Open a supported
loose image to read it as a one-page book. Use `--recursive` to include
subfolders or `--no-recursive` to keep the listing at the root. With neither flag,
a newly opened folder with one eligible subfolder and no image pages includes
that subfolder. Folder scans skip symbolic links and junctions, as well as entries
with a path segment matching the default exclusions `__MACOSX` or `.DS_Store`.

## Validation

The synthetic comics contain three distinct pages, a text entry, and a
repeated image name. The CBZ listing was checked against .NET
`System.IO.Compression.ZipArchive.Entries`, which NeeView uses for ZIP.
The CBR listing was checked against `7z l -slt`, which uses the same
archive backend family as NeeView's `7z.dll`. The image sequence was
cream, blue, pink in both archives.

To capture the single and facing modes and check the navigation keys, use sway,
grim, jq and xkbcli. The script starts its own Wayland session, verifies the
reader process environment, and checks page titles, colors and the physical
left-to-right order of both pages in a spread.

```sh
uv sync --locked --group dev
scripts/check-kill-test-wayland.sh target/debug/lt-app path/to/capture-directory
```

- [CBZ opening page](cbz.png)
- [CBR opening page](cbr.png)
- [Fixture generator and licence](../../fixtures/kill-test/README.md)
