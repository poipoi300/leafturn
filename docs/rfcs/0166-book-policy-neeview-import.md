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
| `RestoreOrDefaultReset` | Configured default | Remembered book value (falls back to default when policy is bypassed) |

Each field resolves independently through `SelectMode::resolve` and
`BookSettingPolicy::mix` / `BookSettingPolicy::resolve_open`. The native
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

`apply_to_profile` writes imported state into a `ProfileTarget` covering four
outputs:

- `settings.toml` (native reader settings via `apply_settings_to_native`)
- `keymap.toml` (preset and built-in shortcut overrides via
  `apply_keymap_to_overrides`)
- `library.sqlite` (books, reading memory, history, and bookmarks staged on an
  isolated `Catalog::snapshot_to` copy and updated inside one `Catalog::write`
  transaction)
- `neeview-import-state.json` (`schema_version = 1`; source fingerprints,
  search histories, playlists with mapped native paths, bookmark folders,
  quick access, folder states, themes, and disabled script names)

### Safety invariants

1. **Read-only validation first:** Existing `settings.toml`, `keymap.toml`,
   `library.sqlite`, and `neeview-import-state.json` are validated before any
   file is modified. Corrupt target files abort immediately without writing.
2. **Idempotent no-op re-runs:** Re-applying the same source profile and path
   map computes identical target states, writes zero files, executes zero
   SQLite mutations, and returns `ProfileApplyReport::is_noop() == true`.
3. **Single-transaction staged commit with rollback:** Every dirty target is
   written and `sync_all()`ed to a temporary file inside its target directory
   before any destination is replaced. Existing target bytes are backed up
   before commit; if replacing any file fails, every previously committed file
   is restored byte-for-byte and every newly created file is removed.
4. **Strict source immutability:** Source profile directories and `.nvzip`
   backups are opened read-only and never modified.

## CLI and first-run wizard

- **CLI (`lt-app import neeview <DIR|BACKUP.ZIP>`):** Headless subcommand
  supporting `--dry-run`, repeatable `--map '<WINDOWS>=<NATIVE>'` (drive
  letters such as `D:\Manga=/mnt/manga` and UNC shares such as
  `\\NAS\Comics=/mnt/comics`), `--probe`, `--profile <DIR>`, `--portable`, and
  `--json`. Never starts GPUI or touches display/audio devices.
- **First-run wizard (`lt-ui::import_wizard`):** Pure `ImportWizardController`
  (`Welcome` -> `SourceAndMapping` -> `Review` -> `Complete`) paired with a
  GPUI Kit `ImportWizardView` styled exclusively with `ReaderTheme` tokens
  verified against WCAG 1.4.3 / 1.4.11 across Light, Dark, and Safe themes,
  with full `Tab` / `Enter` / `Escape` keyboard navigation.
