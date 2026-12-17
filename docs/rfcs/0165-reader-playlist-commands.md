# RFC 0165 · Reader playlist commands

[#165](https://github.com/poipoi300/leafturn/issues/165) lets the reader put
pages in a playlist and come back to them. The registry gains three command
IDs, each standing for one NeeView command:

| ID | NeeView name | Availability |
| --- | --- | --- |
| `playlist.page.toggle` | `TogglePlaylistItem` | `Playlist` |
| `playlist.mark.previous` | `PrevPlaylistItemInBook` | `PlaylistMark` |
| `playlist.mark.next` | `NextPlaylistItemInBook` | `PlaylistMark` |

The retired `PrevPagemarkInBook` and `NextPagemarkInBook` resolve to the two
moves through their successors, as the other retired names do.

`playlist.page.toggle` takes NeeView's shared `Toggle` parameter, so Toggle
flips and On and Off are idempotent. It keeps NeeView's Ctrl+M on every
platform, the Control key on macOS, and gains no Command shortcut there,
because Cmd+M minimizes the window. Its checked state follows the page on
screen. The application runs it, like `bookmark.toggle`, since the playlist
lives in the library.

The two moves add no `ArgumentKind`. They do not read NeeView's
`MovePlaylistItemInBook` parameter (`IsLoop` and `IsIncludeTerminal`) and run
with its defaults, both off, until the parameter gets a typed form. The
application runs them for the reader, which finds the nearest marked page
from the marks the application hands it.

Two availabilities and two disabled reasons join the command state:

- `Playlist` needs a library: `NoLibrary`.
- `PlaylistMark` needs a page of this book in the playlist: `NoPlaylistMarks`.

The current playlist is `Default.nvpls`, NeeView's default, created in the
library on first use. `Playlist.CurrentPlaylist` is not a native setting yet,
and neither is `Slider.IsVisiblePlaylistMark`; the slider always draws the
marks, as NeeView does by default. NeeView's book-crossing
`PrevPlaylistItem` and `NextPlaylistItem` follow the playlist panel's
selection and wait for that panel.
