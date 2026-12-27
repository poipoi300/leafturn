# PDF provider

Issue [#160](https://github.com/poipoi300/leafturn/issues/160). `providers/lt-pdf`
is the first-party PDF provider: a paged-document `lt:format` provider that
runs as the confined native worker `lt-pdf-worker`. Spike D substituted
libheif for PDFium because PDFium was not packaged; this closes that gap.
The contract additions are in [RFC 0160](rfcs/0160-document-provider-extensions.md).

## Pieces

| Piece | Where | Role |
| --- | --- | --- |
| Provider and session | [`providers/lt-pdf`](../providers/lt-pdf) | Probe, bounds, geometry, whole-page and region decode, zoom windows, outline. Backend-neutral. |
| `HayroBackend` | same crate | Pure Rust (hayro 0.9). Always built, nothing to install. |
| `PdfiumBackend` | same crate, feature `pdfium` (default) | `pdfium-render` bound with `dlopen` at run time. Nothing links PDFium. |
| `lt-pdf-worker` | same crate, `src/bin` | `lt_codec_worker::run(PdfProvider::default())`. Confined with Landlock, seccomp and `RLIMIT_AS`. |
| Fixtures | [`providers/pdf-fixtures`](../providers/pdf-fixtures) | Valid and hostile PDFs built in code. No binary is checked in. |
| Host side | [`lt_format_host::document`](../crates/lt-format-host/src/document.rs) | `Document`, `DocumentBook` (page order, labels, bookmarks) and NeeView's render-size rule. |
| Reader integration | [`crates/lt-app/src/pdf.rs`](../crates/lt-app/src/pdf.rs) | `PdfBook`, lazy zoom-tile `DocumentSprites`, private `PdfThumbnails`, worker discovery and `OpenedBook` wiring. |
| Outline UI | [`crates/lt-ui/src/reader/page_list.rs`](../crates/lt-ui/src/reader/page_list.rs) | Pages / Outline switcher in the page list, RTL-mirrored nesting and keyboard/AccessKit navigation. |
| Settings & import | [`crates/lt-settings`](../crates/lt-settings/src/native/mod.rs) | `[Archive.Pdf]` sparse `settings.toml` persistence, Settings toggle and NeeView `UserSetting.json` import. |
| PDFium recipe | [`packaging/pdfium`](../packaging/pdfium/pin.txt), [`scripts/fetch-pdfium.sh`](../scripts/fetch-pdfium.sh) | The pinned build and its checksums. |

## Choosing a backend

`PdfProvider::from_environment()` reads `LT_PDF_BACKEND` (`auto`, `pdfium`, `hayro`) and
`LT_PDFIUM_LIBRARY`. `auto`, the default, uses PDFium when its library loads
and hayro otherwise. `pdfium` insists: a
library that does not load stops the worker at startup instead of quietly
rendering with hayro. A host passes the variables through `WorkerSpec::env`.
`LT_PDFIUM_LIBRARY` names the one library to try; without it the worker looks
beside its executable, then on the system search path. The
provider version string names the backend, for example `0.1.0 (pdfium)`.

PDFium is bound when the provider is built, **before** the worker confines
itself: confinement forbids opening libraries. Once bound it needs no further
file access, which the worker tests prove on the pinned build.

## What the two backends do

Both pass the same test suites (`tests/integration/render.rs`, `tests/integration/hostile.rs`,
`tests/integration/worker.rs`), run once per backend that is present.

| | PDFium (`pdfium-render`) | hayro |
| --- | --- | --- |
| Installed | A shared library (3.9 MB packed) that `scripts/fetch-pdfium.sh` fetches, checksum-verified | Nothing; compiled in |
| Thread safety | Not thread-safe: one process-wide lock around every call | Single-threaded rendering (`vello_cpu` without its `multithreading` feature) |
| Input | Streams through the source; a file of any size | Whole file in memory, at most `max_input_bytes` (256 MiB) |
| Window render | `FPDF_RenderPageBitmap` with a start offset into a window-sized bitmap | `render_into` with a translated transform into a window-sized context |
| Window size limit | None beyond memory | 65 535 pixels a side (the `u16` pixmap); the 32 768 ceiling keeps every window under it |
| Annotations, form widgets | Drawn as stored | Not drawn: hayro 0.9 does not expose annotations |
| Fonts | Its own copies of the standard 14, plus system fonts when readable (never under confinement) | The standard 14 embedded (Foxit Type 1, from PDFium); no system fonts |
| JavaScript | Cannot run: the pinned build is `pdf_enable_v8 = false`, and `pdfium-render` leaves `m_pJsPlatform` null | No script engine exists |
| Passwords | `password-required` | `password-required` |
| Page count | `c_int` | `u32` |
| Outline | `FPDFBookmark_*`, local `GoTo` only | Read from the catalog: `/Dest`, `GoTo` actions, named destinations (`/Dests` and the `/Names` tree) |

Measured on one machine (Ryzen 9 9950X3D, release build, warm, one run each;
indicative, not a benchmark), with a 59-page, 3.1 MB text-and-table manual
(`/opt/svp/manual/en.pdf`, not checked in):

| Measure | PDFium | hayro |
| --- | --- | --- |
| Open and describe | 1.9 ms | 0.9 ms |
| One 763 × 1080 page, p. 1 / 6 / 21 | 1.9 / 1.8 / 2.5 ms | 2.1 / 3.2 / 4.7 ms |
| A 1024² window of a page at a 4000-pixel edge | 2.1–3.7 ms | 2.5–5.1 ms |
| First 43 outline entries | 0.3 ms | 0.1 ms |
| Peak resident (the test process) | 41 MB | 37 MB |
| Pixels against each other (page 6) | mean channel difference 1.4 / 255; 1.6% of pixels differ by more than 32, at stroke edges | |

Looking at both renders of page 6, the text, the table and the link text agree
to within anti-aliasing and a heavier table border in PDFium.

A `16 000 × 16 000` RGB image that is all zeros, 744 KB in the file and 768 MB
inflated (`hostile::inflate_bomb`): PDFium returned the page in 0.11 s;
hayro decoded the image into memory and took 11 s with no cap, so under the
worker's 3 s decode deadline and address-space cap it is stopped. That is
the case the worker boundary exists for, and `tests/integration/worker.rs` checks that
the host stays whole and the next document renders.

Pick PDFium for fidelity, annotations and files larger than memory; the
pure-Rust renderer is what ships when no PDFium does, and what every CI lane
runs.

## Rendering model

* A page's **source size** is its crop box in points, one point to one pixel,
  rotated, as NeeView's `GetSourceSize`. Zero, negative or non-finite boxes
  become a blank A4 page; larger than `max_edge` shrinks to fit.
* `Full` is the source size, `Region` is a rectangle in source coordinates,
  `Scaled(edge)` is the whole page with its longest edge at `edge`, which may
  exceed the source size, clamped to the page's ceiling and to
  `max_pixels`.
* `PageView { index, edge, window }` renders one window of the page scaled to
  `edge`, so a zoomed page stays sharp without being drawn whole.
* The reader draws those windows as tiles through the GPU atlas, or through
  the CPU compositor when the view is rotated or flipped, uses
  nearest-neighbour sampling or runs effects. Once a composited view rests,
  it asks the worker for the tiles shown at the displayed level, through the
  same scheduler as the atlas, and sharpens as they arrive. Elsewhere,
  including where a tile fails, it samples the finest level in memory: at
  worst the resident whole-page raster. One view's tiles stay under half of
  the page's sprite cache and of the decode pool; a view too large for that
  is drawn a level coarser.
* NeeView renders a PDF page raised uniformly to fill
  `Config.Archive.Pdf.RenderSize` (1920 × 1080) when it fits inside, and cuts
  to `Config.Performance.MaximumSize` (4096 × 4096). `DocumentOptions` keeps
  both settings and the rule (`fixed_size`); asked for the size a page will
  show at, it replaces the fixed ceiling with one that follows the viewport.
* Output is opaque RGBA8 over white.

## Limits

| Bound | Default | Where it bites |
| --- | --- | --- |
| Longest render edge (DPI ceiling) | 32 768 px | `PageGeometry::max_edge`; a view past it is `output-rejected` |
| Pixels in one frame | 32 Mpx (128 MiB) | whole-page `Scaled` is clamped; a window over it is `limit-exceeded(output-bytes)` |
| Pages | 100 000 | `limit-exceeded(entries)` at open |
| Input held in memory | 256 MiB | hayro only |
| Outline entries / depth | 20 000 / 16 | later bookmarks dropped; at most 32 levels in the contract |
| Outline title | 1024 bytes | cut on a character boundary |
| Outline page | 1024 entries | `limit-exceeded(entries)` from a worker that sends more |

The host adds the worker's own bounds: the shared arena (the largest frame),
the address-space cap, the decode deadline (which kills a runaway renderer),
and `DocumentOptions::frame_bytes`, which a frame must fit before the worker is
asked for it. Backend calls run under `catch_unwind`, so a renderer panic is
`corrupt`, not a dead process; an allocation that cannot be had, or a deadline,
kills the worker and the supervisor restarts it with the session intact.

## Hostile files

`providers/pdf-fixtures::hostile` makes each of these, and the suites check
that the result is a typed error or a bounded render, in process and through
the confined worker: not a PDF, truncated, wrong cross-reference offsets,
encrypted, a billion-point and a zero-area and a nonsense media box, a page
count that lies, 2 000 pages, page trees 2 000 deep and circular, looping and
500-deep and 3 000-wide outlines, a form that draws itself, JavaScript, launch
and URI actions, an image that claims 100 000² pixels, and the inflate bomb.

### What the backends do not bound

An adversarial run of about 80 crafted files against both backends, in
process, found content whose cost neither backend caps. A page in one of these
classes can abort the process, exhaust memory or run for minutes, so the
worker's confinement, address-space cap and decode deadline are the only
defence, and the host sees a typed error or `worker-gone` and a fresh worker:

* hayro aborts on an allocation it cannot make (a fax image whose row is a
  terabyte), overflows its stack on a PostScript function nested 100 000
  deep, and allocates 3–6 GB for images whose declared size overflows or a
  500 000-element fill. Paths with millions of dashes, a form that
  exponentially reuses itself and 600 000 curves run past a minute.
* PDFium aborts ("Rust cannot catch foreign exceptions") on the exponential
  form and takes more than a minute on 500 000 fills.

`ccitt_bomb`, `deep_function` and `inflate_bomb` run through the confined worker
under a 512 MiB cap and a 3 s deadline in
`content_that_exhausts_or_aborts_a_backend_costs_the_worker_not_the_host`. Do
not run a PDF backend in the host process.

## Verifying

`lt-app` looks for `lt-pdf-worker` next to its executable. Set
`LEAFTURN_PDF_WORKER` to use a worker built or installed elsewhere.

```sh
cargo nextest run --locked -p lt-pdf -p pdf-fixtures        # hayro always
scripts/fetch-pdfium.sh                                      # then PDFium too
cargo nextest run --locked -p lt-pdf
```

Without the library the tests that need PDFium do not run, and say so. The
PDFium code is covered only when it is present, so a coverage run should fetch
it first. `LT_PDFIUM_LIBRARY` points the tests at another copy.

## Known gaps

* Linux only, like every native worker; macOS and Windows return an explicit
  unsupported-platform message until their native worker sandboxes land.
* Nested PDFs inside folders or archives are not expanded automatically; open
  the PDF file directly.
* `Archive.Pdf.SupportFileTypes` and `Archive.Pdf.RenderSize` are configured in
  `settings.toml` or imported from NeeView's `UserSetting.json`; the settings
  window exposes `Archive.Pdf.IsEnabled` and has no list/size widget yet.
* `nv.Config` scripting access waits for #9.
* PDFium loops in a hostile outline are cut by the entry bound, not detected.
