# Release gates

Nightly GPUI Kit canary, packaged install and upgrade, and the long-session
soak live outside the pull-request workflow. The library is
`tools/release_gates` (`python3 -m tools.release_gates`). Catalog migration
goes through `cargo run -p xtask -- gates upgrade`, which opens the library
with `lt-catalog`.

## Commands

```text
python3 -m tools.release_gates plan --all
python3 -m tools.release_gates plan --channel linux-flatpak
python3 -m tools.release_gates verify-linux \
  --binary target/debug/lt-app --prefix /tmp/leafturn-prefix \
  --work /tmp/leafturn-work --upgrader rust --offline auto
python3 -m tools.release_gates soak \
  --trace soak.jsonl --duration-secs 20 \
  --checkpoint-interval-secs 120 --sample-interval-secs 1 \
  --first-preview-ms 1
python3 -m tools.release_gates bench-gate \
  --trace soak.jsonl --baseline baseline.json --budgets budgets.json \
  --threshold 0.10 --json-out bench.json
python3 -m tools.release_gates canary-apply \
  --workspace . --state /tmp/canary-state --kit-ref main --fast false
python3 -m tools.release_gates canary-restore --state /tmp/canary-state
python3 -m tools.release_gates canary-summary \
  --kit-ref main --fast false --check-exit 0 --smoke-exit 0 --restored true
```

`plan` prints the five steps for one channel, or every channel with `--all`.
`verify-linux` is the step that runs on a Linux host. `soak` appends a JSONL
trace and copies it to `TRACE.checkpoint`. `bench-gate` exits 1 when a metric
misses its absolute budget or confirms a relative regression. `canary-apply`
and `canary-restore` are a pair: apply writes a state directory outside the
repo and restore puts the original manifest bytes back.

## Package channels

Each channel has the same five steps: cold install, file-manager activation,
offline open, library upgrade, and clean uninstall.

| Id | Package | What `plan` describes |
| --- | --- | --- |
| `linux-flatpak` | Flatpak | `flatpak install`, exported desktop metadata, `flatpak run --unshare=network` |
| `linux-appimage` | AppImage | mark the image executable, extract its desktop file, `unshare --net` |
| `macos-dmg` | DMG | `hdiutil attach`, Launch Services registration, proxy-disabled `open` |
| `windows-msi-msix` | MSI/MSIX | quiet `msiexec`, ProgID and AppX handler, proxy-disabled launch |
| `windows-portable-zip` | portable ZIP | expand beside a prefix, per-user handler, proxy-disabled `--help` |

`plan` does not install those packages. It is the dry run used on macOS and
Windows runners, and in unit tests, so those hosts are not required to describe
the steps.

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
`PULSE_SERVER`, `SWAYSOCK`, and `DBUS_SESSION_BUS_ADDRESS`. The smoke command
is `--help`. The harness does not pass a book path or `--blank`.

## Catalog upgrade

The fixture matches `crates/lt-catalog` schema v1: application id
`0x4C544C42`, `user_version` 1, one native book, and one history row at tick
50. The upgrade opens that file with `Catalog::open`, which applies v2 and
writes `library.sqlite.v1.previous`. When the bookmark table is empty it
inserts one bookmark at tick 60. A second open must show the same history and
the same bookmark. An empty history, a relative book path, or a SQLite file
that is not a Leafturn library is an error.

`verify-linux --upgrader rust` shells out to xtask for that open.
`--upgrader python` applies the same SQL in-process and is what the unit tests
use for the portable ZIP. The xtask path is covered by `xtask` tests and by
the local run below.

## GPUI Kit canary

`.github/workflows/kit-canary.yml` runs at 06:17 UTC and on
`workflow_dispatch`. The matrix has two legs: `kit-main`, and `gpui-fast` when
the dispatch input asks for it (the schedule always runs both). Inputs
`kit_ref` and `fast_ref` default to `main` and are passed through the
environment, not interpolated into the shell script.

`canary-apply` relaxes an exact `gpui-kit = "=0.10.0"` pin to `>=0.10.0`,
because a git `main` version does not satisfy the exact pin, and appends
`[patch.crates-io]` to the workspace manifest. The kit leg patches `gpui-kit`
from `https://github.com/longbridge/gpui-kit`. That checkout carries the
`gpui-pre` pin Kit was built with, which is how `gpui-pre` moves on that leg.
The fast leg also patches the `gpui-pre`, `gpui-pre-macros`,
`gpui-pre-platform`, `gpui-pre-reqwest-client`, `gpui-pre-sum-tree`, and
`gpui-pre-web` names from `https://github.com/longbridge/gpui-fast`, which
publishes those names as compat shims. A `[patch]` table that is already
present is refused. Refs that contain `..` or a quote are refused.

The helper also writes `.cargo/config.toml` with `git-fetch-with-cli = true`.
Cargo reads `[patch]` from the manifest, not from that file. Original bytes,
including `Cargo.lock`, are stored under the state directory. `canary-restore`
writes them back and removes files the apply step created. The workflow runs
restore even when the check fails, then uploads a JSON summary
(`schema` 1, package list, check exit, smoke exit, `compatible`) on every
outcome. `cargo check` in that job is not `--locked`: the patch is allowed to
update the lockfile in the runner checkout only.

Do not run `canary-apply` in a checkout you are about to commit. The unit
tests use a temporary workspace.

## Soak and benchmark gate

`soak` rejects a checkpoint interval of 0 or below, and any interval above 120
seconds. The sample interval has to be greater than 0 and no larger than the
checkpoint interval. Each sample is appended and flushed. A snapshot of the
trace is copied at least once per checkpoint interval, and once more when the
run ends. The copy replaces `TRACE.checkpoint`, so a finished run leaves the
final trace there. A crash loses the samples taken after the last copy, which
is at most one interval.

`bench-gate` compares each derived metric with an absolute budget and with a
baseline. Higher is worse. A relative regression is
`(actual - baseline) / abs(baseline) >= threshold`, with the default threshold
`0.10`. The ratio uses decimal arithmetic so 10% is exact. A baseline of 0
skips the relative check. An improvement is not a regression. Noise under the
threshold is not a failure. A missing metric is an error. The text report is a
table with `ok`, `REGRESSION`, and `BUDGET`.

Derived metrics:

| Metric | Meaning in the default sampler |
| --- | --- |
| `first_preview_ms` | Caller-supplied launch time, copied onto every row |
| `warm_spread_turn_p95_ms` | Nearest-rank p95 of `spread_turn_ms` after the first sample |
| `rss_ceiling_bytes` | Maximum resident set in the trace |
| `idle_wakeup_hz` | Voluntary context-switch delta over time, preferring idle rows |
| `memory_growth_bytes_per_hour` | Least-squares slope of RSS against hours |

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
pass a tighter `--budgets` file. A debug `lt-app --help` over 5000 ms still
fails the default first-preview ceiling.

`.github/workflows/release-gates.yml` is `workflow_dispatch` only. One job
plans every channel, runs the soak, and judges it on `ubuntu-latest`,
`macos-latest`, and `windows-latest`. The Linux job builds `lt-app` and runs
`verify-linux`. Both upload their artifacts on failure. Actions are pinned to
the same 40-character SHAs as `.github/workflows/ci.yml`, with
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
That is clap parsing arguments. A reader first-preview number would time an
open of a book in a headless compositor and would use a release build.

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
covered by the unit test that drives a fake clock. Injected first-preview was
the 3.665 ms above.

| Metric | This trace | Result against the default ceiling |
| --- | --- | --- |
| `first_preview_ms` | 3.665 | ok |
| `warm_spread_turn_p95_ms` | 0.0163 | ok (hash stand-in, not a page turn) |
| `rss_ceiling_bytes` | 23,580,672 | ok (gate process, about 22.5 MiB) |
| `idle_wakeup_hz` | 1.000 | ok |
| `memory_growth_bytes_per_hour` | 1.992e8 | ok |

Resident set rose from 23,248,896 to 23,580,672 bytes across the 5.0 seconds
of samples (about 324 KiB). The least-squares slope of that rise is
199,201,959 bytes/hour, about 190 MiB/hour. That is the short-trace
extrapolation, not evidence of a leak and not evidence of a steady climb. The
64 GiB/hour ceiling is why this demo stays `ok`. Bench exit code was 0. Help
and the catalog upgrade exited 0. No sample was dropped and no gate step
reported an error.
