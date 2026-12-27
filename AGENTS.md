# Leafturn

Leafturn is a cross-platform image, comic and book reader targeting NeeView 46.3
workflow parity. Roadmap, milestones and open work live in GitHub issues and the
[Leafturn project board](https://github.com/users/poipoi300/projects/2).

## Where code lives

- `crates/lt-*` holds the product crates. Each crate root names its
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
  features; its `lt-media-format` executable serves video pages over `lt:format`.
  `providers/media-fixtures` makes the test clips. `packaging/ffmpeg/` holds the
  LGPL FFmpeg build recipe and SBOM template, and `docs/media/` the media design.
  `xtask` holds developer tooling. Their executable interfaces arrive with the
  first users.
- `workers/lt-scene-worker` renders `.glb` and `.gltf` scenes offscreen. Its
  `lt-scene-worker` executable serves scene pages over `lt:format`, and
  `lt-scene-stream` serves tick-driven camera views over `lt:stream@1`. See
  [RFC 0190](docs/rfcs/0190-3d-scene-worker.md).
- `ledger/` defines the parity row contract. `ledger/neeview-46.3.toml` and
  `crates/lt-settings/data/neeview-46.3-schema.json` are generated from the
  NeeView source; edit `ledger/seed-46.3.toml` or the generator in `xtask`,
  never the generated files. `crates/lt-i18n/locales/` is NeeView's nine
  languages converted to Fluent by `xtask restext2ftl`; change the converter
  in `xtask/src/i18n/`, not the `.ftl` files. `docs/spikes/` holds
  measurement reports, and `docs/rfcs/` holds the public API and schema
  contracts.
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
| Lint | `cargo clippy --locked --workspace --all-targets --keep-going -- -D warnings` |
| Check crate boundaries | `uv run --locked pytest -q tests/test_dependencies.py` |
| Run Rust tests | `cargo nextest run --locked --workspace` |
| Audit dependencies | `uv run --locked python tools/cargo_deny_gate.py` |
| Regenerate the ledger | `scripts/fetch-neeview-ref.sh && cargo run -p xtask -- ledger generate` |
| Check ledger rules | `cargo run -p xtask -- ledger validate` |
| Regenerate the language bundles | `scripts/fetch-neeview-ref.sh && cargo run -p xtask -- restext2ftl` |
| Check the language bundles | `cargo run -p xtask -- restext2ftl --check` |
| Check ledger tests against the harness | `bash tools/ledger_tests_gate.sh` |
| Check release builds are bit-reproducible | `cargo run --locked -p xtask -- repro-check --jobs 4 --work-dir <tmpfs dir>` |
| Print the reproducible-build environment | `cargo run -q --locked -p xtask -- repro-env` |
| Dry-run a NeeView import | `cargo run -p xtask -- import-dry-run <profile dir or backup> [--map 'D:\=/mnt/d']` |
| Check Linux packaging metadata | `cargo run -p xtask -- linux-check` |
| Smoke a signed Linux release | `scripts/check-linux-release.sh target/release <empty dir>` |
| Run commit gates | `uv run --locked pre-commit run --all-files` |
| Run push gates | `uv run --locked pre-commit run --hook-stage pre-push --all-files` |
| Build the LGPL FFmpeg for the media pack | `packaging/ffmpeg/build-lgpl.sh <prefix>` |

## Gate registry and review

The dashboard's `forge.project.toml` checks are the gate registry. Each entry
invokes a named hook at its declared stage. The hook owns the command. The
generic gates (repo hygiene, the TODO gate, Gitleaks, Semgrep, tests under coverage) are forge's,
referenced at the forge commit `.pre-commit-config.yaml` pins; the Rust lint,
crate boundaries, dependency audit and ledger checks are Leafturn's own hooks.
CI calls forge's reusable workflow at the same commit: every lane (Linux, macOS,
Windows) runs both stages, and one coverage gate merges every lane's reports.
`tests/test_registry.py` compares the registry, the hook stages, the forge pins
and the workflow. Change these together, and move both forge pins at once.

Push tests run under LLVM instrumentation. The Rust and Python gate suites each
require at least 90% coverage on changed executable lines against `origin/main`.
For a different base set `DIFF_COVER_COMPARE_BRANCH` to a fetched ref or commit.
Never lower a threshold, disable a check or expand an exclusion to land a change.
The one exclusion is spike binary entry points, `spikes/<name>/src/main.rs` and
files under `spikes/<name>/src/bin/`, where `<name>` is a single spike directory
(the coverage hook's `--exclude-glob` arguments). Spike library code, tests and
everything under `crates/` stay covered, and every other gate applies to spikes.

Clippy warnings fail the build. We opt into the pedantic narrowing and sign-loss
lints because page geometry and byte budgets cross integer widths. Other
pedantic lints need a demonstrated benefit before becoming workspace policy.

Open small PRs with the test evidence a reviewer can reproduce. Sign off commits
for the DCO. A change to WIT, theme tokens, command IDs, the config schema or
the script API requires a lightweight RFC under `docs/rfcs/`.

## Working rules from forge

Leafturn follows forge's working rules, at the forge commit the gates pin:

- [A note from the maintainer](https://github.com/poipoi300/forge/blob/86ab166cd359485d1e31c41ec09e243cd0685ffe/AGENTS.md#a-note-from-the-maintainer)
- [Verifying](https://github.com/poipoi300/forge/blob/86ab166cd359485d1e31c41ec09e243cd0685ffe/AGENTS.md#verifying)
- [Commits](https://github.com/poipoi300/forge/blob/86ab166cd359485d1e31c41ec09e243cd0685ffe/AGENTS.md#commits)
- [Taste](https://github.com/poipoi300/forge/blob/86ab166cd359485d1e31c41ec09e243cd0685ffe/AGENTS.md#taste)
