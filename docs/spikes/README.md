# Phase 0 spike reports

Use one report per spike A–F. Record the outcome even when a spike fails. Take
the time box and pass/fail criteria from [PLAN §13](../../PLAN.md#13-roadmap)
and the reference profiles and latency budgets from [PLAN §12](../../PLAN.md#12-performance-budgets).

## Harness layout

Put each harness in `spikes/<name>/`, add it to the workspace members and set
`publish = false`. Keep the measurement logic in library modules with tests and
make the binary a thin entry point. The diff-coverage gate exempts only
`spikes/<name>/src/main.rs` and files under `spikes/<name>/src/bin/`, where
`<name>` is the spike directory itself, never a nested path. Spike directory
names must match `[A-Za-z0-9][A-Za-z0-9._-]*`. Formatting, clippy, dependency
policy, the dependency rule and nextest still apply, and so does diff coverage
for library code. Never move logic into a binary to avoid coverage.

## Question

Name the spike, the decision it informs and the uncertainty the experiment must
resolve. For A and B, record the first-week Wayland CBZ/CBR result.

## Setup

Record the Leafturn revision, Kit/toolchain/backend versions, OS and window system,
CPU, GPU, driver, RAM, storage, display resolution and refresh rate. Identify the
fixture and its hash, exact command, run count and cache state. Distinguish OS-cold,
app-cold and warm runs.

## Pass criteria

List each required scenario and lane with its threshold, unit and statistic before
running the experiment. Identify the failure disposition and time box from the plan.

## Results

| Scenario and lane | Run count | Raw samples or trace path | Measured result and unit | Threshold | Pass/fail |
| --- | --- | --- | --- | --- | --- |

Preserve raw numbers alongside the summary, including failures and incomplete
runs. Link reproducible trace artifacts and save long-running traces at least
every two minutes.

## Decision

Record pass, fail or inconclusive against each criterion. State the backend,
scope change or retry the evidence supports and what this permits Phase 1 to start.

## Follow-ups

List the owner, next experiment or issue, and the condition for closing each
open question. Identify which measurements must be repeated on a Kit upgrade.
