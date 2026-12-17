# RFC 0001 · Native reader settings

Issue [#23](https://github.com/poipoi300/leafturn/issues/23) defines the first
native settings format. A sparse file must
preserve the values that Continue uses after a restart, even when the configured
defaults change.

## Version 1

`settings.toml` has an integer `schema_version = 1`. These tables use the
matching NeeView config names and case-sensitive enum spellings.

| Table | Meaning | `default_source` |
| --- | --- | --- |
| `BookSetting` | Values from the current or most recently opened book | `neeview-46.3-book-setting-config` |
| `BookSettingDefault` | Configured template for opening books | `neeview-46.3-book-setting-config` |
| `BookSettingPolicy` | Per-field source for a book being opened | `neeview-46.3-book-setting-policy-config` |
| `Book` | What a turn past either end of a book does | `neeview-46.3-book-config` |
| `View` | Rotation and flip preferences | `neeview-46.3-view-config` |
| `Theme` | Reader theme choice | `neeview-46.3-theme-config` |
| `Background` | Canvas behind the pages | `leafturn-1-background-config` |
| `Performance` | Whether a page with nothing to show gets a placeholder | `neeview-46.3-performance-config` |
| `Notice` | How that placeholder looks | `neeview-46.3-notice-config` |
| `History` | Whether reading memory is written | `neeview-46.3-history-config` |
| `FilmStrip` | The filmstrip's thumbnail size | `neeview-46.3-film-strip-config` |
| `Slider` | Whether the page slider shows and how it behaves | `neeview-46.3-slider-config` |
| `NestedArchive` | Opt-in ancestry and spool limits for nested books ([RFC 0161](0161-nested-archives.md)) | `leafturn-1-nested-archive-config` |
| `Loupe` | Magnifying glass magnification, pan, indicator and reset rules | `neeview-46.3-loupe-config` |
| `Mouse` | Long-press mouse button activation mode and delay | `neeview-46.3-mouse-config` |
| `EffectProfiles` | Effect profiles and their layers ([RFC 0178](0178-image-effects.md)) | `neeview-46.3-effect-profile-collection-config` |
| `Look` | Density and look pack | `leafturn-1-look-config` |
| `SlideShow` | Slideshow interval, boundary action, direction and interaction pause | `neeview-46.3-slide-show-config` |
| `Image.Standard` | Which animated image containers play | `neeview-46.3-image-standard-config` |

A missing table uses its version 1 source. Each present table names its source.
The writer includes all source declarations and writes only values that
differ from the table's baseline. The two book-value tables resolve omissions
independently, so changing the configured template cannot change the persisted
current values. The baselines come from the pinned NeeView 46.3 initializers
already modeled in `lt-core`. History's compact `Props` format and the command
binding presets have their own defaults.

The book-value keys are `PageMode`, `BookReadOrder`, `IsSupportedDividePage`,
`IsSupportedSingleFirstPage`, `IsSupportedSingleLastPage`, `IsSupportedWidePage`,
`IsRecursiveFolder`, `SortMode`, `AutoRotate`, `BaseScale` and `EffectProfileId`.
`BaseScale` must be finite and positive. The policy table has the same keys plus
`Page`, which accepts `Default`, `RestoreOrDefault` and
`RestoreOrDefaultReset`. Other policy fields also accept `Continue` and
`RestoreOrContinue`. Reading position belongs to per-book memory.
[RFC 0166](0166-book-policy-neeview-import.md) specifies the full per-field
transition/reopen contract and transactional NeeView 46.3 import into these
tables.

The optional `View` table added in [#30](https://github.com/poipoi300/leafturn/issues/30)
keeps version 1 files readable. `RotateCenter` and `FlipCenter` accept `View`,
`Target`, `Cursor` and `Auto`. `AutoRotatePolicy` accepts `FitToViewArea`,
`ToLandscape` and `ToPortrait`. `AngleFrequency` must be finite and non-negative,
with zero disabling snap. `IsKeepAngle`, `IsKeepAngleBooks`, `IsKeepFlip`,
`IsKeepFlipBooks`, `AllowFileContentAutoRotate` and `IsRotateStretchEnabled` are
booleans. The direction comes from the resolved `BookSetting.AutoRotate` value.

[#29](https://github.com/poipoi300/leafturn/issues/29) adds pan and zoom keys to
the same `View` table, again optional. `ScaleCenter` takes the same values as
`RotateCenter`. `IsKeepScale`, `IsKeepScaleBooks` and `IsKeepPageTransform` are
booleans. `ViewHorizontalOrigin` accepts `Center`, `Left`, `Right`,
`DirectionDependent`, `BindingDirectionDependent`, `CenterOrLeft`,
`CenterOrRight`, `CenterOrDirectionDependent` and
`CenterOrBindingDirectionDependent`. `ViewVerticalOrigin` accepts `Center`,
`Top`, `Bottom`, `DirectionDependent`, `CenterOrTop`, `CenterOrBottom` and
`CenterOrDirectionDependent`. `ViewOriginCenterRatio` must be finite and
positive. `MovementConstraint` accepts `None`, `LimitToScreen`,
`LockUntilResized` and `Snap`. `ScrollDuration` and `PageMoveDuration` are
finite, non-negative seconds, and `PageMoveType` accepts `Scroll` and `Fade`.
The baselines are NeeView 46.3's: the view centre, no retention,
`CenterOrDirectionDependent` on both axes, ratio 1, `LockUntilResized`, 0.2 s
scrolls and instant page changes.

[#93](https://github.com/poipoi300/leafturn/issues/93) adds the optional
`Theme` table, which also keeps version 1 files readable. `ThemeType` takes
`System`, `Light` or `Dark`, NeeView 46.3's spellings, and defaults to `Dark`
as upstream does. `System` follows the OS light or dark appearance while the
reader runs. NeeView's `DarkMonochrome`, `LightMonochrome`, `HighContrast`
and `Custom.<file>` values have no Leafturn theme yet, so they fail validation
like any other unknown value. `CustomThemeFolder` is an unknown key and
`PanelColor` a retired one. The reader writes the table when the toolbar
toggle or `T` selects one of the three themes. Safe mode and `--theme-file`
are session choices and are never written. A `--theme`, `--theme-file` or
`--safe-theme` argument overrides the saved value for that session.

[#90](https://github.com/poipoi300/leafturn/issues/90) adds the optional
`Background` table, which also keeps version 1 files readable.
`BackgroundType` takes NeeView 46.3's `Black` and `White` and Leafturn's
`Themed`, which paints the theme's viewer colour. `Themed` is the default
where upstream's is `Black`, so the table names a Leafturn baseline.
[#170](https://github.com/poipoi300/leafturn/issues/170) accepts NeeView's
`Check`, `CheckDark` and `Custom` as well. `view.background.set` and the
settings window write the table. Safe mode paints the themed canvas for its session without writing it.

[#94](https://github.com/poipoi300/leafturn/issues/94) accepts NeeView's
`Auto` and adds three Leafturn keys to the same table, all optional, so
version 1 files stay readable:

| Key | Value | Default | Meaning |
| --- | --- | --- | --- |
| `AutoIntensity` | float, 0 to 1 | `1.0` | How far `Auto` moves from the theme's canvas towards the page's colour, in OKLab |
| `BlackColor` | `#RRGGBB` | `#000000` | What `Black` paints |
| `WhiteColor` | `#RRGGBB` | `#FFFFFF` | What `White` paints |

A colour loads in either case and saves in upper case, so the default is left
out whatever case wrote it. Any other text, a short or long hex string, or an
alpha channel fails validation, and so does an intensity outside 0 to 1 or
not a number.

NeeView 46.3 takes the `Auto` colour from the top-left pixel of the first
pixels decoded for the first page of the frame on screen
(`MainViewViewModel.SelectedPage`, `PictureInfo.SetPixelInfo`,
`BitmapSourceExtension.GetOneColor`), made opaque. One corner pixel is
fragile on scans, so Leafturn reads a band just inside the outer edge of the
frame instead, from the coarsest pyramid level of the first pixels each page
arrives with. A single page gives all four sides. A facing pair gives the
sides away from the spine, in the order the pages are shown, and a divided
page leaves out its cut. The band skips the two outermost rings of a crop
nine or more coarse-level pixels across, one ring of a crop five to eight
across and none of a smaller one, so a thin scanner or crop edge does not
decide the colour. Each pixel weighs by its alpha, and when any pixel is at
least half opaque, fainter ones count for nothing. The colours fall into a
histogram of 16 levels per channel. The colour is the per-channel weighted
median of the densest neighbourhood of bins, and ties go to the first bin.
A frame whose border is wholly transparent keeps the theme's canvas. As in
NeeView, later decodes never replace the colour. Leafturn then moves `AutoIntensity` of the
way from the theme's canvas towards that colour. While the toolbar, the page list or the
loading icon drawn on the canvas would fall below their WCAG minimums (4.5:1
for text, 3:1 for indicators), it pulls the colour back along the same line to
the furthest one that keeps them. The colour reaches the screen once the page
has settled: at once when nothing moves, or when a slide or cross-fade ends,
so a move never changes the canvas under it and refinement never changes it at
all. Before the first page the theme's canvas shows, and a page without pixels
keeps the colour on screen, where NeeView paints black.

`Black` and `White` paint their colours exactly, with no clamp: the user chose
them, and a theme's load-time lint measures its status colours over pure black
and white only. The settings window edits all three keys, with dark presets
for `BlackColor` and light ones for `WhiteColor`.

`BlackColor` and `WhiteColor` are distinct from NeeView's
`Background.CustomBackground.Color`, which colours its `Custom` canvas along
with a brush type and an image file, and defaults to light grey.
[RFC 170](0170-canvases-look-packs-and-token-inspector.md) reads it as the
nested `Background.CustomBackground` table, and adds the optional `Look`
table.

[#89](https://github.com/poipoi300/leafturn/issues/89) adds the optional `Book`
table, which also keeps version 1 files readable. `PageEndAction` takes NeeView
46.3's `None`, `NextBook`, `Loop`, `SeamlessLoop` and `Dialog`, and defaults to
`None` as `BookConfig.PageEndAction` does, so the table writes nothing but its
source until the value changes. Only `None` has a behaviour so far: the reader
stays on the page and shows NeeView's "First page" or "Last page" notice for a
second. The other four are stored, and the reader treats them as `None` until
the bookshelf, loop and dialog work lands. The settings window does not list
the key until then, and the catalogue test names it as hidden with that
reason. Every other `Book` key is unknown to the native schema.

[#91](https://github.com/poipoi300/leafturn/issues/91) adds the optional
`Performance` and `Notice` tables, which also keep version 1 files readable.
`Performance.IsLoadingPageVisible` is a boolean and defaults to `true` as
`PerformanceConfig` does. `Notice.NowLoadingShowMessageStyle` takes NeeView
46.3's `ShowMessageStyle` spellings `None`, `Normal`, `NormalIconOnly`, `Tiny`
and `TinyIconOnly`, and defaults to `Normal`. Every other key of either table
is unknown to the native schema. Together they govern the "Loading page"
placeholder, which stands in for a page only while the reader has nothing to
draw at any level (no retained frame from the previous page, no preview and no
tile) and only once a 0.5 s grace period has passed. `IsLoadingPageVisible =
false`, or the style `None`, means the placeholder never appears. `Normal` and
`NormalIconOnly` centre it, with or without the words, and `Tiny` and
`TinyIconOnly` put it in the corner. The grace period is NeeView's: its
`NowLoadingView` starts the overlay's fade-in after 0.5 s, and the fade takes
another 0.5 s unless the OS asks for reduced motion. NeeView 46.3 reads
`IsLoadingPageVisible` nowhere, so Leafturn gives it this meaning: the
placeholder's off switch. The settings window lists both keys on the View page,
and an edit applies to every open reader at once. `--hide-page-loading` turns
the first key off for a session without saving it, and an edit replaces it.

[#46](https://github.com/poipoi300/leafturn/issues/46) adds the optional
`FilmStrip` table, which also keeps version 1 files readable. `ImageWidth` is
the side of the square each filmstrip thumbnail fits in, in logical pixels. It
defaults to NeeView 46.3's `96` and must be a number from 32 to 512, the range
NeeView's settings slider offers; anything else fails validation, where NeeView
raises a smaller value to 32 and accepts a larger typed one. An integer loads
like a float. NeeView retired `ThumbnailSize` in version 39 for `ImageWidth`
but still reads it, so this table does too: it loads as the whole number of
`ImageWidth`, as upstream's setter takes it, and then validates as that key
does. When a file names both keys, `ImageWidth` wins whatever their order. The
writer never writes `ThumbnailSize`. The settings window lists `ImageWidth` on
the View page in steps of 8 px, and an edit resizes every open strip. The
filmstrip's visibility and auto-hide (`IsEnabled`, `IsHideFilmStrip`) are
session state for now, and every other `FilmStrip` key
is unknown to the native schema. The thumbnails themselves are made at NeeView's
256 px and quality 80 and kept in a disposable cache in the profile's data
directory (`thumbnails/thumbnails-v1.sqlite`, beside `library.sqlite`), never
in an OS thumbnail store.

[#126](https://github.com/poipoi300/leafturn/issues/126) adds the optional
`Slider` table, which also keeps version 1 files readable. Its keys, types and
baselines are NeeView 46.3's `SliderConfig` initialisers:

| Key | Value | Default | Meaning |
| --- | --- | --- | --- |
| `IsEnabled` | boolean | `true` | Whether the page slider is shown |
| `Thickness` | float, 15 to 50 | `25.0` | The height of the slider's track in logical pixels |
| `SliderIndexLayout` | `None`, `Left`, `Right` | `Right` | Where the page number stands |
| `SliderDirection` | `LeftToRight`, `RightToLeft`, `SyncBookReadDirection` | `SyncBookReadDirection` | Which end of the track is the first page |
| `IsSyncPageMode` | boolean | `false` | Whether a drag moves in whole spreads while two pages show |
| `MouseWheelAction` | `MovePage`, `CommandDependent` | `MovePage` | What the wheel does over the slider |
| `IsSliderLinkedFilmStrip` | boolean | `true` | Whether, while the filmstrip is shown, a drag moves only the strip and the page changes when the pointer is let go |
| `IsHidePageSlider` | boolean | `false` | Whether the slider lies over the page and shows only when asked for |
| `IsHidePageSliderInAutoHideMode` | boolean | `true` | Whether it does so while the window is in auto-hide mode |
| `Opacity` | float, 0 to 1 | `1.0` | The opacity of the slider's background while it lies over the page |

The spellings are case-sensitive. A `Thickness` outside 15 to 50 or not a
number fails validation, where NeeView's setter clamps it. So does an
`Opacity` outside 0 to 1. A `Slider` table
written by the reader holds only the keys that differ, so a file that names
nothing but its source reads as the defaults.

`IsEnabled` is what `panel.page-slider.toggle` changes. The reader saves it
when the command runs, as the toolbar saves the theme, so the next window opens
as the last one left the slider and every open window follows. The other keys
are edited in the settings window's Slider page, and every open reader applies
an edit at once:

- `Thickness` sizes the bar. The bar is `Thickness + 11` px tall, which is the
  36 px it always was at the default, and the thumb scales with it
  (`Thickness × 14 / 25`), so the default draws as it did.
- `SliderIndexLayout` puts the "page / count" label before the track, after it
  or nowhere.
- `SliderDirection` is `PageSlider.UpdateIsSliderDirectionReversed`: the first
  page is at the left end for `LeftToRight`, at the right end for
  `RightToLeft`, and at the end the book starts reading from for
  `SyncBookReadDirection`. The filmstrip takes the same direction, as
  NeeView's does.
- `IsSyncPageMode` is `PageSlider.GetFixedIndex`. It applies while the book
  shows facing pages. A drag then moves in whole spreads from where the slider
  stands: a request under two pages away stays, and a longer one rounds toward
  the current page to an even distance. The first page, and the last page when
  it stands alone, are reached as asked. With one page on screen the slider
  first steps past it. NeeView's `Book.IsStaticWidePage` pair alignment is not
  modelled, so it is never applied, as at upstream's default. The keyboard
  moves a page at a time whatever the setting, since NeeView's slider takes
  no keys.
- `MouseWheelAction` is `PageSliderViewModel.MouseWheel`, over the whole bar.
  `MovePage` turns one page per wheel notch, down for the next and up for the
  previous, counting partial notches as the canvas wheel does.
  `CommandDependent` does what the wheel does over the page. Either way the
  bar takes the wheel.
- `IsSliderLinkedFilmStrip` is `PageSlider.IsThumbnailLinked`. While the
  filmstrip is enabled and the key is on, a press or drag on the track moves
  the thumb and scrolls the strip but asks the reader for nothing. The page
  changes when the pointer is let go, or when the window loses the pointer.
  Without the filmstrip, or with the key off, each position asks for its page
  at once, as before. The keyboard always moves at once.

[#164](https://github.com/poipoi300/leafturn/issues/164) adds the three
overlay keys, as NeeView's `MainWindowModel.CanHidePageSlider` and
`MainWindow.UpdatePageSliderLayout` use them:

- An enabled slider hides when `IsHidePageSlider` is on, or when
  `IsHidePageSliderInAutoHideMode` is on and the window is in auto-hide mode.
  It then leaves the dock below the page, so the page takes its height back,
  and lies over the page on the bottom edge's auto-hide layer with its
  background at `Opacity`. Otherwise it docks, opaque, as before.
- The overlaid slider shows while the pointer is within the bottom edge's hit
  margin or over the slider or the filmstrip above it, while a drag holds it,
  and while the track or the filmstrip has the keyboard, so `F6` brings it
  up. It hides once none of these holds for the hide delay, which a key
  press starts again. The edge is the reader's own bottom edge, wherever the
  reader sits in its window. The timing is `AutoHideConfig`'s, ported in
  `lt_layout::reveal`.
- The filmstrip follows an overlaid slider onto the layer, as
  `UpdateFilmStripLayout` has it, shows with it and has its `Opacity`. Both
  take clicks and the wheel from the page under them.
- The profile workspace's layout gives the reader its auto-hide mode for
  each window state ([RFC 0164](0164-layout-files.md)). A standalone reader
  follows fullscreen, the NeeView default `Window.IsAutoHideInFullScreen`.
- `panel.page-slider.hide-toggle` flips and saves `IsHidePageSlider`. While
  the slider hides, `panel.page-slider.toggle` enables it and shows, hides or
  flips it once, as `SetPageSliderVisible` does, instead of turning it off.

The importer takes the three keys as written, with `Opacity` clamped to 0 to 1
and rounded to five places.

One upstream key has no native setting. It is unknown to the native schema,
so a file that names it fails validation, and the importer stages the value
under its NeeView path without applying it:

| Key | Why |
| --- | --- |
| `IsVisiblePlaylistMark` | Draws the playlist's marks along the track. Tracked with playlists in [#165](https://github.com/poipoi300/leafturn/issues/165) |

The retired `IsHidePageSliderInFullscreen` is a retired key in
`settings.toml`, and the importer forwards it to
`IsHidePageSliderInAutoHideMode` as NeeView does.

The importer reads the section as `StagedSettings::slider()`. A missing key
holds the default above. `Thickness` is taken as NeeView's setter takes it,
clamped to 15 to 50 and rounded to five places. An enumeration member upstream
would not know reads as the enumeration's zero member and is reported, as it is
for every setting.

At the settings boundary for opening a book, pass the resolved template, current
values, optional remembered book values and the recursion hint to
`BookSettingPolicy::mix`. Callers record current values after a successful
open or an explicit settings change. The archive prototype retains its current
interface. Reader presentation, open routing and history persistence consume
this contract in their respective issues.

## Settings window

The settings window edits these tables through one declarative catalogue,
`lt_settings::native::catalog`. Each entry names its `Table.Key` path,
NeeView's config path, its page, Leafturn's label and description, and its
control: a choice of exact spellings, a toggle, a number stepped within a
range, or an opaque `#RRGGBB` colour with named presets. The window's pages, controls, defaults, validation and search all come
from it, with no code for a single setting. A test holds the catalogue to the
serde tables: a new key must be catalogued, or listed as hidden with a reason.
Another holds it to the NeeView 46.3 schema, so every NeeView path and
spelling exists upstream except `Themed`. `AutoIntensity`, `BlackColor` and
`WhiteColor` are Leafturn's and name no NeeView path; search finds them by
label, description, path and key words. The window leaves out the current
book values, which the reader's commands change, and `EffectProfileId` and
`EffectProfiles`, which the Effects panel edits (RFC 0178).

Search ignores case and needs every term of the query to occur in the
Leafturn label or description, the page, a choice's label or spelling, the
path (NeeView's config path), or NeeView's key split into words
(`Rotate Center`). An exact label or path ranks first.

An edit is validated as a load would validate it, then applies to every open
reader at once. Theme, canvas, `View`, `Performance`, `Notice`, `FilmStrip` and
`Slider` edits change the open readers. A colour is applied from its presets at once, and from its
typed `#RRGGBB` field on Enter or when the field loses focus. Book defaults and opening policies apply when the next book
opens. A theme, canvas or placeholder edit replaces a session choice such as
`--theme`, `--hide-page-loading` or safe mode. With
`--settings`, a writer applies each burst of edits in order to the file's
current contents and saves sparsely. Values edited elsewhere survive, and a
value returned to its default leaves the file. Without `--settings` or a
profile, edits last for the session.

## Where the files live

[#38](https://github.com/poipoi300/leafturn/issues/38) selects a profile when a
launch names no file. The native profile
keeps `settings.toml` in the user's configuration directory and
`library.sqlite` in the data directory: `$XDG_CONFIG_HOME` and `$XDG_DATA_HOME`
(`~/.config` and `~/.local/share`) in a `leafturn` directory on Linux,
`~/Library/Application Support/Leafturn` on macOS and `%APPDATA%\Leafturn` on
Windows. `--portable` keeps both beside the program instead. `--settings` and
`--library` still name a file and win over the profile's. With a profile,
settings edits are saved without `--settings`, and reading position is
remembered without `--library`. A running program publishes its address in the
profile's directory, so a second launch of the same profile hands its books to
the first, and the native and portable profiles never share a program. The
file format does not change.

The window's last page, Shortcuts, is not part of the catalogue. It edits the
keymap, which [RFC 95](0095-keymap-file.md) saves to `keymap.toml` beside
this file, and the window's search also filters it.

## Validation and recovery

Report syntax errors, unsupported versions and default sources, unknown keys,
recognized retired keys and invalid values. A failed load leaves the original
bytes in place. When a previous-good copy is valid, load it and report the
primary failure. Saving while the primary is invalid fails so it remains
available for correction. After the primary is corrected or moved aside, the
store can save again.

Store `settings.toml.previous` beside the primary. Stage and sync complete files
in that directory, atomically replace the previous copy with the readable
primary, then atomically replace the primary. An interrupted save leaves either
the old or the new complete primary and a recoverable previous copy when one
exists. Future migrations must be ordered by schema version and preserve the old
file on any failed step. Version 1 has no predecessor.

## Compatibility

The native settings tests exercise persisted defaults and recovery. NeeView
`UserSetting.json` importer evidence continues to come from the existing
fixtures. Full converter and real-profile coverage stays in
[#6](https://github.com/poipoi300/leafturn/issues/6).

[#36](https://github.com/poipoi300/leafturn/issues/36) changes no key or table. It
fixes what version 1 does with NeeView settings that outrun or predate the reader,
so each keeps one contract and the ledger can say which entry point a row's
evidence reaches. A key that this file does not model is reported, never applied,
and never written back:

| NeeView setting | Schema (46.3) | `settings.toml` | Import dry run |
| --- | --- | --- | --- |
| `Archive.Zip.IsFileWriteAccessEnabled` | read and written | unknown key | staged, not applied |
| `View.IsLimitMove`, `View.IsMoveLockStart` | read only, retired in 46 | retired key | reported as legacy, which is upstream's outcome: its setters discard the value |
| `View.AutoRotate`, `View.BaseScale`, `Performance.IsPreExtractToMemory` | not serialised, retired | retired key | reported as ignored by upstream |

ZIP write access therefore stays `false` in Phase 1. Solid archives and the
importer's converters for the remaining retired keys are Phase 2 and are
tracked on their ledger rows
(converters in [#6](https://github.com/poipoi300/leafturn/issues/6)). A script
`Config` map is not part of this file's contract; the runtime that would offer
one is [#9](https://github.com/poipoi300/leafturn/issues/9).

[#163](https://github.com/poipoi300/leafturn/issues/163) adds the optional
`Image.Standard` table, NeeView's `Config.Image.Standard` narrowed to
`IsAnimatedGifEnabled`, `IsAnimatedPngEnabled` and `IsAnimatedWebpEnabled`,
booleans that default to `true` as upstream's do. It is the one nested table:
the file writes it as `[Image.Standard]`, and every other `Image` key is
unknown. A switched-off container shows its first frame and schedules no
frame timer; [RFC 163](0163-animated-and-vector-stills.md) describes the
playback. The importer reads the three values as typed settings. The
reader shows the first frame of every animation until playback reaches the
canvas, so the settings window does not list the keys yet, and the
catalogue test names them as hidden with that reason.

[#37](https://github.com/poipoi300/leafturn/issues/37) adds the optional `History`
table with NeeView's `IsSaveHistory`, default `true`. It controls the
reading journal of [RFC 0025](0025-library-db.md): off, nothing new is
written to the library, and memory already saved still resumes books. A change
in the settings window applies at once and drops reports still waiting. The
settings window offers it under opening books. The file still never holds the
page a book was left on; that belongs to the library.

[#150](https://github.com/poipoi300/leafturn/issues/150) adds the optional
`Loupe` (`neeview-46.3-loupe-config`) and `Mouse` (`neeview-46.3-mouse-config`)
tables, keeping version 1 files readable. `Loupe` stores NeeView 46.3's twelve
`LoupeConfig` keys (`IsLoupeCenter`, `MinimumScale`, `MaximumScale`,
`DefaultScale`, `ScaleStep`, `IsResetByRestart`, `IsResetByPageChanged`,
`IsWheelScalingEnabled`, `Speed`, `IsEscapeKeyEnabled`, `IsVisibleLoupeInfo`,
`IsBaseOnOriginal`), with `MinimumScale`, `MaximumScale` and `DefaultScale`
validated within `1.0..=20.0` and ordered (`MinimumScale <= DefaultScale <=
MaximumScale`), `ScaleStep` within `0.1..=5.0`, and `Speed` within `0.0..=10.0`.
`Mouse` stores `LongButtonDownMode` (`None` or `Loupe`, default `Loupe`;
upstream's `AutoScroll` and `Repeat` are rejected in `settings.toml` until
implemented and staged as `None` on import) and `LongButtonDownTime` (finite
seconds within `0.1..=2.0`, default `1.0`). Both tables write sparsely, appear
on the settings window's Loupe page and apply live to every open reader. See
[RFC 0150](0150-loupe-mode.md).

[#169](https://github.com/poipoi300/leafturn/issues/169) adds three optional
setting groups specified in [RFC 0169](0169-strip-overlap-slideshow.md):
continuous strip layout keys under `Book` (`IsPanorama`, `Orientation`,
`StripGap`), the N-type scroll overlap cue toggle under `View`
(`ShowScrollOverlapCue`, default `true`), and the `SlideShow` table
(`SlideShowInterval` in `0.5..=3600.0`, `PageEndAction`, `Direction`,
`PauseOnInteraction`). Per-book `spread.shift` overrides are not stored in
`settings.toml`; they persist in the library database alongside each book's
reading state.
