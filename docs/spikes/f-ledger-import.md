# Spike F: oracle and migration

## Question

Can NeeView 46.3's behaviour and save data be turned into (a) a machine-checked parity ledger and
(b) a correct, idempotent importer, and what does doing so say about identity and settings
semantics before any panel work starts? The decision it informs is the "if it fails" clause of the
spike F row in [PLAN §13](../../PLAN.md#13-roadmap): fix identity and settings semantics before
panel work, and re-estimate script and alias coverage.

Spike F is not one of the A/B spikes, so there is no first-week Wayland CBZ/CBR result to record.

## Setup

- Leafturn revision: branch `spike/f-ledger-import`, based on `main` at `4e6455d`.
- Reference: NeeView 46.3, commit `686a43362dc4b3c9f2ea014240dbba2d0e9fbcaa`, fetched by
  `scripts/fetch-neeview-ref.sh` into `ref/NeeView` (read-only, 2,221 C# files). The legacy
  page-mark format was read from tag 39.5, commit `bb4cb2a`.
- Toolchain: Rust 1.100.0, cargo-nextest 0.9.151, cargo-llvm-cov 0.9.1, cargo-deny 0.21.0,
  uv 0.13.8. Linux x86-64 (kernel 7.3.4). No GPUI Kit, GPU or display is involved.
- **No Windows machine and no NeeView binary.** Nothing in this report is a measurement of
  NeeView running. "Measured" below means counted or executed here against the source text or
  against our own code; "assumed" means read from the source and not yet confirmed by a run.
- Fixtures: `crates/lt-settings/tests/fixtures/` (hand-derived; its README gives the derivation
  per file). Commands: `cargo run -p xtask -- ledger generate`, `cargo run -p xtask -- ledger
  check`, `cargo run -p xtask -- import-dry-run <profile dir or backup> [--map 'D:\=/mnt/d']`,
  `cargo nextest run --workspace`. Each ran once; they are deterministic and use no cache.

## Pass criteria

From the PLAN §13 row (time box 1.5–2 engineer-weeks; on failure: fix identity and settings
semantics before any panel work and re-estimate script and alias coverage), plus the
deliverables of the spike brief:

| # | Criterion | Threshold |
| --- | --- | --- |
| 1 | Reference traces captured for odd/even spreads, divide, wide pages and rotation | traces exist under `oracle/traces/` |
| 2 | Command aliases mapped | every registered upstream command name, obsolete name and clone/script pattern has a ledger row; 0 unmapped |
| 3 | One real 46.3 backup imported (theme, bookmarks, per-book history, gesture presets) | a backup written by NeeView 46.3 imports with every value accounted for |
| 4 | One event script run through the broker | an `On*` script executes against the `nv` facade |
| 5 | Ledger is generated and machine-checked | generator reproduces the checked-in file; CI test enforces schema, one owner, tests-or-pending |
| 6 | Importer is correct on derived fixtures and idempotent | every fixture value staged or reported; second apply is a no-op |

## Results

| Scenario and lane | Run count | Raw samples or trace path | Measured result and unit | Threshold | Pass/fail |
| --- | --- | --- | --- | --- | --- |
| 1. Reference traces, Windows | 0 | none; procedure in [docs/oracle/README.md](../oracle/README.md), tooling in `oracle/capture/` (untested) | 0 traces captured; 36 traces specified | traces for spreads, divide, wide pages, rotation | **Fail (blocked):** no Windows VM, no NeeView binary |
| 2. Command aliases mapped, source text | 1 | `ledger/neeview-46.3.toml`, rows `cmd.*`, `cmdalias.*`, `cmdpreset.*` | 249 rows: 224 registered commands, `cmd.None`, 2 patterns (clone, script), 5 script events, 13 retired names, 4 binding presets; 0 names without a row | 0 unmapped upstream names | **Pass as inventory.** Leafturn command IDs do not exist yet |
| 3. Real 46.3 backup imported | 0 | none | no backup written by NeeView was available | every value accounted for | **Fail (blocked):** replaced by criterion 6 on derived fixtures |
| 4. Event script through the broker | 0 | none | not attempted: `lt-script` has no host. Script files are listed, their header bindings parsed, and `Script_*` bindings imported | one `On*` script executes | **Fail (not attempted)** |
| 5a. Ledger generation, Linux | 1 | `cargo run -p xtask -- ledger generate` then `ledger check` | 1,308 rows written; regeneration is byte-identical to the checked-in ledger and schema | reproduces the checked-in files | **Pass** |
| 5b. Ledger rules in CI, all lanes | 1 | `cargo nextest run -p xtask` (78 tests; none needs `ref/`; the validator's call `cargo metadata`), then `bash tools/ledger_tests_gate.sh` on each lane | checked-in ledger satisfies every rule: unique IDs, one owner that is a workspace crate, known lanes, tests-or-pending with the milestone bound, every test ID resolves in source and is in the harness's own test list | 0 violations | **Pass** |
| 6a. Import of derived fixtures, Linux | 1 | `cargo nextest run -p lt-settings` (84 tests); `cargo run -p xtask -- import-dry-run crates/lt-settings/tests/fixtures/neeview-46.3` | 46.3 fixture: 6 files, 14 locations, 6 books, 0 conflicts, 1 value not staged (search history); legacy fixture: 5 files, 4 values reported, 2 notes | every fixture value staged or reported | **Pass** |
| 6b. Idempotent apply | 1 | tests `applying_the_same_import_twice_duplicates_nothing`, `merging_the_same_batch_twice_changes_nothing`, `a_later_backup_updates_what_moved_and_a_new_mapping_resolves_in_place` | second apply: 0 inserted, 0 updated, staged profile equal before and after; the same data as a backup ZIP has the same fingerprint; a later backup updates 1 book and 1 location, 0 conflicts | second apply is a no-op | **Pass** |
| Gates, Linux | 1 | `uv run --locked pre-commit run --all-files`, `cargo nextest run --workspace`, `cargo deny check`, `bash tools/ledger_tests_gate.sh`, `bash tools/rust_coverage_gate.sh` | commit hooks pass; 467 Rust tests pass (185 from this spike); deny: advisories, bans, licenses, sources ok; changed-line coverage 99% | all green, coverage ≥ 90% | **Pass** |

### Measured: the ledger

`ledger/neeview-46.3.toml` has 1,308 rows, extracted from the source and joined with
`ledger/seed-46.3.toml`.

| Namespace | Rows | What a row is |
| --- | --- | --- |
| `cfg` | 643 | one `Config` property by JSON path (700 nodes in the schema: 67 objects, 633 leaves; 598 read-write, 72 read-only legacy, 30 ignored; 73 obsolete) |
| `api` | 262 | one script member (40 classes; 193 properties, 69 methods; 32 on `nv` itself) |
| `cmd` | 232 | 224 registered commands, `None`, the clone and script patterns, 5 script events |
| `mode` | 67 | one value of a mode enumeration |
| `cli` | 16 | one command-line option |
| `drag` | 15 | one drag action |
| `effect` | 14 | one effect type |
| `cmdalias` | 13 | one retired command name |
| `file` | 12 | one save file |
| `panel` | 12 | one panel or bar |
| `susie` | 11 | one member of the Susie plugin contract |
| `archive` | 7 | one archive type |
| `cmdpreset` | 4 | one binding preset |

- Tiers: P0 136, P1 636, P2 491, P3 45. Owners: 14 crates; `lt-script` 275, `lt-core` 248,
  `lt-ui` 176, `lt-catalog` 150, `lt-layout` 117, `lt-raster` 100, `lt-platform` 69,
  `lt-format-host` 62, `lt-input` 46, `lt-command` 27, `lt-app` 17, `lt-theme` 12,
  `lt-settings` 8, `lt-source` 1. 38 rows are restricted to some lanes.
- Evidence: 46 rows carry test IDs (P0 1, P1 36, P2 9) and 37 are marked `input_accepted`. No
  row is marked `behaviour_matches`, because no test here ran against NeeView output. A test ID
  resolves only to a test every lane runs: a function under a `test` attribute, not ignored or
  conditionally compiled, in a source file that a target `cargo metadata` reports as tested
  (and that keeps the test harness) reaches through `mod` declarations. Only the built-in
  `#[test]` counts. That check reads source and runs inside the test suite. A second one asks
  the harness: each CI lane lists its tests with `cargo nextest list`, outside the suite, and
  `cargo run -p xtask -- ledger registered` fails for a cited Rust test the list does not show
  as run, which catches what source cannot show, such as an attribute macro removing a test.
- Pending: 135 P0 rows wait on `phase-1` and 600 P1 rows on `phase-2`. That is the bound: the
  validator refuses a pending milestone that is unknown, already done, or later than the tier's
  phase, and marking `phase-1` done fails CI while any P0 row still points at it.
- Commands: 97 of 224 take a parameter (30 parameter types); 12 are in 6 pairs; 20 share
  another command's parameter; 52 have a default binding (48 shortcut, 3 touch, 12 mouse
  gesture). Input scheme B overrides 5 shortcuts and C overrides 6.
- Defaults: of the 633 leaf properties, 522 resolved to a literal default (constants and
  string concatenations are followed), 40 have no initialiser, and 71 keep the upstream
  expression (sizes, colours, computed values). Every command parameter property has a resolved
  default; generation fails otherwise, because the importer rebuilds sparse parameters from them.
- Retired settings: of the 53 retired properties 46.3 still reads, 8 have a setter that hands
  the value to a successor unchanged (typo aliases such as `WindowTittle`); the generator
  records that from the setter body, together with what the setter does with `null`, and only
  those are forwarded automatically.

### Measured: the importer

- Files read: `UserSetting.json`, `History.json`, `Bookmark.json`, `Pagemark.json`,
  `Foldres.json`, `QuicAccess.json`, `Playlists/*.nvpls` (2.0.1 and the version 1 string list),
  from a directory or a backup ZIP; `Themes/*.json` and `Scripts/*.nvjs` are listed, and script
  headers are parsed for default bindings.
- Version steps implemented from `UserSettingValidator.cs`: 38, 39, 40, 40.3, 40.5, 41, 42.0.6,
  43, 45, and the 46.0 alpha 1, 2 and 5 blocks, except the parts listed under follow-ups.
- Hostile input: a save file is limited to 256 MiB and a profile to 512 MiB and 100,000
  entries, counted after decompression; a backup archive is limited to 256 MiB as stored, checked
  before it is parsed, because the ZIP reader allocates the ZIP64 end record's extensible data
  whole and that record lies inside the archive; ZIP offsets are read as counted from the first
  byte, as NeeView writes them, so the reader never scans for a shifted origin; a backup's entry count is taken from its end
  record and its central directory is read one header at a time, so nothing is indexed before
  the cap;
  nesting is limited to 128 levels in both JSON readers; values of the wrong shape are reported,
  never indexed into.
- Applying over an earlier import: library records merge. `UserSetting.json` replaces what
  `UserSettingTools.Restore` replaces when NeeView imports it: every setting (a file without
  `Config` restores defaults), every command binding, and drag actions when the file has that
  table, so a value the newer file no longer sets returns to its default instead of lingering.
  A file with a value of the wrong type, which NeeView cannot deserialise, stages and resets
  nothing; the report lists what was wrong and says so. Null is not such a value where NeeView
  reads it as "not set" (the members of a command memento), where .NET takes it (any string,
  object or collection) or for an enumeration, which NeeView's converter reads as the zero
  member; it is for a number or boolean. A null command memento or drag action leaves the
  binding staged earlier as it was, as NeeView's restore does, and creates a clone or script
  command that was not there; leaving the entry out is what resets it. Drag actions are checked
  as `JsonDragActionParameterConverter` reads them, in both its forms and before the action's
  name is looked up, from a table of its three parameter types kept in the importer. The check is as complete as the reader's type checks:
  the 52 settings carried as raw JSON are not checked. A source with scripts but
  no settings file updates script bindings as NeeView does when it reads the script folder
  again: gestures and the argument the user changed outlive a new header. Under a replaced
  command table the bindings of a script the source does not carry are left as they were, and
  script and theme files are only added. Tests:
  `a_later_settings_file_replaces_what_an_earlier_one_staged`,
  `a_settings_file_replaces_only_the_tables_neeview_restores_from_it`,
  `a_settings_file_neeview_cannot_load_stages_and_resets_nothing`,
  `a_script_folder_read_again_keeps_the_bindings_the_user_set`.
- Script files are decoded as upstream's `StreamReader` does, by UTF-8, UTF-16 or UTF-32
  byte-order mark, before their header is read for default bindings.
- Tests: 185 added (`lt-core` 5, `lt-catalog` 6, `lt-settings` 96, `xtask` 78).
  The push gate (`tools/rust_coverage_gate.sh`, changed lines against `origin/main`) reports
  99%: 10,627 lines, 105 missed. The spike's `lt-core` and `lt-catalog` files are at 100%; the lowest files are
  `xtask/src/main.rs` (the 10-line binary entry point, 0%) and
  `crates/lt-settings/src/neeview/report.rs` (96.2%, the failing-writer branch of five
  `writeln!` calls).
- Dry run of the 46.3 fixture with one mapping rule (`--map 'D:\Manga=/srv/manga'`):

```text
Staged records:
  bookmark folders: 2
  bookmarks: 4
  command bindings staged: 8
  drag actions changed: 1
  folder states: 3
  history entries: 4
  locations: 14
  playlist entries: 4
  playlists: 1
  quick access entries: 3
  quick access folders: 1
  scripts (disabled until reviewed): 2
  settings changed from default: 16
  themes: 1
Unmapped values: 1
  History.json BookshelfSearchHistory = ["vol"]: recognised, not staged by this importer yet
Conflicts: 0
Unresolved Windows roots: 4
  D:\ (locations: 3); add a mapping `D:\=<native path>`
  E:\ (locations: 1); add a mapping `E:\=<native path>`
  F:\ (locations: 2); add a mapping `F:\=<native path>`
  \\nas\comics (locations: 2); add a mapping `\\nas\comics=<native path>`
Second apply changes nothing: true
```

### Measured: what the 46.3 source says that the plan documents do not

Each line is a reading of the pinned source, checked into the ledger or the importer's tests.
None has been confirmed against a running NeeView.

| Finding | Source | Plan text it corrects |
| --- | --- | --- |
| A clone is named `Name:N`; the separator is a colon. | `NeeView/Command/CommandNameSource.cs` | PLAN §3 and §8.3, grok-parity §2.2 (`Name.N`) |
| There are five script events: `OnStartup`, `OnBookLoaded`, `OnPageChanged`, `OnPageEnd`, `OnWindowStateChanged`. | `NeeView/Script/ScriptCommandSource.cs` | grok-parity §2.8 (three) |
| A script command's default bindings come from `// @shortcutkey`-style header comments in the script file, so a `Script_*` entry in `UserSetting.json` is a difference against the script, not against a table. | `NeeView/Script/ScriptCommandSource.cs`, `NeeView/Command/Commands/ScriptCommand.cs` | not stated |
| Default bindings depend on `Command.PresetInputScheme` (three schemes) and `Command.PresetPageReadOrder` (paired commands swap keys, wheel directions and gestures). | `NeeView/Command/CommandTable.cs` (`CreateDefaultMemento`) | PLAN §3 treats the `NextPage` bindings as one default |
| `History.json` is written newest first, as `Path`, `LastAccessTime`, `Page`, `Props`; pre-46 files carry settings in a separate `Books` array. | `NeeView/BookHistory/BookHistoryCollection.cs`, `BookHistory.cs` | grok-parity §2.9 (newest last) |
| History and bookmarks share one memory per book; start-up loads history, folders, then bookmarks, so the bookmark's copy wins. | `NeeView/BookMemento/BookMementoCollection.cs`, `NeeView/System/AppSequence.cs` | not stated |
| `Props` omits `IsWide` when false and the reader starts from true: `IsSupportedWidePage = false` does not survive a save and load. | `NeeView/Book/BookMemento.cs` | not stated; needs trace `history-wide-flag-roundtrip` |
| A member missing from `Props` holds the type's zero value (`Sort` absent is `FileName`), not the configured default (`Entry`). | `NeeView/Book/BookMemento.cs`, `NeeView/Config/BookSettingConfig.cs` | not stated |
| `PageSortMode` has 11 values. | `NeeView/Book/PageSortMode.cs` | grok-parity §2.1 (9) |
| An unknown enumeration name is read as the enumeration's first member; an unknown property is skipped. | `NeeView/NeeView/Text/Json/JsonEnumFuzzyConverter.cs`, `NeeView/Config/DiffJsonConverter.cs` | not stated |
| A `\\server\share` root keeps the spelling first seen in the session. | `NeeView/Book/UncPathTools.cs` | not stated |
| 46.3 has no reader for `Pagemark.json`, and a backup never contains it. The last reader is in 39.5. | `NeeView/SaveData/Importer.cs`, `Exporter.cs`; tag 39.5 `NeeView/SidePanels/Pagemark/PagemarkCollection.cs` | PLAN §9 lists it beside the live files |
| A backup is a ZIP named `.nvzip` whose folder entries are joined with a backslash (`Playlists\Default.nvpls`). It collects files from wherever settings relocate them. | `NeeView/SaveData/Exporter.cs`, `ExportBackupCommandParameter.cs` | PLAN §9 (`backup.zip`) |
| `View.IsLimitMove` and `View.IsMoveLockStart` are still read from old files but their setters are empty, so 46.3 itself drops them. | `NeeView/Config/ViewConfig.cs` | not stated |
| The script API cannot report the visible half, the view angle or the scale; CLR interop is on by default. | `NeeView/Script/ViewPageAccessor.cs`, `JavascriptEngine.cs` | PLAN §3 assumes halves are recordable from a script |

### Assumed, not measured

- Every fixture is our reading of the serializer code. A real file may differ in ways the code
  does not show: the build number in `Format`, property order, values a migration left behind.
- The importer's version steps were translated from `UserSettingValidator.cs`; none was checked
  against what 46.3 produces from a real old profile.
- Merge rules for a re-import (newer reading wins, existing tree arrangement is kept, playlist
  entries append) are our choice. NeeView's own backup import replaces history and bookmarks
  wholesale.
- The library state is an in-memory model. PLAN §9's single SQLite writer, one transaction and
  rollback records are not exercised.
- Tier and owner of each row come from grok-parity §2 through the mapping in the seed header;
  no maintainer has reviewed them row by row.
- The oracle procedure and scripts were never executed.

## Decision

**Overall: inconclusive on the oracle half, pass on the ledger and importer half.** Criteria 5
and 6 pass. Criteria 1, 3 and 4 are not met and cannot be met without a Windows VM, a real
backup and a script host. Criterion 2 passes as an inventory; Leafturn's own command IDs do not
exist yet, so "mapped" means "every upstream name is a ledger row", not "every name resolves to a
Leafturn command".

Because the oracle half is not met, the row's failure clause applies as written: **fix the
identity and settings semantics below before any panel work.** None of them needs the VM. Phase 1
reading work (page element, spread maths) may start: it does not depend on these records, and
its own acceptance needs the traces of `docs/oracle/` in any case.

### Identity semantics to fix before panel work

Each item is a property of NeeView's data that the catalog schema must take a position on. The
source evidence is in Results; the oracle trace that would confirm it is named where one exists.

1. **A location is one string, and only the file system can split it.** NeeView identifies a
   book, and a page in a playlist, by one `\`-joined string that runs from the drive through the
   archive file into its members (`D:\a.zip\ch1\001.jpg`). Nothing marks where the file ends.
   PLAN §4.2's durable locator (root file plus typed selectors) therefore cannot be built at
   import time. Fix: the catalog keeps the origin spelling as the record identity
   (`LocatorKey`), a separate resolution state (`Unresolved`, `Mapped`, `Virtual`), and derives
   root and selectors only when a location resolves, as evidence attached to the record. History,
   bookmark and playlist panels must list unresolved records and key their rows by record
   identity, never by resolved path.
2. **One memory per book, shared by history and bookmarks.** `BookMementoCollection` holds one
   `BookMemento` per path; a history item and every bookmark of that book serialise the same
   `Page` and `Props`. On load, history is read first and bookmarks second, so a bookmark's copy
   wins. Fix: a `book` table for the memory, with `history` (last access) and `bookmark` (tree
   membership) as separate tables that reference it. A bookmark has no resume position of its
   own.
3. **A page is remembered by entry name, not by ordinal, and not by half.** `Page` is the entry
   name relative to the book. Resume is `FindIndex(e => e.EntryName == name)`: the first match
   wins when names repeat, and a missing name starts from the first page. The visible half is not
   stored anywhere. Fix: the resume record holds the entry name as imported and, once resolved,
   the duplicate-name ordinal PLAN §4.2 wants; a record that resolved by first match is flagged
   ambiguous. Parity for "resume on the right half" (PLAN §3) is to resume on the page, which
   trace `divide-resume-right-half` must confirm before Leafturn stores a half.
4. **Normalisation is part of identity, and upstream's is session-dependent.** Drive letters are
   upper-cased and trailing separators dropped (`QueryPath`); the rest of the path is compared
   byte for byte although NTFS is case-insensitive; a `\\server\share` root keeps whichever
   spelling was seen first in the session (`UncPathTools`). Fix: one normal form, applied on
   import and on every later write: upper-case drive letter, lower-case share root, no trailing
   separator, the rest untouched. Relinking merges records that turn out to be one file.
5. **User-arranged trees have no IDs.** Bookmark and quick-access nodes are identified only by
   position; sibling folders may share a name and a folder may list the same target twice. The
   importer uses (folder path, target, occurrence) as the idempotency key and keeps position as
   an attribute. Fix: the catalog assigns its own row IDs to tree nodes and stores the import key
   beside them, so later edits in Leafturn do not turn a re-import into a conflict storm. The
   merge rule for a re-import after the user rearranged the tree on either side needs a decision;
   today the existing arrangement is kept and the difference is reported.
6. **Command identity is a name with two extensions.** A clone is `Name:N` (the separator is a
   colon; PLAN §3 and §8.3 write `Name.N`), a script command is `Script_<file stem>`, and a
   script clone combines both. Fix: Leafturn's command ID type carries (base, clone number) and a
   script reference explicitly, with the upstream spelling as its legacy alias.
7. **Time is an instant at 100 ns resolution.** `LastAccessTime` and `EntryTime` are written with
   the local UTC offset. The catalog stores instants at that resolution; "newer wins" in history
   merges depends on it.

### Settings semantics to fix before panel work

1. **"Default" is three things.** A property missing from `UserSetting.json` holds the 46.3
   initialiser. A member missing from a history `Props` string holds the *type's* zero value,
   which differs: `Sort` absent means `FileName`, while the configured default is `Entry`. A
   command binding missing from `Commands` holds a default that depends on two settings,
   `Command.PresetInputScheme` and `Command.PresetPageReadOrder`. Fix: Leafturn's sparse settings
   store names its default source per table, and the keymap stores the preset it is a difference
   from. The importer already resolves bindings to absolute values for this reason.
2. **Unknown and retired values are silent upstream.** An unknown key is skipped, an unknown
   enumeration name becomes the enumeration's first member (not the property's default), and
   retired properties come in three kinds: ignored, forwarded to a successor, and accepted but
   discarded by an empty setter (`View.IsLimitMove`). Fix: Leafturn's loader reports all three
   and never rewrites a file it could not fully read, as PLAN §9 already asks; the importer's
   report categories are the starting list.
3. **The policy needs the previous book's settings as persistent state.** `Continue` reads
   `Config.BookSetting`, which is saved in `UserSetting.json`, so "continue" survives a restart.
   The policy has twelve fields; `Page` takes only three of the five modes; `SortSeed` follows the
   memory regardless of policy; a resume-style open bypasses the policy; and a folder of folders
   forces recursion only when the book has no memory. `lt-core::book_setting` implements this.
   Fix: treat "current book setting" as a setting, not as session state.
4. **46.3 appears to lose `IsSupportedWidePage = false` on every save and load.** The `Props`
   writer omits the flag when false and the reader starts from true. The importer follows the
   reader for `Props` and keeps an explicit `false` from pre-46 `Books` records. Trace
   `history-wide-flag-roundtrip` decides whether Leafturn must reproduce the loss; until then
   the ledger row for the flag should not be marked as matching.
5. **Save files can live outside the profile.** `History.HistoryFilePath`,
   `Bookmark.BookmarkFilePath`, `Playlist.PlaylistFolder`, `Theme.CustomThemeFolder` and
   `Script.ScriptFolder` relocate them; the backup (`.nvzip`) collects them from wherever they
   are. Fix: the import wizard asks for a backup first and treats a profile directory as the
   fallback; the dry run already says which files it could not see.
6. **`Pagemark.json` is out of 46.3's reach.** 46.3 has no reader for it and never writes it into
   a backup; only profiles last opened by 38.x or earlier have one. Fix: keep the converter (it
   is small and tested) but move the ledger row to P3 and drop "legacy `Pagemark.json`" from the
   P1 import promise in PLAN §9.

### Where the retired and out-of-scope settings land (#36)

Spike F found that the generated P0 rows included settings that Phase 1 cannot
exercise, and that two generated sentences were wrong: `ViewOrigin` and
`IsViewStartPositionCenter` do not map to nothing (46.3's setters assign
`ViewHorizontalOrigin` and `ViewVerticalOrigin`), and every `nv.Config` claim is
now open because the scripting runtime is being replaced (#9). The ledger settles
the fourteen rows this way:

| Row | Tier | Why |
| --- | --- | --- |
| `Archive.Zip.IsFileWriteAccessEnabled` | P0 | Phase 1 is read-only and the default stays `false`; writing is `archive.ZipArchive.WriteAccess`, P2, `phase-3` |
| `Image.Standard.IsAnimated{Gif,Png,Webp}Enabled` | P1, `phase-2` | playback arrives with animation; the first frame is `mode.PageContent.AnimatedStill`, P0 |
| `Image.Standard.SupportFileTypes` | P1, `phase-2` | the import converts a pre-46 list into additions and exceptions (#6) |
| `Performance.PreExtractSolidSize` | P1, `phase-2` | solid 7z and RAR books |
| `View.ViewOrigin`, `View.IsViewStartPositionCenter` | P1, `phase-2` | the importer reports them and does not convert them yet (#6) |
| `View.MainViewMergin` | P1, `phase-2` | the importer stages it as `MainViewMargin`; reading it into the reader is the import (#6) |
| `View.IsLimitMove`, `View.IsMoveLockStart` | P0 | upstream's setters discard the value, so reporting it is the whole result |
| `View.AutoRotate`, `View.BaseScale`, `Performance.IsPreExtractToMemory` | P3 | script aliases and a retired no-op; declined with the scripts (#9) |

A converter that does convert is #6's work. A P0 `cfg` row no longer claims the
UserSetting.json round trip or `nv.Config`; it claims what its tests run.

### Revised estimates for alias and script coverage

These are estimates from the counts above, not measurements.

- **Aliases.** The inventory is finished and is data: 224 commands, `None`, the clone and
  script patterns, and 13 retired names (11 with a registered successor, 2 that upstream drops
  on load). Assigning Leafturn IDs and the "no upstream name unmapped" test is about half
  an engineer-week once `lt-command` has an ID type. The cost that the count hides is behaviour:
  97 commands carry parameters and bindings depend on six preset combinations. That is command
  work, not alias work, and the ledger rows carry it.
- **Scripts.** The surface is larger than "the host and about twenty accessors": 262 static
  members in 40 classes, plus two maps that scripts lean on most, `nv.Config` (the 633 setting
  leaves) and `nv.Command` (224 commands, each with `Execute` and `Patch` over 30 parameter
  types). In the 22 sample scripts, `nv.Config` paths are used 37 times, `nv.Command` 22 times,
  four host methods 12 times, `nv.Book` 9 times, `nv.Bookshelf` twice, and a CLR call once.
  So 21 of the 22 samples need about thirty members plus the two maps, both of which fall out
  of the settings schema and the command table: about 3–4 engineer-weeks after those exist. The
  remaining 230 or so members (panel accessors, node trees, the media player, effect layers)
  need the panels first and are about 6–8 engineer-weeks inside Phase 3. CLR interop is on by
  default upstream, so "every script runs" is not a reachable target; the decline with a
  line-level diagnostic in PLAN §8.6 stands, and one sample (`OnPageChanged.nvjs`,
  `System.IO.File.Exists`) needs the authorised file-exists replacement.
- **Importer.** Phase 2 lists "NeeView import". The file readers, version steps, path mapping
  and idempotent merge exist with tests; what remains is the storage engine, Leafturn's own
  settings schema to map onto, and the conversions listed below. About 3 engineer-weeks, down
  from an unsized item, with the real-backup run as the main unknown.

## Follow-ups

| Owner | Next step | Closes when |
| --- | --- | --- |
| Maintainer | Stand up the Windows VM of `docs/oracle/README.md` §2 and run its first-session checklist. | The ten open questions in `docs/oracle/README.md` §10 have recorded answers. |
| `xtask` | Fixture generator and shot decoder specified in `docs/oracle/README.md` §3. | `fixtures/oracle/manifest.json` exists and a decoded shot round-trips a page ID, half and rotation. |
| Maintainer | Capture the `spread-*`, `divide-*`, `rotate-*` traces, then `policy-*`, `history-*`, `import-backup-twice`. | Traces are under `oracle/traces/` and criterion 1 can be re-scored. |
| Maintainer | Export one real 46.3 backup (consented, redacted) and run `cargo run -p xtask -- import-dry-run` on it. | Every value is staged or explained; the fixture `Format` build number and any shape the derived fixtures got wrong are corrected. Criterion 3 re-scored. |
| `lt-catalog` | Turn the identity items of the decision into the SQLite schema: `book`, `history`, `bookmark`, tree row IDs with import keys, location resolution state, merge inside one transaction with rollback records. | The in-memory `Library` is replaced and the idempotency tests run against the database. |
| `lt-settings` | Leafturn's own settings schema with a mapping from each `cfg.*` row; staged values that have no Leafturn meaning (Windows paths, Susie, WIC) become explicit declines. | The dry run's "staged" count splits into mapped and declined, with no silent third group. |
| `lt-settings` | Conversions not implemented: panel layout renames, drag-action parameter changes, the pre-46 effect layers, pre-39 font sizes, external-app placeholders, pre-44 bookmark re-sort, and 43 of the 45 retired settings whose setter converts or drops the value (`Book.BookThumbnailFileName`, `Bookshelf.ExcludePattern`, `SlideShow.IsSlideShowByLoop` and others; `System.IsNaturalSortEnabled` and `Panels.IsVisibleItemsCount` are done). Each is reported today when its input is present. | Each has a step and a test, or a written decline in its ledger row. |
| `xtask`, `lt-settings` | Generate the three drag-action parameter types into the importer schema; the importer checks them against a hand-written table (`DRAG_PARAMETERS`). | The table is gone and the schema test covers them. |
| `lt-settings` | `Commands` entries under an unknown name are reported as unknown without checking their members, although NeeView deserialises every entry first; drag actions are checked first. More generally, drive "would NeeView load this file" from its converters and from reference traces, not from hand-written checks. | A file NeeView refuses is refused for the same reason, shown by a trace. |
| `lt-settings` | Read backups through `lt-provider-zip` instead of the `zip` crate, now that `main` has it. | `zip` is no longer a dependency of `lt-settings`. |
| `lt-settings` | Stage the context menu, search histories and Susie plugin list (reported as "not staged"). | They have records or written declines. |
| `lt-command` | Command ID type carrying base, clone number and script reference; table mapping every `cmd.*` and `cmdalias.*` row to a Leafturn ID. | A test fails when an upstream name has no mapping (PLAN §8.3). |
| `lt-script` | Smallest `nv` broker that can run one event script, then the sample-script conformance list. | Criterion 4 re-scored. |
| Coordinator | Correct PLAN: clone names are `Name:N` (§3, §8.3); `Pagemark.json` is a pre-39 file 46.3 cannot read (§9); backups are `.nvzip`; history is saved newest first. | PLAN and the seed inventory agree with the ledger. |

**Repeat on a Kit upgrade:** nothing. This spike does not touch GPUI Kit. **Repeat when the
parity target moves off 46.3:** `ledger generate` against the new tag (the diff of the ledger is
the change list), the importer fixtures, and the oracle matrix.
