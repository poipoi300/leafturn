# RFC 0166 · Per-field BookSettingPolicy and NeeView 46.3 import

Issue [#166](https://github.com/poipoi300/leafturn/issues/166) completes
per-field `BookSettingPolicy` resolution across book transitions and reopen,
adds the full NeeView 46.3 profile importer (`lt-app import neeview` and the
first-run import wizard in `lt-ui`), and finishes the remaining Spike F
cleanups in `lt-settings` and `xtask`.

## Per-field `BookSettingPolicy`

`lt-core::book_setting` models all twelve NeeView 46.3 per-book opening fields
(`BookSettingKey::ALL`) and all five `SelectMode` variants (`Default`,
`Continue`, `RestoreOrDefault`, `RestoreOrContinue`, `RestoreOrDefaultReset`),
plus the three `PageSelectMode` variants (`Default`, `RestoreOrDefault`,
`RestoreOrDefaultReset`).

| Mode | Unremembered book | Remembered book |
| --- | --- | --- |
| `Default` | Configured default | Configured default |
| `Continue` | Current book value | Current book value |
| `RestoreOrDefault` | Configured default | Remembered book value |
| `RestoreOrContinue` | Current book value | Remembered book value |
| `RestoreOrDefaultReset` | Configured default | Remembered book value. For the page field, a finished book restarts at the first page. |

Each field resolves independently through `SelectMode::resolve` and
`BookSettingPolicy::mix`. The native
`settings.toml` contract for `[BookSetting]`, `[BookSettingDefault]` and
`[BookSettingPolicy]` stays at `schema_version = 1`
([RFC 0001](0001-native-reader-settings.md)).

## NeeView 46.3 schema and archive boundaries

1. **Archive reading through `lt-provider-zip`:** `lt-settings` reads `.nvzip`
   and `.zip` backups exclusively through `lt-provider-zip` and `lt-source`
   with bounded archive, entry-count, central-directory index, per-file, and
   total-decompression caps. `crates/lt-settings/Cargo.toml` no longer depends
   on the `zip` crate.
2. **Generated drag-action parameter schemas:** `xtask ledger generate` extracts
   NeeView 46.3's three polymorphic drag-action parameter types (`MoveScale`,
   `Move`, `Sensitive`) into `crates/lt-settings/data/neeview-46.3-schema.json`
   under `"drag_parameters"`. `lt-settings::neeview::commands` validates both
   `$type` and legacy `Type`/`Value` drag-action parameters directly against
   that generated schema rather than a hand-written table.
3. **Zero silent `"not staged"` drops:** Every recognized NeeView artifact is
   either staged or recorded as an explicit written decline
   (`DeclineCategory`: `WindowsOnly`, `Susie`, `Wic`, `CacheOrBinary`, or
   `UnsupportedFeature`):
   - Search histories (`BookshelfSearchHistory`, `BookmarkSearchHistory`,
     `BookHistorySearchHistory`, `PageListSearchHistory`, `SearchHistory`) are
     staged and merged idempotently.
   - `ContextMenu`, `SusiePlugins`, `Susie.*`,
     `Image.Standard.UseWicInformation`, `Archive.SevenZip.{X86,X64}DllPath`,
     `System.IsTaskTrayEnabled`, `Fonts.IsClearTypeEnabled`, Windows-only
     `Window.*` placement keys, `Thumbnail.ThumbnailCacheFilePath`, and
     unsupported custom WPF themes/backgrounds are explicitly declined.
   - Disposable cache databases (`*.db`, `*.db-wal`, `*.db-shm`) and native
     plugin binaries (`*.spi`, `*.dll`, `*.exe`, `*.so`, `*.dylib`) are noticed
     by name only—never opened or decompressed—and explicitly declined as
     `CacheOrBinary`.

## Transactional profile apply (`neeview::apply`)

`apply_to_profile` writes imported state into a `ProfileTarget` covering five
outputs:

- `settings.toml` (native reader settings via `apply_settings_to_native`)
- `keymap.toml` (preset and built-in shortcut overrides via
  `apply_keymap_to_overrides`)
- `layouts/workspace.toml` (written as `neeview-classic` on a source's first
  import when absent; preserved when already present; see
  [RFC 0164](0164-layout-files.md))
- `library.sqlite` uses the catalog's v3 import transaction for books, reading
  memory, history, bookmark trees, quick access, folder configuration and
  playlists. The merge preserves newer reading progress and records a batch for
  catalog rollback.
- `neeview-import-state.json` keeps source fingerprints and search histories.
  The dry-run report identifies settings, commands, themes and scripts that
  lack a native mapping.

Profile imports take the existing settings and keymap locks. Dirty documents
and recovery copies are staged and synced in their destination directories.
The catalog merge runs last, using SQLite's transaction on the existing file.
Failures restore documents from their staged recovery copies. This rollback
covers returned errors. A process or machine interruption between document
replacements and the database commit can leave a partial profile import.
Re-running the import reconciles the catalog through its normal merge rules.
Source files are opened read-only.

## CLI and first-run wizard

- **CLI (`lt-app import neeview <DIR|BACKUP.ZIP>`):** Headless subcommand
  supporting `--dry-run`, repeatable `--map '<WINDOWS>=<NATIVE>'` (drive
  letters such as `D:\Manga=/mnt/manga` and UNC shares such as
  `\\NAS\Comics=/mnt/comics`), `--probe`, `--profile <DIR>`, `--portable`, and
  `--json`. Never starts GPUI or touches display/audio devices.
- **First-run wizard (`lt-app --import-wizard`):** Opens before the reader on
  the first launch of a fresh profile and can be opened again from the command
  line. Skip saves the dismissal and continues to the reader. Headless import
  apply and the wizard require the profile to be free of other reader sessions.
  The `ImportWizardController`
  (`Welcome` -> `SourceAndMapping` -> `Review` -> `Complete`) paired with a
  GPUI Kit `ImportWizardView` styled exclusively with `ReaderTheme` tokens
  verified against WCAG 1.4.3 / 1.4.11 across Light, Dark, and Safe themes,
  with full `Tab` / `Enter` / `Escape` keyboard navigation.

## Real-profile verification

The official NeeView 46.3 portable build migrated a redacted copy of an
archived 39.5.0 user profile and exported it as an `.nvzip`. All five documents
in the export reported format `46.3.4312`. The 940 history entries retained
their page and book-setting fields after path and timestamp redaction.
[NeeView 46.3 release](https://github.com/neelabo/NeeView/releases/tag/46.3)

Leafturn's dry run with three drive mappings staged 940 history entries and
reported 43 explicit declines, zero unmapped values, and zero conflicts. The
first apply wrote all 940 entries into a new catalog. The second apply wrote
zero profile files and created no import batch. SQLite's quick check passed,
and the source backup's SHA-256 matched before and after the test.
