# RFC 0169 · Continuous strip, N-type overlap cue and slideshow

Issue [#169](https://github.com/poipoi300/leafturn/issues/169) adds continuous
strip (webtoon and horizontal panorama) reading, an optional visual overlap cue
for N-type smart scrolling, per-book persisted `spread.shift` alignment, and
slideshow playback with zero idle timers.

## Continuous strip / panorama layout

`lt_core::strip::StripLayout` indexes page extents along the primary scroll axis
in fixed-size blocks (`BLOCK_SIZE = 64`). Unmeasured pages start at a positive
finite fallback extent (`DEFAULT_ESTIMATED_EXTENT = 800.0`) and update lazily as
real oriented image dimensions arrive:

- Single-page updates recompute only their owning 64-page block sum
  (O(`BLOCK_SIZE`)), preventing cumulative floating-point drift.
- Total extent, page offset, offset-to-page lookup and visible-range queries run
  in O(N / `BLOCK_SIZE` + `BLOCK_SIZE`), scaling to 10,000+ pages without linear
  rebuilds.
- `StripAxis` maps `(StripOrientation, ReadOrder)` to `Vertical` (top-to-bottom),
  `HorizontalLtr` (left-to-right), and `HorizontalRtl` (right-to-left, page 0
  flush at the right edge).
- `set_page_extent_preserving_scroll` compensates the scroll offset by `+delta`
  whenever a page wholly before the viewport resolves its measured extent, so
  on-screen content never jumps. `anchor_at` / `scroll_for_anchor` preserve the
  same anchor across viewport resizes and zoom changes.

In `lt-ui`, strip mode virtualises page residency to the visible viewport plus a
bounded prefetch overscan capped at `MAX_RESIDENT_STRIP_PAGES` (16 pages),
including the on-screen position during a glide. It prioritizes previews and
detail for pages that intersect the viewport. Region-backed previews use
their native tile pyramid directly. The reader evicts off-window pages and
releases their atlas tiles so memory and GPU atlas budgets remain bounded.
The active page drives the navigation controls, title, accessibility description
and remembered reading position. Existing single-page and two-page facing
spread modes are unchanged when strip mode is off.

## N-type smart-scroll overlap cue

`lt_core::pan_zoom::ScrollStep::overlap_band` computes the exact viewport region
retained across a single-axis scroll step (`view ∩ translate(view, delta) ∩
translate(content, delta)`) together with its `OverlapEdge` frontier separating
already-read content from newly revealed content. Line-break jumps (both axes
moving), terminated steps and full-viewport advances return `None`.

When `View.ShowScrollOverlapCue` is enabled (default `true`), `lt-ui` renders a
non-occluding, theme-token translucent wash and high-contrast frontier line over
the overlap band for 650 ms, honouring reduced-motion preferences (static cue,
no animation frames). When the cue expires, is disabled, or navigation leaves
the frame, its one-shot timer task is dropped immediately.

## Per-book `spread.shift` persistence

Library database migration `v4.sql` (`PRAGMA user_version = 4`) adds a nullable
integer column to `book`:

```sql
ALTER TABLE book ADD COLUMN spread_shift INTEGER
    CHECK (spread_shift IS NULL OR spread_shift IN (0, 1));
```

Existing v1, v2 and v3 databases upgrade automatically after writing their
`.v<N>.previous` snapshot, preserving all books, origins, history, bookmarks and
reading memory with `spread_shift = NULL` (inherit default/policy). Setting
`spread.shift` (`Some(true)` or `Some(false)`) queues a library journal write
when `History.IsSaveHistory` is enabled. On reopen, restore policies read that
override for the same book on the loader thread. The Default and Continue
policies use their configured sources.

## Slideshow playback

`lt_core::slideshow::Slideshow` is a pure state machine (`Stopped`, `Playing`,
`Paused`) enforcing finite bounded intervals (`0.5..=3600.0` seconds), forward
or backward direction, loop vs stop-at-end behaviour, and `pause_on_interaction`.
A monotonic `generation` counter invalidates stale wakes on every state or
interval change.

**Zero-timer invariant:** `lt-ui` arms a timer task while playback is ready
to advance. A pending page turn can finish before another interval starts.
Stopping, pausing, reaching the end without looping, a loader error or
closing the book drops the timer. With `PauseOnInteraction` enabled, page
navigation, viewer clicks, and manual changes to the view or book layout also
pause playback.

## Commands and settings

New commands registered in `lt-command` and documented in
[RFC 0001 · Stable command IDs](0001-command-ids.md):

- `view.strip.toggle` (`ToggleIsPanorama`)
- `view.strip.orientation.toggle` (`TogglePageOrientation`)
- `view.strip.orientation.set` (`SetPageOrientationHorizontal`,
  `SetPageOrientationVertical`)
- `spread.shift` (`ToggleIsSupportedSingleFirstPage`)
- `slideshow.toggle` (`ToggleSlideShow`, dropping `F5` from presets so
  `book.reload` retains `F5`)
- `slideshow.play`, `slideshow.pause`

New native settings in `lt-settings` (sparse TOML, strict validation, and
NeeView `UserSetting.json` import mapping via `StagedSettings::strip` and
`StagedSettings::slide_show`), documented in
[RFC 0001 · Native reader settings](0001-native-reader-settings.md):

- `[Book]`: `IsPanorama`, `Orientation`, `StripGap` (`0.0..=256.0`)
- `[View]`: `ShowScrollOverlapCue`
- `[SlideShow]`: `SlideShowInterval` (`0.5..=3600.0`), `PageEndAction`,
  `Direction`, `PauseOnInteraction`
