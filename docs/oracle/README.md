# Behavioural oracle: capturing reference traces from NeeView 46.3

The fixture generator, PNG decoder and command replay are exercised by a synthetic sample. The
capture scripts still need their first NeeView 46.3 run on Windows in issue #19. Section 1 records
the findings from the pinned 46.3 source (`ref/NeeView`, commit `686a433`, fetched by
`scripts/fetch-neeview-ref.sh`) and the assumptions to verify in the guest.

## 1. Scope

This serves the spike F oracle criterion ("Reference traces captured for odd/even spreads, divide,
wide pages and rotation") and behavioural trace replay ("visible page IDs and halves, final
settings, exported files, screenshots where pixels matter"), tracked in #19 and #80. It defines:

- a disposable Windows VM and a hermetic way to launch NeeView 46.3 in it;
- the synthetic books a trace runs against;
- two input layers (commands, raw input) and what each proves;
- the trace format that a ledger row's `replay:<trace-id>` test ID resolves to;
- the initial list of traces.

### Verified from the 46.3 source

| Fact | Source |
| --- | --- |
| `NEEVIEW_PROFILE` (absolute, existing directory) relocates the application-data and user-data folders, so `UserSetting.json`, `History.json`, `Bookmark.json`, `Foldres.json`, `QuicAccess.json`, `Playlists\`, `Scripts\` and `Themes\` all live there. | `NeeView/System/Environment.cs:187-203`, `:212-233`, `:247-272`; `NeeView/SaveData/SaveDataProfile.cs` |
| Without it, the zip package keeps data in `<exe dir>\Profile`; installer and store packages use `%LOCALAPPDATA%` and Documents. | `NeeView/System/Environment.cs:224-233`, `:259-271`; `NeeView/AppSettings.cs:56-62` |
| `--setting <file>` moves only `UserSetting.json` and the file must exist. History, bookmarks and the rest still follow the profile folder. | `NeeView/App.Option.cs:53`, `:103-116`; `NeeView/SaveData/SaveDataProfile.cs` |
| Options: `--blank`, `--new-window on\|off`, `--window normal\|min\|max\|full\|desktop`, `--script <file>`, `--language`, `--folderlist`, `--slideshow`, `--reset-placement`. | `NeeView/App.Option.cs:47-84` |
| `--script` runs the file after start-up, before the `OnStartup` event script, with no arguments, whether or not the script folder is enabled. | `NeeView/System/AppSequence.cs:182-195`; `NeeView/Script/ScriptManager.cs:137-142` |
| A script runs on a worker thread; `sleep(ms)`, `log(obj)`, `system(file, args)`, `include(path)` and `nv` are the globals. `include` resolves relative to the including script and evaluates in the same engine. | `NeeView/Script/ScriptUnit.cs:23`; `NeeView/Script/JavascriptEngine.cs:39-43`, `:70-93`, `:191-199` |
| CLR interop is switched on (`AllowClr` with the `System.Diagnostics.Process` assembly; the SQLite assembly only when `Script.IsSQLiteEnabled`). Engine is Jint 4.9.3. | `NeeView/Script/JavascriptEngine.cs:26-35`; `NeeView/NeeView.csproj:44` |
| Upstream's own sample event script calls `System.IO.File.Exists`. | `SampleScripts/OnPageChanged.nvjs:14` |
| `nv.Book.ViewPages` returns pages only: `Index`, `Path`, `RawPath`, `Size`, times, `IsBook`, `Width`, `Height`, `Player`. **No page part.** | `NeeView/Script/BookAccessor.cs:60-67`; `NeeView/Script/PageAccessor.cs:18-39`; `NeeView/Script/ViewPageAccessor.cs:10-28` |
| The half is modelled as `PagePart` (`Right`, `Left`, `All`), computed from the page range and the direction; its text form is `L`, `R` or empty. | `NeeView/Book/PagePart.cs:7-13`, `:33-41`, `:47-56`; `NeeView/PageFrames/PageFrameElement.cs:47` |
| The window title format has `{Page}`, `{Part}`, `{EntryPath}`, `{Name}`, `{PageMax}`, `{ViewScale}`, `{Scale}` with suffixes `1`, `2`, `L`, `R`, and the OS window title is bound to it. | `NeeView/MainWindow/TitleStringFormatter.cs:11-36`, `:72-78`, `:140-158`; `NeeView/MainWindow/MainWindow.xaml:14`; `NeeView/Config/WindowTitleConfig.cs:10-11` |
| Export file names have the same `{Page}` and `{Part}` placeholders. The `ExportImage` command writes without a dialog when `ExportFolder` is set, uses `FileNameFormat1` for one content and `FileNameFormat2` for two in `View` mode, and can write PNG. | `NeeView/ExportImage/ExportFileNameFormat.cs:10-25`, `:72-78`, `:101-114`; `NeeView/ExportImage/ExportImageProcedure.cs:50`; `NeeView/ExportImage/ExportImageFileNamePolicy.cs:50-58`; `NeeView/Command/CommandParameters/ExportImageCommandParameter.cs:13-24` |
| `nv.Command.<Name>.Execute(args…)` returns `false` when the command cannot run; `Patch({...})` overrides parameters for that call only; `nv.Command["Name"]` is an indexer. | `NeeView/Script/CommandAccessor.cs:65-95`; `NeeView/Script/CommandAccessorMap.cs:39-50` |
| `nv.Command.LoadAs.Execute(path)` opens a book without a dialog. | `NeeView/Command/Commands/LoadAsCommand.cs:17-25` |
| `nv.Book.Wait()` awaits the stable view page. | `NeeView/Script/BookAccessor.cs:70-74`; `NeeView/BookOperation/BookOperation.cs:269-272`; `NeeView/MainView/PageFrameBoxPresenter.cs:423-446` |
| `ExportBackup` with a `FileName` parameter writes the backup without a dialog, after saving everything. The file filter names the extension `.nvzip`; the content is a ZIP. `SaveSetting` saves all files. | `NeeView/SaveData/ExportDataPresenter.cs:21-35`; `NeeView/SaveData/Exporter.cs:13-59`; `NeeView/Command/CommandParameters/ExportBackupCommandParameter.cs:11`; `NeeView/Command/Commands/SaveSettingCommand.cs:20` |
| Event scripts are files named `OnStartup`, `OnBookLoaded`, `OnPageChanged`, `OnPageEnd` (argument: direction) and `OnWindowStateChanged` in the script folder; they exist only when `Script.IsScriptFolderEnabled` is true (default false). | `NeeView/Script/ScriptCommandSource.cs:13-17`; `NeeView/Script/ScriptEventer.cs:43-73`; `NeeView/Script/ScriptCommandSourceMap.cs:15`; `NeeView/Config/ScriptConfig.cs:11` |
| A profile with no loaded settings shows a welcome dialog at first render; loading any `UserSetting.json` suppresses it. A `UserSetting.json` without `Format` fails to load. | `NeeView/MainWindow/MainWindow.xaml.cs:550`; `NeeView/SaveData/UserSettingValidator.cs:21`, `:29` |
| Random page order is reproducible from `Sort=Random Seed=<n>` in a history item's `Props`. | `NeeView/Book/BookMemento.cs:16-19`, `:149`, `:164`, `:217-220`, `:252-255`; `NeeView/BookHub/BookMementoTools.cs:97` |

### Assumed until run in the VM

1. Jint resolves `System.IO.File.AppendAllText`, `System.IO.Directory.GetFiles` and
   `System.IO.Path.GetFileName` the same way it resolves the sample's `System.IO.File.Exists`.
   This is the file channel for observations. If writes are blocked, the fallbacks in section 4.3
   still deliver page IDs and halves without any CLR call.
2. `nv.Book.Wait()` plus a 200 ms pad is a sufficient settle condition for a still image.
3. `ExportImage` in `View` mode renders rotation, flip and the visible half as shown on screen.
4. JavaScript object literals convert to the `IDictionary<string, object>` that `Patch` takes (the
   upstream manual shows `nv.Command.ViewRotateLeft.Patch({"Angle": 5}).Execute()`), and string
   values convert to enum parameters.
5. `nv.Config.<path> = value` works for every path the cases set, including `BookSettingDefault.*`
   and `WindowTitle.*`.
6. A hand-written seed `UserSetting.json` with `"Format": "NeeView/46.3.0"` loads cleanly. The
   real build number 46.3 writes is unknown here; the first run records it.
7. The custom title format with `|` separators survives the format parser unchanged.

## 2. VM recipe

1. **Guest.** Windows 11 Pro or Enterprise x64, 24H2, from the Microsoft evaluation ISO. Record
   the exact build (`winver`). 4 vCPU, 8 GiB RAM, one virtual display. Any hypervisor with
   snapshots works (Hyper-V, VirtualBox, QEMU/KVM).
2. **Display.** One monitor, 1920×1080, 100% scale (96 DPI), 60 Hz. Disable display scaling
   overrides and HDR. The capture script sets the NeeView window to 1280×800.
3. **Locale and time.** Display language, region format and system locale `en-US`; time zone
   `UTC`; automatic time zone off. Japanese file names need no locale change on NTFS. A legacy
   Shift-JIS ZIP case needs its own trace and is out of this first matrix.
4. **Accounts.** One local administrator account named `oracle`. No Microsoft account, no OneDrive.
5. **NeeView 46.3.** On the host, download the self-contained zip package for tag `46.3` from
   `https://github.com/neelabo/NeeView/releases` (not the `-fd` framework-dependent build, not the
   installer: the zip package keeps data beside the executable and needs no runtime install).
   Record the file name and SHA-256 in `oracle/packages.md`. Copy it into the guest through a
   read-only shared folder or an ISO as `C:\oracle\packages\NeeView46.3.zip` and extract to
   `C:\oracle\NeeView`. Do not redistribute the
   binary and do not commit it. Read `C:\oracle\NeeView\NeeView.settings.json` and confirm
   `PackageType` is `Zip` and `UseLocalApplicationData` is `false`; the capture script records
   `PackageType` and `Revision` in every trace.
6. **Tools.** `C:\oracle\tools\AutoHotkey64.exe` (AutoHotkey v2, exact version and SHA-256
   recorded) for the raw-input layer. Windows PowerShell 5.1 is enough for the host script.
7. **Repository content.** Copy `oracle/capture/` and `oracle/cases/` to `C:\oracle\capture`
   and `C:\oracle\cases`. Generate the synthetic fixtures directly on the Windows target volume
   (`C:\oracle\fixtures`, section 3) rather than copying a Linux-generated `folder/` tree onto
   NTFS, and verify them with `xtask oracle-verify-fixtures` before recording.
8. **Network.** Remove the virtual network adapter after provisioning. NeeView's update check and
   any telemetry of the guest never run.
9. **Snapshot.** Shut down and take the snapshot `oracle-46.3-clean`. Revert to it before every
   capture session and after any failed or interrupted run. Inside one session each trace still
   gets a fresh profile directory, so a session can capture several traces; never reuse a profile
   across traces unless the case says so (the resume and import cases do, explicitly).
10. **Getting traces out.** Copy `C:\oracle\out\<trace-id>\` to the host through the shared folder,
    then revert.

## 3. Synthetic books

Generate the books directly on the target capture volume (Windows PowerShell in the guest or a
volume with matching case sensitivity):

```text
cargo run --locked -p xtask -- oracle-fixtures
cargo run --locked -p xtask -- oracle-verify-fixtures fixtures/oracle
```

This creates `fixtures/oracle/`. An optional positional path selects a new output directory.
Keep the generated `manifest.json` byte for byte with the books. The manifest records the
Leafturn commit and the folder form reflects the filesystem's case sensitivity. To regenerate
the same manifest, use the recorded commit and the same filesystem case sensitivity. All images
are redistributable.

**Case-insensitive transfer hazard (`sort-corpus-16`).** On a case-sensitive Linux filesystem,
`folder/sort-corpus-16/` contains both `a1.png` and `A1.png` with different image bytes and
`manifest.json` records `omitted: []` with a 16-file `tree_sha256`. Copying that folder straight
onto case-insensitive Windows NTFS collapses `A1.png` onto `a1.png`, leaving 15 files whose
bytes disagree with the Linux manifest. Generating directly on NTFS omits `A1.png` cleanly and
records the matching 15-file `tree_sha256` and `omitted: ["A1.png"]` while both entries remain in
`zip/sort-corpus-16.zip`. Always build fixtures on the target volume or run
`xtask oracle-verify-fixtures` on the destination; `Invoke-OracleRun.ps1` also verifies every
referenced ZIP `sha256` and folder `tree_sha256` before launching NeeView.

### 3.1 Page images

Lossless PNG, 8-bit RGB, no ICC profile, no EXIF. Sizes: portrait 800×1200, landscape (wide)
1600×1200, short landscape 1200×800 (for auto-rotate cases).

Each image is two halves, split at the vertical centre line. Both halves carry the same page ID
and their own half bit, so any crop that shows half a page still decodes.

- **Background.** Left half `#C8DCFF` (light blue), right half `#FFDCC8` (light orange). A 4 px
  black border around the whole image.
- **Code strip.** Let `w` be the half width and `c = w / 16`. In each half, a row of 13 square
  cells of side `c`, starting `1.5c` from the half's left edge, vertically centred:
  - cell 0: start anchor, `#FF0000`;
  - cell 1: half bit, black `#000000` for the right half, white `#FFFFFF` for the left half;
  - cells 2–11: the page ID as 10 bits, most significant first, black = 1, white = 0;
  - cell 12: end anchor, `#0000FF`.
  One extra cell, `#00FF00`, sits directly above cell 0. It breaks mirror symmetry.
- **Human label.** Below the strip, the page ID as a large numeral and `L` or `R`, black, for
  people reading screenshots. The decoder ignores it.

Decoding a screenshot or exported view needs no OCR: find the red, green and blue anchors by
colour, read the cells between red and blue at their centres, threshold at 50% luminance. The
red→blue vector and the side the green cell sits on give the image transform. The decoder reports
`mirrored` (a horizontal reflection before rotation) and clockwise `rotation` in degrees rounded
to the nearest degree in `0..360`. In this representation a vertical flip is a horizontal
reflection followed by 180°. Two complementary strips on one page report `half: "whole"`.
`"left"` and `"right"` refer to the source pixels. With `c` = 25 px on a portrait page, the
strip stays decodable down to about 25% view scale.

The **page ID** is the fixture's own number for the image. It is unique inside a book, is written
in the manifest, and does not depend on sort order or file name.

### 3.2 Books

Every book exists as a folder under `fixtures/oracle/folder/` and as a ZIP under
`fixtures/oracle/zip/` (stored, no compression, UTF-8 name flag set, fixed timestamps
`2020-01-01T00:00:00Z`, entries written in the manifest's order) unless marked ZIP-only.

| Book | Content | Proves |
| --- | --- | --- |
| `even-10` | `001.png`–`010.png`, portrait, IDs 1–10 | even count in two-page mode |
| `odd-9` | `001.png`–`009.png`, portrait | odd count, last-page handling, dummy page |
| `wide-insert-12` | 12 pages; `005.png` and `008.png` are wide (1600×1200) | wide page as two, divide, halves |
| `wide-first-last-6` | `001.png` and `006.png` wide | single first and last page interplay with wide pages |
| `landscape-4` | four 1200×800 pages | auto-rotate left, right and forced |
| `jp-names-8` | `表紙.png`, `第１話.png`, `第２話.png`, `第10話.png`, `第2話.png`, `あとがき.png`, `ｶﾊﾞｰ.png`, `目次.png` | Japanese names, full-width and half-width digits and kana |
| `sort-corpus-16` | `1.png`, `01.png`, `001.png`, `2.png`, `10.png`, `a1.png`, `A1.png`, `a01.png`, `a2.png`, `a10.png`, `ａ１.png`, `page-2.png`, `page-10.png`, `page_2.png`, `b.PNG`, `b.png.png` (the case-insensitive folder form omits `A1.png`) | natural sort and its ties |
| `dup-names-4` (ZIP-only) | two members both named `001.png` (IDs 1 and 2), then `sub/001.png` (ID 3), then `002.png` (ID 4) | duplicate member names: listing, resume, bookmarks |
| `macosx-junk-5` (ZIP-only) | `001.png`–`003.png` plus `__MACOSX/._001.png` (junk bytes), `__MACOSX/001.png` (a valid page, ID 4), `.DS_Store` | default `ExcludeRegexes` |
| `nested-2x3` | `a/book.zip` and `b/book.zip`, each with `001.png`–`003.png` but different IDs | duplicate archive names, recursion, history keys |
| `subfolders-9` | `ch1/001–003.png`, `ch2/001–003.png`, `ch3/001–003.png` | recursive folder flag, folder-step commands, per-folder duplicate names |

### 3.3 Manifest

`fixtures/oracle/manifest.json`, generated with the books:

```json
{
  "schema": "leafturn.oracle.fixtures/1",
  "generator": "xtask oracle-fixtures <git sha>",
  "books": [
    {
      "name": "wide-insert-12",
      "forms": {
        "folder": { "path": "folder/wide-insert-12", "tree_sha256": "…" },
        "zip": { "path": "zip/wide-insert-12.zip", "sha256": "…" }
      },
      "pages": [
        { "id": 1, "entry": "001.png", "width": 800, "height": 1200, "sha256": "…" },
        { "id": 5, "entry": "005.png", "width": 1600, "height": 1200, "sha256": "…" }
      ]
    }
  ]
}
```

`tree_sha256` is the SHA-256 over the sorted `entry\0sha256\n` lines for the files physically
present in the folder, including the inner ZIPs in `nested-2x3`. For nested pages, `entry` joins
the inner archive path and the member path with `/`. `forms.folder.omitted` records any names
omitted from the folder form. `pages` follows archive order and includes both duplicate entries
in `dup-names-4`. A trace and its replay use the SHA-256 of the exact `manifest.json` bytes.

## 4. Capture mechanics

### 4.1 Hermetic launch

`oracle/capture/Invoke-OracleRun.ps1` does this for one case file:

1. Refuses to run if a `NeeView` process exists (a second launch would hand off to it).
2. Creates `C:\oracle\work\<trace-id>\profile`, copies `oracle/capture/seed-profile/` into it
   (a minimal `UserSetting.json`: splash off, window placement not restored, script folder on),
   then any `initial_profile` directory the case names. Copies that profile to the trace as
   `initial/`.
3. Writes `run.js` (the resolved steps) beside a copy of `driver.nvjs` and `observe.js`.
4. Sets `NEEVIEW_PROFILE` to the profile directory and starts

   ```text
   NeeView.exe --setting <profile>\UserSetting.json --new-window on --window normal --blank --script <work>\driver\driver.nvjs
   ```

   `NEEVIEW_PROFILE` is what makes the run hermetic; `--setting` is redundant with it and kept so
   a missing seed fails loudly. `--blank` stops the last book from opening. `--new-window on`
   keeps the process from joining another instance.
5. Polls the main window title every 25 ms and logs each distinct value with elapsed
   milliseconds.
6. Waits for the driver's `done.flag` and for the process to exit, copies the profile to the trace
   as `final/`, hashes everything and writes `trace.json`.

The driver finishes every run with `SaveSetting` and
`ExportBackup.Patch({FileName: "<out>\backup.nvzip"})`, then `CloseApplication`.

### 4.2 What a script can do

- **Drive:** `nv.Command.<Name>.Execute(...)`, `nv.Config.<path> = value`,
  `nv.Book.Config.<key> = value`, `nv.Window.Width/Height`.
- **Observe:** `nv.Book.Path`, `nv.Book.Pages`, `nv.Book.ViewPages` (index, path, original size),
  `nv.Book.Config` (page mode as `ViewPageSize`, read order, divide, single first/last, wide,
  recursive, sort, auto-rotate, base scale, effect profile).
- **Not observable from the script API:** the visible half, the view angle, flip, the view
  scale, the content direction. `nv.Window` has no title property.
- **Persist:** nothing in the `nv` API writes an arbitrary file. `log()` goes to the console
  window. `nv.Values` is an in-process dictionary shared between scripts. Files are written
  through CLR interop (`System.IO`, assumption 1).

### 4.3 Channels for page ID and half

Three channels, in this order of authority:

1. **Pixels (authoritative for "visible").** After each step the driver executes `ExportImage`
   in `View` mode as PNG into `shots/`. The offline decoder (section 3.1) yields, per visible
   content, the page ID, the half, rotation and flip. This is what the user sees and the only
   channel for rotation and flip. A replay compares decoded values, never raw pixels.
2. **Export file name (model value, no CLR needed).** The same export is named
   `s0007_1_p005R.png` (one content, right half) or `s0008_2_p007-p006.png` (two contents,
   physical left then right) by NeeView itself from `PagePart`. `{Page}` is the 1-based index in
   the current order, not the fixture page ID.
3. **Window title (model value, works in the raw-input layer).** The common setup sets the title
   format to `LT1|{Page}|{Part}|{EntryPath}|{PageMax}|{ViewScale:0.0000}` and the two-page form
   `LT2|{PageL}|{PartL}|{EntryPathL}|{PageR}|{PartR}|{EntryPathR}|{PageMax}|{ViewScale:0.0000}`.
   The host logs title changes, so half changes that fire no script event are still seen. The
   title is also the only source of the view scale.

If channels 2 or 3 disagree with channel 1, the trace keeps all three and gets a `notes` entry;
the disagreement is itself a finding about `PagePart` naming (it is a physical side: the part is
reversed when the direction is negative, `NeeView/Book/PagePart.cs:47-56`).

If CLR file writes turn out to be blocked, drop `observations.jsonl`: channels 2 and 3 need no
CLR call, and the settings observation moves to the final `UserSetting.json` and `History.json`.
The driver then needs a different completion signal (export a final marker shot).

## 5. Two input layers

**Command layer** (`"layer": "command"`). The driver executes `nv.Command.<Name>.Execute()` in
sequence and observes after each. This fixes the *reducer*: given state and a command, what is
visible next. It bypasses key bindings, gesture recognition and the input scheme, so it is
deterministic and is the layer most traces use.

**Raw-input layer** (`"layer": "raw"`). The driver only applies the setup, then waits. The host
runs an AutoHotkey v2 script that injects keys, mouse buttons, wheel notches and right-button
drag paths into the NeeView window. `OnPageChanged.nvjs` in the profile's script folder records
an observation per view change and the host logs titles. This fixes *recognition and binding*:
that `Left` or a left click or the gesture `L` means `NextPage` under the default table, where
the tap zones are, what the wheel does under each input scheme, how far a drag must travel to
count as a gesture. A reducer trace cannot prove any of that, and a raw trace is a poor way to
prove reducer rules because timing leaks in. Both are needed.

The AutoHotkey script must write `input-log.jsonl` (path passed as its first argument) with, per
injected event: sequence number, kind (`key`, `button`, `wheel`, `move`), key name or button,
wheel delta, position in client pixels of the main window, the delay it waited before the event,
and a `QueryPerformanceCounter` timestamp. Its header line records the AutoHotkey version, the
send mode (`SendMode "Event"`, fixed key and mouse delays), the window rectangle, the client
rectangle and the monitor DPI. Coordinates are client-relative so a replay can scale them. The
script itself is copied into the trace as `input.ahk`.

## 6. Trace format

One directory per trace: `oracle/traces/<trace-id>/`. A ledger test ID `replay:<trace-id>`
resolves to exactly `oracle/traces/<trace-id>/trace.json`.

```text
oracle/traces/<trace-id>/
  trace.json          metadata, steps, observations, hashes
  manifest.json       exact fixture manifest used during capture
  initial/            profile directory as launched (UserSetting.json, History.json, …)
  final/              profile directory after the run
  backup.nvzip        ExportBackup output of the final state
  shots/              exported views, one per step or event
  input.ahk           raw layer only
  input-log.jsonl     raw layer only
  decoded.json        added offline: per shot, the decoded page IDs, halves, rotation, flip
```

**Trace IDs** are lowercase ASCII, digits and hyphens: `<area>-<case>[-<variant>]`, for example
`spread-two-page-odd-rtl`. An ID names a behaviour, not a capture. It never contains the NeeView
version or a date, is never reused for a different behaviour, and is never renamed once a ledger
row cites it.

`trace.json` (shape; arrays shortened):

```json
{
  "schema": "leafturn.oracle.trace/1",
  "id": "divide-reverse-mid-page-rtl",
  "title": "Single-page mode with divide on: which half shows after reversing direction",
  "layer": "command",
  "reference": {
    "app": "NeeView",
    "version": "46.3",
    "commit": "686a43362dc4b3c9f2ea014240dbba2d0e9fbcaa",
    "package": { "file": "NeeView46.3.zip", "sha256": "…", "type": "Zip", "revision": "…" },
    "exe_sha256": "…"
  },
  "host": {
    "os": "Microsoft Windows 11 Pro 10.0.26100",
    "culture": "en-US",
    "ui_culture": "en-US",
    "timezone": "UTC",
    "display": { "width": 1920, "height": 1080, "refresh_hz": 60, "scale_percent": 100 }
  },
  "fixtures": { "manifest_sha256": "…", "books": ["wide-insert-12.zip"] },
  "capture": { "tool_sha256": { "driver.nvjs": "…" }, "case_sha256": "…" },
  "initial": {
    "dir": "initial",
    "files": { "UserSetting.json": "…" },
    "setup": [
      { "do": "window", "width": 1280, "height": 800 },
      { "do": "config", "path": "BookSettingDefault.IsSupportedDividePage", "value": true }
    ]
  },
  "steps": [
    {
      "phase": "steps",
      "n": 5,
      "input": { "do": "command", "name": "NextPage" },
      "executed": true,
      "error": null,
      "observe": {
        "book": "{fixtures}\\zip\\wide-insert-12.zip",
        "page_count": 12,
        "view": [
          { "index": 4, "path": "{fixtures}\\zip\\wide-insert-12.zip\\005.png", "raw_path": "{fixtures}\\zip\\wide-insert-12.zip\\005.png", "width": 1600, "height": 1200 }
        ],
        "setting": {
          "ViewPageSize": 1,
          "BookReadOrder": "RightToLeft",
          "IsSupportedDividePage": true,
          "IsSupportedSingleFirstPage": false,
          "IsSupportedSingleLastPage": false,
          "IsSupportedWidePage": true,
          "IsRecursiveFolder": false,
          "SortMode": "Entry",
          "AutoRotate": "None",
          "BaseScale": 1,
          "EffectProfileId": 0
        }
      },
      "shot": "s0005_1_p005R.png"
    }
  ],
  "events": [],
  "titles": [
    { "ms": 2140, "title": "LT1|5|R|005|12|0.6667" }
  ],
  "final": {
    "dir": "final",
    "files": { "UserSetting.json": "…", "History.json": "…" },
    "backup": "backup.nvzip",
    "backup_sha256": "…",
    "finish": []
  },
  "setup_log": [],
  "shots": { "s0005_1_p005R.png": "…" },
  "notes": []
}
```

Field rules:

- `steps[].input` is the case's step verbatim, so a replay feeds the same thing.
- `steps[].executed` is `Execute()`'s return value; `false` means NeeView refused the command in
  that state, which is an observation too. `error` holds a script exception text.
- The **settle condition** is fixed per schema version: `nv.Book.Wait()` then 200 ms (a step may
  raise the pad with `settle_ms`). A trace does not describe it per step.
- `observe.view[].index` is 0-based in the current page order. `raw_path` is `Page.EntryFullName`
  (`NeeView/Script/PageAccessor.cs:25`): the book path joined with the entry name, or the book
  path alone when the book is a media file (`NeeView/Page/Page.cs:87`). It identifies the visible
  page; it is not the saved resume position, and for a media book the entry name cannot be
  recovered from it.
- The saved resume position is the book-relative entry name (`Page.EntryName`,
  `NeeView/Book/Book.cs:262`). A replay reads it where NeeView wrote it: the `Page` value of the
  book's item in `final/History.json` (and of its node in `final/Bookmark.json`), and compares
  that with what Leafturn would save. It never derives it from `raw_path`.
- The fixture page ID, the half, rotation and flip come from `decoded.json`, keyed by shot name.
- `titles` are the model's own page number, part and scale; a replay may assert on them once the
  first capture shows they agree with the pixels.
- Paths are stored with `{fixtures}`, `{profile}` and `{out}` placeholders. `initial/` and
  `final/` files are raw and still contain machine paths; see redaction in section 9.
- Paired restart captures also record `initial.from_trace` (the seed trace ID) and
  `initial.from_trace_sha256` (the SHA-256 of the seed's `trace.json`); non-paired traces omit
  both fields.

A **case file** (`oracle/cases/<trace-id>.json`) is the authored input: `id`, `title`, `layer`,
`books` (`"<name>.zip"` or `"folder/<name>"`), optional `initial_profile` (static profile folder)
or `initial_profile_from` (paired restart seed trace ID whose verified `final/` profile becomes
this run's `initial/` profile), `setup` and `steps`. Step kinds: `command` (`name`, `args`,
`patch`), `config` (`path`, `value` on `nv.Config`), `book_config` (`key`, `value` on
`nv.Book.Config`), `window`, `sleep` (any step may set optional `settle_ms`). `oracle/cases/divide-reverse-mid-page-rtl.json`
is the worked example. Parity-defining defaults are never changed in the common setup: a case
that needs two-page mode sets it explicitly, so the trace shows it.

**Paired restart sessions.** Cases that test persistence across an application restart
(`divide-resume-right-half`, `policy-autorotate-restore-or-continue`,
`policy-page-mode-restore-or-default`, `policy-page-reset-last`, `policy-page-default`,
`history-wide-flag-roundtrip`) pair a `*-seed.json` case with the main case declaring
`"initial_profile_from": "<id>-seed"`. Run the seed case first with the same `-Fixtures` path,
then run the main case (optionally passing `-SeedTraceDir` if the seed trace lives outside
`-OutRoot`). `Invoke-OracleRun.ps1` verifies the seed trace's schema, manifest/executable hashes,
and `final/` file digests before copying `final/` verbatim into the main run's `initial/`,
making the main trace self-contained for replay. Note on flush timing: `SaveSetting` and
`ExportBackup` in `common-setup.json` run before `CloseApplication`, whereas NeeView flushes the
currently open book's final `BookMemento` to `History.json` inside `App.Terminate()` on exit
(`NeeView/App.xaml.cs:524,538`); `final/History.json` therefore carries the authoritative post-exit
state (copied by paired restarts), while `backup.nvzip` reflects the state saved prior to exit.

**Upstream `SetSortModeEntry` gate.** In NeeView 46.3, only `PlaylistArchive` receives
`PageSortModeClass.WithEntry`; both `ZipArchive` and `FolderArchive` receive
`PageSortModeClass.Normal` (`NeeView/Book/BookSourceFactory.cs:45-51`), so `SetSortModeEntry`
returns `executed: false` on ZIP and folder books. `sort-natural-corpus` and `sort-jp-names`
record that command refusal for each book, set `book_config` `SortMode = "Entry"`, then walk the
pages to observe the Entry order for both the ZIP and the folder.

## 7. Capture scripts

All under `oracle/capture/` (verified offline with simulated inputs; still awaiting their first
Windows VM run against NeeView 46.3):

| File | Role |
| --- | --- |
| `Invoke-OracleRun.ps1` | Host side: fresh profile, launch, title log, raw-input hand-off, trace assembly, path redaction. |
| `driver.nvjs` | Runs setup, steps and finish from `run.js`; one observation and one exported view per step. |
| `observe.js` | Shared helpers: observation, view export, file wait, line append. |
| `OnPageChanged.nvjs` | Raw layer: observation and view export on each view-page change. |
| `common-setup.json` | Steps every case gets: window size, animation off, machine-readable title, final save and backup. |
| `seed-profile/UserSetting.json` | The minimal initial settings file. |

Open **Windows PowerShell** in the guest. Start with the checked-in smoke case and the contents
copied in §2. Run the script via `-File` with absolute paths. The output and work directories for
this case must be fresh.

```powershell
powershell.exe -NoProfile -ExecutionPolicy Bypass -File C:\oracle\capture\Invoke-OracleRun.ps1 `
  -Case C:\oracle\cases\smoke-open-even.json `
  -NeeViewDir C:\oracle\NeeView -PackageFile C:\oracle\packages\NeeView46.3.zip `
  -Fixtures C:\oracle\fixtures -OutRoot C:\oracle\out -WorkRoot C:\oracle\work
```

After the smoke case, rerun the command with `-Case C:\oracle\cases\divide-reverse-mid-page-rtl.json`.
`Invoke-OracleRun.ps1` copies `manifest.json` into each trace output directory. Copy each output
directory to the Leafturn host and decode each capture from the repository checkout:

```text
cargo run --locked -p xtask -- oracle-decode <trace-directory> <trace-directory>/manifest.json
cargo run --locked -p xtask -- oracle-compare <run-1-dir> <run-2-dir> <run-1-dir>/manifest.json
cargo run --locked -p xtask -- oracle-check
```

The decoder verifies the manifest fingerprint and every PNG hash in `trace.json` before writing
`decoded.json`. It emits an array of visible pages per shot in physical screen order, with fields
`page_id`, `half`, `rotation` and `mirrored`. `oracle-compare` checks two consecutive command-layer
runs for repeatability across fingerprints, step observations, shot filenames, decoded pixels, and
normalized `History.json` and `UserSetting.json` inside `initial/` and `final/` (ignoring volatile
`titles` polling, `LastAccessTime`, and `WindowPlacement`).
`oracle-check` validates every authored case against the generated NeeView 46.3 schema, verifies
no synthetic or incomplete trace sits under `oracle/traces/`, confirms no ledger row cites an
uncaptured `replay:<trace-id>`, and prints the deterministic catalog fingerprint. Keep `trace.json`,
`manifest.json`, `decoded.json`, `shots/`, `initial/`, `final/` and `backup.nvzip` for replay. A failed capture keeps any `observations.jsonl` it wrote. Preserve it with the work and
output directories while diagnosing, then use fresh roots or revert the VM before retrying.

**First session checklist** (resolves the assumptions in section 1 before any trace is kept):

1. Run `smoke-open-even`. Confirm no dialog appears, the title log has an entry beginning
   `LT1|1||`, and `trace.json` records one executed step with a PNG in `shots/`.
2. Open `final/UserSetting.json`; record the `Format` string and put it in the seed.
3. Decode the shot and confirm page 1, `whole`, 0°, `mirrored: false`.
4. Run `divide-reverse-mid-page-rtl`; compare title part, file-name part and decoded half.
5. Record the outcome of each assumption in section 10 of this document, then start the matrix.

## 8. Initial trace matrix

All command layer unless marked **raw**. "2P" is two-page mode (`PageMode = WidePage`), "1P" is
single-page mode.

| Trace ID | Book | Proves |
| --- | --- | --- |
| `spread-two-page-even-rtl` | `even-10` | 2P pairing and physical order of each spread, right-to-left, start to end and back |
| `spread-two-page-even-ltr` | `even-10` | the same, left-to-right; physical sides swap, pairing does not |
| `spread-two-page-odd-rtl` | `odd-9` | 2P with an odd count: what the last spread is, and the dummy page defaults (`IsInsertDummyLastPage`) |
| `spread-two-page-odd-prev-from-end` | `odd-9` | pairing when walking backwards from `LastPage`; whether it matches the forward pairing |
| `spread-single-first` | `even-10` | `IsSupportedSingleFirstPage`: cover alone, pairing shifts by one |
| `spread-single-last` | `odd-9`, `even-10` | `IsSupportedSingleLastPage` with odd and even counts |
| `spread-wide-as-two` | `wide-insert-12` | 2P with `IsSupportedWidePage` on: a wide page shows alone and re-pairs its neighbours |
| `spread-wide-off` | `wide-insert-12` | the same book with the flag off: wide pages pair like any other |
| `spread-one-page-step` | `even-10` | `NextOnePage` and `PrevOnePage` in 2P: shift by one and the pairing afterwards |
| `divide-forward-rtl` | `wide-insert-12` | 1P with divide: half order on a wide page, right-to-left |
| `divide-forward-ltr` | `wide-insert-12` | the same, left-to-right |
| `divide-reverse-mid-page-rtl` | `wide-insert-12` | which half shows after reversing direction on the first and on the second half |
| `divide-jump-into-wide` | `wide-insert-12`, `wide-first-last-6` | `JumpPage`, `FirstPage`, `LastPage` landing on a wide page: which half |
| `divide-resume-right-half` | `wide-insert-12` | stop on the second half (`divide-resume-right-half-seed`), close, restart with `initial_profile_from`, reopen: half shown, and what `History.json` stored |
| `rotate-manual` | `even-10` | `ViewRotateLeft` and `ViewRotateRight` steps (default angle parameter), decoded rotation, whether it survives a page turn (`View.IsKeepAngle` default) |
| `rotate-auto-left-right` | `landscape-4`, `even-10` | `AutoRotate` `Left` and `Right`: decoded rotation of landscape and portrait pages |
| `rotate-auto-forced` | `landscape-4`, `even-10` | `ForcedLeft` and `ForcedRight` ignore content orientation |
| `policy-autorotate-restore-or-continue` | `even-10`, `odd-9` | default policy: set auto-rotate in book A, open new book B (continues), reopen A after changing it in B (restores) |
| `policy-effect-profile-continue` | `even-10`, `odd-9` | `EffectProfileId` default `Continue`: the value follows the reader into a book that has history |
| `policy-page-mode-restore-or-default` | `even-10`, `odd-9` | a field under `RestoreOrDefault`: new book gets `BookSettingDefault`, known book gets its own |
| `policy-page-reset-last` | `even-10` (ZIP + folder) | `BookSettingPolicy.Page = RestoreOrDefaultReset`: leave on the last page, reopen at the first; in 2P the last-but-one page also resets (`NeeView/Book/Book.cs:183-188`) |
| `policy-page-default` | `even-10` | `Page = Default`: reopen always starts at the first page |
| `history-wide-flag-roundtrip` | `wide-insert-12` | turn `IsSupportedWidePage` off for a book, exit, restart, reopen. `ToPropertiesString` omits the `IsWide` label when false and `ParseWithProperties` starts from `true` and only ever sets `true` (`NeeView/Book/BookMemento.cs:47`, `:137-140`, `:244-246`), so the source predicts the flag comes back **on**. The trace confirms or refutes that and records the stored `Props` |
| `history-order-on-disk` | three books | open A, B, C, exit: order of `Items` in `History.json` (the source saves newest first) |
| `sort-natural-corpus` | `sort-corpus-16` | page order under `FileName`, `FileNameDescending`, `Entry`, as folder and as ZIP; tie order between `1`, `01`, `001` and between `a1`, `A1`, `ａ１` |
| `sort-jp-names` | `jp-names-8` | order of Japanese names with full-width digits |
| `sort-random-seeded` | `even-10` | `initial_profile` with a history item `Props: "Sort=Random Seed=12345"`: the resulting order, twice |
| `archive-duplicate-members` | `dup-names-4` | how many pages, their order, which one a resume on `001.png` returns to, what a bookmark stores |
| `archive-macosx-excluded` | `macosx-junk-5` | default `ExcludeRegexes`: page count is 3 |
| `archive-nested-same-name` | `nested-2x3` | history and resume keys for two `book.zip` in sibling folders |
| `folder-recursive-step` | `subfolders-9` | `IsRecursiveFolder`, `NextFolderPage`, `PrevFolderPage` |
| `page-end-actions` | `even-10` | `NextPage` on the last page under each `PageEndAction`; `OnPageEnd` direction argument |
| `import-backup-twice` | `even-10`, `odd-9` | export a backup with history and a bookmark; in a fresh profile run `ImportBackup` (all sections `Import`) twice; diff `final/` after the first and second import |
| `input-default-bindings` (**raw**) | `even-10` | `Left`, `Right`, left click, wheel, `TouchL1`-zone click, gesture `L`/`R` under input scheme A, right-to-left |
| `input-scheme-b-c` (**raw**) | `even-10` | the wheel and click changes of schemes B and C (`NeeView/Command/CommandTable.cs:663-684`) |
| `input-ltr-pair-swap` (**raw**) | `even-10` | key and gesture swap of paired commands when the preset read order is left-to-right (`NeeView/Command/CommandTable.cs:686-699`) |
| `input-gesture-threshold` (**raw**) | `even-10` | right-drag distances just under and over the gesture minimum |

The spike F pass row needs the `spread-*`, `divide-*` and `rotate-*` groups. The `policy-*`,
`history-*` and `import-*` groups back the identity and settings decision.

Until the Windows captures exist, the resume cases are covered by source-derived tests of the
same names in `crates/lt-settings/tests/integration/reader_resume_cases.rs`
(`source_case_divide_resume_right_half`, `source_case_history_wide_flag_roundtrip`,
`source_case_policy_page_*` and `source_case_policy_autorotate_restore_or_continue`). Each states
what 46.3's source does and where Leafturn keeps state it loses. A captured trace replaces the
test's expectation, never its name (issue #80).

## 9. From trace to test

For command traces, `xtask::oracle::trace::Trace::parse` takes the trace JSON and manifest bytes.
Import the profile at `trace.initial().dir`, apply `trace.initial().setup`, and call
`trace.replay(&decoded, |input| …)` with the deserialized `decoded.json`. The callback applies the
input and returns its command result, settled reader state and visible pages. Replay stops on the
first difference, naming the 1-based step and field, such as `step 6: visible[0].half differs`.
Feature tests own the reader adapter and final-profile comparison. Raw-input replay needs its
own adapter.

[`oracle/samples/divide-reverse-mid-page-rtl`](../../oracle/samples/divide-reverse-mid-page-rtl/)
uses the checked-in case inputs, generated images and authored observations to exercise this
entry point. It is harness evidence. Ledger parity credit starts with a Windows capture and a
successful Leafturn replay.

1. **Replay harness.** A Leafturn test loads `trace.json`, checks the fixture manifest hash,
   imports `initial/` through the NeeView importer (so the importer is under test too), applies
   `initial.setup`, then feeds each `steps[].input`: command steps go to the command table by
   their upstream name; raw traces feed `input-log.jsonl` to the input recognisers with a virtual
   clock. After each step it compares Leafturn's visible page IDs, halves, rotation, flip and the
   per-book settings with `observe` and `decoded.json`. At the end it compares the exported state
   with `final/` field by field.
2. **Ledger.** The row's `tests` gains `replay:<trace-id>`. The ledger validator resolves it to
   `oracle/traces/<trace-id>/trace.json`. `status.behaviour_matches` is set only when the replay
   passes; `verified_on_platform` lists the lanes where it ran.
3. **Test names** state the behaviour: the Rust test for a trace is `replay_<id with underscores>`.

**Determinism rules.**

- Nothing compared depends on wall-clock time. `LastAccessTime`, `EntryTime` and title poll
  timestamps are order-only.
- Random sort is driven by a seeded `Props` (`Seed=`), never by `SetSortModeRandom` on a fresh
  book.
- Animations are off (`View.ScrollDuration`, `View.PageMoveDuration` = 0); window size, DPI,
  locale and time zone are pinned by the VM.
- A step's observation is taken only after the settle condition. A trace whose two consecutive
  captures differ is not committed; the difference is investigated first.
- Screenshots are compared through the decoder only. Raw pixel goldens are a renderer concern
  (PLAN §11), not an oracle one.

**Redaction.** Fixtures are synthetic, the account is `oracle`, and `trace.json` holds
placeholder paths, so a trace carries no personal data by construction. Before committing, grep
`initial/` and `final/` for the guest user name and machine name; `UserSetting.json` stores
window placement and may store paths (`StartUp.LastBookPath`, `Bookshelf` home). Paths under
`C:\oracle\` are acceptable and expected. A trace captured from a real user profile (not part of
this matrix) needs consent and path rewriting before it leaves the machine.

**When upstream releases 46.4 or later.** The parity target stays 46.3 until the ledger header
moves. To see what changed, capture the full matrix against the new package in a new snapshot
and store each result beside the pinned one as `trace@<version>.json`. Diff `steps[].observe`,
`decoded.json` and `final/` against the 46.3 trace. Always re-capture everything when any of
`NeeView/Book/`, `NeeView/BookHub/`, `NeeView/PageFrames/`, `NeeView/Command/`,
`NeeView/SaveData/`, `NeeView/Config/` or `NeeView/Script/` changed; the script API and file
formats carry the capture itself. `trace.json` is replaced only together with the ledger's
target version, in one reviewed change that lists every behavioural difference.

## 10. Blockers and open questions

**Blockers (real Windows capture still pending):**

- No Windows VM, no NeeView 46.3 binary: 0/25 real Windows traces exist under `oracle/traces/`
  (all 25 Issue #19 cases plus 6 paired restart seed cases are authored under `oracle/cases/` and
  offline-verified by `xtask oracle-check` and `oracle/tests/Invoke-OracleRun.Tests.ps1`). The
  spike F criterion "reference traces captured" is **not met**; Issue #19 remains open until two
  matching Windows runs per case are committed.
- No real 46.3 backup was available for the "one real backup imported" criterion.

**Open questions the first session must answer** (record the answers here):

1. Can a `.nvjs` write files through `System.IO`? (Reads are proven by an upstream sample.)
2. Does `OnPageChanged` fire when only the visible half of the same page changes?
   `ViewPageChanged` carries pages, not parts.
3. What order does `nv.Book.ViewPages` use in two-page mode (reading order or physical), and does
   it include dummy pages?
4. Is `nv.Book.Wait()` enough, or must the driver also wait for the page content to finish
   loading before exporting the view?
5. Does a `View`-mode export include rotation and flip, and only the selected frame?
6. What does `{Part}` print for a whole page (`All` maps to an empty string in the source) and
   for each side in each read order; do title, file name and pixels agree?
7. What `Format` string does 46.3 write, and does the hand-written seed load without the welcome
   dialog and without a migration?
8. Does `ExportBackup` or `CloseApplication` called from a script behave as from the menu (history
   flushed, no confirmation dialog)?
9. Does a script error surface as a blocking dialog under the default `Script.ErrorLevel`?
10. Does the predicted loss of `IsSupportedWidePage = false` across a restart actually happen
    (`history-wide-flag-roundtrip`)?

**Differences from the plan documents found while reading the source:**

- The script API cannot report the visible half; PLAN §3's "visible page IDs and halves" needs
  the title, file-name or pixel channel described above.
- Hermetic launch is `NEEVIEW_PROFILE`, not `--setting`: `--setting` leaves history, bookmarks and
  playlists in the default profile folder.
- The backup's default extension is `.nvzip`, and it never contains `Pagemark.json`
  (`NeeView/SaveData/Exporter.cs:20-59`).
- There are five event scripts; the initial parity seed inventory listed three.
- `History.json` is written newest first (`NeeView/BookHistory/BookHistoryCollection.cs:363`,
  `CreateMemento`), where the seed inventory §2.9 says newest last. `history-order-on-disk`
  settles it.
