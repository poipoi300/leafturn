# Release gates

Nightly GPUI Kit canary, packaged install and upgrade, and the long-session
soak live outside the pull-request workflow. The library is
`tools/release_gates` (`python3 -m tools.release_gates`). Catalog migration
goes through `cargo run -p xtask -- gates upgrade`, which opens the library
with `lt-catalog`. `gates seed` writes the version-1 fixture with that
catalog's native path key.

## Commands

```text
python3 -m tools.release_gates plan --all
python3 -m tools.release_gates plan --channel linux-flatpak
python3 -m tools.release_gates verify-linux \
  --binary target/debug/lt-app --prefix /tmp/leafturn-prefix \
  --work /tmp/leafturn-work --upgrader rust --offline auto --check-probe
python3 -m tools.release_gates verify-portable \
  --binary target/debug/lt-app --prefix /tmp/leafturn-prefix \
  --work /tmp/leafturn-work --upgrader rust --offline auto --check-probe
python3 -m tools.release_gates soak \
  --trace soak.jsonl --duration-secs 20 \
  --checkpoint-interval-secs 120 --sample-interval-secs 1 \
  --harness-launch-ms 1
python3 -m tools.release_gates soak \
  --trace soak.jsonl --probe-jsonl probe.jsonl
python3 -m tools.release_gates bench-gate \
  --trace soak.jsonl --baseline baseline.json --budgets budgets.json \
  --threshold 0.10 --json-out bench.json
python3 -m tools.release_gates canary-apply \
  --workspace . --state /tmp/canary-state --kit-ref main --fast false
python3 -m tools.release_gates canary-verify \
  --metadata metadata.json --kit-ref main --fast false
python3 -m tools.release_gates canary-restore --state /tmp/canary-state
python3 -m tools.release_gates canary-summary \
  --kit-ref main --fast false --check-exit 0 --smoke-exit 0 \
  --restored true --resolved true
```

`plan` prints the five steps for one channel, or every channel with `--all`.
`verify-linux` and `verify-portable` are the same portable install. Linux CI
keeps the older command name. `soak` appends a JSONL trace and copies it to
`TRACE.checkpoint`. `bench-gate` exits 1 when a metric misses its absolute
budget, confirms a relative regression, or has no measurement. It requires
`--baseline` unless `--allow-self-baseline` is set. `canary-apply` writes
`canary-state.json` before it edits the workspace. `canary-restore` puts the
original bytes back. `canary-verify` fails when the resolved `gpui-kit` source
is not the git checkout the patch asked for.

## Package channels

Each channel has the same five steps: cold install, file-manager activation,
offline open, library upgrade, and clean uninstall.

| Id | Package | What `plan` describes |
| --- | --- | --- |
| `linux-flatpak` | Flatpak | `flatpak install`, exported desktop metadata, `flatpak run --unshare=network` |
| `linux-appimage` | AppImage | mark the image executable, extract its desktop file, `unshare --net`, upgrade with `install -D -m 0755` |
| `macos-dmg` | DMG | `hdiutil attach`, `lsregister -f` on the app bundle, proxy-disabled `open` |
| `windows-msi-msix` | MSI and MSIX | MSI install, per-user CBZ Open With query and major upgrade, with older MSIX alternatives |
| `windows-portable-zip` | portable ZIP | extract, launch with `--portable`, and remove the bundled files |

Use the [Windows release runbook](packaging/windows.md) to stage and verify the
authored MSI and ZIP. In the ZIP plan, substitute a list of paths from the ZIP
for `{bundled-files}` to keep the portable profile during removal.

`plan` describes commands. The macOS and Windows runners build
`lt-app` and run the portable install, offline open, library upgrade, and
uninstall against a synthetic ZIP containing that binary. On Windows the
harness writes a marker file for registration and invokes `--help`. `plan --all`
is uploaded so the channel commands are in the artifact.

The Linux check that does run is a portable ZIP of a staged `lt-app`. It
extracts the archive, writes `share/applications/leafturn.desktop` with an
absolute `Exec` and a MIME type, seeds a version-1 library, opens `lt-app
--help` with no network, extracts the same archive again, and requires the
SQLite file to be byte-identical across that second extract. The catalog
upgrade then runs. Uninstall deletes the prefix and fails if any file or
symlink remains. The desktop file is not inside the zip, so the second extract
cannot refresh it; the check requires it to still name the staged binary.

Offline mode is `auto`, `proxy`, or `netns`. `auto` uses
`unshare --net --map-root-user` when that probe works, and checks that a TCP
connect to `1.1.1.1:443` fails inside the namespace. Otherwise it sets
`http_proxy`, `https_proxy`, `all_proxy`, and the uppercase twins to
`http://127.0.0.1:9`. An HTTP proxy does not block raw TCP, so proxy mode only
checks those variables.

Any `lt-app` launch from the harness uses a private `HOME` and
`XDG_RUNTIME_DIR` (mode 0700), points `PIPEWIRE_REMOTE` at a socket that is
not created, and drops `WAYLAND_DISPLAY`, `DISPLAY`, `NIRI_SOCKET`,
`PULSE_SERVER`, `SWAYSOCK`, and `DBUS_SESSION_BUS_ADDRESS`. The smoke command is `--help`, which is clap and exits before a window.
`--check-probe` adds `lt-app --probe nope --probe-out … <book>`. An unknown
scenario is rejected by clap before a window opens. The harness does not pass
`--blank`.

## Catalog upgrade

The fixture matches `crates/lt-catalog` schema v1: application id
`0x4C544C42`, `user_version` 1, one native book, and one history row at tick
50. The upgrade opens that file with `Catalog::open`, which applies v2 and
writes `library.sqlite.v1.previous`. When the bookmark table is empty it
inserts one bookmark at tick 60. A second open must show the same history and
the same bookmark. An empty history, a relative book path, or a SQLite file
that is not a Leafturn library is an error.

`verify-linux --upgrader rust` seeds with `cargo run -p xtask -- gates seed`
and migrates with `gates upgrade`. Both run with `cargo`'s working directory
set to `--root`, including on macOS and Windows, so those hosts never call
the POSIX-only Python seeder. `--upgrader python` applies the same SQL
in-process and is what the unit tests use for the portable ZIP. The seeded
`mapped_path` is the catalog's native path key: absolute, `.` and `..`
collapsed, then `serde_json` of that `OsStr`. On Unix that is
`{"Unix":[<path bytes>]}`, not a JSON string. After the migration, xtask
requires `Catalog::find_native` of `--book` to return the history book's id.

## GPUI Kit canary

`.github/workflows/kit-canary.yml` runs at 06:17 UTC and on
`workflow_dispatch`. A prepare job writes the matrix. A schedule always
includes `kit-main` and `gpui-fast`. A dispatch includes `gpui-fast` only when
`include_gpui_fast` is true. The canary job reads that matrix with `fromJSON`.
It uses `ubuntu-26.04` for the same FFmpeg packages as the workspace gates.
It has no job-level `if` that mentions `matrix`, which `actionlint` rejects.
Inputs `kit_ref` and `fast_ref` default to `main` and are passed through the
environment, not interpolated into the shell script.

`canary-apply` turns any exact `gpui-kit` pin (`=1.2.3`, including a pre or
build suffix) into a `>=` bound, because a git `main` version does not satisfy
an exact pin, and appends `[patch.crates-io]` to the workspace manifest. The
fast leg also adds Kit's `gpui-fast` feature on every `gpui-kit` dependency
line, including a bare string pin that sits next to a table which already
lists other features. It does not patch `gpui-fast`, `gpui-fast-platform`, or
`gpui-fast-web` from `https://github.com/longbridge/gpui-fast`. That
repository publishes `gpui`, `gpui_platform`, and `gpui_web`, so a patch of
the `gpui-fast*` names makes `cargo metadata` fail. Kit `main` resolves the
crates its feature declares. Every leg patches `gpui-kit` from
`https://github.com/longbridge/gpui-kit`. A `[patch]` table that is already
present is refused. Refs that contain `..` or a quote are refused.

The state file is written before any workspace file changes. A failed write
restores from that state. The helper also writes `.cargo/config.toml` with
`git-fetch-with-cli = true`. Cargo reads `[patch]` from the manifest, not from
that file. Original bytes, including `Cargo.lock`, are stored under the state
directory. `canary-restore` writes them back and removes files the apply step
created.

After apply, the workflow runs `cargo metadata --format-version 1` and
`canary-verify`. The leg fails when `gpui-kit` did not resolve from its git
URL. On the fast leg it also fails when `gpui-fast`, `gpui-fast-platform`, or
`gpui-fast-web` is absent from the resolved graph. A crates.io source for
those three names is success. An unused patch is ignored by Cargo and must
not be reported as compatible. The summary sets `compatible` only when
the check, the smoke, the restore, and that
resolution all succeeded. `cargo check` in that job is not `--locked`: the
patch is allowed to update the lockfile in the runner checkout only. Restore
still runs when the check fails, and the summary artifact is uploaded on
every outcome.

Do not run `canary-apply` in a checkout you are about to commit. The unit
tests use a temporary workspace.

## Soak and benchmark gate

`soak` rejects a non-finite checkpoint interval, an interval of 0 or below,
and any interval above 120 seconds. The sample interval has to be finite,
greater than 0, and no larger than the checkpoint interval. Each sample is
appended and flushed. Sleep is clamped so the next wake cannot be asked to
pass the checkpoint deadline or the duration. A snapshot of the trace is
copied at least once per checkpoint interval, and once more when the run ends.
On POSIX the snapshot's directory is fsynced after the replace. The copy
replaces `TRACE.checkpoint`, so a finished run leaves the final trace there.
A crash loses the samples taken after the last copy, which is at most one
interval.

`bench-gate` compares each derived metric with an absolute budget and with a
baseline. Higher is worse. A relative regression is
`(actual - baseline) / abs(baseline) >= threshold`, with the default threshold
`0.10`. The ratio uses decimal arithmetic so 10% is exact. A baseline of 0
skips the relative check. An improvement is not a regression. A negative
memory slope is not growing, so it is not a relative regression; a slope that
becomes a large positive number still is. The absolute ceiling still applies
to a positive slope. Noise under the threshold is not a failure. A missing
metric name is an error. A missing measurement (`None`, including a platform
with no process counters) is `UNAVAILABLE`, not a zero that passes. Non-finite
numbers are rejected. The text report is a table with `ok`, `REGRESSION`,
`BUDGET`, and `UNAVAILABLE`.

Passing no `--baseline` is an error. `--allow-self-baseline` is the explicit
opt-in that compares the trace with itself. A synthetic harness trace is
rejected unless `--allow-synthetic` is also set, so a hash timing cannot fill
`warm_spread_turn_p95_ms`.

Derived metrics:

| Metric | Where the number comes from |
| --- | --- |
| `first_preview_ms` | Reader probe only. Empty on a synthetic harness trace |
| `warm_spread_turn_p95_ms` | Nearest-rank p95 of reader `spread_turn_ms` after the first turn. Empty on a synthetic trace |
| `rss_ceiling_bytes` | Maximum resident set. `None` when the OS counter is missing |
| `idle_wakeup_hz` | Voluntary context-switch delta across consecutive idle samples only. An active burst between idle phases is not counted |
| `memory_growth_bytes_per_hour` | Least-squares slope of RSS against hours. A negative slope is kept |

A synthetic sample is `probe_kind: synthetic-harness`. Its `--help` timing is
`harness_launch_ms` and its 4 KiB SHA-256 timing is `harness_hash_ms`. Neither
name is a reader metric. `probe_kind: reader-probe` is ingested from
`lt-app --probe` JSONL: `first_preview_ms` from the summary list or a
`["preview", ms]` milestone, and warm turns from per-second
`input_to_paint_ms.p95`.

The default sampler reads `/proc/self/statm` and `/proc/self/status`. Its
spread turn is `sha256` of 4 KiB in the gate process. That stands in for a
reader turn when no window is open. Pass a trace from a real session to judge
a real turn.

Default budgets in `bench-gate` are harness ceilings for a short CI soak, not
reader service levels:

| Metric | Ceiling |
| --- | --- |
| `first_preview_ms` | 5000 |
| `warm_spread_turn_p95_ms` | 1000 |
| `rss_ceiling_bytes` | 4 GiB |
| `idle_wakeup_hz` | 10000 |
| `memory_growth_bytes_per_hour` | 64 GiB |

The hourly ceiling is wide because a 20 second trace turns a few hundred
megabytes of allocator noise into a huge per-hour slope. A long session should
pass a tighter `--budgets` file. Those ceilings apply when a reader probe is
judged. A synthetic harness trace leaves the two reader metrics empty.

`.github/workflows/release-gates.yml` is `workflow_dispatch` only. One matrix
builds `lt-app` on `ubuntu-latest`, `macos-latest`, and `windows-latest`, runs
the synthetic soak with `--allow-self-baseline` and `--allow-synthetic`, and
runs the portable install, offline open, library upgrade, uninstall, and
`--check-probe`. Linux calls `verify-linux`. macOS and Windows call
`verify-portable` on `target/debug/lt-app` and `target/debug/lt-app.exe`.
The job uploads its artifacts on failure. Actions are pinned to the same
40-character SHAs as `.github/workflows/ci.yml`, with
`permissions: contents: read` and `persist-credentials: false`.

## Local run, 2026-11-26

One demonstration on this machine. It is not a before/after comparison and it
is not a claim that the reader got faster or slower. The bench compared the
trace with itself, so every relative delta is 0. The absolute ceilings are the
defaults above.

Host: `uptime` reported `14:56:24 up 1 day, 2:12, 1 user, load average: 7.34,
11.92, 9.36`. `nproc` was 32. The load is other work on the machine; nothing
was stopped for this run.

Isolation for the child that ran after the session variables were cleared: no
`WAYLAND_DISPLAY`, `DISPLAY`, `NIRI_SOCKET`, `PULSE_SERVER`, `SWAYSOCK`, or
`DBUS_SESSION_BUS_ADDRESS`. `XDG_RUNTIME_DIR` and `HOME` were fresh directories
under `/tmp`, mode 0700 for the runtime dir. `PIPEWIRE_REMOTE` pointed at
`no-pipewire` inside that runtime dir. `/proc/self/environ` of a shell that
started earlier still shows the login session, so the check read a child
started after the `unset`.

`lt-app --help` was the debug binary just linked at
`/dev/shm/lt-target-185/debug/lt-app` (254 MiB ELF, exit 0). One invocation,
pages already warm from the link. Wall time 3.665 ms. Stdout began with
`Usage: lt-app [OPTIONS] [--] <folder|image|file.zip|file.cbz|file.cbr>...`.
That is clap parsing arguments. It is `harness_launch_ms` on a
`synthetic-harness` sample. It is not `first_preview_ms`. A reader preview
would time an open of a book and would be ingested from `--probe` JSONL.

`verify-linux --upgrader rust --offline auto` selected `netns`. The offline
`--help` exited 0. The library moved from schema 1 to schema 2. History stayed
one row, book 1 at tick 50. Bookmarks went from empty to one row, book 1 at
tick 60. `preserved` was true. `leftovers` was empty and the prefix was gone
after uninstall. The portable zip of that debug binary was 266,314,406 bytes.
xtask performed the open; the report's history and bookmark rows are the
membership `Catalog::open` read back.

The soak ran 6 seconds with a 2 second checkpoint interval and a 1 second
sample interval. It wrote 6 samples. `soak.jsonl` and `soak.jsonl.checkpoint`
were both 983 bytes at the end, which is the final snapshot (the checkpoint
file is replaced, not appended). Intermediate copies during the 6 seconds are
covered by the unit test that drives a fake clock. The harness launch time
copied onto each synthetic row was the 3.665 ms above. The hash of 4 KiB in
the gate process was 0.0163 ms. Neither number is a reader metric, and this
run did not ingest a reader probe.

| Harness field | This trace | What it is |
| --- | --- | --- |
| `harness_launch_ms` | 3.665 | one warm debug `lt-app --help` |
| `harness_hash_ms` | 0.0163 | SHA-256 of 4 KiB in the gate process |
| `rss_ceiling_bytes` | 23,580,672 | gate process, about 22.5 MiB |
| `idle_wakeup_hz` | 1.000 | idle-to-idle voluntary switches |
| `memory_growth_bytes_per_hour` | 1.992e8 | short-trace slope, not a leak |

Reader `first_preview_ms` and `warm_spread_turn_p95_ms` were not measured.

Resident set rose from 23,248,896 to 23,580,672 bytes across the 5.0 seconds
of samples (about 324 KiB). The least-squares slope of that rise is
199,201,959 bytes/hour, about 190 MiB/hour. That is the short-trace
extrapolation, not evidence of a leak and not evidence of a steady climb. The
64 GiB/hour ceiling is why the process-counter rows stay inside their budgets.
Help and the catalog upgrade exited 0. The bench that day compared the trace
with itself and exited 0 while the help timing and the hash still occupied
`first_preview_ms` and `warm_spread_turn_p95_ms`. Those two names are not
filled from this run anymore. No sample was dropped and no gate step reported
an error.
