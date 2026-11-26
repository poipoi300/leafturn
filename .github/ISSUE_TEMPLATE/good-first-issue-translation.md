---
name: "Good first issue: Translation"
about: "Add or improve a Fluent localization bundle in crates/lt-i18n"
title: "[i18n] Add <language / BCP 47 locale> translation"
labels:
  - "good first issue"
  - "i18n"
assignees: []
---

## Locale Overview

- **Language name**: (e.g., French, Japanese, German, Spanish)
- **BCP 47 locale tag**: (e.g., `fr`, `ja`, `de`, `es`)
- **Pluralization / RTL notes**: (any script direction or plural-form details)

## Implementation Scope

Leafturn stores localized strings as Fluent (`.ftl`) bundles in
`crates/lt-i18n`. Translations require no core reader or UI layout changes.

- Author original translations under the repository's `MIT OR Apache-2.0`
  license; do not copy NeeView's `.restext` files directly without provenance
  review and `NOTICE` updates.
- Keep command identifiers and setting keys intact (only localize user-facing
  labels, tooltips, and descriptions).

## Acceptance Criteria

- [ ] Fluent bundle parses cleanly with zero syntax errors or missing message
  placeholders.
- [ ] Covers core reader toolbar controls, settings categories, and error
  messages.
- [ ] Includes a unit test verifying bundle loading and placeholder
  substitution in `crates/lt-i18n`.
- [ ] All commits are DCO-signed (`git commit -s`).
