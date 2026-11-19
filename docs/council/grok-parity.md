# Folio: a NeeView-parity viewer, planned from the feature ledger

Working name **Folio**. Reference is NeeView v46.3, commit `686a433` (Aug 2026), MIT, read-only tree at `ref/NeeView`. This plan treats feature parity as a checked-in ledger, not a slogan. Every command, setting section, panel, page mode, archive kind, Susie entry point, script member, and history/bookmark/playlist record has one owner crate and one priority. Architecture, the plugin ABI, and the roadmap fall out of that table.

Counts below were taken from that tree: 225 `*Command.cs` files under `NeeView/Command/Commands` (224 behaviours plus `None`), 18 `CommandGroup` values in `CommandElement.cs`, 7 `ArchiveType` values, 14 `EffectType` values, and the `Config` property tree in `NeeView/Config/Config.cs`.

## 1. Executive summary and decisions

Folio is a Rust workspace on GPUI Kit that opens a folder or archive as a book, shows one or two pages, and resumes where the reader left off. The first ship that may be called parity is the P0+P1 ledger, not a visual clone. P2 is the long tail of commands, script, and gestures. P3 is Windows-only behaviour we emulate, replace, or decline in writing.

**GPUI Kit, verified 2026-11-19.** `longbridge/gpui-kit` `main` is workspace version **0.10.0**. It pins `gpui-pre` and `gpui-pre-platform` at **exactly `0.3.12`**, with platform features `font-kit`, `x11`, `wayland`, and `runtime_shaders`. Optional `gpui-fast` is `0.1.17`. The kit re-exports GPUI, unstyled `gpui-base`, and styled `gpui-component`. Apache-2.0. The README documents AccessKit, headless UI tests, a serializable dock, virtual lists, and an optional QuickJS host (`gpui-shell`, `quickjs-jit`). A `gpui-webview` crate exists in the workspace. crates.io listed `gpui-kit` 0.10.0 around 2026-11-16; the usage snippet on the README still says `0.7`, so the Cargo pin is the fact to trust.

**Image path, verified for the GPUI family, assumed identical on 0.3.12.** `img()` accepts `ImageSource::Render(Arc<RenderImage>)` and uploads **BGRA8** through the sprite atlas (`docs.rs` `gpui-pre` 0.3.13 `img.rs`; Zed discussion #54236, Apr 2026). macOS can composite a `CVPixelBuffer` with `surface()` and skip the CPU. There is no verified public API on the 0.3.12 pin to import an arbitrary wgpu texture. PR #60573 (external compositor) is a proposal; merge into `0.3.12` was **not** verified. `runtime_shaders` is on the pin; whether an application can register its own WGSL from outside Zed is an assumption until a spike says so.

### Decisions

| Decision | Choice | Rejected | Why rejected |
| --- | --- | --- | --- |
| Parity definition | A ledger row per feature, with tier, owner, and a test id for every P0 and P1 row | "Implement the menus until it feels done" | 224 commands and ~50 config objects will be dropped or double-owned without a list |
| Command model | One data table: built-ins, clones `Name.N`, scripts `Script_*` | One Rust type per NeeView command | NeeView already clones commands (`CommandTable.CloneCommand`, `CommandNameSource` number suffix). Types cannot round-trip that |
| UI toolkit | `gpui-kit` 0.10.0, default GPUI pin, `gpui-fast` only after a frame-time spike | iced, egui, a GPUI git pin that floats | The brief requires GPUI Kit. A caret on `gpui-pre` is what kit issue #3156 forbids |
| Plugin ABI for formats | WASM Component Model (WIT) in-process, fuel-limited | `cdylib` as the default | No sandbox, no stable ABI, a bad plugin takes down the book |
| Susie | Windows-only out-of-process SPI host, P3, not the extension story | Reimplement Susie as the plugin system | `00IN`/`00AM` DLLs are 32-bit-era C, config dialogs need an HWND, and they cannot be the path for AVIF or glTF |
| Script | Own QuickJS host exposing the NeeView `CommandHost` shape | Put `.nvjs` on `gpui-shell` | Shell is a capability-gated UI extension host. The script manual is a frozen object graph (`Book`, `Config`, `Command`, panels) |
| Look | Themeable, not a WPF skin | Pixel-matching NeeView | The brief says so. Behaviour and key names stay |
| License of the app | MIT, clean-room | Copy C# into Rust, or call the port NeeView | MIT allows a derivative. A new name avoids impersonating neelabo's binary. Apache notices stay on GPUI |
| PDF and archives in-tree | zip, 7z, rar, pdf as built-in plugins that ship in the binary | Everything, including JPEG, behind WASM on day one | Cold-start and seek latency. The *interface* is the plugin interface; the implementation can be linked in |
| Video and 3D | A page kind that owns a render surface, not a bitmap | Decode every frame to BGRA and shove it through `img()` | Atlas upload per frame will miss the frame budget. Surface is a separate path |

## 2. Feature-parity inventory

### How to read a row

Tiers:

- **P0.** A folder or zip is a book. Page turn, one/two page, right-to-left, zoom and pan, stretch, resume the page. Missing any of these, it is not a viewer.
- **P1.** What a weekly NeeView user touches: panels, bookmarks, history policy, playlists, 7z/rar/pdf, filmstrip, slideshow, themes, search, keybindings, thumbnails.
- **P2.** The rest of the command table, mouse and touch gestures, effect stack, export, external apps, the script object graph, per-book policy.
- **P3.** Windows-coupled or superseded. Ship a compatibility shim, or write the decline into the ledger so it is not a silent gap.

Owners (crate short names; layout in section 3):

| Owner | Owns |
| --- | --- |
| `nv-core` | Book, page list, sort, frames, read order, end-of-book policy. No GPU, no files |
| `nv-archive` | Archive engines and the entry tree |
| `nv-decode` | Bitmap, SVG, animation, PDF render, media demux |
| `nv-render` | View transform, tiles, effects, color, the frame on screen |
| `nv-session` | History, bookmarks, playlists, quick access, book mementos, folder memory |
| `nv-command` | Command table, parameters, shortcuts, mouse sequences, touch, drag actions |
| `nv-script` | `.nvjs` host and the three book events |
| `nv-settings` | `Config` schema, JSON, migration, import |
| `nv-ui` | Window, panels, address bar, filmstrip, theme application |
| `nv-plugin` | WIT host, capability grants, Susie process |
| `nv-platform` | Files, trash, associations, clipboard, single-instance, print |

A feature has one owner. Callers go through that crate. `nv-ui` paints a panel; it does not own the bookmark tree.

The ledger file is `ledger/neeview-v46.3.toml`, one record per id. CI refuses a P0 or P1 row with an empty `tests` list, and refuses two owners. Ids are stable: `cmd.NextPage`, `cfg.Book.WideRatio`, `mode.PageMode.WidePage`, `api.Book.Path`.

```rust
struct ParityRow {
    id: &'static str,       // "cmd.NextPage"
    source: &'static str,   // path under ref/NeeView
    tier: Tier,
    owner: Owner,
    kind: Kind,             // Command, Setting, Panel, Mode, Archive, Script, Session, Gesture
}
```

### 2.1 Page, book, and frame modes

These are the state a book actually has. Commands only write them. Source: `NeeView/Book/`, `NeeView/Config/BookConfig.cs`, `NeeView/Config/BookSettingConfig.cs`.

| Id | Values (source) | Default in source | Tier | Owner |
| --- | --- | --- | --- | --- |
| `mode.PageMode` | `SinglePage`, `WidePage` (`Book/PageMode.cs`) | `SinglePage` | P0 | `nv-core` |
| `mode.PageReadOrder` | `RightToLeft`, `LeftToRight` (`Book/PageReadOrder.cs`). Sign is −1 for RTL | `RightToLeft` | P0 | `nv-core` |
| `mode.PageFrameOrientation` | `Horizontal`, `Vertical` (`Book/PageFrameOrientation.cs`) | `Horizontal` | P1 | `nv-core` |
| `mode.PageSortMode` | FileName, FileType, TimeStamp, Size, Entry, Random, each with a descending twin except Random (`Book/PageSortMode.cs`, 9 values) | `Entry` | P0 for Entry and FileName; P1 for the rest | `nv-core` |
| `mode.AutoRotate` | `None`, `Left`, `Right`, `ForcedLeft`, `ForcedRight`. Forced ignores content orientation. Angles ±90 (`ContentCanvas/AutoRotateType.cs`) | `None` | P1 | `nv-render` |
| `mode.PageStretchMode` | `None`, `Uniform`, `UniformToFill`, `UniformToSize`, `UniformToVertical`, `UniformToHorizontal` (`Book/PageStretchMode.cs`) | (view setting; commands set each one) | P0 for None and Uniform; P1 for the rest | `nv-render` |
| `mode.Background` | `Black`, `White`, `Auto`, `Check`, `CheckDark`, `Custom` (`ContentCanvas/BackgroundType.cs`) | — | P1; Black/White are P0 | `nv-render` |
| `mode.PageEndAction` | `None`, `NextBook`, `Loop`, `SeamlessLoop`, `Dialog` (`BookHub/PageEndAction.cs`) | `None` | P1; `NextBook` is the one people bind | `nv-core` |
| `mode.ArchiveEntryCollectionMode` | `CurrentDirectory`, `IncludeSubDirectories`, `IncludeSubArchives` (`Archiver/ArchiveEntryCollectionMode.cs`) | — | P1 | `nv-archive` |
| `mode.PageType` | `Folder`, `Archive`, `File`, `Empty` (`Page/PageType.cs`). A page can be a nested book | — | P0 | `nv-core` |
| `mode.WidePage` | `IsSupportedWidePage` (wide page counts as two in two-page mode), `IsSupportedDividePage` (split a wide page in one-page mode), `IsSupportedSingleFirstPage`, `IsSupportedSingleLastPage` | wide=true, divide=false, single first=false, single last=false | P0 for wide and divide; P1 for first/last | `nv-core` |
| `mode.Panorama` | `Book.IsPanorama` joins frames into one strip | false | P2 | `nv-core` |
| `mode.DummyPage` | `IsInsertDummyPage`, first/last flags, `DummyPageColor` | insert last=true, first=false, white | P1 | `nv-core` |
| `mode.BookSettingPolicy` | Per field: `Default`, `Continue`, `RestoreOrDefault`, `RestoreOrContinue`, `RestoreOrDefaultReset` (`BookSetting/BookSettingSelectMode.cs`). Page position uses only Default / RestoreOrDefault / RestoreOrDefaultReset | page `RestoreOrDefault`; most fields `RestoreOrDefault`; auto-rotate `RestoreOrContinue`; effect profile `Continue` | P1 | `nv-session` |

Book-level numbers that change layout, all on `BookConfig` unless noted, owner `nv-core`, tier P1 unless marked:

- `WideRatio` (1.0), `DividePageRate` (0.5), `WidePageStretch` default `UniformHeight`, `WidePageVerticalAlignment` default Center. P0 for the ratio test "is this page wide".
- `ContentsSpace` and `FrameSpace`, range −32..32, default −1 (meaning "use the theme default").
- `ExcludeRegexes` default `^__MACOSX$;^\.DS_Store$`. P0, or macOS zip junk becomes pages.
- `IsRecursiveFolder` on the book setting, plus `IsAutoRecursive`, `IsConfirmRecursive`. P1.
- `FolderSortOrder` (`First` by default): folders before or after files inside a book.
- `IsPrioritizeBookMove`, `IsPrioritizePageMove` (true), `IsReadyToPageMove`, `IsNotifyPageLoop`, `ResetNextBookPageMode` default `Continue`, `ResetPageWhenRandomSort`.
- `BookThumbnailRegex` default `^folder\.jpg$`, depth 2. P1, `nv-session` for the shelf thumbnail.
- `BaseScale` on `BookSettingConfig`, 0.1..2.0. P1, `nv-render`.
- `EffectProfileId` on the book setting. P2, `nv-render`.

Move semantics (commands in 2.2, implementation in `nv-core`):

- **Page step.** `NextPage` / `PrevPage` move by the frame (one page, or two). `NextOnePage` moves by a single page even in wide mode.
- **Scroll step.** `NextScrollPage` scrolls the current frame; only when the scroll range is exhausted does it change page. This is the webtoon path and is P0 for vertical books.
- **Size step.** `NextSizePage` jumps by a configured page count.
- **Folder step.** `NextFolderPage` moves to the next directory boundary inside a recursive book.
- **History step.** `NextHistoryPage` walks the page-view recorder, which is separate from book history.
- NeeView pairs commands (`NextPage.PairPartner = "PrevPage"`). The ledger keeps the pair so a reversed binding still has one implementation.

`PageContentFactory.CreatePageContent` (`Page/PageContentFactory.cs`) is the decode dispatch. Folio keeps the same order:

1. Media archive → media page.
2. PDF archive → PDF page.
3. SVG extension → SVG page.
4. Media extension → media page.
5. Animated GIF / APNG / animated WebP if that flag is on.
6. Else bitmap.
7. A nested book entry → archive page (enter on open).
8. Otherwise a file or folder icon, unless "all files are images" is set.

### 2.2 Commands

Source of the group tag: `this.Group = TextResources.GetString("CommandGroup.…")` in each file. The enum is `CommandGroup` in `Command/CommandElement.cs`. `PrevPlaylist` subclasses `NextPlaylist` with direction −1 and does not repeat the attribute; it belongs to Playlist. `None` is the empty binding. Names below drop the `Command` suffix. The command **id** is that name, matching `CommandElementTools.CreateCommandName`.

98 of these construct a `CommandParameterSource`. Clones (`CopyToFolderAs.1`) carry their own parameter and their own shortcut. Import must round-trip `CommandCollection` mementos, including clones (`CommandTable.RestoreCommandCollection`).

P0 commands are the reading core. P1 are shelf, window, and the rest of sorting and stretch. Everything else in the table is P2 unless a row says P3. Owner is per group.

**File** (30), owner `nv-platform` for disk and clipboard, `nv-session` for history removal. P1: `LoadAs`, `ReLoad`, `Unload`, `OpenExplorer`, `CopyFile`, `DeleteFile`. P2: the rest. P3: `Print`.

`ClearHistory`, `ClearHistoryInPlace`, `CopyBook`, `CopyBookToFolderAs`, `CopyFile`, `CopyImage`, `CopyToFolderAs`, `CutBook`, `CutFile`, `DeleteBook`, `DeleteFile`, `ExportBookAs`, `ExportImage`, `ExportImageAs`, `LoadAs`, `LoadRecentBook`, `MoveBookToFolderAs`, `MoveToFolderAs`, `OpenBookExplorer`, `OpenBookExternalAppAs`, `OpenExplorer`, `OpenExternalApp`, `OpenExternalAppAs`, `Paste`, `Print`, `ReLoad`, `RemoveUnlinkedHistory`, `RenameBook`, `SelectArchiver`, `Unload`.

`OpenExplorer` on Linux and macOS opens the file manager and selects the file. That is P1 behaviour with a different owner call (`nv-platform`), not a missing command. `SelectArchiver` forces zip vs 7z vs Susie for one file. P2.

**BookMove** (10), owner `nv-core` for the move and `nv-session` for the history cursor. P0: `NextBook`, `PrevBook`, `MoveToParentBook`. P1: `MoveToChildBook`, `RandomBook`, `NextBookHistory`, `PrevBookHistory`, `NextHistory`, `PrevHistory`. P2: `ToggleBookLock`.

**BookOrder** (14), owner `nv-session` (this sorts the shelf, not the pages). P1. Keys are the `FolderOrder` enum: FileName, Path, FileType, TimeStamp, Size, EntryTime, Random, each with A/D except Random, plus `ToggleBookOrder`.

`SetBookOrderByEntryTimeA`, `SetBookOrderByEntryTimeD`, `SetBookOrderByFileNameA`, `SetBookOrderByFileNameD`, `SetBookOrderByFileTypeA`, `SetBookOrderByFileTypeD`, `SetBookOrderByPathA`, `SetBookOrderByPathD`, `SetBookOrderByRandom`, `SetBookOrderBySizeA`, `SetBookOrderBySizeD`, `SetBookOrderByTimeStampA`, `SetBookOrderByTimeStampD`, `ToggleBookOrder`.

**PageOrder** (10), owner `nv-core`. P0: `SetSortModeEntry`, `SetSortModeFileName`, `ToggleSortMode`. P1: the rest.

`SetSortModeEntry`, `SetSortModeEntryDescending`, `SetSortModeFileName`, `SetSortModeFileNameDescending`, `SetSortModeRandom`, `SetSortModeSize`, `SetSortModeSizeDescending`, `SetSortModeTimeStamp`, `SetSortModeTimeStampDescending`, `ToggleSortMode`.

Random sort stores `SortSeed` on the book memento so the order survives a restart. That field is part of the command, not a separate feature.

**PageSetting** (17), owner `nv-core`. P0: `SetPageModeOne`, `SetPageModeTwo`, `TogglePageMode`, `SetBookReadOrderLeft`, `SetBookReadOrderRight`, `ToggleBookReadOrder`, `ToggleIsSupportedWidePage`, `ToggleIsSupportedDividePage`. P1: orientation, single first/last, recursive, `SetDefaultPageSetting`, `TogglePageModeReverse`. P2: `ToggleIsPanorama`.

**Move** (16), owner `nv-core`. P0: `NextPage`, `PrevPage`, `FirstPage`, `LastPage`, `NextScrollPage`, `PrevScrollPage`, `NextOnePage`, `PrevOnePage`. P1: `JumpPage`, `NextFolderPage`, `PrevFolderPage`, `NextSizePage`, `PrevSizePage`, `NextHistoryPage`, `PrevHistoryPage`, `JumpRandomPage`.

`NextPage` default bindings in source: keys `Left,LeftClick`, touch `TouchL1,TouchL2`, mouse sequence `L`. Folio ships those defaults and lets the user replace them. Do not invent a different default and call it parity.

**ViewManipulation** (33), owner `nv-render` for the transform, `nv-core` for slideshow state. P0: `ViewScrollUp/Down/Left/Right`, `ViewScaleUp/Down`, `ViewReset`, `ViewScaleStretch`. P1: rotate left/right, flip toggles and the on/off pairs, base scale, `ViewScrollNTypeUp/Down`, `ToggleSlideShow`, loupe on/off/scale. P2: auto-scroll, hover-scroll, the four auto-rotate toggles, `ViewPresetScroll`, `ViewFlip*On/Off` as distinct from the toggles (they set an absolute value; keep both, because bindings differ).

**ImageScale** (10), owner `nv-render`. P0: `SetStretchModeNone`, `SetStretchModeUniform`, `ToggleStretchMode`. P1: `UniformToFill`, `UniformToSize`, `UniformToVertical`, `UniformToHorizontal`, `ToggleStretchModeReverse`, `ToggleStretchAllowScaleUp`, `ToggleStretchAllowScaleDown`.

**Effect** (15), owner `nv-render`. P1: the six `SetBackground*` commands and `ToggleBackground`. P2: `ToggleEffect`, `SetEffectProfile`, `MoveEffectProfile`, `ToggleGrid`, `ToggleTrim`, `ToggleCustomSize`, `ToggleNearestNeighbor`, `ToggleResizeFilter`.

**FilmStrip** (2), owner `nv-ui`. P1: `ToggleVisibleFilmStrip`, `ToggleHideFilmStrip`.

**Video** (3), owner `nv-decode`. P1: `ToggleMediaPlay`, `NextMediaPosition`, `PrevMediaPosition`. The position step is a parameter (`MoveMediaPageCommandParameter`).

**Playlist** (7, counting `PrevPlaylist`), owner `nv-session`. P1: `TogglePlaylistItem`, `NextPlaylistItem`, `PrevPlaylistItem`, `NextPlaylist`, `PrevPlaylist`. P2: `NextPlaylistItemInBook`, `PrevPlaylistItemInBook` (move inside the current book only).

**Bookmark** (2), owner `nv-session`. P0: `ToggleBookmark`. P1: `RegisterBookmark` (explicit folder pick).

**Panel** (17), owner `nv-ui`. P1, all of them. They are visibility and focus, not data:

`ToggleVisibleBookshelf`, `ToggleVisiblePageList`, `ToggleVisibleBookmarkList`, `ToggleVisibleHistoryList`, `ToggleVisiblePlaylist`, `ToggleVisibleFileInfo`, `ToggleVisibleNavigator`, `ToggleVisibleEffectInfo`, `ToggleVisibleFoldersTree`, `ToggleVisibleContentsTree`, `ToggleMainViewFloating`, `FocusMainView`, `FocusFolderSearchBox`, `FocusBookmarkList`, `FocusBookmarkSearchBox`, `FocusHistorySearchBox`, `FocusPageListSearchBox`.

**Window** (19), owner `nv-ui`, except `FocusNextApp` / `FocusPrevApp` which are `nv-platform`. P1: `ToggleFullScreen`, `SetFullScreen`, `CancelFullScreen`, `ToggleWindowMaximize`, `ToggleVisibleAddressBar`, `ToggleVisiblePageSlider`, `ToggleVisibleSideBar`, `ToggleHideMenu`, `ToggleHidePanel`, `ToggleHideLeftPanel`, `ToggleHideRightPanel`, `ShowHiddenPanels`. P2: `ToggleFullDesktop` (covers the desktop but is not the same as fullscreen; keep both), `ToggleTopmost`, `ToggleWindowMinimize`, `StretchWindow`, `ToggleHidePageSlider`, `ToggleHideFilmStrip` is FilmStrip not here. P3: `FocusNextApp`, `FocusPrevApp` (Windows focus order).

**Script** (2), owner `nv-script`. P2: `Script` (run a file) and `CancelScript`.

**Other** (17). Mixed owners. P1: `CloseApplication`, `SaveSetting`, `OpenOptionsWindow`. P2: `ReloadSetting`, `ExportBackup`, `ImportBackup`, `OpenConsole`, `OpenScriptsFolder`, `OpenSettingFilesFolder`, `OpenVersionWindow`, `HelpMainMenu`, `HelpCommandList`, `HelpScript`, `HelpSearchOption`, `OpenContextMenu`, `TogglePermitFile`. P3: `TouchEmulate`.

**None** (1), owner `nv-command`. The unbound slot. P0, because keybinding UI needs an empty target.

**Not in the 225 files, still commands.** User scripts become commands named `Script_` + filename (`ScriptCommand.Prefix`). Reserved event names: `Script_OnBookLoaded`, `Script_OnPageChanged`, `Script_OnPageEnd` (`Script/ScriptCommandSource.cs`). Clones use `CommandNameSource` (`Name` + number). The ledger has a pattern row for each, tier P2, owner `nv-command` for registration and `nv-script` for execution.

### 2.3 Settings

`Config` (`Config/Config.cs`) is one JSON object, `UserSetting.json`. Obsolete keys that import must still accept: `Pagemark` (alias of Playlist since v39), `Control` (dead since v46), `WindowTittle` (typo alias of `WindowTitle` since v39). Owner of the document is `nv-settings`. Each section's behaviour owner is below. Tier is the tier of the section; a section can contain a later field, noted inline.

| Section | Behaviour owner | Tier | Fields that define parity |
| --- | --- | --- | --- |
| `System` | `nv-platform` | P1 | language, file-association intent, update check. Registry clear is P3 |
| `StartUp` | `nv-ui` | P1 | restore last book, window placement. Multi-boot is P2 |
| `Performance` | `nv-core` for budgets, `nv-decode` for the limit | P0 | `CacheMemorySize` default **200 MB**, cap = max(RAM−2 GB, RAM/2), 2 GB hard cap on 32-bit (`PerformanceConfig.GetMaxCacheMemorySize`). `PreLoadSize` default **5**, minimum 1. `JobWorkerSize` default **4**, max = max(4, CPU count). `MaximumSize` default **4096×4096**, floor 1024. `IsLimitSourceSize`. `PreExtractSolidSize` default **1000 MB**. `IsLoadingPageVisible` |
| `Image.Standard` | `nv-decode` | P0 | extension set, animated GIF/PNG/WebP flags (all default true), `IsAllFileSupported`, `IsAspectRatioEnabled`, `UseWicInformation` (P3: WIC is Windows; Folio uses its own sniffer) |
| `Image.Svg` | `nv-decode` | P1 | extensions default `.svg` |
| `Image.IsMediaRepeat` | `nv-decode` | P1 | loop a video page |
| `Archive.Zip` | `nv-archive` | P0 | enabled, extensions `.zip`, encoding `Local` / `UTF8` / `Auto`, write access default off |
| `Archive.SevenZip` | `nv-archive` | P1 | extensions `.7z;.cb7;.cbr;.cbt;.cbz;.lzh;.rar;.zip`, dll paths (P3 as *paths*; the formats are P1) |
| `Archive.Pdf` | `nv-decode` | P1 | `.pdf`, render size default **1920×1080**, floor 256. WinRT vs Pdfium is P3 as a choice; Pdfium is the port |
| `Archive.Media` | `nv-decode` | P1 | extensions `.asf;.avi;.mp4;.mkv;.mov;.wmv`. `IsEnabled` means "a video is a book". `IsMediaPageEnabled` means "a video is a page inside a folder". `PageSeconds` 10, start delay 0.5, volume 0.5, mute, repeat, subtitle default, libVLC path (P3) |
| `Susie` | `nv-plugin` | P3 | `IsEnabled` default **false**, plugin folder, `IsFirstOrderSusieImage`, `IsFirstOrderSusieArchive` |
| `History` | `nv-session` | P1 | save on, keep folder status, keep search history, inner-archive history, UNC history, force update, entry page count, play-time threshold 10 s, limit size default −1 (unlimited), limit span, current-folder filter, auto cleanup, group-by, recent book count **10**, list style, search box. File path override |
| `PageViewRecorder` | `nv-session` | P2 | within-book page cursor history (`NextHistoryPage`) |
| `Bookmark` | `nv-session` | P0 for the tree, P1 for the rest | save, sync bookshelf on open, folder order, search subdirectories, item count, search box, file path |
| `Playlist` | `nv-session` | P1 | list style, group-by, current-book filter, first-in insertion, folder, current playlist. Files `Default.nvpls` and `Pagemark.nvpls` |
| `Window` | `nv-ui` | P1 | placement, fullscreen, topmost, tablet mode hooks (P3) |
| `Theme` | `nv-ui` | P1 | theme name. Format in section 7 |
| `Fonts` | `nv-ui` | P1 | UI font and size. View font is separate from the page bitmap |
| `Background` | `nv-render` | P1 | the `BackgroundType` plus custom color |
| `WindowTitle`, `PageTitle` | `nv-ui` | P2 | format strings |
| `AutoHide` | `nv-ui` | P1 | menu, panels, address bar, cursor |
| `Notice` | `nv-ui` | P2 | toast and message |
| `MenuBar` | `nv-ui` | P1 | visibility, custom menu tree (P2 for a user-edited menu) |
| `Slider` | `nv-ui` | P1 | page slider |
| `FilmStrip` | `nv-ui` | P1 | visibility, thumbnail size |
| `MainView` | `nv-ui` | P2 | floating main view |
| `Panels` | `nv-ui` | P1 | left/right dock, widths, auto-hide |
| `Bookshelf` | `nv-session` + `nv-ui` | P1 | subtree of `FolderListConfig`: style, order, search, exclude filter |
| `Information` | `nv-ui` | P1 | which `InformationKey` groups show |
| `Navigator` | `nv-ui` | P2 | thumbnail map of the current page |
| `PageList` | `nv-ui` | P1 | style, name format, sort |
| `Thumbnail` | `nv-session` | P1 | cache on, format JPEG, quality **80**, book capacity **200**, page capacity **100**, width **256** (range 64..512), SQLite path. Video thumbs depend on a Windows API in source; Folio uses the media plugin. P1 |
| `SlideShow` | `nv-core` | P1 | interval, loop, random |
| `EffectProfiles` | `nv-render` | P2 | named stacks of effect layers |
| `ImageEffect` | `nv-render` | P2 | enabled plus layers. Types in 2.6 |
| `ImageCustomSize`, `ImageTrim`, `ImageDotKeep`, `ImageGrid`, `ImageResizeFilter` | `nv-render` | P2 | pixel-art nearest, trim, grid overlay, resize kernel |
| `View` | `nv-render` | P0 | stretch, allow scale up/down, origin (`ViewOrigin`, `ViewHorizontalOrigin`, `ViewVerticalOrigin`), rotate, flip, scroll amount |
| `Mouse` | `nv-command` | P1 | wheel direction, inertia, long-press, gesture editor |
| `Touch` | `nv-command` | P2 | touch bindings. A trackpad pinch is P1 and shares the scale action |
| `Loupe` | `nv-render` | P2 | scale, follow |
| `Book` | `nv-core` | P0/P1 | section 2.1 |
| `BookSetting` | `nv-core` | P0 | the live book. `BookSettingDefault` is the template. P0 |
| `BookSettingPolicy` | `nv-session` | P1 | per-field restore policy, section 2.1 |
| `Command` | `nv-command` | P0 | the binding table, stored as a diff against defaults |
| `Script` | `nv-script` | P2 | folder enabled, error level, `OnBookLoaded` when a rename reload happens, SQLite exposed to scripts (P3: arbitrary SQL from a script is off unless the user turns it on) |
| `Print` | `nv-platform` | P3 | `PrintModelMemento` |

`nv-settings` owns the schema and the migration. It does not interpret `PageMode`.

### 2.4 Panels

Side panels are registered from `NeeView/SidePanels`. Each is a dockable, hideable, optionally floating surface (`LayoutPanelAccessor`: `IsSelected`, `IsVisible`, `IsFloating`, `Open`, `OpenDock`, `OpenFloat`, `Close`). Owner of the widget is `nv-ui`. Owner of the data is named in the row.

| Panel | Source | Data owner | Tier | What it shows |
| --- | --- | --- | --- | --- |
| Bookshelf | `SidePanels/Bookshelf` | `nv-session` | P1 | Folder tree plus list. Schemes `file:`, `root:`, `bookmark:`, `quickaccess:`, `script:` (`QueryPath.cs`). Styles `Normal`, `Content`, `Banner`, `Thumbnail` (`PanelListItemStyle`) |
| Page list | `SidePanels/PageList` | `nv-core` | P1 | Pages of the open book, search box, name format, contents tree for archives |
| Bookmark | `SidePanels/Bookmark` | `nv-session` | P1 | Folder tree of bookmark folders. Drag onto the shelf |
| History | `SidePanels/History` | `nv-session` | P1 | Books sorted by last access, search, remove unlinked |
| Playlist | `SidePanels/Playlist` | `nv-session` | P1 | Items of the current `.nvpls` |
| File information | `SidePanels/FileInfo` | `nv-decode` for metadata, `nv-ui` for the rows | P1 | Groups File, Image, Description, Origin, Camera, Advanced photo, GPS (`InformationKey`) |
| Navigator | `SidePanels/Navigate` | `nv-render` | P2 | Where the viewport sits on the page |
| Image effect | `SidePanels/ImageEffect` | `nv-render` | P2 | Layer list: enable, type, reorder, reset |
| Film strip | `Config/FilmStripConfig` plus the main view | `nv-ui` | P1 | Not a side panel. A strip of neighbour pages |
| Address bar | `AddressBar/` | `nv-ui` parses, `nv-session` resolves schemes | P1 | `QueryPath`, breadcrumb (`BreadcrumbBar/`) |
| Page slider | `Config/SliderConfig` | `nv-ui` | P1 | Scrub the book |
| Menu / sidebar | `MenuBar`, `PanelsConfig` | `nv-ui` | P1 | Auto-hide |

Quick access entries live under the bookshelf tree (`QuickAccess`, `quickaccess:`), not as their own panel. P1, `nv-session`.

Shelf sort is `FolderOrder` (13 values, `SidePanels/Bookshelf/FolderList/FolderOrder.cs`): FileName, Path, FileType, TimeStamp, Size, EntryTime, Random, and the descending twins. Page sort is the separate `PageSortMode`. The two enums are not the same; Path and EntryTime exist only on the shelf. The ledger must not merge them.

Search profiles: `BookSearchProfile` and `PageSearchProfile` under the bookshelf folder list, plus the help page `docs/en-us` search-options. P1 for substring and folder-recursive search. P2 for the full search grammar. Owner `nv-session`.

### 2.5 Archives

`ArchiveType` (`Archiver/ArchiveType.cs`):

| Type | Source | Formats (defaults) | Recursive entries | Tier | Owner |
| --- | --- | --- | --- | --- | --- |
| `FolderArchive` | `Archiver/FolderArchive.cs` | directories | yes | P0 | `nv-archive` |
| `ZipArchive` | `Archiver/ZipArchive.cs` | `.zip`, encoding Local/UTF-8/Auto, optional write (`ZipArchiveWriter`) | yes | P0 | `nv-archive` |
| `SevenZipArchive` | `Archiver/SevenZipArchive.cs` | `.7z .cb7 .cbr .cbt .cbz .lzh .rar .zip` via 7z.dll | yes | P1 | `nv-archive` |
| `PdfArchive` | `PdfPdfiumArchive` and `PdfWinRTArchive` | `.pdf`, render 1920×1080 | no | P1 | `nv-decode` |
| `MediaArchive` | `Archiver/MediaArchive.cs` | `.asf .avi .mp4 .mkv .mov .wmv` as a book of time slices, or as one page | no | P1 | `nv-decode` |
| `SusieArchive` | `Archiver/SusieArchive.cs` | whatever the SPI reports | yes | P3 | `nv-plugin` |
| `PlaylistArchive` | `Archiver/PlaylistArchive.cs` | `.nvpls` opened as a book | yes | P1 | `nv-session` |

Also in that folder, and part of parity: solid-archive pre-extract (`ArchivePreExtractor`, `PreExtractMemory`, budget `PreExtractSolidSize`), password keys (`ArchiveKey`, `ArchiveKeyCache`) P1, nested archives P1, temp extract with a name policy (`TempFileNamePolicy`) P1, zone identifier on extract (`ZoneIdentifier`) P3, entry sort (`EntrySort`) shared with page sort.

Image extensions the bitmap path knows without Susie (`Picture/PictureFileExtensionTools.cs`): BMP/DIB/RLE, GIF, ICO, JPEG family, PNG, TIFF, WDP/JXR, DDS, WebP. HEIC, AVIF, and JXL are **absent**. They are new plugins, not a parity gap. Animated GIF, APNG, and animated WebP are parity (`ImageStandardConfig`, flags default on). SVG is `.svg`.

`IsAllFileSupported` tries every file as a bitmap. P2. It is how some people open extension-less scans.

### 2.6 Effects, gestures, and input

Effect types (`NeeView/Effects/EffectType.cs`), all P2, owner `nv-render`: `None`, `Level`, `Hsv`, `ColorSelect`, `Colorize`, `Blur`, `Bloom`, `Monochrome`, `ColorTone`, `Sharpen`, `Embossed`, `Pixelate`, `Magnify`, `Ripple`, `Swirl`. Layers stack (`EffectLayerAccessor`: enable, type, move up/down, reset). Profiles are named presets (`EffectProfileCollection`). A book remembers `EffectProfileId`.

Drag actions (`MouseInput/DragActionTable.cs` plus `LoupeDragAction` and `HoverDragAction` in `DragActions/`), owner `nv-command` for the binding and `nv-render` for the transform. Categories: Scale, Angle, Flip, Point (`DragActionCategory`). Names: Angle, AngleSlider, Scale, ScaleSlider, BaseScale, BaseScaleSlider, FlipHorizontal, FlipVertical, Move, MoveScale, MarqueeZoom, WindowMove, Gesture, Loupe, Hover. P1 for Move, Scale, and Gesture. P2 for the rest. Mouse sequences are strings of directions (`MouseSequence`, default `L` on `NextPage`). Wheel is a binding source, not a separate command family (`MouseConfig`). Touch strings look like `TouchL1,TouchL2` (`TouchGesture`). P2, except pinch-to-scale on a trackpad, which is P1 and uses the Scale action.

### 2.7 Susie

Susie is off by default (`SusieConfig.IsEnabled`). Two plugin kinds, from the API version string (`NeeView.Susie/SusiePluginType.cs`): `00IN` image, `00AM` archive. The host talks to a 32-bit-oriented server process. The contract is `IRemoteSusiePlugin`:

- `Initialize`, `GetPlugin`, `SetPlugin`, `SetPluginOrder`
- `GetImagePlugin` / `GetArchivePlugin` given a path and a **2 KB header**, optional extension check, optional plugin name
- `GetImage` → bitmap, or null
- `GetArchiveEntries`, `ExtractArchiveEntry`, `ExtractArchiveEntryToFolder`
- `ShowConfigurationDlg(pluginName, hwnd)`

Per plugin the script sees (`SusiePluginAccessor`): name, path, API version, plugin version, type, detail text, has config dialog, enabled, cache enabled, pre-extract, extensions. The collection splits `INPlugins` and `AMPlugins`. Order matters: `IsFirstOrderSusieImage` and `IsFirstOrderSusieArchive` put Susie ahead of the built-in sniffer.

Tier P3, owner `nv-plugin`. The parity obligation is: a Windows user can point at a plugin folder and open a file their SPI already handled. It is not the extension mechanism for AVIF or glTF. Configuration dialogs need a Win32 HWND; on Linux and macOS the ledger row is "declined, with the reason", not a half implementation.

### 2.8 Script API

Engine in source is Jint (`Script/JavascriptEngine.cs`). Scripts are `.nvjs` files in the scripts folder. A file becomes a command. Three filenames are events, fired by `ScriptEventer`:

- `OnBookLoaded` when the page-frame box changes, skipped on a rename reload if `Script.OnBookLoadedWhenRenamed` is false
- `OnPageChanged` when the view page changes
- `OnPageEnd` with the direction as the argument

`CommandHost` (`Script/CommandHost.cs`) is the global. Members, all P2, owner `nv-script`, with the data owner in parentheses:

- Properties: `CurrentCommand`, `ScriptPath`, `Args`, `Values` (a shared dictionary), `Config` (the property map), `Command` (run any command by name), `Environment`, `Book`, `Bookshelf`, `PageList`, `Bookmark`, `Playlist`, `History`, `Information`, `Effect`, `Navigator`, `ExternalAppCollection`, `DestinationFolderCollection`, `SusiePluginCollection`, `MainView`, `Window`, `ImageEffect`. `Debug` is debug-only. `Pagemark` throws, and names `Playlist` as the replacement.
- Methods: `ShowMessage`, `ShowToast`, `ShowDialog(title, message, commands)`, `ShowInputDialog`, `CopyFile`, `MoveFile`, `DeleteFile`, `OpenFileDialog`, `OpenFolderDialog`.

`Book` (`BookAccessor`): `Path`, `Size`, `LastWriteTime`, `CreationTime`, `IsMedia`, `IsNew`, `IsBookmarked`, `Config`, `Pages`, `ViewPages`, `PageSize`, `ViewPageSize`, `Page(index)`, `ViewPage(index)`, `Wait()`. `Book.Config` is the book setting (`BookConfigAccessor`): read order, divide, single first/last, wide, recursive, sort, auto-rotate, base scale, effect profile.

`Page` (`PageAccessor`): `Index`, `Path`, `RawPath`, `Size`, times, `IsBook`, `GetMetaValue`, `GetMetaValueMap`, `Open`, `OpenAsBook`. `ViewPage`: `Width`, `Height`, `Player`, `GetPageAccessor`.

`Player` (`MediaPlayerAccessor`): disposed, duration, audio track, subtitle, volume, muted, repeat, position, playing, rate. Track list via `TrackCollectionAccessor`.

Panels share a shape: `Path` or search word, `Style`, `Items`, `SelectedItems`, and usually `FolderOrder` or `SortMode`. Bookshelf adds `MoveToParent`, `MoveToPrevious`, `MoveToNext`, `Wait`, history cursors, and a folder tree (`QuickAccessNode`, `DirectoryNode`, `BookmarkNode`, `Expand`). Bookmark adds `NewFolder`. Nodes (`NodeAccessor`): expanded, index, name, parent, children, value, `Add`, `Insert`, `Remove`, `MoveTo`.

`Command` (`CommandAccessor`): `Name`, `IsShowMessage`, `ShortCutKey`, `TouchGesture`, `MouseGesture`, `Parameter`, `Execute`, `Patch`. Patching a shortcut from a script is P2 and must write the same memento the options window writes.

`Environment`: NeeView path, user setting path, package type, release type, version, product version, revision, self-contained, OS version, user agent, date version. Folio fills these with its own version and refuses to pretend it is NeeView. Scripts that branch on `Environment.Version` get a documented `Environment.NeeViewCompat` string defaulting to `"46.3"`, so a script can ask what it was written against. That field is an addition; the ledger marks it `extra`.

`ExternalApp` and `DestinationFolder` collections: create, remove, and run. Copy/move page or book into a destination folder. P2, `nv-platform`.

`Window`: open, close, focus, rect, state. `MainView` can float. P2, `nv-ui`.

Error policy: `ScriptErrorLevel` on `ScriptConfig`. A script must not be able to block the UI thread past a cancel (`CancelScript`, and the token `CommandHost.SetCancellationToken` already threads through `Book` and `Bookshelf`).

Sample scripts in `SampleScripts/` (volume, slideshow speed, base scale, external paint, book events) are the compatibility fixtures. P2 exit criterion: those files run, unmodified, against the host, except `OpenMsPaint.nvjs` which is Windows-only and is a P3 fixture.

### 2.9 History, bookmarks, playlists, mementos

One record type does three jobs. `BookMemento` (`Book/BookMemento.cs`) stores path, current page, `PageMode`, read order, divide, single first, single last, wide, recursive, sort mode, sort seed, auto-rotate, base scale, effect profile id. History and bookmarks are collections of those records plus a timestamp or a folder tree. `BookMementoType` is `None`, `Bookmark`, or `History`.

`BookMementoBit` is the smaller set that folder policy filters: page, page mode, read order, divide, single first, single last, wide, recursive, sort. Auto-rotate, base scale, and effect are on the memento but not in that bitset. The policy object (`BookSettingPolicyConfig`) has one select mode per field, so the import must not collapse them to one switch.

Files (`SaveData/SaveDataProfile.cs`), owner `nv-session` for contents, `nv-settings` for the envelope:

| File | Role | Tier |
| --- | --- | --- |
| `UserSetting.json` | `Config` + command diff | P0 |
| `History.json` | book mementos, newest at the end (the collection is time-ascending because the tail updates most, `BookHistoryCollection`) | P1 |
| `Bookmark.json` | bookmark folder tree | P1 |
| `Pagemark.json` | obsolete; import into `Pagemark.nvpls` if present | P2 import, then stop writing it |
| `Foldres.json` | per-folder list state. The typo is the on-disk name | P1 import must use this spelling |
| `QuicAccess.json` | quick access. The typo is the on-disk name | P1 |
| `Playlists/*.nvpls` | playlist format name `NeeView.Playlist` version 2.0.1 (`Playlist/PlaylistSource.cs`), a list of paths | P1 |
| `Playlists/Default.nvpls`, `Pagemark.nvpls` | the two well-known lists | P1 |
| `Scripts/*.nvjs` | commands and events | P2 |
| `Themes/*.json` | user themes | P1 |
| thumbnail `*.db` | SQLite, JPEG blobs (`Database/ThumbnailCacheDatabase.cs`) | P1 |

History inclusion rules that change what gets saved: `HistoryEntryPageCount`, `HistoryEntryPlayTime` (10 s), `IsInnerArchiveHistoryEnabled`, `IsUncHistoryEnabled`, `LimitSize` (−1 unlimited), `LimitSpan`, `IsAutoCleanupEnabled`, `RecentBookCount` (10). P1. `IsKeepFolderStatus` remembers shelf position per folder. P1.

Bookmarks can nest. The script `BookmarkFolderNodeAccessor` can `Add` and `Insert`. Sync with the shelf when a book opens if `Bookmark.IsSyncBookshelfEnabled`. P1.

A playlist is both a panel and an archive (`PlaylistArchive`): open it and the items are the pages. P1.

### 2.10 Command-line and single instance

`App.Option.cs`, owner `nv-platform`, tier P1 unless noted:

`--help`, `--version`, `--setting <file>`, `--blank`, `--reset-placement`, `--new-window`, `--slideshow`, `--folderlist <path>`, `--language`, `--window normal|min|max|full|desktop`, `--script <file>`, `--tray` (P2), `--clear-registry` (P3), positional paths. `--new-window` goes through the existing process when one is running (`NeeLaboratory.Remote`). Folio uses a local socket for that, not a Windows-only pipe. P1.

### 2.11 Ledger coverage check

| Kind | Rows | P0 | P1 | P2 | P3 |
| --- | --- | --- | --- | --- | --- |
| Commands | 224 + None + clone pattern + script pattern | reading, bookmark toggle, quit, bindings | shelf, stretch rest, panels, fullscreen, backgrounds | effects, export, script, most file ops | print, touch emulate, focus-other-app |
| Modes | page, sort, stretch, background, end action, policy | page mode, order, entry sort, uniform | the rest of sort and stretch, end action, policy | panorama | — |
| Settings sections | 45 live + 3 obsolete aliases | performance, zip, view, book setting, commands | most | titles, effects, loupe, script | Susie, print, WIC, registry |
| Panels | 12 surfaces | — | shelf, pages, bookmark, history, playlist, info, filmstrip, address, slider | navigator, effect, floating view | — |
| Archives | 7 types | folder, zip | 7z/rar/lzh/cb*, pdf, media, playlist | write-into-zip | Susie, WinRT PDF, zone id |
| Script members | host + 20 accessor types | — | — | the graph in 2.8 | Susie dialogs, script SQLite |
| Session files | 10 names | user setting | history, bookmark, folder state, quick access, playlist, theme, thumb db | pagemark import, scripts | — |

No P0 row is owned by `nv-plugin` or `nv-script`. That is deliberate. The viewer works with plugins and scripts disabled.

## 3. Architecture

Workspace `folio/`. One binary `folio`. Crates match the owner column.

- `nv-core` — book and pages as ids. Sort, frames, end-of-book. Depends on nothing UI.
- `nv-archive` — entry trees, zip, 7z/rar, passwords, pre-extract.
- `nv-decode` — bitmap, SVG, animation, PDF render, media clocks. Calls `nv-plugin` for unknown types.
- `nv-render` — view state and tiles. The only crate that knows BGRA and atlas tile size.
- `nv-session` — mementos, history, bookmarks, playlists, quick access, folder memory, thumbnail index.
- `nv-command` — the table, parameters, gestures.
- `nv-script` — QuickJS, the host object, cancel.
- `nv-settings` — schema, load, save, import.
- `nv-ui` — GPUI Kit composition. Calls the others. Does not own their data.
- `nv-plugin` — WIT runtime and the Susie process.
- `nv-platform` — OS calls, behind a trait with a Linux, macOS, and Windows impl.
- `folio` — binary, CLI, single instance, logging.

Data model, data-oriented. A book is an id. Pages are parallel arrays, not objects:

- `entry_id`, `parent_entry`, `name`, `sort_key` (precomputed), `flags` (directory, book, wide, dummy), `kind` (the `PageContentFactory` order), `byte_len`, `mtime`
- decode slot: `generation`, `status` (empty, loading, ready, failed), `w`, `h`, `orientation`, cache key
- the visible frame is one or two page indices plus a sub-rect when a wide page is divided (`DividePageRate`)

The UI thread reads the frame and the view transform. Workers (default 4, cap = max(4, CPUs)) decode and extract. A generation counter drops a result that lost the page turn.

Memory, two budgets, both from `Performance`:

- Decoded bytes, default 200 MB to match NeeView, user-raised. Evict furthest from the cursor first. Preload 5 ahead and 1 behind.
- Pre-extract of solid archives, default 1000 MB, separate counter so a solid 7z cannot eat the bitmap cache.
- GPU tiles are not in the 200 MB. Budget 256 MB of tile uploads, evict with the decoded entry. Assumption: the atlas does not give us a way to account its own memory, so Folio counts what it uploads.
- Thumbnails: 256 px JPEG q80, 200 book thumbs and 100 page thumbs resident, the rest in SQLite.

IO. Archive reads are ranged. Zip and 7z seek to a central-directory entry; they do not unpack the book to disk unless the codec cannot stream (some RAR solid blocks, Susie). Temp files live in a Folio cache dir and are deleted on close. Password prompts are a UI request, not a decode-thread block (`ArchiveKeyCache`).

## 4. Rendering on GPUI

The page view is a custom element, not a gallery of `img()` widgets.

1. Decode to a tightly owned buffer (decoder-native layout).
2. For a page that fits in `MaximumSize` (default 4096), convert once to BGRA8 and upload as a `RenderImage`.
3. For a larger page, cut tiles of 512×512 with a 2 px halo. Upload the tiles that intersect the viewport plus one tile of margin. A 200 megapixel scan does not become one texture.
4. Zoom, rotate, and flip are a 2×3 on the element. They do not re-decode. `AutoRotate` and EXIF orientation compose into that matrix, once, in `nv-render`.
5. Stretch modes change the fit rectangle, not the texture. `UniformToFill` crops. `AllowScaleUp` / `AllowScaleDown` clamp it.
6. Two-page spreads are two tiles groups in one element, gap = `ContentsSpace`, order from `PageReadOrder`. A wide page with `IsSupportedWidePage` occupies both slots. A divided page shows `DividePageRate` of the width.
7. Color. Assume sRGB for JPEG, PNG, and GIF unless an ICC chunk is present. If present, convert to sRGB on the decode worker before upload. GPUI's color management of the atlas was not verified; Folio does not rely on it. Wide-gamut display output is an open question (section 12).
8. Effects that are color matrices (Level, HSV, colorize, monochrome, tone) run as a small CPU or WGSL pass into the uploaded buffer, cached by `(page, effect profile, generation)`. Blur, bloom, pixelate, magnify, ripple, and swirl are P2 and need a shader or a CPU fallback. Until `runtime_shaders` is proven callable, the fallback is CPU into the tile, which is acceptable at P2 and not acceptable for video.
9. Transitions. Page change is a cut in P0. A short slide is P2 and is a view-transform animation, not a second copy of the bitmap.
10. Filmstrip and shelf thumbs use the thumbnail cache, never the full tile set.
11. Loading page: a flat color (`Book.LoadingPageColor`, default `0xE0E0E0`) if `IsLoadingPageVisible`.

Where GPUI falls short:

- No verified zero-copy of a wgpu texture on the 0.3.12 pin except macOS `CVPixelBuffer`. Video and 3D therefore render into a BGRA buffer of the viewport size (not the source size) and upload that, until a spike finds a better path. Cap that path at the display refresh. Do not upload a 4K frame into the atlas 60 times a second if the view is 800 px wide; scale on the decode side.
- The atlas assigns a new image id when the buffer changes (discussion #54236). Folio keeps a stable `RenderImage` and replaces tiles in place if the API allows; if it does not, recycle ids by retaining the `Arc` and updating bytes. Spike this before writing the cache.
- Custom shaders are a feature flag, not a proven app API. P0 does not need them.
- IME is required for the address bar, rename, and search, not for the page. GPUI's input handler is the path (`handle_input` during paint). Wayland IME exists in this GPUI line (a 2026 fix turns IME off when there is no handler, which implies it is on when there is one).
- Multi-window is `open_window` plus the kit dock. Floating panels are extra windows. P2.
- AccessKit: the page element exposes an image role with the page name. Buttons and lists use the kit's roles. Do not invent a second accessibility tree.

HiDPI is GPUI's scale factor. Tile math is in physical pixels. The 256 px thumbnail is logical CSS pixels at 1× and physical at the scale factor, capped so a 2× display does not store 512 px thumbs unless the user raised `Thumbnail.ImageWidth`.

## 5. Plugin and mod system

**ABI.** WIT components, Wasmtime, one engine for the process. A format plugin exports `sniff(header: list<u8>) -> bool`, `list(archive) -> entries`, `open-entry -> stream`, and `decode-image -> frame` or `open-surface -> surface-id`. Fuel and a memory cap (default 256 MB per instance, separate from the bitmap cache). Epoch interruption so a plugin cannot ignore cancel.

Rejected: `cdylib` (no sandbox, ABI breaks every compiler bump), out-of-process for every JPEG (process spawn is slower than a page turn), `gpui-shell` JS for decoders (wrong language, no frame API).

**Capabilities**, granted per plugin in a manifest, default deny: read a path the host passes, write nowhere, network off, subprocess off. A video plugin that shells out to ffmpeg is an explicit grant, off by default, and the host passes a pipe, not a shell string.

**Versioning.** The WIT package is `folio:format@1.0.0`. Additive fields are minor. A removed function is a new major, and the host loads both. Plugins declare which major they implement.

**Distribution.** A directory of `.wasm` plus manifest. A small index file lists ids and versions. No central store in P1. Signed packages are P2.

**Built-ins** are Rust impls of the same trait, compiled in, so the WIT boundary is not on the JPEG path. The trait in Rust and the WIT interface are generated from one WIT file so they cannot drift.

**Surfaces.** A plugin may return `Frame::Bitmap` or `Frame::Surface { kind: Video | Gl }`. `nv-render` asks the surface for the current viewport-sized BGRA, or, when the spike says the pin can take a GPU handle, for that handle. 3D (glTF) is a surface with orbit input routed as a drag action, P3 for the format and P2 for the surface hook. GIF animation is a bitmap sequence inside `nv-decode`, not a surface, because NeeView already treats it as an animated image and the frame sizes match the page.

**UI mods** are a later, separate door: `gpui-shell` with an explicit capability to add a panel. They cannot replace a format plugin and cannot see the script host's `Values` dictionary unless the user links them. P3.

**Susie** is a second backend behind `nv-plugin`, Windows only, process-isolated, speaking `IRemoteSusiePlugin`. It does not implement WIT. The host adapts its bitmap and entry list into the same `Frame` and entry types.

## 6. Built-in formats

Ship in the binary, behind the plugin trait:

- JPEG, PNG, GIF, BMP, TIFF, WebP, ICO, DDS. Crates: `image` plus `zune-jpeg` if a spike shows it is faster. Animated GIF/APNG/WebP on.
- SVG via `resvg` (already in the GPUI Kit build).
- Zip via a Rust zip crate that honours `ZipEncoding.Local|UTF8|Auto`. Write support is P2 and stays off by default, matching `IsFileWriteAccessEnabled`.
- 7z, RAR, LZH, cb7, cbr, cbt, cbz via a bundled 7-Zip library or `sevenz-rust` plus `unrar` only if the license of the decoder is acceptable. The 7z.dll path setting becomes "use this external 7z binary" on all platforms, P2. Default is the bundled decoder.
- PDF via Pdfium, render size from config, default 1920×1080. Not WinRT.
- Media via a bundled demuxer (Symphonia for audio-in-video is not enough). FFmpeg libraries through the surface plugin, P1 for play/pause/seek, matching the three video commands. libVLC path remains an optional external decoder, P3.

Anything else (HEIC, AVIF, JXL, glTF) is a downloadable WIT plugin. The app advertises the gap in the file-type settings page instead of failing with a generic error.

## 7. Theming, commands, and scripting

**Theme.** NeeView theme files are JSON, `Format: "NeeView.Theme/1.0.0"`, optional `BasedOn` (`themes://DarkTheme.json` or a sibling file), and `Colors` whose keys are `Control.State.Attribute` with `#AARRGGBB` or a reference plus `/opacity` (`docs/en-us/theme.md`). Folio accepts that file as an import. Internally the theme is a GPUI Kit semantic theme (the kit already has a theme schema). A small map sends `Window.Background`, `Control.Accent`, and the rest onto kit tokens. Unmapped keys are kept and applied by Folio's own widgets (page background, filmstrip). Users theme Folio without a rebuild. P1.

**Layout.** Dock state (which panel, which side, width, floating) serializes with the kit's dock and is stored in `Window` / `Panels`, not in the theme file. Menu structure is a tree of command ids. P1 for show/hide. P2 for a user-reordered menu.

**Commands and bindings.** The command table is the only way to act. Menu, keys, mouse sequence, touch, drag, and script all resolve to an id. Defaults are the NeeView defaults, including `NextPage` = Left and left-click. A binding stores the parameter next to the key, so two clones of `CopyToFolderAs` can target two folders. P0 for keys. P1 for mouse sequences on the reading commands. P2 for the gesture editor and touch.

**Script.** Section 2.8. The host is QuickJS (or Boa if a spike shows QuickJS cannot see the host object cheaply; QuickJS is the preference because `gpui-shell` already builds it and the language is the one Jint users wrote against). Scripts do not get a raw `Config` object. They get the same property map NeeView's `PropertyMap` exposes, so unknown properties fail by name rather than by poking fields. Cancel is cooperative and also preemptive via the epoch.

## 8. Settings, persistence, migration

Folio writes its own directory (`~/.local/share/folio` on Linux, the platform equivalent elsewhere) in a versioned JSON envelope, `format: "folio.settings/1"`. It does not overwrite a NeeView profile.

Import is a command and a first-run prompt. It reads, from a directory the user picks:

- `UserSetting.json` into the schema, applying the obsolete aliases (`Pagemark`, `Control`, `WindowTittle`).
- `History.json`, `Bookmark.json`, `Foldres.json`, `QuicAccess.json` with those exact names.
- `Playlists/*.nvpls` at format 2.0.1. Newer minor versions load if the item list is still a path list. A major bump refuses the file with the version in the error.
- `Themes/*.json` including `BasedOn`.
- `Scripts/*.nvjs` copied, not rewritten.
- Thumbnail SQLite is **not** imported (different codec bytes). It rebuilds. P1, and the ledger says so.
- Command diffs, including clones and `Script_*` bindings.

`BookSettingPolicy` is imported field by field. A missing field gets the NeeView default for that field, not a global "restore".

Export writes a zip the import can read (`ExportBackup` / `ImportBackup`, P2).

Per-book memory stays in `History.json`'s memento, not in a sidecar next to the archive. That matches NeeView and keeps network shares free of write attempts. `IsUncHistoryEnabled` still applies.

Save is atomic (write temp, rename). A crash loses the last few seconds, not the file. History flushes on book close and every 30 s while a book is open.

## 9. Cross-platform

- **Packaging.** Linux: a deb and an rpm, plus a tarball. macOS: a signed app bundle when the project has a certificate; until then an unsigned bundle and a documented gatekeeper step. Windows: an MSI. No Store app in P1 (NeeView's Appx is P3).
- **File associations.** Register cbz, zip, rar, 7z, pdf, and the image extensions. The user can turn each off (`System`). P1.
- **Thumbnails for the file manager.** A small helper, separate process, P2. It uses the same thumbnail cache so the shelf and the file manager match.
- **Shell "open with".** P1 via associations. Explorer context-menu DLL is P3.
- **Wayland and X11.** Both are features of the pinned `gpui-pre-platform`. Test both. Wayland has no global coordinates: window placement restore uses the last size and a platform-specific position only when the compositor honours it. If it does not, restore size and accept the compositor's position. Fullscreen uses the kit's fullscreen, not a manual window-rect hack. `ToggleFullDesktop` (span all monitors) is P2 and on Wayland depends on the compositor; the ledger row says "best effort, verified on sway and KWin or marked unsupported".
- **HiDPI.** Section 4. Fractional scales (1.25, 1.5) round tiles to physical pixels and keep the view transform in logical pixels so a page does not shimmer while panning.
- **IME and clipboard.** Address bar and rename go through GPUI IME. `CopyImage` puts a PNG on the clipboard via `nv-platform`. P1.
- **Single instance.** A socket. A second launch with a path sends it to the first, unless `--new-window`. P1.
- **Trash.** `DeleteFile` moves to trash. Permanent delete is a separate, confirmed command.

## 10. Open-source practice

**License.** Clean-room. Contributors may read NeeView to learn behaviour and may not translate C# line by line into Rust. The app is MIT, Copyright the Folio authors, with a NOTICE that names NeeView and Ito Mitsuhiro as the behaviour reference, also MIT. GPUI Kit and GPUI stay Apache-2.0; their notices ship in the bundle. Decoder licenses (Pdfium, 7-Zip, FFmpeg build flags) are listed in `THIRDPARTY`. FFmpeg is built with flags that keep the binary GPL-free, or the media plugin is an optional download. That choice is made before the first release, not after.

**Governance.** Review is required for `nv-core`, `nv-plugin`, and `nv-settings`. A behaviour change that diverges from NeeView updates the ledger row in the same PR. A new format is a plugin unless it is in the P0/P1 built-in list.

**CI.** `cargo fmt`, `clippy -D warnings`, tests, and a ledger check (every P0/P1 id has a test attribute). Three OS targets. A WASM plugin smoke test loads a fixture component. No GPU required for `nv-core` tests.

**Tests.** Golden page lists: a zip, a nested zip, a solid 7z, a password zip, a cbz with `__MACOSX`, a right-to-left two-page book with a wide cover, a vertical scroll book. Compare entry order and frame breaks, not pixels, for logic. A small set of pixel goldens for stretch and two-page layout, 128 px, tolerance 0 so a color-matrix change is loud. Decoder fuzz on the zip and image sniffers (cargo-fuzz), 10 minutes a night, not on every PR. Script fixtures from `SampleScripts` that are platform-neutral.

**Benchmarks.** In CI, non-gating, recorded: list a 2,000-entry zip (budget 50 ms), decode a 24 MP JPEG from that zip to BGRA (budget 80 ms p95 on the reference machine, an 8-core desktop with SSD), turn a preloaded page (UI thread under 8 ms), shelf of 10,000 history rows scrolls without allocating per row (virtual list). Numbers are checked by a human when they regress more than 20%, not by a flaky hard fail.

**Performance budgets** (release build, 8-core, SSD, 1080p window):

| Action | Budget |
| --- | --- |
| Cold start to an empty window | 400 ms |
| Open a 2,000-page zip to first page shown | 300 ms, excluding a slow first JPEG |
| Preloaded page turn, UI thread | 8 ms |
| 24 MP JPEG inside a zip, to on-screen | 80 ms p95 |
| Pan a tiled image with tiles resident | 8 ms |
| Resident bitmap cache | the user's `CacheMemorySize`, default 200 MB |
| Thumbnail | 256 px JPEG q80 |

## 11. Roadmap

**Phase 0, spikes.** Exit: a note in the repo for each, pass or fail. (1) Upload a BGRA buffer every frame through `img()` on the 0.3.12 pin at 720p and 1080p. (2) Look for a public GPU-handle API; if absent, video is viewport-sized BGRA. (3) Try a custom shader via `runtime_shaders`. (4) Window on Wayland and X11, CJK in a text field, scale 1.5. (5) One WIT component that returns a 1×1 PNG.

**Phase 1, MVP, P0.** Folder and zip, page modes, RTL, scroll and page move, zoom, pan, uniform stretch, bookmark toggle, resume page, keys, the 200 MB cache, preload 5. Exit: P0 tests green on Linux Wayland, Linux X11, Windows, and macOS, and a 500-page cbz is readable.

**Phase 2, P1.** Shelf, panels, history, bookmark tree, playlists, 7z/rar/pdf, filmstrip, slideshow, themes, search, thumbnails, NeeView profile import, associations. Exit: a fixture profile opens the last book on the saved page, in the saved page mode.

**Phase 3, P2.** Full command table, gestures, effects, script host, export, external apps. Exit: the platform-neutral sample scripts run, and every P2 command id resolves.

**Phase 4, P3 and new formats.** Susie on Windows, print, then AVIF, JXL, and HEIC as WIT plugins. Exit: a plugin added without rebuilding Folio decodes a file.

The ledger tier is what a reviewer cites when a later-phase feature shows up early.

## 12. Risks and open questions

1. **Atlas upload cost.** If a new `RenderImage` is required per frame, video and smooth zoom-of-a-stream fail the 8 ms budget. Mitigation: Phase 0 spike, then viewport-sized frames, then a pin bump only when kit releases a snapshot that includes a GPU path. Rank: high.
2. **`gpui-pre` is a snapshot, not a promise.** Kit 0.10.0 pins `=0.3.12` because a caret already broke the component crate once. Folio pins the kit the same way and budgets a port week per kit minor. Rank: high.
3. **RAR and 7z licensing and solid archives.** A solid archive cannot seek. `PreExtractSolidSize` (1000 MB) is the mitigation; larger solids extract to disk and the user sees progress. Rank: medium.
4. **Script compatibility.** Jint and QuickJS differ on a few built-ins. The sample scripts are the suite; obscure scripts will break. `Environment.NeeViewCompat` does not make them identical. Rank: medium.
5. **Wayland fullscreen and restore.** Position restore may be ignored. Document it, do not fight the compositor. Rank: medium.
6. **Color management.** Converting to sRGB on decode is the plan. Output on a Display P3 screen was not verified in GPUI. Rank: medium, and an open question.
7. **Susie on non-Windows.** Declined. Some users will call that a parity miss. The ledger row is the answer. Rank: low for the project, high for those users.
8. **FFmpeg license.** If the only practical media stack forces GPL, media becomes an optional plugin with its own license file, and the core stays MIT. Open question to close before Phase 2.
9. **Thumbnail database format** across endianness and GPUs. Store pixels, not GPU blobs. Rank: low.
10. **Command parameter types** (about twenty `CommandParameter` classes under `Command/CommandParameters/`). The inventory names the commands that take one; the field-level schema of each parameter is still to be lifted into the ledger during Phase 1, before bindings are imported. Open question only in the sense that the work is queued, not that the design is undecided: each parameter is a serde struct with the NeeView JSON names.

Open, and blocking a spike rather than the design: whether `0.3.12` can update a `RenderImage` in place; whether `runtime_shaders` is app-callable; which 7z/RAR crate is license-clean.

## 13. Names

- **Folio.** A book as a collection of leaves. Short, and not a NeeView pun.
- **Quire.** The gathering of pages inside a binding. Accurate to the two-page frame, slightly obscure.
- **Spread.** What two-page mode is. Plain, and easy to search past.

Folio is the name the crates in this plan use. The ledger id prefix does not include the product name, so a rename does not touch the parity file.
