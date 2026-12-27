# RFC 163 · Animated stills and vector stills

Issue [#163](https://github.com/poipoi300/leafturn/issues/163) · Amends the
format contract `lt:format@1.0.0` (`wit/lt-format@1/format.wit`) and its Rust
mirror `lt-format-api` under PLAN §§5.4 and 6.5, and adds the
`Image.Standard` table to the config schema of
[RFC 0001 · Native reader settings](0001-native-reader-settings.md).

GIF, APNG and WebP files can hold animations, and NeeView plays them. SVG is
a vector format that NeeView renders. Phase 1 showed the first frame of an
animation and could not open SVG at all. This RFC adds both: providers that
describe and composite animated frames, a host clock that plays them, and a
bundled SVG renderer whose resource use is bounded before it runs.

## Contract changes

`lt:format@1.0.0` is amended in place: no provider outside this repository
implements it yet. The worker wire format changes with it, so
`PROTOCOL_VERSION` goes from 4 to 5 and a worker built against version 4 is
refused at the handshake. Revisions 3 and 4 added the document calls and the
scene grants while this RFC was in review.

- `frame-timing` gains `blend`, which is `source` (replace the canvas under
  the frame) or `over` (composite with the frame's alpha). `disposal` keeps
  `none`, `background` and `previous`. Both describe the source: `decode`
  always returns the whole canvas after the frame drew, so the host never
  composites. `delay-ms` is the delay the container declares.
- `description` gains `plays`, a `play-count` that is `forever` or
  `times(n)` with `n` at least 1. A still is `times(1)`. A GIF loop count of
  `n` plays `n + 1` times, and 0 is `forever`. APNG `num_plays` and the WebP
  loop count are already totals, with 0 for `forever`.
- `description` gains `vector`. For a vector description, `scaled(edge)`
  renders the whole image with its longest edge at exactly `edge`, above the
  native size too, and the native size is the intrinsic display size. For
  any other description, `scaled(edge)` keeps its meaning of at most `edge`.

## Animated stills

`lt_image::AnimatedProvider` decodes animated GIF, APNG and animated WebP. It
probes at score 110, above the still providers that claim the same
signatures. `describe` reports every frame's declared delay, disposal and
blend, and the play count. `decode(index)` returns the canvas after frame
`index` drew, as straight-alpha RGBA. One compositor applies all three
containers' disposal and blend rules. A session keeps its canvas and decoder,
so playing forward costs one frame per call, and asking for an earlier frame
starts again from frame 0. A source with fewer than two frames, more than
65,536 frames, a canvas over 24 MiB, or a session that would hold more than
the host's 128 MiB working set answers `unsupported`, and the still
providers show its first frame.

A session holds the canvas, the area saved for restore-to-previous, the
largest decoded frame, the codec's own memory and its frame tables. The
tables count three entries a frame for the scan's growing list (and for
WebP's list of bitstreams), the copy APNG makes, and a timing each in the
description and the copy `describe` returns: at the 65,536-frame cap, 1 by
1 sessions with unpriced tables had held 2.6 MB (GIF), 3.5 MB (APNG) and
9.0 MB (WebP) against about 1 MB declared. An APNG keeps only the
controls its `acTL` declares: a 1 by 1 file declaring 2 of 65,536 had
held 2.8 MB against 1.05 MB. A second `acTL` before the image data could
lower that count after the controls the first allowed were kept, so such a
file is not a valid APNG and opens as a still. The png decoder ignores an
`acTL` that declares no frames, or more than 2^31 − 1 frames or plays, or
that is not 8 bytes long, and reads the file as a still, so the scan
ignores it too: one declaring 2^32 − 1 frames had opened as an animation
whose second frame failed, and one of the wrong length had not opened at
all. Nor is one with two frame controls in a row: the decoder keeps only
the second, so the scan's frames no longer matched its own, and an `eXIf`
before the second frame's data went unpriced, 193.1 MiB held against 1.0
MiB declared. A frame control without data is no frame either: decoding
it, the decoder read on to `IEND` through any `eXIf` on the way, 193.1 MiB
again, so the scan drops it. The scan stops at the frame past the cap and
answers `unsupported`, rather than reading the stop as a cut stream. A GIF
cut short keeps the frames whose data reached its terminator, which a walk
of its blocks counts: the gif crate's error does not say whether the frame
it was skipping had ended, and dropping the last frame listed had cost a
GIF without its trailer a whole frame, and one cut inside the next image's
header two. Like the gif crate, the walk reads the byte after an image's
code size as a sub-block length even when it is zero, so an image without
data ends the count. A frame dropped this way leaves the price too: a cut
frame declaring 16,000 by 16,000 had refused the whole frames before it. A
read that fails, or finds the bytes pinned below changed, fails the open
instead of cutting the stream there. A GIF frame may be larger than its
screen, so its largest frame counts, with the plane of palette indices it
decodes through; the frame decodes straight into the session's buffer. The
gif crate grows that plane, a byte a pixel or a row for an interlaced
frame, by doubling, holding the old one beside the new while it copies, so
the scan follows its growth frame by frame and prices its peak.
Frames that each needed a little more than the last had held 132.1 MiB
against 109.0 MiB declared; such a file now opens as a still. Each decode
follows the plane's growth again and refuses a frame that would outgrow
its price before the plane grows, such as one no longer interlaced since
the file opened. The gif crate gathers XMP and ICC extensions from the
bytes ahead of the first image, so the scan hashes those bytes, a 64 KiB
block at a time under a key of the process's, walks them again through the
hashes, and every decoder reads them through the hashes: a block that
changed since open fails before the decoder reads a byte of it, and so
does every read after it. The scan pins as many bytes as the walk read,
whether or not the source knows its length; a source of no known length
had been pinned at none. 40 MiB
each of XMP and ICC added after open had held 159.7 MiB against 1.0 MiB
declared. The png crate expands each APNG frame into a buffer the size of the
whole image, sized from the first `IHDR`, so a second `IHDR` is `corrupt`
and the decoder's header must give the priced canvas before it allocates
any rows. Every container's frame buffer, and the area a
restore-to-previous frame saves, is allocated at its exact size, the old
block freed first, rather than grown a row at a time: doubling had made a
2,048 by 2,049 APNG hold 117.8 MB against 68.2 MB declared, 150.3 MB with
a 15 MiB `eXIf`, and a GIF 88.2 MB against 55.6 MB. A WebP
frame decodes from a staged copy, in one buffer the size of the largest
staged frame that every frame reuses and that never grows, through image-webp's
copies of its partitions and, for a lossy frame, YUV planes and an alpha
plane decoded as lossless RGBA. image-webp sizes those planes from the
keyframe's own header before comparing it with the frame, so a keyframe
whose size differs from its frame's is refused first.

image-webp's memory limit covers neither decoder's own buffers, and a short
stream can make either hold far more than its pixels:

- **Lossless.** The lossless decoder builds every prefix code a stream
  names, up to 65,536 groups of five, so 672 KB of stream made it peak at
  4,369 MiB. A pre-scan, `vp8l.rs`, reads each lossless bitstream as
  image-webp 0.2.4 does, with its checks and bit-buffer refills, up to the
  main image's pixels. It follows the decoder's allocations and frees to
  their peak, in time linear in the stream. It also refuses a prefix code
  that over-subscribes its code space, which image-webp's 16-bit check lets
  through.
- **Lossy.** The lossy decoder reads each partition whole. It reads the
  last into a vector that doubles, then makes two copies besides, so padding
  a partition makes a small frame hold nearly four times the padding. It
  also allocates each partition at the size the stream declares, before
  reading it. So a frame that declares a partition its payload cannot fill
  holds up to 16 MiB more, from 118 bytes. `vp8.rs` reads the frame's
  partition layout through its boolean-coded header, as image-webp does,
  to price that buffer.

Every path that decodes a WebP adds both:

- an animated frame, priced again before it decodes;
- the still provider, at open and again at decode;
- an image embedded in SVG, which is dropped past its share.

A counting allocator shows that the lossless estimate equals what
image-webp allocates on 200 streams, and that the lossy one covers what
each provider holds. A lossy still keeps its YUV planes while its alpha
decodes as lossless RGBA, about 10.5 bytes a pixel in all. The still
provider therefore refuses one with alpha above about 12.8 megapixels.

The still provider also holds what it reads through. The decoder's 64 KiB
source reader and image-webp's index of known chunks, at most 11 entries,
stay for the whole decode. Before it, the frame check and the pre-scan read
beside them through a reader of their own, and the pre-scan keeps at most
five prefix codes of 3,136 symbols, 8 KiB. An opaque still is counted as it
decodes, three bytes a pixel beside the RGBA it becomes, rather than as two
RGBA buffers, so a 4,096-pixel square one still fits the 128 MiB a decode may
hold. `tests/webp_still_memory.rs` measures each kind of WebP still through
the provider, readers included.

Metadata a codec keeps for the session is priced too, from the chunk and
block headers the scan already walks, and measured with a counting
allocator (`tests/animated_metadata_memory.rs`):

- **APNG.** png 0.18 reads every `eXIf` chunk whole into one buffer that
  starts at 128 bytes and doubles until the chunk fits, then copies the
  first into `Info`. The buffer is never shrunk, and a second `eXIf` is
  refused as a duplicate only after it has been buffered, so a session
  holds the buffer and the copy until it closes. A 16 by 16 two-frame
  APNG with a 20 MiB `eXIf` held 54,630,648 B while its first frame
  decoded and 54,624,528 B with the session open, against 1,052,672 B
  declared, 52 times too little. An 8 MiB one held 16,881,912 B and
  16,875,792 B. `apng::Exif` follows the buffer over the
  chunk lengths in stream order. The decoder reads a chunk only on its way
  to image data, so each `eXIf` counts once data follows it, and one after
  the last frame's data never does. It prices each doubling with the old
  and the new buffer together, and the copy beside the final buffer, as
  large as the largest chunk: the decoder skips one whose CRC fails once
  it has buffered it, then keeps a later one, and a damaged 1 MiB `eXIf`
  before a 30 MiB one had held 65.1 MB against 52.4 MB declared. Every
  decode reads through a chunk walk that follows the same buffer and
  refuses an `eXIf` past the price before the decoder reads a byte of it;
  its header alone passes, as the decoder reads the header after the last
  frame's data and nothing more. Once the stream ends it reads nothing
  more, so a source that grows again is never read unchecked. A 65 MiB
  `eXIf` added after open had held 193.1 MiB against 1.0 MiB declared. It
  now declares 55,578,624 B for the 20 MiB file and 17,829,888 B for the
  8 MiB one, within 1 MiB of what each held. Text and `iCCP` chunks are
  skipped, because the decoder is told to ignore them, and so is every
  chunk it does not know, whatever its size. The bounded chunks it does
  keep (a palette of 768 bytes, 256 of `tRNS`, and nothing else above 32)
  are in the 1 MiB margin. The decoder also takes each frame's output line
  from its byte limit and never gives it back, so a canvas 16,384 pixels
  wide ran out of its 48 MiB after 768 frames and failed every decode
  after. The decoder now runs without that limit, as the pricing bounds
  the one buffer it left unbounded, and a file whose `eXIf` alone would
  pass the 128 MiB working set opens as a still.
- **GIF.** gif 0.14 gathers the `XMP Data` and ICC application extensions
  that come before the first image into vectors that it keeps while the
  decoder lives, one sub-block at a time. Each grows by doubling, up to
  the 48 MiB limit on its length. A second extension of a kind replaces
  the first, and extensions after the first image are skipped.
  `gif::Extensions` walks the extension blocks as the decoder does and
  follows both vectors' growth, so a replaced vector's peak counts too.
  A 20 MiB XMP held 33,660,422 B open and 50,407,086 B while it opened,
  against 1,051,904 B declared; it now declares 51,383,552 B. Comments and
  other application extensions are never gathered. The walk runs before
  the decoder opens, so a GIF whose vectors alone pass the working set
  opens as a still without gathering them: a 40 MiB XMP and a 40 MiB ICC
  profile had held 167 MB while they were refused. The still provider,
  which the registry tries next, walks them before its decoder too and
  refuses the file over its memory limit: it had held 176 MB and opened.
  Every decoder reads the head the walk read through a pin, its blocks
  hashed under a key no file can know. The walk must end at the byte that
  ends the extensions, or the GIF, cut short before its first image,
  opens as no animation; the pin must hold everything that walk read, and
  a second walk through the pin must end at the same byte with the same
  peak, or the file is refused as changed. A pinned reader that fails a
  block serves nothing more and tells its place as that block's start.
  A source that served the pin short and then 40 MiB each of XMP and ICC,
  or that was cut short in its extensions for both walks and then grew,
  had held 84 MB against 1 MiB declared.
- **WebP.** image-webp 0.2.4 records where `ICCP`, `EXIF` and `XMP `
  chunks lie and reads them on request. A frame decodes from a standalone
  copy that holds none of them, and the scan reads an `EXIF` chunk only up
  to 1 MiB and drops it. A session with 20 MiB of any one of them held no
  more than one without.

As for every container, a session whose declaration passes the 128 MiB
working set answers `unsupported`.

`lt_format_host::animation` owns time:

- **Delays.** A frame that declares 10 ms or less shows for 100 ms
  (`display_delay`). Chromium, Firefox and WebKit all do this for every
  animated format: files from the GIF era declare 0 or 1 centisecond to mean
  "as fast as possible", and taking that literally would flash.
- **Clock.** `Timeline` maps an instant on a `Clock` to the frame due then
  and to the next change. `SystemClock` is the monotonic clock, and
  `ManualClock` moves only when a test advances it, so no test sleeps. A
  finite animation comes to rest when its last play reaches its last frame.
  Nothing is due after that, and a play or toggle then starts it over.
- **Residency.** `FrameStore` keeps every frame of an animation with at most
  64 frames and 64 MiB of them. Anything larger keeps a ring of three slots:
  the frame on screen and the next ones due. Each frame the store evicts is
  handed back, so its atlas copy can be released. A frame ahead that fails
  to decode stops the lookahead without failing the call and is tried again
  on the next one. `release` empties the store when the page is left or the
  book closes.
- **Late frames.** While playing, a frame other than the one on screen
  that is due makes `next_change` due at once: one that came due while
  `Player::frame` decoded, even a finite animation's last, the frame a play
  resumes on, and frame 0 when a played-out animation starts again. A pause
  keeps the frame on screen, so resuming had waited out the next frame's
  delay instead. Nothing is owed while paused, nor for a frame whose decode
  failed until a play tries it again, so no timer spins.
- **Settings.** `Image.Standard.IsAnimatedGifEnabled`,
  `IsAnimatedPngEnabled` and `IsAnimatedWebpEnabled` choose
  `Playback::Still` for their container, sniffed from the file's signature:
  only frame 0 is requested and no change is ever due, so no timer is
  scheduled.
- **Reduced motion.** When the OS asks for reduced motion, a page starts
  `Paused` on frame 0. An explicit play overrides it.

The reader plays eligible images in page and spread mode and exposes the three
switches under View. Turning off a switch or enabling OS reduced motion stops
playback, releases the animation frames and restores the still. For APNG
files with a separate default image, the still is that PNG image. The
reader uses the still in strip mode and when the compositor applies effects.
The shared still-image scheduler admits the metadata scan, each open, and
each due batch of frames. The scan sizes playback before the decoder
allocates its canvas. The playback lease covers the decoder, any retained
archive member, and the frame store, including the overlap while a ring
changes batches. Between batches the reader holds those bytes without
occupying a worker. A page turn stops the decoder before loading the next
page. A transition keeps only the last drawn frame in the atlas budget.

### `Image.Standard`

The `[Image.Standard]` table in `settings.toml` uses source
`neeview-46.3-image-standard-config`.

| Key | Value | Default | Meaning |
| --- | --- | --- | --- |
| `IsAnimatedGifEnabled` | boolean | `true` | Whether an animated GIF plays |
| `IsAnimatedPngEnabled` | boolean | `true` | Whether an APNG plays |
| `IsAnimatedWebpEnabled` | boolean | `true` | Whether an animated WebP plays |

The importer reads the three switches from NeeView's `Config.Image.Standard`
and saves them on a whole settings import. A missing switch defaults to on.

## Vector stills

The `[Image.Svg]` table in `settings.toml` uses source
`neeview-46.3-image-svg-config`. Its boolean `IsEnabled` defaults to `true`,
imports from `Config.Image.Svg.IsEnabled` and appears under View. Opening or
reloading a book uses the current setting to include or exclude SVG support.
Page and spread views request a sharper raster through the shared decoder
as the viewport zooms. The previous raster stays visible while the scheduler
admits its replacement. Strip view scales the raster it already has.

`lt_image::SvgProvider` claims a document whose root element is `svg`
(score 100). A prolog longer than the 64 KiB probe head hides the root, so
a head that ends inside its prolog (and not at text no prolog holds)
claims a `.svg` file at score 20, and
`open` reads the whole document and refuses any other root as
`unsupported`.

The provider renders SVG through resvg and usvg, pinned at 0.46.0 with
simplecss 0.2.2, svgtypes 0.16.2, kurbo 0.13.1 and ttf-parser 0.25.1 in
`lt-image`'s manifest. tiny-skia 0.11.4, the png 0.17 it decodes with and
zune-jpeg 0.5 are not direct dependencies: `Cargo.lock` alone holds them, so
an update that moves one of them re-checks the pricing below like a pin move.
The animated decoders gif 0.14.2, png 0.18.1 and image-webp 0.2.4 are pinned
in the manifest as well; resvg's raster images decode through the same gif
and image-webp, and `image` through the same gif. The document is parsed
once at open. Each decode renders the vector tree again at the requested
size, so a larger target is a sharper raster and never an upscaled one. The
intrinsic size is the document's width and height in CSS pixels, rounded up,
then scaled down to fit 16,384 pixels per edge and 64 MiB. Every render
obeys the same bounds.

### Nothing is fetched

usvg runs without a resources directory, and its image resolver accepts only
`data:` URLs. A data image must sniff as PNG, JPEG, GIF or WebP, and
decoding it must fit the raster limits at the size its decoder takes: a GIF
decodes its first frame at that frame's size, whatever its screen, and a
WebP's first frame must agree with its header. A nested SVG image is
dropped, and so is every reference that is not a data URL, so no path,
`file:` URL or network URL is opened. A `use`, gradient, pattern, filter,
clip path, mask or marker can name only an element of the same document.

resvg draws an embedded raster's pixels and nothing else, but its decoders
keep metadata whole while they decode: png 0.17 buffers every ancillary
chunk and keeps text as strings, zune-jpeg 0.5 keeps every ICC profile chunk
and the last EXIF, XMP and IPTC segment, and gif 0.14 keeps XMP and ICC
application extensions. A 10 MiB text chunk in a 1-pixel PNG held 48 MB
against the 32 KB priced. So a PNG keeps only its `IHDR`, `PLTE`, `tRNS`,
`IDAT` and `IEND` chunks, and is dropped when one of the first three is
longer than a valid one or when it holds a critical chunk png does not know.
A JPEG loses its APP1, APP2 and APP13 segments wherever they stand, and a GIF
the application extensions before its first image. usvg resolves an image
again for every `use` that copies it, so each copy shares the first copy's
bytes and verdict: the tree holds them once, and the plan reads each raster
once. 360 hidden copies of a 2,150-pixel square lossless WebP took 1.2 s to
plan before, and take 2 ms.

### Fonts

`SvgFonts::None`, the provider's default, has no fonts: text is not drawn,
and every machine renders the same. The reader uses `SvgFonts::System`, the
installed fonts loaded once per process. Faces that draw colour glyphs
(`COLR`, `SVG `, `CBDT`, `sbix`) are left out, because they draw pictures and
nested documents that cannot be priced, and so are faces that do not parse.
A document's own fonts (`@font-face`, SVG fonts) are never loaded.

A span takes the first family in its `font-family` list that has faces, and
the serif family after that. Without a `font-family`, usvg asks for Times New
Roman first. A character that family lacks comes from the first other face
that has it. A character no face has draws as the family's `.notdef`. Text
that matches no face is not drawn. The fallback depends only on the installed
fonts, so it is deterministic for a given machine.

### Opening is priced before usvg runs

Opening a document of `n` bytes may hold `min(16 MiB + 8n, 128 MiB)`
(`SvgProvider::input_credit`): its text, the XML tree and everything usvg
builds. The reader charges this credit through `codec_input_credit` before
the provider opens. Under the low-memory profile, with a 24 MiB input
allowance, that admits documents up to about 1 MiB; under the default 64 MiB
it admits documents up to about 6 MiB. A larger document is refused as over
budget.

Before roxmltree builds the XML tree, its size is bounded from the text: two
nodes per `<`, an attribute per `=`, and each entity reference expanding to
at most 256 times the internal DTD subset. The DOCTYPE is read as roxmltree
reads it, quoted literals, comments and processing instructions included, so
the subset measured holds every entity value. A document whose bound exceeds
the credit is refused unparsed. roxmltree also compares each attribute of
an element with every one before it, looks up the prefix of every element
and prefixed attribute among every namespace in scope, and gives each
element that declares a namespace its own copy of the list, checking each
against what it declares. It parses an entity's markup again at every
reference. A preflight reads the text as roxmltree tokenizes it, the
DOCTYPE's internal subset with its comments, instructions and quoted
literals included, counts each entity's work once and charges it at every
reference, and follows the namespaces in scope. It keeps parameter
entities with the general ones, as roxmltree does, the first declaration of
a name standing, and skips any other declaration of the subset to its first
`>`, quoted or not. An entity whose markup does not close what it opens, or
a reference nested past roxmltree's ten levels, is refused as `corrupt`;
an entity's text read once keeps how deep its references reach, so that
naming it again deeper is refused the same way:
roxmltree would leave an unclosed element's namespaces in scope for the
rest of the document. Copying the parent's namespaces into an element's
own list searches the list so far for each, so for `s` in scope the copy
passes `s (declared + 1) + s^2`, and an entity's cost is kept as a
polynomial in the namespaces in scope where it is named. Every reference,
in text or in an attribute, passes the entities declared before it finds
its own, at 4 ns each. A document is refused
unparsed, as taking too long, once the work would pass 2^33 ns, at 32 ns
a pair of attributes and 16 ns a namespace passed, and the namespace
lists count toward the credit at 8 bytes an entry, held while usvg
converts, so the survey prices conversion against the credit left after
them. Measured: 40,000
attributes on one element took 20.3 s, and 50,000 hidden behind a quote
in a comment of the subset 14.1 s; 80,000 prefixed elements under 20,000
namespaces took 24.8 s. After parsing, `survey` prices what usvg's conversion
would hold, and refuses the document as soon as the count passes the credit:

- **Copies.** A `use` copies what it names, and usvg parses the copy again.
  A marker copies its content at every vertex of every shape that names it,
  and copies the shape's paint too where its content paints with
  `context-fill` or `context-stroke`, declared within it or inherited from
  its ancestors, by an attribute, a rule or `style`: a marker inheriting it
  from a group had held 246.6 MB against 16.9 MB. A `use` converts its own
  fill and stroke every time, and what it copies paints with them as
  `context-fill` and `context-stroke`. Each shape doing so gets its own
  copy of the paint, a pattern's content included, collected as another
  paint server; within a marker, through a `use` too, each copy of the
  marker does the same with the marked shape's paint. The survey resolves
  context paint where a shape paints with it, follows a `use`'s paint for
  cycles, and counts every such copy. Before, 1,200 rects copying a
  pattern of 400 held 148.5 MiB; 300 shapes of a `use` in a marker held
  516.6 MiB; and three patterns looping through `use` fills overflowed
  usvg's stack on 250 bytes. usvg keeps the paint a `use` converts for
  itself in its cache, whether or not what it copies paints with it: a
  pattern given to a `use` of an empty group had held 201.5 MiB. It
  caches only a paint server that converts, so one that comes out empty
  is converted again for every `use`, leaving another copy of every
  bounding-box filter within in its cache: 300 `use` elements of such a
  pattern had held 46.2 MB against 16.9 MB. The survey prices what a
  `use` converts for its own fill and stroke whole each time, with the
  paints around the `use` standing for `context-fill` within, and counts
  what that builds as usvg collects it. A `use` converts its own clip
  path, mask and filter with its own fill and stroke standing for the
  context's, the size it gives an `svg` it names and the viewport it
  gives a `symbol`. A mask, a pattern and what an `feImage` names convert with
  the state of what converts them, so `context-fill` within them paints
  with the paint of the `use` or marked shape around, and a nested `svg`
  within them stays sized by the `use` above: through a mask, a filter's
  image and a pattern within a marker, 1,200 rects had each held
  148.5 MiB. A marker within a marker passes the marked shape's paint on:
  39.3 MB against 17.0 MB. usvg caches a paint server, and a mask or
  filter in user space, with the paints `context-fill` took the first
  time it converted it, and copies them wherever it uses it again, with
  any caller or none: 50 rects painting with a pattern that a `use`
  first filled with another had held 167.0 MB against 16.9 MB, and
  through a `use` within a marker 155.7 MB against 17.3 MB. usvg converts
  a group's children before its own clip path, mask and filter, so which
  caller converts such a resource first follows usvg's order, not the
  survey's: every shape painting with its caller's paint is counted, and
  priced once the walk ends at the most any such paint held, in bytes and
  in each kind it builds, each the most of any, checked against the credit
  as the count grows. Priced in the survey's order, a mask converted
  before the `use` whose pattern a pattern within it took had held
  159.2 MiB against 16.1 MiB. Such shapes in a marker are counted so too,
  besides the marked shape's paint each copy takes: 101 copies of a
  marker holding a pattern a `use` had cached with another had held
  156.11 MiB. So is every copy text makes of a paint, each copy's shapes
  painting with the caller's paint as the first copy's do.
  A gradient or pattern copies its content for each shape it paints, and a
  clip path, mask or filter is converted again for each element it serves.
  Text copies a span's paints into its chunk and its laid-out span, into
  the style of each decoration of either, and onto its outlines: a path
  for each run of glyphs between colour glyphs, which the survey takes to
  be every glyph, and one for each decoration line that the span or any
  ancestor, through a `use` too, names in its cascaded `text-decoration`.
  With no faces usvg keeps only the chunks. 500 glyphs placed one by one
  in a marker, painting with the marked shape's pattern, had held 194.9 MB
  against 16.9 MB, and 100 placed glyphs filled and stroked with a pattern
  under three decorations 32.1 MB against 16.8 MB. Each span
  also holds its own copy of the baseline shifts of every span above it
  within its text element, at 8 bytes a shift in a list that grows by
  doubling from four.
- **Styles.** The survey cascades presentation attributes, the document's CSS
  in usvg's order and `style` attributes, expanding `marker` and `font` only
  in styles, as usvg does, and inherits fill, stroke, markers,
  stroke width, joins and caps, dash lists, font size and family, spacing
  and writing mode, through `use` too. It counts the style sheet as
  simplecss builds it, before simplecss parses it, and every declaration
  usvg copies onto an element. simplecss finds the row and column of every
  error by scanning from the start of its text, and a unitless number
  errs as it tries a unit, so 32,000 of them took 14.8 s to open. The
  survey counts those scans in sheets and `style` attributes before
  simplecss runs, at 8 ns a byte for usvg's parse and its own, again for
  each copy of an element, and refuses past the deadline.
- **Dash lists.** usvg parses a stroke's `stroke-dasharray` again for every
  stroke it resolves and keeps a copy in each: 8 bytes per value, an odd
  list kept twice over, and nine copies for each span (its own, its laid-out
  span's and its path's, and two for each of three decorations). The survey
  counts the longest list an element or its ancestors declare, and 16 ns per
  byte parsed for each stroke, four for each span (10.3 ns measured). 2,000
  paths inheriting a list of 100,000 values held 800 MB after opening 238 KB
  in 4.1 s; they are now refused in 5 ms. A `use` resolves its stroke too,
  parsing the list and holding it while it converts its own clip path,
  mask and filter and its copy, so nested copies hold one each, and holds
  the state it clones, with that state's list for `context-stroke`, while
  it converts its own fill and stroke: 80 under a list of 50,000 values had held 21.4 MB
  against 17.6 MB. Every state usvg clones for what it converts within,
  at a nested `svg`, a resource or what an `feImage` names, holds a copy
  of the list of the stroke `context-stroke` stands for, a marked
  shape's or a `use`'s: 100 nested `svg` elements in a `use` of a list of
  100,000 values had held 41.1 MB against 18.4 MB.
- **Geometry.** An arc becomes cubic curves through kurbo, more of them the
  larger its radii. The survey counts them with kurbo's own formula before
  anything converts them, and refuses an arc of more than 1,024 curves: a
  circle of radius 10^30 would become 149,502 verbs, and svgtypes buffers a
  path's arc quadratically in its curves. A percentage resolves against
  the viewport it lies in: the largest view box or size the XML states,
  raised at each nested `svg` and each `symbol` a `use` sizes, to its
  view box and its size, which may be a percentage of the viewport around
  or in its own `em`, and in a resource to its caller's; a stroke width
  or spacing written as a percentage resolves again there. The root's
  viewport is its view box, or without one its size, a percentage of
  usvg's default 100 and `em` its own font size: 40 rounded rects in a
  root 10^30 % or 100 em at a font size of 10^28 had held 171.92 MiB
  against 16 MiB. usvg resolves a percentage against one side of the
  viewport and the survey against the larger, so a basic shape whose
  estimated length, or any of whose points, is past any `f32` is refused
  rather than taken to draw nothing: a 142-byte rounded rect 100 % wide
  in a root 10^36 wide and 10^38 tall, whose right edge the survey put
  past `f32`, had been dropped though usvg divides it into 1.3 million
  cubics, 49 MiB. A nested `svg`
  10^28 % wide, a symbol a `use` made 10^27 wide and an `svg` 10^7 em
  wide at a font size of 10^20 had each made 20 rounded rects arcs usvg
  took 220 ms to convert, past what the renderer then refused. Where a
  length must not round to nothing, a percentage resolves against the
  least viewport it may lie in instead: the smaller side of each view box
  or size, none within a resource drawn in its caller's units or a
  viewport whose size a `use` gives.
- **Strokes.** usvg strokes every stroked path to measure it, and strokes it
  again in absolute coordinates when its transform rotates or skews. The
  survey counts the outline by stroking the same geometry a segment at a time
  (see below), and keeps the largest.
- **Text.** Each character holds a cluster. Each glyph's outline is copied
  into its span's path and cached once per face, and shaping holds a plan.
  The survey looks the glyphs up in the same fonts and counts their outline
  segments. Every span keeps its own parsed copy of its `font-family` list,
  one for each chunk its text node runs into, at 32 bytes per name besides
  the name's text: 24 measured, 293 MB held for 1,000 spans of 10,000 names.
  A `tref` within text copies every text node of the first element
  of the XML with its id. usvg parses that copy wherever the `tref` lies, even
  in a resource no one names, and searches the XML from its start to find
  it at every parse. The survey prices the copy as a text node, counts the
  search as cascade work, and lays the copy out like the text it copies.
- **Copies.** usvg expands every `use` it parses as it builds its tree: in
  place, within a copy, and within a pattern, mask, clip path, filter,
  marker or gradient, whether or not anything names the resource, and
  wherever a copy brings it from. The survey copies what each names, and
  prices the style sheet on it, the same way. Fan-outs in an unused
  pattern had held 182.7 MB against a 16.9 MB credit, and 174.3 MiB in one
  copied out of `metadata`.
  - Every copy of text holds its text nodes, at 128 bytes each and twice
    their text: a copy of 64 KiB held 1.06 times its length. 4,000 copies
    of 64 KiB had held 321.0 MiB against 16.5 MiB.
  - A copied span keeps its id, which usvg copies and hashes into its links
    for every copy, at 4 ns a byte: 6,000 copies of a 2 MB id ran past 30 s.
  - At every `use`, usvg searches all of the XML within what it names for a
    `use` that leads back, comments and elements it drops included, and
    resolves the link of every `use` it finds there. The survey counts
    16 ns a node and 8 ns a byte of link: 2,000 searches past a 2 MB link
    had taken 25.8 s.
  - Every parse of an element, copies included, reads each of its
    attributes, at 8 ns each, and a `use` looks its link up by two names
    and resolves it, whether or not it names anything: 1,000 copies of a
    `use` whose 2 MB link named nothing had taken 13.6 s.
  - Every selector test reads the attributes for the name and the value
    whole, so a test counts one more for every 8 bytes: ten class rules
    against a 1 MB class in 100 copies had taken 9.4 s.
- **References.** usvg breaks only reference cycles of one or two links, so a
  longer cycle would recurse until the stack overflowed. The survey refuses
  every cycle usvg would not break as `corrupt`. usvg breaks a cycle only
  as its passes see it: a fill or stroke into a pattern only where the
  element declaring the paint, read as `svgtypes` reads a paint, lies
  within the pattern; a clip path, mask or filter only where the element
  declaring it links one, and an `feImage` back to a filter only where its
  own parent is that filter. A group declaring a pattern that holds it,
  and a template whose `feImage` links back to the filter using it, are
  refused. A price taken across a
  link usvg drops depends on what is open around it, so the survey keeps
  it only for reuse under the same open references; every other price is
  kept for any reuse. An element's clip path, mask and filter lists are
  read once for each element and what is open around it, however many
  copies convert them. usvg looks up and converts the filter for every
  name in a filter list, again for each copy, at 1,024 ns a name.
  Measured: an element naming a filter 20,000 times, whose 100 `feImage`
  elements link back to it, kept the survey busy past 30 s, re-pricing the
  filter for every name; 2,000 copies, each its own context, of an element
  naming an empty filter 20,000 times did too, and usvg took 3.4 s for
  200 of them. Both are refused in under 40 ms. A price kept for reuse
  under open references is kept by the edge it was reached by too, as usvg
  breaks a link back by the property it follows. A clip path or mask is
  read as usvg reads it, one link and nothing after it, and a filter list
  as `svgtypes` parses it, `url (#f)` included, none of it at a value it
  cannot parse. A list is read once, whatever elements hold it, unless a
  dropped link makes its price depend on where. Each filter function
  builds a filter, at 512 bytes and 1,024 ns each: 30 copies of an
  element with 5,000 `invert()` had held 66.7 MB against 17.2 MB. usvg
  builds every filter of a list up to a value it cannot parse, holding
  them while it converts what the list names next, then drops them all:
  the survey prices the time each copy takes to build them, and what such
  lists hold as held only while they convert, added up through every list
  being read at once, the most of it at any time, but collects none of
  them. A filter a `url()` names stays in usvg's cache to the end, in
  user space or not, whether its list parses or not: 2,000 lists naming
  a filter of 100 primitives in bounding-box units before a bad value had
  held 78.5 MB against 17.6 MB. What the filters such a list names build
  within is counted as collected all the same, since what is converted
  once is not counted again where it is reused.
  Before, 30 copies of 100,000 `invert()` and a bad value had held
  44.3 MB against 24.8 MB, and 80 nested lists, each converting the next
  through an `feImage`, 407.4 MiB against 16.4 MiB. Each filter
  conversion also allocates its primitives' number lists (`tableValues`,
  `kernelMatrix`, `values`, `radius`, `baseFrequency`), at 8 bytes a
  number for the list's growth and 16 ns a byte to parse, each `result`
  name twice, and each input name, an input missing or naming no earlier
  result taking a copy of the previous result: 200 rects with a table of
  250,000 values had held 201.2 MiB, and 250 with a 500 KB result name
  239.7 MiB. Only the 17 primitives usvg knows convert, an `feMerge`
  reads the `in` of every child its parse keeps, not only its
  `feMergeNode` elements, and each input name is compared with every
  earlier result of its length byte by byte, at 8 bytes a nanosecond: a
  merge of 400 groups had held 201.6 MB against 20.8 MB. A primitive
  without a `result` is named `result` and the next number of a count
  from 1 every primitive advances, skipping the names given, and an
  input naming it finds it. A gradient's stops are converted at every
  conversion, and one that comes out a color is never cached: usvg
  removes the middle of three stops with equal offsets one at a time,
  the first then compared with the two after the one removed, moving
  every stop after it, at 4 moves a nanosecond. Offsets are equal as
  float-cmp compares them, of one sign and within four units of the last
  place, the zeros equal: 64 alternating offsets of 0 and 10^-45 lose
  62. 80,000 such stops for 100 `use` elements
  had taken 21.2 s. usvg then collects its tree's clip
  paths, masks, filters, linear and radial gradients and patterns into a
  list of each kind, comparing each one its tree holds with those
  collected before it, at 2 ns a pair; the survey counts every one
  conversion builds, a shared one too: 120,000 filter functions took
  14.1 s. usvg gives every path an `objectBoundingBox` paint server
  paints its own copy, and copies the paint servers within a pattern's
  content for each, but not its clip paths, masks and filters, which the
  copies share: 40,000 rects filled with one gradient took 1.6 s more
  than with a color, 0.85 ns a pair. A shared one is not collected again,
  but each copy holding it still compares it with the list: the survey
  counts, of each kind, the distinct ones and the visits, and charges a
  new one a comparison with every one before it, and a visit again one
  with them all, as it may have come last. 80 filters within a pattern 1,800 rects paint, after
  50,000 others, had run past 15 s. usvg collects a clip path's or
  mask's own clip path or mask beside it, one link read as `FuncIRI`
  reads it, and makes a clip path of its own, 1,024 bytes, for the
  viewport of a nested `svg` sized by itself or by a `use` above it, a
  `symbol` a `use` copies, unless either overflows, a marker that does not
  overflow, once for each shape and visited at each vertex, and an image,
  or an `feImage` of one, whose aspect slices it, each time its filter
  converts. `overflow` is read as cascaded, a rule or `style` over the
  attribute, `inherit` taking the parent's value in usvg's tree, a
  copy's `use` included, with its importance, or `visible`, and compared
  as written: rules hiding the overflow of viewports and markers visible
  by attribute had held 142.0 MiB, 40,000 sliced filter images
  141.4 MiB, 94 copies of 1,000 viewports hidden through their `use`
  139.2 MiB in 9.4 s, and markers hidden by an `!important` rule over
  `defs` 151.4 MB against 128 MiB. A `use` gives the size it gives an
  `svg` to every `svg` within, and every price a size changes is kept
  by size: a mask priced first at no size had stood for 100 sized
  copies of 1,000 clipped viewports, 10.9 s. An aspect is read as `svgtypes` reads it, and a data
  URL as `data-url` reads its scheme, past leading spaces and control
  characters and with tabs and line breaks skipped.
  Uncounted, 37,000 rects clipped by a clip path clipped in turn took
  6.71 s, and 55,000 copied viewports opened in 3.9 s; 110,000 had held
  141.89 MiB against 128 MiB. What a priced copy, marker,
  resource or list builds is counted again wherever its price is reused,
  as many times as its bytes are: 1,000 copies of a group with 100
  filter functions, and a pattern of 50 rects filled and stroked with a
  gradient painting 1,000 rects, ran past 5 s. The other passes after
  conversion, fitting paint servers to their paths and bounding boxes,
  are linear. Short ids are looked up without keeping
  an entry for each place they are named; 3,000,000 names of one had held
  279 MB against 128 MiB. An inherited font size, stroke width or spacing
  is copied as written and resolves again at the element, as usvg's
  copy does: `font-size="inherit"` under `200%` is four times its
  grandparent's. usvg scales the parent's font size by 1.2 for each step
  a named size lies from `medium`, the absolute ones too: `large` and
  then `inherit` under `100px` is 144px.
- **Recursive resources.** Once its tree is built, usvg breaks fills and
  strokes into patterns, and clip paths, masks and filters into their own
  kind, that lead back. For each, it walks every element of the tree for
  the resources, then every element within each, copies included, and for
  each whose property links anywhere, every element of what it names. It
  starts over from the first resource after each link back it sets to
  `none`, so it makes a pass for every one. The survey counts a pass over
  usvg's tree at 48 ns an element, and bounds the passes by the elements
  within the resources, or within what their links name, that link to a
  resource of the kind. A pattern of 200 links to a group of 1,000
  elements took 7 ms a pass in a debug build, and 0.73 s with 100 links to
  itself; one pass alone grows with the links times the group. A property
  of `inherit` takes the value usvg's parse gave it: a fill's or stroke's
  nearest ancestor's in the tree, a copy's within its `use`, and a clip
  path's, mask's or filter's parent's. Unresolved, 400 children inheriting
  a link to a group of 2,000 and 300 inheriting a link back had taken
  9.1 s. usvg copies an `!important` value into an `inherit` with its
  importance, which a later declaration of the element's own then leaves
  in place, for every property that takes `inherit`, from an attribute, a
  rule or `style`. The survey settles each element's cascade for an
  ancestor holding no value, a plain one or an important one, and carries
  what each element hands down; conversion and these walks both read the
  value kept. Before, 1,200 rects filled through it with a pattern of 400
  had held 155.6 MB against 17.5 MB, and a recursive pattern took 9.6 s.
  What `inherit` resolves to in place is found once for each ancestor,
  without a frame for each: 100,000 copies of an element linking to one
  1,000 groups deep had taken 30.7 s in a debug build. usvg then reads,
  for every `feImage` of its tree, the filter list of the element it links
  to, at 32 ns a byte: 200 copies of one naming a 2 MB list had taken
  12.5 s. It gathers that element once for each name in the list that is
  the `feImage`'s parent's id, into one list of node ids that grows by
  doubling; the survey prices the list at 4 bytes an id, half again for
  the block it grows from, against the credit left beside usvg's tree.
  400 `feImage` elements linking to a list naming their parent 20,000
  times had held 50.6 MB against 18.1 MB.
- **Templates.** usvg follows a gradient's, pattern's or filter's `href`
  template chain while the chain stays within that kind. It stops only at a
  link back to where it started or to the element itself, so a chain that
  runs into a loop elsewhere spins forever. The survey refuses every
  template loop as `corrupt`. A filter with no primitives of its own
  converts its template's, with its template's units, at every
  conversion, with everything they build: 200 rects of a filter whose
  template's table holds 250,000 values had held 211.3 MB against
  20.9 MB.
- **Walks through every ancestor.** usvg looks up what an element
  inherits through every ancestor in its tree each time it converts it,
  at 256 ns a level (230 measured), twice that for a span of text (300
  measured); the font size of every length in
  `em` or `ex`, in an attribute, a dash list, a text position list or a
  `baseline-shift` around each text node, at 128 ns a level (47 measured
  for a dash list); and as it builds its tree, the value of every
  `inherit`, at 32 ns a level (18 measured). The survey counts each at
  the element's level in usvg's tree, a copy's under its `use`, a
  resource's where the XML holds it, and counts a copy priced shallower
  again for each level deeper it is reused, keeping what it takes for
  each level toward the copy holding it; a resource, a marker placed
  again and what an `feImage` names lie where the XML holds them and keep
  nothing toward it. A copy first priced 20 groups down, reused 2 down
  within one 45 copies took 900 down, had run 12.5 s. Each text node of a
  text element resolves its span through every ancestor, some 30 walks,
  at 1,024 ns a level (about 1.2 µs measured), and holds a span of 1,024
  bytes (808 measured): 9,500 text nodes 900 groups down had taken 10 s.
  Each length in `em` or `ex` of a filter function, and a shadow without
  a colour, walks every ancestor at every conversion of the list, up to a
  value that fails too: 200 rects inheriting 500 shadows 900 groups down
  had taken 11 s. usvg makes a `tref` a span holding one text node of the
  text it copies, resolved the same way: 2,000 of them 950 levels down
  under 150 shifts of `1em` had taken 9.987 s. A stop of `currentColor`,
  or of `inherit`, which may copy it from the gradient, looks for its
  colour through every ancestor, at 32 ns a level: 200 rects of a gradient
  of no radius, never cached, with 2,000 stops inheriting it 900 levels
  down, had run past 15 s. A rule's walks are counted once for
  the sheet: scanning a 10 MB declaration for each element it matched
  would read 100 GB. Before, 50,000 rects 900
  groups deep took 9.4 s; 2,000 rects there under a dash list of 100 in
  `em` 6.7 s; 2,000 one-glyph chunks under 400 spans shifted by `1em`
  21.2 s; and 300 copies of 100 rects inheriting 20 properties 13.3 s. A
  fill or stroke takes only `inherit` exactly from its parent; any other
  spelling of it paints nothing.
- **Where usvg copies.** A sweep of usvg 0.46's parser found these sites,
  each priced as above: templates are followed only for gradients,
  patterns and filters; fills and strokes are resolved for shapes, for a
  `use`'s own paint, for text spans and for their decorations; and every
  conversion usvg caches (paints by id with the first caller's state, and
  every clip path, mask and filter, with generated ids in bounding-box
  units) stays to the end. A sweep of its ancestor walks and quadratic
  loops found those priced under the walks above and the stop removal;
  the others read a fixed number of ancestors or run once a document.
- **What usvg keeps.** The survey reads the XML as usvg's tree keeps it:
  - It keeps elements usvg knows, in no namespace or the SVG one, within
    parents usvg reads. Within text, only spans count, and a `use` gets
    copies instead of its children.
  - It reads attributes in the namespaces usvg copies (none, SVG, XLink and
    XML), and the first of a name stands.
  - It resolves ids as each kind of link does. Paint, clip path, mask,
    filter, marker, template, `textPath` and `feImage` links take the last
    element with the id that usvg parses in place: a copy a `use` makes
    drops its ids. The spans of copied text (`tspan`, `a`, `tref` and
    `textPath`) keep theirs, where the `use` in place that copies them
    lies, and the last of an id in usvg's tree order stands: an `feImage`
    linking to such a span had held 50.6 MB against 18.1 MB. usvg skips a
    `use` naming itself, or whose target holds anywhere in its XML, within
    `metadata` too, a `use` naming the target or that `use`; the survey
    skips it too before it links a span. Copied, such a span had hidden
    the pattern 1,200 rects paint, holding 148.27 MiB against 17.3 MB, and
    a template loop that hung usvg. What a copy holds then depends only on
    its target, so the links are found in one walk of usvg's tree from its
    end, each target copied once: listing every target's spans had kept
    6,000,000 for a chain of 300 targets ending in 20,000 spans. A span
    linked this way inherits through the `use` elements that copy it, as
    usvg's copy does: read where the XML holds it, a filter list 1,000
    `feImage` elements inherited had held 192.38 MiB against 18.2 MB, and
    10,000 spans inheriting a link back to a pattern opened in 10 s. A
    `use` or
    `tref` takes the first element of the XML. The ids `feImage` elements
    are compared with are read in the namespaces usvg copies, and a walk
    in a copy is kept apart from one in place.
    Counting copies had let a copy shadow the element usvg links: a
    template loop the survey missed hung usvg, a 400-rect pattern used
    1,200 times held 155.5 MB against a 17.3 MB credit, and a `textPath`
    reached kurbo's arc-length panic.
  - What a kept `use` copies is kept by the same rules wherever the XML
    holds it, within an element usvg drops, another `use`'s children or a
    tag it does not know. Text copied out of `metadata` had escaped every
    text guard: a family list held 117.7 MB against a 17.3 MB credit, a
    dash list 60.7 MB, a `textPath` reached kurbo's arc-length panic, and
    `tref` searches ran on for seconds.
  - A `text` within another is not kept, so it is never laid out; 900
    nested ones around a span of 20,000 positions took 2.6 s. Each list of
    positions costs 16 ns a byte for every copy laid out.

  A decoy with the same id, or one usvg drops, therefore cannot stand in for
  what conversion copies. A pattern or gradient takes its template's content
  or stops when usvg keeps none of its own.

### Laying text out takes time

usvg splits a text element into chunks. A chunk starts at the first
character, at every character an `x` or `y` places, and at the first
character within and after a `textPath`. Every span shapes its chunk's whole
text with its own face. When a glyph is missing, usvg searches every face for
one that has it and shapes the whole chunk again. Merging the spans' glyphs
and placing clusters then takes time that grows with the square of the chunk.

Measured in usvg 0.46, a chunk of 100,000 Latin characters took 2 s in one
span and 159 s in 10,000 spans. A chunk of 50 characters from sixteen scripts
took 8 ms to lay out, since each fallback searched 826 faces.

The survey collects chunks as usvg does and counts:

- 16 µs per character shaped. Noto Nastaliq Urdu took 13 to 15 µs, Tibetan
  2.7 to 4.4 µs and Latin 0.15 to 0.4 µs.
- 1 ns per byte of a chunk per character of it.
- 1 µs per face searched.
- 128 ns per name of a span's `font-family` list, which each span parses,
  copies and hashes: 116 ns measured with one span per text element, and
  48 ns per span with ten spans to an element.
- 2 ns per name per face that `fontdb`'s query compares the name with:
  1.1 ns measured, 1.4 ns for names as long as the commonest family name
  that differ from it only in their last byte. The query compares the names
  up to the first that has faces, or every name and the serif family when
  none has. Laying a text element out caches a list and style that finds a
  face, so the query runs once for each element's spans, but runs again for
  every span when its list finds none.
- For each chunk along a `textPath`, the arc length of every segment of the
  path, and for each glyph the inverse of its segment's arc length, which
  kurbo finds to an accuracy of half a unit over the scale of the text's
  absolute transform. kurbo halves a curve until an error estimate falls
  below the accuracy, at most 20 levels deep, and inverts by root finding.
  Both take longer the larger the curve against the accuracy. The survey
  bounds the scale, doubles it for rounding, and counts each segment by the
  octave of its control polygon against the accuracy: 32 ns per node of
  kurbo's recursion (12 to 21.1 ns measured) at twice the most nodes an
  adversarial search of 28 million curves found for the octave, from one up
  to octave 7 to 103 at octave 31. A glyph is placed on the longest segment,
  at up to 364 nodes and 64 ns per root-finding step (42.1 ns measured), two
  steps more than the octave at most.
- 1 ns per segment per glyph, since usvg checks every glyph not yet placed
  against every segment (0.3 ns measured: 3.1 s for 10^6 segments by 10^4
  glyphs).

usvg computes the scale from its own absolute transforms, which apply a
`use` element's transform twice and a nested `svg` element's three times.
The survey's bound counts each at least once more, and starts again at the
content of a clip path, mask or pattern as usvg does. A marker, a pattern
and a mask sized to the masked element scale their content as the survey
cannot bound, so glyphs along a path there are refused.

Past 2^30 times the accuracy from the text's origin, rounding in kurbo's
subsegments can keep it halving a curve to its last level (2^21 nodes
measured for a cusp), and past about 2^54 the root finding never ends. The
survey refuses glyphs along a path reaching that far. A percentage
`startOffset` makes usvg measure the whole path at half a unit first, with
or without fonts, at full depth for every segment past that reach.

Each fallback uses a face not yet used that has a missing character. A span
therefore shapes once, plus at most once per missing character, and at most
once per face that has one. The time is counted again for every copy
conversion makes, as bytes are: a `use`, a marker at each vertex, a pattern
for each glyph it paints.

The survey's own font reading counts too. Every face is read once for the
distinct characters of the text usvg may draw, at 16 µs a face and 64 ns a
character, gathered in a set of every character: a list of the whole
document's had held 210 MB for 30 MB of `desc`. Without faces nothing is
gathered. Each text node is read once, however many targets of a `tref`
hold it: 2,000 nested groups named by a `tref` each had read a megabyte
of text 2,000 times. A `tref`'s target is scanned once for its text nodes,
which every `tref` naming it and every layout of its text then reuse: the
document's text nodes are indexed once, in document order with running
totals of their bytes and characters, and a target keeps only its run of
them, since a list of each target's own had held 254 MB against a credit
of 17 MB for 950 nested groups around 10,000 text nodes. A text
element's glyphs are looked up once, however many spans it has. The survey
looks the names of each distinct `font-family` value up once, in an index
of the faces' family names, instead of scanning every face for each. It
compares the family lists and ids elements inherit by where they lie in the
document, keeping one spelling of each text, so a value inherited by many
elements is read once: 20,000 empty spans under a 500 KB family took 1.29 s
in the survey alone, and now take 22 ms.

The survey's own tables count against the credit too. It keeps, for each
element whose style later elements read, only the properties declared on
it and the outcomes of those it inherits, a property taking a plain
`inherit` as one bit, and charges each entry twice as it adds it, for
the room a map grows into, refusing the document once they pass the
credit: 15,000 empty groups beside a 14 MiB
comment had held 29.1 MB against 17.3 MB, and 100,000 rects inheriting
their styles 226 MB against 134 MB; they now hold 6.4 MB and 103 MB.

Before these were counted, a root `font-family` of 10,000 names no face
has, over 1,000 one-character `text` elements, opened in 11 s against
825 faces and held 293 MB after opening, against a 17 MB credit; it is now
refused as taking too long in 33 ms. A path of 1.5 million segments
followed by 15,000 glyphs opened in 7 s; it is now refused in 59 ms. A
glyph 5 × 10^20 along a segment 1.5 × 10^21 long never finished laying out
in a release build, and overflowed a shift in kurbo and failed in a debug
one; it is now refused in 11 ms.

Stroking takes time the same way. usvg strokes every stroked path, and every
copy of one, to measure it, at up to 100 ns per verb of the outline for wide
curves. The survey counts 128 ns per verb it counted, for every copy.

Past 2^33 ns, about 8.6 s, the document is refused as taking too long.

Conversion may nest 1,024 levels, each reference followed counting as one.
The cascade may make 2^26 element tests and the survey may stroke 2^22
segments; past either, the document is refused as taking too long. usvg and
resvg recurse once per level, so they run on a thread with a 64 MiB stack.

### Stroke outlines are counted by stroking them

tiny-skia strokes a curve by splitting its offset into quadratic pieces until
each lies within a quarter of a pixel. How many pieces that takes has no
useful bound. It grows with the curve's size against the stroke's width,
and once coordinates are too large for `f32` to resolve the tolerance, with
rounding noise, so merely moving a curve changes it. Measured: a quadratic
2^14 units across took 6 verbs at the origin, while fifty of them placed up
to 2^21 away averaged 19,066 each. A cubic six units across took 157 verbs
stroked 10^6 wide and 327,051 stroked 10^7 wide.

So the outline is counted by stroking the same segments, one at a time, at
the same resolution. Each segment is stroked with a cap that draws at least
what the join it stands for draws: square, or round when the stroke has
round joins or caps. A line's outline is the same wherever it lies, so lines
are counted once. A test strokes hundreds of random paths with every join
and cap and checks that the count never falls below tiny-skia's outline of
the whole path.

A curve whose outline would lie more than 2^20 stroker units from the
origin, counting half the stroke's width, or a cubic wider than 2^15 units,
is refused before anything strokes it.

Where the exact geometry is not known, the count is bounded instead:

- **Absolute strokes.** For usvg's second stroke under a rotating or skewing
  transform, the survey bounds the transform: whether it can skew, how much
  it scales a distance (its largest row sum, as distances are the larger of
  two coordinates) and how far it moves the origin, through `use`, nested
  viewports and `transform-origin`. Each curve is then bounded by the most
  verbs any curve of its size took within that distance of the origin
  (`ENVELOPE`).
- **Text.** Glyph positions are not known before layout. The survey bounds
  how far a glyph may lie: the largest `x` and `y`, every `dx`, `dy`,
  baseline shift and text length, twice every advance, taken as two font
  sizes plus the letter and word spacing (anchoring may undo an advance), and
  a font size for baseline alignment. A glyph that is only moved costs its
  outline at the origin times the most that moving a curve that far
  multiplied its outline (`SHIFT`), but never more than `ENVELOPE`. A glyph
  that may turn (`rotate`, a text path or vertical writing) is bounded by
  `ENVELOPE`. Glyphs stretched by `lengthAdjust="spacingAndGlyphs"` change
  size by a factor known only after layout, so stroked stretched text is
  refused.
- **Markers.** A marker that turns with its path (`orient` other than `0`)
  or lies under a skewing transform is walked again with its placement
  bounded, rounded up to powers of two so that few placements arise.

`ENVELOPE` and `SHIFT` were measured by stroking hundreds of thousands of
random and adversarial curves, at every width from 2^-12 to 2^14 units and
with every cap and join. They are the maxima found, not proven bounds, so the
survey allows four times `ENVELOPE` and twice `SHIFT`, and refuses a bounded
curve farther out, or a pen wider, than any measured.

### Rendering is planned before resvg draws

`plan` follows resvg's recursion over the converted tree twice. The first
walk prices the render's worst moment and the band height its layers need.
Once the bands are known, the second prices the time of all of them.

resvg fits each isolated group's layer to a window that runs from two bands
above its parent's origin to three below, and from two targets left to three
right. A layer therefore holds its own box, cut to five targets by five
bands. A clip or mask holds a pixmap and a mask beside its layer. A filter
keeps a buffer the size of its region per primitive, and an `feImage`
renders into another. A pattern renders a tile at its device size. An
embedded raster is decoded whole at the size its decoder takes, priced from
its header as a counting allocator measured each decoder
(`tests/svg_raster_memory.rs`):

| Raster | Held while it decodes |
| --- | --- |
| PNG | three times its RGBA, two raw rows, 128 KiB of read and chunk buffers, and up to 256 KiB of inflated data in each of two buffers |
| JPEG | its RGBA, twice its RGBA padded by 31 rows and columns, 1 KiB a padded column, and 16 KiB |
| GIF | three times its first frame's RGBA, and 48 KiB |
| WebP | five times its RGBA, its prefix codes and partition copies, and 4 KiB |

Every path is filled and stroked whole, and the plan counts the stroke
outline at the device's resolution by stroking it a segment at a time, once
per path and resolution, with each dash priced as measured. A dash list
is counted for each contour as tiny-skia cuts it: each period the contour
holds, the last one partly, with every dash of the list, so one long dash
after many short ones hides none of them. 600 contours each ending after
5,000 dashes of 0.0001 before one of 10^10 had held 278 MiB against 3 MiB.
A list whose shortest dash is under 2^-23 of the longest contour, where
tiny-skia's distance in `f32` stops advancing, is refused as taking too
long. An offset that starts the pattern partway through a period may
reach into one more period on each contour, whose dashes are counted too.
Each dash holds the outline of a lone dash of its pen at the device's
resolution, its caps included, at 128 bytes a line and 256 a curve and at
least 512 bytes, which covers the edges tiny-skia builds of the outline
where it is drawn: of 20,000 dashes drawn, butt ones held 506 bytes
each, round caps 4 pixels wide 1,807 and 100 wide 3,583, and round caps
4 pixels wide had held 23.2 MB against 16.5 MB declared at the former
64 bytes a verb. A dash of a curve takes two more curves for its piece of
the curve. Round caps 10,000 pixels wide are 68 verbs, and 120,000 such
dashes, though drawn nowhere, had held 279 MiB against 58.7 MiB.
Bands are as
tall as the band and its layers allow
within 32 MiB, beside 96 MiB for the render's tiles, filters, rasters and
outlines. When the windows below need taller bands, a render takes the
shortest bands that meet them, within the 32 MiB and what its other buffers
leave of the 96 MiB.

A window cuts any layer it does not hold. Cutting a plain layer drops only
pixels outside the band, but three cuts change the image:

- A filter runs over its region as the uncut layer places it, so on a cut
  layer it reads and writes the wrong rows. resvg 0.46's diffuse and
  specular lighting, displacement map and arithmetic composite assert that
  their input is the region's size, and panic. A band therefore shows a
  filtered layer only whole: bands are at least half as tall as its region,
  the region lies in the window of every band that shows it, and no band's
  window edge falls inside a layer holding one of those four primitives.
  resvg fits each layer to its window across too, from two targets left
  of its parent's origin to three right of it, and a lone band's window
  cuts a layer straddling it as any other does. Such a primitive reading
  a layer, directly or through primitives keeping its input's size, is
  refused when the layer fitted to its window, inside an `feImage` or a
  pattern too, is not the size of the region: a layer overhanging its
  window, a single band, and a union of filters had each panicked. An
  `feImage` draws its content from its subregion's corner within the
  layer, which a cut moves, so a layer holding one is kept whole too, in
  a band and in a pattern's tile alike, with every layer around it: a
  lit layer in its content had panicked, and 100 rects of a 4,096-stop
  gradient it drew 980 rows higher than the plan priced them had run
  past 15 s. resvg rounds that corner after moving the layer to its
  fitted corner, in `f32`, which the plan follows: at 10,000.3 pixels a
  corner 0.3 left of it rounds one column further left. Its region's
  columns and rows are the moved region's too: unmoved, a region at
  8,193.3 had rounded a column wider. Each layer around rounds the same
  move again, and a band's move rounds it once more, which the plan does
  not follow: a layer that asserts its input's size, within an `feImage`
  whose region or subregion, or in a filter whose region, lands within
  that drift of a whole pixel is refused, unless only the band moves it
  and a lone band draws the image. A lit layer in an `feImage` 0.3 left
  of a corner a translucent group moved 40 pixels had panicked.
- A layer two deep is fitted to a window that starts at its parent's cut
  origin, not the band's. Cut twice, its content drifts out of the band and
  is lost. A layer two or more deep must lie in its parent's window.
- A pattern tile's windows start at the tile, and every layer in it must lie
  in them; around a layer holding one of those primitives, every layer
  must lie whole in its window, or a cut above moves its window off it.

The last band renders as many rows as the others, past the target's bottom,
so that every band fits its layers to the same windows. When no band height
within memory meets these needs, the render is refused for memory rather
than drawn wrong or left to panic. Coordinates past `i64` saturate in the
plan's edges and pixel sizes: a 117-byte path to 10^20 had panicked in a
debug build. resvg rounds a filtered layer's box, its filter regions
joined, and every region and subregion into `i32` pixels once it has
moved them to a layer's origin, which lies within five windows of each
layer around, or to an `feImage`'s subregion, and subtracts one from
another; so each must lie within 2^29 device pixels of the origin, past
the subregions of the `feImage` elements around, or the render is refused
for memory. resvg 0.46 also computes each primitive in `i32` or `f32`
where large values overflow or stop being finite, and panics, the
overflows in a debug build: a device deviation, radius, offset or
displacement scale past 2^29; turbulence with a seed of -2^31, or whose
noise coordinates at its last octave, or stitching tile doubled for each
octave, pass `i32`; a gamma transfer of a negative exponent, which raises
zero to it; and a transfer, colour matrix, arithmetic composite or
convolution whose coefficients could sum past `f32`; a kernel whose
order, as usvg truncates it, multiplies past `u32`; a discrete transfer
value, hue rotation or kernel sum that is not finite; and lighting whose
surface scale passes 10^15, whose constant could sum past `f32`, whose
specular exponent is a fraction, or whose light lies past 2.3 × 10^18
device pixels of the region, or whose height resvg scales in `f32` by a
transform whose squares pass any `f32`, or a spot light's exponent past
65,536.
resvg takes turbulence of a scale within four steps of zero to draw
nothing, as float-cmp compares, and a seed whose lattice holds a gradient
of no length, as 346 does, normalizes it into values that are not
numbers. Each is refused for memory. usvg builds a primitive's or
filter's region in units of the bounding box by multiplying it into the
box and unwrapping the result, which panics past `f32` or when a width
rounds to nothing; the survey bounds each filtered element's box and
admits only regions usvg builds from an exact box, or that cover a box it
bounds within `f32`: a rect at 10^6 with a region 0.001 wide had
panicked. It bounds the box through groups, copies, nested `svg` elements
and the `symbol` a `use` sizes, each with its view box and position,
the percentages each viewport resolves and the size a `use` gives every
`svg` within it, a copied `symbol`'s own filter and mask too, markers
placed at their shape's vertices, images, whose raster is kept only
within 16,384 pixels a side, so that a side an image does not give, or
its raster sliced over it, reaches at most 16,384 times the other, and
text, as its layout is bounded, a copy's from the font and viewport the
copy gives it; a line joins
its group's box though it has no area. A box it cannot bound admits no
such region. A mask's region in units of the bounding box, and of each
mask it names in turn, is checked the same way, and a pattern's tile
around the box of the shape, text or copy that paints with it. A tile
not covering a box the survey only bounds from above is admitted only
around a rect, circle or ellipse whose least box, its lengths against the
least viewport, keeps each side of the tile past the least normal `f32`
and past 2^-22 of its farthest corner: tiles on a rect 0.001 % or 1 em of
0.0001 wide at 1,000, and on text 10^-4 high, had panicked. Text, copies
and other paths are bounded only from above, and admit only a covering
tile. A filter's template resolves its
lengths in `em` against its own font size. usvg also unwraps or asserts
on values it narrows to `f32`: a morphology radius, alone or times the
box, a turbulence frequency, a saturation, a stop's offset, a miter
limit by attribute, rule or `style`, and a marker's size, its width and
height in the marker's own font times the stroke's width, which may
pass any `f32` against the largest viewport and stroke or round to
nothing against the least, even for a shape it does not stroke; each is
refused for memory. usvg fits an image's raster, and a `data:` raster an
`feImage` draws over its subregion, to its viewport by its aspect in
`f32`, unwrapping the result: slicing it over 10^38 overflows, meeting
it within 10^-43 rounds it to nothing, and a raster met 10^8 from the
origin is absorbed into its position. Each is refused for memory. An `feImage` fits the layers within it to its region, however
wide, not to five targets, from the corner of its subregion, and a
pattern within it to the same region: 50 translucent groups in a region
1,000 pixels square on a canvas of one had held 194.56 MiB against
27.71 MiB.

resvg renders the whole tree once per band and culls nothing. The second
walk charges each piece of work once for every band that does it. A row of
a node `d` layers deep is drawn by at most `5d` bands, and a layer is
processed by the bands whose windows reach it. The plan counts these from
the band height in closed form, so its own work grows with the tree and not
with the bands. The costs are resvg 0.46's, built for release, measured as
the best of three to five renders at 512, 1,024 and 2,048 pixels square
while other work ran, and rounded up by about half again or more:

| Work | Nanoseconds |
| --- | --- |
| A render set up; each band pixel allocated, cleared, demultiplied and copied | 65,536; 8 |
| A node visited, in every band | 512 |
| A path segment transformed and clipped, in every band; its edges built where drawn | 24; 128 |
| An outline verb stroked; a dash cut and stroked | 64; 256 |
| An edge walked across a row | 128 |
| A step of the run search, per sub-pixel span and edge before it in its row | 2 |
| A pair of edges crossing, one moved past the other | 8 |
| A pixel step of a hairline | 64 |
| A pixel painted solid, by a gradient, by a pattern | 2; 12 plus one per 12 stops; 48 |
| A pattern tile's pixel allocated and cleared | 2 |
| A layer set up; its pixel cleared, composited, clipped, masked | 2,048; 2, 8, 8, 16 |
| A raster decoded, besides its pixels; a pixel drawn | 4,096; 40 |
| A pixel decoded: PNG, GIF, WebP, JPEG, each further JPEG scan | 32, 16, 96, 32, 2 |
| A byte a WebP decoder builds besides pixels: prefix codes, planes, partition copies | 0.5 |
| A filter region's pixel set up; a fixed-work primitive's pixel | 16; 64 |
| A Gaussian blur's pixel, as box blurs or as the IIR filter below a deviation of 2 | 128; 768 |
| Per pixel: each merge input, turbulence octave, morphology cell, kernel cell | 32, 64, 9, 3 |
| Per pixel: each step wrapping a kernel cell left of or above the region back into it, a width or height at a time, over the input it reads, the layer or the region, whichever is larger | 2 |

tiny-skia's anti-aliasing walks each edge four times a row. A span
narrower than a pixel does not advance the run search's start, so a row of
such spans searches every edge before each one, at the square of their
number. A fill may make such spans anywhere. A pen at most a pixel wide is
drawn as a hairline, without edges. A wider pen's spans are narrower than a
pixel only near its outline's corners, the tips of its joins and the ends
of its dashes. A miter reaches at most 89 half pens, because tiny-skia
bevels a turn within 1/4096 of reversing.

Edges that cross are moved past one another in tiny-skia's sorted edge list,
once per crossing pair. The plan gathers a path's edges on a grid of at
most 2^16 cells over its device box, without keeping a list of them. The
pairs sharing a cell bound the moves. When that bound passes about 16 ms,
and the path has at most 2^18 runs, the plan counts the pairs instead, in up
to 16 row strips. Straight edges spanning a strip cross where their order
along its top and bottom changes, or ties. Every other edge pairs with each
edge whose columns overlap its own, within a pixel. A walk counts 2^25 runs
at most.

A JPEG is charged for every start-of-scan marker in it, up to the 101 scans
zune-jpeg decodes. A WebP decode also writes the prefix codes, planes and
partition copies it holds besides its pixels; image-webp built a lossless
stream's codes at 0.25 to 0.28 ns a byte, over 7 to 91 MB of them. A render may take 2^26 of the 350 ns resvg took to fill a
small rectangle, about 23.5 s. Past that, it is refused as taking too long.
A walk may visit 2^22 nodes, stroke 2^22 segments and trace 2^25.

### Evidence

The survey was checked against 1,797 SVG documents found on a desktop
system, from icon themes, applications, games and documentation. A
counting allocator measured what roxmltree and usvg actually held for each,
with the same fonts. The survey priced none of them below what it held. The
median price was 9 times the measured peak, and the largest 128 times. With
the 16 MiB floor, every document opens; with a 4 MiB floor, 13 were refused,
and with 12 MiB, none. One document could not be rendered at its intrinsic
size, as before this change.

The time model was checked against 1,798 documents from the same system,
each priced and then rendered at its intrinsic size in the planned bands,
the best of three renders while other work ran. 1,796 rendered. One is not
UTF-8, and one is refused for memory: its blurred layers need bands taller
than fit. Every render was priced above what it took. Among the 73 renders
that took over 2 ms, the lowest ratio was 3.2, and the median across all
was 3.3. The highest price was 11.2 s, for a Krita symbol sheet that
rendered in 0.24 s. Rendered 2,048 pixels on the longer edge, 1,779 render
and 18 are refused for memory.

Each defect has a document that the plan accepted before this change and
now refuses, and the tests replay it against the old plan:

| Document | Before | Now |
| --- | --- | --- |
| 1,000 translucent groups, 2,048 pixels square | accepted; 16 s | priced at 86 s, refused |
| 1,000 uses of a 1,024 pixel PNG under 40 translucent groups | accepted; hours | refused |
| `feMerge` of 1,000 inputs, 1,024 pixels square | accepted; 22 s | priced at 48 s, refused |
| Four 1,024 pixel squares of five small blurs, 4,096 rows | accepted, in 14 bands | 15 s in two bands; priced at 32 s, refused |
| Lighting, displacement and arithmetic filters behind a large layer | panicked in a cut band | the same pixels as one pass |
| Three nested translucent groups down 8,000 rows | lost content | the same pixels as one pass |
| 100 uses of a 17 KB lossless WebP naming 1,300 groups of prefix codes, 4,096 pixels square | priced at 29 µs a decode; 7.9 s | priced at 46 ms a decode; 300 uses refused |

Plots stay within the budget. A 20,000 point waveform two pixels wide
rendered in 0.21 s and was priced at 4.8 s. A dashed grid of 400 lines
rendered in 0.07 s and was priced at 15 s.

### What remains

- `ENVELOPE` and `SHIFT` are measurements. A curve that strokes into more
  than four times the most found would be under-priced.
- Shaping may replace a character's glyph with another of the same face. The
  survey assumes the replacement is no more complex than the character's own
  glyph.
- Shaping is counted at the slowest font measured. A slower system font
  could shape for longer than counted.
- Because every character is counted at that font's rate, Latin text whose
  chunks shape more than about 500,000 characters across their spans is
  refused, although usvg would lay it out in about a second. Text that falls
  back to another script is counted for up to as many fallback faces as
  hold its characters, about 20 per script on the measured system.
- A text's outlines are counted as a path for every glyph, as colour
  glyphs would split them, although outline glyphs share one path a span:
  long text without positions, painted with a large pattern, may be
  refused although usvg holds a fraction of its price. A copy of a path
  shares its geometry in usvg, but the survey counts each copy's
  geometry again.
- kurbo's node counts are the most a search found, doubled. A curve that
  takes more than twice as many would be under-priced.
- Every curve along a path is counted as the worst found for its size, so
  smooth curves at large scales are refused although kurbo measures them
  quickly: 100 chunks along 100,000 smooth curves took 0.74 s at a scale of
  10^6 and are refused.
- usvg parses inherited values again for every element: a paint's
  `url(#id)` (2,000 paths inheriting a 1 MB id took 0.8 s) and lengths.
  The survey counts none of that time, which grows as elements times the
  value's length.
- Each shape painting with its caller's paint is priced with the
  heaviest such paint taken anywhere in the document, and what a `use` converts
  for its own paint is priced whole each time and counted as collected:
  documents mixing heavy context paint with many such shapes or `use`
  elements may be refused although usvg holds less.
- The survey prices usvg and resvg from outside. The Linux reader runs both
  in `lt-svg-worker` with an address-space limit and the supervised format
  deadlines. The reader charges the input snapshot and up to 16 MiB of shared
  output per publication. The whole mapping counts against the worker's
  address-space limit. The supervisor releases the arena's pages as it
  accepts the published rows. The worker takes a 256 MiB snapshot of system
  fonts, prioritizing the configured generic families and then sorting the
  remaining font files by path.
- The time constants were measured on one machine. A slower one may take
  longer than priced, by less than the margin they were rounded up by.
- The plan assumes two monotone curve pieces cross no more often than the
  curves they stand for.
- Dense synthetic drawings are priced well above their cost and some are
  refused: 1,000 clip paths or masks over 2,048 pixels square, which took 9
  to 11 s, and a grid of 234,000 round dots, which took 0.9 s.
- tiny-skia 0.11 rounds a negative layer offset a row low, so a layer drawn
  from above its canvas covers one more row at its bottom, repeating its
  last row. resvg pads other layers with transparent rows but not a
  filtered one. In the band that shows the bottom of a filter region
  starting in an earlier band, the row below the region repeats the
  region's last row unless that row is transparent. A single pass does the
  same for a region starting above the target.
- Bands change how edges are anti-aliased, not what is drawn. Rendered
  2,048 pixels on the longer edge, 96 of the 247 documents drawn in bands
  differ from one pass, 93 by more than two levels, in at most 0.21% of
  their pixels and by up to 112 levels of alpha. At 4,096, 1,365 of 1,755
  differ that much, by up to 155. Every such pixel at 2,048, and all but two
  nearly transparent ones at 4,096, has a neighbour that differs from it in
  one render or the other.

## Ledger rows

| Row | Status |
| --- | --- |
| `mode.PageContent.AnimatedStill` | P0, passing: animated GIF, APNG and animated WebP play on the host clock and release atlas frames on navigation or disable |
| `cfg.Image.Standard.IsAnimatedGifEnabled`, `IsAnimatedPngEnabled`, `IsAnimatedWebpEnabled` | P1, passing: native settings, NeeView import, Settings -> View toggles, live reader playback control and OS reduced motion |
| `cfg.Image.Svg.IsEnabled` | P1, passing: native setting, NeeView import, Settings -> View toggle, provider registration gate, and zoomed sharp re-render |
| `cfg.Image.Svg.SupportFileTypes` | P1, pending: `.svg` works by default; user-edited `FileTypeCollection` lists wait on #6 |

The evidence backing them is `lt-image` `animated::tests::*` and
`svg::tests::*`, `lt-format-host` `tests/integration/animation.rs`, `lt-settings`
`animation_switches_are_native_and_import_as_neeview_wrote_them`,
`native_animation_switches_are_sparse_and_nest_under_image` and
`image_svg_is_enabled_round_trips_and_imports_from_neeview`, `lt-ui`
`reader::animation::tests::*` and `reader::vector::tests::*`, and `lt-app`
`an_svg_page_is_charged_its_open_credit_and_renders_at_its_size` and
`animated_fixtures_open_with_playback_and_svg_renders_sharply_when_enabled`.

## Follow-ups

- Implement and verify confined SVG workers on macOS and Windows ([#281](https://github.com/poipoi300/leafturn/issues/281)).
- Check `acTL`/`fcTL` CRCs in `lt-image`'s APNG scan (#288).
- Support animated playback in continuous strip mode and add a dedicated
  play/pause command for animated stills.
- Tiled vector rendering beyond the 16,384 px / 64 MiB single-frame cap.
- Fix tiny-skia's rounding of negative offsets upstream, then drop the
  repeated row from the tall filter test.
