# Council judgment

Nine planners wrote independent plans on 2026-11-19. The judge (Claude Opus 5.5) merged them into
[PLAN.md](../../PLAN.md). This file records the panel, the rubric, the scores, what was taken
from each plan and what was rejected.

## Panel

| File | Model | Brief | Extra-depth lens |
|---|---|---|---|
| [grok-min.md](grok-min.md) | Grok 4.7, high | only "plan neeview cross platform port" | none |
| [sonnet-min.md](sonnet-min.md) | Claude Sonnet 5.5, high | only "plan neeview cross platform port" | none |
| [grok-parity.md](grok-parity.md) | Grok 4.7, high | full ([BRIEF.md](BRIEF.md)) | feature-parity inventory |
| [grok-plugins.md](grok-plugins.md) | Grok 4.7, high | full | plugin and mod system |
| [fable-ux.md](fable-ux.md) | Claude Fable 5.2, medium | full | UX, interaction, theming |
| [astra-render.md](astra-render.md) | GPT-6.2 Astra, medium | full | rendering on GPUI |
| [astra-delivery.md](astra-delivery.md) | GPT-6.2 Astra, medium | full | packaging, CI, open-source operations |
| [astra-core.md](astra-core.md) | GPT-6.2 Astra, xhigh | full | data-oriented core and performance |
| [sol-architecture.md](sol-architecture.md) | GPT-6.2 Sol, xhigh | full | architecture, feasibility, effort |

Every planner had the NeeView 46.3 source (`686a433`) and web access. The two no-context planners
were not told about Rust, GPUI or plugins, so they are scored only on the criteria that apply to
them.

## Rubric

Each criterion is scored 1–5. A 1 is missing or wrong, a 3 is a sound direction with gaps, and a 5
is concrete, verified and directly usable.

| Criterion | What earns a 5 |
|---|---|
| **Grounding** | Claims about NeeView cite real source paths. Claims about GPUI/Kit are checked against the pinned crates. Assumptions are labelled. |
| **Architecture / DOP** | Concrete data layout, identity and lifetimes, a concurrency model and budgets that would survive implementation. |
| **Plugins** | ABI choice with tradeoffs, an interface sketch, sandbox, versioning, distribution, video and 3D handling. |
| **Rendering** | Works within GPUI's real limits, with a credible fallback for each gap. |
| **Cross-platform & delivery** | Packaging, OS integration, Wayland realities, signing, CI and release operations. |
| **UX & theming** | Theme format, input model, discoverability, accessibility, i18n. |
| **Roadmap & risk** | De-risking first, pass/fail gates, honest effort, ranked risks. |
| **Originality** | Useful ideas no other planner had. |

## Scores

| Plan | Ground | Arch | Plugins | Render | Delivery | UX | Roadmap | Orig. |
|---|---|---|---|---|---|---|---|---|
| sol-architecture | 5 | 4 | 4 | 5 | 4 | 3 | **5** | 4 |
| astra-core | 5 | **5** | 4 | 4 | 3 | 3 | 4 | 4 |
| astra-render | 5 | 4 | 3 | **5** | 3 | 2 | 4 | 4 |
| fable-ux | 4 | 4 | 4 | 3 | 4 | **5** | 4 | **5** |
| grok-plugins | 4 | 3 | **5** | 3 | 3 | 3 | 3 | **5** |
| grok-parity | **5** (inventory) | 3 | 3 | 2 | 3 | 3 | 3 | 4 |
| astra-delivery | 4 | 3 | 3 | 3 | **5** | 3 | 4 | 3 |
| grok-min (no context) | 4 | n/a | n/a | n/a | 3 | n/a | 4 | 4 |
| sonnet-min (no context) | 2 | n/a | n/a | n/a | 3 | n/a | 3 | 2 |

The panel agreed strongly on the core facts. Five planners from three model families independently
confirmed the GPUI Kit 0.10.0 → `gpui-pre =0.3.12` pin, the Apple-only `paint_surface`, and the
absence of a portable texture-import or application-shader API. The judge then checked the pin,
the `cfg(macos|ios)` gate on `paint_surface`, the transform-free `paint_image` signature and the
full-frame upload on an atlas miss in the published crate source.

## What was taken from each

- **sol-architecture.** The decision-table format. The six Phase 0 spikes with pass criteria and
  fail responses. The escape ladder's **8 engineer-week cap** on a GPUI patch, with "reopen the
  stack decision" as the fallback. The provider operation table. The format/archive table. The
  effort model (40–58 engineer-months; 4–6 months to MVP and 16–24 months to parity for three
  engineers). The ranked risks. The archive safety budgets across the whole ancestry.
- **astra-core.** The data-oriented core: **durable locator / live generational handle / ordinal**,
  4,096-row slabs, the size arithmetic, the four demand groups, the spread horizon, reservations
  that take input, scratch and output together (no partial-permit deadlocks), byte-weighted
  probation and protected eviction, solid-archive restart groups, ZIP64 streaming index, HTTP range
  rules, and the performance contract fixtures. Also the per-field book-policy point.
- **astra-render.** The atlas specifics: single mip and linear sampler, rounded sub-rectangles
  (hence seam tests), exact nearest-neighbour needing a 1:1 pre-composite, the colour
  **double-conversion trap**, HDR scoping, two-snapshot transitions, and the reject criteria for a
  native child-surface fallback.
- **astra-delivery.** The packaging matrix and gates on installed packages. **Flatpak's
  single-file portal grant breaking sibling navigation** (a UX task, not a packaging detail). App
  identity from one release inventory, inside-out signing and notarisation, winget from the final
  artifact, release and rollback operations, provenance and SBOMs.
- **fable-ux.** The product thesis. The whole UX and theming section: Kit-superset theme format,
  NeeView theme import with expressions preserved, three-tier tokens resolved into dense tables,
  look packs, inspector, contrast lint, safe mode. Also logical vs physical direction commands, one
  trigger grammar, editable tap zones, discoverability features, the reveal layer and workspaces,
  Fluent bootstrapped from `.restext`, TOML config, and the crate split for command, input, theme
  and layout. D5 (formats supply data, host owns presenters) came from here too.
- **grok-plugins.** The plugin section: three executors under one contract, host-owned output via
  `reserve/write/commit`, deterministic selection order, the capability table, concrete Wasmtime
  limits and deadlines, trust levels, the versioning rules, the separate stream protocol for video
  and 3D (host clock, triple buffer, `Tick` only while current), the list of things plugins may not
  do, and the conformance harness.
- **grok-parity.** The ledger as a CI-enforced artifact, the counts from the tree (225 command
  files, 18 groups, 7 archive types, 14 effects), the command model with clones (`Name.N`) and
  `Script_*`, exact upstream defaults, the `PageContentFactory` dispatch order, the obsolete config
  aliases, the save-file typos, and the Susie contract. Its §2 is the seed for the ledger.
- **grok-min.** The **one-week kill test** and "the canvas, not the codecs, is the schedule". It also
  supplied the strategic counterpoint in PLAN §15, grounded in the real `NeeView.csproj`.
- **sonnet-min.** It independently corroborated the C#/Avalonia counterpoint and the advice to set
  up signing early. Little else was usable because it was written from memory.

## What was rejected, and why

- **grok-parity: "zoom, rotate and flip are a 2×3 transform on the element".** This contradicts the
  verified `paint_image` signature, which takes no transform. The adopted design uses tiles plus a
  worker compositor.
- **grok-parity / grok-plugins: "clean-room" while contributors read the source.** That is not
  clean-room. The plan adopts the honest framing (a behavioural port with MIT attribution and
  provenance records), which four other planners recommended.
- **fable-ux performance budgets** (250 ms cold start, one-frame uncached preview, 80 ms 2,000-entry
  ZIP open). Aspirational and below what the measured-path plans thought defensible. Replaced by the
  sol/astra-core gates. Fable's numbers can serve as stretch goals.
- **fable-ux: wgpu readback for 3D and effects as *the* path.** Kept, but as rung 3 of a gated ladder,
  because readback doubles transfers and doesn't fit sustained video.
- **grok-plugins: a built-in demuxer for mp4/mkv/webm.** Too large a project for parity. Spike E
  chooses an existing player stack (libmpv, GStreamer or FFmpeg).
- **grok-plugins: the RAR licensing statement.** Its description of 7-Zip's RAR decoder licence
  needs checking against the actual unRAR restriction. The plan only commits to "RAR ships as a
  separable pack".
- **sonnet-min facts.** It said .NET 8 (the tree targets `net10.0-windows`) and assumed WinRT-only
  PDF (the tree has both PDFium and WinRT backends). It was written without opening the source.
- **The C#/Avalonia port as the main path** (both no-context plans). It is a real cost signal but
  fails the stated goals: a Rust data-oriented core, sandboxed format plugins, a new theme system,
  and not being a downstream fork that carries two UI stacks. See PLAN §15.

## Verdict

No pass threshold was requested, so the plans were scored but acceptance was not evaluated. The
merged plan rests on facts the judge verified at the points that carry the most load. Its biggest
open risk is the renderer: GPUI cannot composite external GPU content portably, which Phase 0
spike B exists to settle before any parity UI is built.
