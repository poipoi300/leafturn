# Attribution, License Audit, and Pre-Launch Governance Checklist

This document records the attribution audit for `NOTICE`, bundled assets,
third-party Cargo dependencies, release SBOM generation, and the remaining
pre-launch governance steps for Leafturn.

## 1. `NOTICE` Audit

`NOTICE` at the repository root was audited against the codebase on 2026-11-26
and re-checked against the shipped data on 2026-12-18 (#377):

- **Independence statement**: clearly states that Leafturn is an independent
  project compatible with and inspired by NeeView, and is neither affiliated
  with nor endorsed by NeeView's author.
- **NeeView 46.3 provenance**: cites `https://github.com/neelabo/NeeView`,
  release `46.3` (commit `686a43362dc4b3c9f2ea014240dbba2d0e9fbcaa`) and
  release `39.5` (commit `bb4cb2a145d6cd97166f9f6dc3c8bfe3ffb24c91`) for the
  legacy page-mark layout, and enumerates each derived module and generated
  file: the generated `ledger/neeview-46.3.toml` and
  `crates/lt-settings/data/neeview-46.3-schema.json`; translated or ported
  rules in `lt-core`, `lt-command`, `lt-input`, `lt-catalog`, `lt-script`
  (including Luau test fixtures ported from NeeView's `SampleScripts/`),
  `lt-settings`, `lt-layout`, `lt-theme` and `lt-ui`; folder recursion, path
  exclusion, natural page order and ZIP ordering rules; and the `.restext`
  converter in `xtask/src/i18n/`.
- **NeeView material shipped in the application**: `crates/lt-i18n/locales/`
  holds NeeView's interface text in its nine languages, including the work of
  NeeView's translators, converted to Fluent by `xtask restext2ftl`; each file
  carries its provenance and the MIT licence. `crates/lt-theme/data/neeview/`
  holds NeeView's five built-in themes, unmodified apart from trailing
  whitespace and final newlines. Both are compiled into the application.
- **Clean-room boundary**: `NOTICE` states: "Apart from those translations and
  five theme files, no NeeView source file, theme, icon or binary is included
  in this repository."
- **Upstream MIT notice**: includes the full MIT license text with copyright
  `Copyright (c) 2016-2026 Ito Mitsuhiro (nee)`.
- **GPUI Kit theme data**: credits `gpui-component` `0.10.0` (`Apache-2.0`,
  copy in `crates/lt-theme/data/LICENSE-APACHE`) for
  `crates/lt-theme/tests/fixtures/kit-default.json` and the color scales in
  `crates/lt-theme/data/kit-palette.json` (which upstream attributes to
  shadcn).
- **PDF rendering**: records that `providers/lt-pdf` binds PDFium at run time
  and does not ship it, what a package that includes PDFium must carry, and
  that the pure-Rust backend's `hayro` embeds the fourteen standard PDF fonts
  as Foxit Type 1 fonts under BSD-3-Clause.

Workspace crates declare `license = "MIT OR Apache-2.0"` in `Cargo.toml`, and
the root `LICENSE-MIT` and `LICENSE-APACHE` files carry both texts.

## 2. Bundled Assets Audit

Every non-code asset checked into the repository was audited by category:

| Category | Paths | Provenance & License | Status |
| --- | --- | --- | --- |
| **Fonts** | `fixtures/svg/worker-glyph.ttf` (tests only) | Leafturn ships no font file of its own; UI text uses OS system fonts through GPUI. One test font is checked in, outside `crates/`, and embedded only by SVG tests; its provenance is not recorded yet (#421). The pure-Rust PDF backend's `hayro` embeds the fourteen standard PDF fonts in the binary (Foxit, BSD-3-Clause, credited in `NOTICE`). | Test font provenance open |
| **Icons** | `crates/lt-ui/data/icons/{chevron-down,dark,file,light,loading,settings,system}.svg` | Seven minimal 16×16 monochrome SVGs authored directly in this repository (commits `84dab73`, `e621263`, `8b9b424`, `91ae47bd`); `MIT OR Apache-2.0`. No NeeView or third-party icon packs are bundled. | Verified |
| **Built-in themes** | `crates/lt-ui/data/reader-themes.json` | Original Leafturn Light, Dark, and Safe themes; `MIT OR Apache-2.0`. | Verified |
| **NeeView translations** | `crates/lt-i18n/locales/` | NeeView 46.3's interface text in nine languages, including the work of NeeView's translators, converted to Fluent by `xtask restext2ftl`; `MIT`, credited in `NOTICE` and in each file. Shipped in the application. | Verified |
| **NeeView themes** | `crates/lt-theme/data/neeview/{DarkTheme,LightTheme,HighContrastTheme,DarkMonochromeTheme,LightMonochromeTheme}.json` | NeeView 46.3's five built-in themes, unmodified apart from trailing whitespace and final newlines; `MIT`, credited in `NOTICE`. Shipped in the application so that themes based on `themes://` import. | Verified |
| **Theme palette & schema** | `crates/lt-theme/data/kit-palette.json`, `crates/lt-theme/tests/fixtures/kit-default.json`, `crates/lt-theme/data/reader-theme.schema.json` | `kit-palette.json` and `kit-default.json` from `gpui-component` `0.10.0` (`Apache-2.0`, credited in `NOTICE` and `crates/lt-theme/data/LICENSE-APACHE`); schema is original (`MIT OR Apache-2.0`). | Verified |
| **Generated NeeView schema & ledger** | `crates/lt-settings/data/neeview-46.3-schema.json`, `ledger/neeview-46.3.toml` | Generated by `xtask` from pinned NeeView 46.3 metadata (`MIT`, credited in `NOTICE`). | Verified |
| **Test archives & still fixtures** | `fixtures/baseline-stills/pages.cbz`, `fixtures/kill-test/sample.{cbz,cbr}`, `providers/lt-png/tests/fixtures/rgba-{41,64}-adam7.png`, `providers/lt-heif/tests/fixtures/{gradient-512,precision-rotated-10bit}.heic`, `providers/lt-heif/tests/fixtures/precision-srgb.icc` (the Little CMS built-in sRGB profile, "No copyright, use freely") | Synthetic geometric/gradient test media generated by repo scripts, the HEIF files encoded from them with libheif's `heif-enc` as their README records; dedicated to the public domain under `CC0-1.0` (generators under `MIT OR Apache-2.0`), except `precision-srgb.icc`, which keeps Little CMS's "No copyright, use freely". | Verified |
| **Ported NeeView sample scripts** | `crates/lt-script/tests/fixtures/luau/` | Luau ports of NeeView 46.3 `SampleScripts/`, each named after the sample it follows; `MIT`, credited in `NOTICE`. Tests only. | Verified |
| **Large-still & settings fixtures** | `fixtures/large-stills/`, `fixtures/natural-sort/`, `crates/lt-settings/tests/fixtures/` | Procedural generators and hand-authored JSON test profiles (`MIT OR Apache-2.0`; schema shapes derived from NeeView 46.3/39.5 `MIT`). | Verified |
| **Docs & oracle screenshots** | `docs/**/*.png`, `oracle/samples/**/*.png` | Project-captured screenshots of synthetic test fixtures used for visual verification (`MIT OR Apache-2.0`). | Verified |

## 3. Workspace Dependency License Audit

Cross-checking `Cargo.lock` and `cargo metadata --locked --format-version 1`
against `deny.toml` (audited 2026-11-26):

- **Total locked packages**: 1,034 packages across 39 workspace members; every
  locked package carries an explicit SPDX license expression (0 missing
  license fields).
- **Allowed permissive/weak-copyleft licenses (`deny.toml`)**: `0BSD`,
  `Apache-2.0`, `Apache-2.0 WITH LLVM-exception`, `BSD-2-Clause`,
  `BSD-3-Clause`, `CC0-1.0`, `ISC`, `MIT`, `MPL-2.0`, `Unicode-3.0`, `Zlib`.
- **Dual-licensed crates with copyleft alternatives**: `self_cell`
  (`Apache-2.0 OR GPL-2.0-only`), `r-efi` (`MIT OR Apache-2.0 OR
  LGPL-2.1-or-later`), and `ryu` (`Apache-2.0 OR BSL-1.0`) are used strictly
  under their `Apache-2.0` / `MIT` terms (`tests/test_licenses.py` guards
  against admitting `GPL-2.0-only` or `LGPL-2.1-or-later`).
- **MPL-2.0 crates**: `dwrote` (Windows text stack via GPUI), `option-ext`,
  and build-time `cbindgen`. Release distributions shipping binaries that link
  MPL-2.0 crates must preserve their notices and point recipients to the
  corresponding source (handled via shipped SBOMs and `NOTICE`).
- **Optional media worker exceptions (`deny.toml`)**:
  - `ffmpeg-next` / `ffmpeg-sys-next` (`WTFPL`) and `libmpv2-sys` (`LGPL-2.1`)
    are isolated to `workers/lt-media-worker`, which ships as a separable
    optional executable pack rather than linking into `lt-app`.
  - Under `LGPL-2.1`, recipients can relink or swap the standalone media worker
    binary; source coordinates are recorded in the release SBOM.
- **Dev/fuzz-only crates**: `libfuzzer-sys` (`(MIT OR Apache-2.0) AND NCSA`) is
  not linked into release binaries.
- **Advisory policy (`deny.toml`)**: audited with `cargo-deny 0.22.3`
  (default workspace scope for unmaintained notices; vulnerabilities and yanked
  crates enforced across the full dependency graph). One unmaintained-crate
  notice (`RUSTSEC-2026-0192` for `ttf-parser` 0.25.1, direct in `lt-image` per
  RFC 0163 and transitive via `lt-image`'s `usvg`/`resvg` 0.46.0 and
  `gpui-kit =0.10.0`, audited 2026-12-16) is ignored with documented paths and
  verified by `tests/test_advisories.py`. No vulnerability or unsound advisory
  is ignored. The workspace-scope check no longer needs the `chrono` waiver
  (`RUSTSEC-2026-0543`). `chrono` 0.4.45 remains transitive through
  `gpui-kit =0.10.0` and through `lt-pdf` via `pdfium-render` 0.9.6.

## 4. Release SBOM Generation

Every release artifact ships deterministic **SPDX 2.3 JSON** (`*.spdx.json`)
and **CycloneDX 1.5 JSON** (`*.cdx.json`) Software Bills of Materials generated
by `tools/sbom/generate_sbom.py`:

```sh
SOURCE_DATE_EPOCH=$(git log -1 --format=%ct) \
  uv run --locked python tools/sbom/generate_sbom.py \
    --artifact dist/leafturn-0.1.0-x86_64-linux.tar.gz \
    --out-dir dist/sbom
```

Key properties verified by `tests/test_sbom.py`:

- Covers every locked crate in `Cargo.lock` enriched with `cargo metadata`.
- Normalizes legacy Cargo `/` license separators to valid SPDX `OR` expressions.
- Emits `pkg:cargo/<name>@<version>` PURLs, `SHA-256` artifact and crate
  checksums, and resolved dependency edges.
- Uses `SOURCE_DATE_EPOCH` and deterministic UUIDv5 serial numbers so repeated
  runs produce byte-for-byte identical outputs.

## 5. Pre-Launch Checklist

### Completed and Verified In-Repo

- [x] `NOTICE` credits NeeView 46.3 (`MIT`, Ito Mitsuhiro / neelabo),
  including the translations and five themes it ships, and GPUI Kit `0.10.0`
  (`Apache-2.0`).
- [x] Root `LICENSE-MIT` and `LICENSE-APACHE` files match `Cargo.toml`'s
  `MIT OR Apache-2.0` and ship in the release packages.
- [x] Every row of the table above audited with documented licenses, except
  the test font's provenance.
- [x] `MAINTAINERS.md`, `CODE_OF_CONDUCT.md`, and `SECURITY.md` checked in.
- [x] Good-first-issue templates for format plugins, themes, and translations
  checked in under `.github/ISSUE_TEMPLATE/`.
- [x] Deterministic SPDX 2.3 and CycloneDX 1.5 SBOM generator implemented and
  tested under `tools/sbom/` and `tests/test_sbom.py`.
- [x] `cargo-deny` license allow-list and advisory audit enforced in CI.

### Requires Human Action Before Public Launch

- [ ] **Trademark and name clearance**: complete trademark searches
  (USPTO/EUIPO/WIPO/JPO) and package-registry/organization checks (GitHub,
  Flathub, Homebrew, winget, crates.io) for the final release name. ("Leafturn"
  is a working name checked free on crates.io on 2026-11-19; backup candidates
  recorded in planning include Tobira and FolioTurn.)
- [ ] **Enable GitHub Private Vulnerability Reporting**: verify that Private
  Vulnerability Reporting is enabled in `poipoi300/leafturn` repository
  security settings so the link in `SECURITY.md` accepts reports.
- [ ] **Dedicated conduct contact**: optionally publish a dedicated conduct
  email address in `CODE_OF_CONDUCT.md` once the project domain is provisioned.
- [ ] **Seed live good-first-issues**: open initial contributor-ready issues on
  GitHub using the templates in `.github/ISSUE_TEMPLATE/` (starter format
  plugin, community theme, and locale bundle).
- [ ] **Optional codec channel review**: complete per-channel distribution and
  patent/license review for optional HEIF, UnRAR, FFmpeg, and libmpv packs
  before enabling any outside separable opt-in packs.
- [ ] **Notify NeeView's upstream author**: send the outreach message below
  before public launch and record the date and outcome here.

## 6. Upstream NeeView Author Outreach Template

> **Target recipient**: Ito Mitsuhiro (`neelabo`, author of
> <https://github.com/neelabo/NeeView>)
> **Timing**: Send prior to first public release / announcement.
> **Note**: Consider adding a brief Japanese summary at the top when sending.

```text
Subject: Heads-up before public release: Leafturn (open-source reader inspired by NeeView)

Hello Ito-san,

I am writing to give you a heads-up before publishing the first public release
of Leafturn (https://github.com/poipoi300/leafturn), an open-source,
cross-platform (Linux, macOS, Windows) image and comic reader written in Rust.

Leafturn is an independent project inspired by NeeView 46.3 and designed to be
compatible with NeeView workflows and user settings. It is not affiliated with
or endorsed by NeeView, and it does not use NeeView's name or logo as its own
branding, nor NeeView's icons or binaries.

Leafturn does include some of NeeView's own material, under its MIT license:
NeeView's interface text in its nine languages, including the work of
NeeView's translators, and NeeView's five built-in themes, so that themes made
for NeeView can be imported. Where we followed NeeView 46.3's behavior,
command/setting names, save file formats or sample scripts, or reimplemented
specific logic, our source names the upstream files it follows. Our root
NOTICE file credits all of this, with the full MIT license notice and exact
upstream commit references:
https://github.com/poipoi300/leafturn/blob/main/NOTICE

Before we announce the project publicly, please let me know if you have any
concerns or preferences regarding how we attribute NeeView, describe
compatibility, or reference the project.

Thank you for building NeeView and making it available as open-source software.

Best regards,
<Maintainer Name> (@poipoi300)
```
