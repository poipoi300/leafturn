# Maintainers

This document records subsystem and platform ownership, the decision-making
process, and how maintainers join or step down in the Leafturn project.

## Project Lead

- **@poipoi300** — Project founder and lead maintainer

## Subsystem Ownership

Every subsystem has a named owner responsible for reviewing architectural
changes, enforcing crate boundaries, maintaining test coverage, and triaging
issues in that area.

| Subsystem | Paths | Owner |
| --- | --- | --- |
| Reader Core & Input | `crates/lt-core`, `crates/lt-command`, `crates/lt-layout`, `crates/lt-input`, `crates/lt-sched` | @poipoi300 |
| Raster & GPU Effects | `crates/lt-raster`, `crates/lt-fx` | @poipoi300 |
| Format Providers, Plugin Host & Workers | `wit/lt-format@1`, `crates/lt-format-api`, `crates/lt-format-host`, `crates/lt-plugin-fetch`, `providers/*`, `workers/*` | @poipoi300 |
| Catalog, Sources & Settings | `crates/lt-catalog`, `crates/lt-source`, `crates/lt-settings`, `crates/lt-json`, `crates/lt-i18n`, `crates/lt-script` | @poipoi300 |
| UI, Themes & Application Shell | `crates/lt-ui`, `crates/lt-theme`, `crates/lt-app`, `crates/lt-platform` | @poipoi300 |
| Tooling, Ledger, Packaging, Release & CI | `xtask/`, `ledger/`, `oracle/`, `tools/`, `forge.project.toml`, `.github/workflows/` | @poipoi300 |

## Platform Ownership

Leafturn ships natively on Linux, macOS, and Windows. Each platform lane has an
owner accountable for OS integration, packaging, signing, and CI lane health.

| Platform Lane | Scope | Owner |
| --- | --- | --- |
| Linux | Wayland/X11 presentation, portals, Flatpak, Linux worker confinement (`Landlock` + `seccomp`) | @poipoi300 |
| macOS | `aarch64`/`x86_64` builds, Metal/AppKit integration, code signing, notarization, Seatbelt confinement | @poipoi300 |
| Windows | `x86_64` builds, DirectX/Win32 integration, wheel/input parity, signing, winget, Job Object confinement | @poipoi300 |

## Decision Process

### Routine Changes

- Pull requests require review from the relevant subsystem or platform owner
  (or the project lead while ownership is consolidated) and must pass all
  commit and push quality gates defined in `forge.project.toml`.
- All commits must carry a Developer Certificate of Origin sign-off
  (`git commit -s`). Leafturn uses DCO sign-off and does not require a CLA.
- Any behavioral change that diverges from NeeView 46.3 must update its row in
  `ledger/seed-46.3.toml` (and regenerate `ledger/neeview-46.3.toml`) in the
  same pull request.

### Public API Contracts and Lightweight RFCs

Changes to the four stable public contracts require a lightweight RFC under
`docs/rfcs/` before implementation merges:

1. **WIT provider interfaces** (`wit/lt-format@1` and `crates/lt-format-api`)
2. **Theme tokens and schema** (`crates/lt-theme/data/reader-theme.schema.json`)
3. **Command IDs and parameter contracts** (`crates/lt-command`, `docs/rfcs/0001-command-ids.md`)
4. **Configuration, keymap, and library schemas** (`crates/lt-settings`, `crates/lt-catalog`)

From 1.0 onward, semantic versioning applies to all four contracts.

### Consensus and Escalation

- Maintainers aim for lazy consensus on routine design questions and explicit
  consensus on cross-subsystem changes and RFCs.
- If a discussion stalls without consensus after reasonable iteration, the
  relevant subsystem owner decides for single-subsystem questions, and the
  project lead breaks ties on cross-cutting architecture, security, or release
  decisions.

## Onboarding New Maintainers

Leafturn welcomes additional subsystem and platform maintainers as the
contributor base grows.

1. **Demonstrated stewardship**: a contributor consistently lands well-tested
   changes, reviews pull requests constructively, and respects crate boundaries
   and NeeView parity rules in a subsystem or platform lane.
2. **Nomination**: any active maintainer may nominate the contributor by opening
   a maintainer discussion or pull request updating this file.
3. **Approval**: onboarding requires agreement from the project lead and no
   unresolved objections from active maintainers of the affected area.
4. **Access**: new maintainers receive triage/write permissions scoped to their
   role and commit to following `CODE_OF_CONDUCT.md` and `SECURITY.md`.

## Emeritus Policy

- **Voluntary step-down**: a maintainer may step down at any time by opening a
  pull request moving their name to the Emeritus section below.
- **Inactivity**: after six months with no commits, reviews, or issue triage,
  the project lead will reach out privately to check whether the maintainer
  wishes to remain active or move to Emeritus status.
- **Access hygiene**: write, release, and security advisory permissions are
  revoked promptly when a maintainer moves to Emeritus status.
- **Returning**: Emeritus maintainers may return to active status upon renewed
  participation and confirmation from the project lead.

### Emeritus Maintainers

*None yet.*
