# Cross-platform NeeView port: plan (fable-ux)

Lens: UX, interaction design and theming. All other sections are covered, but sections 7 and 8
carry the most detail.

Conventions: **[V]** = verified in this session (NeeView source at `ref/NeeView`, commit 686a433,
or a web source read today, 2026-11-18). **[A]** = assumption that a spike must confirm.
Source paths are relative to `ref/NeeView/`.

---

## 1. Executive summary and key decisions

Build a new Rust application (working name **Tobira**, see section 13) that reaches NeeView v46.3
feature parity on Linux, macOS and Windows. It is a re-implementation informed by the MIT source,
not a line-by-line translation: WPF idioms (ObservableObject, XAML bindings, strategy classes per
page type) do not map to GPUI or to a data-oriented core, but NeeView's *vocabulary* (command
names, config paths, theme keys, gesture strings, file formats) is kept as a compatibility layer
so existing users, scripts and settings carry over.

The product thesis for "better than the original while keeping NeeView users at home":

1. **Same nouns, same verbs.** Every NeeView command, config key and gesture string has a
   one-to-one mapping. A "NeeView Classic" preset reproduces default layout, keys, mouse gestures
   and touch areas on first run after import.
2. **Everything is discoverable.** NeeView's power lives in a large settings window. We add a
   command palette, a binding inspector, a live gesture HUD, searchable settings and a visual
   tap-zone editor, all driven by the same command registry.
3. **One customisation model.** Theme, layout, keymap, gestures and scripts are plain text files
   in one config directory, hot-reloaded, shareable as a single "look pack".
4. **Reading never waits.** A page turn to a cached page lands in one frame; an uncached page
   shows a preview within one frame and sharpens in place.

### Key decisions

| # | Decision | Alternatives considered | Why rejected |
|---|---|---|---|
| D1 | Clean re-implementation in Rust, keeping NeeView's names and file formats as a compat layer. License `MIT OR Apache-2.0`, with upstream notice. | (a) Mechanical port of the C#. (b) Strict clean-room with no source reading. | (a) WPF object graph defeats DOP and GPUI's model. (b) Unnecessary: upstream is MIT **[V]** (`LICENSE.md`), so reading and deriving is permitted with attribution. |
| D2 | UI on `gpui-kit`, pinned exactly (`=0.10.x`), default `gpui-pre` backend. Styled widgets from `gpui-component`; the viewport and reading chrome built directly on `gpui-base`. | Raw GPUI from the Zed repo; `gpui-fast` backend; iced; egui; Slint. | The brief fixes GPUI Kit. Raw GPUI loses dock, theme registry, AccessKit wiring. `gpui-fast` is a separate, younger repo (0.1.x) **[V]**; keep it as a CI-built feature flag, not the default. |
| D3 | Viewport renders through GPUI image sprites fed from a host-owned tile cache (CPU-decoded, GPU-uploaded by GPUI). Heavy effects run in a host-owned offscreen `wgpu` pipeline and re-enter as tiles. | Custom shaders inside GPUI; native child surface for the viewport; a GPUI fork with a raw wgpu escape hatch. | Upstream GPUI has a fixed primitive set, no custom shader hook and no external-texture import; `paint_surface` is macOS-only and YCbCr-only **[V, community reports]**. Forks exist but pinning to one contradicts D2. We prototype an upstreamable external-texture patch as a spike, without depending on it. |
| D4 | Plugins: WASM Component Model (`wasmtime`) as the default ABI; out-of-process native hosts for codecs that cannot be WASM (FFmpeg/mpv, Susie, libheif with hardware paths). No in-process dylibs. | Rust dylib ABI; C ABI dylibs (Susie style); Lua. | Dylibs have no sandbox, no stable Rust ABI and crash the reader. NeeView itself already runs Susie plugins out of process **[V]** (`NeeView.Susie.Server/`). |
| D5 | Formats declare a **presentation kind** (raster, tiled raster, animation, paged document, timed media, 3D scene, text); the host owns the few presenters. Plugins supply data, not UI. | Let each plugin draw its own surface. | Per-plugin surfaces cannot be themed, cannot share input bindings, and GPUI cannot composite foreign surfaces portably (D3). |
| D6 | Scripting stays JavaScript, on QuickJS (`rquickjs`), with an `nv` object compatible with NeeView's `.nvjs` API. UI-contributing mods wait for `gpui-shell`. | Lua/Rhai; `boa`; adopt `gpui-shell` now. | NeeView scripts are JS (Jint) **[V]** (`NeeView/Script/JavascriptEngine.cs`); changing language strands users. `gpui-shell` is explicitly "milestone M0: a feasibility baseline, not a stable interface" **[V]**. |
| D7 | Theme files are a superset of the GPUI Kit theme JSON, plus app tokens, plus NeeView-style references and alpha expressions. | Invent a new format; CSS; only use Kit's schema. | Superset means all Kit community themes work unchanged, and NeeView themes import losslessly. Kit's schema alone has no viewer tokens. |
| D8 | Config is TOML files (settings, keymap, layout), hot-reloaded; state (history, bookmarks, thumbnails) is SQLite. | One big JSON like `UserSetting.json`; all-SQLite. | TOML is hand-editable and diffable; NeeView already watches its settings file **[V]** (`SaveData/UserSettingWatcher.cs`). History with 100k entries is a database problem. |
| D9 | Localisation with Fluent; bootstrap by converting NeeView's 9 `.restext` languages. | `rust-i18n` (YAML keys); gettext. | Fluent handles plurals and gendered/ordered arguments; converted keys keep the upstream translators' work (MIT, attributed). |

---

## 2. NeeView feature inventory and parity matrix

Tiers: **T0** MVP (usable daily reader), **T1** core parity, **T2** full parity, **T3** parity
tail or platform-specific replacement.

### 2.1 Viewing and page model

| Feature | Source | Tier | Notes |
|---|---|---|---|
| Page modes: single, two-page (wide), panorama | `NeeView/Book/PageMode.cs`, `Command/Commands/ToggleIsPanoramaCommand.cs` | T0/T1 | Panorama becomes a first-class continuous strip. |
| Orientation horizontal/vertical, read order LTR/RTL | `Book/PageFrameOrientation.cs`, `Book/PageReadOrder.cs` | T0 | |
| Wide-page handling, divide page, single first/last page | `Command/Commands/ToggleIsSupportedDividePageCommand.cs` etc. | T1 | |
| Stretch modes (None, Uniform, UniformToFill, UniformToSize, UniformToVertical, UniformToHorizontal), allow scale up/down | `Book/PageStretchMode.cs`, `Config/ViewConfig.cs` | T0 | |
| Pan, zoom, rotate, flip, base scale, keep-transform across pages/books | `Config/ViewConfig.cs`, `PageFrames/*Transform*.cs` | T0/T1 | |
| Scroll types incl. "N-type" reading scroll, page-size scroll | `PageFrames/NScroll.cs`, `Commands/ViewScrollNTypeDownCommand.cs` | T1 | Key ergonomic feature; kept and improved (7.6). |
| Loupe, hover scroll, auto-scroll, inertia | `MouseInput/Loupe*.cs`, `MouseInput/HoverTransformControl.cs`, `MouseInput/InertiaComponent.cs` | T1 | |
| Page move animation, easing | `Config/PageMoveType.cs`, `PageFrames/*Ease*.cs` | T1 | Motion tokens, reduced-motion aware. |
| Backgrounds: black, white, auto, check, check-dark, custom | `ContentCanvas/BackgroundType.cs` | T0 | Become theme tokens. |
| Resize filter, dot-keep (pixel exact), nearest neighbour, unsharp mask | `Config/ImageResizeFilterConfig.cs`, `ImageDotKeepConfig.cs`, `UnsharpMaskConfig.cs` | T1 | |
| Trim, custom size, grid overlay, auto-rotate | `Config/ImageTrimConfig.cs`, `ImageCustomSizeConfig.cs`, `ImageGridConfig.cs`, `AutoRotatePolicy.cs` | T1 | |
| 16 effect units (bloom, blur, colour select, colour tone, colorize, emboss, HSV, level, magnify, monochrome, pixelate, ripple, sharpen, swirl, ...) and effect profiles | `NeeView/NeeView/Effects/*EffectUnit.cs`, `Config/EffectProfile*.cs` | T2 | WGSL in the host effect pipeline. |
| Slideshow | `SlideShow/` | T1 | |
| Main view in floating window, full desktop, topmost | `Commands/ToggleMainViewFloatingCommand.cs`, `ToggleFullDesktopCommand.cs` | T2 | |

### 2.2 Books, archives and sources

| Feature | Source | Tier | Notes |
|---|---|---|---|
| Folder as book, recursive folders, nested archives | `Archiver/FolderArchive.cs`, `ArchiveEntryTree.cs` | T0 | |
| Zip (read, and write for delete/rename) | `Archiver/ZipArchive.cs`, `ZipArchiveWriter.cs` | T0 | |
| 7z/rar and others via 7-Zip | `Archiver/SevenZipArchive.cs`, `SevenZipSharp/` | T1 | |
| PDF (Pdfium, WinRT) | `Archiver/PdfPdfiumArchive.cs`, `PdfWinRTArchive.cs` | T1 | Plugin (section 6). |
| Media as book (video/audio), playlists as book | `Archiver/MediaArchive.cs`, `PlaylistArchive.cs` | T2 | |
| Susie plugins (image and archive), 32-bit server | `NeeView.Susie/`, `NeeView.Susie.Server/`, `Archiver/SusieArchive.cs` | T3 | Windows-only bridge plugin. |
| Pre-extraction, temp files, archive cache, password keys | `Archiver/ArchivePreExtractor.cs`, `ArchiveKeyCache.cs`, `TempFileCache.cs` | T1 | |
| Sort modes (name, time, size, entry, random; asc/desc), natural sort | `Book/PageSortMode.cs`, `System/NaturalSort.cs` | T0 | |
| Per-book memory (page, settings), book lock, page marks | `Book/BookMemento.cs`, `SaveData/SaveDataProfile.cs` | T0/T1 | |
| Moved-file tracking by file id | `FileResolver/FileIdResolver.cs` | T2 | inode/file-id per platform. |

### 2.3 Formats

| Feature | Source | Tier |
|---|---|---|
| WIC decoders, MagicScaler path, WebP | `Bitmap/DefaultBitmapDecoder.cs`, `MagicScalerBitmapDecoder.cs`, `WebPDecoder.cs` | T0 |
| Animated GIF/PNG/WebP | `AnimatedImage/`, `Page/AnimatedPageContent.cs` | T1 |
| SVG | `PictureSource/SvgPictureSource.cs` | T1 |
| Video/audio (MediaPlayer, VLC) | `ViewContents/VlcMediaPlayerCanvas.cs`, `Vlc.DotNet/` | T2 |
| Metadata, EXIF, GPS | `SidePanels/FileInfo/`, `MediaInfo/` | T1 |

### 2.4 Panels and chrome

| Feature | Source | Tier |
|---|---|---|
| Bookshelf with folder tree, quick access, search | `SidePanels/Bookshelf/`, `NeeLaboratory.IO.Search/` | T0/T1 |
| Page list, contents tree | `SidePanels/PageList/` | T0 |
| History, bookmarks (folders), playlist | `SidePanels/History/`, `Bookamrk/`, `Playlist/` | T1 |
| File information, navigator, image effect panels | `SidePanels/FileInfo/`, `Navigate/`, `ImageEffect/` | T1/T2 |
| Dockable panels, left/right docks, floating panel windows | `NeeView/NeeView/Runtime/LayoutPanel/`, `SidePanels/CustomLayoutPanelManager.cs` | T1 |
| Auto-hide of menu, slider, panels with delays and hit margins | `Config/AutoHideConfig.cs`, `MainWindow/*AutoHideDescription.cs` | T1 |
| Menu bar, address bar, breadcrumb, page slider, film strip, caption bar | `MenuBar/`, `AddressBar/`, `BreadcrumbBar/`, `PageSelect/PageSlider/`, `Config/FilmStripConfig.cs` | T0/T1 |
| List item styles: normal, content, banner, thumbnail | `Config/PanelsConfig.cs` (`NormalItemProfile` ... `ThumbnailItemProfile`) | T1 |
| Toasts, info messages (normal and tiny), window title templates | `Toast/`, `InfoMessage/`, `StringTemplate/`, `MainWindow/TitleStringFormatter.cs` | T1 |
| Themes: 5 built-in plus custom JSON | `Libraries/Themes/*.json`, `Styles/ThemeProfile.cs` | T0 |

### 2.5 Input, commands, scripting

| Feature | Source | Tier |
|---|---|---|
| About 220 commands with parameters, groups, pair partners, show-message flag | `Command/Commands/` (227 files), `Command/CommandElement.cs` | T0 to T2 |
| Per-command shortcut keys, mouse gesture, touch gesture | `Command/CommandElement.cs` lines 585 to 587 | T0/T1 |
| Mouse: modifier+button, double click, wheel, horizontal wheel, modifier mouse buttons | `InputGesture/MouseExAction.cs`, `MouseWheelAction.cs`, `MouseHorizontalWheelAction.cs`, `ModifierMouseButtons.cs` | T0 |
| Mouse gestures as U/D/L/R/C sequences | `MouseInput/MouseSequence.cs`, `MouseDirection.cs` | T1 |
| 17 drag actions (move, scale, angle, flip, marquee zoom, loupe, window move, ...) | `MouseInput/DragActions/` | T1 |
| Long-press modes: loupe, auto-scroll, repeat | `MouseInput/LongButtonDownMode.cs` | T1 |
| Touch areas L1, L2, R1, R2, Center; touch drag/hold actions; pinch scale and angle | `TouchInput/TouchArea.cs`, `TouchAction.cs`, `Config/TouchConfig.cs` | T2 |
| Customisable context menu and main menu | `Menu/MenuTree.cs`, `Setting/ContextMenuSettingControl.xaml` | T1 |
| JavaScript scripting, script commands, events (`OnStartup`, `OnBookLoaded`, `OnPageChanged`, `OnPageEnd`, `OnWindowStateChanged`), console | `Script/`, `SampleScripts/*.nvjs`, `Config/ScriptConfig.cs` | T2 |
| Command-line options, single-instance/remote command, tray | `App.Option.cs`, `System/AppRemoteCommandServer.cs`, `System/TaskTray.cs` | T1/T2 |

### 2.6 File operations and integration

| Feature | Source | Tier |
|---|---|---|
| Copy/cut/paste/delete/rename files and books, trash, destination folders | `System/FileIO.cs`, `TrashBox.cs`, `DestinationFolder/` | T1 |
| External apps, open in explorer, clipboard image copy | `External/` | T1 |
| Export image, export book, print | `ExportImage/`, `Print/` | T2 |
| File associations, explorer context menu | `System/FileAssociation*.cs`, `ExplorerContextMenu.cs` | T1 |
| Settings export/import backup | `SaveData/Exporter.cs`, `Importer.cs` | T1 |
| 9 UI languages | `Languages/*.restext` | T0 (en), T1 (rest) |

---

## 3. Architecture

### 3.1 Workspace layout

```
crates/
  tb-core        # ids, arenas, page/book tables, layout math. No IO, no UI. no_std-friendly.
  tb-vfs         # sources: fs, archives, nested archives, plugin-provided containers
  tb-decode      # decode scheduler, built-in decoders, tile pyramid builder
  tb-cache       # byte-budgeted caches: decoded tiles, thumbnails (SQLite), archive temp
  tb-color       # ICC parsing, transforms (moxcms), display profile lookup
  tb-fx          # offscreen wgpu effect/resample pipeline (WGSL)
  tb-plugin      # wasmtime host, WIT bindings, out-of-process host protocol, registry
  tb-command     # command registry, parameter schemas, trigger grammar, resolver
  tb-input       # raw event normalisation, gesture/long-press/drag recognisers
  tb-theme       # theme format, expression resolver, token tables, NeeView import
  tb-layout      # bars, docks, auto-hide, workspace presets (data model only)
  tb-settings    # schema, TOML persistence, migration, NeeView import
  tb-script      # QuickJS host, `nv` compat API
  tb-i18n        # Fluent bundles, restext converter (xtask)
  tb-library     # history, bookmarks, playlists, quick access, search index
  tb-ui          # GPUI views: viewport, panels, bars, palette, settings, editors
  tb-app         # binary: wiring, CLI, single-instance IPC, platform integration
plugins/         # first-party format plugins (wasm) and native hosts
wit/             # plugin interface definitions, versioned
xtask/           # codegen, theme lint, restext conversion, packaging
```

Rule: only `tb-ui` and `tb-app` depend on `gpui-kit`. Everything else is headless and testable
without a window. This also contains the cost of GPUI Kit's weekly breaking releases **[V]**
(v0.8.0 to v0.10.0 shipped in four weeks, each with upstream API changes).

### 3.2 Data-oriented core

Books and pages are tables, not object graphs.

```rust
pub struct BookId(u32); pub struct PageId(u32); pub struct TileKey(u64);

pub struct PageTable {            // structure of arrays, one row per page
    name:      Vec<StrId>,        // interned, arena-backed
    entry:     Vec<EntryRef>,     // (source id, index inside container)
    size_px:   Vec<[u32; 2]>,     // 0,0 until probed
    kind:      Vec<PresentKind>,  // raster, animation, document page, media, scene...
    flags:     Vec<PageFlags>,    // wide, probed, failed, marked...
    byte_len:  Vec<u64>,
    mtime:     Vec<i64>,
    sort_key:  Vec<SortKey>,      // precomputed natural-sort collation key
}
```

- Sorting permutes an index vector (`order: Vec<PageId>`), never the rows.
- Spread layout is a pure function `(order, size_px, flags, BookSettings) -> Vec<Frame>`, where
  `Frame { pages: [Option<PageId>; 2], rect }`. It is recomputed incrementally and unit-tested
  against fixtures. This replaces `PageFrames/PageFrameFactory`-style classes.
- View state is one small `Copy` struct (`scale, angle, flip, offset, frame_index`), so
  animation is interpolation between two values and "keep transform" is a copy.
- Hot loops (visibility, tile selection, preload ranking) iterate dense arrays with no
  allocation per frame.

### 3.3 Threading and async

| Lane | Runs | Mechanism |
|---|---|---|
| UI | GPUI foreground executor: input, layout, paint | never blocks; target under 2 ms of app code per frame |
| Decode pool | CPU decode, resample, tile cut | fixed pool `min(cores-1, 8)`, priority queue with cancellation tokens (NeeView's `JobEngine/` has the same roles **[V]**) |
| IO pool | file reads, archive extraction | 2 to 4 threads; one in-flight reader per solid archive |
| Thumbnail lane | lowest priority, preemptible | shares decode pool with a 25% cap |
| Plugin lane | wasm instances, epoch-interrupted | one store per call chain; fuel and memory limits |
| Media | out-of-process host | shared-memory frame ring |

Priorities are recomputed on every navigation: visible pages, then next in reading direction (2
ahead, more at high turn velocity), then previous 1, then thumbnails in view. Stale jobs are
cancelled, not finished.

### 3.4 Memory budgets (defaults, all configurable)

- Decoded tile cache: `min(25% RAM, 2 GiB)`; GPU-resident estimate tracked separately, 512 MiB.
- Thumbnail RAM cache: 64 MiB; disk cache: 1 GiB with LRU eviction.
- Archive pre-extraction: memory up to 256 MiB per book, then temp dir (mirrors
  `Archiver/PreExtractMemory.cs` **[V]**).
- Per wasm plugin instance: 256 MiB linear memory by default; manifest may request more.

### 3.5 IO

Memory-map plain files; stream archive entries; treat network paths as slow (longer timeouts, no
directory pre-probing). Probing reads only headers for `size_px`. `notify` watches the open book
folder and the config directory.

---

## 4. Rendering pipeline on GPUI

### 4.1 What GPUI gives and withholds

- **[V]** GPUI's custom-drawing hook is `canvas(...)` over a fixed 2D primitive set; there is no
  API to import an app-owned GPU texture, and no custom shader hook in `gpui` 0.3.10.
- **[V, community reports]** `Window::paint_surface` is macOS-only and accepts only 4:2:0 YCbCr
  frames; the Linux wgpu renderer skips surfaces. A Zed PR proposes BGRA on macOS.
- **[V]** `RenderImage` holds CPU frames; GPUI uploads them to its atlas.
- **[A]** Maximum single image size before atlas limits bite (expect 8192 or 16384 px per side);
  cost of dropping and re-uploading images; whether image sprites accept an arbitrary affine
  transform (rotation by any angle). Spike S1 measures all three.

### 4.2 Pipeline

1. **Decode** to linear-light or source-space RGBA8/RGBA16 tiles of 512 px with a 1 px gutter.
2. **Colour-manage** on CPU (`moxcms`): source ICC to display profile, per tile, SIMD. HDR and
   wide-gamut output are out of scope until GPUI exposes a non-sRGB surface **[A]**.
3. **Pyramid**: levels at 1, 1/2, 1/4 ... built lazily with `fast_image_resize` (Lanczos3 by
   default; the filter is the `ImageResizeFilter` setting). For images under 4096 px per side a
   single level-0 image plus one screen-fit level is enough.
4. **Select**: per frame, choose the level whose texel density is at or just above 1:1 at the
   current zoom, and the tiles intersecting the viewport plus a one-tile margin.
5. **Present**: each selected tile is a `RenderImage` painted through the viewport `canvas`.
   Missing tiles fall back to the nearest coarser level, so there is never a blank frame.
6. **Evict**: LRU by bytes; tiles outside two viewports are released from the GPU first.

Very large images (for example 30000 by 20000) never exist as one texture and never fully
decoded if the decoder supports region or scaled decode (JPEG DCT scaling, tiled TIFF, JXL
progressive); otherwise decode once to tiles and drop the full buffer.

### 4.3 Transforms

- Pan and zoom: translate and scale of tile quads; no re-decode. Zoom re-selects pyramid level
  after 120 ms of settle and cross-fades.
- Rotation by 90-degree steps and flips: remap tile quads **[A]**, else CPU-rotate the screen-fit
  level (under 5 ms for 4K).
- Free rotation (`ViewConfig.AngleFrequency`, angle drag): if GPUI cannot rotate sprites, the
  `tb-fx` pipeline renders the rotated viewport offscreen at screen resolution and hands back one
  image. During the drag we render at half resolution (budget: 4 ms at 1440p) and sharpen on
  release. This is the "workable, not ideal" path the Kit discussion describes **[V]**, and it is
  acceptable here because a still image changes only while the user is dragging.
- Two-page spreads: two page quads in one frame with a theme-controlled gutter and optional
  centre shadow; the frame, not the page, is the unit of fit and transform.

### 4.4 Filters and effects

`tb-fx` owns a headless `wgpu` device. Effects are WGSL passes chained per `EffectProfile`
(port of the 16 units, section 2.1). Output is read back once per change, then cached as tiles
keyed by `(page, level, effect-hash)`. Readback cost matters only while a slider is moving; the
effect panel previews on the screen-fit level (about 2 to 4 MiB) to hold 60 fps.

### 4.5 Transitions and frame pacing

Page-turn animation (slide, fade, none; maps `PageMoveType` and `PageMoveDuration`) animates
frame rects on the UI thread from motion tokens. GPUI redraws on notify only, so idle cost is
zero. During animation or playback we request frames explicitly.

### 4.6 Timed media and 3D

- Video: an out-of-process media host (libmpv or FFmpeg) writes frames into a shared-memory
  ring. macOS uses `paint_surface` with YCbCr. Elsewhere frames upload as BGRA images: 1080p60 is
  about 500 MiB/s of upload, which spike S2 must show is sustainable; 4K falls back to 30 fps or
  to a native child surface placed under the viewport rect (subsurface on Wayland, child HWND on
  Windows) with GPUI chrome in auto-hidden overlay windows **[A]**.
- 3D (glb): `tb-fx` renders the scene offscreen with host-owned `wgpu`; orbit input comes from
  the normal command system (D5). Same readback path as free rotation.
- Long-term: land an external-texture primitive upstream (dma-buf / IOSurface / DXGI shared
  handle). Tracked as an opportunity, not a dependency.

---

## 5. Plugin and mod system

### 5.1 ABI

| Option | Sandbox | Portability | Perf | Verdict |
|---|---|---|---|---|
| WASM components (`wasmtime`, WIT) | strong: no ambient FS/network | one artefact for all OS/arch | 1.2 to 2x native for decoders; SIMD128 available | **default** |
| Out-of-process native host (stdio/UDS + shared memory) | process boundary, OS sandbox where available | per-platform binaries | native, one copy per frame | for FFmpeg/mpv, Susie, vendor codecs |
| In-process dylib | none | per-platform, ABI-fragile | best | rejected (D4) |

### 5.2 Format interface (sketch)

```wit
package tobira:format@1.0.0;

interface probe  { sniff: func(head: list<u8>, name: string) -> option<match>; }
interface raster {
  resource image {
    open: static func(src: borrow<source>) -> result<image, error>;
    info: func() -> image-info;             // size, frames, icc, orientation, levels
    decode: func(req: region-request) -> result<pixels, error>; // region + scale
  }
}
interface container {                      // archives, PDFs, playlists
  resource book {
    open: static func(src: borrow<source>, key: option<string>) -> result<book, error>;
    entries: func() -> list<entry>;
    read: func(index: u32) -> result<source, error>;
    render-page: func(index: u32, req: region-request) -> result<pixels, error>; // documents
  }
}
interface metadata { read: func(src: borrow<source>) -> list<tuple<string, value>>; }
```

`source` is a host resource with `read-at(offset, len)`, so plugins never see paths. Pixel
buffers return through a host-allocated buffer to avoid double copies.

### 5.3 Presentation kinds

A plugin's manifest states which host presenter it feeds: `raster`, `tiled-raster`, `animation`
(frames plus delays), `paged-document`, `timed-media` (native host only), `scene3d` (returns
meshes, materials, textures in a host-defined layout), `text`. New kinds require a host release;
that is deliberate, because each presenter must honour themes, bindings and accessibility.

### 5.4 Capabilities, versioning, distribution

- Manifest `plugin.toml`: id, version, WIT world and version, claimed extensions and MIME types,
  magic-byte sniffers, capabilities requested (`read-sibling-files`, `network`, `temp-dir`,
  `memory > 256MiB`). Default grants are none beyond the source handed in.
- Format conflicts are resolved by a user-visible priority list per extension (NeeView has
  `SelectArchiver` and a Susie priority setting; same idea).
- WIT packages are semver'd; the host supports the current and previous major.
- Distribution: a static index in a Git repository (signed with minisign), plugins as release
  artefacts; `tobira plugin add <id|path|url>`. No mandatory account, no telemetry.
- Mod types beyond formats, in order of arrival: themes and icon packs (data only), keymap and
  layout presets (data only), scripts (JS), format plugins (wasm), panel-contributing mods
  (`gpui-shell`, once past M0 **[V]**).

---

## 6. Archive and document formats

| Format | Where | Crate | Reason |
|---|---|---|---|
| Folder, zip/cbz (read, write) | built-in | `zip` | universal; needed for delete/rename in archive |
| 7z/cb7 | built-in | `sevenz-rust2` | pure Rust, permissive |
| tar, gz, zstd, xz | built-in | `tar`, `flate2`, `zstd`, `liblzma` | cheap |
| rar/cbr | first-party plugin, native host | `unrar` | UnRAR licence is not OSI-free; keep it out of the core binary |
| PDF | first-party plugin | `pdfium-render` (native host) first; pure-Rust `hayro` evaluated for a wasm build **[A]** | NeeView uses Pdfium **[V]**; MuPDF is AGPL |
| EPUB (image-only) | plugin | zip + spine parser | manga EPUBs are common; a NeeView gap |
| JPEG, PNG, GIF, WebP, BMP, TIFF, QOI | built-in | `zune-jpeg`, `png`, `image`, `image-webp` | startup must not wait for wasm instantiation |
| JXL, AVIF | built-in behind features | `jxl-oxide`, `rav1d` + `avif-parse` | pure Rust |
| HEIC | plugin | `libheif-rs` (LGPL, patent exposure) | isolate licence and patents |
| SVG | built-in | `resvg` | |
| RAW, PSD, DDS, EXR | plugins | `rawler`, `psd`, `image-dds`, `exr` | long tail |
| Video/audio | native host plugin | libmpv | |
| glb/gltf | plugin (scene3d) | `gltf` | |
| Susie `.spi/.sph` | Windows-only native host | reuse the out-of-process design of `NeeView.Susie.Server/` | legacy parity |

Built-in decoders implement the same Rust trait that the wasm bindings adapt to, so "built-in vs
plugin" is a packaging choice, and any built-in can be overridden by a plugin.

---

## 7. Theming and UI (deep section)

### 7.1 Design goals

1. A theme author can restyle **every pixel of chrome** without code: colour, type, density,
   shape, shadow, motion, icons, viewer backgrounds.
2. A NeeView theme JSON and any GPUI Kit theme JSON both load unmodified.
3. Theme resolution costs nothing at paint time.
4. A bad theme can never make the app unusable (fallback chain, contrast lint, safe-mode key).

### 7.2 Facts the design rests on

- **[V]** GPUI Kit themes are JSON: a file has `name`, `author`, `url`, `themes[]`; each theme
  has `name`, `mode`, `font.size`, `font.family`, `mono_font.*`, `radius`, `radius.lg`,
  `window.radius`, `shadow`, `colors` (112 dotted keys such as `primary.background`,
  `list.active.background`, `sidebar.border`, `title_bar.background`, `window.border`) and
  `highlight` (`.theme-schema.json` in the repo, read today).
- **[V]** `ThemeRegistry::watch_dir` loads and watches a theme directory; backgrounds accept
  two-stop linear gradients; theme structs are `#[non_exhaustive]` since v0.9.0; the theme base
  font size sets the window rem size; v0.10.0 added global RTL layout and an explicit
  reduced-motion preference.
- **[V]** NeeView themes are `"Format": "NeeView.Theme/1.0.0"` with about 90 `Colors` keys such
  as `Window.Background`, `Control.Accent`, `Item.Selected.Background`, `SideBar.Background`,
  `BottomBar.Slider.Thumb`, `Thumbnail.Background`. Values are `#AARRGGBB`, a reference to
  another key, a reference with alpha (`"Control.Accent/0.15"`), or empty for inherit
  (`Libraries/Themes/DarkTheme.json`, `Styles/ThemeProfile.cs` lines 201 to 259, including
  circular-reference detection and `Window.*` fallback).

### 7.3 Token system: three tiers

| Tier | Example | Count | Who edits |
|---|---|---|---|
| Primitives | `palette.accent`, `palette.neutral.0..12`, `palette.danger` | about 30 | "I just want a different accent" users |
| Semantic (Kit) | the 112 Kit `colors` keys plus fonts, radius, shadow | 124 | theme authors; shared with all Kit apps |
| App tokens | `viewer.*`, `spread.*`, `filmstrip.*`, `slider.*`, `osd.*`, `gesture.*`, `panel.*`, `thumb.*`, `mark.*` | about 80 | theme authors targeting this app |

App tokens (illustrative, not exhaustive):

- `viewer.background` (solid, gradient, check pattern or image), `viewer.background.check.a/b`,
  `viewer.letterbox`, `viewer.grid.line`, `viewer.loupe.border`, `viewer.loupe.shadow`.
- `spread.gutter.width`, `spread.gutter.shadow`, `spread.page.shadow`, `spread.page.radius`.
- `filmstrip.background`, `filmstrip.item.active.border`, `filmstrip.item.radius`,
  `slider.track`, `slider.track.read`, `slider.thumb`, `slider.marker.bookmark`,
  `slider.marker.chapter`.
- `osd.background`, `osd.foreground`, `osd.radius`, `osd.font.size`, `gesture.trail.stroke`,
  `gesture.trail.width`, `tapzone.overlay`.
- `mark.selected`, `mark.bookmark`, `mark.playlist`, `mark.check` (NeeView has
  `SelectedMark.Foreground`, `BookmarkIcon.Foreground`, `PlaylistItemIcon.Foreground`,
  `CheckIcon.Foreground` **[V]**).
- Non-colour: `density` (`compact | comfortable | touch`), `panel.item.height.*`,
  `icon.pack`, `icon.stroke`, `motion.page.duration`, `motion.page.easing`,
  `motion.panel.duration`, `motion.osd.duration`, `cursor.hide.fade`.

Because Kit's theme structs are closed, app tokens live in our own `AppTheme` global. One
resolver produces both: it feeds the Kit subset to `Theme::apply_config` and the rest to
`AppTheme`. Both update in the same frame.

### 7.4 Theme file format

Superset of the Kit JSON (JSON5 accepted on input, so comments are allowed):

```jsonc
{
  "name": "Sumi", "author": "…", "format": "tobira.theme/1",
  "themes": [{
    "name": "Sumi Dark", "mode": "dark",
    "extends": "builtin:dark",                 // optional single inheritance
    "palette": { "accent": "oklch(0.72 0.14 250)", "ink": "#0E0F11" },
    "font.family": "Inter", "font.size": 14, "radius": 6,
    "colors": {
      "background": "$ink",
      "primary.background": "$accent",
      "list.hover.background": "$accent / 0.15",        // NeeView alpha syntax, kept
      "list.active.background": "mix($accent, $ink, 0.25)"
    },
    "app": {
      "viewer.background": { "kind": "auto", "fallback": "$ink" },
      "spread.gutter.width": 0,
      "density": "comfortable",
      "motion.page.duration": "120ms",
      "icon.pack": "builtin:lucide"
    },
    "variants": {                       // conditional overrides, resolved at load
      "fullscreen": { "app": { "osd.background": "$ink / 0.6" } },
      "high-contrast": { "colors": { "border": "#FFFFFF" } }
    }
  }]
}
```

Rules:

- Value grammar: literal colour (`#RGB`, `#RRGGBB`, `#RRGGBBAA`, NeeView `#AARRGGBB` only when
  the file declares `NeeView.Theme/1.0.0`, `oklch()`, `hsl()`), reference `$name` or a dotted
  token key, alpha `<ref> / <0..1>`, and four functions: `mix`, `lighten`, `darken`,
  `contrast(<bg>)` (picks black or white text). Mixing happens in OKLCH so ramps stay even.
- Resolution: topological sort of references; cycles are a load error naming the keys, as in
  NeeView **[V]**. Unknown keys warn and are kept (forward compatibility). Missing keys fall back
  token to semantic to primitive to built-in theme.
- A plain Kit theme (no `app`, no `palette`) is valid: app tokens derive from Kit tokens by a
  fixed table (for example `filmstrip.background` from `tab_bar.background`,
  `slider.thumb` from `slider.thumb.background`).
- Published JSON Schema (`tobira.theme.schema.json`) for editor completion, generated from the
  token enum by `xtask` so documentation cannot drift.

**Data-oriented resolution.** Tokens are a generated `enum TokenId` (u16). Loading a theme
produces dense tables: `colors: [Rgba; N]`, `lengths: [f32; M]`, `durations: [u16; K]`. Widgets
read `theme.color(TokenId::SliderThumb)`, an array index. No string hashing at paint time.
Budget: parse and resolve under 5 ms, full restyle under 50 ms, hot reload on save under 100 ms.

### 7.5 NeeView theme import

`tb-theme` reads `NeeView.Theme/1.0.0` directly. Mapping examples:

| NeeView key | Target |
|---|---|
| `Window.Background` / `Window.Foreground` | `background` / `foreground` |
| `Control.Accent`, `Control.AccentText` | `primary.background`, `primary.foreground`, `palette.accent` |
| `Control.Danger` | `danger.background` |
| `Control.Focus` | `ring` |
| `Item.MouseOver.Background`, `Item.Selected.Background`, `Item.Selected.Border` | `list.hover.background`, `list.active.background`, `list.active.border` |
| `Menu.*`, `Toast.*` | `popover.*`, `osd.*` |
| `SideBar.*`, `Panel.*` | `sidebar.*`, `panel.*` (app) |
| `MenuBar.*`, `MenuBar.Address.*` | `title_bar.*`, `bar.address.*` (app) |
| `BottomBar.*`, `BottomBar.Slider.*` | `bar.bottom.*`, `slider.*` (app) |
| `ScrollBar.*` | `scrollbar.*` |
| `Thumbnail.Background/Foreground` | `thumb.placeholder.*` |
| `Notification.*` | `osd.*` |
| `SelectedMark.Foreground` ... | `mark.*` |

Reference and `/alpha` expressions are preserved, not flattened, so an imported theme stays
editable. `tobira theme import <file>` writes the converted file next to a report of unmapped
keys. NeeView's `ThemeConfig.PanelColor` and `MenuColor` (separate light/dark choice for panels
and menus **[V]**) become a `chrome.contrast` setting that swaps the bars to the paired theme.

### 7.6 Beyond colour

- **Light/dark pairs.** A theme file may hold both modes; "follow system" switches between them.
  Optional "follow system accent" overrides `palette.accent` only.
- **Content-adaptive background.** `viewer.background.kind = "auto"` samples the page's edge
  colour (NeeView's `BackgroundType.Auto`) and eases to it over `motion.page.duration`, clamped
  to a luminance range so chrome contrast holds.
- **Density.** Three presets scale row heights, paddings and hit targets; `touch` guarantees
  44 px targets. Independent of font size.
- **Typography.** UI font, monospace font, panel font size, folder-tree font size (the separate
  knobs in `Config/FontsConfig.cs` and `PanelsConfig.cs` **[V]**), plus per-script fallback
  chains so CJK filenames never render as boxes.
- **Icons.** An icon pack is a folder of SVGs named by icon id; missing icons fall back to the
  bundled Lucide set **[V]**. Icons are tinted by token, so packs need one colour.
- **Motion.** All durations and easings are tokens. The OS reduced-motion preference (exposed by
  Kit 0.10 **[V]**) forces page and panel transitions to 0 ms and replaces slides with a 60 ms
  opacity change. A user override exists in both directions.
- **Look packs.** A directory or `.tobira-look` zip with `theme.json`, `icons/`, `fonts/`,
  optional `layout.toml` and `keymap.toml`. Installing a pack never changes keymap or layout
  without an explicit checkbox.

### 7.7 Theme tooling

- **Inspector** (`dev.inspectTheme`): hover any element to list the tokens it reads, their
  resolved values and the file line that set them; click to edit live.
- **Contrast lint**: every text/background token pair is checked at load (WCAG 2.2 AA 4.5:1 for
  text, 3:1 for UI glyphs and focus ring). Failures are warnings in the theme picker, errors in
  `tobira theme lint` for CI of community themes.
- **Safe mode**: `Ctrl+Alt+Shift+T` (and `--safe-theme`) reverts to the built-in theme for the
  session.
- **Golden screenshots**: each built-in theme renders a fixed gallery of views in CI.

### 7.8 Layout and panel customisation

Three layers, each a plain data structure in `tb-layout`:

1. **Bars** (top and bottom edges, optionally left/right): menu bar, address/breadcrumb bar,
   toolbar, page slider, film strip, status bar. A bar is an ordered list of items
   (`command button`, `toggle`, `slider`, `spacer`, `text template`, `breadcrumb`). Users enter
   "customise" mode to drag items between bars; the page-title and window-title templates reuse
   NeeView's `$Name`-style format keys (`StringTemplate/`) **[V]**.
2. **Docks**: GPUI Kit `DockArea` with centre, left, right and bottom regions, tab groups and
   nested splits; state serialises through `dump`/`load` with a schema version and a panel
   registry **[V]**. All eight NeeView panels plus new ones (plugin manager, script console)
   register as dock panels. A NeeView-style icon side bar (`PanelsConfig.IsSideBarEnabled`) is a
   bar bound to the dock's tab set.
3. **Reveal layer** (ours): Kit's dock has collapse but no documented auto-hide **[V, absence
   in docs]**. Each bar and dock edge has a mode: `pinned` (pushes content), `overlay` (floats
   over the viewport with `PanelsConfig.Opacity`), or `auto-hide` (appears on edge hover, focus
   or command). Auto-hide parameters port directly from `Config/AutoHideConfig.cs`: show delay,
   hide delay, hit-test margins, focus lock mode, and the conflict modes (`Allow`, `AllowPixel`,
   `Deny`) for when the pointer rests on a window edge.

**Floating panels and floating main view.** NeeView can detach panels into windows and float the
main view. Kit documents multi-window but not detaching dock tabs into OS windows **[A]**. Plan:
a detached panel is a second GPUI window hosting a one-panel `DockArea`; drag-out and drag-back
are ours to build. Spike S4.

**Workspaces.** A workspace is a named `(bars, dock state, reveal modes)` triple. Layout is
stored **per window state**: windowed, maximised, fullscreen each remember their own, which
generalises NeeView's `IsHidePanelInFullscreen` and friends. Shipped presets:

| Preset | Description |
|---|---|
| NeeView Classic | menu bar, address bar, left side bar with bookshelf, bottom slider: the upstream default |
| Reader | no chrome; everything auto-hide; resume strip on empty state |
| Browser | bookshelf left as thumbnail grid, page list right, film strip bottom |
| Organiser | bookshelf, file info and destination folders visible; file-operation toolbar |

`workspace.next`, `workspace.set <name>` are commands, so a key can flip between Reader and
Browser. Layout files are TOML under `layouts/`; a corrupt layout falls back to the preset and
keeps the broken file as `.bak`.

**List presentation.** NeeView's four item styles (normal, content, banner, thumbnail) remain
per panel, with sizes from theme density. All lists are virtualised (Kit virtual list **[V]**),
with a budget of 100k rows scrolling at display refresh.

### 7.9 Commands

```rust
pub struct CommandSpec {
    id: CommandId,              // "page.next"
    legacy: &'static [&'static str], // ["NextPage"]: NeeView name(s), for import and scripts
    title: MsgId, group: Group,
    params: &'static ParamSchema,    // typed, with defaults, ranges, enum choices
    pair: Option<CommandId>,         // NeeView PairPartner: shares parameters
    flags: Flags,                    // REPEATABLE, SHOWS_OSD, DIRECTION_AWARE, TOGGLE...
}
```

- Stable dotted ids; every NeeView command name is an alias (`legacy`), generated from the 227
  files in `Command/Commands/` and checked by a test that fails if an upstream name is unmapped.
- State queries (`enabled`, `checked`) are pure functions of app state, so menus, toolbar toggles
  and the palette all show the same truth (NeeView has per-command binding sources for this).
- Parameters have schemas, so the settings UI, the palette prompt, the keymap file and the
  script API are generated from one definition. A binding may carry parameters:
  `{ key = "ctrl-right", command = "page.move", args = { pages = 10 } }`.
- **Logical vs physical direction.** `page.next` follows reading order; `page.left` follows the
  screen. NeeView handles this with `IsLeftRightKeyEnabled` and per-command reversal; we make
  both families explicit and bind arrows to the physical family by default, so RTL manga and LTR
  comics both feel correct without rebinding.
- The per-command "show message" flag (`IsShowMessage` **[V]**) becomes an OSD policy:
  `always | when-chrome-hidden | never`, defaulting to the middle value, which removes most
  redundant toasts while keeping feedback in fullscreen.

### 7.10 Bindings: one trigger grammar

All input kinds resolve through one table. A binding is `(context, trigger) -> command + args`.

| Trigger kind | Syntax | NeeView origin |
|---|---|---|
| Key chord | `ctrl-shift-o` | `ShortcutKey` |
| Key sequence | `g g`, `ctrl-k ctrl-t` | new |
| Mouse button | `mouse:middle`, `ctrl-mouse:left`, `mouse:left×2`, `mouse:x1` | `MouseExAction` |
| Chorded mouse buttons | `mouse:right+left` | `ModifierMouseButtons` |
| Wheel | `wheel:up`, `ctrl-wheel:down`, `wheel:left` | `MouseWheelAction`, `MouseHorizontalWheelAction` |
| Mouse gesture | `gesture:UL`, `gesture:RDLU`, `gesture:C` | `MouseSequence` (same letters) |
| Drag action | `drag:left -> view.pan`, `drag:ctrl-left -> view.rotate` | `DragActions/` (17) |
| Long press | `hold:left -> loupe | autoscroll | repeat` | `LongButtonDownMode` |
| Tap zone | `tap:zone.next`, `tap:L1` | `TouchArea` (L1, L2, R1, R2, Center) |
| Touch gesture | `swipe:left`, `pinch`, `rotate`, `hold`, `tap×2`, `swipe2:up` | `TouchConfig` |
| Trackpad | `magnify`, `smart-zoom`, `swipe3:left` | new |
| Gamepad / remote | `pad:a`, `pad:dpad-right` | new (plugin-provided device) |

- **Contexts** scope bindings: `viewer`, `viewer.loupe`, `viewer.media`, `panel.bookshelf`,
  `panel.pagelist`, `text-input`, `slideshow`, `palette`. Key triggers use GPUI's key-context
  dispatch path **[V]**; pointer and touch triggers go through our resolver with the same
  context stack, so `when` semantics are identical.
- **Layers**: built-in defaults, then a preset (`neeview`, `modern`, `vim`, `mpv`), then the
  user's `keymap.toml`. Unbinding is explicit (`command = "none"`).
- **Conflict handling**: the editor shows conflicts within the same context at edit time and
  offers "replace" or "add as alternative", like NeeView's `ResolveConflictDialog` **[V]**.
- **Tap zones** generalise NeeView's five fixed areas into an editable grid (default 3 by 3,
  mirrored automatically for RTL books unless pinned). The zone editor draws zones over the
  current page; `tapzone.peek` flashes them for 1 s. The `neeview` preset reproduces L1/L2/R1/R2/
  Center exactly.
- **Recogniser design.** `tb-input` turns raw events into a normalised stream, then runs small
  explicit state machines (click vs drag threshold from `MouseConfig.MinimumDragDistance`,
  gesture segment threshold from `GestureMinimumDistance`, long-press timer, pinch/rotate
  thresholds from `TouchConfig.MinimumManipulationRadius/Distance` **[V]**). They are pure
  functions over event slices, replayable from recorded traces in tests. Resolver lookup is a
  sorted array keyed by `(context, trigger hash)`; budget under 5 microseconds.

**Platform reality for touch.** GPUI has pinch events on macOS, Wayland
(`zwp_pointer_gestures_v1`), X11 (XI 2.4) and Windows **[V]**. I found no general multi-touch
event API in upstream GPUI **[A, absence]**. Until one exists: trackpad gestures work everywhere;
touchscreens work as single-pointer (tap zones, swipe via drag); true multi-finger touchscreen
gestures need an upstream contribution or a platform shim. T2 parity item with a named risk.

### 7.11 Discoverability (the main "better than the original" lever)

- **Command palette** (`ctrl-shift-p`, also `:`): fuzzy over localised titles, ids and NeeView
  legacy names; shows current bindings and checked state; prompts for parameters from the
  schema; recent commands first. Opens in under 30 ms.
- **Unified quick-open** (`ctrl-p`): books from history, bookmarks, playlists, quick access and
  pages of the current book, with thumbnails.
- **Gesture HUD**: while a mouse gesture is drawn, show the trail, the letters so far and the
  command it would run now (NeeView shows the gesture string; we add the live match and the
  possible continuations).
- **Which-key** overlay after the first chord of a sequence (300 ms delay).
- **Binding inspector** (`help.whatDoesThisDo`): press any key, click, gesture or tap; it reports
  the trigger string, context stack, the winning binding and the file that defined it.
- **Printable cheat sheet** generated from the live keymap (NeeView has `HelpCommandList`).
- **Settings**: one searchable page tree. Every setting has an id equal to its config path;
  "modified only" filter; per-item reset; a "copy as TOML" action; live preview for visual
  settings. Search by NeeView's original setting name also matches, in any UI language.

### 7.12 Reading-flow ergonomics

- **Instant turn.** Preload by direction and velocity (3.3). On a cache miss show the thumbnail
  or lowest pyramid level within one frame and refine in place; no spinner under 150 ms.
- **Position is sacred.** Page, transform and scroll position persist per book on every turn
  (debounced 500 ms), so a crash loses nothing. The empty state is a "continue reading" strip.
- **Smart scroll.** Port N-type scroll: one key walks the zoomed page in reading order
  (top-right to bottom-left for RTL), then turns the page. Add an optional 10% overlap line cue
  that fades in 150 ms so the eye re-anchors.
- **Spread correctness.** Auto-detect wide pages and covers; `spread.shift` (one key) offsets
  pairing by one page when a book's pairing is off, and the offset is remembered per book.
- **Continuous mode.** Panorama as a virtualised strip with fit-to-width, vertical for webtoons
  or horizontal for scrolls; tiles keep memory flat regardless of strip length.
- **Scrubber.** The page slider shows a thumbnail tooltip, bookmark and chapter markers, and
  mirrors for RTL (NeeView's slider direction setting kept).
- **Edges.** At the last page, a restrained boundary cue (or the configured `PageEndAction`:
  next book, loop, dialog), not a modal.
- **Quiet chrome.** Cursor auto-hide (`MouseConfig.IsCursorHideEnabled` **[V]**), OSD policy
  (7.9), and no focus theft: opening a panel by hover never moves keyboard focus out of the
  viewer.
- **Pixel honesty.** A 100% zoom snaps to device pixels on HiDPI; dot-keep and nearest-neighbour
  toggles stay.

### 7.13 Accessibility

- **Screen readers.** Kit wires AccessKit roles, names, states and actions into its controls
  **[V]**. We add: the viewport as an `image` node named "page N of M, filename" with
  description from metadata or a text-layer plugin; page changes announced through a polite live
  region **[A: live-region support in Kit's AccessKit layer]**; every icon-only control named;
  lists expose position in set.
- **Keyboard.** Every panel operable without a pointer; `F6` cycles regions; visible focus ring
  from the `ring` token with a lint minimum of 3:1; no keyboard traps in auto-hide chrome (focus
  inside a revealed bar pins it, matching `AutoHideFocusLockMode`).
- **Vision.** High-contrast built-in theme (NeeView ships one **[V]**); OS forced-colour mode
  maps to it; UI scale independent of image zoom (rem from theme font size **[V]**); status is
  never colour-only (marks carry shape).
- **Motor.** `touch` density; drag alternatives for every drag action as commands; adjustable
  long-press and double-click timings; sticky drag option.
- **Vestibular and photosensitive.** Reduced motion (7.6); no flash transitions; animated images
  can default to paused with a play affordance.
- **Verification.** Kit's headless UI tests assert accessibility trees **[V]**; CI checks that
  every interactive element in each panel has a name and role. Manual passes with Orca, NVDA and
  VoiceOver are release criteria from beta onward.

### 7.14 Internationalisation

- Fluent (`fluent-bundle`) with `.ftl` files per locale; message ids are stable and typed
  (generated enum), so missing keys fail CI for `en` and warn for others.
- **Bootstrap**: `xtask restext2ftl` converts `Languages/*.restext` (en, es, it-IT, ja, ko,
  pt-BR, ru, zh-Hans, zh-Hant; about 2,700 keys in `en` **[V]**) keeping the key names as
  comments. Strings for removed features are dropped; new strings start in English.
- Layout mirrors for RTL UI languages (Kit 0.10 **[V]**), independent of book reading direction.
- Locale-aware natural sort (`icu_collator`, numeric ordering) precomputed into `sort_key`.
- IME: required for search boxes, rename, and tag entry. Zed ships IME on all three platforms;
  treat Wayland `text-input-v3` behaviour under Kit as **[A]** and test with fcitx5 and ibus in
  spike S5.
- Dates, sizes and numbers formatted per locale (`icu` crates). Translation hosted on Weblate.

### 7.15 Scripting

- Engine: QuickJS via `rquickjs`; scripts run on a dedicated thread, calling the app through the
  command queue, with a watchdog and `script.cancel` (NeeView's `CancelScript`).
- Compatibility: `.nvjs` files load as-is. The `nv` object exposes `nv.Command.<LegacyName>
  .Execute()`, `nv.Config.<path>`, `nv.Book`, `nv.Bookshelf`, `nv.ShowMessage` and the documented
  accessors (`Script/*Accessor.cs`). Event scripts `OnStartup`, `OnBookLoaded`, `OnPageChanged`,
  `OnPageEnd`, `OnWindowStateChanged` fire identically **[V]**. A conformance suite runs the 22
  files in `SampleScripts/`.
- Scripts in the script folder become commands (`script.<name>`) with doc-comment metadata for
  title and default bindings, as upstream does.
- Windows-only calls (`OpenMsPaint.nvjs` style process launches) go through a permissioned
  `nv.System.Run`; first use prompts.
- New: `tobira.d.ts` typings generated from command and config schemas; a console panel with
  completion.

---

## 8. Settings, persistence and migration

- **Files** (XDG on Linux, `Application Support` on macOS, `%APPDATA%` on Windows; `--portable`
  keeps everything beside the binary, matching NeeView's zip distribution):
  `settings.toml`, `keymap.toml`, `layouts/*.toml`, `themes/`, `scripts/`, `plugins/`,
  `state.sqlite` (history, bookmarks, page marks, folder configs, quick access, playlists index),
  `cache/thumbs.sqlite`.
- **Sparse settings**: only non-default values are written (NeeView does the same via
  `Config/DiffJsonConverter.cs` **[V]**), so defaults can improve between versions.
- **Schema**: one Rust definition generates serde types, the settings UI, docs, the JSON Schema
  for editor completion and the `nv.Config` map. Config paths mirror NeeView's (`View.StretchMode`
  ...) where a concept is unchanged.
- **Versioning**: `format = N` plus ordered migration functions; a failed load keeps the file,
  starts with defaults and shows what failed (compare `SaveData/UserSettingLoadFailedDialog.cs`).
- **Atomic writes**: write temp, fsync, rename; one rolling backup.
- **Import from NeeView** (`tobira import neeview <dir>` and a first-run wizard):

| NeeView file | Imported as |
|---|---|
| `UserSetting.json` | settings, command bindings (keys, mouse gestures, touch), context menu, layout approximation, effect profiles |
| `History.json`, `Bookmark.json`, `Pagemark.json` | `state.sqlite` |
| `Foldres.json`, `QuicAccess.json` (upstream spellings **[V]**) | folder configs, quick access |
| `*.nvpls` playlists | kept in place and indexed; we read and write the same format |
| custom theme folder | converted themes (7.5) |
| script folder | used as-is |

  Windows paths are kept verbatim; on other platforms the wizard offers prefix remapping
  (`D:\Manga` to `/mnt/manga`). The import report lists every setting that had no equivalent.
- **Export**: a single zip backup, like `ExportBackup`/`ImportBackup`.

---

## 9. Cross-platform concerns

- **Packaging**: `cargo-dist` for tarballs, `.msi`/portable zip, `.dmg` (universal, notarised);
  Flatpak (primary Linux channel), AppImage, AUR and Nix recipes in-tree; winget and Homebrew
  cask manifests. Target download under 40 MiB without media plugin.
- **File associations**: `.desktop` with MIME types and a shipped MIME XML for `cbz/cbr/cb7`;
  `Info.plist` document types; Windows per-user registry registration from the settings page
  (parity with `System/FileAssociation*.cs`), never silently.
- **Thumbnails**: own SQLite cache keyed by `(path hash, mtime, size)`; on Linux also read and
  write the freedesktop thumbnail spec so file managers share work; ship a thumbnailer entry for
  comic archives.
- **Shell integration**: trash via `trash` crate; "show in file manager" via portal or
  `org.freedesktop.FileManager1`, `open -R`, `explorer /select`; file dialogs via XDG portals
  (`ashpd`) so Flatpak works; drag-and-drop in and out.
- **Wayland**: no global window positioning, so window placement restore is size-only; no
  always-on-top (`ToggleTopmost`) without compositor support, shown as unavailable rather than
  failing; client-side decorations through Kit's window border and title bar **[V]**; fractional
  scaling; `xdg-activation` for single-instance focus; pinch via pointer-gestures **[V]**;
  tray via StatusNotifierItem where present.
- **X11**: same binary; XInput 2.4 for gestures **[V]**.
- **HiDPI**: all layout in logical px; tile selection in device px; per-monitor scale change
  re-selects pyramid levels; mixed-DPI multi-window tested.
- **Single instance**: local socket / named pipe carrying the CLI (parity with
  `System/AppRemoteCommandServer.cs` and the `-n` new-window option in `App.Option.cs` **[V]**).
- **Printing**: system dialog on Windows and macOS; on Linux, portal print or "export to PDF".

---

## 10. Open-source practice

- **Licence**: `MIT OR Apache-2.0`. `NOTICE` credits NeeView (MIT, neelabo) for names, behaviour,
  translations and converted themes. `cargo-deny` enforces an allow-list; LGPL, patent-encumbered
  and non-free code (libheif, UnRAR, FFmpeg) lives only in optional plugins. No use of NeeView's
  name or icon; describe as "inspired by and compatible with NeeView", and tell the upstream
  author before the first public release.
- **Governance**: maintainers file, DCO sign-off (no CLA), RFC folder for changes to WIT
  interfaces, theme tokens, command ids and config schema (these four are the public API).
  Semver applies to them from 1.0.
- **Contribution flow**: `good first issue` pool seeded with format plugins, themes and
  translations, which need no core knowledge. `CONTRIBUTING.md`, code of conduct, issue forms.
- **CI**: Linux (X11 and headless Wayland), macOS arm64, Windows x64; `fmt`, `clippy -D warnings`,
  tests, `cargo-deny`, MSRV pinned to what Kit requires; nightly job builds against Kit `main`
  and the `gpui-fast` feature to see breakage early.
- **Testing**:
  - Unit and property tests for layout math, trigger parsing, theme resolution, natural sort.
  - Golden images: decoder outputs against reference PNGs (exact for lossless, PSNR above 50 dB
    for lossy); UI goldens per theme through Kit's headless windows **[V]** with a 0.1% pixel
    tolerance.
  - Input replay: recorded event traces assert recognised triggers.
  - Fuzzing: `cargo-fuzz` on every built-in decoder, archive reader, theme/keymap/settings
    parser and the wasm host boundary; corpus in a separate repo; OSS-Fuzz application at beta.
  - Script conformance against `SampleScripts/`.
- **Performance budgets** (CI benchmarks with `criterion` and a scripted app harness; regressions
  over 10% fail):

| Metric | Budget (reference: 4-core 2020 laptop, iGPU, NVMe) |
|---|---|
| Cold start to first page | 250 ms; warm 120 ms |
| Page turn, cached | 1 frame (16.7 ms at 60 Hz, 8.3 ms at 120 Hz) |
| Page turn, uncached 4K JPEG | preview in 1 frame, full in 60 ms |
| Open 2,000-entry zip to first page | 80 ms |
| Pan/zoom | display refresh, p99 frame time under 1.5 frames |
| Thumbnail throughput | 150 per second (JPEG 2K sources) |
| Bookshelf scroll, 100k items | display refresh |
| Theme switch | 50 ms; palette open 30 ms; settings search keystroke 8 ms |
| Idle | 0% CPU, no timers |
| RSS with a 300-page book open | under 600 MiB at default budgets |

---

## 11. Phased roadmap

**Phase 0: spikes (4 to 6 weeks).** Throwaway code; each ends with a written result.

| Spike | Question | Exit |
|---|---|---|
| S1 | Tiled 30k by 20k image through GPUI sprites: frame time, atlas limits, upload and eviction cost, sprite rotation | numbers on all three OS; pipeline in section 4 confirmed or revised |
| S2 | Video frames: BGRA upload at 1080p60 and 4K30; `paint_surface` on macOS; child-surface fallback | chosen path per platform |
| S3 | wasm decoder (JPEG, JXL) vs native: throughput and instantiation latency | plugin overhead under 2x, cold instantiate under 20 ms with cached compilation |
| S4 | Dock: detach panel to OS window, overlay/auto-hide over the viewport, per-window-state layouts | prototype or documented workaround |
| S5 | IME on Wayland/X11/Windows/macOS; AccessKit tree with Orca, NVDA, VoiceOver; touch events | support matrix |
| S6 | Offscreen wgpu effect plus readback at 1440p | under 4 ms |

**Phase 1: MVP reader (T0).** Folders and zip, built-in decoders, single/two-page, stretch modes,
pan/zoom/rotate, preload, page list and bookshelf panels, slider, film strip, history, command
registry with keys/mouse/wheel, palette, theme files with hot reload and two built-in themes,
settings file, English. *Exit*: budgets for start, page turn and pan met on three OS; daily
usable for reading; 50 most-used commands.

**Phase 2: library and customisation (T1).** 7z/rar/PDF, animated images, SVG, all panels,
docking and auto-hide, workspaces, mouse gestures, drag actions, long-press, tap zones, binding
editor and inspector, context-menu editor, NeeView import (settings, history, bookmarks, themes),
remaining languages, file operations, slideshow. *Exit*: a NeeView user can import and continue;
180 commands; accessibility checks in CI.

**Phase 3: plugins and scripting.** WIT 1.0, wasm host, plugin manager, first-party plugins
moved out of core where planned, QuickJS with `nv` compat, script console. *Exit*: a third party
ships a format plugin without touching the repo; `SampleScripts/` pass.

**Phase 4: effects, media, 3D (T2).** Effect pipeline and profiles, video/audio via native host,
glb presenter, export and print, touch gestures, floating main view. *Exit*: T2 rows of the
matrix complete.

**Phase 5: parity tail and 1.0 (T3).** Susie bridge, file-id tracking, tray, remaining commands,
docs site, stable API promise for themes, commands, config and WIT. *Exit*: parity matrix
audited against upstream command list; no open T0 to T2 gaps; beta feedback addressed.

---

## 12. Ranked risks and open questions

| # | Risk | Likelihood | Impact | Mitigation |
|---|---|---|---|---|
| 1 | GPUI cannot composite external GPU content; video and free rotation depend on CPU round trips | high (verified limit) | high for media, medium for stills | S1, S2, S6 first; presenters isolated in `tb-ui`; pursue upstream primitive |
| 2 | GPUI Kit churn: weekly breaking releases, pre-1.0, `gpui-pre` snapshots | high | medium | exact pin, Kit confined to two crates, nightly canary build, upgrade budget each milestone |
| 3 | Touchscreen multi-touch absent upstream | medium | medium (T2 feature) | trackpad gestures cover most users; upstream contribution; platform shim last |
| 4 | Detachable panels / floating windows not provided by Kit dock | medium | medium | S4; own window host; worst case ship without drag-out, with "open in window" command |
| 5 | Parity scope: about 220 commands and 80 config classes | certain | schedule | tiering, generated alias test, command count per phase as exit criteria |
| 6 | wasm decoder performance or missing SIMD paths | medium | medium | common formats built-in; native host escape hatch |
| 7 | Codec licensing (HEVC, UnRAR, FFmpeg) | medium | legal/distribution | plugins only, separate repos, clear notices |
| 8 | Wayland limits (topmost, placement, tray) break parity expectations | certain | low | show as unavailable with reason; document |
| 9 | Colour management limited to sRGB output | medium | low to medium | CPU transform to display profile now; revisit when GPUI exposes surface formats |
| 10 | Theme superset drifts from Kit schema | medium | low | our parser owns the superset; Kit only ever receives its documented subset |

Open questions for the user or the judge:

1. Is Windows 32-bit Susie support required for 1.0, or acceptable as a community plugin?
2. Should the default first-run preset be "NeeView Classic" (familiar) or "Reader" (new)? I
   recommend Classic after an import, Reader on a fresh install.
3. Is a dependency on a GPUI fork ever acceptable if upstream refuses an external-texture
   primitive? I recommend no for the default build, yes as an opt-in feature.
4. Mobile targets (Kit lists iOS/Android behaviours in release notes **[V]**) are out of scope
   here; confirm.

---

## 13. Name suggestions

1. **Tobira** (扉): the title page of a book, also "door". Short, relevant, pronounceable.
2. **Mekuri** (めくり): the act of turning a page.
3. **Quire**: a gathering of folded sheets in bookbinding.

Check crates.io, GitHub and trademark availability before committing.

---

## Sources

- NeeView source, `ref/NeeView` at 686a433 (paths cited inline).
- GPUI Kit repository and README: https://github.com/longbridge/gpui-kit
- GPUI Kit releases (v0.7.3 to v0.10.0): https://github.com/longbridge/gpui-kit/releases
- GPUI Kit theme and dock docs: https://gpui-kit.com/component/theme , https://gpui-kit.com/component/dock
- Theme schema: https://raw.githubusercontent.com/longbridge/gpui-kit/main/.theme-schema.json
- `gpui-shell` README: https://github.com/longbridge/gpui-kit/tree/main/crates/shell
- Custom rendering limits: https://github.com/longbridge/gpui-kit/discussions/2594 ,
  https://github.com/zed-industries/zed/discussions/64849 , https://github.com/zed-industries/zed/pull/66114
- Pinch events: Zed commits "gpui: Implement pinch event support for X11 and Windows (#51354)" and
  "image_viewer: Add pinch event support (#47351)".
