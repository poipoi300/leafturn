# Leafturn: plan for a cross-platform NeeView successor

Working name **Leafturn** (see §17). Status: **planning only, nothing built.**
Behavioural reference: NeeView 46.3, commit `686a433` (9 Aug 2026, MIT, by Ito Mitsuhiro / neelabo).
Stack: Rust + GPUI Kit 0.10.0 (Longbridge), which pins Zed's GPUI as `gpui-pre =0.3.12`.

This plan merges the best parts of nine independent plans written on 2026-11-19. The raw plans and
the judging notes are in [docs/council/](docs/council/); [JUDGMENT.md](docs/council/JUDGMENT.md)
records what came from where and what was rejected. Deep-dive sections point at the raw plan that
covers a topic best, rather than restating it.

Tags used below:

- **[V]**: the judge checked it against the source (GPUI crate, Kit manifest or NeeView tree).
- **[C]**: three or more independent planners from different model families reached it
  separately.
- **[A]**: an assumption that a Phase 0 spike must confirm before anything depends on it.

---

## 1. Summary

Leafturn is a new Rust application that reaches **NeeView 46.3 workflow parity** on Linux (Wayland
and X11), macOS and Windows. It is not a pixel clone. It keeps NeeView's nouns and verbs (command
names, config paths, gesture strings, theme keys, save files) as a compatibility layer, so a
NeeView user can import their library and keep reading. On top of that it adds what the original
lacks: themes that go beyond colour, discoverable commands, a sandboxed format-plugin ecosystem,
and a data-oriented core with explicit performance budgets.

The product thesis, adapted from the Fable plan:

1. **Same nouns, same verbs.** Every NeeView command, setting and gesture has a mapping. A
   "NeeView Classic" preset reproduces the upstream layout and bindings after import.
2. **Everything is discoverable.** A command palette, a binding inspector, a live gesture HUD and
   searchable settings are all generated from one command registry.
3. **One customisation model.** Theme, layout, keymap, gestures and scripts are plain text files in
   one config directory. They hot-reload and can be shared together as a "look pack".
4. **Reading never waits.** An uncached page shows a preview at once and sharpens in place. A slow
   disk never blocks the slider.

### Key decisions

| # | Decision | Main alternative rejected, and why |
|---|---|---|
| D1 | **Port the behaviour, with MIT attribution.** Read upstream freely, translate selected pure algorithms (spread maths, natural sort, policy rules) with a provenance record, and design the architecture from scratch. [C] | *Clean-room*: costs more and throws away the best evidence, when MIT explicitly permits reuse with notice. *Line-by-line translation*: WPF's object graph, bindings and threading defeat data-oriented design and GPUI's model. |
| D2 | **GPUI Kit 0.10.0, exactly pinned, default `gpui-pre` backend.** Only the UI crates depend on it. [V] | *Raw Zed GPUI*: loses Kit's dock, theme registry and AccessKit wiring. *`gpui-fast`*: a younger second backend; keep it as a CI canary only. |
| D3 | **Ship still images through GPUI's sprite atlas as tiles. Keep a renderer seam with a capped escape ladder** (§5) for rotation, effects, video and 3D. [V][C] | *Fork GPUI on day one*: a permanent three-backend maintenance cost. *Native child window over the page*: breaks menus, focus, DPI and Wayland, so it stays a last resort. |
| D4 | **Every format is a provider behind one contract**, bundled ones included. Portable third-party plugins are Wasmtime components (WIT); native codecs run in supervised worker processes. No in-process dylibs. [C] | *Rust/C dylibs*: no stable ABI, no sandbox, and a crash kills the reader. *Wasm-only*: rules out PDFium, FFmpeg/mpv, WIC and Susie. |
| D5 | **Formats supply data, the host owns presentation.** A provider declares a *presentation kind* (raster, tiled raster, animation, paged document, timed media, 3D scene); the host owns the few presenters. Plugins never get a window, a GPU handle or a shader. [C] | *Plugin-drawn surfaces*: GPUI cannot composite foreign surfaces portably, and they could not be themed, bound or made accessible. |
| D6 | **Dense tables, one writer, immutable snapshots.** Pages are columns indexed by generational handles. A single coordinator mutates book state; GPUI windows render immutable snapshots. [C] | *A GPUI entity per page*: memory and invalidation cost for pages nobody sees. *A general ECS*: machinery without a matching system graph. |
| D7 | **Parity is a checked-in ledger**, not a feeling. Each command, setting, panel, mode, archive kind, script member and save file is one row with a tier, an owner crate and, for P0/P1, a test ID. Behaviour is checked by replaying traces recorded from Windows NeeView. [C] | *Implement menus until it feels done*: 224 commands and about 45 config sections will get dropped or double-owned. |
| D8 | **Scripting stays JavaScript** (QuickJS via `rquickjs`) behind an `nv` facade compatible with `.nvjs`. [C] | *Lua or Rhai*: strands existing scripts. *`gpui-shell`*: Kit labels it "M0, not a stable interface", and it solves UI extension rather than automation. |
| D9 | **Text config, database state.** Settings, keymap and layouts are TOML; themes are JSON(5) as a superset of the Kit theme format; library state is SQLite; thumbnails sit in a separate disposable cache. | *One big `UserSetting.json`*: hard to edit and diff. *Everything in SQLite*: not hand-editable or shareable. |

---

## 2. What the stack actually provides

The renderer design depends on these facts. Several planners checked them independently and the
judge confirmed the core ones in the published crate source.

| Fact | Status | Consequence |
|---|---|---|
| GPUI Kit 0.10.0 (released 16 Nov 2026) pins `gpui-pre`, `gpui-pre-platform` and `gpui-pre-web` to **exactly `=0.3.12`**. Platform features: `font-kit`, `x11`, `wayland`, `runtime_shaders`. `gpui-fast` 0.1.16 is optional. Apache-2.0. | [V] `Cargo.toml` at tag v0.10.0 | Pin Kit exactly and commit `Cargo.lock`. Upgrade the whole stack together, as one trace-tested change. |
| `Window::paint_image(bounds, image_bounds, corner_radii, Arc<RenderImage>, frame_index, grayscale)` takes **no transform**. It does `sprite_atlas.get_or_insert_with(...)` and **uploads the entire frame on a miss**, then computes a rounded sub-rectangle for the visible part. | [V] `gpui-pre-0.3.12/src/window.rs:5303` | Never hand GPUI a whole large image. Tile it (512 px) with stable image IDs. Rounding of sub-rects means tile seams must be tested at fractional scales. |
| `RenderImage` holds BGRA frames. A new instance gets a new ID. `drop_image` exists on `Window` and `App`. | [C] | Convert to BGRA on workers, keep one `Arc` per immutable tile, and evict explicitly at a safe frame boundary. |
| `paint_surface` is `#[cfg(any(target_os = "macos", target_os = "ios"))]` and takes a CoreVideo pixel buffer (two-plane YCbCr in the Metal renderer). The Windows DirectX surface handler is a stub, and the wgpu renderer skips surface batches. | [V] `window.rs:5404`, [C] for Windows/wgpu | Zero-copy video works only on Apple. Everywhere else video starts as CPU BGRA frames. |
| The wgpu atlas has one mip level and uses a linear sampler. There is no per-image sampler choice. | [C] (astra-render, sol) | Build our own resolution pyramid. Exact nearest-neighbour at non-integer zoom needs a 1:1 pre-composited viewport. |
| `runtime_shaders` is a **build feature**, not a public application shader API. There is no public cross-platform texture-import API. | [C] | Effects and free rotation need a CPU compositor or an offscreen wgpu pass (§5). |
| IME: Wayland `text-input-v3`, X11 XIM, Windows `WM_IME`, macOS `NSTextInputClient`. Accessibility through AccessKit on all backends. Wayland fractional scale is supported. | [C] (sol, astra-core read the source) | These are mechanisms, not proof. Phase 0 tests real IME (fcitx5, ibus) and real screen readers. |
| Kit dock serialises with `dump`/`load`. `ThemeRegistry::watch_dir` hot-reloads. Kit 0.10 added global RTL layout and a reduced-motion preference. Detaching dock tabs into OS windows is **not documented**. | [C] / [A] for detach | Floating panels are a second GPUI window hosting a one-panel dock, and building that is our job (spike A). |
| Kit ships breaking releases about weekly (0.8 to 0.10 in four weeks). | [C] (fable) | Only `ui` and `app` crates touch Kit. Budget an upgrade slot per milestone and run a nightly canary build against Kit `main`. |
| GPUI has pinch events on all four backends. No general multi-touch API was found. | [A] (absence) | Touchscreens work as a single pointer until upstream adds multi-touch. Trackpad gestures work everywhere. |

---

## 3. Parity: what it means and how it's tracked

**Target:** 46.3 *workflow* parity on all four window systems. Each platform limitation gets an
explicit, documented equivalent. Arbitrary WIC codecs, Susie DLLs and CLR-calling scripts cannot be
literally portable; Windows keeps more of them through adapters, and other platforms get
replacements or a written decline.

**Tiers** (from the Grok parity plan, aligned with the others):

- **P0, the reading core.** A folder or ZIP is a book: page turn, one or two pages, RTL/LTR,
  wide/divided pages, zoom/pan/stretch, resume position, keyboard bindings, `ExcludeRegexes` so
  `__MACOSX` junk doesn't become pages. Without these it is not a viewer.
- **P1, what a weekly user touches.** Bookshelf and panels, history and bookmarks with per-field
  policy, playlists, 7z/RAR/PDF, filmstrip, slideshow, themes, search, thumbnails, NeeView import,
  file associations.
- **P2, the long tail.** The remaining command table, mouse/touch gestures, the effect stack,
  export/print, external apps, the script object graph, media playback.
- **P3, Windows-coupled or superseded.** Susie, WIC, `FocusNextApp`, the registry. Each gets a shim,
  a replacement, or a written decline. Never a silent gap.

**Ledger.** The file `ledger/neeview-46.3.toml` has one row per stable ID (`cmd.NextPage`,
`cfg.Book.WideRatio`, `mode.PageMode.WidePage`, `api.Book.Path`, `file.Foldres.json`). Each row
records the upstream source path, defaults, tier, a single owner crate, platform applicability,
expected result, test IDs and status. CI rejects a P0/P1 row without tests or with two owners.
Status keeps three outcomes apart: *input accepted*, *behaviour matches* and *verified on platform*.
Rows come from these sources:

- `CommandTable` and the 225 `*Command.cs` files (224 behaviours plus `None`), including
  parameterised clones (`Name.N`) and script commands (`Script_*`).
- The `Config` property tree (about 45 live sections, plus the obsolete aliases `Pagemark`,
  `Control` and the typo `WindowTittle`).
- `SidePanels/`, the 7 `ArchiveType`s, 14 `EffectType`s and the Susie `IRemoteSusiePlugin` contract.
- The `CommandHost` script accessors, the save files and `App.Option.cs`.

The seed inventory is **[docs/council/grok-parity.md §2](docs/council/grok-parity.md)**: every
command by group with its tier, every settings section with the defaults that define the reading
feel, the panels, archives and script API. Use it to generate the ledger at kickoff.
[sol-architecture §2](docs/council/sol-architecture.md) and
[astra-core "What 46.3 actually does"](docs/council/astra-core.md) add acceptance cases per area.

**Defaults are part of parity.** Copy them as numbers rather than inventing "better" ones. That
covers `CacheMemorySize` 200 MB, `PreLoadSize` 5, `JobWorkerSize` 4, `MaximumSize` 4096², read order
RTL, wide page counts as two, `WideRatio` 1.0, thumbnail 256 px JPEG q80, PDF render 1920×1080, and
`NextPage` bound to Left, LeftClick, `TouchL1,TouchL2` and gesture `L`. Leafturn's own budgets (§4.4)
can sit underneath them, but the import maps the user's values.

**Behavioural oracle.** Run 46.3 on Windows in a disposable VM with redistributable synthetic books:
numbered pages, a wide insert, odd and even counts, duplicate archive names, Japanese names, halves
that look visibly different. Record each scripted session (initial settings, input sequence,
visible page IDs and halves, final settings, exported files, screenshots where pixels matter).
Replay the same traces against Leafturn. Some cases decide whether users trust the port: which half
of a split page you see after reversing direction, resuming on the right half, importing the same
backup twice. [C]

---

## 4. Architecture

### 4.1 Workspace

The crate split merges the astra-core layout (storage, scheduling and rendering seams) with the
fable layout (command, input, theme and layout crates). **Rule: only `lt-ui` and `lt-app` depend
on `gpui-kit`.** Everything else is headless and tested without a window, which also contains Kit
churn.

```
crates/
  lt-core        book/page tables, ordering, spread + viewport maths, command reducer,
                 resource demand. No IO, no UI, no codecs.
  lt-catalog     durable locators, rusqlite (one writer), library schema, migrations
  lt-source      OS handles, directory snapshots, positional reads, range coalescing,
                 spool + disk quota, watcher reconciliation. Never picks a decoder.
  lt-sched       deadline queues, subscriber coalescing, byte leases, virtual-clock tests
  lt-format-api  WIT package + generated Rust trait (one source of truth), native wire schema
  lt-format-host registry, probe/dispatch, Wasmtime host, worker supervision
  lt-raster      CPU reference compositor, resamplers, effects, ICC pipeline (the oracle)
  lt-fx          optional offscreen wgpu accelerator for effects / rotation / 3D (§5)
  lt-command     command registry, parameter schemas, trigger grammar, resolver
  lt-input       event normalisation, gesture / long-press / drag recognisers (pure, replayable)
  lt-theme       theme format, expression resolver, dense token tables, NeeView theme import
  lt-layout      bars, docks, reveal layer, workspaces (data model only)
  lt-settings    schema, TOML persistence, migration, NeeView import
  lt-script      QuickJS host, `nv` compatibility facade, permissions
  lt-i18n        Fluent bundles (restext converter lives in xtask)
  lt-ui          GPUI Kit views: page element, panels, bars, palette, editors
  lt-app         binary: wiring, CLI, single-instance IPC, platform integration
  lt-platform    trash, reveal, associations, clipboard, display profiles, print, portals
providers/       first-party providers (zip, image, pdf-worker, archive-worker, media-worker…)
workers/         lt-codec-worker binary(ies) hosting native libs and/or Wasmtime
wit/             versioned plugin interfaces
ledger/          parity ledger
fixtures/        generators + manifests for redistributable test books
xtask/           codegen, theme lint, restext→ftl, packaging, fixture/oracle tooling
```

### 4.2 Identity and data (the data-oriented core)

This comes from the astra-core plan, the strongest data-oriented design of the nine. There are three
representations of "a page" because they have different lifetimes:

1. **Durable locator.** Survives restarts. It holds the root file locator (native path bytes, plus
   volume/file ID and revision evidence when available) followed by typed selectors: archive member
   (raw name bytes, duplicate-name ordinal, length, digest if known), document page, time point.
   Displayed Unicode names are labels only. When a file changes, resolve exactly first, then by
   unambiguous independent evidence, and otherwise ask the user to relink. A guessed match never
   drives a destructive operation.
2. **Live handle.** One process only. Typed 32-bit slot plus 32-bit generation, with separate handle
   types for sessions, sources, archives, books, assets and windows. A sparse arena maps slot to
   dense row with a back-pointer, so swap-remove stays O(1). A bare dense index never crosses an
   async boundary. Workers get read capabilities and immutable descriptors, never pointers.
3. **Ordinal.** Belongs to one immutable revision of one order. A book owns page *occurrences* plus
   an order vector. Sorting, filtering and flipping direction permute the order and leave identity
   alone. A playlist can hold the same asset twice, with independent neighbours and a shared decode.

| Data | Hot (dense columns) | Cold (side storage) |
|---|---|---|
| Entries | parent, ordinal, name-arena offset/len, packed/unpacked u64, method/solid-group key, flags, mtime, in **4,096-row slabs** | raw name arena, decoded label, CRC, provider extras |
| Page occurrences | asset index, w/h hint, orientation, kind, flags, order and inverse order | EXIF, ICC, search keys, errors (lazy) |
| Cache records | key, state, reserved/resident bytes, last-use epoch, pins, queue links | immutable pixel planes / tile blobs owned by leases |
| View (per window) | book + selection handle, transform, layout revision, viewport, scale, epoch | offscreen panel rows requested in ranges |

As a size check, 100,000 pages need about 0.76 MiB for order plus inverse order, and twelve 4-byte
columns add about 4.6 MiB. Giant archives page their metadata, spill sorted runs and names to a
private index file, and keep one window of order pages hot.

**Spread layout is a pure function.** It takes an order cursor, direction, dimension hints,
cover/last-page policy, wide threshold and shift, and returns one or two placements (or virtual
blanks) plus a successor cursor. Dimensions can arrive late, so it uses a provisional solo
placement and recomputes around the same anchor. RTL reverses presentation independently of the
stored list. Panorama keeps block sums of extents. Results carry a generation so a late answer
cannot move a different book.

**Frame plan.** Each frame is a short flat list of draw records that reference resident or preview
tiles, scissors and uniforms. All renderer implementations share it (sol).

**Sorting.** Every sort is a total order with a documented tie-break (the provider's entry ordinal,
then raw-name bytes). Keep an upstream-compatible natural-sort corpus (full-width digits, case,
leading zeros). Random sort persists its seed and the shuffle algorithm version.

### 4.3 Concurrency and scheduling

- **Threads, not async, by default.** Use plain worker threads, bounded `crossbeam` channels and OS
  positional reads. A small async runtime sits only at real multiplexing boundaries (IPC,
  portals, optional HTTP), behind adapters. [C]
- **One coordinator** serialises book mutations. The GPUI foreground thread owns windows, focus and
  image presentation. Each worker completion produces at most one coalesced UI notification per
  window per snapshot. An idle viewer requests no frames.
- **Demand groups, in order:** visible preview → visible refinement → imminent turn or playback →
  background (filmstrip, thumbnails, indexing). Within a group, order by deadline slack using
  observed p90 service times per source, method and size bucket. One job per content key serves
  every subscriber window. One foreground permit is always reserved and speculation can never use
  it.
- **Spread horizon.** Start with one spread behind and two ahead, scaled by turn velocity up to six
  spreads within the prefetch byte allowance. Give both pages of the next spread a preview before
  either gets full-resolution detail. After two jumps outside the horizon, pause speculative
  full-resolution decodes until the cursor rests for 100 ms. Shrink the horizon when the prefetch
  hit rate falls.
- **Slot defaults.** Two read slots per local device; one per seek-sensitive remote mount or solid
  group; at most four CPU decode slots machine-wide, counting codec-internal threads.
- **Cancellation.** A job is cancelled when its last subscriber leaves. Requests carry source
  revision, provider version, owner and demand epoch. Workers check before dispatch, between read
  chunks or scanline groups, and before publication. A stale result may enter the cache only if
  its revision is still valid and something wants it. It can never move the view. Each
  transition compares attempt IDs, so an old job cannot clear a newer one's state.
- **Stuck IO.** A kernel-blocked network read can outlive a kill. Quarantine that mount's permits,
  offer "retry / open elsewhere", and never spawn unlimited replacements.

### 4.4 Memory and disk budgets

These are defaults, all user-adjustable and all shared across windows. A 16 GiB reference machine
and an 8 GiB low-memory profile are both gated.

| Pool | Default | Low-memory profile |
|---|---|---|
| Host-managed CPU media budget | **512 MiB**: 224 decoded tiles/previews, 128 codec scratch + in-flight staging, 64 input/range cache, 64 resident index/name/sort, 32 thumbnails | 192 MiB |
| GPU image content (app-owned texels, tracked estimate) | 128–256 MiB (spike B decides) | 96 MiB |
| Wasm guest | 128 MiB linear memory per instance, 256 MiB per worker | same |
| Persistent thumbnails / derivatives | 1–2 GiB | 512 MiB |
| Private spool (archive members, pyramids) | 2–4 GiB within free disk, own location option | 1 GiB |

**Reserve before you allocate.** Each dispatchable unit reserves its peak input, scratch and output
credit in one decision. A waiting job holds no partial permits, so two workers can never deadlock
over each other's inputs. An `Arc` alias adds liveness but no charged bytes. Eviction follows
byte-weighted probation and protected queues. The order is: cancelled reservations, unseen
speculation, unused high-resolution derivatives, distant unpinned pages, then cold protected pages.
After a high watermark, reclaim to 85%. The visible fallback stays pinned until its replacement is
on screen. GPUI atlas slabs, driver allocations and allocator fragmentation are measured separately
with OS process-tree counters, because removing a sprite may not free the slab behind it.

Some numbers to keep in mind: a 24k × 16k RGBA bitmap is about 1.43 GiB. A 6,000 × 4,000 plane is
91.6 MiB. A 4K BGRA frame is about 31.6 MiB, so 60 fps means about 1.85 GiB/s per copy.

### 4.5 IO, archives and solid compression

- Byte sources expose identity/revision, optional length, a seek class, bounded `read_at` and
  sequential cursors. Local disks, SMB/NFS and (optionally) HTTP ranges share the interface but have
  very different measured costs. Over a network, never stat or seek per member.
- **ZIP:** read the end records and central directory in bounded windows, validate offsets, resolve
  members by central-directory ordinal, and serve stored members as validated byte slices. If the
  `zip` crate's eager index exceeds the budget on million-entry fixtures, switch to a streaming
  directory iterator backed by private index pages. Show a partial listing in archive order while
  indexing.
- **Solid archives:** model a *restart group* with a cursor and a measured prefix cost. Serve several
  nearby members in one forward pass. On backward jumps, prefer completed spools. Never queue
  twenty independent scans through the same block. Show seek progress honestly instead of
  promising ZIP-like random access. Upstream's `PreExtractSolidSize` (1000 MB) carries over as a
  policy.
- **Nested archives:** expose a bounded slice when possible, otherwise one quota-charged spool. Read,
  expansion, disk, entry-count and depth budgets apply across the whole ancestry. Start at 8
  levels and 100k entries, with an explicit opt-in to go higher.
- **Archive names are data.** Never extract member names as paths. Spool under generated names, and
  sanitise again on user export.
- **Writes** (NeeView's optional ZIP delete and rename): stage a sibling archive, verify it,
  re-check the source revision, then replace it atomically with a recovery copy. Writes are off by
  default, as upstream.

---

## 5. Rendering on GPUI

### 5.1 Path A: still images (ships first)

1. **Probe before allocating.** Read the header under limits. Keep EXIF orientation, ICC, bit depth
   and alpha mode as separate fields. Use the decoder's native scaled or region decode for previews
   where it exists (JPEG DCT scaling, tiled TIFF, PDF, JXL progressive).
2. **Pyramid and tiles.** Use 512 × 512 interior tiles plus a filter gutter, with power-of-two levels
   built lazily. Choose the level from source-to-device derivatives, with hysteresis. Plan visible
   tiles in source coordinates from the inverse viewport matrix. Draw a coarse underlay until fine
   tiles cover it, and keep the old level until the new one is drawable. Paint each underlay only
   where it shows: GPUI applies a content mask in the fragment shader, so a whole coarse sprite per
   missing tile costs gigapixels a frame on an integrated GPU (`docs/atlas-budget`). Below 4096 px
   per side, one level-0 image plus a screen-fit level is enough.
3. **Present** through one custom page element: a short ordered list of clipped `RenderImage`
   tiles with stable IDs. Cap new atlas uploads per frame (start at 8 MiB and 2 ms, then adapt).
   Text, overlays and chrome stay ordinary GPUI elements.
4. **Seams.** Snap shared tile edges to device pixels from one transform. Test alternating 1 px grids
   at 125%, 150% and non-integer zoom. If direct tiles crack, composite neighbouring tiles into
   device-aligned viewport strips before upload.
5. **Transforms.** Pan and zoom are paint bounds. Quarter-turns and flips use transposed canonical
   tiles. Arbitrary rotation, exact nearest-neighbour at non-integer zoom, and high-quality final
   sampling go through the **worker compositor**. It renders a capped-resolution viewport while you
   drag and refines after about 80–120 ms at rest.
6. **Huge sequential sources** (huge PNG, progressive JPEG) get one bounded forward pass into a
   temporary tiled pyramid when disk allows. Otherwise they show a preview plus a clear, specific
   limit message. Tiling an already fully decoded frame only bounds the GPU upload, not peak
   memory.
7. **Spreads.** Two placements share one frame and one alignment. Both get coverage before either
   gets detail, and a late second page refines in place. The gutter and centre shadow are theme
   tokens.

### 5.2 The escape ladder (each rung only if the previous one fails a measured gate)

| Rung | Mechanism | Used for | Gate / cap |
|---|---|---|---|
| 1 | Stock atlas tiles (Path A) | stills, axis-aligned zoom/pan, spreads | spike B still-image budgets on all four lanes |
| 2 | **CPU reference compositor** (`lt-raster`), worker-side, viewport-sized output | free rotation, nearest at fractional zoom, effects, export/print | must hold interactive budgets at preview resolution |
| 3 | **Offscreen wgpu** (`lt-fx`) with async padded-row readback into a staging ring | the 14 effect types as WGSL, 3D (GLB) rendering, heavy filters | ≤ 4 ms per 1440p pass (fable S6). Readback doubles transfers, so not for sustained 4K video |
| 4 | **Upstreamable GPUI external-frame primitive**: retain/release token, device generation, format, sync fences, colour contract, implemented per backend (Metal/DX/wgpu) | sustained video, 4K, smooth animated transforms | **hard cap of 8 engineer-weeks** (sol). Carry a patch only with an owner and a test runner per backend, plus a rebase onto the next snapshot |
| 5 | Native child surface (child HWND, NSView, X11 child, Wayland subsurface) | accelerated playback only, if rung 4 fails | reject on a platform if menus cannot cross it, resize tears, or it needs private pointers. Fallback: a separate playback window |

If rungs 1–2 miss the still-image budgets and rung 4 cannot pass within its cap, GPUI becomes a
**blocking architecture decision**: reopen the stack or scope choice before investing in parity UI.
A reduced-effects beta can still prove navigation and formats meanwhile.

One effect graph definition drives display, export and print. The CPU implementation is the
deterministic oracle; the wgpu one is an accelerator that must match it within tolerance.

### 5.3 Colour

- Decoders preserve embedded ICC bytes, EXIF orientation, CICP primaries/transfer/matrix/range, bit
  depth and alpha mode. Untagged RGB defaults to sRGB. Untagged CMYK or conflicting tags follow an
  explicit fallback policy and show a diagnostic in the file info panel.
- Resample and composite in premultiplied linear light, apply effects in their documented working
  space, then encode once to the presentation contract. Use Little CMS (`lcms2`) as the baseline;
  evaluate pure-Rust `moxcms` against it.
- **Double-conversion trap.** On a compositor-managed sRGB surface, emit sRGB and let the OS
  convert. Converting to the monitor profile yourself as well corrects twice. Use device-specific
  output only where a backend exposes a known surface colour contract.
- **Promise for 1.0:** tagged-source conversion to SDR sRGB. Wide-gamut and HDR output are separate,
  per-backend milestones with measured ramps on real displays.

### 5.4 Transitions, animation, video, 3D

- **Transitions:** two short-lived scene snapshots that reference tile sets. Slide by offset, fade an
  opaque incoming spread over the previous one, honour reduced motion, and keep at most two
  snapshots resident.
- **Animated stills** (GIF/APNG/animated WebP): presentation timestamps, disposal and finite loop
  counts live in the media scheduler. Short animations may use indexed `RenderImage` frames; long
  ones use a bounded ring with explicit atlas release.
- **Video:** a host-owned clock (audio master when audio is active), a three-slot frame queue, late
  frames dropped and seek flushed. The CPU BGRA copy path is the baseline everywhere; Apple
  `CVPixelBuffer` is an opt-in fast path. Spike E picks the backend (§7). Gate: 1080p30 with audio,
  under 1% due-frame drops, p95 A/V offset ≤ 50 ms over 10 minutes.
- **3D (GLB):** the provider returns a validated scene (meshes, materials, textures) under a
  host-defined schema with bounded buffers. The host owns camera, input (through the normal
  command system), lighting and the renderer (rung 3). Start with a still preview, then orbit.

Deep dive: [astra-render](docs/council/astra-render.md) (the most precise renderer analysis) and
[sol-architecture §4](docs/council/sol-architecture.md).

---

## 6. Plugins and mods

This section is built on **[grok-plugins §5](docs/council/grok-plugins.md)**, the most concrete
plugin design of the nine, reconciled with sol's two-execution-model contract. Everything the
reader core depends on comes through this contract, so it is the most important public API.

### 6.1 One contract, three executors

`lt:format@1` (WIT) is the contract. A generated Rust trait mirrors it, and the core never branches
on how a provider is implemented.

| Executor | Payload | Trust | Used for |
|---|---|---|---|
| `builtin` | Rust compiled into the app (same trait) | the app | the formats people actually open: JPEG, PNG, GIF, WebP, ZIP, SVG. Hot codecs never pay a Wasm crossing on a page turn |
| `wasm-component` | `plugin.wasm`, a Wasmtime component | sandbox | the long tail: stills, animated raster, archives, documents that return pixels (HEIC via a Wasm build where feasible, JXL, QOI, PSD…) |
| `native-worker` | per-target binary started and supervised by the host | OS sandbox plus the protocol | PDFium, libarchive/7-Zip, libheif, media decode, the GLB renderer, WIC and Susie bridges, and anything that needs native libraries or its own clock |

There is **no dylib executor**. A shipped first-party native codec is a `native-worker` we sign.
Third-party native code is always a `native-worker` too, off until the user enables that exact
hash. Where Wasm runs (inside the UI process pinned to a worker thread, or inside a codec worker
process) is decided by **spike D**. The default is a worker process for fault containment, unless
the measured IPC cost breaks the per-tile budget.

### 6.2 What the core sees

```rust
trait FormatProvider: Send {
    fn info(&self) -> &ProviderInfo;
    /// Pure, no IO. `head` ≤ 64 KiB. Score 0 = not mine.
    fn probe(&self, head: &[u8], name_hint: Option<&str>) -> Probe;   // score, media class, access class
    fn open(&mut self, src: &dyn ByteSource, grant: &Grant) -> Result<SessionId, OpenError>;
    fn close(&mut self, s: SessionId);
    fn describe(&mut self, s: SessionId) -> Result<Description, ProviderError>; // dims, frames+delays+disposal,
                                                                             // ICC/EXIF/CICP, page count, duration,
                                                                             // decode modes, peak working-set estimate
    /// Raster: full, scaled (`target_edge`) or region/tile. Writes into host memory.
    fn decode(&mut self, s: SessionId, req: &DecodeRequest, dst: &mut FrameBuf) -> Result<(), ProviderError>;
    /// Containers/documents (default Unsupported): paged listing, member as a child source.
    fn list(&mut self, s: SessionId, cursor: Cursor, out: &mut Vec<Entry>) -> Result<ListPage, ProviderError>;
    fn open_member(&mut self, s: SessionId, member: MemberToken) -> Result<SourceId, ProviderError>;
    /// Timed media / 3D (default Unsupported): see 6.5.
    fn bind_stream(&mut self, s: SessionId, caps: &StreamCaps) -> Result<StreamId, ProviderError>;
}
trait ByteSource { fn len(&self) -> Option<u64>; fn read_at(&self, off: u64, buf: &mut [u8]) -> io::Result<usize>; }
```

Rules [C]:

- **Host-owned output.** Pixels are written into a host-reserved `FrameBuf` (`reserve → write chunks
  → commit` in WIT). Providers never return a guest-owned `Vec`. A write past the reservation faults
  the call, and a missing commit is an error, not a blank page.
- **Opaque handles.** Providers see `ByteSource` handles with bounded `read_at` (≤ 1 MiB per call),
  never paths. Members are opaque tokens carrying raw name bytes, encoding hints, sizes and an access
  class (random, forward, solid group) that the scheduler uses.
- **Deterministic selection.** Order is user pin → probe score → priority → builtin over plugin →
  provider ID, so the choice is stable across machines. A plugin beats a built-in only on a strictly
  higher score or an explicit user pin. That replaces NeeView's "Susie first" flags and stops a
  dropped-in DLL from silently decoding your JPEGs. Disagreements show up in "Open with".
- **Typed errors:** unsupported, truncated, password-required, corrupt, limit-exceeded,
  dependency-missing, session-expired, cancelled, worker-gone. Unsupported retries the next
  candidate; corrupt and limit errors do not.

### 6.3 Capabilities and sandbox

- **Default grant** (everything except `builtin`): read ranges of the handles passed in, and
  rate-limited logging. No path, no directory listing, no second file, no environment, no network,
  no process, no clipboard, no other books or plugins.
- **Named capabilities**, each needing an explicit manifest line plus user acceptance at install:
  `clock` (monotonic), `random`, `fs-read` (one host-picked read-only directory, for sidecar ICC or
  fonts), `fd` (one read-only descriptor for the opened source, for native workers), `present` (a
  host-created stream; §6.5), `hwdec` (ask the host decode service for frames; never a device node).
  `net` is reserved and not implemented in 1.0.
- **Wasmtime, concretely:** epoch interruption with a 10 ms host tick; deadlines of probe 2 s,
  decode 15 s, list 15 s and extract 60 s. A timeout poisons the instance and it is dropped; three
  poisons disable the plugin for the session. `StoreLimits` are 256 MiB (the manifest may request
  up to 1 GiB, shown at install), one table and one instance. Only the `lt:format` world is linked:
  no WASI filesystem, sockets or environ, and a component importing them fails to load with the
  import named. Compilation is cached by `(wasm hash, wasmtime version)` and done at enable time,
  never on the page-turn path. On macOS this needs the JIT entitlement, or a qualified interpreter
  fallback.
- **Native workers:** started by a supervisor with a hello (ID, protocol version, limits). Sources
  arrive as descriptors (`SCM_RIGHTS` or `DuplicateHandle`), never paths. Confinement is Landlock
  plus seccomp on Linux, a Seatbelt profile or signed XPC helper on macOS, and a restricted token
  plus Job Object (AppContainer if feasible without an installer identity) on Windows, each
  **verified in the installed, signed package**. Where confinement can't be proven, the UI says
  "process isolation only" and native installs stay first-party only. Crash or hang handling:
  kill, restart with backoff (100 ms, 400 ms, 1.6 s), then disable for the session and show the
  stderr tail. The protocol has no message for creating windows, tray icons or file associations.
- **Trust levels** (stored per provider ID): `builtin`, `signed` (minisign key in the app trust store
  or pinned by the user), `user-wasm` (an unsigned component the user enabled; persistent banner),
  `user-native` (off unless that exact hash is enabled). Discovering a plugin is not enabling it. A
  newly dropped plugin folder starts disabled (as NeeView's Susie `UnauthorizedPlugins` does).

### 6.4 Versioning

- The WIT package version is the ABI and is independent of the app's semver. A plugin loads when the
  major matches and its minor is ≤ the host's. The host supports the current and previous major for
  one app major.
- Adding an optional export is a minor bump; adding a required export or removing any export is a
  major bump. A manifest that claims `archive` without `list` fails at load.
- Built-ins report the same API version. One conformance test drives the built-in JPEG and a Wasm
  decoder through the same calls, so the trait cannot grow a built-in-only back door.
- **No public ABI freeze before** spike D and before three real providers exist (a still decoder, a
  paged native worker and an animated provider). Prefer bounded chunks over large `list<u8>`
  crossings, and measure marshaling cost.

### 6.5 Presentation kinds: animation, video, 3D

The three timing models are kept apart, because mixing them up is how viewers drop frames:

- **Animated raster** (GIF, APNG, animated WebP) is an ordinary format provider. `describe` returns
  frame count, delays and disposal. The **host** clock advances frames. If everything fits (≤ 64
  frames and ≤ 64 MiB) they become indexed `RenderImage` frames; otherwise the host keeps current
  and next and requests ahead. The user's "don't animate" setting means the host simply asks for
  frame 0.
- **Video** has probe and open through `lt:format`, so a `.mp4` becomes a page of class video with a
  duration, without starting a GPU path. Playback uses the **`lt:stream@1`** socket protocol:
  - The host sends `Bind{w,h,format,colorspace,max_fps}`; the worker replies
    `Bound{buffers: 3}`; then `Play | Pause | Seek{pts} | SetRate`.
  - The worker sends `FrameReady{buffer, pts}`, the host sends `Release{buffer}`, and audio PCM
    arrives in a ring.
  - The host owns the clock (audio master when unmuted), drops late frames, and paints subtitles as
    text cues.
  - Pixels go through a shared-memory triple buffer of BGRA8 (always implemented), or an exported
    GPU texture once rung 4 of §5.2 exists. Above 1080p the worker scales during decode instead of
    uploading 2 GB/s.
  - A first-party decode service owns hardware decode (VAAPI, VideoToolbox, D3D11VA). Third-party
    video plugins exist for unusual containers, not so that every mp4 links FFmpeg.
- **3D** (GLB) uses the same Bind/FrameReady/Release loop plus a host `Tick{dt, orbit, pan, zoom,
  viewport}`, sent only while the page is current. A worker producing frames without ticks gets
  killed. The first-party GLB renderer is a signed native worker (wgpu plus `gltf`), out of process
  even though it is trusted, so a corrupt GLB kills only the helper.
- **PDF** is pixels, not a stream: pages are `decode` by page index and the outline fills the page
  list. NeeView's fixed 1920×1080 render size becomes a ceiling that follows the view.

### 6.6 Mods that aren't format providers

| Mod kind | Payload | Sandbox |
|---|---|---|
| Theme / look pack | JSON(5) theme, SVG icons, fonts, optional layout and keymap | data only, never code |
| Layout / keymap preset | TOML | data; unknown panel IDs are dropped |
| Script | `.nvjs` / Leafturn JS | QuickJS worker (§8.6), off until enabled |
| Format provider | this section | this section |
| Panels (later) | declarative panel description using theme tokens and command IDs | no GPU or window handles; `gpui-shell` once it is past M0 |

Providers may not draw windows or dialogs. Settings come as a flat schema (bool, int, float, enum,
string) that the host renders. The only exception is the Windows Susie adapter, which shows an SPI
config dialog inside its own helper. Providers may not register commands or bindings: a format plus
a command is two packages. They may not write user files (archive writes are a host operation).
They never run on the UI thread.

### 6.7 Distribution and conformance

- **Discovery order:** `--plugin-dir`, `plugins/` beside the binary (portable mode), the user data
  directory, then a read-only system directory. A plugin is `leafturn-plugin.toml` + payload +
  `LICENSE`; nothing is ever executed at install.
- **Index:** minisign-signed JSON, fetched only on request or on an opted-in interval. The install
  flow is download, hash, signature check, then show capabilities, then enable. Native code never
  auto-updates, and a new capability disables the plugin until accepted while the old payload keeps
  running. No account and no telemetry. crates.io is rejected as a store, because build scripts
  are a worse sandbox. Plugin authors build with `cargo component`; users never need a toolchain.
- **SDK:** the WIT file, Rust bindings, a starter template, a CLI validator and a **conformance
  harness**, which first-party providers run in CI:
  - Probe is pure (same bytes give the same result, with no read import fired).
  - Decode of a fixed image matches a stored pixel hash.
  - A looping guest is killed by the epoch while the host survives (mandatory).
  - An over-allocating guest fails the call and a fresh instance still probes.
  - A 10,000-entry listing pages without host memory growth.
  - A stream worker emitting frames without `Bind` is killed.
  - Built-in and Wasm decoders match pixel hashes on QOI fixtures.
- **Susie** (Windows, opt-in, P3) is a helper process speaking `lt:format`. It maps `00IN` and `00AM`
  to still and archive, `GetPicture` to decode and `GetArchiveInfo` to list, with extraction always
  into a host-checked spool. 32-bit-only SPIs run in a 32-bit helper while the viewer stays 64-bit.
  There is no Wine path on Linux or macOS: the formats those DLLs exist for become Wasm plugin
  targets.

---

## 7. Formats

"Bundled" means available by default. Every format still goes through the registry and can be
overridden by a user-installed provider.

| Format | Ship as | Candidate implementation | Notes |
|---|---|---|---|
| Folder, loose files, `.nvpls` playlists | host | own | bounded recursion and symlink-cycle detection; read and write upstream playlist format 2.0.1 |
| ZIP/CBZ (read; opt-in write) | bundled, in-process | `zip` (zip2) | ZIP64 and descriptor fixtures, CP437/Shift-JIS names (`Local`/`UTF8`/`Auto` like upstream), raw names preserved |
| JPEG, PNG, GIF, BMP, TIFF, WebP, ICO, DDS, QOI | bundled, in-process | `image` with chosen features, `zune-jpeg` if faster, `image-webp` | startup must not wait for Wasm instantiation |
| Animated GIF/APNG/WebP | bundled | `image` timelines | disposal/delay fixtures |
| SVG | bundled | `resvg` | no network, explicit font/resource policy |
| 7z/CB7, RAR/CBR, TAR/CBT, LZH | first-party archive pack (worker) | **spike C decides** between libarchive (reader-only build), `sevenz-rust2`, and the 7-Zip SDK | upstream reads RAR through 7-Zip's own code, so keep that route available. The unRAR licence restriction means RAR ships as a separable pack. Publish unsupported encrypted/multivolume cases |
| PDF | first-party worker | `pdfium-render` + pinned PDFium builds; pure-Rust `hayro` evaluated | serialised PDFium calls; scripts/actions/network disabled; region-at-DPI rendering; MuPDF rejected (AGPL) |
| JXL, AVIF | bundled behind features | `jxl-oxide`; `rav1d` + `avif-parse` or libavif | pure Rust preferred |
| HEIC/HEIF | optional pack (worker) | `libheif-rs` | LGPL and patent exposure, so isolate it |
| RAW, PSD, EXR | optional plugins | `rawler`, `psd`, `exr` | long tail |
| Video/audio | first-party media pack (worker) | **FFmpeg driven directly** (spike E, [report](docs/spikes/e-media.md)); GStreamer is the qualified second backend and libmpv the external-player role | licence-clean build flags chosen before first release: an LGPL-only FFmpeg passed the spike's conformance suite; upstream's six container families as the test matrix |
| GLB/glTF | ecosystem milestone | `gltf` + host renderer | external buffers only through granted handles |
| EPUB (image-only) | plugin | ZIP + spine parser | a gap in NeeView today; common for manga |
| Windows WIC codecs | Windows-only bridge (worker) | WIC | parity for users who rely on installed codecs |
| Susie `.spi/.sph` | Windows-only, opt-in, high-trust bridge | out-of-process like `NeeView.Susie.Server`, per-bitness helpers | P3; declined on Linux and macOS with the reason written in the ledger |

Deep dives: [sol-architecture §6](docs/council/sol-architecture.md) and
[fable-ux §6](docs/council/fable-ux.md).

---

## 8. UX, theming, input and scripting

This section follows **[fable-ux §7](docs/council/fable-ux.md)**, the clear best of the nine on this
topic. Read it in full when building the UI. The key points:

### 8.1 Theme system

- **Format.** A superset of the GPUI Kit theme JSON, so every Kit community theme loads unchanged.
  NeeView `NeeView.Theme/1.0.0` files import with their references and `Key/0.5` alpha expressions
  preserved, so imported themes stay editable. JSON5 input is accepted, with a published JSON
  Schema generated from the token enum.
- **Three tiers of tokens:** about 30 primitives (`palette.accent`, neutrals), the 112 Kit semantic
  colour keys plus fonts, radius and shadow, and about 80 app tokens (`viewer.*`, `spread.*`,
  `filmstrip.*`, `slider.*`, `osd.*`, `gesture.*`, `tapzone.*`, `mark.*`, density, motion, icon pack).
- **Value grammar:** colours (`#RRGGBB[AA]`, `oklch()`, `hsl()`; `#AARRGGBB` only in NeeView
  files), `$ref`, `ref / alpha`, and `mix`, `lighten`, `darken`, `contrast(bg)` computed in OKLCH.
  References are resolved by topological sort, and cycles are a load error that names the keys.
  Unknown keys are kept for forward compatibility.
- **Data-oriented resolution.** `enum TokenId: u16` indexes dense colour, length and duration arrays,
  so painting does no string lookups. Budgets: resolve under 5 ms, restyle under 50 ms, hot reload
  under 100 ms.
- **Beyond colour.** Density presets (`compact`, `comfortable`, `touch` with 44 px targets);
  motion tokens tied to the OS reduced-motion setting; icon packs as SVG folders tinted by token; a
  content-adaptive viewer background (NeeView's `BackgroundType.Auto`, clamped for contrast); look
  packs (`theme.json`, `icons/`, `fonts/`, optional layout and keymap that never apply without a
  checkbox).
- **Tooling.** A live token inspector (hover an element to see its tokens and the source line), a
  WCAG contrast lint at load time and in CI, a safe-mode key (`Ctrl+Alt+Shift+T` or
  `--safe-theme`), and golden screenshots per built-in theme.

### 8.2 Layout

There are three layers. **Bars** are ordered item lists you can drag between edges. **Docks** use
Kit's `DockArea`. The **reveal layer** is ours: each edge is pinned, overlay or auto-hide, with
parameters ported from `AutoHideConfig` (delays, hit margins, focus lock, edge-conflict modes).
**Workspaces** remember layout per window state (windowed, maximised, fullscreen). Presets:
*NeeView Classic*, *Reader*, *Browser*, *Organiser*. A corrupt layout falls back to its preset and
keeps the broken file as `.bak`. Floating panels and a floating main view are extra GPUI windows
hosting a one-panel dock (spike A).

### 8.3 Commands and input

- **One command table** holds built-ins, parameterised clones (`CopyToFolderAs.1`) and script
  commands (`Script_*`), so NeeView keybinding mementos round-trip (grok-parity). Commands have
  stable dotted IDs (`page.next`) plus `legacy` aliases for every upstream name. A test fails if any
  upstream name is unmapped. Each command carries typed parameter schemas (driving the settings UI,
  palette prompts, keymap and script API), pair partners, pure `enabled`/`checked` queries, and an
  OSD policy (`always`, `when-chrome-hidden`, `never`) in place of the per-command "show message"
  flag.
- **Logical vs physical direction.** `page.next` follows reading order and `page.left` follows the
  screen. Arrows bind to the physical family by default, so right-to-left manga and left-to-right
  comics both work without rebinding.
- **One trigger grammar** for keys, sequences, mouse buttons and chords, wheel, U/D/L/R/C gestures,
  the 17 drag actions, long-press, tap zones, touch, trackpad and gamepad. Bindings are scoped by
  context (`viewer`, `viewer.loupe`, `panel.bookshelf`, `text-input`…) and layered as defaults →
  preset (`neeview`, `modern`, `vim`, `mpv`) → user `keymap.toml`. Recognisers are pure state
  machines over event slices, replayable in tests, using upstream's thresholds
  (`MinimumDragDistance`, `GestureMinimumDistance`, touch radii).
- **Tap zones** generalise NeeView's L1/L2/R1/R2/Center into an editable grid, mirrored for RTL
  books. The `neeview` preset reproduces the upstream zones exactly.

### 8.4 Discoverability (the main improvement over the original)

- A command palette (fuzzy search over localised titles, IDs and legacy names; parameter prompts;
  opens in under 30 ms).
- Unified quick-open across history, bookmarks, playlists and pages.
- A gesture HUD showing the live match and possible continuations.
- A which-key overlay after the first chord of a sequence.
- A binding inspector ("what does this do?").
- Searchable settings that also match NeeView's original setting names, in any UI language.

### 8.5 Reading ergonomics, accessibility, i18n

- **Reading.** N-type smart scroll with an optional overlap cue. `spread.shift` is remembered per
  book. A continuous strip handles webtoons and scrolls. The scrubber shows thumbnail tooltips and
  chapter and bookmark markers. Position is saved on every turn (debounced). Pages are pixel-honest
  at 100% on HiDPI.
- **Accessibility.** The viewport is an image node named "page N of M, filename". Completed page
  changes are announced politely ([A] live-region support), never once per refining tile. F6
  cycles regions. Every drag action has a command alternative. Orca, NVDA and VoiceOver passes are
  release criteria from beta onward.
- **Internationalisation.** Fluent, bootstrapped by converting NeeView's 9 `.restext` languages
  (about 2,700 English keys, MIT, attributed) with `xtask restext2ftl`. Natural sort is locale-aware
  (`icu_collator`). UI layout mirrors independently of book reading direction. IME is tested with
  fcitx5 and ibus.

### 8.6 Scripting

QuickJS (`rquickjs`) runs on a dedicated worker with a heap cap, a wall-time watchdog and
`script.cancel`. A versioned `nv` facade mirrors `CommandHost`: `Book`, `Config`, `Command`,
panels, `Player`, and the `OnStartup`, `OnBookLoaded`, `OnPageChanged`, `OnPageEnd` and
`OnWindowStateChanged` events. Scripts read a state snapshot with a local overlay for their own
writes; committed command batches are serialised; a new event queues only after the originating
callback finishes, with cycle detection. Imported scripts and startup hooks stay **disabled until
the user reviews them**. CLR and `System.IO` calls get a line-level diagnostic plus a scoped
replacement (for example a permissioned `nv.System.Run` and an authorised file-exists check). The
22 files in `SampleScripts/` are the conformance suite. `Environment.NeeViewCompat = "46.3"` tells
scripts which API they target, and `leafturn.d.ts` typings are generated from the schemas.

---

## 9. Settings, persistence and NeeView import

- **Locations.** XDG on Linux, `Application Support` and `Caches` on macOS, `%APPDATA%` on Windows,
  and `--portable` for everything beside the binary. Files: `settings.toml`, `keymap.toml`,
  `layouts/*.toml`, `themes/`, `scripts/`, `plugins/`, `library.sqlite`, `cache/`.
- **Sparse settings.** Write only non-default values (as NeeView's `DiffJsonConverter` does), with
  schema versioning, ordered migrations, atomic writes plus a previous-good copy, and a "failed to
  load" report that never destroys the file. One Rust schema generates serde types, the settings
  UI, docs, JSON Schema and the `nv.Config` map. Config paths mirror NeeView's where a concept is
  unchanged.
- **Library state** (history, bookmarks, page marks, folder configs, quick access, playlist index,
  locator evidence, file-operation journal) lives in SQLite with one writer, transactional
  migrations and backups before upgrades. Reading position is debounced during reading and flushed
  on close. Caches are a separate database and directory, so a cache purge never touches history.
- **Per-field book policy.** Implement `BookSettingPolicy` per field (`Default`, `Continue`,
  `RestoreOrDefault`, `RestoreOrContinue`, `RestoreOrDefaultReset`). A single global precedence
  rule can't express "rotation: RestoreOrContinue, effect profile: Continue". [C]
- **Import** (`leafturn import neeview <dir|backup.zip>` and a first-run wizard):
  - **Dry run first.** Show counts, conflicts, unmapped values and unresolved paths, then apply in
    one transaction against a staged profile with rollback records.
  - **Idempotent.** Source fingerprints and record identities mean importing twice duplicates
    nothing, and an interrupted import can resume.
  - **Exact upstream names.** Read `UserSetting.json`, `History.json`, `Bookmark.json`, legacy
    `Pagemark.json`, `Foldres.json` and `QuicAccess.json` (those typos are the real on-disk names),
    `Playlists/*.nvpls`, `Themes/*.json` and `Scripts/*.nvjs`. Accept the obsolete aliases and parse
    `FormatVersion` with version-specific defaults for omitted fields.
  - **Path remapping.** Map drive letters and UNC shares to mounts (`D:\Manga` → `/mnt/manga`).
    Keep original path and entry identity, and keep unresolved records for later relinking.
  - **Never.** Never import cached pixels (thumbnails rebuild). Never copy plugin binaries. Never
    mutate the source profile.
- **Export:** one ZIP backup with a manifest, versions and checksums.

Deep dive: [astra-core "UI, scripting and saved state"](docs/council/astra-core.md) and
[astra-delivery "Interface, scripts and durable user data"](docs/council/astra-delivery.md).

---

## 10. Platforms and packaging

| Lane | Packages | Must-pass behaviour |
|---|---|---|
| **Linux Wayland and X11** (distinct test targets) | Flatpak primary (portals, least privilege); AppImage with a tested compatibility floor; tarball; in-tree deb/rpm/AUR/Nix recipes promoted only with an owner and a passing install test | fractional scale and mixed DPI; IME (fcitx5/ibus); DnD in and out; portals; `xdg-activation` for single-instance focus; Orca; GNOME, KDE and a wlroots compositor |
| **macOS** | signed, notarised `.app` + DMG; Apple Silicon first, x64 only when native decoders build in CI; Homebrew cask | document types/UTIs and Finder open events on cold and warm launch; Retina moves; VoiceOver; Wasmtime JIT entitlement (or a qualified interpreter); helpers signed inside-out |
| **Windows** | signed MSI or MSIX + portable ZIP; winget manifest generated from the final artifact | per-monitor DPI changes mid-drag; long and UNC paths; per-user Open With (defaults stay under OS control); Narrator/NVDA; optional shell thumbnail provider brokered to a bounded helper |

Platform realities to plan around, not fight [C]:

- **Wayland** has no global window placement, so restore restores size only. "Always on top" and
  "full desktop span" depend on the compositor and appear as *unavailable, with the reason* rather
  than failing. Tray icons use StatusNotifierItem where present.
- **Flatpak portals grant only the selected file**, so opening one image does not grant its
  siblings. You need "open containing folder" via an explicit directory grant, persisted where
  supported, with revocation tested (astra-delivery). This is a real UX design task, not a
  packaging detail.
- **Thumbnails** are private per profile by default. Integration with the freedesktop shared cache
  (and Quick Look or Explorer providers) is opt-in, and private or encrypted books are never
  exported.
- **Single instance:** a local socket or named pipe carrying the CLI, with `--new-window` parity.
  Shell activations go into one queue, and there are tests for paths starting with `-`,
  percent-encoding and many files at once.
- **App identity:** a reverse-DNS ID on a domain the project controls, derived everywhere from one
  release inventory. Preview builds get a separate identity and profile.

Deep dive: [astra-delivery](docs/council/astra-delivery.md), the best of the nine on packaging,
signing, notarisation, winget and release operations.

---

## 11. Open-source practice and quality

- **Licence.** `MIT OR Apache-2.0` for original code (matching Rust ecosystem norms and Kit's
  Apache-2.0). Translated NeeView material keeps its MIT notice and a provenance record (upstream
  path and commit). `NOTICE` credits NeeView for behaviour, names, translations and converted
  themes. Fonts, icons, sample media and NeeView's own third-party payloads are audited separately
  and not imported by default.
- **Identity.** Don't use NeeView's name or icon. Describe the project as "compatible with and
  inspired by NeeView", and **tell the upstream author before the first public release**.
- **Optional codecs** with licence or patent exposure (UnRAR, libheif/HEVC, FFmpeg/mpv builds)
  live in separable packs. `cargo-deny` enforces an allow-list, and each artifact ships an SPDX or
  CycloneDX SBOM. Per-channel rights review happens before anything is enabled by default.
- **Governance.** A maintainers file with an owner per subsystem (reader core, codecs, each
  platform, releases); DCO sign-off with no CLA; a code of conduct; a private security channel
  (codecs, archives and plugin boundaries are the attack surface). Lightweight RFCs cover the **four
  public APIs**: WIT interfaces, theme tokens, command IDs and the config schema. Semver applies to
  those from 1.0. A behaviour change that diverges from NeeView updates its ledger row in the same
  PR.
- **Contribution on-ramp.** Good-first-issues are seeded with format plugins, themes and
  translations, which need no core knowledge. Contributors can build and test the full reader
  offline without publisher credentials.
- **Testing:**
  - `cargo nextest` + `proptest` for spread navigation, sort ties, transforms, identity under sort,
    reservations and cancellation races.
  - **Trace replay** against the Windows oracle (§3).
  - **Pixel goldens:** the CPU reference is exact for lossless and geometry, with documented
    tolerances for resampling and ICC and separate backend screenshot tolerances. A golden is never
    re-baselined just to turn CI green; updates ship old, new and diff images plus a rationale.
  - **Fuzzing** (`cargo-fuzz`) for probes, archive metadata, decoders, IPC envelopes, stride
    arithmetic, settings, theme and keymap parsers, and import. That includes decompression bombs,
    truncated reads, worker death and malformed plugin output. Short smoke runs on each PR, longer
    nightly campaigns, and an OSS-Fuzz application at beta.
  - **Packaged-install gates:** cold install, file-manager activation, offline open, upgrade with
    an existing library, uninstall, on every official channel.
  - GUI and audio tests run only inside isolated headless compositors and virtual sinks.
- **Benchmarks.** `criterion` for kernels and tracing spans for queue, read, decompress, decode,
  colour, IPC copy, atlas admission and presentation. User-visible gates run on dedicated reference
  machines with recorded hardware, driver and corpus hash, and long benchmark runs save traces
  incrementally (at most every 2 minutes). Fail on an absolute budget miss or a confirmed ≥ 10–15%
  regression.

---

## 12. Performance budgets

These are proposed gates, not measurements. Reference machines: a 4-core laptop or Ryzen 5 5600G
and an Apple M1, each with 16 GiB RAM, integrated GPU and SSD; a 2560×1440 60 Hz viewport plus a
4K stress display; and an 8 GiB low-memory profile. Report OS-cold and app-cold caches separately.

| Interaction | Gate |
|---|---|
| Cold launch → first local preview | p95 ≤ 1.2 s |
| Open a local 200-page JPEG CBZ → first readable page (≥ 1024 px long edge) | p95 ≤ 350 ms; first full viewport ≤ 600 ms |
| Warm spread turn (input → both pages correct at viewport resolution) | p95 ≤ 50 ms, p99 ≤ 85 ms; ≥ 90% next-spread readiness in sequential reading |
| Interactive pan/zoom/rotate on a 32k² tiled page | p95 CPU frame work ≤ 8 ms (≤ 4 ms stretch); ≥ 99% of intervals ≤ 2 refresh periods; refinement ≤ 250 ms after rest |
| 24k × 16k tiled TIFF | first preview ≤ 1 s; newly exposed tile p95 ≤ 150 ms |
| 1M-entry ZIP64 index | resident metadata ≤ 64 MiB; first 100 rows ≤ 500 ms; full natural sort ≤ 10 s |
| Distant ZIP seek over a 40 ms RTT, 20 MiB/s share | bytes ≤ member + directory + 512 KiB; first preview p95 ≤ 1.5 s |
| Solid group, monotone access | ≤ 1.15× one sequential pass in expanded bytes; cancel acknowledged ≤ 50 ms |
| Memory | reservations ≤ configured caps; zero stale results attached; process tree ≤ 900 MiB in the baseline reader test; repeat at 192 MiB |
| Video | 1080p30 + audio, under 1% due-frame drops, p95 A/V ≤ 50 ms; 4K60 is a fast-path goal only |
| UI | 100k-row lists scroll at refresh; palette ≤ 30 ms; theme switch ≤ 50 ms; idle = 0% CPU and no timers |

Fixture definitions: [astra-core "Performance contract"](docs/council/astra-core.md).

---

## 13. Roadmap

### Phase 0: six pass/fail spikes before product code

These come from sol, with fable's dock and offscreen-wgpu spikes folded in. Each spike is throwaway
code, ends with a written result in `docs/spikes/`, and is time-boxed in engineer-weeks.

| Spike | Weeks | Pass | If it fails |
|---|---|---|---|
| **A · Build, windows, input** | 2–3 | Kit 0.10.0 packages repeatably on Wayland, X11, macOS and Windows. Two windows; dock detach/reattach and auto-hide overlay prototype; 100–200% scale moves; real clipboard, open-files and drop; Japanese IME commit and cancel; open, list and navigate with VoiceOver, NVDA and Orca. | Native Wayland, IME, basic accessibility and redraw problems are release blockers. Try a small upstream patch, then an alternative Kit pin or backend. |
| **B · Atlas and compositor** | 3–4 | 24k × 16k tiled and 16 MP pages meet §12 on all four lanes; 10-minute tile churn across two 4K windows plateaus; seam grid passes at fractional scales; nearest-neighbour exact; drag-rotate is interactive via rung 2; offscreen wgpu pass ≤ 4 ms at 1440p. | Ship stock atlas modes for early milestones. Up to 8 engineer-weeks for rung 4. If that fails, **reopen the stack or scope decision before parity UI**. |
| **C · Decode budgets and solid access** | 2–3 | Index a 10k-entry ZIP, nested ZIP→RAR/7z, 1 GiB-expanded solid 7z, legacy Japanese names and huge progressive or tiled sources. Order and bytes match upstream. Ten nearby solid members cost ≤ 1.4× extracting the farthest alone. Progress visible within 250 ms. Archive backend chosen. | Swap the archive backend or narrow the formats declared. Publish replay metrics and use bounded pre-extraction. |
| **D · Provider boundary** | 2–3 | A Wasm PNG guest and a native PDFium worker built independently against the draft WIT. Reload, invalid-output rejection, CPU/memory/time cutoffs, restart without losing host state. Adapter overhead p95 ≤ 2 ms per 512 px tile; throughput ≥ 70% of native. | Keep the semantic contract and adjust buffers before freezing WIT. Keep hot formats compiled in. Delay public native installs. |
| **E · Media** | 2–3 | Packaged codec candidates play 1080p30 + audio for 10 minutes within §12 while scrolling and opening settings; seek p95 ≤ 350 ms; stale frames never overwrite a new seek; an archive-member path works. Media backend chosen. | Qualify the second backend, or use the bounded decode plus rung 4. Offer "open in external player" during beta. |
| **F · Oracle and migration** | 1.5–2 | Reference traces captured for odd/even spreads, divide, wide pages and rotation. Command aliases mapped. One real 46.3 backup imported (theme, bookmarks, per-book history, gesture presets). One event script run through the broker. | Fix identity and settings semantics before any panel work. Re-estimate script and alias coverage. |

**Kill test first.** Inside spike A/B, the first week should produce one CBZ page and one CBR page
on screen on Wayland, decoded off the UI thread, in the same entry order as Windows NeeView
(grok-min's one-week kill criterion). If that doesn't happen in a week, stop and re-plan.

### Phases

| Phase | Effort (eng-months) | Delivers | Exit |
|---|---|---|---|
| 0 · Feasibility | 3–4 | the spikes above, the frozen parity ledger, and the platform-equivalent policy | every spike dispositioned |
| 1 · Reading MVP (P0) | 7–10 | folder/ZIP/CBZ, baseline stills, single/facing, RTL/LTR, resume, keys/mouse/wheel, page list, filmstrip, slider, history, palette, theme hot reload with two built-ins, the 50 most-used commands, signed packages, keyboard and screen-reader paths | P0 traces green on all four lanes; §12 still-image budgets met; daily-usable |
| 2 · Library beta (P1) | 10–14 | 7z/RAR/PDF, nested books, animation, all panels, docking and auto-hide, workspaces, gestures, drag actions, tap zones, binding editor and inspector, bookmarks/playlists/search, NeeView import, 9 languages, file operations, slideshow, about 180 commands | a NeeView user imports and keeps reading; import is idempotent; archive, damage and library suites pass |
| 3 · Plugins, scripts, media (P2) | 12–18 | WIT 1.0 candidate, plugin manager, SDK and template, QuickJS `nv`, effects and profiles, export/print, video, Windows WIC/Susie bridges, touch | a third party ships a format plugin without touching the repo; `SampleScripts/` dispositions done; media gates pass |
| 4 · Parity release (P3 + hardening) | 8–12 | close the ledger, long-session, security, accessibility and packaging/upgrade gates, publish ABI v1 | every P0–P2 row passes or has an approved equivalent |
| E · Ecosystem | 3–6 to the first expansion | signed catalogue, HEIC/AVIF/JXL/RAW packs, GLB orbit, EPUB | a plugin installs and decodes without rebuilding Leafturn |

**Dependency order.** Freeze identity and navigation before history and import. Prove decode and
compositor limits before freezing the public ABI. Implement command IDs before script aliases, and
shared effects before export. Rerun the spike suite on every Kit upgrade.

**Effort, honestly.** Sol estimates **40–58 engineer-months**: about **4–6 months to the reading
MVP and 16–24 months to parity for three experienced full-time engineers**, or 24–36 months for
two, plus 0.5–1 FTE ongoing maintenance for codecs, signing and GPUI upkeep. Treat that as the
scale of the full parity goal. For a solo builder working with agents, the realistic first target
is **Phase 0 plus the Phase 1 reading MVP**. Parity is a multi-year horizon, and the ledger is what
keeps it honest.

---

## 14. Risks, ranked

| # | Risk | Mitigation and decision owed |
|---|---|---|
| 1 | **GPUI can't composite external GPU content portably** (verified). Video, free rotation and effects depend on CPU round trips or a patch. | Spike B first. Escape ladder with the 8-week cap on rung 4. The renderer sits behind one adapter crate. Pursue an upstream external-frame primitive. Decide whether SDR sRGB is enough for the 1.0 claim. |
| 2 | **Kit churn.** Weekly breaking releases on a `gpui-pre` snapshot. | Exact pin, Kit confined to two crates, nightly canary, an upgrade slot per milestone. |
| 3 | **Real desktop behaviour** differs from what the framework claims (IME, DnD, floating panels, screen readers per compositor). | Spike A on real desktops, a named owner per lane, published per-compositor dispositions. |
| 4 | **Codec distribution and licensing** (RAR, HEVC, FFmpeg/mpv, PDFium builds) and native helper sandboxing in signed packages. | Separable packs, SBOMs, per-channel review, grant-denial tests in installed builds, and an honest trust label where confinement isn't proven. |
| 5 | **Solid/nested archives and huge images** defeat bounded memory. | Restart groups, quotas across the ancestry, preview-plus-limit messages, provider-declared peak working sets. |
| 6 | **The behavioural long tail** (per-field mementos, page-part maths, Japanese collation, CLR scripts, Susie). | Oracle traces, ledger rows, real (consented, redacted) profiles and scripts as fixtures. |
| 7 | **Touch and detachable panels** are missing upstream. | Single-pointer touch until upstream lands multi-touch; an "open in window" command if drag-out fails. |
| 8 | **Scope versus capacity.** This is a large program for a small team. | The MVP is the first commitment. The ledger tiers stop scope from leaking into earlier phases. |

---

## 15. The road not taken: keep C# and use Avalonia

The two planners that got only "plan neeview cross platform port" (Grok and Sonnet, with no
mention of Rust) **both independently recommended keeping the C# code**. Their plan: extract a
`net10.0` core, keep the WPF app as the Windows build, and add an Avalonia shell for Linux and
macOS. Grok grounded this in the real `NeeView.csproj`. Sonnet estimated 5–8 developer-months to a
Linux/macOS reading build.

That is a real signal about cost. It is **rejected for this project** because it fails the goals
you set:

- a Rust, data-oriented core with explicit budgets;
- formats as sandboxed plugins (video, HEIC, GLB and beyond);
- a theme system designed from the ground up;
- independence from a single upstream maintainer's WPF tree. It would also be a downstream fork
  carrying two UI stacks.

Two of its lessons do carry over:

- **The canvas is the schedule.** Codecs exist already. The page frame, loupe and gesture
  behaviour is where the time goes, so Phase 1 is built around the page element and the trace
  oracle.
- **A one-week kill test.** Adopted at the start of Phase 0.

---

## 16. Decisions that are yours

1. **Scope of 1.0.** Is 46.3 parity the 1.0 bar, or is 1.0 the Phase 2 library beta with parity as
   2.x? My recommendation: make the Phase 2 beta the first public "1.0-ready" target and track parity
   as a published percentage.
2. **Susie.** Windows-only opt-in bridge in Phase 3 (planned), or community plugin only?
3. **GPUI fork tolerance.** If upstream rejects an external-frame primitive, is an opt-in patched
   build acceptable? My recommendation: never for the default build, but acceptable as an opt-in
   feature with an owner.
4. **First-run preset.** *NeeView Classic* after an import and *Reader* on a fresh install is my
   recommendation.
5. **Name.** See below.
6. **Mobile.** Kit mentions iOS and Android behaviours. Out of scope here; confirm.

---

## 17. Name

Working name **Leafturn**: turning a leaf, the core act of a reader. Two planners (astra-core and
astra-delivery) proposed it independently, and the name is free on crates.io as of 2026-11-19.
Other candidates from the council:

- **Tobira** (扉, "title page / door"): the most evocative given NeeView's Japanese roots. The
  crates.io name is taken by an unrelated relay tool, though an app can still use it with prefixed
  crate names.
- **FolioTurn** (free on crates.io).
- **Mekuri** and **Quire** (both taken on crates.io).
- Folio, PageSpan, FrameLeaf, Folioframe, Leafglass.

Do a trademark and GitHub search before going public.
