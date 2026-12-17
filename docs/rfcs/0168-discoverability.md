# RFC 168 · Binding inspector, which-key and quick-open

Issue [#168](https://github.com/poipoi300/leafturn/issues/168) · Extends
[RFC 0001 · Stable command IDs](0001-command-ids.md) and
[RFC 95 · The keymap file](0095-keymap-file.md) under PLAN §8.4.

A reader with hundreds of bindings must say what a key does, offer what can
follow a prefix, and find a book or a page by typing. This RFC records the
input grammar, the key sequences, and the three overlays that do it. It adds
two command IDs, `app.quick-open` and `app.binding-inspector`, which RFC 0001
lists, and changes no theme token, no WIT and no config schema.

## Inputs

One spelling names anything a binding can listen for. The inspector's field
parses it and the overlays print it.

| Input | Spelling | Examples |
| --- | --- | --- |
| Key chord, click, double click, wheel | RFC 0001's trigger grammar | `Ctrl+Right`, `RightButton+WheelUp` |
| Key sequence | Chords separated by spaces; spaces around `+` join one chord | `Ctrl+K I`, `Ctrl + K  I` |
| Mouse gesture | `Gesture:` and NeeView's stroke letters `U D L R C` | `Gesture:UD`, `Gesture:RLC` |
| Tap zone | NeeView's `TouchArea` names | `TouchL1`, `TouchCenter` |

Parsing is case-insensitive. `Gesture:U` is the stroke and `U` the key.
A gesture shows as arrows (`↑↓`, with `Click` for a click inside it). A
gesture holds up to 16 strokes. NeeView's tap zones are `TouchL1`, `TouchL2`,
`TouchR1`, `TouchR2` and `TouchCenter`. The centre third of the width over the
upper three quarters is `TouchCenter` and takes precedence; the rest is split
into quarters at one half.

NeeView's presets bind 12 gestures and four tap zones. Type B and Type C leave
gestures as Type A has them, and a left-to-right preset swaps each pair of
page commands. Touch never swaps. Leafturn lists these bindings for the
inspector. Recognising a gesture or a tap from pointer and touch input is
[#167](https://github.com/poipoi300/leafturn/issues/167)'s;
`InputRouter::gesture` and `InputRouter::tap` are what a recogniser calls, and
`GestureBuilder` is NeeView's `MouseSequenceBuilder` for it to use.

## Key sequences

A key sequence is two to four chords pressed one after another. Sequences are
Leafturn's own, fixed defaults. They are not in `keymap.toml`, and the
Shortcuts page does not edit them; both stay as RFC 95 describes. Editing
sequences is a follow-up.

| Sequence | Command |
| --- | --- |
| `Ctrl+K I` | `app.binding-inspector` |
| `Ctrl+K O` | `app.quick-open` |
| `Ctrl+K P` | `app.palette` |
| `Ctrl+K S` | `app.settings` |

`Ctrl+G` also opens quick-open.

**Waiting.** A chord that starts a sequence and is bound to nothing else makes
the router wait. The next chord completes the sequence and runs its command,
continues a longer one and waits again, or continues nothing, and the sequence
ends without running anything, the chord included. Escape ends a sequence;
Escape cannot be part of one after its first chord. A wait ends after five
seconds, when the window loses focus, when a mouse button, a wheel turn or a
change of keymap arrives, or when a text field has the keyboard. Waiting
starts only on a fresh press, never on a key held down.

**Shadowing.** A trigger the user binds to a sequence's first chord takes the
chord, so the sequences under it never start. The palette stops listing them
and the inspector lists each as shadowed. The defaults are checked when the
keymap is built: no duplicate, no sequence that is the start of another, and
no first chord that a default trigger already holds. Only a roster mistake can
make that fail.

**Text and IME.** A sequence never starts while a text field or an input
method composition has the keyboard, so the keys an engine reads reach
nothing but the engine and `Ctrl+K` types or edits as the field decides.

## Which-key

After the first chord of a sequence, the overlay lists each chord that can
follow, in display order (unmodified keys first, then by modifier and key),
with the command's title, or how many commands go on from a chord that more
sequences continue. It sits at the bottom of the window above the docked
chrome, never takes focus, and speaks as a status. Keycaps are outlined in the
OSD ink at the hover-border opacity; text uses the OSD colours, so it meets
WCAG 1.4.3 and 1.4.11 in every built-in theme, which a test holds. It goes
when the sequence ends, whatever ends it.

## Binding inspector

`app.binding-inspector` opens a panel with a pad, a field, a context switch and
the tap zones as buttons. The pad has the keyboard first. Nothing the pad
takes runs, whatever is bound to it, global shortcuts included, except
Escape, which closes the panel and gives the keyboard back, and Tab, which
moves to the field. Tab is therefore inspected by typing its name.

| On the pad | Explained as |
| --- | --- |
| A chord, or chords of a sequence | A key, then a sequence while it waits |
| A press, release or double click | The mouse trigger, with the buttons held |
| The wheel | A wheel trigger, with the buttons and keys held |
| Right button drag | A gesture, ended by the release; a left click in it is `C` |
| A zone button | A tap zone |

**Answer.** `InputRouter::explain` decides by the router's own rules and
changes nothing:

- the command that runs, with its title and ID, and the one it replaces when
  the reading order reverses it;
- each scope of the context, innermost first: the input method, the text
  field, the reader keymap, each deciding, shadowed or passing;
- the bindings of the input that do not run, and what each loses to: another
  slot's binding (a user's change over a default), a scope before it, or a
  first chord that runs a command alone;
- the chords that can follow, while a sequence waits;
- who made the binding that runs: NeeView's preset, named (`Type A, right to
  left`), Leafturn's own default, or the user's change with the path of
  `keymap.toml` and the line that lists it.

The switch explains the same input in the page, in a text field, or while an
input method composes.

**Lines.** The line comes from `keymap.toml` as it is on disk when it holds
exactly the user's current changes. Otherwise it is the line in the text those
changes are saved as, which is what the file will hold. The file is read off
the UI thread when the panel opens.

**IME.** The field is a text field. An input method composing in it owns every
key; Escape cancels the preedit before it closes the panel; losing focus
drops the preedit; only what the engine commits is parsed. The pad takes keys
only while it has focus.

## Quick-open

`app.quick-open` opens a switcher over four sources, in this order: recent
books (newest first), bookmarks, playlists, and the pages of the open book.

The application installs `QuickOpenHost` when it opens the profile library.
The host flushes the history journal and takes a background snapshot on a
read-only connection to that library. It lists bookmark placements in tree
order and entries in playlist order. The playlist name is part of an entry's
detail, so a query can find entries by playlist as well as by name. Each
placement and entry keeps its catalog key, including repeated entries for
the same page. Current pages come from the page listing, and are named
`Page N` when the book has none. They remain searchable during the snapshot.

Selecting a book prepares it and checks its opening preview using the
reader's normal opening rules. A playlist page mark opens the confirmed book
at the occurrence its locator identifies in the current page order. Targets without a confirmed
place remain in the results with a refusal. The prepared book replaces the
reader only while the originating selection is current. Escape discards an
unfinished selection.

**Ranking.** An entry matches when the query's letters occur in its name in
order, ignoring case, spaces and punctuation, or when each word does. An exact
name beats a prefix, which beats a run starting a word, which beats a run
inside a word, which beats letters spread through it; word starts and
neighbouring letters count for more, and a shorter name beats a longer one. The
detail line (path, playlist, page number) matches for half. A bare number names
that page exactly. Ties keep the source order, so a ranking depends on nothing
but the query.

**Matching limit.** Letters are compared as stored, lower-cased. A name stored
in decomposed form (`か` and a combining mark, as macOS file names are) does
not match the precomposed letter typed for it. Normalising names and queries
needs a Unicode normalisation crate, which `lt-ui` does not yet depend on, and
is left to a follow-up.

**Filters.** A first word ending in a colon, not followed by `/` or `\`,
filters by category: `h:` recent
books, `b:` bookmarks, `l:` playlists, `p:` pages, or the start of a name that
only one category has (`hist:`, `pl:`). Chips above the list set and clear the
filter and keep the words typed.

**Rows.** Each row has a category badge, the label with the matched letters
bold and underlined (so a match shows without colour), and the detail line. A
book that cannot be opened says why, stays listed, and refuses on Enter with
the reason.

**Keys.** The field takes the text. Up, Down, PageUp, PageDown, Home and End
move the cursor and stop at the ends. Enter opens: a page is jumped to at once
and quick-open closes; a book or item is opened by the application, and
quick-open closes when it succeeds and says why when it does not. Escape,
a press outside the panel, and the shortcut that opened it close it and give
the keyboard back. Tab stays inside. As in the palette, an input method
composing in the field owns every key and Escape cancels the preedit first.

**Latency.** A query over a library of several thousand entries answers in
under 30 ms. Tests run it over 11,000 entries in the pure search and over 8,000
through the reader, assert the budget, and run alone in nextest's
`wall-clock-budget` group.

## Overlays together

The palette, quick-open and the binding inspector are one at a time: opening
one closes the others and each gives the keyboard back to what had it when it
opened. All three are text fields to the router, so no viewer binding runs
beneath them.
