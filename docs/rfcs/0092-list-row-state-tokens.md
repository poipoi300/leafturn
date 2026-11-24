# RFC 92 · List row state tokens

Issue #92 · Extends [RFC 47](0047-reader-theme-tokens.md) under PLAN §§8.1
and 11.

The page list painted its row states from the ink at fixed opacities. The
keyboard cursor got a 1 px outline at 90% ink, which is a stark white box in
the dark themes, and no theme could change it. Row states become public
colour tokens so that each theme, including safe mode, chooses them.

## Tokens

The tokens live in the `leafturn` object with the other reader tokens. Each
default refers to the status text, so a theme that sets none of them keeps a
readable list.

| Token | Paints | Default |
| --- | --- | --- |
| `list.current.background` | fill of the current page's row | `$osd.foreground / 0.12` |
| `list.current.indicator` | 3 px bar beside the current page's name | `$osd.foreground` |
| `list.focus.border` | 2 px outline of the row under the keyboard cursor | `$osd.foreground` |
| `list.hover.background` | fill of a row under the pointer | `$osd.foreground / 0.08` |
| `list.pressed.background` | fill of a row while the pointer presses it | `$osd.foreground / 0.14` |

The names follow Kit's `list.*` colour keys, but they are separate tokens.
Kit's own `colors` entries, such as `list.active.border`, are not inherited.
The Kit default theme's blue active border reaches only 2.5:1 on white, so
inheriting it would make the contrast lint reject that theme.

Every row reserves the focus outline's width, so moving the cursor does not
shift the text. Hover does not replace the current page's fill. A pressed row
shows the pressed fill even when it is the current page.

## Contrast lint

The resolver already requires 4.5:1 for `osd.foreground` on `osd.background`.
It now also requires WCAG 1.4.11's 3:1 for `list.current.indicator` and
`list.focus.border` on `osd.background`. Like the text check, both are
composited over the surface in every canvas mode (themed, black and white).
The defaults reuse the text colour, so any theme that passed before still
passes.

The resolver does not check text on the row fills. Every fill lowers the text
contrast a little, so a third-party theme at exactly 4.5:1 would fail with
the default fills. The built-in themes are held to more than the resolver
requires. The `page_list_row_states_resolve_from_theme_tokens` test checks
4.5:1 for text and muted page numbers on every fill. It also checks 3:1 for
both marks on every fill, and that the four row backgrounds differ.

## Page slider

Issue #44 paints the page slider from the same tokens, so one setting marks
the current page in both places. No token is added and none changes its
value.

| Token | Also paints |
| --- | --- |
| `list.current.indicator` | the slider's thumb and the part of the track already read |
| `list.focus.border` | 2 px outline of the focused slider track |
| `list.hover.background` | fill of the slider track under the pointer |
| `list.pressed.background` | fill of the slider track while the pointer drags it |

The thumb has a 2 px ring in the surface colour, so it stays distinct where
it crosses the read part of the track. The rest of the rail is the ink at the
decorative divider opacity and is not measured. The resolver's 3:1 checks on
`osd.background` cover the thumb and the focus outline as well. The
`page_slider_colours_come_from_theme_tokens_and_meet_wcag` test holds the
built-in themes to 3:1 for both on every track fill, and to 4.5:1 for the
page number.

## Filmstrip and slider preview

Issue #46 paints the filmstrip from the same tokens, so the page kept in view
and the pages on screen look as they do in the page list. No token is added
and none changes its value.

| Token | Also paints |
| --- | --- |
| `list.current.background` | fill of the cell of the page the strip keeps in view |
| `list.current.indicator` | the bar under each page the canvas shows |
| `list.focus.border` | 2 px outline of the cell under the keyboard cursor |
| `list.hover.background` | fill of a cell under the pointer |
| `list.pressed.background` | fill of a cell while the pointer presses it |

A cell without a thumbnail shows its page number in the muted ink inside a
frame at the decorative divider opacity, which is not measured. The slider's
preview sits on the OSD surface with the same muted ink for its label. The
`filmstrip_colours_come_from_theme_tokens_and_meet_wcag` test holds the
built-in themes to 3:1 for the bar and the focus outline and to 4.5:1 for the
page number, on every fill a cell can have.

## History panel

Issue #41 paints the recent-books panel from the same tokens. No token is
added and none changes its value. Selection follows the keyboard cursor, as
in a single-choice list box, so the row Enter would open takes the current
page's fill and bar.

| Token | Also paints |
| --- | --- |
| `list.current.background` | fill of the selected book's row |
| `list.current.indicator` | 3 px bar beside the selected book's name |
| `list.focus.border` | 2 px outline of the selected row while the list has the keyboard |
| `list.hover.background` | fill of a row under the pointer |
| `list.pressed.background` | fill of a row while the pointer presses it |

The saved page and the badge of a book that cannot be opened (`Missing`,
`Not linked`, `Virtual`) use the muted text, and the badge's 1 px outline uses
the same colour. The `history_rows_paint_from_list_tokens_and_meet_wcag` test
holds the built-in themes to 4.5:1 for the name, the saved page and the badge,
and to 3:1 for the badge outline, the focus outline and the bar, on every row
fill.

## Built-in values

The built-in themes use the ink at these opacities. Only the focus outline
and the fills differ from the defaults.

| Token | Light | Dark | Safe |
| --- | --- | --- | --- |
| `list.current.background` | 0.09 | 0.10 | 0.20 |
| `list.current.indicator` | 1 | 1 | 1 |
| `list.focus.border` | 0.60 | 0.50 | 0.60 |
| `list.hover.background` | 0.06 | 0.06 | 0.14 |
| `list.pressed.background` | 0.12 | 0.12 | 0.26 |

Tokens store 8-bit alpha, so 0.5 resolves to 128/255. Composited that way,
the focus outline on the surface is 4.01:1 in Light, 4.40:1 in Dark and
7.37:1 in Safe.
