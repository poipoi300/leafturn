# RFC 0161 · Nested books, ancestry budgets and multi-hop locators

Issue [#161](https://github.com/poipoi300/leafturn/issues/161) adds bounded
nested-book and nested-archive support (`folder -> archive`, `ZIP -> ZIP`,
and `ZIP -> archive provider` via `lt:format`).

## 1. Cumulative ancestry budgets

Every nested book open shares one cumulative budget across its entire
ancestry tree. Counters never reset when descending into a nested archive or
moving to a sibling container.

| Budget | Default | Meaning |
| --- | --- | --- |
| `max_depth` | `8` | Maximum nesting levels below the outer book (outer container = `0`; depth `9` is rejected) |
| `max_entries` | `100_000` | Cumulative entries examined across outer and all inner containers |
| `max_read_bytes` | `512 MiB` | Cumulative bytes read across all sources in the ancestry |
| `max_expanded_bytes` | `512 MiB` | Cumulative decompressed output bytes produced across the ancestry |
| `max_expansion_ratio` | `100` | Maximum ratio of cumulative expanded bytes to physical compressed input bytes once expanded output exceeds the 64 KiB grace floor |
| `max_spool_bytes` | `256 MiB` | Cumulative disk bytes written to the book's private spool |

Exceeding any limit aborts immediately with a typed `BudgetLimit` error
(`BookError::LimitExceeded(BudgetLimit)`).

### Stored vs compressed inner archives

- **Stored inner archives** (`Method::Stored` inside a ZIP, validated local
  header and bounds): exposed directly as a bounded zero-copy `Window` slice
  over the parent `ByteSource`. Zero spool directories or files are created.
- **Compressed or solid inner archives**: extracted streamingly into a single
  quota-charged private spool owned by the book and its derived readers:
  - Private directory (`0o700` on Unix), created lazily on first spool write.
  - Generated opaque filenames (`spool-<counter>-<rand>.bin`) created with
    `create_new` and `O_NOFOLLOW` — archive member names are never used as
    filesystem paths.
  - Disk quota and expansion limits are enforced on every streamed chunk
    before writing to disk; on any breach or decode failure, the partial
    spool file is removed immediately.
  - Dropping the book and its readers removes all spooled files and the
    private directory deterministically.

## 2. Configuration schema (`settings.toml`)

Adds an optional `[NestedArchive]` table to `schema_version = 1` with
`default_source = "leafturn-1-nested-archive-config"`:

| Key | Type | Default | Hard cap | Meaning |
| --- | --- | --- | --- | --- |
| `AllowRaisedLimits` | `bool` | `false` | — | Explicit opt-in required before any limit above the safe default takes effect |
| `MaxDepth` | integer | `8` | `64` | Nesting depth budget |
| `MaxEntries` | integer | `100000` | `10000000` | Cumulative entry budget |
| `MaxReadBytes` | integer | `536870912` (512 MiB) | `68719476736` (64 GiB) | Cumulative read byte budget |
| `MaxExpandedBytes` | integer | `536870912` (512 MiB) | `68719476736` (64 GiB) | Cumulative expanded byte budget |
| `MaxExpansionRatio` | integer | `100` | `10000` | Cumulative expansion ratio budget |
| `MaxSpoolBytes` | integer | `268435456` (256 MiB) | `68719476736` (64 GiB) | Cumulative private spool disk budget |

All numeric limits must be at least `1` and at most their hard cap. When
`AllowRaisedLimits` is `false`, `NestedArchiveSettings::effective_limits()`
clamps each configured limit to at most the safe default (allowing users to
tighten limits without opting in, while requiring explicit opt-in to raise
them).

## 3. Durable multi-hop locators (`lt-core::locator`)

Extends `PageSelector`, `PageEvidence`, and `DecodeMember` additively so
existing flat locators and persisted SQLite records remain untouched:

- `ContainerStep`: either `File(PathBuf)` (an archive file inside a folder
  root) or `Member { raw_name: Arc<[u8]>, duplicate: u32 }` (an archive
  member inside a parent archive).
- `PageSelector::Nested { containers: Arc<[ContainerStep]>, raw_name: Arc<[u8]>, duplicate: u32 }`:
  identifies a leaf member inside a non-empty chain of outer-to-inner
  containers, preserving exact duplicate ordinals at every hop.
- `PageEvidence::NestedMember { archive: Option<FileStamp>, size: Option<u64>, digest: Option<[u8; 32]> }`:
  carries leaf member metadata plus, for folder-rooted nested archives, the
  outer archive file's `FileStamp` so adding or removing sibling files in a
  folder recovers pages inside unmodified chapter archives cleanly.
- `DecodeMember::Nested(Arc<[DecodeMember]>)`: gives collision-free decode
  cache identity across arbitrary container chains.

`PageLocator::resolve` reconciles nested locators with the same guarantees as
flat locators (`Exact` in the same revision, `Recovered` on unique digest or
unchanged outer archive file at the same selector, `Ambiguous` when multiple
candidates match, `Changed` when occupied without verification, `Missing`
when absent).
