# RFC 0171 · Reader language and filename order

The Settings window's Appearance page lets the reader choose any of the
nine bundled Fluent languages by its own name. English names alongside the
CJK choices keep them identifiable on systems without those fonts. A change
takes effect in existing windows as well as windows opened later. Labels use the bundled
NeeView translation where it fits, with Leafturn's English wording available
as a fallback. Settings search also accepts Leafturn's English labels and
NeeView's original settings paths and English labels. The interface direction
follows the interface language independently of the book's reading direction.

Settings schema version 1 adds an optional table:

```toml
[System]
default_source = "leafturn-1-system-config"
Language = "ja"
UseLocalizedFilenameSort = true
```

`Language` accepts `en`, `es`, `it-IT`, `ja`, `ko`, `pt-BR`, `ru`, `zh-Hans`
and `zh-Hant`. The default is English, as in earlier Leafturn profiles. A
missing table or key uses its default and saves omit default values.

The Book defaults page offers `UseLocalizedFilenameSort`, off by default.
When enabled, Filename page order uses the selected interface language's
natural collation with numeric digit runs. This applies to folder and archive
pages, including ZIPs with a disk-backed index. A new book in localized
Filename order uses its complete listing to choose the first page. Filename
order retains directory grouping and the occurrence tie-break used to
distinguish duplicate entries. Entry order and adjacent-book navigation keep
their existing comparators.

A book captures its filename collation when opened. Reload keeps that collation
and the current traversal mode so the recorded page number still names the same
occurrence. To apply a changed collation to a book already on screen, open it
again from a file or folder.
