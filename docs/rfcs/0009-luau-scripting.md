# RFC 9 · Luau scripting

Issues [#9](https://github.com/poipoi300/leafturn/issues/9) and
[#56](https://github.com/poipoi300/leafturn/issues/56) · Reverses PLAN D8
("Scripting stays JavaScript"). PLAN.md moved to the GitHub issues in #192,
so this RFC holds the decision and the text that replaces PLAN §4.1
(`lt-script`), the script row of §6.6, §8.6, the script import of §9 and
the Phase 3 deliverable of §13. The evidence behind the choice is the
[comparison on #9](https://github.com/poipoi300/leafturn/issues/9#issuecomment-7046844912).

## Decision

Leafturn ships no JavaScript: no JavaScript engine, no JavaScript plugin or
script API, and no `.d.ts` file as a scripting contract. Scripts are
[Luau](https://luau.org), interpreted by [`mlua`](https://github.com/mlua-rs/mlua)
0.12 with its `luau` feature. The intended workflow lets a reader edit a
five-line script, get completion for Leafturn's commands and settings, and
reload it without a build tool. The headless host lives in `lt-script`.
Existing NeeView `.nvjs` files are read for migration only.

| Rejected | Why |
| --- | --- |
| QuickJS via `rquickjs` (D8) | Ships a JavaScript engine and API, which the product no longer contains. |
| Wasm components on the format executor | The runner-up, and the better fit for compiled extensions; editing a script would need a rebuild. |
| Lua 5.4 or LuaJIT via `mlua` | 5.4 needs hooks on every coroutine and has types only in tooling; LuaJIT's compiled loops can miss hooks, and its FFI has no place in a grant. |
| Rune, Rhai, Lust, Koto, Steel | None has a verified per-script heap cap together with schema-derived editor types and six-target support. |

| Place | Was | Now |
| --- | --- | --- |
| D8 | QuickJS behind an `nv` facade compatible with `.nvjs` | Interpreted Luau behind a NeeView-shaped `nv` facade; `.nvjs` files are reported |
| §4.1 `lt-script` | QuickJS host, `nv` compatibility facade, permissions | Luau host, `nv` facade, review gate and grants, command batches, `.nvjs` report |
| §6.6 script row | `.nvjs` / Leafturn JS on a QuickJS worker, off until enabled | `.luau` on the script worker, one VM per run, off until reviewed |
| §8.6 | QuickJS worker, `nv` facade, `SampleScripts/` as the suite, `leafturn.d.ts` | This RFC |
| §9 import | Reads `Scripts/*.nvjs` | Lists unsupported script files, previews porting guidance, and leaves the files in the source. |
| §13 Phase 3 | "QuickJS `nv`" | "Luau `nv`"; the `SampleScripts/` dispositions are the report and the Luau fixtures |

## The runtime

- **One VM per run.** Every run gets a fresh `mlua::Lua`, as NeeView gives
  every run a fresh engine, created on the thread that runs it. The crate
  does not enable `send` or `luau-jit`: a VM never crosses threads, and
  every loop goes through the interpreter's interrupt.
- **Source only.** The runtime compiles the reviewed text for every run
  (`ChunkMode::Text`). Bytecode never comes from a file. A source is at most
  1 MiB, and one that does not compile cannot be loaded or reviewed.
- **Libraries.** Base, `string`, `table`, `math`, `utf8` and `bit32`. Of the
  globals, only `assert`, `error`, `getmetatable`, `ipairs`, `next`, `pairs`,
  `pcall`, `rawequal`, `rawget`, `rawlen`, `rawset`, `select`,
  `setmetatable`, `tonumber`, `tostring`, `type`, `typeof`, `unpack`,
  `xpcall`, `_G` and `_VERSION` stay. The host removes `require` (mlua's
  default reads files), `loadstring`, `getfenv`, `setfenv`, `print`,
  `collectgarbage`, `gcinfo` and `newproxy`, and never loads `os`, `io`,
  `debug`, `coroutine`, `buffer` or `vector`. The compiler treats `vector`
  and `buffer` as mutable globals, because it otherwise compiles their calls
  to builtins that run without the library. Nothing reaches files, the
  network or other processes.
- **Sandbox.** `Lua::sandbox(true)` makes the libraries, the globals and `nv`
  read-only; a script's global assignments stay in its own environment.
  `nv`, `nv.Args` and `nv.Environment` are read-only tables without a
  metatable; for the book, page lists, pages, settings and commands,
  which are host objects, `getmetatable` returns `false`.

## Limits and cancellation

| Limit | Default | Enforced by | Ends the run as |
| --- | --- | --- | --- |
| Heap | 16 MiB for the whole VM; zero leaves none | mlua's allocator cap (`Lua::set_memory_limit`) | `OutOfMemory` |
| Wall time | 100 ms, compile included | the supervised headless host enforces a monotonic deadline for the child and its I/O. The runtime interrupt also checks time at each call and loop back-edge | `TimedOut` |
| Cancellation | a `CancelToken` any thread may raise | the same interrupt, and again before the commit | `Cancelled` |
| One batch | 256 operations and 64 KiB of text | the host, as each effect is queued | `BatchLimit` |
| One dispatch | 64 runs | the host, as it starts each run that one call and the commits after it trigger | later triggers are `Skipped` |

The host sets the limits; a coordinator may pass its own `Limits`. A script
cannot catch the end of its run: the host's `pcall` and `xpcall` re-raise
it. Its `xpcall` calls the handler after a protected call rather than inside
Luau's error handling, where the handler's result would replace the error
and the handler's own failure, heap exhaustion included, would become
`"error in error handling"`; a failing handler still yields that value. Luau
reports heap exhaustion in script code as the value `"not enough memory"`,
so a protected call that fails with that exact value, even one the script
raised itself, ends the run as `OutOfMemory`.

The heap cap covers Luau's heap, not the host's, so the facade never copies
an unbounded script string. A setting or command name longer than 128 bytes
names nothing and is refused before it is copied, and an error quotes at
most 64 bytes of the value it rejects.

The interrupt runs between instructions. Compilation and individual native
calls can run without a safepoint. `Script::new`, `ScriptHost::dispatch`
and `Ready::run` provide the in-process headless API. The caller must keep
them off the UI thread. The blocking supervised headless API keeps
compilation and execution in a disposable process. The steps of a dispatch
that only check, record and queue (`ScriptHost::begin`, `Dispatch::next`,
`Dispatch::finish` and `Dispatch::raise`) do not run scripts, so a reader
may call them on its UI thread.

### Headless worker protocol

With the `lt-script/worker` feature on Unix, the coordinator supplies an
absolute path to a trusted local `lt-script-worker` executable.
`ScriptWorker::load` checks syntax in a child and returns source that can be
reviewed. Every dispatch checks the review before taking a snapshot and again
before the commit. A supervised dispatch launches one child for each runnable
callback, through `ScriptHost::dispatch_supervised` or `Ready::run_supervised`,
with private standard input and output pipes, discarded standard error, and a
cleared environment. The worker processes one request and exits.

The internal protocol sends one UTF-8 JSON document per pipe, terminated by
EOF, with a `version` of 1 and a typed `body`. Requests are capped at 8 MiB,
including source, metadata, snapshot and arguments. A syntax check carries
the stem and normalized text. A run carries that text and its SHA-256, the
approved grants, the book and typed settings snapshot (including each numeric
setting's write normalisation rule), arguments and limits.
The child checks the digest and grant subset before compiling the text. It
returns a typed failure or the ordered operations. Responses are capped at
512 KiB, with diagnostics clipped to 4 KiB of UTF-8 text.

The parent uses one deadline over startup, request transfer, execution,
response transfer and validation. It requires a complete response and
successful child exit, then rechecks the effect types, config membership,
setting normalisation rules, command arguments, grants and batch limits before
any commit. The original
trigger stays with the parent. Cancellation or deadline expiry discards the
result and kills and reaps a running child. Nonblocking pipes keep a stalled
peer from holding up deadline checks.

The worker executable and its startup remain trusted. On Linux, before reading
stdin, the single-threaded worker closes inherited descriptors above stderr,
sets both `RLIMIT_AS` limits to 256 MiB (or the inherited soft limit if lower),
disables core dumps, and requires `no_new_privs`, Landlock ABI 1 with no path
grants, and seccomp. The syscall allow-list covers I/O on held descriptors,
non-executable anonymous memory, seeding, clocks, signals and exit. It denies
opening files, creating or connecting sockets, and starting processes or
threads. Startup checks the thread count through procfs and requires
`close_range`, working Landlock and seccomp.
The supervisor reports startup refusal if the worker cannot install any
required protection. Coverage builds forward `LLVM_PROFILE_FILE` and open
one distinct profile before confinement so LLVM can flush to that descriptor.

The 256 MiB address-space limit includes the default 16 MiB VM heap, the
8 MiB wire request, its decoded form, compiler and host allocations, the
stack and loaded code. Even with the default heap and a full request frame,
232 MiB remains for those other allocations and mappings. Raising the
coordinator's VM heap limit cannot raise the process cap. The worker restores
default fatal-signal handling before installing the seccomp filter so the
runtime can terminate on a fault. An allocation failure can end the worker
without a response. The supervisor discards all effects from that run, and
the next run launches a fresh child.

The supervised API on other Unix targets uses the Luau sandbox and the
existing parent deadline and cancellation checks. A Windows supervisor and
packaged qualification are pending. The Linux desktop application runs
scripts only through a worker it finds: the absolute path in
`LEAFTURN_SCRIPT_WORKER`, or `lt-script-worker` beside the program. Release
packages do not ship that worker yet. A target's package adds it once hard
timeouts and memory recovery are qualified on that target; all six target
combinations need that qualification.

## One run

1. **Snapshot.** The coordinator builds a `Snapshot` before each callback:
   the open book (path, flags, every page and the pages on screen) and the
   settings scripts may read, each with its type and any numeric write
   normalisation rule (`NumberRule` or `IntegerRule`). The script reads only
   the snapshot, never live reader state.
2. **Overlay.** A setting write is checked against the setting's type,
   normalised by its rule (bounds clamping followed by optional round-half-to-even
   decimal rounding, matching NeeView 46.3's setters), queued in the batch and
   kept in the run's overlay; later reads in the same run see the normalised
   value. NeeView's `MediaVolumeUp` relies on this: it adds 0.05 and reads the
   value back to clamp it.
3. **Batch.** Every effect (a setting change, a command, a message, a toast)
   is appended to the run's batch in the order the script proposed it.
4. **Commit.** When the chunk ends cleanly, `Coordinator::commit` receives
   one `Batch` and applies it in order, without interleaving other
   changes. A run that is unreviewed, fails, times out, is cancelled or
   overfills its batch commits nothing.
5. **Events.** `commit` returns the script triggers that applying the batch
   raised, such as the `OnPageChanged` a page turn causes. They run after
   the callback, in order, each with the chain of triggers that led to it.
   A run whose script already ran earlier in its chain is suppressed,
   whether an event or the script's own `Script_<stem>` command started it:
   no handler re-enters itself through what it caused, directly or through
   another handler, and no chain holds a script twice. Scripts that do not
   re-enter themselves can still fan out, each batch raising many triggers,
   so one dispatch runs at most `Limits::runs` scripts and reports the
   triggers after that as `Skipped`.

`ScriptHost::dispatch` holds the coordinator for the whole chain and blocks
until it ends. A reader whose state lives on its UI thread drives the same
dispatch a step at a time instead:

- `ScriptHost::begin` starts it with the call and a `CancelToken`.
- `Dispatch::next` records each queued trigger that ends without running
  and returns the next approved run as a `Ready`. A `Ready` owns its
  script, grants, arguments and limits, so it can move to another thread.
- The reader builds the snapshot and executes the run with `Ready::run` or
  `Ready::run_supervised`.
- `Dispatch::finish` checks the token again, then the host's review.
  Nothing commits when the review was withdrawn or no longer allows the
  text and grants that ran; the run is then refused. Otherwise `finish`
  returns the batch with its `Cause`.
- The reader applies the batch and passes what it raised to
  `Dispatch::raise` with that cause, whenever it arrives. A page change,
  for instance, arrives once the page has loaded. The raised triggers keep
  the chain the cause carries, so suppression holds. `Dispatch::take_runs`
  drains recorded outcomes without ending the dispatch.

Within one dispatch, one run is in flight at a time, and `Dispatch::next`
refuses until the previous commit's `Dispatch::raise` arrives. Each snapshot
in that dispatch therefore sees every earlier commit, and batches commit in
event order. Keeping only one dispatch active across concurrent reader events
is the caller's responsibility: each reader window drives its own dispatch,
and the windows share one registry and its reviews. The checks, the budget
and the record of runs match `dispatch`, which is this loop on one thread.

A Linux reader view can attach a registry backed by a trusted script worker.
The coordinator takes snapshots and applies batches on the UI thread, and
runs approved callbacks on a background thread through that worker. It
handles the start-up hook, book open, later page changes, page boundaries
and explicit script commands. After a batch queues page turns, the next
callback waits for a frame answering the final turn or a later turn, or for
the loader to close. The desktop application installs the profile's registry
(see [The profile's scripts](#the-profiles-scripts)) and attaches it to every
reader window. Until the registry's first scan of the folder finishes,
triggers wait in the window's queue, and the book a window opened meanwhile
reaches `OnBookLoaded` when the scan ends.

Commands are deferred. `Execute` queues a command and returns nothing; the
command runs after the script, so reads in the same run do not see its
effect. NeeView runs a command at once and returns whether it ran. A
command's availability is the coordinator's to check when it applies the
batch.

## Review and grants

Every script starts unreviewed, and an unreviewed script never runs.
Importing, creating or copying a script approves nothing; startup hooks
follow the same rule and run from the first start after their review.

A review approves one exact text, identified by its SHA-256, and allows
some or all of the grants that text declares. Changing the text refuses
the script (`Changed`), or `GrantsExpanded` when the new text also asks for
more grants. A review narrowed while a run is in flight also refuses its
batch (`GrantsExpanded`). Withdrawing the review disables it.

| Grant | Allows |
| --- | --- |
| `config` | changing settings through `nv.Config` |
| `command` | queuing reader commands through `nv.Command` |
| `message` | `nv.ShowMessage` and `nv.ShowToast` |

Reading needs no grant. A call that needs a grant the review did not allow
raises an error that names it. A script declares its grants in its leading
block of `--` comments, beside the tags NeeView's `ScriptCommandSource.cs`
reads:

```luau
-- @name Volume up
-- @description Raises the video volume by 0.05, up to 1.
-- @grant config

nv.Config.Archive.Media.Volume += 0.05
if nv.Config.Archive.Media.Volume > 1.0 then
    nv.Config.Archive.Media.Volume = 1.0
end
```

Tags are case-insensitive, the first `@name` counts, and the first line that
is neither blank nor a comment ends the block. An unknown grant refuses the
file. The binding tags (`@shortcutkey`, `@mousegesture`, `@touchgesture`,
`@args`) keep their NeeView meaning for the keymap.

### The profile's scripts

A profile keeps its scripts in the `scripts` folder of its configuration
directory, beside `settings.toml`, and their reviews in
`script-reviews.json` there. NeeView's `Script.ScriptFolder` and
`Script.IsScriptFolderEnabled` have no Leafturn setting: the folder is
fixed, and the review gate is what keeps a script off.

- **The scan.** The registry reads the files named `<stem>.luau` directly in
  the folder, with that exact lowercase extension, the first 256 by name. It
  follows a link to the file it names, never waits on a pipe or a device,
  and lists a file it cannot use with the reason: not a regular file, larger
  than 1 MiB, not UTF-8 text, a name that is not UTF-8, or source the worker
  cannot load. Each file is prepared by the worker off the UI thread. The
  scan runs at start and again each time the settings window's Scripts page
  opens; one asked for while another runs starts when it ends. It changes the host in place, so a dispatch in flight finishes
  against it and a script that changed or left is refused at its commit.
- **The review file.** Version 1 is a JSON object with a `reviews` list. Each
  record holds a `stem`, the `sha256` of the approved text in 64 lowercase
  hex digits, and the allowed `grants`. A record approves only the exact text
  it names. Unknown fields, malformed digests, unknown or repeated grants and
  repeated stems in a record void every record for that stem. A file that
  is not JSON, has fields beside `version` and `reviews`, is another
  version, is not a regular file or is larger than 1 MiB cannot be read: it
  approves nothing, the Scripts page says why, and edits are not saved over
  it, so a newer Leafturn's file is never lost. Each edit takes a lock on
  `script-reviews.json.lock`, reads the file again, applies the edit, and
  replaces the file with a synced copy, so two Leafturn processes on one
  profile apply their edits in turn. An edit that could not be saved is
  tried again before the next one. After each scan, the host's approvals are
  exactly the records that match the text now in the folder, with this
  session's approvals and withdrawals laid over what the scan read: a scan
  that read the file before an edit was saved, or a save that failed, does
  not undo a decision. Records for files that are gone are deleted, so a
  file that comes back needs a new review. Importing a NeeView profile never
  writes this file.
- **The Scripts page.** The settings window lists the files with their
  state: not approved, approved, changed since approval, changed and asking
  for more, or unusable and why. For the selected file it shows what runs it,
  what approving allows, the SHA-256 of its text, and the text itself, line by
  line as Luau reads it. A bare `\r` ends a line, as it ends a Luau comment.
  Control, bidirectional and invisible characters show as `<U+XXXX>`, in
  the text and in file names, and long lines wrap at the view's width
  instead of being cut. "Approve this
  text" allows every grant the file declares, for the SHA-256 the page drew.
  If the file changed since then, nothing is approved and the folder is read
  again. "Withdraw approval" removes the review.

## The `nv` facade

Scripts are files named by their command: `Volume.luau` is `Script_Volume`.
A file named after an event handles it: `OnStartup`, `OnBookLoaded`,
`OnPageChanged`, `OnPageEnd` or `OnWindowStateChanged`. `Startup.luau` is
an ordinary command. The facade keeps NeeView 46.3's names where the
concept is unchanged, so a port changes syntax rather than vocabulary.

| Member | Reads or does |
| --- | --- |
| `nv.Book.Path` | the book's path, or `nil` without a book |
| `nv.Book.IsMedia`, `IsNew`, `IsBookmarked` | the book's flags; `false` without a book |
| `nv.Book.Pages`, `nv.Book.ViewPages` | every page, and the pages on screen in display order: positions from 1, `#` for the count, and `for position, page in nv.Book.Pages do` |
| a page's `Index`, `Path`, `RawPath`, `Size`, `IsBook` | as upstream; `Index` counts from 0 like NeeView's |
| a view page's `Width`, `Height` | the content's size in pixels before scaling |
| `nv.Book.Page(i)`, `nv.Book.ViewPage(i)` | raise NeeView 46.3's error for these members, retired in 38: "Page() is obsolete. Use Pages[] instead." |
| `nv.Config.<section>.<name>` | a setting, with NeeView's dotted path; writes need `config` and the setting's type |
| `nv.Command.<NeeView name>`, `nv.Command["<Leafturn ID>"]` | one command, through the `lt-command` resolver |
| `command:Execute(parameter?)` | queues the command; needs `command` |
| `nv.ShowMessage(text)`, `nv.ShowToast(text)` | queue a message or a toast; need `message` |
| `nv.Args` | the trigger's arguments, from position 1 |
| `nv.Environment.NeeViewCompat` | `"46.3"`, the NeeView surface `nv` follows |

Page lists are made as they are read, so a large book costs nothing until a
script walks it; `ipairs` does not take them. A setting is a boolean, a
finite number, a whole number, UTF-8 text or one member of an enumeration,
spelled as NeeView writes it; any other value raises an error naming what
the setting takes. Valid numeric writes are normalised by the setting's
snapshot rule (clamped to any bounds and rounded half-to-even to its declared
decimal places) before updating the overlay and queuing `SetConfig`. `Execute`
accepts the parameter declared for that
command. Scalar parameters include booleans, whole page numbers from 1,
reading orders, `"Toggle"`, `"On"` and `"Off"`, and backgrounds. When a
name has no Leafturn action, the error explains why.

### Structured command parameters

With `Execute()` or `Execute(nil)`, the command uses the alias preset if
present, then the command default if present. A required parameter without
a preset raises an error when omitted. An explicit table supplies the
entire parameter, including when the alias has a preset. For example,
`nv.Command.ViewScrollRight:Execute()` uses that alias's rightward pan
preset. `nv.Command["view.pan"]:Execute({ direction = "Left", fraction = 0.5,
allow_cross_scroll = false })` supplies a leftward pan.

All listed fields are required. Keys and enum strings are case-sensitive.
The host reads stored table entries directly. A missing or unknown field,
wrong value type or out-of-range number raises an error before queuing the
command. Numeric fields accept finite numbers within the stated bounds,
with both endpoints included.

| Parameter and commands | Table fields |
| --- | --- |
| ScrollPage · `page.scroll.previous`, `page.scroll.next` | `reversible` and `pages_as_one` booleans, `pattern` one of `"NType"`, `"ZType"`, `"Diagonal"`, `"Vertical"`, `"Horizontal"`, `fraction` from 0.1 to 1 of the viewport, `end_margin` nonnegative in logical pixels, `stop_seconds` a nonnegative duration representable by the host, and `stop_at` either `"Line"` or `"Page"`. |
| StretchCycle · `view.stretch.toggle` | `wrap` controls whether the cycle wraps. `actual_size`, `fit`, `fill`, `match_area`, `fit_height` and `fit_width` enable the corresponding modes in that order. All fields are booleans. |
| Pan · `view.pan` | `direction` one of `"Up"`, `"Down"`, `"Left"`, `"Right"`, `fraction` from 0 to 1 of the viewport, and `allow_cross_scroll` boolean. |
| Zoom · `view.zoom.in`, `view.zoom.out` | `fraction` from 0 to 1 and `snap_to_default` boolean. Zoom in multiplies the scale by `1 + fraction` and zoom out divides by that factor. |
| Rotate · `view.rotate.left`, `view.rotate.right` | `degrees` a whole number from 0 to 180 in the direction named by the command, and `stretch` boolean to refit after rotation. |
| Focus · `window.focus.reader` | `close_panels` and `toggle` booleans. They control whether focusing the page closes open panels and whether focus can toggle back. |

The same table shapes work with the corresponding NeeView command aliases.
Effect profile and strip orientation still use their defaults or alias
presets where available.

## Typings

Load [`leafturn.d.luau`](../../sdk/luau/leafturn.d.luau) into luau-lsp as a
global definitions file. Use luau-lsp 1.70.1 with its new type solver, and
add `--!strict` to a script for strict checking. From a Leafturn checkout:

```sh
luau-lsp lsp --flag:LuauSolverV2=true --definitions:@leafturn=sdk/luau/leafturn.d.luau
cargo run --locked -p xtask -- luau-definitions
cargo run --locked -p xtask -- luau-definitions --check
```

The last two commands regenerate the checked-in file and check it for drift,
respectively. The generator uses the `lt-command` roster, the script host's
resolver and parameter bindings, and the NeeView schema in `lt-settings`.

- Command completion offers Leafturn IDs and runnable NeeView spellings,
  including supported retired aliases. The declarations give `view.pan` a
  required `LeafturnPan` table and its NeeView aliases an optional one.
  Scripts can use the exported record types to annotate parameter tables.
  `SetPageOrientationVertical:Execute()` uses its preset. Its canonical ID
  `view.strip.orientation.set` requires an argument the host cannot decode
  and is omitted, along with disposed commands such as `ToggleMediaPlay`,
  cloned commands and `Script_<stem>` commands.
- `nv.Config` describes only the paths exercised by typed snapshots in the
  headless facade and port tests. For example, `ImageCustomSize.Size` is
  comma-separated text in those snapshots and an opaque `Size` in the
  importer schema. `View.BaseScale`, which NeeView 40 retired, has no
  declaration; ports write `BookSetting.BaseScale`. Access raises an error if the
  coordinator leaves a path out. The reader supplies base scale, its toggle,
  the canvas mode, the book's page-end action and the slideshow interval.
  A standalone reader uses its title as the book path and its listing labels
  as page paths. The current listing has no byte sizes or archive-type flags.
- `Book.Page` and `Book.ViewPage` always raise their obsolete-member errors
  and have no editor declarations. Use the indexed page lists and check
  for `nil` on out-of-range reads.

The host checks grants, command availability is checked at commit, and
the editor cannot enforce every runtime condition. These include numeric
bounds and whole numbers, extra keys in structurally compatible parameter
tables, UTF-8 input, and read-only numeric page indices and dotted command
keys, which luau-lsp 1.70.1 lets scripts assign. The
definition file adds `nv` to the editor's standard Luau environment. The
runtime applies the library and global restrictions listed above.

## Importing `.nvjs`

The NeeView profile importer reads `Scripts/*.nvjs` from a directory or
backup ZIP and parses headers for staged legacy binding metadata. Its dry
run lists the script files as unsupported and shows line-level porting guidance
in the CLI text and JSON reports and the wizard's Review step. Applying the
import leaves the scripts in the source directory or backup, unchanged.

The importer shares its decoded text with `lt_script::nvjs_report::Report`
and replaces each retired setting with the successor its schema names.
`lt-settings` uses `lt-script` with its default `runtime` feature disabled.
The analysis takes the profile path and decoded source text. Each listed
script includes the following details.

- the trigger: the event the file name reserves, or its `Script_<stem>`
  command. `Startup.nvjs` is NeeView's example for its `--script` option,
  a command; only `OnStartup.nvjs` handles the start-up event;
- every line that uses `nv`, `System` or an engine global (`log`, `sleep`,
  `system`, `include`), with the member as written, its `nv` replacement,
  the grant the replacement needs, and what changes or why there is no
  replacement yet;
- the grants a port declares, whether every line has a replacement, and the
  porting guide for its trigger.

The import report normalizes member names and represents computed indices
with an ellipsis. Comments, argument values and script bodies stay in the
source. The report escapes display controls and clips long labels.

To bound analysis, the importer lists the first 32 recognized scripts in
profile path order and analyzes those whose decoded text fits in 1 MiB.
The report keeps up to 128 findings per script. It derives grants and
replacement coverage from all findings of each analyzed file. The wizard
shows up to 24 scripts and 24 findings per script. Each preview reports
omitted scripts and findings, and identifies listed files that exceeded the
analysis limit.

A tokenizer finds the members, so text in strings, comments and template
literals is not read as a use. Where JavaScript's grammar needs a parser it
guesses: a `/` after `)` or `}` reads as division, so a regular expression
there can show up as a use, and a `++` ending one line makes a member that
starts the next a write. The report guides a person porting the script;
it is not a proof. Nothing is evaluated.

| NeeView 46.3 | Luau port |
| --- | --- |
| `nv.Command.NextPage.Execute()` | `nv.Command.NextPage:Execute()`, queued; it returns nothing |
| `nv.Book.ViewPages[0]`, `nv.Args[0]` | `nv.Book.ViewPages[1]`, `nv.Args[1]`: lists start at 1 |
| `nv.Args.length` | `#nv.Args` |
| `nv.Book.Page(i)`, `nv.Book.PageSize` | `nv.Book.Pages[i + 1]`, `#nv.Book.Pages` |
| `nv.Config.View.BaseScale` and other retired settings | `nv.Config.BookSetting.BaseScale`, the setting NeeView 46.3 names instead; none when it names no single setting |
| `!=`, `!`, `&&`, `\|\|`, `+` on strings, `var` | `~=`, `not`, `and`, `or`, `..`, `local` |
| `path.match(/\(A\)/)` | `string.find(path, "%(A%)")` |
| `nv.Command.X.Patch({...}).Execute()` | `nv.Command.X:Execute(parameter)` with a scalar or a complete parameter table as documented above |
| `nv.Command.X.Parameter.Y = ...`, `.ShortCutKey = ...` | none yet: parameters and bindings live in `keymap.toml` |
| `System.IO.File.Exists(path)` | none yet: a scoped file-exists check needs its own grant |
| `nv.ShowDialog`, `nv.ShowInputDialog` | none: a callback cannot wait for the user; `nv.ShowMessage` can say it |
| `nv.MoveFile`, `nv.CopyFile`, `nv.DeleteFile`, `system(...)` | none: files and processes need grants this runtime does not offer |
| `log`, `sleep`, `include` | none: no console yet, a callback cannot wait, and a reviewed script is one file |
| `nv.Bookshelf`, `nv.PageList`, other panels | arrive with their panels |

| Trigger | Porting guide |
| --- | --- |
| `OnStartup` | runs once after Leafturn starts, in one reader window, if it was approved before that start: approving it during a session takes effect at the next start. It is not ordered with the first `OnBookLoaded`, since NeeView also starts the hook while the first book is still loading. It takes no arguments |
| `OnBookLoaded` | runs after a book opens; `nv.Book` is the new book; commands it queues run after it ends |
| `OnPageChanged` | runs after the pages on screen change; read `nv.Book.ViewPages`; a page change its commands cause does not run it again |
| `OnPageEnd` | runs when a turn goes past either end of the book; the direction is `nv.Args[1]` |
| `OnWindowStateChanged` | runs after the window's state changes. The reader does not raise it yet. A handler can change the window's state through commands, and the change arrives after the commit, so the event first needs to be tied to the commit that caused it, as page turns are |
| a command | runs from a binding as `Script_<name>`; port it to `<name>.luau` beside the original |

## Conformance

Each Luau fixture in `crates/lt-script/tests/fixtures/luau/` is named after
the NeeView 46.3 `SampleScripts/` file it ports. Tests run it through a
recording coordinator and compare its ordered operations, read-after-write
values and declared grants with what the upstream script does. A fixture
that queues a command without a Leafturn action checks that the whole batch
is discarded, and the page-change fixture from #56 checks event suppression.
A port writes the replacement NeeView names for a retired member: `Startup`
sets `ImageCustomSize.AspectRatio`, which the setter of the retired
`IsUniformed` wrote, because NeeView 46.3 raises for `IsUniformed` at its
default script error level, and the base-scale ports write
`BookSetting.BaseScale` for `View.BaseScale`. A callback cannot wait for a
dialog, so `HelloWorld` and `DumpArgs` show a message instead, and
`DumpArgs` drops the console log Leafturn does not have.

The [sample dispositions on #9](https://github.com/poipoi300/leafturn/issues/9#issuecomment-7046844912)
group the 22 samples by porting effort. Some samples need a capability the
facade does not offer yet, and the report fixtures in
`crates/lt-script/tests/fixtures/nvjs/` pin the guidance the importer gives
for each pattern they use:

- a scoped file-existence check, for the `File.Exists` guard the
  `OnPageChanged` fixture omits;
- bookshelf navigation, for `GoHome`;
- book settings and edits to command parameters and bindings, for
  `OnBookLoaded`;
- a chosen destination and a file move, for `MoveBookFile`;
- an approved external-program action, for `OpenMsPaint` and `OpenNeeView`.
  `OpenNeeView` also saves the settings first, then starts another instance
  with the archive's path rather than the page's (`ArchivePolicy`
  `SendArchivePath`), once for a two-page spread (`MultiPagePolicy` `Once`).

Snapshot numeric settings carry the normalisation rules NeeView 46.3's setters
apply on write (`NumberRule` for bounds and round-half-to-even decimal places,
`IntegerRule` for integer bounds). The overlay and committed `SetConfig`
operations apply these rules before updating read-after-write state, and the
supervised worker's parent rechecks that returned `SetConfig` values satisfy
them. The test snapshot fixtures carry NeeView 46.3's setter rules for
`Archive.Media.Volume` and `BookSetting.BaseScale` (five decimal places),
`SlideShow.SlideShowInterval` (lower bound 0.1 s, five decimal places) and
`System.SearchHistorySize` (lower bound 0), so `MediaVolumeUp` from 0.55 reads
back and commits 0.6 and `SlideshowSpeedUp` at 1 second commits 0.1 and shows
`"Slideshow Interval = 0.1 sec."`. The reader rounds base scale and slideshow
interval writes to five decimal places. Slideshow writes clamp to Leafturn's
0.5–3600 second playback range, so the overlay and the live timer agree.

## Ledger

The [ledger](../../ledger/README.md) tracks native scripting parity in its
event, command and API rows. It records legacy script files as a superseded
input format with migration evidence.

- `file.Scripts/*.nvjs` is P3. The profile import fixture covers the
  unsupported-file entry, porting guidance and source preservation for
  directory and backup inputs. The standalone report fixtures cover the page-change handler's
  file-check gap and the distinction between `Script_Startup` and
  `OnStartup`. The row records the tested migration behavior and leaves
  `input_accepted` false because profile import declines script installation.
- `cmd.Script_OnPageChanged`:
  `test:lt-script::approved_page_change_script_commits_one_serialized_command_batch`,
  `test:lt-script::disabled_or_cancelled_script_cannot_publish_commands`.
- `api.Book.Page` and `api.Book.ViewPage`: raise the 46.3 obsolete error;
  `nv.Book.Pages` and `nv.Book.ViewPages` read the pages. Test:
  `test:lt-script::approved_page_change_script_commits_one_serialized_command_batch`.
