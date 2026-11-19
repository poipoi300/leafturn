# NeeView 46.3 parity ledger

Record one `[[rows]]` table per observable behaviour in `ledger/neeview-46.3.toml`.
The stable ID follows the behaviour across renames and platform implementations.
Start with the inventory in [the parity plan](../docs/council/grok-parity.md) and
check each default against the pinned 46.3 source. The full contract and replay
procedure are in [PLAN §3](../PLAN.md#3-parity-what-it-means-and-how-its-tracked).

| Field | TOML form and meaning |
| --- | --- |
| `id` | Unique string in its upstream namespace, for example `cmd.NextPage` or `cfg.Book.WideRatio`. |
| `source` | Upstream file path relative to the NeeView 46.3 checkout. Preserve its spelling and case. |
| `defaults` | Table of named upstream values, preserving types, units, bindings and ordering where relevant. Use an empty table when a behaviour has no default. |
| `tier` | One of `P0` (reading), `P1` (daily library), `P2` (long tail) or `P3` (platform-coupled or superseded). |
| `owner` | Exactly one workspace crate name as a string. That crate owns the acceptance result across applicable platforms. |
| `platforms` | Array drawn from `wayland`, `x11`, `macos`, `windows`. State the reason for a platform equivalent or decline in `expected`. |
| `expected` | Observable result given the initial state and action. Include the relevant page IDs, settings change, output or equivalent action. |
| `tests` | Stable test or replay IDs. P0 and P1 rows require at least one. The ID must resolve to the test that demonstrates the expectation. |
| `status` | Table recording the three outcomes below independently. An unmeasured outcome stays false or empty. |

```toml
[rows.status]
input_accepted = false
behaviour_matches = false
verified_on_platform = []
```

Set `input_accepted` when the command, setting or file is accepted by the relevant
entry point. Set `behaviour_matches` when a test demonstrates the expected result.
Append a platform to `verified_on_platform` only after a passing run on that lane,
with a trace or test result that can be inspected. Update the row in the same PR
as a change to parity behaviour.
