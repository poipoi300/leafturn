---
name: "Good first issue: Format plugin"
about: "Propose or implement a standalone format provider plugin via wit/lt-format@1"
title: "[Format Plugin] Support <format name>"
labels:
  - "good first issue"
  - "format-plugin"
assignees: []
---

## Format Overview

- **Format name / extensions**: (e.g., `.qoi`, `.jxl`, `.avif`, `.cb7`)
- **MIME type(s) / magic bytes**:
- **Container or still image**: (still / animated / multi-page / archive)

## Implementation Scope

Format plugins implement the `wit/lt-format@1` contract without requiring
changes to `lt-core` or `lt-ui`.

- Reference implementation: `providers/lt-png/`
- Conformance harness: `providers/conformance/`
- Execution model: prefer a sandboxed `wasm-component` guest (`lt:format@1`)
  when a pure-Rust decoder is available; use a confined `native-worker` only
  for native C/C++ libraries.

## Acceptance Criteria

- [ ] Decoder crate added under `providers/<name>/` with allowed licenses per
  `deny.toml` (or documented as an optional pack if exceptions are needed).
- [ ] Passes the provider conformance suite (`providers/conformance`),
  including truncated inputs, oversized dimensions, and deterministic pixel
  output.
- [ ] Includes synthetic or `CC0-1.0` test fixtures with documented provenance
  in `providers/<crate>/tests/fixtures/README.md` (for example,
  `providers/lt-png/tests/fixtures/README.md`).
- [ ] Builds and passes tests offline (`cargo nextest run --locked --workspace`).
