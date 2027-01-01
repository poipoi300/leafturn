# Leafturn

A cross-platform (Linux Wayland/X11, macOS, Windows) image, comic and book viewer that
aims for workflow parity with [NeeView](https://github.com/neelabo/NeeView) 46.3, written in Rust
on [GPUI Kit](https://github.com/longbridge/gpui-kit). "Leafturn" is a working name.

The [first reader build](docs/kill-test/README.md) opens CBZ and CBR comics on Linux.

![Leafturn in the dark theme: two facing pages from Hiroshige's One Hundred Famous Views of Edo, with the page list and filmstrip open](docs/screenshots/hero.webp)

![Leafturn in the light theme: Hokusai's The Great Wave as a single page, with the page list and filmstrip open](docs/screenshots/single-page.webp)

The screenshots regenerate after every merge to `main` from
[`docs/screenshots/screenshots.toml`](docs/screenshots/screenshots.toml). The sample pages are
public-domain prints from [The Met's Open Access collection](https://www.metmuseum.org/hubs/open-access).

- [GitHub issues](https://github.com/poipoi300/leafturn/issues) and the
  [Leafturn project board](https://github.com/users/poipoi300/projects/2): the roadmap, milestones
  and open work.
- [`docs/packaging/linux.md`](docs/packaging/linux.md): the Flatpak, the signed tarball, the
  locked-build recipe and what has been verified on which desktops.
- `docs/rfcs/`: stable public contracts for command IDs, native settings, `library.sqlite`, theme
  tokens, `keymap.toml` and Luau scripting.
- `scripts/fetch-neeview-ref.sh` checks out the NeeView 46.3 behavioural source into
  `ref/NeeView` (git-ignored).

Leafturn is an independent project, compatible with and inspired by NeeView. It is not affiliated
with or endorsed by NeeView's author.

## Page size

Leafturn fits pages to the window by default. Press **0** for actual size,
**F** to fit the window, **Z** to cycle the six stretch presets, or **R** to
reapply the current stretch. In actual size at the default book scale, each
image pixel occupies one device pixel, including on fractional-scale displays.

## Pan, zoom and scroll

The wheel scrolls through a page and turns to the next one only at its end:
**WheelDown** goes forward and **WheelUp** goes back, by N-type lines, in the
reading direction of the book. Hold the right mouse button and turn the wheel
to zoom, or press **+** and **-**. **Shift+R** clears the zoom, angle, flips and
displacement, which centres the page. A zoom stops at 100% when it crosses it, and keeps the point set by
`View.ScaleCenter` fixed. A page appears at the edge you approach it from, and
`View.MovementConstraint` limits how far you can move it. The registered
`ViewScroll*`, `ViewScale*`, `ViewReset` and `*ScrollPage` commands take their
NeeView parameters. Scrolls glide for `View.ScrollDuration` and page changes
for `View.PageMoveDuration`; reduced motion in the OS or theme removes both.
On Windows the wheel's scroll-lines setting is read and undone, so a notch
is 120 units of rotation whatever it is set to.
Dragging with the mouse to pan arrives with the drag actions.

## Rotation and flips

Press **[** or **]** to rotate 45° left or right. Hold **Shift** for the
navigator's quarter-turn with refit. **V** flips vertically. **H** toggles the
History panel. Horizontal flip is unbound by default and can be bound in
Shortcuts. **N** switches between filtered and exact nearest-neighbour
sampling. Leafturn composes an interactive preview, then redraws at device
resolution when the view settles.

Use `--settings PATH` to load [native book, view and appearance settings](docs/rfcs/0001-native-reader-settings.md).
The settings window (the toolbar's gear, **Ctrl+,** or **Cmd+,**) edits them, finds
them by Leafturn or NeeView name, and saves changes to that file. Its
Shortcuts page lists what every key, click and wheel turn does, finds a
command by name or by key (`Shift+R`), and records, removes or resets
bindings. Shortcut changes are saved to [`keymap.toml`](docs/rfcs/0095-keymap-file.md)
beside the settings file and apply at once.
Set `BookSetting.AutoRotate` to `Left`, `Right`, `ForcedLeft` or `ForcedRight`.
Set the centres, angle snap and retention in `View`. **Ctrl+O** opens a file
in the same reader, and **Ctrl+Shift+O** opens a folder. Use **Cmd** on macOS.

## Opening books

`lt-app [--new-window] [--] BOOK...` opens folders, images and archives, and
`file://` URIs. Put `--` before a name that starts with `-` or is `library`.
Leafturn keeps
one running program per profile: a second launch hands its books to the first
and exits. The first book opens in the window you used last, and each other
opens in a window of its own; `--new-window` opens every book in a new window,
and `--blank` starts an empty window. The picker takes several books, and files
dropped on a window open in that window. **F5** reloads the book on the page
you left it, and **Ctrl+Shift+W** closes it and leaves the window empty. A book
that cannot be opened is an error in its window, and the window keeps working.
Settings and reading position are saved in your configuration and data
directories, or beside the program with `--portable`. Under Flatpak, **Alt+Up**
on a picture asks you to grant its folder before showing the other pictures.

## Importing from NeeView

Start Leafturn with `--import-wizard` or run
`lt-app import neeview <directory-or-backup.nvzip> --dry-run`. Add `--json`
to the CLI for a structured report. Both previews include line-level porting
guidance for legacy scripts, including how they run, their Luau replacements
and required grants. The source files stay in the NeeView profile or backup.
See [the scripting RFC](docs/rfcs/0009-luau-scripting.md#importing-nvjs) for the
report limits.

## Managing the library

Use `lt-app library --native --help` for the library commands. Select
`--native`, `--portable` or `--profile DIR` before the command. An explicit
directory holds both the database and the settings. `search QUERY`,
`bookmarks [--parent FOLDER_ID]` and `playlists` list existing records.
`bookmark-folder NAME --apply` prints the folder ID, which you can pass to
`bookmark-add BOOK --parent FOLDER_ID --apply`.

`playlist-import SOURCE.NVPLS NAME.NVPLS --apply` keeps repeated entries in
their original order. `--replace` replaces the existing entries and clears
their saved page marks. `playlist-export NAME.NVPLS DESTINATION.NVPLS --apply`
writes a new file.

`backup-export BACKUP.ZIP --apply` saves the library, settings, keymap,
active workspace selection, recovery copies and NeeView import state in a
new ZIP. Close the reader before exporting or changing its library, including
reader sessions launched with independent settings and library paths. Choose
a parent directory you control, then restore into a new directory
with `lt-app library --profile NEW_DIR backup-restore BACKUP.ZIP --apply`.
The restore checks the ZIP and SQLite snapshot and applies pending migrations
before placing the files.

## Page order

Choose the current order in the reader toolbar or press **O** to toggle. **1**
selects Entry order and **2** selects natural Filename order. Sorting keeps
the selected page, including when an archive contains repeated names.

## Reader themes

Choose Light or Dark in the reader toolbar, or press **T** to cycle themes.
The Canvas controls select the theme colour, opaque black, or opaque white.
Use **Tab** and **Shift+Tab** to move between controls and **Enter** or **Space** to activate them.

Start with `--theme light` or `--theme dark`, or use `--theme-file PATH` to
load the first variant of a GPUI Kit JSON or JSON5 file. Leafturn watches this file while
it is selected. A rejected edit leaves the last valid theme on screen and shows the error.
The [built-in theme file](crates/lt-ui/data/reader-themes.json) is an editable starting point.
Press **Ctrl+Alt+Shift+T** or start with `--safe-theme` for a high-contrast black and white
appearance with no transitions.

## Setup

Install rustup, uv and Bash (Git Bash works on Windows). Install the `ffmpeg` executable
for the media fixture tests on every platform. On Linux, the workspace build also
requires the libarchive development package (`libarchive-dev` on Debian and Ubuntu) for the
separate archive worker and FFmpeg 8.0 or newer development headers for the media worker.
The Linux CI job uses Ubuntu 26.04 to get those headers from the distribution.
The GStreamer probe tests also need a software AV1 decoder on machines without AV1
hardware decoding. On Ubuntu, install `gstreamer1.0-plugins-bad`.
The isolated audio tests in `lt-format-host` start a private
PipeWire graph, so install `pipewire` and `wireplumber` as well. The audio probe tests
use `pactl`, available in `pulseaudio-utils` on Debian and Ubuntu. The Wayland clipboard tests start a private headless sway and read the
clipboard back with `wl-paste`, so they need `sway` and `wl-clipboard` installed. The X11
tests in `crates/lt-app/tests/integration/x11.rs` run the reader under a private headless sway with
Xwayland (`sway` and `xwayland` on Debian and Ubuntu); without them they skip, except under
CI, where they fail. The push gates run `gitleaks` and `semgrep`, so install both on `PATH`. Run these commands from the
repository root.

```sh
rustup component add llvm-tools-preview
cargo install --locked cargo-nextest --version 0.9.151
cargo install --locked cargo-llvm-cov --version 0.9.1
cargo install --locked cargo-deny --version 0.22.3
uv sync --locked --group dev
uv run --locked pre-commit install --install-hooks -t pre-commit
hook=$(git rev-parse --git-path hooks/pre-push)
install -m 755 tools/pre_push.sh "$hook"
cargo build --locked --workspace
cargo nextest run --locked --workspace
```

The generic gate hooks come from forge (`poipoi300/forge`, public) at the
commit `.pre-commit-config.yaml` pins; pre-commit clones it with no
credentials. The pre-push hook is a self-contained copy, so rerun the `install`
line after `tools/pre_push.sh` changes. The workspace pins Rust 1.100.0. See [AGENTS.md](AGENTS.md) for gate commands,
[the parity ledger](ledger/README.md) for row ownership and verification, and
[the spike report template](docs/spikes/README.md) for Phase 0 measurements.
See [mobile reader checks](docs/mobile-reader.md) for cross-target compilation
and host fixture tests for the shared reader code.
