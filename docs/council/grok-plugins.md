# Quire: a cross-platform NeeView port, planned around the plugin ABI

Working name **Quire**. Behavioral reference is NeeView 46.3 (commit `686a433`, MIT, Ito Mitsuhiro 2016–2026) at `ref/NeeView`. This plan is a clean-room design. It does not copy NeeView source. Short type and WIT sketches below are illustrative, not implementation.

Facts checked against the tree or the web on 2026-11-18 are marked **verified**. Anything the plan depends on but this pass did not confirm in the pinned crate is marked **assumption**. A phase-0 spike exists to retire each assumption before the crate that depends on it is built.

## 1. Executive summary and key decisions

Quire is a Rust comic and image viewer with NeeView’s feature set: folders and nested archives as books, single and wide pages, right-to-left reading, bookmarks, history, playlists, slideshows, scripts, and a themeable GPUI shell on Linux (Wayland and X11), macOS, and Windows. File formats are plugins. The formats people actually open (JPEG, PNG, GIF, WebP, ZIP, 7z, PDF) ship as built-ins that implement the same interface, so a missing plugin never blocks the common path. The long tail (HEIC, AVIF, JXL, exotic archives, third-party codecs) is a WebAssembly component. Video and 3D, which need a clock and a GPU surface, are a third executor of that same interface, running out of process.

The application is `gpui-kit` 0.10.0, which re-exports GPUI, `gpui-base`, and `gpui-component`. **Verified:** crates.io published 0.10.0 on 2026-11-16, Apache-2.0. **Verified:** the kit’s workspace pins `gpui-pre` and `gpui-pre-platform` at `=0.3.12` (snapshot of Zed), with platform features `font-kit`, `x11`, `wayland`, and `runtime_shaders`. `runtime_shaders` is the 2024 Zed feature that compiles GPUI’s own Metal shaders at runtime so a Mac build does not need Xcode.app (Zed PR 7148). It is not an application shader API. A newer `gpui-pre` 0.3.13 exists; the kit has not moved to it. Quire pins the kit with `=` and does not float.

### Decisions

**One WIT world, three executors.** `quire:format@1` is the contract. Built-in Rust, a wasmtime component, and an out-of-process surface host all implement one Rust trait. The book core does not branch on language. Rejected: a `cdylib` C ABI. Rust has no stable ABI, a bad plugin kills the process, and a three-OS dylib sandbox is its own project. Rejected: Susie SPI as the portable ABI. Susie is a Win32 DLL tagged `00IN` or `00AM` (`NeeView.Susie/.../SusiePluginType.cs`), probed with 2 KB, configured through an HWND (`IRemoteSusiePlugin.ShowConfigurationDlg`). NeeView already jails it in `NeeView.Susie.Server` over `nv{pid}.rpc` because those DLLs crash. That argues for isolation, not for keeping the ABI. Susie returns in phase 2 as a Windows adapter that speaks `quire:format`.

**Hardware decode is a host capability.** VAAPI, VideoToolbox, and D3D11VA stay in a decoder the app ships. A plugin asks for a frame at a PTS. It never receives a device node. Rejected: ffmpeg linked into each video plugin.

**Animation is not video.** GIF, APNG, and animated WebP return delays, disposal, and blend. The host clocks them and draws with `paint_image(..., frame_index, ...)`. **Verified** in current Zed `window.rs`: `paint_image` takes a `frame_index`. NeeView already treats these as image flags (`ImageStandardConfig.IsAnimatedGifEnabled` and the PNG/WebP twins), not as the media player. Video and glTF get a surface and a clock. They do not get a window.

**Hot codecs are built-ins.** JPEG behind WASM spends the page-turn budget on a crossing the user cannot see. WASM is the long tail.

**Scripts are not format plugins.** NeeView scripts are Jint, off by default, one `.nvjs` per command, plus `OnStartup`, `OnBookLoaded`, `OnPageChanged`, `OnPageEnd`, `OnWindowStateChanged` (`docs/en-us/script-manual.html`, `Script/ScriptEventer.cs`). Quire runs that in QuickJS (`rquickjs`). Rejected: `gpui-shell` as the script host. **Verified:** the kit README describes it as a JS runtime for panels and UI. NeeView scripts mutate book and config state. Rejected: WASM as the script language. Users already have `.nvjs`.

**Clean-room, Apache-2.0 OR MIT.** A translation of NeeView would be legal (MIT) and would also drag WPF object graphs into a data-oriented core. `NOTICE` credits NeeView as the behavioral reference. Copied algorithms, if any, keep NeeView’s MIT header on that file. RAR stays a plugin: UnRAR is not permissive, and 7-Zip’s RAR decoder is LGPL.

**Stills on the atlas; surfaces measured first.** **Verified** (Zed discussion 54236, April 2026): the image path is CPU bytes, BGRA, and a new `RenderImage` id uploads again. Re-check that in `gpui-pre` 0.3.12 before depending on the channel order. Zero-copy external textures are proposed (PR 60573, discussion 60572) and an `ExternalGpu` composition tree is an open PR by the kit’s maintainer (PR 62379). Neither was confirmed in 0.3.12. Until the spike says yes, video caps at 1920×1080. Quire does not fork GPUI on day one. The kit’s own comment on `#3156` is why the pin is `=`, not a caret.

## 2. Feature inventory and parity matrix

Priorities: **P0** MVP exit, **P1** parity before calling the port done, **P2** after parity, **Drop** not carried over. Paths are under `ref/NeeView/`.

### Reading model

| Behavior | Where it lives | Tier |
| --- | --- | --- |
| Folder as a book, zip/7z/rar/lzh/cbz/cbr/cb7 as a book | `NeeView/Archiver/ArchiveType.cs`, `ArchiveManager.CreateOrderList` | P0 for folder+zip; P1 for 7z; rar as plugin (P1) |
| Nested archives, except PDF and media | `ArchiveType.IsRecursiveSupported` | P1 |
| Playlist as a book | `ArchiveType.PlaylistArchive` | P1 |
| Single page / wide page | `NeeView/Book/PageMode.cs` (`SinglePage`, `WidePage`) | P0 |
| Wide-page ratio, dummy first/last page, divide-page rate, panorama, content gap, frame gap | `NeeView/Config/BookConfig.cs` | P1 (gap and wide ratio are P0; dummy pages and panorama P1) |
| Read order LTR/RTL | `NeeView/Book/PageReadOrder.cs` | P0 |
| Frame orientation horizontal/vertical (webtoon) | `NeeView/Book/PageFrameOrientation.cs` | P1 |
| Sort: name, type, time, size, archive entry, random, each with a descending twin | `NeeView/Book/PageSortMode.cs` | P0 name+entry; P1 the rest |
| Stretch: None, Uniform, UniformToFill, UniformToSize, UniformToVertical, UniformToHorizontal; allow scale up/down | `NeeView/Book/PageStretchMode.cs`, `Config/ViewConfig.cs` | P0 Uniform and None; P1 the rest |
| Two-page alignment when heights differ | `NeeView/Book/WidePageStretch.cs` (None, UniformHeight, UniformWidth) | P1 |
| Rotate, flip, keep scale/angle/flip across pages and across books | `ViewConfig` (`IsKeepScale`, `IsKeepAngle`, `IsKeepFlip`, and the `Books` twins) | P0 rotate; P1 keep-flags |
| Auto-rotate from EXIF, forced left/right | `ContentCanvas/AutoRotateType.cs`, `ViewConfig.AutoRotatePolicy` | P1 |
| Page-end: none, next book, loop, seamless loop, dialog | `BookHub/PageEndAction.cs` | P1 |
| Per-book remember vs continue vs restore | `BookSetting/BookSettingSelectMode.cs` | P1 |
| Exclude regex (default `^__MACOSX$`, `^\.DS_Store$`), folder.jpg as the book thumbnail, depth 2 | `BookConfig` | P0 exclude; P1 folder.jpg |
| Preload 5, cache 200 MB, 4 workers, max decode 4096², solid pre-extract 1000 MB | `Config/PerformanceConfig.cs` | P0, with the budgets in §3 |

### Views and panels

Side panels are left or right (`SidePanels/IPanel.cs` `PanelPlace`). The tree under `NeeView/SidePanels/` is the inventory:

| Surface | Tier |
| --- | --- |
| Main view: pan, zoom, drag-rotate, fullscreen, topmost | P0 (topmost P1) |
| Bookshelf: folder list, folder tree, quick access | P0 list; P1 tree and quick access |
| Page list and film strip | P1 |
| Bookmarks, history | P0 bookmarks and a simple history; P1 history search and unlinked cleanup |
| File information (EXIF, GPS) | P1 |
| Playlist panel | P1 |
| Navigator (bird’s-eye thumbnail) | P1 |
| Image effect panel and effect profiles | P1 |
| Address bar, breadcrumb | P0 address; P1 breadcrumb |
| Menu bar, hide-chrome, slider | P0 |
| Floating main view, separate layout window | P2 (`SidePanels/CustomLayoutPanelWindow.xaml`) |
| Page mark (`Pagemark.json`) | Drop as a separate feature; bookmarks cover it. The importer still reads the file if present |

Commands are one class per file under `NeeView/Command/Commands/` (about two hundred). **P0:** open, reload, close, next/prev page, first/last, next/prev book, zoom, rotate, stretch uniform/none, fullscreen, bookmark, quit, settings. **P1:** the rest of that table (slideshow, loupe, media, playlist, sort, panels, export, copy, external app, destination folders, print, history, random book, page jump). **P2:** touch-emulate, focus-next-app, and the help-HTML commands. Help content is in-app markdown. Mouse gestures (min 30 px, drag 5 px, long-press loupe, cursor hide 2 s, `MouseConfig.cs`) and `NeeView/TouchInput/` are P1, including hover-scroll and inertial scroll.

### Images, media, effects

| Behavior | Source | Tier |
| --- | --- | --- |
| bmp, jpg, gif, tiff, png, webp, ico, and “WIC images” | README; decoders in `NeeView/Bitmap/` (`DefaultBitmapDecoder` is WIC/BitmapImage, `MagicScalerBitmapDecoder`, `WebPBitmapDecoder`) | P0 jpeg/png/gif/webp; P1 bmp/tiff/ico; WIC-only formats become plugins, not a Windows dependency |
| SVG | `Config/ImageSvgConfig.cs` | P1, built-in via `resvg` (already in the GPUI Kit build; **verified** the kit optimizes `resvg` in its dev profile) |
| Animated GIF/PNG/WebP toggles | `ImageStandardConfig` | P1 |
| Video as a book (default on) or as a page inside a book (default off); extensions `.asf .avi .mp4 .mkv .mov .wmv`; 10 s page slices; optional LibVLC | `Config/MediaArchiveConfig.cs`, `ViewContents/MediaPlayerCanvasFactory.cs` (default, animated, VLC) | P1 page-in-book off by default; LibVLC is not ported, see §5 |
| PDF, render size default 1920×1080, Pdfium or WinRT | `Config/PdfArchiveConfig.cs`, `Archiver/PdfPdfiumArchive.cs`, `PdfWinRTArchive.cs` | P1 Pdfium. WinRT renderer dropped |
| Unsharp mask, resize filter (including nearest-neighbor), grid, trim, loupe, custom size, dot-keep | `Config/UnsharpMaskConfig.cs`, `ImageResizeFilterConfig.cs`, `ImageGridConfig.cs`, `ImageTrimConfig.cs`, `LoupeConfig.cs`, `ImageDotKeepConfig.cs` | P1 |
| Export image, print, clipboard image | `NeeView/ExportImage/`, `NeeView/Print/` | P1 export; P2 print |
| Susie plugins, image-first and archive-first order, plugin folder | `Config/SusieConfig.cs`, `NeeView/Susie/` | P1 Windows adapter only |

### Scripting, settings, shell

Scripting is off by default (`ScriptConfig.IsScriptFolderEnabled`). Events from `Script/ScriptEventer.cs` (also `docs/en-us/script-manual.html`): `OnStartup`, `OnBookLoaded`, `OnPageChanged`, `OnPageEnd` (`+1`/`-1`), `OnWindowStateChanged`. Headers `@name`, `@description`, `@shortCutKey`, `@mouseGesture`, `@touchGesture`, `@args`. Those events and a plain console are **P1**. Script SQLite is **P2**.

`SaveDataProfile.cs` writes `UserSetting.json`, `History.json`, `Bookmark.json`, `Pagemark.json`, `Foldres.json`, `QuicAccess.json` (the last two spellings are the source’s), plus `Themes/`, `Playlists/`, `Scripts/`. Thumbnails are SQLite JPEG, width 256, q80, 200 books / 100 pages (`ThumbnailConfig`). Themes are `NeeView.Theme/1.0.0` with `BasedOn` (`docs/en-us/theme.md`). Backup is a zip (`SaveData/Exporter.cs`). The Windows shell (per-user MSI since v45, explorer verbs, WinRT thumbs on build 10240+) is §9, not a literal port.

## 3. Architecture

### Workspace

```
quire/
  Cargo.toml                 # workspace, edition 2024, rust-version set by the spike
  rust-toolchain.toml
  wit/quire-format.wit       # the plugin contract
  NOTICE                     # NeeView MIT credit, GPUI Apache-2.0, codec notices
  crates/
    quire-cli                # binary, arg parse, single instance
    quire-app                # GPUI windows, panels, commands, gestures
    quire-core               # books, pages, frame plan; no GPUI, no wasmtime
    quire-cache              # tile residency, thumbnail disk cache, budgets
    quire-io                 # Blob, range reads, archive nesting
    quire-plugin-api         # the Rust trait and manifest types; no runtime
    quire-plugin-host        # wasmtime executor, supervisor, capability gate
    quire-surface            # shm rings, fd passing, present clock
    quire-builtin            # jpeg/png/gif/webp/zip/7z/pdf implementing the trait
    quire-script             # QuickJS, command namespace, .nvjs subset
    quire-theme              # theme document, token resolve, BasedOn
    quire-import             # NeeView JSON importer
    quire-thumb              # small thumbnailer binary, same host, no UI
```

`quire-core` and `quire-plugin-api` do not depend on GPUI or wasmtime, so book and codec tests skip the kit’s compile. Built-ins are one crate with features `pdf` and `svg`, not a workspace member per format. Third-party formats are files in `plugins/`, not Cargo dependencies.

Codecs, picked because the license is permissive and, where possible, the crate is already in the GPUI tree:

- `image` 0.25 for JPEG, PNG, GIF, BMP, TIFF, ICO. **Verified:** `gpui-pre-apple` 0.3.12 depends on `image ^0.25.1`.
- `image-webp` for WebP animation metadata. Version pinned in the spike.
- `zip` for ZIP/CBZ, including `ZipEncoding` local / UTF-8 / auto (`ZipArchiveConfig`).
- A `sevenz-rust`-family reader for 7z/CB7. **Assumption:** solid archives fit the 1000 MB scratch. If not, extraction matches NeeView’s `SevenZipTempFileExtractor`: a scratch file, then range reads.
- `pdfium-render`, dynamic, feature `pdf`, BSD. No WinRT PDF.
- `resvg` for SVG. `moxcms` for ICC to sRGB; **assumption** it handles sRGB, Display P3, and a CMYK JPEG. Fallback is `lcms2`, still behind the trait.
- `wasmtime` 50.0.2. **Verified** 2026-11-16, MSRV 1.97, Apache-2.0 WITH LLVM-exception, `wasmtime::component` and `bindgen!` are the embedding API.
- `rquickjs` for scripts. Exact version pinned in the spike.

Rejected `gpui-fast` as the default. It is a second backend (GPUI Fast 0.1.x) behind a kit feature. A later benchmark can flip it. The pin stays the upstream snapshot.

### Data model

Books and pages are tables, not objects. A book open produces a `BookGen` (a monotonic `u32`). Every cached tile, thumbnail, and plugin session is tagged with it. Closing a book, or changing sort, bumps the generation and the cache drops stale rows without walking a graph.

```rust
struct PageTable {
    book: Vec<BookId>,
    blob: Vec<BlobId>,
    name: Vec<StrId>,          // interned entry name
    class: Vec<MediaClass>,    // still, animated, video, model, document, archive, audio
    width: Vec<u32>,           // 0 until probed
    height: Vec<u32>,
    flags: Vec<u32>,           // wide, dummy, encrypted, excluded
}

struct FramePlan {
    slots: [PageId; 2],        // second is NONE in single-page mode
    gap_px: i16,
    read_order: ReadOrder,
}
```

`FramePlan` is computed from the page table plus `PageMode`, `PageReadOrder`, `WideRatio`, and the dummy-page flags. It is not stored per page. A parallel render table, keyed by `PageId`, holds tile keys, a GPUI image id, and the `BookGen` it was built for. No row holds a `gpui::Image` or a plugin object.

A `BlobId` is a range. A filesystem parent is path + mtime + length, not a content hash (hashing a 4 GB CBZ misses the open budget). An archive entry is `(parent BlobId, index, uncompressed size, crc32 if the format has one)`. The host re-probes extracted blobs. Plugins do not recurse. `MediaClass::Document` and `MediaClass::Video` are not reopened as archives, matching `ArchiveType.IsRecursiveSupported`. Names are interned. Sort is an index permutation and bumps `BookGen`, so a sort does not reuse tiles from the old order.

### Threads

The UI thread owns entities and the atlas and never decodes. GPUI runs on `smol` (**verified:** kit workspace dependency, optimized in the dev profile). Quire starts no second runtime. Decode is a blocking `std::thread` pool, default 4, ceiling = logical CPUs (`PerformanceConfig.JobWorkerSize`, `GetMaxJobWorkerSzie`). A completion carries only a `PageId`, a generation, and an `Arc<[u8]>` or a tile handle. One wasmtime instance is pinned to one pool thread. The instance pool defaults to one and ceilings at the worker count, so preload does not instantiate a codec per page. Instantiation is paid at enable and first use, not on the page turn.

### Memory and IO budgets

Numbers are budgets, not measurements. The spike records the real figures and CI fails a benchmark only at 2× the stored baseline (§10).

| Budget | Value | Why |
| --- | --- | --- |
| Decoded tile cache | 512 MiB default, cap `max(ram − 2 GiB, ram / 2)` | NeeView default is 200 MB (`PerformanceConfig`). Tiles, 64-bit only. |
| Workers | 4, max = logical CPUs | `JobWorkerSize`, `GetMaxJobWorkerSzie`. |
| Preload | 4 ahead + 1 behind | `PreLoadSize` default 5, with an explicit back page. |
| Max edge before tiling | 8192 px, then 512² tiles | NeeView `MaximumSize` is 4096; a 4K display at 150% already exceeds that. One tile is 1 MiB BGRA8. |
| Solid-archive scratch | 1000 MiB | `PreExtractSolidSize`. |
| WASM linear memory | 256 MiB default, 1 GiB hard | A 24 MP RGBA16 buffer is ~192 MiB inside the guest. |
| Probe | 64 KiB, 50 ms typical, killed at 2 s | Susie uses 2 KB (`IRemoteSusiePlugin`). ISO-BMFF brands often sit past that. |
| Decode kill | 15 s page, 60 s solid extract | Epoch, not a hung worker. |
| First paint, warm | proxy ≤ 50 ms, 24 MP JPEG ≤ 80 ms | After bytes are in RAM, 8-core desktop. Proxy edge 1024. |
| Zip listing | 2,000 entries ≤ 100 ms | Central directory only. |
| UI frame | 8 ms at 120 Hz | Chrome only. A late page does not extend the frame. |
| Thumbnail | 256 px JPEG q80, 2 GiB disk | Matches `ThumbnailConfig` width and quality. NeeView caps by time plus 200 book / 100 page RAM slots; the byte cap is new. |
| Video on the atlas | ≤ 1920×1080 at 60 | ~8 MiB/frame. 4K is the external-texture path or it is scaled down. |

`Blob::read_at` is the only read. ZIP reads the central directory, then local-header ranges. There is no extract-to-temp on the default path. Solid 7z writes one scratch file up to the budget, range-reads it, and deletes it on book close. Passwords are a `Zeroizing` buffer, wiped after `open`, not logged, and not stored in history. Pre-extract (`ArchivePreExtractor`) runs only for the next preload entries, and only when the manifest says `random-access = false`.

## 4. Rendering pipeline on GPUI

The page view is a custom element, not a widget full of images. Layout produces a `FramePlan` and a view transform (scale, rotation in quarter turns plus a free angle, flip, origin). Paint does three things: backdrop, page slots, chrome overlays (loupe, grid, selection).

**Pixels.** A tile is packed BGRA8, premultiplied, converted on the worker. The UI thread builds one `RenderImage` and stores the id on the render row. Discussion 54236 says a new id re-uploads, so the id is part of the cache key. The spike re-reads `RenderImage` in 0.3.12; if the snapshot is RGBA, the host buffer matches it.

**Large images.** Past 8192 px on an edge, or 64 MiB decoded, the plugin is asked for `decode-tile` at the mip the scale needs. Only tiles inside the clip upload. Fit-to-window on a 200 MP scan decodes the 1024 px proxy. NeeView’s `IsLimitSourceSize` becomes a setting defaulting off; the cache budget is the safety limit.

**Zoom, rotate, filters.** The view is a 2D affine. Quarter turns swap width and height in the frame plan. **Assumption:** the atlas sampler is linear and not per-image. If the spike confirms that, nearest-neighbor (`ResizeInterpolation.NearestNeighbor`) is a worker resample cached by `(page, scale bucket, filter)`, not a shader. Unsharp and `ImageResizeFilterConfig` run on the displayed mip, not the full image. Grid is painted lines. Trim (`ImageTrimConfig`) is a source inset.

**Color.** EXIF orientation is a flag; pixels stay unrotated. ICC becomes sRGB via `moxcms` before upload. **Assumption:** the 0.3.12 framebuffer is sRGB with no app-facing wide-gamut swapchain. Display P3 is converted and the file panel says so. Wide-gamut output is P2.

**Spreads.** `FramePlan.slots` is the two page ids in reading order. `WidePageStretch` matches height or width. Gap comes from `viewer.spread-gap` (NeeView `ContentsSpace` is −32..32, default −1). A source with `width/height >= WideRatio` (default 1.0) takes both slots. Dummy pages are rows with `DUMMY` and no blob. `IsPanorama` is a frame-plan flag that drops the gap.

**Transitions.** `ViewConfig._pageMoveDuration` defaults to 0, so Quire cuts. An optional 120 ms fade paints the previous plan at falling opacity and is skipped if it would miss the 8 ms budget. No shader.

**Where GPUI falls short.**

| Gap | Evidence | Workaround |
| --- | --- | --- |
| No confirmed zero-copy external texture | PR 60573 and open PR 62379 not verified in `gpui-pre` 0.3.12 | Stills use the atlas. Video caps at 1080p60 until the spike finds `ExternalCompositor` or `ExternalGpu`. 3D waits. |
| New image id re-uploads | Discussion 54236 | Stable id per tile. An atlas video frame reuses one id (`drop_image` + reinsert) unless the spike finds in-place replace. |
| No app shader API | `runtime_shaders` compiles GPUI’s own shaders (PR 7148). Custom WGSL is PR 42905, merge unverified | Filters run on the worker. Revisit only if unsharp on a 4K view misses 8 ms. |
| `paint_surface` is macOS-only | `window.rs` gates it on `target_os = "macos"` | Later macOS video path. Not the portable design. |
| Sampler and color space not app-controlled | Not in the public kit docs | Convert to the snapshot’s pixel layout before upload. |
| IME, AccessKit, docks, themes exist | README AccessKit; 0.7.1 IME notes; JSON themes under `themes/` | Use them. CJK quality in 0.3.12 is **unverified**; spike 2 types in a field on each OS. |

The page element reports one AccessKit image node, name `"page {n} of {m}, {filename}"`, so a custom paint is not a silent canvas.

## 5. Plugin and mod system

This is the contract the rest of the app is built around.

### 5.1 What a plugin is

A plugin is a directory (or a zip of that directory) with a manifest and one payload:

```toml
id = "community.jxl"
version = "0.4.2"
api = "quire:format@1.2.0"
executor = "wasm-component"    # or "surface-host"
media = ["still"]
license = "BSD-3-Clause"

[caps]
# nothing else; blob read is implicit and scoped to the open call
```

The id is reverse-DNS and unique. Two copies of one id: the higher version wins only if the signature key matches; otherwise both stay disabled until the user picks. Discovery order is not trust. NeeView’s “Susie first” flags (`IsFirstOrderSusieImage`, `IsFirstOrderSusieArchive`) become a priority integer, default 0. A plugin beats a built-in only with a strictly higher probe score or an explicit user priority. Folder order must not let a broken SPI decode JPEGs.

Executors:

| Executor | Payload | Trust | Use |
| --- | --- | --- | --- |
| `builtin` | Rust in `quire-builtin`, not a file | The app itself | JPEG, PNG, GIF, WebP, ZIP, 7z, PDF, SVG |
| `wasm-component` | `plugin.wasm`, a Wasm component | Sandbox | Stills, animated raster, archives, documents that return pixels |
| `surface-host` | Per-target binary, spawned by the app | OS sandbox + the protocol | Video, 3D, and any future format that must present on its own clock |

There is no `dylib` executor. A first-party video decoder that we ship is a `surface-host` we sign, or a built-in behind the same trait if it never leaves the process. Third-party native code is always `surface-host`.

### 5.2 The Rust trait the core sees

`quire-plugin-api` is the trait. The wasm host and the surface supervisor adapt their transports to it. Built-ins implement it directly.

```rust
trait FormatPlugin: Send {
    fn info(&self) -> &PluginInfo;

    /// Pure. No IO. `head` is at most 64 KiB. Score 0 means "not mine".
    fn probe(&self, head: &[u8], name_hint: Option<&str>) -> Probe;

    fn open(&mut self, blob: &dyn Blob, grant: &Grant) -> Result<SessionId, OpenError>;
    fn close(&mut self, session: SessionId);

    fn describe(&mut self, session: SessionId) -> Result<Description, PluginError>;

    /// Still and animated raster. `target_edge == 0` means full resolution.
    fn decode_frame(&mut self, session: SessionId, index: u32,
                    target_edge: u32, dst: &mut FrameBuf) -> Result<(), PluginError>;

    /// Optional. Default returns Unsupported, and the host falls back to full-frame + crop.
    fn decode_tile(&mut self, session: SessionId, mip: u8, tx: u32, ty: u32,
                   dst: &mut FrameBuf) -> Result<(), PluginError> {
        let _ = (session, mip, tx, ty, dst);
        Err(PluginError::Unsupported)
    }

    /// Archive / document. Default Unsupported.
    fn list(&mut self, session: SessionId, after: u32, out: &mut Vec<Entry>) -> Result<ListPage, PluginError>;
    fn open_entry(&mut self, session: SessionId, index: u32) -> Result<BlobId, PluginError>;

    /// Surface sources. Default Unsupported. See §5.6.
    fn bind_surface(&mut self, session: SessionId, caps: &SurfaceCaps) -> Result<SurfaceId, PluginError>;
}

trait Blob {
    fn len(&self) -> u64;
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<usize>;
}
```

`FrameBuf` is host memory: width, height, stride, format. The plugin writes into it and does not return a `Vec<u8>`. A 200 MB page is never a guest allocation the host must copy, and the plugin cannot keep the previous page after the call returns. WASM uses the same rule via `output.reserve` / `write` / `commit` (§5.3), not a returned `list<u8>`.

`SessionId` and `BlobId` are host table indices. The page table stores `BlobId`, not a session. A session opens when a worker needs it and closes when the generation dies or the instance is reclaimed. A leaked session fails conformance.

`Probe` carries `score: u8`, `media: MediaClass`, and `random_access: bool`. Tie break, highest first: user pin, then score, then priority, then built-in over plugin, then plugin id lexicographic. The last key makes the choice stable across machines.

### 5.3 WIT world

Package `quire:format@1.0.0`. The host implements `blob`, `log`, `output`, and (only if granted) `hwdec` and `clock`. The guest exports `decoder`.

```wit
package quire:format@1.0.0;

interface types {
    type session = u32;
    type blob = u32;
    enum media-class { still, animated-raster, archive, document, video, audio, model3d, playlist }
    enum pixel-format { bgra8, rgba8, gray8, bgra16 }
    record probe { score: u8, media: media-class, random-access: bool }
    variant open-error { unsupported, truncated, password-required, corrupt(string), resource-limit, cancelled }
    record frame-info {
        width: u32, height: u32, frame-count: u32,
        // animated raster only; durations in milliseconds, parallel to frames
        delays-ms: list<u32>,
        disposal: list<u8>,   // 0 none, 1 background, 2 previous (GIF meanings)
        orientation: u8,      // EXIF 1..8, 0 if absent
    }
    record entry {
        index: u32, name: string, size: u64,
        is-dir: bool, mtime-unix-ms: option<s64>,
    }
}

interface blob {
    size: func(b: u32) -> u64;
    /// Writes into `dst`, a host buffer named by the caller. Returns bytes read.
    read: func(b: u32, offset: u64, len: u32) -> result<list<u8>, string>;
}

interface output {
    /// Host allocates `len` bytes; guest fills via the following call.
    reserve: func(width: u32, height: u32, format: pixel-format) -> result<u32, string>;
    /// `bytes` is copied once, guest to host, into the reserved frame. Chunked.
    write: func(reservation: u32, offset: u32, bytes: list<u8>) -> result<_, string>;
    commit: func(reservation: u32) -> result<_, string>;
}

interface log {
    log: func(level: u8, msg: string);
}

interface decoder {
    probe: func(head: list<u8>, name-hint: option<string>) -> probe;
    open: func(blob: u32, password: option<string>) -> result<session, open-error>;
    close: func(session: session);
    describe: func(session: session) -> result<frame-info, open-error>;
    decode-frame: func(session: session, index: u32, target-edge: u32) -> result<u32, open-error>;
    decode-tile: func(session: session, mip: u8, tx: u32, ty: u32) -> result<u32, open-error>;
    list: func(session: session, after: u32, limit: u32) -> result<list<entry>, open-error>;
    extract: func(session: session, index: u32) -> result<blob, open-error>;
}

world format-plugin {
    import blob;
    import output;
    import log;
    export decoder;
}
```

`read` returns `list<u8>` capped at 1 MiB: one copy of a range, not of the page. `decode-frame` returns a reservation id. The guest `write`s chunks and `commit`s; the host maps that reservation onto the worker `FrameBuf`. A write past the reservation faults the call. A missing `commit` is an error, not a blank page.

`list` pages at `limit` ≤ 256. `extract` returns a blob handle; the host spills past 8 MiB and the guest never picks a path. The password exists only for `open` and is wiped. A log line that contains it is dropped. Missing exports mean unsupported, matching the trait defaults. A manifest that says `media = archive` without `list` fails at load. Optional additions inside a major use `@since`. **Assumption** on that spelling in current `wit-bindgen`; the manifest `api` field and the export set are the checks that actually run. Surface plugins `probe` and `open` here so a `.mp4` is classified without starting a GPU path, then present on `quire:surface@1` (§5.6).

### 5.4 Capabilities and sandbox

Default grant, for every executor except `builtin`:

- Read ranges of the blob handles the host passed in. No path, no directory listing, no second file.
- Log, rate-limited to 50 lines per call and 8 KiB per line.
- Monotonic time since `open`, not wall-clock time, and only if the manifest asks for `clock`. Animated raster does not need it; the host clocks those.

Denied unless the manifest lists them and the user accepted that line at install:

| Capability | What it actually grants | Who may ask |
| --- | --- | --- |
| `clock` | Monotonic nanos | anyone |
| `random` | 64 bytes at a time from the host CSPRNG | wasm, rare |
| `fs-read` | A host-picked directory, read-only, for sidecar ICC or fonts. Still mediated, no `..` escape | wasm |
| `net` | Nothing in 1.0. Left named so a future metadata plugin has a place to ask. Not implemented, not granted | nobody in v1 |
| `hwdec` | Ask the host decode service for a frame at a PTS. Not a device handle | surface-host |
| `present` | A surface id the host created. The plugin draws into buffers the host owns | surface-host |
| `fd` | One read-only file descriptor for the open blob, passed as an fd, never as a path | surface-host |

There is no `process`, no `env`, no unrestricted filesystem, no network in v1. A plugin that needs a network is out of scope; the app’s own update check is not a plugin.

Wasmtime, concrete:

- Epoch interruption on. A host thread bumps the epoch every 10 ms. Fuel is not the limit: a codec loop is easier to bound in time than in instructions calibrated per codec.
- Deadlines: probe 2 s, `decode-frame` 15 s, `list` 15 s, `extract` 60 s. A hit drops the instance. Three poisons disable the plugin for the session.
- `StoreLimits`: 256 MiB default. The manifest may request up to 1 GiB, and that number is shown at install. One table, one instance, no growth past the limit.
- The linker links only this world. WASI preview 1 filesystem, sockets, and `environ` are not linked. A component that imports them fails to load, and the UI names the missing import.
- One store per instance, instances pinned to a worker (§3). No shared linear memory across plugins. Compile, or load the precompiled cache keyed by the wasm hash, at enable time, not on the page turn.

Native surface hosts are spawned by a supervisor, say hello with id and protocol version, and die with the book and the app. The Windows precedent is NeeView’s `ProcessJobObject`; the port uses a job object with kill-on-close.

- Linux: Landlock (no reads except the passed fd) plus seccomp allowing `read`, `write`, `futex`, `mmap`, `mprotect`, `brk`, `exit`, `exit_group`, `rt_sigreturn`, and socket `sendmsg`/`recvmsg`. **Assumption:** the Landlock ABI we need is present (5.13+, useful rules by 5.15). If `landlock_create_ruleset` fails, the plugin does not start. No “run it anyway.” Bubblewrap is optional when `bwrap` is on `PATH`.
- macOS: a Seatbelt profile for the binary, the fd, and the socket. **Assumption:** `sandbox_init` still accepts a custom profile. If the spike finds it neutered, the helper stays a separate process with fd-only access and the UI says “process isolation only.”
- Windows: restricted token, no network SID, host opens `FILE_GENERIC_READ` and `DuplicateHandle`s it. AppContainer only if the spike can create one without an installer identity.
- The blob arrives as an fd (`SCM_RIGHTS`, macOS `sendmsg`, `DuplicateHandle`). The path is never sent.
- Crash, hang, or desync: kill, restart at 100 ms / 400 ms / 1.6 s, then disable for the session and show the last 4 KiB of stderr. The protocol has no message for creating a window, a tray icon, or a file association.

Trust levels, stored next to the plugin id:

- `builtin` — compiled in.
- `signed` — minisign signature verifies against a key in the app’s trust store or a key the user pinned.
- `user-wasm` — the user enabled an unsigned component. WASM rules apply. A persistent banner in the plugin list, not a modal on every file.
- `user-native` — unsigned surface host. Off unless the user enables that specific hash. The toggle copy includes the hash and the path. Enabling one native plugin does not enable the next one.

NeeView’s `UnauthorizedPlugins` list (`SusiePluginManager`) is the same idea: discovered is not enabled. Quire’s default for a newly dropped folder of plugins is discovered-and-disabled, except signed plugins from a key the user already trusts, which enable on next launch if their caps are a subset of what that key was trusted for.

### 5.5 Versioning and compatibility

The WIT package version is the ABI. The app’s semver is a different number. The host enforces this at load:

1. Same major, and the plugin’s minor is ≤ the host’s minor. A 1.0 plugin runs on a 1.4 host. A 1.2 plugin does not run on a 1.1 host.
2. The host supports the current major and the previous major for one app major. Quire 2.0 with `quire:format@2` still loads `@1`. Quire 3.0 may drop `@1`. That is the whole promise.
3. Inside a major, optional exports stay optional. Adding a required export, or removing any export, is a major bump. Adding an optional export is a minor bump.
4. The plugin’s own `version` is independent and is what the index updates.
5. The wasm cache key is `(wasm-hash, wasmtime-version)`. A runtime bump rebuilds the cache. It does not invalidate the plugin. A failed upgrade rolls back to the previous payload, which the updater keeps.

Built-ins report `api = "quire:format@1"` too. One test drives JPEG (built-in) and a WASM PNG through the same calls, so the trait cannot grow a built-in-only back door. A private fast path must hash to the same pixels. `quire:surface@1` is a length-prefixed socket (u32 length, u16 id, payload). Unknown ids are errors.

### 5.6 Video, animated images, 3D

Three different clocks. Mixing them up is how viewers drop frames or burn a core compositing GIF in a video engine.

**Animated raster (GIF, APNG, animated WebP).** A format plugin. `describe` returns `frame-count`, `delays-ms`, and `disposal`. `decode-frame` fills one frame. The host `AnimClock` advances on the UI ticker using those delays, honors disposal and blend, and paints with `paint_image`’s `frame_index` when every frame fits in the budget (≤ 64 frames and ≤ 64 MiB decoded). Above that, the host keeps two frames (current, next) and asks the worker for the next one before it is due. The plugin never sleeps and never calls a present function. NeeView’s three toggles (`IsAnimatedGifEnabled` and the PNG/WebP twins) map to “treat as animated” versus “first frame only,” stored per media class, not per plugin. A plugin does not get to ignore the user’s “don’t animate” setting; the host simply requests frame 0.

If a WASM GIF decoder cannot hit the delay on a large animation, the host falls back to the built-in GIF decoder. The built-in is the fast path. The WASM path is for formats the built-in does not know.

**Video.** A surface host. Probe and open go through `quire:format` so the page table learns `MediaClass::Video` and the duration. Present goes through `quire:surface@1`:

```
host -> plugin: Bind { width, height, pixel-format, colorspace, max-fps }
plugin -> host: Bound { buffer-count: 3, format }
host -> plugin: SetFd (the blob), then Play | Pause | Seek { pts-ms } | SetRate
plugin -> host: FrameReady { buffer-index, pts-ms } 
host -> plugin: Release { buffer-index }
plugin -> host: Audio { pts-ms, sample-rate, channels, pcm-bytes }
```

Triple buffer. The plugin fills buffer N, sends `FrameReady`, and does not touch N until `Release`. The host presents the buffer whose PTS is closest to the clock and not in the future by more than half a frame. Late frames are dropped, not queued. The clock is the audio clock when unmuted, otherwise a monotonic clock started at play. That is the standard choice and it is the host’s choice. The plugin does not own it.

Pixels move in one of two ways, picked at `Bind` from what the OS and GPUI can do:

1. **Preferred, unverified in 0.3.12:** an exported GPU texture (DMABUF on Linux, IOSurface on macOS, a shared NT handle on Windows) composited by GPUI’s external slot, if the spike finds that slot in `gpui-pre` 0.3.12 or a later pin we have chosen to take.
2. **Fallback, always implemented:** a shared-memory triple buffer of BGRA8 (or NV12 if we convert on the GPU later). The host copies the current buffer into the one stable `RenderImage` for that page. Cap 1920×1080 at 60. Above that, the host asks the plugin to scale inside the decode (the `hwdec` request carries a target size) so a 4K file still plays at 1080p rather than uploading 2 GB/s.

Audio is s16le PCM in a ring. The host plays it (`cpal`, or the kit speech device if the spike shows that path is reusable). The plugin does not open the device. Volume 0.5, mute, and repeat are host state, as in `MediaArchiveConfig`. Subtitles are text cues `(start-ms, end-ms, text)` painted by the host. No libass in v1.

`want-hwdec` on `Bind` asks the trusted decode service, a process we ship, to write the same triple buffer. The third-party plugin then only demuxes, and for mp4/mkv/webm the built-in demux skips it entirely. A third-party video plugin exists for odd containers, not so every mp4 links ffmpeg.

NeeView’s `IsEnabled` (video as a book, default on) and `IsMediaPageEnabled` (video as a page, default off) both stay. As a book, `PageSeconds` (default 10) is the arrow-key seek. As a page, playback starts only while the slot is current, after `MediaStartDelaySeconds` (default 0.5), so paging through a folder does not start a decoder per file.

Rejected: embedding mpv or VLC’s window. `VlcMediaPlayerCanvas` exists because WPF media was not enough (`IsLibVlcEnabled`). A second toolkit’s window fights theming and the composition problem PR 62379 is about. LibVLC, if needed, is a P2 surface host on this protocol.

**3D (glTF/GLB, and later other meshes).** A surface host with the same `Bind` / `FrameReady` / `Release` loop, plus an input message:

```
host -> plugin: Tick { dt-ms, orbit-delta, pan-delta, zoom, viewport }
```

The host sends `Tick` at the display rate, and only while the page is current. The plugin renders one frame per tick into the surface. It does not run a hidden realtime loop when the user is on another page; if it does, the supervisor notices frames arriving without a tick and kills it. Camera state lives in the plugin session. Orbit, pan, and zoom are the only inputs in v1. No raw key events, so a 3D plugin cannot bind its own global hotkeys over the viewer’s.

The first-party glTF renderer is that signed surface host (`wgpu` plus a glTF crate), out of process even though we trust it, so a corrupt GLB kills the helper. A WASM parser that returns positions can exist later for inspection. The picture the user sees is a frame.

No audio, no PTS. The host shows the latest buffer. Budget: 16 ms from tick to frame for a GLB under 50 MB and 1 M triangles; over budget, half rate. The UI thread only composites.

**PDF** is pixels, not a surface. Pdfium implements `decode-frame` with the page index, and `list` fills the page list. Size follows the view. NeeView’s fixed `RenderSize` of 1920×1080 becomes a ceiling. Cache key is `(blob, page, edge-bucket)`.

### 5.7 What plugins are not allowed to do

- Draw their own OS window, dialog, or tray icon. Susie’s `ConfigurationDlg(hwnd)` is the anti-pattern. Portable plugins ship a settings schema (a flat list of bool, int, float, enum, string) in the manifest. The host renders it. The Windows Susie adapter may show the real SPI dialog inside the helper process, parented to a host-created HWND, because those DLLs cannot be given a schema. That call stays inside the adapter and is not added to WIT.
- Register commands, keybindings, or file associations. Command extensions are scripts (§7). A format plugin that also wants a command is two packages.
- Write the user’s files. Archive write (NeeView `ZipArchiveConfig.IsFileWriteAccessEnabled`, default off) is a host operation in `quire-io`, used by “save playlist” and, later, “delete entry.” Plugins extract. They do not repack.
- See other plugins, other books, or the clipboard.
- Allocate outside their grant and keep running. The epoch and the memory cap are the product behavior, not a debug aid.
- Depend on being called on the UI thread. They will not be.

Mods that are not format plugins:

| Mod kind | Payload | Sandbox |
| --- | --- | --- |
| Theme | `quire-theme/1` JSON | Data. No code. A theme cannot ship a WASM alongside and have it run. |
| Layout | Dock JSON from `gpui-component`’s serializable docks | Data. Unknown panel ids are dropped, not executed. |
| Script | `.nvjs` or a Quire script | QuickJS, §7. Off until the user enables the script folder, matching NeeView. |
| Format | This section | This section. |

A “mod” in the UI is any of the four. The install dialog says which kind it is in the first line, because a theme and a native surface host are not the same kind of trust.

### 5.8 Distribution and the index

No account and no required registry. Search order: `--plugin-dir`, then `plugins/` next to the binary (portable mode must not need a home directory), then the user data dir (`$XDG_DATA_HOME/quire/plugins`, `~/Library/Application Support/Quire/plugins`, `%LOCALAPPDATA%\Quire\plugins`), then a read-only system dir such as `/usr/lib/quire/plugins`. A directory holds `quire-plugin.toml`, the payload, and `LICENSE`. Unknown files are ignored. `install.sh` is never run.

The index is minisign-signed JSON, fetched only when the user asks or on an interval they set (default off). An entry is id, version, api, executor, caps, url, size, sha256, key id. Download, hash, signature, then enable. Unsigned entries are shown and not installed. WASM signed by a key already trusted for that id, with no new caps, may auto-update if the user opted in; the default is notify. Native code never auto-updates. A new cap disables the plugin until the user accepts that line, and the old payload keeps running.

The app ships one first-party public key. Users paste more minisign keys. There is no transparency log in v1. The threat is a DLL dropped in a folder, which is the Susie problem. Developers build WASM with `cargo component`. Users do not install a Rust toolchain. Rejected: crates.io as the store. A crate build runs build scripts, which is a worse sandbox than §5.4.

### 5.9 Susie, specifically

Phase 2, Windows only. `quire-susie` is a surface-host-shaped helper (it is out of process, even though it returns pixels rather than a GPU surface) that loads SPI DLLs and maps:

| Susie | Quire |
| --- | --- |
| `GetPluginInfo` API `00IN` / `00AM` | `media = still` or `archive` |
| `IsSupported(filename, 2KB)` | `probe` on a 64 KiB head; the adapter also tries the 2 KB call the DLL expects |
| `GetPicture` | `decode-frame` into a `FrameBuf`, BGRA from the DIB the SPI returns |
| `GetArchiveInfo` | `list` |
| `GetFile` / extract-to-folder | `extract` to a host blob, never to a path the DLL chooses without the host checking it stays under the scratch dir |
| `ConfigurationDlg` | adapter-local dialog, not WIT |
| Plugin order | priority integers, user-visible |

The helper is the same kind of process NeeView already uses (`NeeView.Susie.Server`), including a job object. It is not loaded into the viewer. A Susie DLL that only exists as 32-bit runs in a 32-bit helper; the viewer stays 64-bit. If the helper cannot be built 32-bit on the CI image, 32-bit SPI is documented as unsupported rather than half-implemented.

Linux and macOS do not grow a Wine-based Susie path. The formats those DLLs exist to decode are the WASM plugin target.

### 5.10 Conformance

A plugin is not “done” because it opens one file. `quire-plugin-host` ships a conformance harness, and first-party plugins run it in CI:

- Probe is pure: two calls, same bytes, same result, and no `read` import fired (the wasm host counts imports).
- `decode-frame` of a fixed PNG matches a stored hash of the BGRA pixels.
- A plugin that loops is killed by the epoch and the host stays up. This test is mandatory.
- A plugin that allocates past the store limit fails the call and can still probe the next file on a fresh instance.
- `list` on a 10,000-entry zip returns paged results and the host memory does not grow by the whole listing at once.
- A surface host that emits a frame without `Bind`, or writes a buffer it has not been granted, is killed.
- The same trait test runs against the built-in JPEG decoder and a WASM decoder of a tiny format (QOI is the fixture: small, unambiguous, good for the harness). Pixel hashes must match a known file.

Fuzzing targets the built-in ZIP and JPEG parsers and the WIT decode entry point with arbitrary bytes as the blob. A crash in a built-in is a bug. A trap in a WASM guest is a pass, as long as the host survives.

## 6. Archive and document formats

Built-in, because they are the parity path and they are on the open-a-book critical path:

| Format | Executor | Notes |
| --- | --- | --- |
| Directory | built-in, not even a plugin | `quire-io`. Natural order, the exclude regex, `folder.jpg` as cover within depth 2. |
| ZIP, CBZ | built-in `zip` | Encoding local / UTF-8 / auto, matching `ZipEncoding`. Write stays in `quire-io`, off by default. |
| 7z, CB7 | built-in pure-Rust 7z | Solid archives use the scratch budget. If the crate cannot do a format 7-Zip can, that format is named in the README, not papered over. |
| PDF | built-in Pdfium, feature-gated | Page images via the trait. No WinRT. |
| SVG | built-in `resvg`, feature-gated | A still, rendered at `target_edge`. |

Plugins:

| Format | Why it is not built-in |
| --- | --- |
| RAR, CBR | UnRAR’s license is not permissive; 7-Zip’s RAR code is LGPL. Optional signed or user-enabled plugin, out of process if it is native, with the license shown. |
| LZH, CBT, and the long list NeeView hands to 7z.dll | If the pure-Rust 7z reader covers them, they are built-in. If not, they are plugins rather than a bundled `7z.dll`. NeeView’s `SevenZipArchiveConfig` points at an external `7z.dll` for this reason. |
| HEIC | `libheif`, patents and a C library. WASM or surface-host plugin. Not in the default install. |
| AVIF | dav1d + libavif. A WASM build of dav1d is a known route; the spike times it against the 80 ms budget on a 12 MP still. If it misses badly, it ships as a native surface-host that returns one frame through the pixel protocol, not the video clock. |
| JPEG XL | `jxl-oxide` is pure Rust and is the likely plugin, possibly promoted to built-in after it has sat in the plugin slot for a release without API pain. Promotion means “the same trait, linked into `quire-builtin`,” not a new integration. |
| glTF/GLB | Surface host, §5.6. |
| Video containers | Built-in demux for mp4/mkv/webm in P1; everything else a surface plugin. |
| Playlist | Built-in. It is a Quire JSON (and an importer for NeeView’s `PlaylistSource` format `2.0.1`, `NeeView/Playlist/PlaylistSource.cs`). Not a codec. |

Probe order is the tie-break in §5.2, not `ArchiveManager`’s hard-coded list. The user can disable a built-in the same way they disable a plugin (NeeView’s per-archiver `IsEnabled`).

Recursive open: after `extract`, the host probes the new blob with the same 64 KiB rule. A CBZ inside a CBZ is a book whose pages are books only when the user opens them, matching NeeView’s nested archives. PDF pages and video do not get re-probed as archives.

## 7. Theming and UI

**Theme format.** `quire-theme/1`, JSON. It is not NeeView’s control-key file. GPUI Kit already has semantic tokens and a large set of shipped themes (the docs list Catppuccin, Tokyo Night, Flexoki, Gruvbox, and others; **verified** as the theme names published on gpui-kit.com and as JSON files in the kit’s `themes/` directory). Quire themes reference a kit theme and override tokens:

```json
{
  "format": "quire-theme/1",
  "basedOn": "kit:catppuccin-mocha",
  "tokens": {
    "background": "#1e1e2e",
    "foreground": "#cdd6f4"
  },
  "viewer": {
    "page-backdrop": "#11111b",
    "checker-a": "#181825",
    "checker-b": "#11111b",
    "dummy-page": "#cdd6f4",
    "spread-gap": 8,
    "filmstrip-height": 96
  }
}
```

`basedOn` may be `kit:<name>` or another file, same idea as NeeView’s `themes://DarkTheme.json`, different keys because the widgets are not WPF. Unknown keys are errors in the theme editor and warnings when loading a theme, so a typo does not silently fall through. Every color the page view paints comes from `viewer.*` or a kit token. Hard-coded `Rgba` in `quire-app` page paint is a review reject.

The importer maps the NeeView keys it understands (`Window.Background`, `Window.Foreground`, `Control.Accent`, `Control.Danger`) onto kit tokens and puts the rest in a comment in the converted file. It does not pretend a WPF `Button.MouseOver.Background` has a perfect twin.

**Layout.** `gpui-component` docks: bookshelf, page list, bookmarks, history, file info, playlist, effects, navigator. Serializable, so layout files are data mods. Panels remember left/right and visibility the way `PanelPlace` does. The app does not have to look like NeeView. It has to be able to put the bookshelf on the left, hide the chrome, and go fullscreen, and those choices have to survive a restart.

**Commands.** A static table: id, argument schema, default binding, NeeView alias. `SetPageModeTwo` is an alias of `view.page-mode.wide`. The alias table is how imported keymaps and `.nvjs` files find commands. Bindings are key chords, mouse chords (button + modifiers + optional gesture string), wheel, and touch sequences. Gesture recognition is a small state machine on pointer events in `quire-app`. **Assumption:** GPUI delivers pointer down/move/up and touch contacts reliably enough to build this; the kit has a `touch_selection` example, and Zed’s `PlatformInput` includes touch. The spike records a three-stroke gesture on each OS.

**Scripts.** QuickJS, files in the scripts directory, off by default. One file is one command, UTF-8, with the same `@name` / `@shortCutKey` / `@mouseGesture` / `@touchGesture` / `@description` / `@args` header NeeView documents. Event names stay `OnStartup`, `OnBookLoaded`, `OnPageChanged`, `OnPageEnd`, `OnWindowStateChanged`. The API is a documented subset of NeeView’s accessors (`Book`, `Page`, `Config`, `Command`, `Bookmark`), not a reflection dump of every C# property. Scripts can run commands, read and write settings, and inspect the current book. They cannot open an arbitrary path, spawn a process, or load a native library unless the user marks that script trusted. Trusted is per file, with a hash, so an edited script loses trust. This is stricter than Jint-in-process NeeView, on purpose: NeeView’s `OpenMsPaint.nvjs` sample shows scripts shelling out, and that becomes the trusted tier, not the default.

`ScriptConfig.IsSQLiteEnabled` is P2 and, if built, is a host-mediated database in the user data dir, not “the script opens any sqlite file.”

The script engine is not on the decode path and cannot call `FormatPlugin`. It can change which plugin is preferred by writing settings. The plugin host reads that setting on the next open.

## 8. Settings, persistence, migration

Quire’s own files, under the user data dir (or next to the binary in portable mode):

| File | Contents |
| --- | --- |
| `settings.json` | Everything `Config.cs` covers, in one document with a `format: quire-settings/1` header. Subtree per concern so a partial write is less likely. Atomic replace, same idea as NeeView’s `FileResourceWithBackup`. |
| `history.json` | Recent books and the page index, capped (default 500; NeeView’s cap is whatever `HistoryConfig` says, imported as-is up to 5000 and then truncated with a note). |
| `bookmarks.json` | Tree of bookmarks. |
| `playlists/` | One JSON per playlist. |
| `themes/`, `scripts/`, `plugins/`, `layouts/` | The mod dirs. |
| `thumbnails/` | Content-addressed JPEG thumbs, 256 px, q80, 2 GiB cap, evict oldest. |
| `plugins-state.json` | Enabled bit, granted caps, pinned key, priority. Separate from the plugin payload so an update does not reset grants. |

Book-specific memory (NeeView’s restore-or-continue modes) is a row in `history.json`: page index, page mode, read order, sort, scale, angle, flip. `BookSettingSelectMode` maps directly.

**Import from NeeView.** A command, not an automatic read of a Windows path on a Linux box. The user points at a NeeView profile directory. The importer understands `UserSetting.json` enough to pull:

- bookmarks, history, playlists (playlist format ≥ the `2.0.1` constant in `PlaylistSource.cs`; older `NeeViewPlaylist.1` is best-effort),
- key bindings, via the command alias table,
- book defaults: page mode, read order, sort, stretch, wide ratio, page-end action, exclude regexes,
- theme colors, best-effort as in §7,
- the Susie plugin folder path, stored as a note for the Windows adapter, not loaded,
- script files, copied into `scripts/` and left disabled.

It does not execute anything during import. It writes a report of keys it skipped. NeeView’s polymorphic JSON and `FormatVersion` churn (the tree mentions validators for v45 and v46 alphas in `FolderConfig` and playlist code) means the importer is version-gated: a file whose header is outside v45–v46 is refused with the version, not half-applied. `Foldres.json` and `QuicAccess.json` are read under those misspelled names because that is what NeeView writes.

Export is a zip of the Quire data dir, analogous to `SaveData/Exporter.cs`, so a backup round-trips.

Single instance: a local socket (or a Windows named mutex) so a second launch with a path sends the path to the first process. NeeView’s remote command pieces (`NeeLaboratory.Runtime` `RemoteCommandServer`, `NeeView.Interop`) are the behavior; the mechanism is a plain socket, not their protocol.

## 9. Cross-platform

**Packaging.** Three archives that contain the same layout: a binary, `plugins/` empty, licenses, and no installer required. Plus one native package per OS.

- Linux: a `.tar.zst` and a Flatpak. File associations through a shipped `mime` XML and `xdg-mime` in the Flatpak manifest. An Arch `PKGBUILD` can come from a packager; the repo does not need to be an official Arch package to be done.
- macOS: a `.app` in a `.dmg`. Notarization when an Apple account exists. **Assumption:** notarization is a release task, not an MVP task. Unsigned local builds still run for development.
- Windows: a per-user installer, no admin, which is the v45 NeeView change (`README.md`), plus the zip. Per-machine install is not a goal.

The portable switch (`--portable` or a `portable` file next to the binary) stores data next to the binary. Plugins, themes, and scripts follow that root. This matches the way NeeView’s zip distribution is used.

**File associations.** Default: `cbz`, `cbr`, `cb7`, `zip` when it is opened as a book via the app, `7z`, `pdf`, and playlist. Not the default handler for `jpg` or `png`. The settings page can add those. Stealing JPEG from the OS viewer is how image apps get uninstalled.

**Thumbnails.** `quire-thumb` is a second binary linked to `quire-plugin-host` and `quire-builtin`, no GPUI. Linux: a freedesktop thumbnailer that writes the standard thumbnail cache. Windows: a COM thumbnail provider is P2 (NeeView’s video thumbnails are WinRT; static image thumbs can wait). macOS Quick Look is P2. The thumbnailer uses the same probe and the same 256 px path, so a format plugin that works in the app works in the thumbnailer without a second integration. Surface plugins are not called from the thumbnailer in v1; video thumbs are a frame extracted by the trusted `hwdec` helper at 1 s, or nothing.

**Shell.** “Open with Quire” is the P1 integration. Context-menu verbs (NeeView’s explorer commands) are P2 and per OS, not a plugin.

**Wayland and HiDPI.** **Verified:** the pin enables `wayland` and `x11` together. `QUIRE_BACKEND=x11|wayland` overrides the session default. **Assumption:** 0.3.12 implements `wp-fractional-scale-v1`. The spike checks a 100 CSS-pixel square at 125% and 150%. Decode size is `min(source_edge, viewport_device_px * zoom)`. The 8192 cap is device pixels. Theme sizes are CSS pixels.

**IME, access, windows.** Text fields use the kit’s IME; the page view does not. AccessKit names the page node `"page {n} of {m}, {filename}"`. Full Orca/VoiceOver parity is P1 polish. A second window is P1; the plugin host is process-global. **Assumption:** file-drop hits the focused window. If the Wayland file dialog is missing in 0.3.12, `quire-app` calls the desktop portal via ASHPD and not before the spike fails.

## 10. Open-source practice

**License.** Apache-2.0 OR MIT for Quire code. NOTICE credits NeeView (MIT, Ito Mitsuhiro) as the behavioral reference. Third-party: GPUI and GPUI Kit Apache-2.0; wasmtime Apache-2.0 WITH LLVM-exception; Pdfium BSD, dynamic; anything LGPL (a future RAR plugin) stays out of process and is off by default. No CLA. Contributions use a Developer Certificate of Origin (`Signed-off-by`) so the inbound grant is the standard one-line trailer, not a custom legal agreement.

**Governance.** A small maintainer group, named in `MAINTAINERS.md`, can merge. One-person bus factor is acknowledged by documenting the plugin ABI in `wit/` so a second implementer does not have to reverse the host. Reviews are required for `quire-plugin-host`, `quire-io`, and anything that touches grants. A plugin-host change without a conformance test does not merge.

**Flow.** `CONTRIBUTING.md`, DCO, `cargo fmt`, protected default branch. A plugin-host change without a conformance test does not merge. Releases name the ABI version and the gpui-kit pin.

**CI**, three OS families: `cargo test` for core, io, plugin-host, and import; the conformance harness including epoch-kill; 60 s of `cargo fuzz` on ZIP and JPEG per PR, a longer nightly; frame-plan goldens (slots, gap, RTL) and CPU pixel hashes for one JPEG, one PNG, one spread. GPUI pixel goldens are not a merge gate. The kit itself marks its `rendering` test `test = false`. Import fixtures live in `crates/quire-import/fixtures/`.

**Benchmarks.** `criterion`: probe 64 KiB, list 5,000 zip entries, decode a 24 MP JPEG, plan 2,000 pages. CI on the labeled Linux runner warns at 1.25× the stored baseline and fails at 2×. A test fails if the thread that decodes is the UI thread, however fast it was.

## 11. Phased roadmap

A phase is done only when its checks pass on Linux Wayland, Linux X11, macOS, and Windows. Order: GPUI pixels, then the plugin boundary, then more of the same trait.

**Phase 0, spikes, about two weeks, throwaway binaries.** (1) Upload a 24 MP JPEG once, pan for ten seconds, upload a second page, record BGRA-or-not and UI-thread time. (2) Wayland and X11 at 125% and 150%, IME in a text field, a file drop, two windows. (3) QOI as a component: `probe`, `decode-frame` through `output.write`, 256 MiB cap, a looping guest killed, host alive. (4) Copy a 1080p buffer at 60 through the atlas and record the time; grep `gpui-pre` 0.3.12 for an external-compositor API and write yes or no. (5) One solid 7z under 1000 MiB, three ICC profiles through `moxcms`. Exit: a one-page report. A fail edits the plan before phase 1.

**Phase 1, MVP.** Folder and CBZ. JPEG, PNG, GIF first frame, WebP. Single and wide page, LTR/RTL, name sort and archive order, stretch Uniform and None, zoom, quarter-turn rotate, fullscreen. Bookshelf, address bar, bookmarks, history. One JSON theme. Keys and mouse-drag pan. Settings round-trip. The QOI plugin loads in tests and stays disabled in release builds. Bookmark import from `Bookmark.json`. Exit: a 500-page CBZ lists in ≤ 100 ms and turns from cache with decode off the UI thread; `cargo test` green on three OS families; tile cache stays under the cap.

**Phase 2, parity.** 7z, PDF, nested archives, solid scratch, an empty RAR slot, the Windows Susie adapter. Film strip, slideshow, playlists, folder tree, quick access, search, file info, unsharp/nearest/grid/trim, loupe, page-end actions, per-book restore, dummy pages, panorama, webtoon. The five script events, trusted scripts, thumbnails, `quire-thumb` on Linux, tarball, Flatpak, per-user Windows install, macOS `.app`, and the §8 importer. Exit: every P0 and P1 row in §2 is done or explicitly deferred; a v46 profile opens the same CBZ on the same page; a corrupt plugin does not block launch.

**Phase 3, surfaces.** Built-in demux for mp4, mkv, webm, as a book and as a page, 1080p60 on the fallback path, audio, text cues, NeeView’s media keys. Animated GIF/PNG/WebP on the host clock. HEIC, AVIF, JXL if the spike times say so. GLB orbit/pan/zoom. The 1080p cap lifts only if spike 4 found a GPU slot. No quiet GPUI fork. Exit: 1080p30 H.264 plays 60 s with no UI stall over 16 ms; a GIF stays within a frame of its delays; a truncated GLB kills the helper and leaves the viewer up.

**Phase 4.** Windows thumbnail provider, macOS Quick Look, context-menu verbs, multi-window polish, wide gamut, script SQLite, print. Not required to call phase 2 parity.

## 12. Ranked risks and open questions

1. **No external texture in the pinned GPUI.** Stills are fine. Video and 3D stay at 1080p on the atlas until a later pin grows the slot. Likely for v1. Do not fork on day one.
2. **`gpui-kit` 0.x churn.** 0.1.0 was 2026-09-03, 0.10.0 was 2026-11-16 (**verified**). A caret pin already broke the kit. Pin with `=`. A weekly bump is its own change.
3. **Wayland fractional scale or IME is weaker than the README.** Spike 2, on Wayland and X11, before layout code trusts `scale_factor`.
4. **The ABI delays the CBZ.** Phase 1 needs `probe` and `decode-frame` only. Surface WIT can wait until phase 3. The trait’s defaults mean that wait is not a rewrite.
5. **Someone “simplifies” pixel return to `list<u8>`.** The harness must show the guest’s memory high-water mark dropping after `decode-frame`, not only that the pixels hash.
6. **RAR looks unfinished.** The license forbids vendoring UnRAR. The slot and a written reason are the fix. This plan does not pick an implementation.
7. **Solid 7z and Pdfium blow the budget.** A test opens an archive over the cap and expects a clean error.
8. **NeeView JSON moves.** Unknown `FormatVersion` values are refused.
9. **The native sandbox is wrong while looking done.** Third-party native stays off. The harness includes a plugin that opens `/etc/passwd` and one that calls `connect`, before any native plugin is documented as supported.
10. **ICC conversion is quietly wrong.** P3 to sRGB is acceptable for screen parity. The file panel names the source profile.

Open, none of them blocking phase 0: the name, with `quire:*` stable until a pre-release rename; promoting JPEG XL to a built-in after one release if `jxl-oxide` holds the decode budget; shelling the trusted video path out to a user-installed ffmpeg behind `hwdec` rather than shipping a helper; an Apple account before notarized dmgs (an unsigned `.app` is enough for phase 2); how many NeeView command accessors scripts need. The P1 subset is whatever `SampleScripts/` calls. The rest of `NeeView/Command/Commands/` is aliased in phase 2. Reflection over all of `Config` waits.

## 13. Names

1. **Quire.** A quire is a folded gathering of sheets, the unit a book is made of. Short, unused in this niche, and it does not say “Windows” or “WPF.” The WIT package (`quire:format`) reads naturally.
2. **Folio.** The page once it is in the book. Clear to anyone who has handled a bound volume. More likely to collide with existing projects, so it is the backup.
3. **Gather.** What the app does with a folder of images. Plain English, easy to search less well than Quire, and it does not pretend to be NeeView.

NeeView stays the name of NeeView. This port should not ship under a name that implies it is an official build by neelabo.
