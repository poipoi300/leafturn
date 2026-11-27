---
name: "Good first issue: Reader theme"
about: "Propose or contribute a reader theme JSON/JSON5 file"
title: "[Theme] Add <theme name>"
labels:
  - "good first issue"
  - "theme"
assignees: []
---

## Theme Overview

- **Theme name**:
- **Appearance mode**: (`light` / `dark` / high-contrast)
- **Visual inspiration / palette provenance**: (original work or compatible
  open-source license — do not copy NeeView's bundled themes verbatim)

## Implementation Scope

Reader themes are standalone JSON or JSON5 files validated against
`crates/lt-theme/data/reader-theme.schema.json`. No Rust code changes are
required to author and preview a theme.

- Token contracts: `docs/rfcs/0047-reader-theme-tokens.md` and
  `docs/rfcs/0092-list-row-state-tokens.md`
- Built-in starting point: `crates/lt-ui/data/reader-themes.json`
- Live preview command: `cargo run -p lt-app -- --theme-file path/to/theme.json`

## Acceptance Criteria

- [ ] Validates cleanly against `crates/lt-theme/data/reader-theme.schema.json`.
- [ ] Meets readable contrast for OSD text, focus rings, and list row states.
- [ ] Honors reduced motion (`motion.transition: 0` when appropriate) and safe
  fallback tokens.
- [ ] Declares original authorship or compatible open-source attribution for
  inclusion in `NOTICE` / `docs/governance/attribution-audit.md`.
