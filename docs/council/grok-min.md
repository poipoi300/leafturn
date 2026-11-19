# NeeView cross-platform port

Design plan for taking [neelabo/NeeView](https://github.com/neelabo/NeeView) 46.3 (MIT, .NET 10, Windows 10 x64) to Linux and macOS without replacing the Windows product.

Evidence for the current shape is `NeeView/NeeView.csproj` on `master` and the `NeeView/Archiver` tree. The app is `net10.0-windows`, `UseWPF`, RID `win-x64`. Domain code already sits in folders (`Book`, `Archiver`, `Page`, `PageFrames`, `Config`, `Command`, `Script`, `SaveData`, `JobEngine`). The UI is WPF XAML. Native and Windows-only packages include CsWin32, `NeeView.Interop.dll`, `bblanchon.PDFium.Win32`, PdfiumViewer, SevenZipSharp, `Vlc.DotNet.Wpf`, `H.NotifyIcon.Wpf`, SharpVectors, PhotoSauce.MagicScaler, bundled `libwebp` / MediaInfo, Susie (AOT plugin host plus `SusieArchive`), WinRT PDF (`PdfWinRTArchive` next to `PdfPdfiumArchive`), WPF pixel shaders (`Colorize.ps`, `ColorSelectEffect.ps`, `HsvEffect.ps`, `LevelEffect.ps`), and `Microsoft.Expression.Effects`. Portable pieces already in the tree: CommunityToolkit.Mvvm, Jint, MetadataExtractor, `System.Data.SQLite.Core`, managed `ZipArchive`, JSON themes, `UserSetting.json`.

## Decision

Ship a second shell. Extract a `net10.0` core. Keep the WPF app as the Windows build. Add an Avalonia shell for Linux x64 and macOS Apple Silicon.

Avalonia is the UI because the program is already C#, MVVM, and XAML, and the page surface is a custom transform canvas. Skia is the right renderer for nearest-neighbor page view, facing pages, and loupe. CommunityToolkit.Mvvm and Jint stay.

This is a downstream fork unless a core-extraction PR is behavior-neutral for the WPF app. neelabo is a single maintainer. Two UI stacks inside upstream will stall 46.x. Contribute seams upstream only when `NeeView.csproj` still builds the Store and per-user installer unchanged.

## Rejected

| Approach | Why it loses |
| --- | --- |
| Avalonia replaces WPF in one move | The settings window, dockable panels, gestures, effects, and Store build are the product. A flag-day rewrite regresses Windows users to fund a port. |
| Uno or MAUI | Uno tracks WinUI, not this WPF tree. MAUI is the wrong control set for a book canvas. |
| Qt, GTK, or a browser UI | Drops the C# book model, command table, script host, and config schema. |
| Wine as the port | Users can do this already. It does not fix WIC, Susie, or the shell. Out of scope. |
| Mobile or WASM | Different input model. Desktop only. |

## v1 is the reading loop

A user on Linux or macOS opens a folder, CBZ, CBR, 7z, or PDF and reads it: page turn, facing pages, right-to-left, drag, rotate, scale, nearest-neighbor (dot-by-dot), fullscreen, loupe, basic slideshow, bookmarks, history. Mouse-gesture page turns work. `UserSetting.json` written by Windows NeeView loads, and saving it does not drop keys the Avalonia UI does not show.

That bar is the kill criterion. A spike that cannot show one CBZ page and one CBR page in an Avalonia window, decoded off the UI thread, with the same entry order as Windows, stops the port.

Explicitly outside v1: Susie plugins, WIC RAW/HEIC, video playback, task-tray resident mode, recycle bin, toasts, jump lists, file associations, printing, full-desktop span, WebView2 EPUB, Everything search, zone identifier / Mark of the Web, dockable panel layout, the full settings window, multi-layer effect profiles matching WPF shader output.

## Target shape

```
NeeView.Core                 net10.0
  Book, BookHub, page model, PageFramesMath
  Archive model (entries, tree, sort, password prompt state, playlist)
  Config + UserSetting schema + save/load
  Command table and gesture recognition on point sequences
  Jint host for non-UI script calls
  JobEngine, thumbnail requests, memory budget
  IArchiveEngine, IPageDecoder, IMediaSession, IUserDataPaths, ITrash

NeeView.Platform.Windows      net10.0-windows
  SevenZipSharp / 7z.dll, WIC + MagicScaler, PDFium Win32, WinRT PDF
  Susie host, Vlc.DotNet, CsWin32, notify icon, recycle bin, shell

NeeView.Platform.Desktop      net10.0
  PDFium (bblanchon Linux / macOS packages) via the existing PdfPdfium path
  Skia decode for jpeg, png, webp, gif, bmp, tiff, animated webp/gif
  In-process 7-Zip native library for rar / 7z / password / solid
  Managed ZipArchive kept as the zip/cbz fast path
  XDG and macOS path policy

NeeView.Windows               existing WPF app, references Core + Platform.Windows
NeeView.Desktop               Avalonia shell, references Core + Platform.Desktop
```

`Archive` subclasses stay the domain API (`FolderArchive`, `ZipArchive`, `SevenZipArchive`, `PdfPdfiumArchive`, `SusieArchive`, `MediaArchive`, `PlaylistArchive`). Platform code supplies the engines those types call. `PdfWinRTArchive` and `SusieArchive` register only on Windows. `ZipArchive` (managed) registers everywhere.

The page view does not get an XAML port. `ContentCanvas` / `PageFrames` are reimplemented as one Avalonia control. It consumes the same frame math and bitmaps: offset, scale, rotation, two-page spread, loupe crop. `PageFramesMath` moves to Core unchanged and keeps its tests.

Config objects stay the source of truth. The Avalonia settings UI is a thin editor over a handful of fields (view mode, read order, sort, scale mode, background). Unshown settings round-trip because the same classes deserialize `UserSetting.json`.

## Platform seams

| Seam | Windows, unchanged | Linux and macOS |
| --- | --- | --- |
| Zip / CBZ | Managed `ZipArchive` | Same |
| RAR, 7z, LZH, password, solid | SevenZipSharp + `7z.dll` (MTA dispose stays) | In-process 7-Zip shared library. No per-page process spawn. SharpCompress is not the RAR plan: RAR5 and solid 7z are the comic cases, and password support is already specified as 7z-only. |
| PDF | Pdfium and WinRT, as today | `bblanchon.PDFium` for the RID, rendered to a bitmap through the Pdfium archive. Drop the PdfiumViewer.Updated UI dependency on this path. |
| Still images | WIC + MagicScaler + bundled libwebp | SkiaSharp decode and thumbnail scale. sRGB is the default. Embedded ICC matching WIC is a known gap, not a v1 promise. |
| SVG | SharpVectors (WPF) | Svg.Skia, bitmap into the same page source |
| Animated GIF / WebP | AnimatedImage.Wpf | Skia codec frames into the existing animated page types |
| Effects | WPF `.ps` shaders and Blend effects | v1 ships nearest-neighbor view with effects off. A later Skia color-filter set covers HSV, levels, and colorize. Do not promise pixel-identical shader output. |
| Video | Vlc.DotNet.Wpf + MediaInfo.dll | Deferred. A media book opens as a named placeholder, not a crash. Later: LibVLCSharp behind `IMediaSession`. |
| Susie | Existing AOT server | Unavailable. The host stays behind `OperatingSystem.IsWindows()`. |
| Scripts | Jint, full `nv.*` surface | Jint for book, config, command, and page accessors. Dialogs and `OpenMsPaint.nvjs` wait on the shell. External app is a configured command string. |
| Trash, tray, toast, associations | Existing shell calls | Not in v1. Delete is a normal delete with confirm. |
| Profile | Current NeeView profile location, overridable as today | `$XDG_CONFIG_HOME/NeeView` and `$XDG_DATA_HOME/NeeView` on Linux. `~/Library/Application Support/NeeView` on macOS. `Cache.db` stays beside data, not config. Windows absolute bookmark paths load and display; they do not get rewritten into Linux paths. |

Gesture recognition takes a sequence of points and a time base and returns a command id. WPF mouse events and Avalonia pointer events both feed that function. The recognizer does not reference `System.Windows`.

## Data compatibility

- Same `UserSetting.json` schema, including the atomic replace / flush behavior added for 46.0.
- Same SQLite files for history, bookmarks, and thumbnail cache. `System.Data.SQLite.Core` stays; native SQLite is bundled per RID. No migration to another engine in this port.
- A profile copied from Windows opens. Paths that cannot be resolved stay in the list as missing.
- Export / import of settings keeps working because it is a file copy of those same blobs.
- NTFS broken-link repair stays in the Windows platform assembly.

## Phases

### 0. Spike, one week, then stop or continue

Inventory `using System.Windows`, CsWin32, and `DllImport` under `NeeView/`. Build Core as an empty project. On Linux, open one CBZ through managed zip and one CBR through the native 7z library, decode page 0 with Skia, show it in a throwaway Avalonia window at 1:1 and at a 90-degree rotate. Record entry order against Windows NeeView on the same files.

Stop if random-access extract of a solid or password 7z cannot run in-process, or if the PDFium RID packages cannot render a page without the Win32 viewer package.

### 1. Core extraction, Windows still the only product

Move book, archive model, page model, frame math, config, save data, command table, and the non-UI Jint host into `NeeView.Core` (`net10.0`). Windows types stay in `NeeView.Platform.Windows`. The WPF app references both. Existing `NeeView.UnitTest` passes on Windows. Add Core tests that run with `dotnet test` and no display: entry sort, archive entry order for zip, frame math, `UserSetting.json` round-trip.

Acceptance: Windows zip installer and the unpackaged build behave as 46.3 on a smoke list (open CBZ, turn a page, bookmark, restart, bookmark still there). No Avalonia code in this phase.

### 2. Desktop engines

Implement `NeeView.Platform.Desktop`: Skia decoder, PDFium bitmap render, 7z native for rar/7z, SVG to bitmap. Register them from the Avalonia host. Windows does not load this assembly.

Acceptance on Linux CI, no display: given fixture archives, extracted bytes and page counts match fixtures checked in from the Windows engines. Fixtures are small files committed to the repo, not a network download.

### 3. Avalonia reading shell

One window. Canvas control over frame math. Keyboard page turn, drag, wheel scale, rotate, facing, RTL, fullscreen, loupe, nearest-neighbor. A single list panel for the current folder or archive, plus flat history and bookmarks. Mouse gestures for the page-turn commands. Load and save `UserSetting.json`.

Acceptance, manual, on a Linux Wayland session and on macOS: the v1 reading loop above, on a folder, a CBZ, a CBR, a password-protected 7z, and a text PDF. Slideshow advances and loops under the existing config flags that the UI does not have to expose.

### 4. Packages

Linux: self-contained `linux-x64` plus a Flatpak that bundles PDFium, Skia natives, and the 7z library. macOS: `osx-arm64` app bundle. Notarization is part of this phase because an unsigned dylib bundle is not a shippable macOS build. `osx-x64` waits until `osx-arm64` meets the v1 bar.

Windows packaging does not change. The Store build stays the WPF project.

## Tests that define done

- `NeeView.UnitTest` green on Windows after phase 1.
- Core tests green on `ubuntu-latest` with no UI.
- Fixture equality for zip entry order, 7z entry names, and one PDF page count.
- A written manual script for phase 3, checked once on Wayland and once on macOS, stored next to the fork README.
- No new Windows-only API inside `NeeView.Core`. A CI step greps Core for `System.Windows`, `Microsoft.Win32`, and CsWin32.

Visual polish, panel docking, and shader parity are not gated. They are a backlog after v1.

## Risks

- **Canvas, not codecs, is the schedule.** Decode libraries exist. The WPF page frame, loupe, and gesture code is the port. Phase 3 is the long phase. Do not start it before phase 1 has Windows tests green.
- **7z native on Linux and macOS.** SevenZipSharp is COM. The replacement must support random access, passwords, and solid archives, on an MTA-equivalent threading story. This is the phase 0 kill test.
- **RAR licensing.** Unpacking via 7-Zip's own RAR code is how NeeView works today. Keep that path. Do not add a separate unrar binary with a different license.
- **Two UIs.** After v1, bug fixes in view behavior land twice. The fork should refuse feature work in the Avalonia shell that the core cannot express. New view features go to Core plus both shells, or they wait.
- **Color and animation.** Skia will not match WIC color management or AnimatedImage frame timing. Call that out in the fork README so it is not filed as a book-order bug.
- **Memory.** Keep JobEngine and the existing preload / cache limits. A port that fully decodes the archive into bitmaps fails on the books this program exists to open.
- **macOS notarization and Gatekeeper.** Native PDFium and 7z dylibs inside the bundle are the packaging risk. Phase 4 does not "finish" on a local `dotnet publish`.
- **Upstream drift.** Track 46.x. Rebase the core extraction often. A long-lived fork of `MainWindow.xaml` will not merge, and it should not try.

## After v1, in order

1. Skia single-layer HSV, levels, colorize.
2. LibVLCSharp media books.
3. Settings pages beyond the reading fields, still bound to the same config classes.
4. Dockable bookshelf / playlist panels.
5. Trash (freedesktop spec on Linux, Finder on macOS) and a tray icon.
6. HEIC via the platform's existing codecs where the distro ships them. No bundled patent codecs.
7. Only then consider retiring WPF, and only if the Avalonia shell covers the settings and panel surface Windows users actually touch.
