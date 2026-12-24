# Phase 1 reader kill test

On Linux, build the reader and its separate CBR worker from the repository root.

```sh
export CARGO_PROFILE_DEV_DEBUG=line-tables-only CARGO_PROFILE_TEST_DEBUG=line-tables-only CARGO_INCREMENTAL=0
cargo build --locked -p lt-app -p lt-archive-worker
target/debug/lt-app fixtures/kill-test/sample.cbz
target/debug/lt-app fixtures/kill-test/sample.cbr
```

Substitute a comic path to try your own archive. Books read right to left by default,
so **Left** and **Page Down** advance a frame.
**Right** and **Page Up** go back a frame. Press **S** to switch between single and facing pages.
Facing pages are laid out right to left. Hold **Shift** with **Left** or **Right** to shift the
spread by one page towards that edge. JPEG, PNG, GIF, BMP, TIFF, WebP, ICO, DDS and QOI
pages open in
**Entry** order. Press **O** to toggle between Entry and natural Filename order,
or press **1** for Entry and **2** for Filename. Exact duplicate names keep
separate positions and sorting keeps the current occurrence selected.
The built-in reader also opens `.zip` files. It displays an early frame from the
first central-directory rows and then publishes the full listing. ZIP and CBZ
members are read-only. A corrupt member, unsupported compression method or
encrypted member displays an error on its page. The navigation keys still work.

`--zip-encoding auto` is the default. UTF-8 flags always take precedence. Auto
uses UTF-8 if all unflagged names are valid UTF-8 and applies the configured code
page to all unflagged names otherwise. The first frame's label can change when
indexing finds a later name that requires fallback. Use `--zip-encoding utf8` to
always decode names as UTF-8, or `--zip-encoding legacy` to always use the code
page for unflagged names. The default is Windows-1252. For Japanese archives,
pass `--zip-code-page shift_jis`. `--zip-extension EXT` can be repeated to
replace the default `zip` and `cbz` extensions. `--no-zip` disables the built-in
ZIP reader.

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

Folder Entry order follows the snapshot's native relative-path order. Open a
supported loose image to read its folder, starting on that image. A folder the
reader cannot list, or a Flatpak document-portal path whose folder has not been
granted, leaves the image as a one-page book; a non-portal folder the Flatpak
sandbox can already list opens directly. Use `--recursive` to include subfolders
or `--no-recursive` to keep the listing at the root. With neither flag,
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

To measure the first 100 rows, resident metadata and full natural sort of a
shuffled one-million-entry ZIP64 book through the reader, run the release test.
It checks the resulting order and enforces the ten-second sort budget.

```sh
cargo test --locked --release -p lt-format-host --no-default-features --test integration zip_books::million_zip64_pages -- --nocapture
```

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
