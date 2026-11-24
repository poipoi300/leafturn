# RFC 0025 · Library database

Issue [#25](https://github.com/poipoi300/leafturn/issues/25) establishes the
`library.sqlite` contract under [PLAN §§4, 9 and 11](../../PLAN.md).
A folder or archive book can leave history, appear in several bookmark
folders, or be temporarily unreachable and still have one reading memory.

## Version 1 and version 2

The catalog owns the SQLite connection and serializes writes in immediate
transactions. Setting memory and changing history membership can commit
together. Bookmarks and other library panels can reference the same book
from independent rows. Library state lives outside the decode cache.

| Table | Identity and contents |
| --- | --- |
| `book` | Allocated, non-reused integer ID. The resolution and native path are independent of optional reading memory and its observation time. |
| `book_origin` | Canonical imported key, its first exact spelling, and the book it resolves to. Multiple imported keys can reference the same book. |
| `history` | At most one membership per book, ordered by its last access descending and then book ID ascending. Removing membership leaves the book and memory available. |
| `bookmark` | Version 2. At most one membership per book with the time it was made, ordered newest first and then by book ID ascending. Removing membership leaves the book, its memory and its history available, and a bookmark needs neither. |

Version 2 adds `bookmark` for the Reading MVP's `cmd.ToggleBookmark`
([#42](https://github.com/poipoi300/leafturn/issues/42)). A bookmark is a
membership of the same book record that history and reading memory use, so a
book that is recent and bookmarked has one memory, and the saved page survives
turning either membership off. Setting a bookmark that exists keeps the time it
was first made. A relink that merges two books keeps one bookmark with the
older time and drops the merged-away book's row, as it does for history. The
table holds no folder, parent or order: Phase 2's bookmark library adds those
in a later migration, and may then allow a book in several folders as this
RFC's opening describes. The version 1 to version 2 upgrade only creates the
table, after the snapshot of an upgrade described below.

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
an explicit ambiguity flag. Version 1 records whole-page identity, matching
the upstream save format, and [#37](https://github.com/poipoi300/leafturn/issues/37)
adds an optional `half`, `Left` or `Right`, the physical side of a divided
page that was showing. Records written before it read as no half.

## Reading position

The reader reports the settled frame: its lowest page ordinal, the half of a
divided page, and the book's current settings, including the wide-page flag.
A journal keeps the latest report per book and writes it, with the history
access, in one transaction once reading has paused for two seconds, at most
fifteen seconds after the first report of a burst, on a flush, and when the
app closes. One thread owns the writer. The memory is the shared book memory
of this RFC; it never enters the thumbnail cache, whose database a purge can
delete.

The thread writes any report past its deadline before it reads another
message, and a failed write waits out another pause.

The writer thread stamps each report as it arrives, and that instant is both
the history access and the memory's observation time. One transaction can
write several books, so the commit time cannot order them. Stamps strictly
increase: a report that arrives before the clock has passed the last stamp,
or the newest access the library held when the journal started, takes one
tick more. Books read one after another therefore keep that order however
coarse the clock is, or if it stepped back.

## Recent books

[#41](https://github.com/poipoi300/leafturn/issues/41) lists history for the
reader's recent-books panel. The catalog's query joins each membership to its
book and to the book's first origin in canonical key order. It orders the rows
as `history` does: last access descending, then book ID ascending. A row is
keyed by its book ID, never by a path. A relink keeps the surviving ID, so a
moved book keeps its row and a merged alias leaves one row at the later
access. A book that is unresolved, virtual, an unconfirmed mapping hint or
absent from disk stays listed; the reader says it cannot be opened. Listing
through the journal writes the reports still waiting first, so a book read a
moment ago is in its place. With `History.IsSaveHistory` off nothing is
written and the saved history is listed.

The order is observable in the native catalog. Oracle trace
`history-order-on-disk` (#19, replayed under #80) records the order of `Items`
in 46.3's `History.json`, which the source writes newest first and reverses on
load when it finds it oldest first. `source_case_history_order_on_disk` reads
the same three opens back from the catalog.

On open the page policy decides first. The book is completed and sorted as
the opened settings ask before a page is looked up, because the last-frame
test and the ordinal are counted in the order the reader shows, as in 46.3. `Default` always starts at the first
page. Otherwise the saved occurrence is reconciled with the opened pages by
exact selector and revision, then by evidence that only one page carries
(a digest, or the same file). A page that is missing, whose place holds a
different scan, or that several pages could be, starts at the first page and
the reader reports why. An imported name-only record resumes by name, as 46.3
does, and flags a first match among repeats. `RestoreOrDefaultReset` starts a
book left on its last frame at the first page, counting two pages in that
frame in facing mode as 46.3 does. The half applies only if the page still
divides, in the physical side it was seen on whatever the reading order is
now. 46.3 stores no half and reopens on a page's first part.

`IsWide` is written to a `Props` string only when set, and read from a blank
memory that has it set, so 46.3 loses `IsSupportedWidePage = false` across a
restart. Leafturn stores the flag. An imported `Props` string still reads as
46.3 reads it.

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
