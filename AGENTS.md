# Leafturn

Leafturn is a cross-platform image, comic and book reader targeting NeeView 46.3
workflow parity. Start with [PLAN.md](PLAN.md). Phase 0 tests feasibility on
Wayland, X11, macOS and Windows before Phase 1 implements the reading MVP.

## Where code lives

- `crates/lt-*` holds the product crates in PLAN §4.1. Each crate root names its
  responsibilities and permitted dependencies. Only `lt-ui` and `lt-app` may
  pull in GPUI. The executable entry point is `lt-app`.
- `lt-core` owns the pure reader model. Its dependency allow-list starts empty.
  To add a pure data or maths crate, review its entire resolved tree in
  `tools/dependency_policy.py`. Keep IO, codecs and UI in their owning crates.
- `spikes/<name>/` holds a Phase 0 measurement harness as a workspace member with
  `publish = false`. Its logic lives in tested library modules behind a thin
  binary. See [the spike template](docs/spikes/README.md).
- `workers/lt-codec-worker` holds the worker-side library. `workers/lt-media-worker`
  serves `lt:stream@1` and hosts the FFmpeg, GStreamer and libmpv backends behind
  features; `providers/media-fixtures` makes the test clips. `xtask` holds
  developer tooling. Their executable interfaces arrive with the first users.
- `ledger/` defines the parity row contract. `ledger/neeview-46.3.toml` and
  `crates/lt-settings/data/neeview-46.3-schema.json` are generated from the
  NeeView source; edit `ledger/seed-46.3.toml` or the generator in `xtask`,
  never the generated files. `docs/spikes/` holds measurement reports.
  PLAN §§11–13 govern provenance, release gates and performance budgets.
- `oracle/` holds the capture tooling, cases and traces for the Windows
  reference runs described in `docs/oracle/`. `NOTICE` credits upstream;
  extend it when translating more NeeView material.
- `tests/` exercises build policy. Product tests live beside their Rust units
  or in the owning crate's `tests/`. Keep GUI and audio tests isolated.

## Commands

Use rustup and Cargo for Rust. Run the Python gate tools through uv and commit
both lockfiles. See the README setup section for dependencies and hook installation.

| Task | Command |
| --- | --- |
| Build | `cargo build --locked --workspace` |
| Format | `cargo fmt --all` |
| Lint | `cargo clippy --locked --workspace --all-targets -- -D warnings` |
| Check crate boundaries | `uv run --locked pytest -q tests/test_dependencies.py` |
| Run Rust tests | `cargo nextest run --locked --workspace` |
| Audit dependencies | `cargo deny check` |
| Regenerate the ledger | `scripts/fetch-neeview-ref.sh && cargo run -p xtask -- ledger generate` |
| Check ledger rules | `cargo run -p xtask -- ledger validate` |
| Check ledger tests against the harness | `bash tools/ledger_tests_gate.sh` |
| Dry-run a NeeView import | `cargo run -p xtask -- import-dry-run <profile dir or backup> [--map 'D:\=/mnt/d']` |
| Run commit gates | `uv run --locked pre-commit run --all-files` |
| Run push gates | `uv run --locked pre-commit run --hook-stage pre-push --all-files` |

## Gate registry and review

The dashboard's `forge.project.toml` checks are the gate registry. Each entry
invokes a named hook at its declared stage. The hook owns the command. Linux CI
runs the commit stage, audit and nextest on every push and PR. Every lane also
holds the ledger's test IDs to the tests its own harness lists. PRs and pushes to
main combine Linux, macOS and Windows coverage. A main push compares its two tips. `tests/test_registry.py` compares the registry, hook stages
and executable workflow steps. Change these together.

Push tests run under LLVM instrumentation. The Rust and Python gate suites each
require at least 90% coverage on changed executable lines against `origin/main`.
For a different base set `DIFF_COVER_COMPARE_BRANCH` to a fetched ref or commit.
Never lower a threshold, disable a check or expand an exclusion to land a change.
The one exclusion is spike binary entry points, `spikes/<name>/src/main.rs` and
files under `spikes/<name>/src/bin/`, where `<name>` is a single spike directory
(`tools/spike_coverage_excludes.sh` lists them literally). Spike library code,
tests and everything under `crates/` stay covered, and every other gate applies
to spikes.

Clippy warnings fail the build. We opt into the pedantic narrowing and sign-loss
lints because page geometry and byte budgets cross integer widths. Other
pedantic lints need a demonstrated benefit before becoming workspace policy.

Open small PRs with the test evidence a reviewer can reproduce. Sign off commits
for the DCO. A change to WIT, theme tokens, command IDs or the config schema
requires the lightweight RFC described in PLAN §11.

## A note from the maintainer

I like broad, general solutions — but never at the cost of design,
performance, or flexibility. Write structure, not quick fixes. Never implement
"for simplicity" or "defensively"; handle what the spec requires and fail
loudly otherwise. Use the existing, correct tool instead of hand-rolling one.
Never assume data shape or content — verify. No fragile systems: no reliance
on undefined ordering, and every field is identifiable at every point in the
program.

Treat the rest of this document as good defaults, not hard rules. If a rule
here fights the task in front of you, say so loudly and get sign-off before
breaking it.

## Verifying

- A task is done when the gates pass, not when the edit is written. Run the
  relevant commands and report their real output — never declare success from
  the diff.
- Smallest proof first: the tests you touched, then the commit-stage gates.
- Bug fixes ship with the regression test that would have caught them.
- Test names state the behavior pinned, not the function called.

## Commits

- Small, complete increments: each commit passes all commit-stage gates and
  contains one coherent change with its tests. No WIP commits, no giant final
  commit.
- Imperative mood, capitalized subject, ≤50 chars, no trailing punctuation.
  Body only when it adds what the subject can't: wrap at 72, blank line after
  the subject, explain why rather than what.

## Taste

- Guard clauses first; handle edge cases early and exit.
- Abstract only when there is churn, or when one logical change would
  otherwise require edits in multiple files. Premature abstraction is a
  defect.
- Prefer renaming to explaining. Comments carry constraints the code can't
  say — invariants, external contracts, non-obvious "why". Never narrate the
  change you just made or reference the session that produced it.
- Types exhaustive but non-restrictive: `Iterable` over `list` for
  parameters, Python 3.12+ syntax.
- No `try/except` that swallows errors, no dead config knobs, no
  commented-out code, no debug statements.
