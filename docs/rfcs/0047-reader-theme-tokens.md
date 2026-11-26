# RFC 47 · Reader theme tokens

Proposed for Phase 1 under PLAN §§8.1 and 11. The reader needs a complete,
readable palette for its next frame even while an editor is saving a theme.

## File contract

Read a GPUI Kit 0.10.0 theme set as JSON or JSON5. The root `themes` array
holds variants in file order. Each variant can add a `leafturn` object whose
direct properties are dotted token names. Extension names live outside Kit's
`colors` map so a Kit client can still open the file. Preserve the complete
parsed document, including unknown keys and reference strings, for an editor
to serialize to JSON. Reject non-finite numbers, which JSON cannot represent.
Comments and whitespace are outside the data contract.

| Token | Unit | Default |
| --- | --- | --- |
| `viewer.background` | sRGB colour | Kit `colors.background` |
| `osd.background` | sRGB colour | `$viewer.background` |
| `osd.foreground` | sRGB colour | Kit `colors.foreground` |
| `viewer.gutter` | logical pixels | 8 |
| `motion.transition` | integer milliseconds | 120 |
| `motion.reduced` | integer milliseconds | 0, the only accepted value |

[RFC 92](0092-list-row-state-tokens.md) adds the `list.*` row state tokens.
[RFC 170](0170-canvases-look-packs-and-token-inspector.md) adds a variant's
`palette` of primitive colours, which tokens name as `$palette.<name>`, Kit's
`font.family`, and NeeView theme import.

An omitted Kit field inherits its mode's built-in background or foreground.
An absent mode means light, as in Kit. A reader explicitly set to NeeView
`BackgroundType.Black` or `White` always paints opaque black or white.

Colours accept Kit hex and scaled palette names (including percentage opacity),
CSS hsl() and oklch(). For Kit gradients the reader uses the first colour stop,
the solid colour exposed by Kit. A string beginning with `$` names another
MVP token of the same type. A colour reference can append ` / 0.5` to multiply
its alpha by a unit fraction. Resolve dependencies before their users, including
forward references. Composite the viewer colour onto its mode base before
resolving aliases, so the default OSD inherits the opaque canvas. Reject a missing target, type mismatch or cycle and include
the key names in the diagnostic. Unknown properties are opaque extension data.
New public tokens and expression operators go through §11.

## Publication and validation

Resolve all variants away from paint. A caller publishes a prepared variant
by replacing the previous snapshot only on success. Paint indexes immutable
colour, length and duration arrays by typed IDs. Filenames, watcher events and
OS preference notifications belong to the host.

The OSD text must reach WCAG 2 contrast 4.5:1. Composite translucent surfaces
and text in sRGB before measuring relative luminance. Check the themed canvas,
both forced canvas modes, and both squares of each checkerboard. Gutter must be finite and nonnegative. Durations
fit unsigned 32-bit milliseconds. The OS reduced-motion preference selects
the zero-duration token. Validation rejects the whole candidate set if any
variant fails.

The published JSON Schema describes the file shape and known tokens. Generate
its token properties from the same IDs used for resolution. Cross-token
constraints and composited contrast are checked by the resolver. The performance
fixture is the pinned Kit default theme set with both variants, measured against
the 5 ms resolution budget in a release build.


Generate the [reader schema](../../crates/lt-theme/data/reader-theme.schema.json)
with `cargo run --locked -p lt-theme --example theme_schema`. Run the budget
check with `cargo test --release --locked -p lt-theme -- --ignored --nocapture`.
