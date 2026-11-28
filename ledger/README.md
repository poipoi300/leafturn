# NeeView 46.3 parity ledger

Record one `[[rows]]` table per observable behaviour in `ledger/neeview-46.3.toml`.
The stable ID follows the behaviour across renames and platform implementations.
Check each default against the pinned NeeView 46.3 source (`scripts/fetch-neeview-ref.sh`).
The oracle trace format and replay procedure are in [docs/oracle/README.md](../docs/oracle/README.md).

| Field | TOML form and meaning |
| --- | --- |
| `id` | Unique string in its upstream namespace, for example `cmd.NextPage` or `cfg.Book.WideRatio`. |
| `source` | Upstream file path relative to the NeeView 46.3 checkout. Preserve its spelling and case. |
| `defaults` | Table of named upstream values, preserving types, units, bindings and ordering where relevant. Use an empty table when a behaviour has no default. |
| `tier` | One of `P0` (reading), `P1` (daily library), `P2` (long tail) or `P3` (platform-coupled or superseded). |
| `owner` | Exactly one workspace crate name as a string. That crate owns the acceptance result across applicable platforms. |
| `platforms` | Array drawn from `wayland`, `x11`, `macos`, `windows`. State the reason for a platform equivalent or decline in `expected`. |
| `expected` | Observable result given the initial state and action. Include the relevant page IDs, settings change, output or equivalent action. |
| `tests` | Stable test or replay IDs. P0 and P1 rows require at least one, or a `pending` milestone. The ID must resolve to the test that demonstrates the expectation. |
| `status` | Table recording the three outcomes below independently, plus `pending` for a P0 or P1 row that has no test yet. An unmeasured outcome stays false or empty. |

```toml
[rows.status]
input_accepted = false
behaviour_matches = false
verified_on_platform = []
pending = "phase-1"
```

Set `input_accepted` when the command, setting or file is accepted by the relevant
entry point. Set `behaviour_matches` when a test demonstrates the expected result.
Append a platform to `verified_on_platform` only after a passing run on that lane,
with a trace or test result that can be inspected. Update the row in the same PR
as a change to parity behaviour.

## Tests or pending

A test ID has one of two forms, and CI resolves both:

- `test:<crate>::<function>` names a test that every CI lane runs. It resolves
  when a function of that name carries the built-in `#[test]` attribute (not
  a runtime's, such as `#[tokio::test]`) in a source file that a tested target
  of the crate reaches through `mod` declarations. The targets are the ones
  `cargo metadata` reports as built for testing, less any that needs a
  feature, has `harness = false` or starts with `#![no_main]`. The function must not be
  `#[ignore]`d, and neither it, a module above it, nor the top of a file on
  the way may carry `cfg_attr` or any `cfg` other than `cfg(test)`. A
  production function, a comment or string with that name, a file no target
  includes, and a test only some lanes compile do not count. This check reads
  source and runs inside the test suite, so a test a macro generates does not
  resolve. A second check asks the harness: on every lane, CI lists the tests
  with `cargo nextest list` and `cargo run -p xtask -- ledger registered`
  fails for a cited test that is not in the list, is ignored or is filtered
  out (`bash tools/ledger_tests_gate.sh`). That one catches what source cannot
  show, such as an attribute macro that removes a test.
- `replay:<trace>` names an oracle trace. It resolves when
  `oracle/traces/<trace>/trace.json` exists.

A P0 or P1 row without a test must say when it gets one: `status.pending` names a
milestone ID from `[[v1.milestones]]` in [forge.project.toml](../forge.project.toml).
Pending is bounded three ways:

- The milestone must exist and have `done = false`. Marking a milestone done fails
  CI for every row still pending on it, so the row gets its test or is re-planned
  in the same change.
- A P0 row may be pending on `phase-1` or an earlier milestone, and a P1 row on
  `phase-2` or earlier. Roadmap order is the order of the milestones in the file.
- A row with tests carries no `pending`, and `behaviour_matches` or a non-empty
  `verified_on_platform` requires a test ID on any tier.

P2 and P3 rows need neither tests nor `pending` until their phase begins. A seed
rule can still give one the milestone it waits for (`pending = "phase-3"`, by
`ids` only), so a row that was split off a P0 or P1 row points at the phase that
will test it.

Evidence is recorded in the seed by exact row ID. A seed rule that sets `tests`,
`behaviour_matches`, `verified_on_platform` or `pending` must select with `ids`,
never with `prefix` or `group`, so a test is never credited to a row it does not
exercise.

## Rows that cross the reading MVP boundary

A row sits in the tier of the phase that tests it (PLAN §13). When an upstream
setting reaches past what Phase 1 keeps, the seed settles it one of three ways,
and `xtask::reading_mvp_scope_dispositions_are_explicit` holds each named row to
its disposition:

- **Keep** the part Phase 1 has and test it. `cfg.Archive.Zip.IsFileWriteAccessEnabled`
  stays P0 with its default `false` and no native key. The later behaviour is a
  hand-written row (`extra_rows`) in a later tier: `archive.ZipArchive.WriteAccess`
  is P2 and waits for `phase-3`. The Phase 1 behaviour of a later setting is also
  such a row: `mode.PageContent.AnimatedStill`.
- **Move** the row to the phase that delivers it, with the milestone it waits for
  and the issue that decides it. The importer's converters are tracked in #6.
  [RFC 0009](../docs/rfcs/0009-luau-scripting.md) records the Luau scripting
  decision from #9.
- **Decline** a script-only alias or a retired no-op as P3, with the written
  reason in `expected`.

The generator describes a settings property that upstream reads and writes as
round-tripping through UserSetting.json, the settings UI and `nv.Config`. A P0 row
does not claim that: the import is Phase 2 and no script map ships in Phase 1, so
the seed rewrites the sentence for P0 rows and a row says only what its tests
exercise. `behaviour_matches` is set only where the listed tests run the entry
point the `expected` text names and check its result.

## Generating and checking

The ledger is generated. `scripts/fetch-neeview-ref.sh` checks out the pinned
upstream commit into `ref/`, and

```sh
cargo run -p xtask -- ledger generate
```

extracts the rows and joins [seed-46.3.toml](seed-46.3.toml) onto them. Edit the
seed to change a tier, an owner, a platform note or the evidence for a row; edit
the generator in `xtask/src/ledger/` to change what is extracted. The same run
writes `crates/lt-settings/data/neeview-46.3-schema.json`, the settings and
command schema that the NeeView importer reads.

| Command | Needs `ref/` | Checks |
| --- | --- | --- |
| `cargo run -p xtask -- ledger validate` | no | The rules above, on the checked-in ledger. `cargo nextest` runs the same check in CI. |
| `cargo run -p xtask -- ledger check` | yes | The checked-in ledger and schema equal what the generator produces. Run it before committing a seed or generator change. |

ID namespaces: `cmd` (commands, the clone and script patterns and the script
events), `cmdalias` (retired command names), `cmdpreset` (input-scheme and
read-order binding presets), `cfg` (the `Config` tree by JSON path), `mode` (enum
values that select a reading mode), `archive`, `effect`, `panel`, `drag`, `api`
(script members; `nv` is the host object), `susie`, `file` and `cli`.
