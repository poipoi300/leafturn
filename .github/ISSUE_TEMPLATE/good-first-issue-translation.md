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

`crates/lt-i18n` (currently a stub crate) is the planned home for Fluent
(`.ftl`) localization bundles. Translations will not require core reader or UI
layout changes once the bundle loader lands.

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
- [ ] Preserves original message keys and placeholder names so the bundle
  integrates cleanly once the `crates/lt-i18n` loader is implemented.
- [ ] All commits are DCO-signed (`git commit -s`).
