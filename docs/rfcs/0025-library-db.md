# RFC 0025 · Library database

Issue [#25](https://github.com/poipoi300/leafturn/issues/25) establishes the
`library.sqlite` contract under [PLAN §§4, 9 and 11](../../PLAN.md).
A folder or archive book can leave history, appear in several bookmark
folders, or be temporarily unreachable and still have one reading memory.

## Version 1

The catalog owns the SQLite connection and serializes writes in immediate
transactions. Setting memory and changing history membership can commit
together. Bookmarks and other library panels can reference the same book
from independent rows. Library state lives outside the decode cache.

| Table | Identity and contents |
| --- | --- |
| `book` | Allocated, non-reused integer ID. The resolution and native path are independent of optional reading memory and its observation time. |
| `book_origin` | Canonical imported key, its first exact spelling, and the book it resolves to. Multiple imported keys can reference the same book. |
| `history` | At most one membership per book, ordered by its last access descending and then book ID ascending. Removing membership leaves the book and memory available. |

Access and memory times are signed integer counts of 100 ns intervals since
the Unix epoch. Observation time governs a memory merge independently of
history access time. Bookmark-only memory may have no observation time.

A NeeView key uses the same normalizer as the dry-run importer. Drive letters
are upper-cased, UNC server and share names are lower-cased, and trailing
separators are removed except at a drive root. Path components below the root
retain their case. Virtual places retain their scheme and queries retain
their search words. The first recorded spelling of each key survives.
Unresolved, mapped and virtual are explicit states.

An imported mapping hint retains its exact path units, including any archive
suffix. Import can add or replace a hint on an unconfirmed book. The first
origin spelling and the book's ID survive that update. Once a resolver
confirms the target, only relink changes its location. A confirmed filesystem
book uses an absolute native
key with redundant separators and internal `.` components removed. Both path
forms use platform-tagged native units (POSIX bytes or Windows UTF-16 code
units). The resolver determines case folding, symlink equivalence and where
a legacy compound path enters an archive. A relink to a filesystem book
supplies its confirmed path. If that key is already in use, its record ID survives,
all imported aliases follow it and the later history access wins. The
latest observed memory wins, with the destination winning ties. An actual
memory outranks an empty record, and dated memory outranks undated memory.
Future membership migrations must retarget their book references in the same
relink transaction while retaining their own IDs.

## Reading memory

The version 1 row payload stores book settings, optional shuffle state and
optional occurrence. A native shuffle records its seed and algorithm version.
An imported nonzero seed identifies the NeeView 46.3 order, which uses seeded
.NET Random to sort within each folder. The payload retains the exact legacy
relative entry name when available. An occurrence stores the outer root and
its revision evidence, a native relative path or the raw archive member name
and zero-based duplicate ordinal, and any occurrence evidence already
available. A saved occurrence remains tied to the revision in which the
reader observed it, including after a relink.

An imported name alone leaves the occurrence absent. A reader recording
NeeView's first match among repeats can retain the selected occurrence with
an explicit ambiguity flag. Resume behavior after reorder or revision change
belongs to [#37](https://github.com/poipoi300/leafturn/issues/37). Version 1
records whole-page identity, matching the upstream save format.

## Upgrades and recovery

The database uses application ID `LTLB` and SQLite's `user_version`.
Version 1 initializes an empty database. On an upgrade the catalog holds the
writer lock, publishes a SQLite snapshot of the committed database beside the
primary as `library.sqlite.v<N>.previous`, then applies the pending steps in
order in one transaction. The snapshot includes committed WAL data. A
failed backup or migration stops the upgrade. Corrupt, foreign and
unsupported files are left available for recovery.

The live database belongs to the native profile. Its mapped paths and file
identities are local to the platform that observed them. NeeView imports are
staged by the existing settings importer before any future apply workflow.

The [Spike F report](../spikes/f-ledger-import.md#identity-semantics-to-fix-before-panel-work)
records the save-format evidence. NeeView 46.3's history and bookmarks
serialize a shared memento. The last legacy page-mark reader in 39.5
converts a book path and relative entry name into a playlist entry.
