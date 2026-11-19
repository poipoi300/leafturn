# NeeView cross-platform port: plan

Author: design sub-agent (Sonnet 5.5, minimal-effort pass). The facts about NeeView's internals come from memory and are not yet verified against the repo. Phase 0 exists to verify them.

## 1. Goal and non-goals

**Goal.** Run NeeView on Linux (Wayland and X11) and macOS, and keep Windows working. The port should match the Windows version in core behavior: book/page model, archive browsing, thumbnails, page lists, bookmarks and history, key and mouse command mapping, and scripting. The Windows build must not regress.

**Non-goals for v1:**
- Susie plugins. They are Windows-only 32-bit DLLs.
- Explorer shell integration and the Store/MSIX packaging.
- Pixel-identical UI.

## 2. Starting facts to verify in Phase 0

NeeView is a C# / .NET 8 WPF app (neelabo/NeeView, MIT). The likely Windows couplings are:

| Area | Likely Windows dependency | Cross-platform direction |
|---|---|---|
| UI | WPF, XAML, custom controls, `Dispatcher`, `BitmapSource`, `DrawingVisual`, `FrameworkElement` layout | Avalonia 11 (closest XAML/MVVM match) |
| Image decode | WIC, `BitmapDecoder`, Magick.NET for some formats | SkiaSharp or ImageSharp for common formats, Magick.NET (it is cross-platform) for the long tail |
| Archives | 7-Zip native DLL via a wrapper, `System.IO.Compression` | SharpCompress, or 7z native per RID, plus `System.IO.Compression` for zip |
| PDF | `Windows.Data.Pdf` (WinRT) | PDFium via PdfiumViewer-style bindings, or MuPDF. Pick one per RID. |
| Video / animation | WPF `MediaElement`/`MediaPlayer` | LibVLCSharp or FFmpeg bindings. Animated GIF/APNG/WebP via Skia. |
| Shell | File associations, context menu, registry, jump list, taskbar progress, recycle bin, clipboard formats, `ShellExecute` | Per-platform `IPlatformServices` implementations. Many are optional. |
| Paths and IO | Drive letters, `\`, long-path hacks, case-insensitive assumptions, `FileSystemWatcher` quirks | `Path` APIs only, no string splitting on `\`, an explicit case-sensitivity policy |
| Scripting | JS engine (Jint, if present) and command API | Probably portable as is. Verify. |
| Settings | JSON/XML files, possibly registry, `%APPDATA%` | XDG, `~/Library/Application Support`, `%APPDATA%` behind one abstraction |
| Localization | `.resx` / `.restext` | Keep as is. Avalonia works with resx. |
| Input | WPF routed events, `Keyboard`/`Mouse` statics, touch/stylus, gesture recognition | Avalonia `PointerEvent`/`KeyEventArgs`, port the gesture recognizer |

## 3. Decision: how to port

Options considered:

1. **Avalonia UI, reuse the C# code base. Recommended.**
   - It is the nearest to WPF: XAML, bindings, styles and data templates mostly translate.
   - It keeps the existing domain logic (book, page, loader, cache, commands) and the Windows build.
   - It is mature on Linux and macOS, and it is the UI stack most WPF ports use.
2. Rewrite in Rust (Tauri, egui, iced). This is cleaner in the long run. It throws away years of behavior and edge-case fixes, and the cost is several times higher. Reject for v1.
3. Qt/QML via C++ or bindings. Another rewrite with no gain over Avalonia. Reject.
4. MAUI. Linux is unsupported. Reject.
5. Web (Electron or Tauri plus a TS front end). Image viewers need tight GPU and memory control, and a web layer is a poor fit. Reject.

**Hosting model.** Fork or upstream-contribute? Talk to the upstream author first. A long-lived fork needs a merge strategy for upstream's Windows releases. The preferred outcome is upstream accepting a `NeeView.Core` extraction and an Avalonia head. If upstream declines, keep the fork as a separate repository and use `git subtree` or a periodic rebase.

## 4. Target architecture

```
NeeView.Core            net8.0, no UI, no Windows APIs
  Book, Page, PageLoader, ArchiveProvider abstractions, cache, history/bookmarks model,
  command definitions, settings model, scripting host
NeeView.Platform.Abstractions
  IImageDecoder, IArchiveReader, IPdfRenderer, IVideoPlayer, IThumbnailProvider,
  IShellIntegration, IClipboard, ITrash, IPathProvider, IFileWatcher
NeeView.Platform.Windows  (existing WIC/WinRT/shell code, moved behind the interfaces)
NeeView.Platform.Unix     (Linux + macOS shared code, then small per-OS adapters)
NeeView.Ui.Wpf            existing app, kept working
NeeView.Ui.Avalonia       new head
```

Rules:
- `NeeView.Core` must not reference `PresentationCore`, `WindowsBase` or `System.Drawing`. A CI analyzer or banned-symbols file enforces this.
- Pixel buffers cross the boundary as an own `PageBitmap` type (size, stride, format, `ReadOnlyMemory<byte>`), not as `BitmapSource` or `SKBitmap`. Each UI head converts at the edge, and the Avalonia head can wrap it in a `WriteableBitmap`.
- All decode and IO run on worker threads. Only the UI head touches the UI thread.

## 5. Phases

### Phase 0: Audit and spike (2 to 3 weeks)
- Clone the repo and list every project, NuGet package and `Windows`-namespace reference. Produce a coupling matrix (file count per namespace: `System.Windows.*`, `Microsoft.Win32`, `Windows.*`, `System.Drawing`, P/Invoke).
- Run the existing test suite. Record what exists and what is missing.
- Spike A: open an image and a zip in a minimal Avalonia app on Linux and macOS. Measure decode time and memory against the WPF build on the same files.
- Spike B: render a very large image (for example 20000 x 20000) with tiling or downscaling. Confirm GPU memory behavior on Skia.
- Spike C: pick a PDF library and a video library. Confirm native binaries ship for linux-x64, linux-arm64, osx-arm64, osx-x64 and win-x64.
- **Exit criteria:** the coupling matrix is done and a go/no-go is written. The effort estimate is revised from the file counts.

### Phase 1: Core extraction (4 to 8 weeks, mostly refactoring)
- Create `NeeView.Core` and move the pure logic first (models, view-models without UI types, settings, commands, history, bookmarks).
- Introduce the abstractions in section 4. Move the existing Windows code behind them without changing behavior.
- Replace `BitmapSource` in the page pipeline with `PageBitmap`.
- Replace path string handling with `Path` APIs. Add tests with Unix-style paths, spaces, non-ASCII names and case-collision archives.
- **Gate:** the WPF build still passes all existing tests and a manual smoke test. Each step is a separately mergeable PR, so the Windows build ships throughout.

### Phase 2: Unix platform layer (3 to 5 weeks, parallel with Phase 3)
- Image decode: Skia and/or Magick.NET behind `IImageDecoder`. Build a format matrix (JPEG, PNG, GIF, WebP, AVIF, HEIC, JXL, BMP, TIFF, SVG, RAW). Mark gaps.
- Archives: zip, 7z, rar, tar.* behind `IArchiveReader`. Handle encoding of non-UTF-8 filenames in zip (common in Japanese archives, which is NeeView's main user base) and password prompts.
- PDF and video implementations.
- Trash via the freedesktop spec on Linux, `NSFileManager` on macOS. Clipboard, path provider, file watcher (inotify and FSEvents behave differently from Windows, so test debouncing).
- Thumbnails: own cache, with optional use of the freedesktop thumbnail spec.

### Phase 3: Avalonia head (8 to 14 weeks, the largest piece)
Order of work:
1. Main window, the page view with zoom/pan/rotate/flip, page modes (single, two-page, panorama), scroll behavior.
2. Input: key and mouse command mapping, mouse gestures, touch where Avalonia exposes it, wheel behavior per platform.
3. Side panels: folder list, page list, bookmarks, history, info, effect. Convert the custom docking system or replace it with a smaller one. This is likely the hardest UI piece and needs its own design spike.
4. Settings UI, command settings, and the theme system.
5. Slideshow, full-screen, always-on-top, multi-window, drag and drop of files and archives.
6. Menus (native menu on macOS), context menus, the title bar and window chrome per platform.
- Where a WPF feature has no Avalonia equivalent (for example `Adorner`, custom `Freezable` use, some `VisualBrush` effects), list it in an issue and choose rewrite, drop or defer.

### Phase 4: Platform integration and packaging (3 to 4 weeks)
- Linux: `.desktop` file and MIME associations, AppImage and Flatpak (portal-based file access), plus an AUR package for the maintainer's own machines. Test under Wayland and X11 on at least two compositors.
- macOS: signed and notarized `.app` and `.dmg`, document types, Retina and HiDPI, the system menu bar, trackpad gestures (pinch, smart zoom).
- Windows: keep the existing installer, Store and portable builds working. Add the Avalonia head as an option only after it reaches parity.
- Single-instance and command-line argument forwarding on each OS (named pipe or Unix socket).

### Phase 5: Hardening and release (3 to 4 weeks)
- Beta channel for Linux and macOS, with a known-gaps list.
- Performance pass: startup time, memory under a 10,000-page archive, scroll latency.
- Accessibility check (screen reader basics, high-DPI, keyboard-only use).
- Docs and a migration note for settings files.

**Rough total:** 5 to 8 months of focused effort for one developer, or 3 to 5 months for two. This is a guess. Phase 0 replaces it with a number grounded in the file counts.

## 6. Testing strategy

- **Unit tests** on `NeeView.Core` run on all three OSes in CI (GitHub Actions matrix: ubuntu, macos, windows).
- **Golden image tests:** decode a fixed corpus per format and compare to hashes (exact for lossless, perceptual threshold for lossy).
- **Archive corpus:** non-UTF-8 names, nested archives, encrypted archives, very large and corrupted archives, and zip bombs. The loader must fail safely with memory and time limits.
- **UI smoke tests** with Avalonia headless (`Avalonia.Headless`) for layout and command routing.
- **Real GUI testing** follows the user's rule: only in a private headless compositor (headless sway), never in the live session. Capture screenshots with `grim`. Audio tests use a null sink.
- **Parity checklist:** a table of every Windows command and setting, with a status column (done, partial, dropped) and an owner.
- **Security review** before release, covering archive extraction path traversal, untrusted image decoder inputs and the scripting host.

## 7. Key risks and mitigations

| Risk | Impact | Mitigation |
|---|---|---|
| Docking and panel system hard to port | Schedule | Early spike in Phase 0. Fall back to fixed panels for v1. |
| Large-image performance on Skia differs from WPF | Core experience | Spike B. Tile and downscale in the pipeline, not in the UI. |
| Native library matrix (PDF, video, 7z, HEIC) | Packaging pain | Prefer one library per feature that ships for all RIDs. Pin versions. Document licenses (several are GPL/LGPL). |
| Upstream divergence | Merge hell | Talk to upstream early. Keep Phase 1 changes small and behavior-preserving. |
| Windows regressions during refactor | Trust of existing users | Keep the WPF head in CI throughout. Run the Phase 1 gate after each PR. |
| Wayland quirks (window position, global shortcuts, fractional scaling) | Linux UX | Test on sway, GNOME and KDE. Document limits. |
| macOS signing and notarization | Release delay | Set up the Apple developer account and CI secrets in Phase 0, not at the end. |
| Licensing mix of dependencies | Distribution | Audit during Phase 0. Keep the app MIT-compatible, or document otherwise. |

## 8. Open questions for the user or upstream

1. Is the goal a long-lived fork for personal use (Linux first) or an upstream contribution? This changes Phase 1 sizing a lot.
2. Which platform comes first: Linux only, or Linux and macOS together?
3. Which features are must-haves? Suggested default: image and archive viewing, thumbnails, bookmarks and history, key mapping. Defer PDF, video and scripting if the schedule slips.
4. Is a different stack acceptable? Rust fits the user's preferences but costs much more. The plan assumes C# and Avalonia.

## 9. Immediate next steps

1. Clone neelabo/NeeView and run the Phase 0 audit script (grep for `System.Windows`, `Microsoft.Win32`, `Windows.`, `DllImport`, `LibraryImport`).
2. Write the coupling matrix and check it against section 2.
3. Build Spikes A to C on Linux in a private headless sway session.
4. Revise this plan with real numbers and decide go/no-go.
