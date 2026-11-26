# RFC 0025 · Library database

Issue [#25](https://github.com/poipoi300/leafturn/issues/25) establishes the
`library.sqlite` contract.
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
table holds no folder, parent or order; [version 3](#version-3) adds them and
lets a book have places in several folders. The version 1 to version 2
upgrade only creates the table, after the snapshot of an upgrade described
below.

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

## Version 3

[#165](https://github.com/poipoi300/leafturn/issues/165) adds the Phase 2
library. The version 2 to version 3 upgrade creates these tables and gives
every version 2 bookmark a place at the root of the bookmark tree, in the
order the bookmarks were made.

| Table | Identity and contents |
| --- | --- |
| `location` | Allocated ID. Every NeeView key an import brings, with its first spelling, and every native place Leafturn names itself, which has no key. The resolution is `unresolved`, `mapped_hint`, `native` or `virtual`. A key a resolver confirmed is `native` and carries the filesystem evidence it observed and when. |
| `bookmark_node` | Allocated ID. A folder, or one place of a bookmarked book, in a folder or at the root. Siblings are ordered by a dense position from 0, folders and places interleaved as NeeView interleaves them. An imported node keeps its import key and the value its source gave it. |
| `quick_access_node` | The same for quick access: folders, and entries that point at a location with the search words NeeView stored. |
| `folder_config` | One per location: the folder order name, the recursion choice, the shuffle seed and the thumbnail map of NeeView's `Foldres.json`. |
| `playlist` | Allocated ID and a unique `.nvpls` file name. |
| `playlist_entry` | Allocated ID, a dense position, the location it shows, a user-given name and the unlinked flag. Entries may repeat a location. |
| `page_mark` | One per entry: the catalog book and the exact page occurrence the entry resolved to, with its evidence. |
| `import_batch`, `import_change` | One batch per import that changed something: its source fingerprint, its report, and every row it inserted or updated, before and after. |
| `file_operation` | The file-operation journal: one row per operation, with how its target was verified, the evidence observed, its state and whether it failed leaving a partial copy. |

### Bookmark tree

`bookmark` stays the book's membership and its first time; the tree holds
the book's places, and several folders may hold one book, sharing its
memory. Leafturn's commands put a book in a folder once, as NeeView's add
and move commands do: adding a book to a folder that holds it returns the
place it has, and moving a place into another folder that holds its book
removes the moved place, as `MoveToChild` merges it; within its own folder a
place only reorders. NeeView's tree does not refuse repeats otherwise, and
its save files can hold them, so an import keeps the repeats its source
holds. `MoveToChild` also merges a folder into a sibling of the same name;
Leafturn keeps both. Setting a bookmark that exists keeps its time and its
places; a new bookmark gets a place last at the root, where NeeView's
`ToggleBookmark` puts a book. Turning it off removes every place and closes
the gaps they leave. NeeView removes the first place it finds and leaves the
book bookmarked if it had another, a state the command's toggle cannot show.
Removing a book's last place ends the membership; the memory and history
stay. Removing a folder removes everything under it. Triggers keep every
writer's children under folders; the writer refuses to move a folder into
itself or below it. A relink retargets the places and page marks of the
merged-away book with its history and bookmark; where both books had a place
in one folder, the survivor's stays and the other goes.

### Locations

A location key uses the NeeView normalizer above and keeps its first
spelling. As for books, an import or a hint may add or replace a mapping hint
on an unconfirmed location, and only a resolver confirms one, with the
evidence it saw. A native place is keyed by its normalized absolute path and
keeps that path. A mapping hint is a guess: it may continue into an archive
and nothing has checked it.

### Playlists and page marks

`Playlists/*.nvpls` is read as 46.3's `PlaylistSourceTools` reads it:
format 2.0.1; earlier 2.x files, whose UNC roots take the spelling first met
in the file (`PlaylistSourceValidator`; NeeView's cache spans a session)
through the `Path` setter, which clears `Invalid` when the spelling changes;
the 45.0 alpha 4 stamp as 2.0.0; and the `NeeViewPlaylist.1` string list,
which keeps its roots because the converted playlist takes the 2.0.1
initializer. A missing `Format` is the initializer, a later version reads as
2.0.1, and each version component is read as `int.Parse` reads it, with a
sign and surrounding white space allowed. A stamp of another kind of file
is read as a playlist, as the release build reads it, its `Debug.Assert`
compiled out; its roots are normalized when its name sorts before
`NeeView.Playlist`, which .NET decides with a culture-aware comparison and
Leafturn approximates by comparing the names ignoring case, lower case first
on a tie. Properties apply in document order, so an `Invalid` before a
`Path` that changes the path is cleared as the setter clears it. A property
repeated within one item keeps its first place and its last value, where
.NET applies each in turn, so a hand-edited item that repeats `Path` around
`Invalid` can read differently. Comments, trailing commas and a byte-order
mark are accepted, unknown properties skipped, and a value of a type the
serializer refuses fails the file, as it fails NeeView. The profile importer
stages playlists through the same reader: a file NeeView cannot read is
reported and stages nothing, and a stamp it cannot parse fails the dry run,
as for every other save file.

Leafturn writes format 2.0.1 as 46.3 does: two-space indentation, CRLF line
breaks, `Name` when the entry has one, `Invalid` only when true and relaxed
escaping: controls, separators other than the space, private use, U+FEFF and
characters outside the Basic Multilingual Plane become `\uXXXX`. .NET also
escapes code points its Unicode tables leave unassigned; Leafturn writes
them as they are, which NeeView reads the same.

An entry is addressed by its ID and position, never by its target. Moving to
the next or previous entry goes by position, so a repeated page has
neighbours of its own; NeeView finds an entry by its path and returns to the
first repeat. Entries that show one page share a decode identity: the page
mark's book and page selector, including the duplicate ordinal among members
of one name, or else the location. Adding entries may repeat a place the
playlist shows already, where NeeView's `Add` and `Insert` return the entry
the path has; its own files hold repeats, and each stays an entry. Loading a
file replaces the playlist's entries. A path with a drive or share root is a
NeeView location on every platform, as an import keys it, and where that
path is absolute, on Windows, it is also the mapping hint of a location that
has none, so the entry still pins to a native book by its path. A hint an
import mapped, or a place a resolver confirmed, stays as it is. Another
absolute path names a native place, and anything else is a NeeView location.
A stored name equal to the path's file name names nothing of its own and is
dropped. Exporting writes each imported key's first spelling, or the native
path, and refuses a native path with no Unicode spelling. It names every
entry, its file name when it has no name of its own, as NeeView's normal
save does.

A page mark pins an entry to a page occurrence of a catalog book. Toggling
the current page, as `TogglePlaylistItem` does, removes the first entry
pinned to that occurrence or appends one pinned to it, and reports whether
the page is still in the playlist, as it is when it was there twice. The
entry shows the book's path continued by the member's name, in which `/` and
`\` both separate and empty and `.` parts are skipped; a name that would
leave the book by `..`, a root or a drive, or that names nothing, is
refused. An imported entry is pinned when its key lies below one of the
book's origin keys, or its native path below the book's path, as NeeView's
markers take entries whose path starts with the book's, and exactly one page
has the remaining entry name; a name several pages share is left unpinned.
The page slider's marks (`Slider.IsVisiblePlaylistMark`) are the pinned
entries of the current playlist that the reader still verifies against the
open book, exactly or by recovering evidence, as page ordinals in the order
it shows them. Entries on one page draw one mark. A mark sits at the
ordinal's fraction of the last page along the track, mirrored for a
right-to-left slider; as in NeeView, nothing is drawn for a single page or
for 1000 pinned entries or more, repeats included. The in-book commands go
to the nearest mark either way, wrapping and counting the first and last
pages as marks as their parameters ask (`BookPageMarker.GetNearMarkedPage`).

### Imports and rollback

An import merges a staged batch in one transaction with the rules of the
in-memory model Spike F settled them on and, over records it imported,
reports the same tallies and conflicts. A reading observed after the book's
stored memory replaces that memory and the history access, whatever history
holds now, so removing a book from history lets no older record back in. A
scale the library refuses fails the import. An imported mapping replaces an
unconfirmed location's state, an unresolved one never does, and nothing
replaces a confirmed location. A book the import creates starts from its
location's mapping, and an unconfirmed book follows its location only when
the import changes the location, so a hint given to the book since stays. A
tree node, folder config or playlist entry that exists already is compared
with the value its source gave it last time, not with the row as edited
since, so editing in Leafturn never turns a re-import into conflicts; a
folder config or entry never imported is compared with the row. An imported
bookmark whose folder holds a place Leafturn made for its book takes that
place, keeping the place's own fields, and counts as updated; a repeat the
source holds itself is added. A difference keeps the existing record and is
reported. New nodes and entries go last among their siblings in the source's
order, so NeeView's position is an attribute, and the n-th repeat of a
playlist target matches the n-th entry already there. An imported folder
with a blank name fails the import, naming the folder, since every folder
needs a name; NeeView loads one as it is. A record naming a location neither
the batch nor the library holds, or a folder neither the batch nor an
earlier import brought, fails the import, which then changes nothing. An
import restores its source's records, so one the user deleted in Leafturn
comes back when its source is imported again.

An import that changes nothing records no batch. Otherwise the batch keeps
every row it inserted or updated, before and after, positions aside, in the
columns the row had then. Batches roll back newest first: a rollback refuses
while a later batch stands. A rollback deletes the inserted rows and
restores the updated ones in one transaction, comparing and restoring only
the logged columns, so a column a later version adds keeps its value. It
refuses, changing nothing, when a logged value changed after the import, or
something was added under a node, into a playlist or onto a location, book
or bookmark the import created; it skips a row the import updated that has
been deleted since, and closes the gaps the deletions leave. A source counts
as seen while a batch of it stands, so a source whose imports changed
nothing is not seen.

### Search

One query searches history, bookmark places, bookmark folders, quick access,
folder settings, playlists and playlist entries, or the kinds it names. Its
text splits into words at white space, and a record matches when every word
occurs in its title or its detail, ignoring case, with `\` and `/` matching
each other. A title is the record's own name or its place's file name; a
playlist's is its file name without the extension. A detail is the place's
path, the folders that hold a folder, or a playlist's file name. Results
rank by how well the title matches: it is the query, starts with it,
contains it, contains every word, or some word occurs only in the detail.
Equal matches rank by kind in the order above, then most recent first, by a
history book's last access or the time a bookmark place was made, then by
title ignoring case and as written, then by row, so the same query over the
same library lists the same results in the same order. A query with no words
finds nothing, and a folder whose parents loop or are missing fails the
search as corruption.

### File operations

Copying, moving, renaming, deleting and moving to the trash act only on a
target the catalog names exactly: a native path with the stamp its caller
observed there, a book a resolver confirmed with the stamp observed at its
path, a native location with the evidence a resolver recorded, or an exactly
remembered page that is a file of its own. A mapping hint, an unresolved or
virtual place, a page remembered only by name, an archive member and a
location no resolver verified are refused with a typed error, and so is a
page path that would leave its book. The object at the path must still match
that evidence in every field of its stamp, or nothing starts. Nothing
replaces a destination, so a new name differing only in case on a
case-insensitive volume counts as taken. A symbolic link is acted on itself,
never on what it points to, so it can move into the folder it points to;
one that leads out of its folder cannot be stamped and is refused.

Each operation is a `file_operation` row written before the filesystem
changes and settled after it: done, with where the object went, or failed,
with the reason. A copy is built beside its destination as
`.leafturn-copy-<id>`, a name it creates exclusively, as it does every name
in it: a name already taken fails the operation and stays as it is, and two
names one volume takes for the same name fail the copy. Each file of the
copy keeps its modification time, each file and folder its permissions, and
each is flushed to disk; a folder that cannot be, as on a filesystem that
cannot flush folders, does not fail the copy, and the row's detail says so.
The copy is then renamed into place without replacing anything.
A move across volumes copies, checks the source against its evidence again
and only then removes it. Once the object has its place, renamed or copied,
the operation is done: the folders it left and entered are then flushed to
disk, and what does not go as it should after that, a folder that cannot be
flushed or a source that cannot be removed in full, stays as it is and the
row's detail says so. A move or rename relinks the confirmed books at and
below the path in the transaction that settles the row, as NeeView renames
their history and bookmarks, and moves the native places there with them,
so quick access, folder settings and playlist entries follow. A place
Leafturn named itself at a path the move arrives at merges into a moved
place Leafturn named itself, whose own folder settings win.

Run through the reading journal, an operation is checked, journaled and
settled on the journal's thread, which first writes the reports waiting
there each time, so the memory of a book that moves follows it. Its
filesystem work runs on a thread of its own, so reports are still written on
time, and operations run one at a time in the order asked for. Work that
ends is settled even when the reports cannot be written; they stay waiting,
as after any failed write, and those for what a move or rename carried
follow it. Work that panics is reported and leaves its row pending.
Closing the journal waits for the operation in flight; those still waiting
do not start.

A failed operation removes its partial copy, and its row records one it
cannot remove. On start, recovery settles the rows a crash left pending. A
move or rename whose object already has its place, its destination there,
its source gone and no partial copy staged, is done, and what it carried is
relinked; something else may have taken a copy's destination, so a copy is
never taken as done. Any other is interrupted, and the partial copy a copy
or a move across volumes staged is removed. Recovery also removes the
partial copies failed rows record, making writable first any folder a copy
made read-only. A copy it cannot remove keeps its row as it is for the next
start; recovery goes on with the others and then reports it.

On Linux and other FreeDesktop.org systems the trash follows the Trash
specification 1.0: the home trash under `$XDG_DATA_HOME/Trash` for an object
on its volume, else the volume's `$topdir/.Trash/$uid` when `.Trash` is a
sticky directory, or `$topdir/.Trash-$uid`, each a real directory the user
owns. Nothing is copied across volumes. The `.trashinfo` record is created
exclusively before the object moves, with its path percent-encoded and its
deletion date in local time. A taken name gains `.2`, `.3` and so on
before its first dot, as GIO numbers them, and a name too long for its
record loses bytes from its front; the record keeps the full path. A
platform without a trash implementation refuses with a typed error.
Revealing a file builds the commands the app runs: the
`org.freedesktop.FileManager1` D-Bus service, with `xdg-open` on the folder
as fallback, `open -R` on macOS and `explorer.exe /select,` on Windows.

### Profile backups

A profile backup is one ZIP archive: `library.sqlite`, a snapshot taken
through SQLite's backup API, so it is consistent while the app keeps
writing, which holds the history, bookmarks, playlists and every other
library record; the settings files under `settings/`; and `manifest.json`.
The manifest names the format, `Leafturn.ProfileBackup` version 1, when the
backup was made, the platform whose native paths the library holds, `unix`
or `windows`, the schema version of the library and of each settings
component, and the name, size and SHA-256 of every other member. An export
never replaces a file. Once the archive is in place, a folder that cannot be
flushed to disk does not fail the export; the outcome names it, and a
restore does the same once every file is in place.

A restore checks the whole archive before it changes anything: the format;
that it was made on this platform, as the other's paths cannot be read; that
the manifest and the archive list the same members, none twice, each
`library.sqlite` or `settings/` followed by the plain file name of a
settings file the profile has, so no member can land outside the profile;
that no schema is newer than this build reads or unknown to it; that every
member has the size and SHA-256 the manifest gives and stays within its
limit (1 MiB for the manifest, 16 MiB for one settings file, 64 GiB for the
library, and for the settings files together at most 256 files and 64 MiB
uncompressed); and that the snapshot is a sound Leafturn library of the schema
version the manifest gives, whose tables, indexes and triggers are exactly
those the migrations to that version make. That comparison is made before
SQLite's `quick_check`, on a connection with `trusted_schema` off, so a
schema object the migrations did not create is never evaluated. The snapshot's
schema version is read from the copy after the backup API finishes it. A
snapshot in WAL mode is marked
for a rollback journal before it is opened, as the archive holds no WAL
file, so checking it leaves no `-wal` or `-shm` file. Each member is staged
beside the file it replaces. Before the swap sets a library aside, SQLite
brings it, and a library an earlier restore set aside, to its last committed
state, as opening it would: a hot journal beside it is rolled back and a WAL
checkpointed into it, so no failure or crash in the swap can leave either
apart from a journal file it needs. The swap then sets each replaced file
aside as `<name>.pre-restore`, and the library's SQLite journal files as
`library.sqlite.pre-restore-journal`, `-wal` and `-shm`, where SQLite looks
for them, and renames the staged file into place; a settings file the backup
left out is set aside too. A journal file with no library beside it is set
aside on its own, as `library.sqlite-wal.pre-restore` for example, a name no
library pairs with, so a library an earlier restore set aside stays. A
`.pre-restore` file an earlier restore left is moved to a temporary name
first and removed once every file is in place. If a swap fails, every file
is put back, those included, a library at the state SQLite brought it to. A
library and its journal files go back together or stay set aside together,
and those an earlier restore left go back together only once they have and
never onto a name something holds, so no library ends up beside another's
journal file; a file that stays keeps its `.pre-restore` or temporary name,
and the error names each such file and where it is. A library of an earlier
schema version is upgraded when it is next opened.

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
