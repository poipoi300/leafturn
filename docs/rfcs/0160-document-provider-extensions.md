# RFC 0160 · Paged-document extensions to `lt:format`

Issue [#160](https://github.com/poipoi300/leafturn/issues/160) adds the first
paged-document provider, PDF. The `lt:format@1` contract describes one size per
source and a flat list of members. A PDF has pages of different sizes that
render at any scale, and an outline. This RFC adds the smallest native
extension that carries both, and leaves the WIT, and so every component,
unchanged.

## What changes and what does not

`wit/lt-format@1/format.wit` and its mirror test do not change. Components never
serve documents in this release, and the extension below is native-only, the
way `decode_samples`, `pixel_aspect` and `read_member` already are. A
component that is later asked for these calls answers `unsupported`.

`lt-format-api` gains three optional `Session` methods, each defaulting to
`Err(Unsupported)`:

| Method | Purpose |
| --- | --- |
| `page_geometry(index) -> PageGeometry` | The size of one page and the longest edge it renders at. |
| `decode_view(&PageView, sink)` | One window of one page at a chosen zoom. |
| `outline(cursor, limit) -> OutlinePage` | The bookmarks, flattened in reading order, in pages. |

The native worker protocol moves from version 2 to 3 for the matching
messages: `PageGeometry`, `DecodeView` and `Outline` from the host, and
`Geometry` and `Outlined` from the worker. `DecodeView` ends with `Decoded`
like `Decode`, and its pixels travel through the same sealed arena. A host and
a worker of different protocol versions refuse each other at the hello, as
before.

## Geometry

`Description.width` and `height` stay the size of the first page. They are all
a single-size consumer can know. `page_geometry` gives the rest:

* `width`, `height`: the page at source size, one point to one pixel, after
  rotation and cropping, as NeeView reports a PDF page's source size. This is
  what `DecodeTarget::Full` returns and the coordinate space of
  `DecodeTarget::Region`.
* `max_edge`: the longest edge, in pixels, the provider renders the page at. It
  is the DPI ceiling. A page whose own size exceeds it is shrunk to fit.

`OutputContract::for_page` derives the contract from a page's geometry:
`Full` is exactly the source size, `Scaled(edge)` may *exceed* the source size
up to the ceiling (for a bitmap `Scaled` never enlarges; for a vector page it
must), and a region lies in source coordinates. `OutputContract::for_request`
is `for_page` with a geometry made from the description, so existing callers
behave as before.

`PageGeometry::scaled(edge)` fixes the rounding of the whole-page size at a
given edge, so a provider and a host agree on a window's coordinates: the
longest side is `edge` and the other is `round(side × edge / longest)`, at least
one pixel.

## Zoom windows

`PageView { index, edge, window }` asks for the page scaled so its longest edge
is `edge` (at most `max_edge`), cropped to `window` in that scaled page's
pixels. `OutputContract::for_view` makes the output exactly the window. A
viewer that is zoomed in asks for the visible window at the zoom, so the text
stays sharp without rendering the whole page at that scale. A whole page is the
window that covers it. The provider refuses an `edge` beyond `max_edge` or a
window outside the page with `output-rejected`, and a window over its pixel
budget with `limit-exceeded(output-bytes)`.

## NeeView's render size

NeeView renders a PDF page at its source size, raised uniformly to fill
`Config.Archive.Pdf.RenderSize` (default 1920 × 1080, at least 256 on each
side) when it would fit inside, and cut to `Config.Performance.MaximumSize`.
The provider carries no setting. `lt-format-host::document::DocumentOptions`
holds both and implements that rule as `fixed_size`, taking the size the page
will be shown at, so the fixed 1920 × 1080 ceiling becomes a floor that the
viewport raises. The host then asks for `Scaled` at the result, never above
`max_edge`.

## Outline

`OutlinePage { entries, next }` follows `ListPage`: entries in order, a cursor
that strictly advances, a limit the provider may not exceed. Each
`OutlineEntry { title, depth, page }` has a UTF-8 title of at most 1024 bytes,
a depth of at most 32, and a page index that is `None` for a bookmark that
points anywhere but a page of this document. A bookmark precedes its children,
which precede its next sibling, so depth alone rebuilds the tree.

A provider never follows an outline target: a launch action, a URI or a remote
`GoTo` gives `page: None`. The host checks every page against the page count
(`OutlinePage::checked`) and bounds the whole outline at
`lt_format_host::document::MAX_BOOKMARKS` entries. A document without an
outline answers with an empty page.

## Native settings

`settings.toml` persists NeeView's `Config.Archive.Pdf` under `[Archive]`
(`default_source = "neeview-46.3-archive-config"`) with nested `[Archive.Pdf]`,
serialized sparsely when values differ from NeeView 46.3 defaults:

| Key | Type | Default | Rule |
| --- | --- | --- | --- |
| `Archive.Pdf.IsEnabled` | `bool` | `true` | Enables PDF document dispatch; exposed as a toggle in Settings -> Opening books. |
| `Archive.Pdf.SupportFileTypes` | `Vec<String>` | `[".pdf"]` | Canonical lowercase leading-dot single extensions (no duplicates or path separators); empty list matches no files. |
| `Archive.Pdf.RenderSize` | `[u32; 2]` | `[1920, 1080]` | Baseline layout/render floor `(width, height)`, each side `>= 256`. |

The NeeView `UserSetting.json` importer maps all three keys (`FileTypeCollection`
semicolon-separated strings and WPF `Size` `"W,H"` pairs, clamping imported
`RenderSize` sides to `>= 256` and declining malformed opaque values).

## Version and compatibility

Protocol version 3 is a breaking change to the worker wire only. Workers ship
beside the application and are rebuilt with it. The component contract is
unchanged and the API version stays `1.0`.
