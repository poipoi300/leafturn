//! What usvg 0.46 builds from a document, priced before it runs.
//!
//! Conversion multiplies a document. A `use` copies what it names, and usvg
//! parses the copy's attributes and CSS again. A marker copies its content
//! at every vertex of every shape that names it. A gradient or pattern in
//! object bounding box units is copied for each shape it paints, a
//! pattern's whole content with it, and clip paths, masks and filters in
//! those units are converted again for each element they serve. An arc
//! becomes more curves the larger it is (`shapes`). Conversion also follows
//! each reference before caching it and breaks only cycles of one or two
//! links, so a longer cycle recurses until the stack overflows, whatever
//! its size.
//!
//! usvg strokes every stroked path to measure it, and strokes it again in
//! absolute coordinates when its transform rotates or skews, holding the
//! outline while it measures; how large that outline grows depends on the
//! exact geometry (`stroke`). It draws text with the system's faces, each
//! glyph's outline copied into its span's path (`fonts`).
//!
//! The survey reads the document as conversion does: presentation
//! attributes, then the document's CSS in usvg's order, then `style`
//! attributes, with `fill`, `stroke`, the markers, the stroke's width,
//! joins and caps, the font's size and family, spacing and writing mode
//! inherited, through `use` too, and bounds on each element's absolute
//! transform and on where text lays its glyphs out. It prices every
//! copy at the measured cost of an element, its further attributes and the
//! declarations usvg copies onto it, its geometry, glyphs and embedded
//! data; the style sheet as simplecss builds it (`css`); the glyph cache and
//! shaping; and the largest outline usvg strokes, counted by stroking the
//! same geometry a segment at a time where the survey can rebuild it, and
//! bounded where it cannot. It refuses a document whose conversion outgrows
//! its budget or the nesting limit as soon as the count passes them, any
//! reference cycle, an arc of too many curves, a stroke beyond what can be
//! counted or bounded, and a cascade whose selector matching or a stroke
//! count that would take too long.
//!
//! It reads the XML as usvg's tree keeps it (`tree`): the elements usvg
//! knows, their attributes in the namespaces usvg copies, and ids resolved
//! as usvg resolves each kind of link, so a decoy with the same id, or one
//! usvg drops, cannot stand in for what conversion copies. It refuses a
//! template chain usvg would follow forever. It lays text out as usvg
//! collects it (`text`), with the text each `tref` copies, and counts the
//! time shaping takes: every span shapes its whole chunk, again for each
//! face it falls back to. That time is counted for every copy conversion
//! makes, as the bytes are, and refused past its limit.

use std::borrow::Cow;
use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::rc::Rc;
use std::str::FromStr;
use std::sync::Arc;

use lt_format_api::{Limit, ProviderError};
use resvg::usvg::fontdb::{Database, ID};
use resvg::usvg::roxmltree::{Document, Node, NodeId};
use simplecss::{AttributeOperator, DeclarationTokenizer, Element, PseudoClass, StyleSheet};
use svgtypes::{
    AspectRatio, FilterValue, FilterValueListParser, FontShorthand, FuncIRI, Length,
    LengthListParser, LengthUnit, NumberListParser, Paint, Transform as Matrix, ViewBox,
};
use ttf_parser::GlyphId;

use super::css;
use super::fonts::{Glyph, Glyphs, Listed};
use super::stroke::{self, Pen, Place, STROKE_BYTES, VERB_BYTES};

mod fixes;
mod preflight;
mod regions;
mod shapes;
mod text;
mod tree;

use shapes::Shape;
use text::{Accuracy, Course, Laid};
use tree::Tree;

/// Bytes a converted element holds with up to [`COVERED_ATTRIBUTES`]
/// attributes and the geometry of a basic shape, in usvg's document tree
/// and the render tree together; at most 924 measured.
const ELEMENT_BYTES: u64 = 1024;
/// Attributes [`ELEMENT_BYTES`] covers.
const COVERED_ATTRIBUTES: u64 = 4;
/// Bytes each further attribute holds in usvg's document tree; 37 measured.
const ATTRIBUTE_BYTES: u64 = 48;
/// Bytes a CSS or `style` declaration holds beside its value, which usvg
/// copies onto every element the declaration applies to; 41 measured.
const DECLARATION_BYTES: u64 = 64;
/// Declarations usvg writes for one `font` shorthand.
const FONT_DECLARATIONS: u64 = 18;
/// Bytes a point of path or polyline geometry holds once converted, with
/// its verb and the builder's spare capacity; 12 measured.
const POINT_BYTES: u64 = 20;
/// Bytes each byte of a `data:` URL holds once decoded, spare capacity
/// included; 1.5 measured.
const DATA_BYTES: u64 = 2;
/// Bytes a gradient stop holds wherever a gradient is copied.
const STOP_BYTES: u64 = 64;
/// Bytes a character holds while laid out and shaped besides its glyph's
/// outline: its cluster, positioned glyph and shaping buffers.
const CLUSTER_BYTES: u64 = 1024;
/// Bytes a segment of a glyph's outline holds in its span's path or in the
/// glyph cache, a builder's spare capacity included.
const OUTLINE_SEGMENT_BYTES: u64 = 64;
/// Bytes usvg's glyph cache holds per glyph besides its outline.
const GLYPH_BYTES: u64 = 512;
/// Bytes shaping holds while it runs: rustybuzz's plan for one font, about
/// 1 MiB measured for Tibetan.
const SHAPING_BYTES: u64 = 2 << 20;
/// Bytes a text element holds besides its characters; about 3 KiB measured.
const TEXT_BYTES: u64 = 4096;
/// Bytes each name of a span's parsed `font-family` list holds besides its
/// text; 24 measured.
const NAME_BYTES: u64 = 32;
/// Bytes an `id` holds besides its text: usvg's link to it and its entry
/// in the lookup usvg builds while parsing.
const ID_BYTES: u64 = 128;
/// Bytes usvg holds for any document; 2 KiB measured for an empty one.
const DOCUMENT_BYTES: u64 = 64 << 10;
/// How far a glyph's advance may carry the next one, in font sizes.
const ADVANCE_REACH: f32 = 2.0;
/// usvg's font size before a document sets one.
const DEFAULT_FONT_SIZE: f32 = 12.0;
/// The deepest conversion may nest, each reference it follows counting as a
/// level. usvg allows as much element nesting.
pub(super) const MAX_DEPTH: usize = 1024;
/// Element tests the CSS cascade may make, a bound on usvg's work and the
/// survey's.
const MAX_MATCHES: u64 = 1 << 26;
/// Segments the survey may stroke to count outlines, a bound on its work.
const MAX_STROKED: u64 = 1 << 22;
/// Nanoseconds conversion may spend laying text out and stroking paths to
/// measure them, with the survey's own reading of fonts.
const MAX_NANOS: u64 = 1 << 33;
/// Nanoseconds tiny-skia takes per verb of an outline it strokes: 100
/// measured for wide curves, 8 to 19 for lines.
const STROKE_NANOS: u64 = 128;
/// Bytes usvg keeps of each value of a dash list in each copy of a stroke:
/// an odd list twice over, an even one in a vector grown up to twice its
/// length.
const DASH_VALUE_BYTES: u64 = 8;
/// Nanoseconds usvg takes per byte of a dash list to parse it for a
/// stroke: 10.3 measured for `1 1 1 …`, 2,000 paths each parsing 200,000
/// bytes in 4.13 s.
const DASH_TEXT_NANOS: u64 = 16;
/// Nanoseconds usvg and the survey take, together, per byte simplecss
/// scans to place an error: a `style` of 16,000 unitless numbers, each
/// failing to read a unit, scans 512 MB and took 3.7 to 4.3 s in a debug
/// build, so an optimised one stays well inside.
const SCAN_NANOS: u64 = 8;
/// Nanoseconds usvg and the survey take per byte of a text element's
/// position lists to parse them, as for a dash list.
const LIST_TEXT_NANOS: u64 = 16;
/// What usvg's tree holds for a text node beside its text, which it holds
/// twice over: a copy of 64 KiB of text held 1.06 times its length, and
/// one of 1 byte 75 bytes, in a debug build.
const TEXT_NODE_BYTES: u64 = 128;
/// Nanoseconds usvg takes per byte of a span's id to copy and hash it into
/// its links, which it does for every copy of the span: 6,000 copies of a
/// 2 MB id took 22.2 s in a debug build, 1.8 ns a byte.
const LINK_NANOS: u64 = 4;
/// What usvg holds for each filter function it builds an element: the
/// filter with its generated id, its one primitive with its result name,
/// and a component transfer's tables. 30 copies of an element with 1,000
/// `invert()` held 13.0 MB, 432 bytes each.
const FILTER_FUNCTION_BYTES: u64 = 512;
/// The filter primitives usvg converts; it skips any other child of a
/// filter.
const PRIMITIVES: [&str; 17] = [
    "feBlend",
    "feColorMatrix",
    "feComponentTransfer",
    "feComposite",
    "feConvolveMatrix",
    "feDiffuseLighting",
    "feDisplacementMap",
    "feDropShadow",
    "feFlood",
    "feGaussianBlur",
    "feImage",
    "feMerge",
    "feMorphology",
    "feOffset",
    "feSpecularLighting",
    "feTile",
    "feTurbulence",
];
/// Bytes of two names compared for each nanosecond, as `memcmp` runs.
const COMPARED_BYTES_PER_NANO: u64 = 8;
/// Bytes of a filter list's slot for each filter it holds, a pointer.
const LIST_SLOT_BYTES: u64 = 8;
/// Nanoseconds usvg takes to build each filter function, beside collecting
/// it.
const FILTER_FUNCTION_NANOS: u64 = 1024;
/// Bytes of a result name usvg generates for a filter primitive without
/// one, `result` and a number.
const RESULT_NAME_BYTES: u64 = 16;
/// Bytes of a clip path usvg makes for a viewport, a marker or a sliced
/// image: the clip path, its group, the rectangle it holds and its id.
const CLIP_BYTES: u64 = 1024;
/// Nanoseconds usvg takes to compare two clip paths, masks or filters as
/// it collects them: 120,000 filter functions took 14.1 s in a debug
/// build, 2 ns a pair.
const COLLECT_PAIR_NANOS: u64 = 2;
/// The shortest id [`Survey::link`] keeps by its slice: as many entries
/// as the document holds of these at most, an eighth of its bytes in all.
const LINKED_ID: usize = 256;
/// Nanoseconds usvg takes for each name in an element's filter list, to
/// look it up and convert the filter it names: 200 copies of an element
/// naming an empty filter 20,000 times took 3.4 s in a debug build, 850 ns
/// a name.
const FILTER_REF_NANOS: u64 = 1024;
/// Nanoseconds usvg takes to visit a node of the XML while it searches
/// what a `use` names: 2,900 uses of 80,000 comments took 3.2 s in a debug
/// build, 14 ns a node.
pub(super) const SEARCH_NANOS: u64 = 16;
/// Nanoseconds usvg takes per byte of the link of a `use` to resolve it,
/// whenever it parses the `use` or finds it in that search: 5,000 searches
/// past a 2 MB link took 64.5 s in a debug build, 6.4 ns a byte, and 1,000
/// copies of a `use` with a 1 MB link that names nothing 7.2 s.
pub(super) const HREF_NANOS: u64 = 8;
/// Nanoseconds usvg takes per attribute of an element each time it parses
/// it, reading each in turn, and again for each of the two names a `use`
/// looks its link up by.
pub(super) const ATTRIBUTE_NANOS: u64 = 8;
/// Bytes of an attribute's value, or attributes, a selector reads in one
/// test of the cascade's: 1,000 copies of a 1 MB class tested by ten rules
/// took 9.4 s in a debug build, 9.4 ns a byte against 128 ns a test.
const SELECTOR_BYTES: u64 = 8;

/// Nanoseconds usvg takes per level of its tree above an element, each
/// time it converts it, to look up the properties it inherits, each
/// through every ancestor: 2,000 rects 900 groups deep took 0.41 s more
/// than one group deep in a debug build, 230 ns a level.
const ELEMENT_WALK_NANOS: u64 = 256;
/// Nanoseconds usvg takes per level of its tree above an element for each
/// length in `em` or `ex` it resolves there, finding the font size through
/// every ancestor: 47 ns measured for each value of a dash list, 42 for a
/// text position.
const EM_WALK_NANOS: u64 = 128;
/// Nanoseconds usvg takes per level of its tree above an element for each
/// attribute declared `inherit` while it builds the tree, looking through
/// every ancestor for the value: 18 measured.
const INHERIT_WALK_NANOS: u64 = 32;
/// Stops of a gradient moved for each nanosecond as usvg removes one of
/// three with equal offsets from the middle: 8,000 such stops took 3 ms to
/// convert, 0.05 ns a stop moved.
const STOP_MOVES_PER_NANO: u64 = 4;

/// Copies of a span's stroke usvg keeps: the span's, its laid-out span's
/// and its path's, and two of each of three text decorations' strokes.
const SPAN_STROKES: u64 = 9;
/// Nanoseconds a level of usvg's tree takes for each text node of a text
/// element: it resolves the node's span's font, paints, decorations,
/// spacing and baseline, each through every ancestor, some 30 walks, about
/// 1.2 µs a level measured.
const TEXT_NODE_WALK_NANOS: u64 = 1024;
/// Bytes of the span usvg makes of each piece of a text node, 808 measured.
const SPAN_BYTES: u64 = 1024;
/// The sizes, in user units, a marker's view box is fitted into that lie
/// far within `f32` at either end: 2^-120 to 2^120.
const MARKER_SIZES: (f64, f64) = (7.52e-37, 1.329e36);
/// Bytes of each baseline shift a span lists; the list grows by doubling
/// from four.
const SHIFT_BYTES: u64 = 8;
/// Strokes usvg resolves for each span: its own and three decorations'.
const SPAN_RESOLVES: u64 = 4;

const SVG_NS: &str = "http://www.w3.org/2000/svg";
const XLINK_NS: &str = "http://www.w3.org/1999/xlink";

/// The properties the survey cascades, in the order of [`Declared`]. The
/// eight whose `url(#id)` conversion follows come first, the first five of
/// them inherited; all but the transform, the baseline shift, the overflow
/// and the text decoration after them are inherited too.
const PROPERTIES: [&str; 21] = [
    "fill",
    "stroke",
    "marker-start",
    "marker-mid",
    "marker-end",
    "clip-path",
    "mask",
    "filter",
    "stroke-width",
    "font-size",
    "stroke-linejoin",
    "stroke-linecap",
    "font-family",
    "transform",
    "letter-spacing",
    "word-spacing",
    "writing-mode",
    "baseline-shift",
    "stroke-dasharray",
    "overflow",
    "text-decoration",
];
// Each property's index is a bit of the `u32` masks and a `u8` slot.
const _: () = assert!(PROPERTIES.len() <= 32);

/// The slot a property's index takes in a kept cascade.
fn slot(index: usize) -> u8 {
    u8::try_from(index).expect("property indices are under 32")
}
const FILL: usize = 0;
const STROKE: usize = 1;
const CLIP_PATH: usize = 5;
const MASK: usize = 6;
const FILTER: usize = 7;
const MARKER_START: usize = 2;
const MARKER_MID: usize = 3;
const MARKER_END: usize = 4;
const STROKE_WIDTH: usize = 8;
const FONT_SIZE: usize = 9;
const LINE_JOIN: usize = 10;
const LINE_CAP: usize = 11;
const FONT_FAMILY: usize = 12;
const TRANSFORM: usize = 13;
const LETTER_SPACING: usize = 14;
const WORD_SPACING: usize = 15;
const WRITING_MODE: usize = 16;
const BASELINE_SHIFT: usize = 17;
const STROKE_DASHARRAY: usize = 18;
const OVERFLOW: usize = 19;
const TEXT_DECORATION: usize = 20;

/// What `context-fill` and `context-stroke` stand for in
/// [`Inherited::refs`] until resolved where something paints with them,
/// by [`Inherited::context`].
static CONTEXT_FILL: &str = "\0context-fill";
static CONTEXT_STROKE: &str = "\0context-stroke";
/// What they resolve to within a marker: the marked shape's fill and
/// stroke.
static MARKED_FILL: &str = "\0marked-fill";
static MARKED_STROKE: &str = "\0marked-stroke";
/// What they resolve to within a mask, pattern or filter, and what an
/// `feImage` converts: the paints of what converts the resource, which
/// usvg hands it with the rest of its state.
static CALLER_FILL: &str = "\0caller-fill";
static CALLER_STROKE: &str = "\0caller-stroke";

/// The slot of [`Counts`] that counts the shapes painted with `id`, when
/// it stands for the paint of a marked shape or of a resource's caller.
fn symbolic(id: Spelled) -> Option<usize> {
    [
        (MARKED_FILL, MARKED_FILLS),
        (MARKED_STROKE, MARKED_STROKES),
        (CALLER_FILL, CALLER_FILLS),
        (CALLER_STROKE, CALLER_STROKES),
    ]
    .into_iter()
    .find(|&(stands, _)| id.0 == stands)
    .map(|(_, slot)| slot)
}

/// What the paint `id` an element holds names, where `inherited` gives
/// what `context-fill` and `context-stroke` resolve to.
fn resolve_paint<'a>(inherited: &Inherited<'a>, id: Spelled<'a>) -> Option<Spelled<'a>> {
    if id.0 == CONTEXT_FILL {
        inherited.context[0]
    } else if id.0 == CONTEXT_STROKE {
        inherited.context[1]
    } else {
        Some(id)
    }
}

/// Elements whose fill and stroke conversion resolves.
const PAINTED: [&str; 10] = [
    "path", "rect", "circle", "ellipse", "line", "polyline", "polygon", "text", "tspan", "textPath",
];
/// Elements that take markers.
const MARKABLE: [&str; 7] = [
    "rect", "circle", "ellipse", "line", "polyline", "polygon", "path",
];
/// Elements whose text a `text` element draws.
const TEXTUAL: [&str; 5] = ["text", "tspan", "textPath", "a", "tref"];
/// Elements converted where they are referenced, never in place.
const RESOURCES: [&str; 7] = [
    "clipPath",
    "filter",
    "linearGradient",
    "marker",
    "mask",
    "pattern",
    "radialGradient",
];

/// One declared value and whether it was `!important`.
#[derive(Clone, Copy, Debug)]
struct Value<'a> {
    text: &'a str,
    important: bool,
}

/// The cascaded values of [`PROPERTIES`] on one element.
type Declared<'a> = [Option<Value<'a>>; PROPERTIES.len()];

/// The properties usvg resolves `inherit` for from the parent alone, not
/// the nearest ancestor that holds one, by their place in
/// [`Inherited::local`].
const LOCAL: [usize; 5] = [CLIP_PATH, MASK, FILTER, BASELINE_SHIFT, OVERFLOW];
/// The place of `baseline-shift`, and of `overflow`, in [`Inherited::local`].
const BASELINE_SLOT: usize = 3;
const OVERFLOW_SLOT: usize = 4;

/// Inherited lengths usvg resolves where an element holds them, against
/// its own font size or its parent's, so that a copy an `inherit` makes of
/// a relative one resolves again, by their place in [`Inherited::raw`].
const RAW: [usize; 4] = [FONT_SIZE, STROKE_WIDTH, LETTER_SPACING, WORD_SPACING];

/// Whether usvg resolves `inherit` for a property from the nearest ancestor
/// that holds it: every one but those [`LOCAL`], and `transform`,
/// `overflow` and `text-decoration`, which the survey reads where it
/// needs them.
const fn inheritable(index: usize) -> bool {
    !matches!(
        index,
        CLIP_PATH | MASK | FILTER | BASELINE_SHIFT | TRANSFORM | OVERFLOW | TEXT_DECORATION
    )
}

/// What the ancestor an `inherit` resolves to holds of a property: none,
/// or a value, `!important` or not, whose importance the copy keeps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Ancestry {
    None,
    Plain,
    Important,
}

/// What a property holds on an element once usvg's parse has cascaded it.
#[derive(Clone, Copy, Debug)]
enum Outcome<'a> {
    /// Nothing, so that a child's `inherit` passes it by.
    Absent,
    /// A value of its own.
    Fixed(Value<'a>),
    /// A copy of the ancestor's, `!important` as that was.
    Ancestor,
    /// The default usvg puts in for an `inherit` with no ancestor to copy:
    /// what an element holds that declares nothing, never `!important`.
    Fallback,
}

impl Outcome<'_> {
    /// Whether a later declaration leaves it in place.
    fn important(self, ancestry: Ancestry) -> bool {
        match self {
            Outcome::Fixed(value) => value.important,
            Outcome::Ancestor => ancestry == Ancestry::Important,
            Outcome::Absent | Outcome::Fallback => false,
        }
    }
}

/// One declaration the cascade applies to a property, by its index, and
/// whether it is an attribute, which only the first of a name sets.
#[derive(Clone, Copy)]
struct Declaration<'a> {
    index: usize,
    value: Value<'a>,
    attribute: bool,
}

/// What usvg's parse makes of `declarations` in order, for each property,
/// where the ancestor an `inherit` copies holds `ancestry`.
fn settle<'a>(
    declarations: &[Declaration<'a>],
    ancestry: Ancestry,
) -> [Outcome<'a>; PROPERTIES.len()] {
    let mut settled = [Outcome::Absent; PROPERTIES.len()];
    for declaration in declarations {
        let slot = &mut settled[declaration.index];
        let new = if declaration.value.text == "inherit" && declaration.index != TRANSFORM {
            match ancestry {
                Ancestry::Plain | Ancestry::Important => Outcome::Ancestor,
                // usvg has no default family, and adds nothing.
                Ancestry::None if declaration.index == FONT_FAMILY => continue,
                Ancestry::None => Outcome::Fallback,
            }
        } else {
            Outcome::Fixed(declaration.value)
        };
        let replaces = if declaration.attribute {
            matches!(slot, Outcome::Absent)
        } else {
            !slot.important(ancestry)
        };
        if replaces {
            *slot = new;
        }
    }
    settled
}

/// Text of the document or its style sheets, compared and hashed by where
/// it lies rather than by what it says. Every element inherits the same
/// `font-family` value or id, which may be megabytes long, so keying by
/// the text would read it again for every element. The survey keeps one
/// spelling of each text ([`Survey::spelling`]), so equal texts are the
/// same slice and compare equal.
#[derive(Clone, Copy, Debug)]
struct Spelled<'a>(&'a str);

impl PartialEq for Spelled<'_> {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self.0, other.0)
    }
}

impl Eq for Spelled<'_> {}

impl Hash for Spelled<'_> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        std::ptr::hash(self.0, state);
    }
}

/// What an element inherits that conversion prices.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Inherited<'a> {
    /// The ids its fill, stroke and markers name; a fill or stroke of
    /// `context-fill` or `context-stroke` as [`CONTEXT_FILL`] or
    /// [`CONTEXT_STROKE`].
    refs: [Option<Spelled<'a>>; 5],
    /// What `context-fill` and `context-stroke` resolve to within it: the
    /// fill and stroke of the `use` copying it, or within a marker
    /// [`MARKED_FILL`] and [`MARKED_STROKE`]; none elsewhere.
    context: [Option<Spelled<'a>>; 2],
    /// By bit, the properties its nearest ancestor holding one holds, of
    /// those [`inheritable`], and of those, the ones it holds
    /// `!important`, which an `inherit` copies.
    present: u32,
    important: u32,
    /// Its parent's own values of the properties [`LOCAL`], with whether
    /// each is `!important`, which an `inherit` copies.
    local: [Option<(Spelled<'a>, bool)>; 5],
    /// The values of the lengths [`RAW`] as its nearest ancestor holding
    /// each wrote it, which an `inherit` copies to resolve again.
    raw: [Option<Spelled<'a>>; 4],
    /// Whether its stroke paints.
    stroked: bool,
    /// The bits of its stroke width and font size in user units, so the
    /// context can key a map.
    width: u32,
    font: u32,
    /// Whether the stroke width reads exactly as usvg's.
    exact_width: bool,
    /// Whether its stroke's joins, and its caps, are round.
    round_joins: bool,
    round_caps: bool,
    /// Its `font-family` value.
    family: Option<Spelled<'a>>,
    /// Whether it lies in a clip path, where usvg strokes nothing.
    clipped: bool,
    /// The values and bytes of the longest `stroke-dasharray` it or an
    /// ancestor declares, which usvg parses again for every stroke and keeps
    /// a copy of in each.
    dashes: u32,
    dash_text: u32,
    /// Whether usvg may scale it beyond what `scale` bounds: in a marker,
    /// placed by the marked shape's stroke and view box; in a mask whose
    /// content is sized to the masked element; or in a pattern, fitted to
    /// its view box.
    unbounded: bool,
    /// Bounds on its absolute transform: whether it may rotate or skew,
    /// how much it may scale and how far it may move, as bits.
    skewed: bool,
    scale: u32,
    shift: u32,
    /// The size a `use` gives the symbol or `svg` it names, as bits; zero
    /// when it gives none.
    size: [u32; 2],
    /// What the nearest `use` naming an `svg` above it gives every `svg`
    /// within, which usvg keeps.
    sizing: Sizing,
    /// The most a percentage may resolve against within it beyond the
    /// largest viewport the XML states, as bits: the viewports of the
    /// nested `svg` and `symbol` elements above it, sized as usvg sizes
    /// them, and of what converts a resource for it.
    percent: u32,
    /// The least a percentage may resolve against within it, as bits: the
    /// smaller side of the innermost viewport whose size is known from
    /// below, zero where none is.
    least: u32,
    /// The values of the dash list of the stroke `context-stroke` stands
    /// for, which every state usvg clones for what it converts within
    /// holds a copy of.
    context_dashes: u32,
    /// The lengths in `em` or `ex` of the longest dash list it or an
    /// ancestor declares, each resolved through every ancestor.
    dash_em: u32,
    /// Its letter and word spacing, as bits.
    letter: u32,
    word: u32,
    /// Whether text lays its glyphs out top to bottom.
    vertical: bool,
    /// Whether it lies in a `text` element, and where that lays its glyphs
    /// out ([`Survey::layout`]): how far from the origin, as bits, and
    /// whether rotated or stretched rather than only moved.
    text: bool,
    reach: u32,
    rotated: bool,
    stretched: bool,
    /// Each of underline, overline and line-through, as a bit, that the
    /// element or any ancestor names, as usvg looks for a span's
    /// decorations through every ancestor its tree places it in.
    decorations: u8,
    /// The elements from it up to its `text` element, that one left out,
    /// that hold a baseline shift: usvg lists each element's in every span
    /// it makes of its text.
    shift_list: u32,
}

/// The width or height a `use` naming an `svg` gives it, which usvg keeps
/// for every `svg` within until another such `use`: whether it gives
/// either, and each as bits, zero where it gives none.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
struct Sizing {
    given: bool,
    size: [u32; 2],
}

/// What a resource's price depends on of the state usvg converts it with:
/// the size a `use` gives the `svg` elements within, the dash list a clone
/// of the state holds for `context-stroke`, and the viewport percentages
/// resolve against, as bits.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
struct Conditions {
    sizing: Sizing,
    context_dashes: u32,
    percent: u32,
}

impl Default for Inherited<'_> {
    fn default() -> Self {
        Self {
            refs: [None; 5],
            context: [None; 2],
            present: 0,
            important: 0,
            local: [None; 5],
            raw: [None; 4],
            stroked: false,
            width: 1f32.to_bits(),
            font: DEFAULT_FONT_SIZE.to_bits(),
            exact_width: true,
            round_joins: false,
            round_caps: false,
            family: None,
            clipped: false,
            dashes: 0,
            dash_text: 0,
            unbounded: false,
            skewed: false,
            scale: 1f32.to_bits(),
            shift: 0f32.to_bits(),
            size: [0; 2],
            sizing: Sizing::default(),
            percent: 0,
            least: 0,
            context_dashes: 0,
            dash_em: 0,
            letter: 0,
            word: 0,
            vertical: false,
            text: false,
            reach: 0,
            rotated: false,
            stretched: false,
            decorations: 0,
            shift_list: 0,
        }
    }
}

/// Bounds on an absolute transform: whether it may rotate or skew, the
/// most it may scale a distance, and the farthest it may move the origin.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Bound {
    skewed: bool,
    scale: f32,
    shift: f32,
}

impl Bound {
    fn of(inherited: &Inherited) -> Self {
        Self {
            skewed: inherited.skewed,
            scale: f32::from_bits(inherited.scale),
            shift: f32::from_bits(inherited.shift),
        }
    }

    fn store(self, inherited: &mut Inherited) {
        inherited.skewed = self.skewed;
        inherited.scale = self.scale.to_bits();
        inherited.shift = self.shift.to_bits();
    }

    /// This transform followed by `matrix`, as usvg concatenates a child's.
    /// Distances are the larger of their two coordinates, as `stroke`
    /// measures them, so a matrix scales one by at most its largest row sum.
    fn then(self, matrix: Matrix) -> Self {
        let norm = (matrix.a.abs() + matrix.c.abs()).max(matrix.b.abs() + matrix.d.abs());
        Self {
            skewed: self.skewed || matrix.b != 0.0 || matrix.c != 0.0,
            scale: self.scale * narrow(norm),
            shift: self.shift + self.scale * narrow(matrix.e.abs().max(matrix.f.abs())),
        }
    }

    /// This transform followed by `matrix` again, as usvg 0.46 applies a
    /// `use` element's own transform once more, and a nested `svg`
    /// element's twice more, when it computes absolute transforms, though
    /// not on every path: so it is never counted as shrinking.
    fn again(self, matrix: Matrix) -> Self {
        let then = self.then(matrix);
        Self {
            scale: then.scale.max(self.scale),
            ..then
        }
    }

    /// This transform followed by a move of at most `distance`.
    fn moved(self, distance: f32) -> Self {
        Self {
            shift: self.shift + self.scale * distance.abs(),
            ..self
        }
    }

    /// This transform followed by a scale of at most `factor`.
    fn scaled(self, factor: f32) -> Self {
        Self {
            scale: self.scale * factor.abs(),
            ..self
        }
    }

    /// The bound rounded up to powers of two, so few distinct ones arise.
    fn coarse(self) -> Self {
        Self {
            skewed: self.skewed,
            scale: coarse(self.scale),
            shift: coarse(self.shift),
        }
    }

    fn place(self) -> Place {
        Place::Bounded {
            scale: self.scale,
            shift: self.shift,
        }
    }
}

/// An element's cascade and what cascading it costs.
#[derive(Clone, Copy)]
struct Cascade<'a> {
    /// The values where no ancestor holds the properties an `inherit`
    /// would copy.
    declared: Declared<'a>,
    /// By bit, the properties an `inherit` is declared for, whose values
    /// [`Survey::outcomes`] holds for each ancestry.
    inherits: u32,
    /// Bytes of the declarations usvg copies onto the element.
    copies: u64,
    /// Element tests matching the style sheet makes, each time usvg parses
    /// the element.
    work: u64,
    /// Declarations of a length in `em` or `ex`, which usvg resolves
    /// through every ancestor, and of `inherit`, which usvg looks up
    /// through every ancestor as it builds its tree.
    em: u32,
    inherit_walks: u32,
}

/// An element's cascade as the survey keeps it: the values it declares, by
/// property, and the values each `inherit` takes for each [`Ancestry`], by
/// property, but for those an `inherit` nothing replaces takes.
struct Kept<'a> {
    declared: Box<[(u8, Value<'a>)]>,
    outcomes: Box<[(u8, [Outcome<'a>; 3])]>,
    /// By bit, the properties whose `inherit` nothing replaces.
    plain_inherits: u32,
    inherits: u32,
    copies: u64,
    work: u64,
    em: u32,
    inherit_walks: u32,
}

impl<'a> Kept<'a> {
    fn cascade(&self) -> Cascade<'a> {
        let mut declared = [None; PROPERTIES.len()];
        for &(index, value) in &self.declared {
            declared[usize::from(index)] = Some(value);
        }
        Cascade {
            declared,
            inherits: self.inherits,
            copies: self.copies,
            work: self.work,
            em: self.em,
            inherit_walks: self.inherit_walks,
        }
    }

    /// Bytes it holds in the table, its entry's and its lists'.
    fn bytes(&self) -> u64 {
        (size_of::<(NodeId, Self)>() + size_of_val(&*self.declared) + size_of_val(&*self.outcomes))
            as u64
    }
}

/// What an `inherit` that nothing replaces takes for property `index`, for
/// each [`Ancestry`]: the default without an ancestor, which usvg leaves
/// out for a font family, else the ancestor's.
fn plain_inherit<'a>(index: usize) -> [Outcome<'a>; 3] {
    let alone = if index == FONT_FAMILY {
        Outcome::Absent
    } else {
        Outcome::Fallback
    };
    [alone, Outcome::Ancestor, Outcome::Ancestor]
}

/// Whether `taken` is what an `inherit` that nothing replaces takes for
/// property `index`.
fn is_plain_inherit(index: usize, taken: &[Outcome; 3]) -> bool {
    let plain = plain_inherit(index);
    taken.iter().zip(&plain).all(|pair| {
        matches!(
            pair,
            (Outcome::Absent, Outcome::Absent)
                | (Outcome::Fallback, Outcome::Fallback)
                | (Outcome::Ancestor, Outcome::Ancestor)
        )
    })
}

/// What one referenced resource costs each time conversion copies it.
#[derive(Clone, Copy, Default)]
struct Resource {
    bytes: u64,
    /// Nanoseconds converting it takes.
    nanos: u64,
    /// For a list of references, the clip paths, masks or filters it
    /// builds itself.
    built: u64,
    /// What converting it once builds that usvg collects, within it too.
    counts: Counts,
    /// The most converting it holds at once beyond its bytes, only while
    /// it converts: see [`Survey::pending`].
    transient: u64,
    /// For a list of references, the nanoseconds its filter functions take
    /// for each level of usvg's tree above the element converting it,
    /// counted at every conversion.
    per_level: u64,
}

/// What one `use` or `feImage` target costs each time usvg copies it: its
/// bytes, the element tests parsing the copy makes, the nanoseconds
/// converting it takes, what that builds that usvg collects, and the most
/// it holds only while it converts.
#[derive(Clone, Copy)]
struct Instance {
    bytes: u64,
    work: u64,
    nanos: u64,
    counts: Counts,
    transient: u64,
    /// The level of usvg's tree it was priced under, and the nanoseconds
    /// it counts for each level above what it converts, counted again
    /// for each level deeper it is copied.
    level: u64,
    per_level: u64,
}

/// The kinds of [`Collected`].
const KINDS: usize = 6;
/// The slots of [`Counts`]: two for each kind, then the shapes within a
/// marker painted with the marked shape's fill, and with its stroke, then
/// those within a resource painted with the fill and the stroke of what
/// converts it, then those of them resolved to a paint.
const COUNTS: usize = 2 * KINDS + 5;
const MARKED_FILLS: usize = 2 * KINDS;
const MARKED_STROKES: usize = 2 * KINDS + 1;
const CALLER_FILLS: usize = 2 * KINDS + 2;
const CALLER_STROKES: usize = 2 * KINDS + 3;
const DEFERRED: usize = 2 * KINDS + 4;

/// Of each kind usvg collects once its tree is built, by [`Collected`]:
/// how many distinct ones conversion builds, then how many times its tree
/// holds one, each a visit that compares it with those collected; then
/// the shapes within a marker painted with the marked shape's fill and
/// stroke, each of which takes a copy of that paint in every copy of the
/// marker; then those within a resource painted with the fill and stroke
/// of what converts it, priced where it does; then the copies of such
/// shapes resolved there, each priced once the walk ends at the heaviest
/// paint any took ([`Survey::captured`]).
type Counts = [u64; COUNTS];

/// What a shape's fill or stroke costs each copy of a marker's shape that
/// paints with it: nothing, a paint's bytes with what it builds that usvg
/// collects, or the slot of [`Counts`] its paint stands for.
#[derive(Clone, Copy)]
enum PaintCost {
    None,
    Paint(u64, Counts),
    Standing(usize),
}

/// The paint server kind usvg collects `node` as, if it is one.
fn server_kind(node: Node) -> Option<Collected> {
    match node.tag_name().name() {
        "linearGradient" => Some(Collected::Linear),
        "radialGradient" => Some(Collected::Radial),
        "pattern" => Some(Collected::Pattern),
        _ => None,
    }
}

/// Whether usvg clips `node`, named `name`, with a clip path of its own,
/// given its parent's context and its cascaded `overflow`: a nested `svg`
/// sized by itself or by a `use` above it, or a `symbol` a `use` copies,
/// as a viewport unless it overflows; an image, or an `feImage` of one,
/// whose aspect slices it.
fn clips_viewport(node: Node, name: &str, parent: &Inherited, overflow: Option<&str>) -> bool {
    let overflows = || matches!(overflow, Some("visible" | "auto"));
    match name {
        "svg" => {
            node.parent_element().is_some()
                && !overflows()
                && (parent.sizing.given
                    || (tree::attribute(node, "width").is_some()
                        && tree::attribute(node, "height").is_some()))
        }
        "symbol" => !parent.clipped && !overflows(),
        // An image usvg decodes, or an `feImage` of one, each time its
        // filter converts.
        "image" | "feImage" => {
            data_url(node).is_some()
                && tree::attribute(node, "preserveAspectRatio")
                    .and_then(|aspect| AspectRatio::from_str(aspect).ok())
                    .is_some_and(|aspect| aspect.slice)
        }
        _ => false,
    }
}

/// The stops usvg removes from `stops` as it converts them, the middle of
/// three in a row whose offsets are equal to within four units of the last
/// place, one at a time from the first, comparing the first with the two
/// after the one removed: as usvg reads the offsets, a number or a
/// percentage, anything else or none taking the one before, within 0 and 1.
fn stop_removals(stops: &[Node]) -> u64 {
    let mut previous = 0.0f64;
    let offsets: Vec<f32> = stops
        .iter()
        .map(|stop| {
            let offset = tree::attribute(*stop, "offset")
                .and_then(|text| Length::from_str(text).ok())
                .map_or(previous, |offset| match offset.unit {
                    LengthUnit::None => offset.number,
                    LengthUnit::Percent => offset.number / 100.0,
                    _ => previous,
                });
            previous = offset;
            narrow(offset.clamp(0.0, 1.0))
        })
        .collect();
    let mut kept: Vec<f32> = Vec::with_capacity(offsets.len());
    let mut removed = 0u64;
    for offset in offsets {
        if let [.., first, middle] = kept[..]
            && ulps_equal(first, middle)
            && ulps_equal(middle, offset)
        {
            kept.pop();
            removed += 1;
        }
        kept.push(offset);
    }
    removed
}

/// Whether `a` and `b` are equal as usvg compares stop offsets, through
/// float-cmp: the same, or of one sign and within four units of the last
/// place.
fn ulps_equal(a: f32, b: f32) -> bool {
    a == b
        || (a.is_sign_positive() == b.is_sign_positive()
            && a.to_bits()
                .cast_signed()
                .wrapping_sub(b.to_bits().cast_signed())
                .unsigned_abs()
                <= 4)
}

/// What converting again a resource whose conversion builds `counts`
/// builds anew, reached by `edge`. usvg converts a paint server once and
/// copies it for each path it paints, with the paint servers within it,
/// which it fits to the path, but not the clip paths, masks and filters
/// within, which the copies share: they are no more distinct, but each
/// copy visits them again. Anything else it converts again.
fn again(counts: Counts, edge: Edge) -> Counts {
    let mut again = counts;
    if matches!(edge, Edge::Fill | Edge::Stroke | Edge::Template) {
        for kind in [Collected::ClipPath, Collected::Mask, Collected::Filter] {
            again[kind as usize] = 0;
        }
    }
    again
}

/// The kinds usvg collects into a list of each, comparing each with every
/// one before it: clip paths, masks and filters, then the paint servers,
/// linear and radial gradients and patterns, a copy of each for every
/// path an `objectBoundingBox` one paints.
#[derive(Clone, Copy)]
enum Collected {
    ClipPath,
    Mask,
    Filter,
    Linear,
    Radial,
    Pattern,
}

/// What an outline was counted for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Outlined {
    /// A shape, by element and the bits of the font size it resolves `em`
    /// against and of the viewport it resolves percentages against.
    Shape(NodeId, u32, u32),
    /// A glyph, by face, glyph and the bits of its font size.
    Glyph(ID, GlyphId, u32),
}

/// An outline count's key: what, with which pen and where.
type OutlineKey = (Outlined, u32, bool, [u32; 3]);

/// Prices converting `document` with `fonts`, refusing it once the price
/// passes `budget`.
///
/// # Errors
///
/// [`Limit::Memory`] when conversion would outgrow `budget`, nest past
/// [`MAX_DEPTH`], convert an arc into too many curves or stroke a shape
/// beyond what can be counted, [`Limit::Deadline`] when the cascade or the
/// stroke counts would take too long, and [`ProviderError::Corrupt`] for a
/// reference cycle.
pub(super) fn price(
    document: &Document,
    fonts: &Arc<Database>,
    budget: u64,
) -> Result<u64, ProviderError> {
    price_within(document, fonts, budget, MAX_MATCHES)
}

fn price_within(
    document: &Document,
    fonts: &Arc<Database>,
    budget: u64,
    max_matches: u64,
) -> Result<u64, ProviderError> {
    let styles: Vec<&str> = document
        .descendants()
        .filter(|node| node.has_tag_name("style"))
        .filter(|style| matches!(style.attribute("type"), None | Some("text/css")))
        .filter_map(|style| style.text())
        .collect();
    // The sheet is counted before simplecss builds it, here and in usvg.
    let mut counted = css::Sheet::default();
    for text in &styles {
        css::count(text, &mut counted)?;
    }
    let mut fixed = DOCUMENT_BYTES.saturating_add(counted.bytes());
    for attribute in document.descendants().flat_map(|node| node.attributes()) {
        if attribute.name() == "id" && tree::copied(attribute.namespace()) {
            fixed = fixed.saturating_add(ID_BYTES + attribute.value().len() as u64);
        }
    }
    if fixed > budget {
        return Err(too_big());
    }
    // simplecss scans from the start of the text for every error it
    // places, so text that errs throughout is refused before it runs.
    let style_attributes: HashMap<NodeId, u64> = document
        .descendants()
        .filter_map(|node| {
            Some((
                node.id(),
                css::declarations_scanned(node.attribute("style")?),
            ))
        })
        .collect();
    let scanned = style_attributes
        .values()
        .fold(counted.scanned, |total, &scanned| {
            total.saturating_add(scanned)
        });
    if scanned.saturating_mul(SCAN_NANOS) > MAX_NANOS {
        return Err(ProviderError::LimitExceeded(Limit::Deadline));
    }
    let tree = Tree::of(document);
    tree.templates_end()?;
    let mut sheet = StyleSheet::new();
    for text in styles {
        sheet.parse_more(text);
    }
    let mut glyphs = Glyphs::new(Arc::clone(fonts));
    // Every character the document's text may draw, looked up in the
    // fonts at once when any is needed.
    let characters = if glyphs.faces() == 0 {
        Vec::new()
    } else {
        drawn_characters(document, &tree)
    };
    if glyphs.reading(characters.len()) > MAX_NANOS {
        return Err(ProviderError::LimitExceeded(Limit::Deadline));
    }
    glyphs.expect(characters);
    let mut survey = Survey::new(tree, sheet, viewport(document), glyphs, budget - fixed);
    survey.max_matches = max_matches;
    survey.styles = style_attributes;
    // usvg parses each sheet once.
    survey.spend(counted.scanned.saturating_mul(SCAN_NANOS))?;
    let walk = survey.element(document.root_element(), Inherited::default(), 0)?;
    let callers = survey.priced_callers();
    // usvg collects the clip paths, masks, filters and paint servers of its
    // tree into a list of each kind, comparing each one its tree holds with
    // those collected before it: a new one with every one before it, and
    // one met again, which may have come last, with them all.
    let (distinct, visits) = survey.built[..2 * KINDS].split_at(KINDS);
    let collecting = distinct
        .iter()
        .zip(visits)
        .fold(0u64, |nanos, (&distinct, &visits)| {
            let first = distinct.saturating_mul(distinct.saturating_sub(1)) / 2;
            let again = visits.saturating_sub(distinct).saturating_mul(distinct);
            nanos.saturating_add(
                first
                    .saturating_add(again)
                    .saturating_mul(COLLECT_PAIR_NANOS),
            )
        });
    survey.spend(collecting)?;
    let text = if survey.shaped { SHAPING_BYTES } else { 0 }.saturating_add(survey.glyph_cache);
    let bytes = fixed
        .saturating_add(walk)
        .saturating_add(callers)
        .saturating_add(survey.stroking)
        .saturating_add(survey.transient)
        .saturating_add(text);
    if bytes > budget {
        return Err(too_big());
    }
    // Once usvg's tree is known to fit, which bounds the walk, with the
    // room left beside it.
    // The survey's own tables are still held then.
    survey.fixes(
        document.root_element(),
        (budget - bytes).min(survey.budget.saturating_sub(survey.memo)),
    )?;
    Ok(bytes)
}

/// Whether usvg 0.46 multiplies the sides of `convolve`'s `order` within
/// `u32`: it truncates each number to `i32`, keeps 3 by 3 unless both are
/// positive, and multiplies them unchecked, which panics in a debug build
/// and, in a release one, wraps into a product that admits a matrix
/// shorter than the cells resvg reads.
fn orderable(convolve: Node) -> bool {
    let Some(order) = tree::attribute(convolve, "order") else {
        return true;
    };
    #[expect(
        clippy::cast_possible_truncation,
        reason = "usvg truncates the numbers so"
    )]
    let side = |number: f64| number as i32;
    let mut numbers = NumberListParser::from(order);
    let x = numbers.next().and_then(Result::ok).map_or(3, side);
    let y = numbers.next().and_then(Result::ok).map_or(x, side);
    match (u32::try_from(x), u32::try_from(y)) {
        (Ok(x), Ok(y)) if x > 0 && y > 0 => x.checked_mul(y).is_some(),
        _ => true,
    }
}

/// The numbers of `primitive`'s list `name` as usvg 0.46 reads them,
/// narrowed to `f32`: none unless every one parses.
fn narrowed(primitive: Node, name: &str) -> Option<Vec<f32>> {
    #[expect(clippy::cast_possible_truncation, reason = "usvg narrows so")]
    NumberListParser::from(tree::attribute(primitive, name)?)
        .map(|number| number.ok().map(|number| number as f32))
        .collect()
}

/// The two values of a list of one or two numbers, the one standing for
/// both.
fn pair(list: &[f32]) -> Option<(f32, f32)> {
    match *list {
        [x] => Some((x, x)),
        [x, y] => Some((x, y)),
        _ => None,
    }
}

/// Whether `value` is zero as float-cmp's `approx_zero_ulps(4)` finds it:
/// either zero, or positive and within four steps of it.
fn approx_zero(value: f32) -> bool {
    value == 0.0 || (value.is_sign_positive() && value.to_bits() <= 4)
}

/// The radii usvg 0.46 gives the morphology `primitive`, in units of its
/// scale, when its list sets them: a zero one taking 1, and none unless
/// both are positive.
fn morphology_radii(primitive: Node) -> Option<(f32, f32)> {
    let (mut x, mut y) = pair(&narrowed(primitive, "radius")?)?;
    if approx_zero(x) && approx_zero(y) {
        (x, y) = (1.0, 1.0);
    }
    if approx_zero(x) {
        x = 1.0;
    }
    if approx_zero(y) {
        y = 1.0;
    }
    (x.is_sign_positive() && y.is_sign_positive()).then_some((x, y))
}

/// Whether usvg 0.46 reads `primitive`, named `name`, into values it can
/// hold: it unwraps a morphology radius and a turbulence frequency that
/// narrow past `f32`, and bounds a saturation asserting it is finite.
fn readable(primitive: Node, name: &str) -> bool {
    match name {
        "feMorphology" => {
            morphology_radii(primitive).is_none_or(|(x, y)| x.is_finite() && y.is_finite())
        }
        "feTurbulence" => narrowed(primitive, "baseFrequency")
            .as_deref()
            .and_then(pair)
            .is_none_or(|(x, y)| {
                !(x.is_sign_positive() && y.is_sign_positive()) || (x.is_finite() && y.is_finite())
            }),
        "feColorMatrix" if tree::attribute(primitive, "type") == Some("saturate") => {
            narrowed(primitive, "values")
                .is_none_or(|values| values.first().is_none_or(|value| value.is_finite()))
        }
        _ => true,
    }
}

/// Whether every offset of `stops` narrows into a finite `f32` as usvg
/// 0.46 reads it, which asserts so as it bounds it: a number or a
/// percentage, anything else or none taking the one before.
fn narrowed_offsets(stops: &[Node]) -> bool {
    let mut previous = 0.0f64;
    stops.iter().all(|stop| {
        let offset = tree::attribute(*stop, "offset")
            .and_then(|text| Length::from_str(text).ok())
            .map_or(previous, |offset| match offset.unit {
                LengthUnit::None => offset.number,
                LengthUnit::Percent => offset.number / 100.0,
                _ => previous,
            });
        previous = offset;
        #[expect(clippy::cast_possible_truncation, reason = "usvg narrows so")]
        let narrowed = offset as f32;
        narrowed.is_finite()
    })
}

/// Refuses a `stroke-miterlimit` of `value` that narrows past `f32`, which
/// usvg 0.46 asserts is finite.
///
/// # Errors
///
/// [`Limit::Memory`](lt_format_api::Limit::Memory) for such a limit.
fn limited(name: &str, value: &str) -> Result<(), ProviderError> {
    #[expect(clippy::cast_possible_truncation, reason = "usvg narrows so")]
    let finite = name != "stroke-miterlimit"
        || svgtypes::Number::from_str(value.trim())
            .map_or(true, |number| (number.0 as f32).is_finite());
    if finite { Ok(()) } else { Err(too_big()) }
}

fn too_big() -> ProviderError {
    ProviderError::LimitExceeded(Limit::Memory)
}

fn cycle() -> ProviderError {
    ProviderError::Corrupt("SVG references form a cycle".into())
}

/// How conversion reached an element it prices.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Edge {
    Fill,
    Stroke,
    Marker,
    ClipPath,
    Mask,
    Filter,
    /// A pattern or gradient taking its content from another.
    Template,
    /// A filter taking its primitives from another, which it converts
    /// again, with all they build, at every conversion.
    Primitives,
    Use,
    /// An `feImage` rendering an element.
    Image,
}

impl Edge {
    /// The reference properties an element follows itself, by their place
    /// in [`LOCAL`].
    const OWN: [(usize, Self); 3] = [(0, Self::ClipPath), (1, Self::Mask), (2, Self::Filter)];

    /// Whether conversion follows this edge to an element named `name`.
    fn reaches(self, name: &str) -> bool {
        match self {
            Self::Fill | Self::Stroke => {
                matches!(name, "pattern" | "linearGradient" | "radialGradient")
            }
            Self::Template => matches!(name, "pattern" | "linearGradient" | "radialGradient"),
            Self::Primitives => name == "filter",
            Self::Marker => name == "marker",
            Self::ClipPath => name == "clipPath",
            Self::Mask => name == "mask",
            Self::Filter => name == "filter",
            Self::Use | Self::Image => true,
        }
    }

    /// Whether usvg's `fix_recursive_*` passes break short cycles of it.
    /// The property whose links usvg's `fix_recursive_*` passes break
    /// for this edge, by its index in the cascade.
    fn property(self) -> Option<usize> {
        match self {
            Self::Fill => Some(FILL),
            Self::Stroke => Some(STROKE),
            Self::ClipPath => Some(CLIP_PATH),
            Self::Mask => Some(MASK),
            Self::Filter => Some(FILTER),
            _ => None,
        }
    }
}

/// An element, a list of references it holds, and the edge it follows
/// them by.
type ListKey<'a> = (NodeId, Spelled<'a>, Edge);

struct Survey<'a, 'input> {
    tree: Tree<'a, 'input>,
    sheet: StyleSheet<'a>,
    /// The walks through every ancestor the declarations of each rule of
    /// the sheet make, by rule: see [`walks_of`].
    rule_walks: Vec<(u32, u32)>,
    /// Whether a rule of the sheet declares a `stop-color` of
    /// `currentColor`.
    current_stops: bool,
    /// The most a percentage of a length may resolve against.
    percent: f32,
    /// Priced resources, by element and the state they are converted with.
    resources: HashMap<(NodeId, Conditions), Resource>,
    /// Priced `use` and `feImage` targets, by element and what it inherits.
    instances: HashMap<(NodeId, Inherited<'a>), Instance>,
    /// What each element hands its children, by element.
    contexts: HashMap<NodeId, Inherited<'a>>,
    /// What each element above a span of copied text hands its children,
    /// by element and copy.
    copy_contexts: HashMap<(NodeId, usize), Inherited<'a>>,
    cascades: HashMap<NodeId, Kept<'a>>,
    /// How far from the origin the box of each element may lie.
    reaches: regions::Reaches,
    /// What each filter list asks of the box of what it filters.
    region_lists: regions::Lists<'a, 'input>,
    /// Each filter's regions.
    filter_specs: regions::Specs,
    /// Each mask's region and pattern's tile in units of the bounding box.
    areas: regions::Areas,
    /// The tight bounds of each shape's path.
    bounds: regions::Bounds,
    /// The elements whose reach is being bounded, within which usvg skips
    /// them.
    reaching: HashSet<NodeId>,
    /// Bytes the survey's own tables of cascades and of what elements hand
    /// their children hold, which must fit the budget beside the tree as
    /// usvg's tree must after them.
    memo: u64,
    /// Geometry, by element and the bits of the font size it resolves `em`
    /// against and of the viewport it resolves percentages against.
    shapes: HashMap<(NodeId, u32, u32), Shape>,
    /// What usvg lays out of each `text` element, by element.
    laid: HashMap<NodeId, Arc<Laid<'a, 'input>>>,
    /// Nanoseconds laying each `text` element out takes, by element, the
    /// family it inherits and how its text paths are measured.
    layouts: HashMap<(NodeId, Option<Spelled<'a>>, Accuracy), u64>,
    /// What each element a `tref` copies holds, by element.
    subtrees: HashMap<NodeId, text::Subtree>,
    /// The document's text nodes, indexed once a `tref` copies some.
    texts: Option<Rc<text::Texts>>,
    /// Each path a `textPath` follows, as usvg measures it, by element.
    courses: HashMap<NodeId, Course>,
    /// The one spelling of each text kept, by every slice read so far, and
    /// the spellings by their text, which each new slice is looked up in
    /// once.
    spellings: HashMap<Spelled<'a>, Spelled<'a>>,
    spelled: HashSet<&'a str>,
    /// What usvg makes of each `font-family` value, by spelling.
    queries: HashMap<Option<Spelled<'a>>, (Arc<[ID]>, Listed)>,
    /// The element each id links to, by the id's slice.
    linked: HashMap<Spelled<'a>, Option<Node<'a, 'input>>>,
    /// The values usvg parses of each dash list and its bytes, by slice.
    dash_lists: HashMap<Spelled<'a>, (u32, u32, u32)>,
    glyphs: Glyphs,
    /// Glyphs usvg's cache may hold, and what they hold.
    cached: HashSet<(ID, GlyphId)>,
    glyph_cache: u64,
    /// Whether any text is shaped.
    shaped: bool,
    /// Outline verbs counted.
    outlines: HashMap<OutlineKey, u64>,
    /// Segments stroked to count outlines.
    stroked: u64,
    /// Markers priced under a rotating or skewing transform, by marker and
    /// coarse bound.
    markers: HashSet<(NodeId, u32, u32)>,
    /// The state the element converting now is converted with, of what
    /// usvg hands the resources it converts.
    conditions: Conditions,
    /// The most a paint a shape painting with its caller's or a marked
    /// shape's fill or stroke has taken holds, in bytes and of each count
    /// of what it builds that usvg collects, each the most of any. usvg
    /// caches a paint server, a mask or a filter as it first converts it,
    /// with those paints, and copies them again wherever it uses it, its
    /// caller painting with anything or nothing, and which use converts
    /// it first depends on usvg's order, not the survey's: so every such
    /// shape, counted in [`DEFERRED`], is priced at these once the walk
    /// ends.
    captured: (u64, Counts),
    /// The level of usvg's tree of the element converting now, the root's
    /// 1, and the nanoseconds counted for each level so far, for pricing
    /// a copy again deeper.
    level: u64,
    per_level: u64,
    /// The level of each resource and `feImage` target in usvg's tree.
    levels: HashMap<NodeId, u64>,
    /// Elements being priced through a reference, how each was reached,
    /// and the element that reached it: for a copy, the `use`.
    open: Vec<(NodeId, Edge, Node<'a, 'input>)>,
    /// A number for each of them, never given twice, so that while one is
    /// open, everything below it is as it was when it opened.
    frames: Vec<u64>,
    framed: u64,
    /// Whether a reference was dropped because usvg drops it, since the
    /// price being taken started. Such a price depends on what is open,
    /// so it is kept only for reuse under the same open frames.
    dropped: bool,
    /// Those prices of resources, of `use` and `feImage` targets, and of
    /// reference lists, by what each is kept by and the innermost frame
    /// open around it.
    /// The edge a reference arrives by is part of the key: usvg breaks a
    /// link back by the property it follows.
    scoped: HashMap<(NodeId, Edge, u64, Conditions), Resource>,
    scoped_instances: HashMap<(NodeId, Edge, Inherited<'a>, u64), Instance>,
    scoped_lists: HashMap<(ListKey<'a>, u64, Conditions), Resource>,
    /// What converting a list of references takes, by list, edge and the
    /// state it is converted with.
    lists: HashMap<(Spelled<'a>, Edge, Conditions), Resource>,
    /// Clip paths, masks and filters conversion builds, in all.
    built: Counts,
    /// What usvg holds now only while it converts: the filters it has
    /// built of each list being read that fails to parse, which it drops
    /// at the failure, through every reference converting within them.
    pending: u64,
    /// The most [`Self::pending`] has held, since the price being taken
    /// for reuse began: see [`Self::open_transient`].
    transient: u64,
    /// Elements priced so far.
    walked: u64,
    /// The largest outline usvg strokes to measure a shape.
    stroking: u64,
    /// Element tests the cascade has made so far, and the most it may.
    matches: u64,
    max_matches: u64,
    /// Nanoseconds of conversion counted so far.
    nanos: u64,
    /// Bytes simplecss scans to place the errors in each element's `style`.
    styles: HashMap<NodeId, u64>,
    /// What usvg's tree holds for a copy of each element a `use` names.
    expansions: HashMap<NodeId, Instance>,
    budget: u64,
}

impl<'a, 'input> Survey<'a, 'input> {
    fn new(
        tree: Tree<'a, 'input>,
        sheet: StyleSheet<'a>,
        percent: f32,
        glyphs: Glyphs,
        budget: u64,
    ) -> Self {
        let rule_walks = sheet
            .rules
            .iter()
            .map(|rule| {
                rule.declarations
                    .iter()
                    .fold((0u32, 0u32), |(em, inherits), declaration| {
                        let (lengths, inherit) = walks_of(declaration.value);
                        (em.saturating_add(lengths), inherits.saturating_add(inherit))
                    })
            })
            .collect();
        let current_stops = sheet.rules.iter().any(|rule| {
            rule.declarations
                .iter()
                .any(|declaration| declaration.name == "stop-color" && current(declaration.value))
        });
        Self {
            tree,
            sheet,
            rule_walks,
            current_stops,
            percent,
            resources: HashMap::new(),
            instances: HashMap::new(),
            contexts: HashMap::new(),
            copy_contexts: HashMap::new(),
            cascades: HashMap::new(),
            reaches: HashMap::new(),
            region_lists: HashMap::new(),
            filter_specs: HashMap::new(),
            areas: HashMap::new(),
            bounds: HashMap::new(),
            reaching: HashSet::new(),
            memo: 0,
            shapes: HashMap::new(),
            laid: HashMap::new(),
            layouts: HashMap::new(),
            subtrees: HashMap::new(),
            texts: None,
            courses: HashMap::new(),
            spellings: HashMap::new(),
            spelled: HashSet::new(),
            queries: HashMap::new(),
            linked: HashMap::new(),
            dash_lists: HashMap::new(),
            glyphs,
            cached: HashSet::new(),
            glyph_cache: 0,
            shaped: false,
            outlines: HashMap::new(),
            stroked: 0,
            markers: HashSet::new(),
            conditions: Conditions::default(),
            captured: (0, [0; COUNTS]),
            level: 0,
            per_level: 0,
            levels: HashMap::new(),
            open: Vec::new(),
            frames: Vec::new(),
            framed: 0,
            dropped: false,
            scoped: HashMap::new(),
            scoped_instances: HashMap::new(),
            lists: HashMap::new(),
            built: [0; COUNTS],
            pending: 0,
            transient: 0,
            scoped_lists: HashMap::new(),
            walked: 0,
            stroking: 0,
            matches: 0,
            max_matches: MAX_MATCHES,
            nanos: 0,
            styles: HashMap::new(),
            expansions: HashMap::new(),
            budget,
        }
    }

    /// The cost of converting `node` and everything it copies, given what
    /// it inherits, one level of usvg's tree below what converts now.
    fn element(
        &mut self,
        node: Node<'a, 'input>,
        parent: Inherited<'a>,
        depth: usize,
    ) -> Result<u64, ProviderError> {
        let outer = self.level;
        self.level = outer.saturating_add(1);
        let bytes = self.element_here(node, parent, depth);
        self.level = outer;
        bytes
    }

    /// Counts `nanos` for each level of usvg's tree above `level`, a walk
    /// through every ancestor of an element there.
    fn walk(&mut self, nanos: u64, level: u64) -> Result<(), ProviderError> {
        self.per_level = self.per_level.saturating_add(nanos);
        self.spend(nanos.saturating_mul(level))
    }

    /// The level of `node` in usvg's tree where the XML holds it.
    fn level_of(&mut self, node: Node<'a, 'input>) -> u64 {
        *self
            .levels
            .entry(node.id())
            .or_insert_with(|| node.ancestors().filter(Node::is_element).count() as u64)
    }

    /// The most a percentage may resolve against within an element
    /// inheriting `inherited`.
    fn percent_of(&self, inherited: &Inherited) -> f32 {
        self.percent.max(f32::from_bits(inherited.percent))
    }

    /// [`Self::element`] at the level of `node`.
    fn element_here(
        &mut self,
        node: Node<'a, 'input>,
        parent: Inherited<'a>,
        depth: usize,
    ) -> Result<u64, ProviderError> {
        self.walked += 1;
        // Each element priced adds at least its own bytes to the total.
        if depth > MAX_DEPTH || self.walked.saturating_mul(ELEMENT_BYTES) > self.budget {
            return Err(too_big());
        }
        let name = node.tag_name().name();
        if RESOURCES.contains(&name) {
            // Kept in usvg's document tree, converted where referenced. It
            // parses the resource as it parses a copy, through what every
            // `use` in it names, whether or not anything uses it.
            return self.copied_tree(node, self.level, depth);
        }
        self.style(node)?;
        self.spend(tree::parse_nanos(node))?;
        let cascade = self.cascade(node)?;
        self.work(cascade.work)?;
        // usvg converts only what its tree keeps.
        let level = if self.tree.kept.contains(&node.id()) {
            self.level
        } else {
            0
        };
        // A span of text walks through its ancestors for its font, its
        // decorations and its baseline too: 300 ns a level measured.
        let spans = if TEXTUAL.contains(&name) { 2 } else { 1 };
        self.walk(
            (ELEMENT_WALK_NANOS * spans)
                .saturating_add(u64::from(cascade.em).saturating_mul(EM_WALK_NANOS))
                .saturating_add(
                    u64::from(cascade.inherit_walks).saturating_mul(INHERIT_WALK_NANOS),
                ),
            level,
        )?;
        let inherited = self.hands(parent, node)?;
        let percent = self.percent_of(&inherited);
        let mut inherited = placed(inherited, node, &cascade.declared, percent);
        // usvg lays out only the text it keeps, never one within another.
        if name == "text" && self.tree.kept.contains(&node.id()) {
            self.layout(node, parent, &mut inherited)?;
            let laid = self.laid(node)?;
            self.lay_out(node, inherited, &laid)?;
        }
        // usvg draws text only within a `text` element.
        let textual = TEXTUAL.contains(&name) && inherited.text;
        let outer_conditions = std::mem::replace(&mut self.conditions, conditions(&inherited));
        let (copies, collected) = if textual {
            self.text_copies(node, &inherited)
        } else {
            (1, 1)
        };
        // A `use` converts its own clip path, mask and filter, after its
        // own paints, in the state it converts its copy with.
        let owning = if name == "use" {
            self.owning(node, &inherited)
        } else {
            inherited
        };
        if name == "image" {
            self.imaged(node, &inherited)?;
        }
        let mut bytes = parsed(node, &cascade)
            .saturating_add(self.tref(node)?)
            .saturating_add(if name == "use" {
                0
            } else {
                self.own(node, &inherited, depth)?
            })
            .saturating_add(self.geometry(node, &inherited)?);
        // usvg parses the dash list again for each stroke it resolves, and
        // keeps a copy in each.
        if PAINTED.contains(&name) && !TEXTUAL.contains(&name) && pen(&inherited).is_some() {
            bytes =
                bytes.saturating_add(u64::from(inherited.dashes).saturating_mul(DASH_VALUE_BYTES));
            self.spend(u64::from(inherited.dash_text).saturating_mul(DASH_TEXT_NANOS))?;
            self.walk(
                u64::from(inherited.dash_em).saturating_mul(EM_WALK_NANOS),
                level,
            )?;
        }
        let (mut paints, mut painting) = (0u64, 0u64);
        // What the paints build that usvg collects, the servers included,
        // in all and for each of fill and stroke, with its bytes.
        let mut painted: Counts = [0; COUNTS];
        let mut each: [PaintCost; 2] = [PaintCost::None; 2];
        if PAINTED.contains(&name) || textual {
            for (slot, (index, edge)) in [(FILL, Edge::Fill), (STROKE, Edge::Stroke)]
                .into_iter()
                .enumerate()
            {
                // Painting with the context's paint clones the context, its
                // stroke's dash list with it.
                if inherited.refs[index]
                    .is_some_and(|id| id.0 == CONTEXT_FILL || id.0 == CONTEXT_STROKE)
                {
                    self.transient = self.transient.max(self.pending.saturating_add(
                        u64::from(inherited.context_dashes).saturating_mul(DASH_VALUE_BYTES),
                    ));
                }
                let Some(id) = inherited.refs[index].and_then(|id| resolve_paint(&inherited, id))
                else {
                    continue;
                };
                // Within a marker or resource, the paint of what it
                // copies or converts it for, priced there.
                if let Some(standing) = symbolic(id) {
                    self.built[standing] = self.built[standing].saturating_add(copies);
                    each[slot] = PaintCost::Standing(standing);
                    continue;
                }
                if let Some(server) = self.link(id.0) {
                    self.patterned(node, &inherited, server)?;
                }
                let callers = self.callers();
                let paint = self.reference(id.0, node, edge, depth)?;
                self.resolve_callers(callers, &inherited, node, depth)?;
                paints = paints.saturating_add(paint.bytes);
                painting = painting.saturating_add(paint.nanos);
                let server = self.link(id.0).and_then(server_kind);
                let mut counts = again(paint.counts, edge);
                if let Some(server) = server {
                    self.count(server, 1);
                    for index in [server as usize, KINDS + server as usize] {
                        counts[index] = counts[index].saturating_add(1);
                    }
                }
                for (count, add) in painted.iter_mut().zip(counts) {
                    *count = count.saturating_add(add);
                }
                each[slot] = PaintCost::Paint(paint.bytes, counts);
            }
        }
        if MARKABLE.contains(&name) {
            bytes = bytes.saturating_add(self.marked(node, &inherited, each, depth)?);
        }
        // Converting a paint once is counted already.
        bytes = bytes.saturating_add(paints.saturating_mul(copies));
        self.spend(painting.saturating_mul(copies - 1))?;
        // Every copy of a paint holds what its shapes take for their caller:
        // each shape painting with this element's paint gets a copy, which
        // the shapes counted are resolved to as the first copy's were.
        let extra = copies.saturating_sub(1);
        let mut kept = painted;
        for slot in [CALLER_FILLS, CALLER_STROKES, DEFERRED] {
            kept[slot] = 0;
        }
        self.add_counts(kept, collected.saturating_sub(1));
        let before = self.callers();
        for slot in [CALLER_FILLS, CALLER_STROKES, DEFERRED] {
            self.built[slot] = self.built[slot].saturating_add(painted[slot].saturating_mul(extra));
        }
        self.resolve_callers(before, &inherited, node, depth)?;
        if textual {
            bytes = bytes
                .saturating_add(self.text(node, &inherited)?)
                .saturating_add(self.text_nodes(node, name)?);
        }
        let overflow = inherited.local[OVERFLOW_SLOT].map(|(value, _)| value.0);
        if clips_viewport(node, name, &parent, overflow) {
            bytes = bytes.saturating_add(CLIP_BYTES);
            self.count(Collected::ClipPath, 1);
        }
        match name {
            "use" => {
                // usvg converts the `use`'s own fill and stroke each time,
                // with the state around it, for what it copies to paint
                // with as `context-fill` and `context-stroke`. A paint
                // server it converts may not be cached, and one that is
                // keeps what its caller's paints were, so each is priced
                // whole, with everything it builds, each time. It has
                // cloned that state, with its dash list for
                // `context-stroke`, by then.
                let base = self.pending;
                self.hold_context_dashes(inherited.context_dashes);
                for (slot, edge) in [Edge::Fill, Edge::Stroke].into_iter().enumerate() {
                    if let Some(id) = owning.context[slot]
                        && symbolic(id).is_none()
                    {
                        // What it copies paints with it in its box.
                        if let Some(server) = self.link(id.0) {
                            self.patterned(node, &owning, server)?;
                        }
                        let callers = self.callers();
                        let converted = self.reference(id.0, node, edge, depth)?;
                        self.resolve_callers(callers, &inherited, node, depth)?;
                        bytes = bytes.saturating_add(converted.bytes);
                    }
                }
                self.pending = base;
                let copying = Inherited {
                    context: owning.context,
                    context_dashes: owning.context_dashes,
                    ..inherited
                };
                // Resolving its stroke parses the dash list again, which
                // it holds while it converts its own clip path, mask and
                // filter and the copy.
                if pen(&inherited).is_some() {
                    self.spend(u64::from(inherited.dash_text).saturating_mul(DASH_TEXT_NANOS))?;
                    self.walk(
                        u64::from(inherited.dash_em).saturating_mul(EM_WALK_NANOS),
                        level,
                    )?;
                    self.pending = base.saturating_add(
                        u64::from(inherited.dashes).saturating_mul(DASH_VALUE_BYTES),
                    );
                    self.transient = self.transient.max(self.pending);
                }
                self.conditions = conditions(&owning);
                let own = self.own(node, &owning, depth);
                self.conditions = conditions(&inherited);
                bytes = bytes.saturating_add(own?);
                if let Some(id) = tree::xml_href(node) {
                    let copied = self.instance(id, node, copying, depth);
                    self.pending = base;
                    bytes = bytes.saturating_add(copied?);
                }
                self.pending = base;
            }
            "feImage" => {
                if let Some(id) = tree::href(node) {
                    bytes = bytes.saturating_add(self.instance(id, node, inherited, depth)?);
                }
            }
            "text" => bytes = bytes.saturating_add(TEXT_BYTES),
            "textPath" if textual => bytes = bytes.saturating_add(self.followed(node)?),
            _ => {}
        }
        // A nested `svg` clones the state for what it converts within.
        let base = self.pending;
        if name == "svg" && node.parent_element().is_some() {
            self.hold_context_dashes(inherited.context_dashes);
        }
        for child in node.children().filter(Node::is_element) {
            bytes = bytes.saturating_add(self.element(child, inherited, depth + 1)?);
        }
        self.pending = base;
        self.conditions = outer_conditions;
        Ok(bytes)
    }

    /// The state the `use` `node`, inheriting `inherited`, converts its own
    /// clip path, mask and filter with, and its copy: its own fill and
    /// stroke standing for `context-fill` and `context-stroke`, its
    /// stroke's dash list held for the latter, and for an `svg` it names
    /// its size, for a `symbol` its viewport.
    fn owning(&self, node: Node<'a, 'input>, inherited: &Inherited<'a>) -> Inherited<'a> {
        let mut owning = Inherited {
            context: [FILL, STROKE]
                .map(|index| inherited.refs[index].and_then(|id| resolve_paint(inherited, id))),
            context_dashes: if pen(inherited).is_some() {
                inherited.dashes
            } else {
                0
            },
            ..*inherited
        };
        let target = tree::xml_href(node)
            .and_then(|id| self.tree.ids.get(id))
            .map(|&(target, _)| target)
            .filter(|&target| tree::known(target).is_some());
        match target.map(|target| target.tag_name().name()) {
            Some("svg") => {
                owning.sizing = Sizing {
                    given: tree::attribute(node, "width").is_some()
                        || tree::attribute(node, "height").is_some(),
                    size: inherited.size,
                };
            }
            Some("symbol") => {
                let [width, height] = inherited.size.map(f32::from_bits);
                rebase(&mut owning, width.max(height));
            }
            _ => {}
        }
        owning
    }

    /// Holds, until [`Self::pending`] is set back, the copy of a dash list
    /// of `values` that a state usvg clones holds for `context-stroke`.
    fn hold_context_dashes(&mut self, values: u32) {
        self.pending = self
            .pending
            .saturating_add(u64::from(values).saturating_mul(DASH_VALUE_BYTES));
        self.transient = self.transient.max(self.pending);
    }

    /// The shapes counted so far within resources as painting with their
    /// caller's fill and stroke, for [`Self::resolve_callers`].
    fn callers(&self) -> [u64; 2] {
        [self.built[CALLER_FILLS], self.built[CALLER_STROKES]]
    }

    /// Resolves for `node`, which `inherited` reaches, the shapes painting
    /// with their caller's fill and stroke that a resource it converts
    /// counted since there were `before`: each gets a copy of `node`'s
    /// context paint, or within a marker or resource stands for its caller
    /// in turn. usvg converts the resource once and copies what it first
    /// converted it with wherever it uses it again, so each is counted in
    /// [`DEFERRED`] and priced at the heaviest such paint once the walk
    /// ends.
    fn resolve_callers(
        &mut self,
        before: [u64; 2],
        inherited: &Inherited<'a>,
        node: Node<'a, 'input>,
        depth: usize,
    ) -> Result<(), ProviderError> {
        for (slot, (standing, edge)) in [(CALLER_FILLS, Edge::Fill), (CALLER_STROKES, Edge::Stroke)]
            .into_iter()
            .enumerate()
        {
            let shapes = self.built[standing].saturating_sub(before[slot]);
            if shapes == 0 {
                continue;
            }
            self.built[standing] = before[slot];
            if let Some(outer) = inherited.context[slot].and_then(symbolic) {
                self.built[outer] = self.built[outer].saturating_add(shapes);
                // Within a marker they paint with the marked shape's paint,
                // unless usvg cached the resource with another caller's.
                if matches!(outer, MARKED_FILLS | MARKED_STROKES) {
                    self.built[DEFERRED] = self.built[DEFERRED].saturating_add(shapes);
                    self.check_callers()?;
                }
                continue;
            }
            if let Some(id) = inherited.context[slot] {
                let paint = self.reference(id.0, node, edge, depth)?;
                let mut counts = again(paint.counts, edge);
                if let Some(server) = self.link(id.0).and_then(|linked| server_kind(linked)) {
                    for index in [server as usize, KINDS + server as usize] {
                        counts[index] = counts[index].saturating_add(1);
                    }
                }
                self.capture(paint.bytes, counts)?;
            }
            self.built[DEFERRED] = self.built[DEFERRED].saturating_add(shapes);
        }
        self.check_callers()
    }

    /// Keeps of a paint a shape took for its caller or a marked shape its
    /// bytes, and each count of what it builds, where the most so far.
    /// Its own shapes painting with their caller's paint are counted where
    /// they were resolved.
    fn capture(&mut self, bytes: u64, counts: Counts) -> Result<(), ProviderError> {
        self.captured.0 = self.captured.0.max(bytes);
        for (most, count) in self.captured.1.iter_mut().zip(counts) {
            *most = (*most).max(count);
        }
        self.captured.1[DEFERRED] = 0;
        self.check_callers()
    }

    /// Refuses the document once the shapes painting with their caller's
    /// paint, at the heaviest paint so far, outgrow the budget.
    fn check_callers(&self) -> Result<(), ProviderError> {
        if self.built[DEFERRED].saturating_mul(self.captured.0) > self.budget {
            return Err(too_big());
        }
        Ok(())
    }

    /// What the shapes painting with their caller's paint take, priced at
    /// the heaviest paint any took once the walk is done, counting what
    /// they build.
    fn priced_callers(&mut self) -> u64 {
        let shapes = self.built[DEFERRED];
        let (bytes, counts) = self.captured;
        self.add_counts(counts, shapes);
        bytes.saturating_mul(shapes)
    }

    /// What usvg's tree holds for the copy a `use` makes, and the work
    /// building it takes: every element it parses within what the `use`
    /// names, through the `use` elements in there too. Each copy is built
    /// again; each target is surveyed once.
    ///
    /// # Errors
    ///
    /// As [`Self::element`], and [`ProviderError::Corrupt`] for copies
    /// that contain themselves.
    fn expanded(
        &mut self,
        reference: Node<'a, 'input>,
        level: u64,
        depth: usize,
    ) -> Result<u64, ProviderError> {
        let Some(target) = tree::xml_href(reference)
            .and_then(|id| self.tree.ids.get(id))
            .map(|&(node, _)| node)
            .filter(|&node| tree::known(node).is_some())
        else {
            return Ok(0);
        };
        self.spend(self.tree.search(target))?;
        if let Some(&copy) = self.expansions.get(&target.id()) {
            self.work(copy.work)?;
            self.spend(copy.nanos)?;
            let outer = std::mem::replace(&mut self.level, level);
            let deeper = self.deeper(&copy);
            self.level = outer;
            deeper?;
            return Ok(copy.bytes);
        }
        if depth > MAX_DEPTH {
            return Err(too_big());
        }
        if self.open.iter().any(|&(open, _, _)| open == target.id()) {
            return Err(cycle());
        }
        let (matches, nanos, per_level) = (self.matches, self.nanos, self.per_level);
        // Building a copy follows no reference, so drops nothing.
        let outer = self.open_frame(target.id(), Edge::Use, reference);
        let bytes = self.copied_tree(target, level.saturating_add(1), depth);
        self.close_frame(outer);
        let bytes = bytes?;
        // Building the copy converts nothing.
        let copy = Instance {
            bytes,
            work: self.matches - matches,
            nanos: self.nanos - nanos,
            counts: [0; COUNTS],
            transient: 0,
            level,
            per_level: self.per_level - per_level,
        };
        self.expansions.insert(target.id(), copy);
        Ok(bytes)
    }

    /// What usvg's tree holds for the elements it parses within `target`
    /// as it copies it, by the rules [`tree`] keeps them by, `target` at
    /// `level` of its tree. Each `inherit` looks through every ancestor.
    fn copied_tree(
        &mut self,
        target: Node<'a, 'input>,
        level: u64,
        depth: usize,
    ) -> Result<u64, ProviderError> {
        let mut bytes = 0u64;
        // Each element with whether it lies within a `text` element, and
        // its level.
        let mut stack = vec![(target, false, level)];
        while let Some((node, textual, level)) = stack.pop() {
            let Some(name) = tree::known(node) else {
                continue;
            };
            if name == "style" || (textual && !tree::span(node, name)) {
                continue;
            }
            self.walked += 1;
            if self.walked.saturating_mul(ELEMENT_BYTES) > self.budget {
                return Err(too_big());
            }
            self.style(node)?;
            self.spend(tree::parse_nanos(node))?;
            let cascade = self.cascade(node)?;
            self.work(cascade.work)?;
            self.walk(
                u64::from(cascade.inherit_walks).saturating_mul(INHERIT_WALK_NANOS),
                level,
            )?;
            bytes = bytes
                .saturating_add(parsed(node, &cascade))
                .saturating_add(self.tref(node)?);
            if name == "use" {
                bytes = bytes.saturating_add(self.expanded(node, level, depth + 1)?);
            } else {
                let textual = textual || name == "text";
                if textual {
                    bytes = bytes.saturating_add(self.text_nodes(node, name)?);
                }
                // usvg reads only the text a `tref` within text copies.
                if !(textual && name == "tref") {
                    stack.extend(
                        node.children()
                            .filter(Node::is_element)
                            .map(|child| (child, textual, level.saturating_add(1))),
                    );
                }
            }
        }
        Ok(bytes)
    }

    /// What usvg's tree holds for the text nodes of `node`, an element
    /// named `name` it reads text from, and the time it takes to link a
    /// span's id, which it keeps and links again in every copy.
    fn text_nodes(&mut self, node: Node<'a, 'input>, name: &str) -> Result<u64, ProviderError> {
        if name != "text"
            && let Some(id) = tree::attribute(node, "id")
        {
            self.spend((id.len() as u64).saturating_mul(LINK_NANOS))?;
        }
        // A `tref` holds the text it copies instead.
        if name == "tref" {
            return Ok(0);
        }
        Ok(node
            .children()
            .filter_map(|child| child.text().filter(|_| child.is_text()))
            .map(|text| TEXT_NODE_BYTES.saturating_add((text.len() as u64).saturating_mul(2)))
            .fold(0, u64::saturating_add))
    }

    /// Counts the time simplecss takes to place the errors in `node`'s
    /// `style`, which usvg spends again for every copy of `node`.
    fn style(&mut self, node: Node<'a, 'input>) -> Result<(), ProviderError> {
        let scanned = self.styles.get(&node.id()).copied().unwrap_or(0);
        self.spend(scanned.saturating_mul(SCAN_NANOS))
    }

    /// Counts `work` element tests of the cascade, refusing the document
    /// once they pass the limit.
    fn work(&mut self, work: u64) -> Result<(), ProviderError> {
        self.matches = self.matches.saturating_add(work);
        if self.matches > self.max_matches {
            return Err(ProviderError::LimitExceeded(Limit::Deadline));
        }
        Ok(())
    }

    /// Counts `nanos` of conversion, and the time reading fonts took since
    /// last counted, refusing the document once they pass the limit.
    fn spend(&mut self, nanos: u64) -> Result<(), ProviderError> {
        self.nanos = self
            .nanos
            .saturating_add(nanos)
            .saturating_add(self.glyphs.take_spent());
        if self.nanos > MAX_NANOS {
            return Err(ProviderError::LimitExceeded(Limit::Deadline));
        }
        Ok(())
    }

    /// What converting `node`'s geometry and embedded data holds, keeping
    /// the outlines usvg strokes to measure it.
    fn geometry(
        &mut self,
        node: Node<'a, 'input>,
        inherited: &Inherited<'a>,
    ) -> Result<u64, ProviderError> {
        let shape = self.shape(node, inherited);
        let points = shape.points.saturating_mul(POINT_BYTES);
        if shape.runaway || points > self.budget {
            return Err(too_big());
        }
        if shape.segments > 0
            && let Some(pen) = pen(inherited)
        {
            self.stroke_shape(node, inherited, &shape, pen)?;
        }
        let data = match node.tag_name().name() {
            "image" | "feImage" => data_url(node).map_or(0, |url| url.len() as u64),
            _ => 0,
        };
        Ok(points.saturating_add(data.saturating_mul(DATA_BYTES)))
    }

    /// `node`'s geometry, read once per font size and viewport.
    fn shape(&mut self, node: Node<'a, 'input>, inherited: &Inherited) -> Shape {
        let percent = self.percent_of(inherited);
        let key = (node.id(), inherited.font, percent.to_bits());
        if let Some(&shape) = self.shapes.get(&key) {
            return shape;
        }
        let max_points = self.budget / POINT_BYTES;
        let shape = shapes::shape(node, f32::from_bits(inherited.font), percent, max_points);
        self.shapes.insert(key, shape);
        shape
    }

    /// Counts the outlines usvg strokes a shape into: in its own
    /// coordinates, and in absolute ones when its transform may rotate or
    /// skew.
    fn stroke_shape(
        &mut self,
        node: Node<'a, 'input>,
        inherited: &Inherited<'a>,
        shape: &Shape,
        pen: Pen,
    ) -> Result<(), ProviderError> {
        let local = if shape.exact && inherited.exact_width {
            Place::Exact { res_scale: 1.0 }
        } else {
            // A path the survey cannot rebuild exactly is bounded instead.
            Place::Bounded {
                scale: 1.0,
                shift: 0.0,
            }
        };
        let absolute = inherited.skewed.then(|| Bound::of(inherited).place());
        let percent = self.percent_of(inherited);
        let mut path = None;
        for place in [Some(local), absolute].into_iter().flatten() {
            let key = (
                Outlined::Shape(node.id(), inherited.font, percent.to_bits()),
                pen.width.to_bits(),
                pen.round,
                place_key(place),
            );
            let verbs = if let Some(&verbs) = self.outlines.get(&key) {
                verbs
            } else {
                let data = path.get_or_insert_with(|| {
                    shapes::path(node, f32::from_bits(inherited.font), percent)
                });
                let Some(data) = data.as_ref() else {
                    // usvg draws nothing to stroke.
                    return Ok(());
                };
                self.count_strokes(shape.segments)?;
                let verbs = stroke::outline(data, pen, place, self.budget / VERB_BYTES)?;
                self.outlines.insert(key, verbs);
                verbs
            };
            self.outline(verbs)?;
        }
        Ok(())
    }

    /// Counts `segments` toward the survey's stroking work.
    fn count_strokes(&mut self, segments: u64) -> Result<(), ProviderError> {
        self.stroked = self.stroked.saturating_add(segments);
        if self.stroked > MAX_STROKED {
            return Err(ProviderError::LimitExceeded(Limit::Deadline));
        }
        Ok(())
    }

    /// Keeps the largest outline stroked so far, and counts the time
    /// stroking it takes, which usvg spends again for every copy.
    fn outline(&mut self, verbs: u64) -> Result<(), ProviderError> {
        let bytes = verbs
            .saturating_mul(VERB_BYTES)
            .saturating_add(STROKE_BYTES);
        if bytes > self.budget {
            return Err(too_big());
        }
        self.stroking = self.stroking.max(bytes);
        self.spend(verbs.saturating_mul(STROKE_NANOS))
    }

    /// The copies usvg makes of the paints of an element of a text
    /// element, and those of them its tree holds where usvg collects.
    ///
    /// usvg copies each span's paints into its chunk and its laid-out span
    /// and into the style and path of each decoration of either, then
    /// paints its outlines with them: one path for each run of glyphs
    /// between colour glyphs, which may be each glyph, and one for each
    /// decoration. Without faces it lays nothing out and keeps only the
    /// chunks, and with no characters it makes no spans.
    fn text_copies(&self, node: Node<'a, 'input>, inherited: &Inherited) -> (u64, u64) {
        let (characters, spans) = self
            .laid_of(node)
            .map_or((0, 0), |laid| laid.within(node.id()));
        if characters == 0 {
            return (1, 1);
        }
        let decorations = u64::from(inherited.decorations.count_ones());
        let styled = spans.saturating_mul(1 + decorations);
        if self.glyphs.faces() == 0 {
            return (styled, styled);
        }
        let outlines = characters.saturating_add(spans.saturating_mul(decorations));
        (styled.saturating_mul(2).saturating_add(outlines), outlines)
    }

    /// What `node`'s own text holds once laid out: each character and its
    /// glyph's outline, the glyphs cached, and the outlines usvg strokes.
    fn text(
        &mut self,
        node: Node<'a, 'input>,
        inherited: &Inherited<'a>,
    ) -> Result<u64, ProviderError> {
        let Some(laid) = self.laid_of(node) else {
            return Ok(0);
        };
        let characters = laid.own_chars(node.id());
        if characters.is_empty() {
            return Ok(0);
        }
        let key = node
            .ancestors()
            .find(|ancestor| ancestor.tag_name().name() == "text")
            .map_or(0, |text| text.id().get());
        let (family, listed) = self.query(inherited.family);
        let drawn = self.glyphs.glyphs(&family, (key, &laid.chars), &characters);
        self.spend(0)?;
        self.shaped |= !family.is_empty();
        // Every span keeps its own copy of the element's family list.
        let list = listed
            .names
            .saturating_mul(NAME_BYTES)
            .saturating_add(listed.bytes);
        let pieces = laid.pieces(node.id());
        // Every span keeps its own copy of the baseline shifts above it.
        let shifts = match inherited.shift_list {
            0 => 0,
            listed => listed
                .max(4)
                .checked_next_power_of_two()
                .map_or(u64::MAX, u64::from)
                .saturating_mul(SHIFT_BYTES),
        };
        let mut bytes = (characters.len() as u64)
            .saturating_mul(CLUSTER_BYTES)
            .saturating_add(
                pieces.saturating_mul(list.saturating_add(SPAN_BYTES).saturating_add(shifts)),
            );
        // Every span resolves its stroke and its decorations' again, and
        // keeps a copy of the dash list in each copy of each.
        if inherited.dashes > 0 {
            let copies = pieces.saturating_mul(SPAN_STROKES);
            bytes = bytes.saturating_add(
                copies
                    .saturating_mul(u64::from(inherited.dashes))
                    .saturating_mul(DASH_VALUE_BYTES),
            );
            self.spend(
                pieces
                    .saturating_mul(SPAN_RESOLVES)
                    .saturating_mul(u64::from(inherited.dash_text))
                    .saturating_mul(DASH_TEXT_NANOS),
            )?;
            let level = self.level;
            self.walk(
                pieces
                    .saturating_mul(SPAN_RESOLVES)
                    .saturating_mul(u64::from(inherited.dash_em))
                    .saturating_mul(EM_WALK_NANOS),
                level,
            )?;
        }
        for glyph in drawn.iter().flatten() {
            let outline = u64::from(glyph.segments).saturating_mul(OUTLINE_SEGMENT_BYTES);
            bytes = bytes.saturating_add(outline);
            if self.cached.insert((glyph.face, glyph.id)) {
                self.glyph_cache = self.glyph_cache.saturating_add(GLYPH_BYTES + outline);
            }
        }
        if let Some(pen) = pen(inherited) {
            self.stroke_text(inherited, &drawn, pen)?;
        }
        Ok(bytes)
    }

    /// Counts the outline usvg strokes a span of `drawn` glyphs into, each
    /// glyph's outline moved, or rotated, to where its text element may lay
    /// it out.
    ///
    /// # Errors
    ///
    /// [`Limit::Memory`] for glyphs stretched to a text length, by a factor
    /// not known before layout, besides [`stroke::outline`]'s.
    fn stroke_text(
        &mut self,
        inherited: &Inherited<'a>,
        drawn: &[Option<Glyph>],
        pen: Pen,
    ) -> Result<(), ProviderError> {
        if inherited.stretched {
            return Err(too_big());
        }
        let size = f32::from_bits(inherited.font);
        let reach = coarse(f32::from_bits(inherited.reach));
        let place = if inherited.rotated {
            Place::Bounded {
                scale: 1.0,
                shift: reach,
            }
        } else {
            Place::Moved { magnitude: reach }
        };
        let mut verbs = 0u64;
        for &glyph in drawn.iter().flatten() {
            let key = (
                Outlined::Glyph(glyph.face, glyph.id, size.to_bits()),
                pen.width.to_bits(),
                pen.round,
                place_key(place),
            );
            let count = if let Some(&count) = self.outlines.get(&key) {
                count
            } else {
                self.count_strokes(u64::from(glyph.segments))?;
                let count = match self.glyphs.outline(glyph, size) {
                    Some(outline) => {
                        stroke::outline(&outline, pen, place, self.budget / VERB_BYTES)?
                    }
                    None => 0,
                };
                self.outlines.insert(key, count);
                count
            };
            verbs = verbs.saturating_add(count);
        }
        self.outline(verbs)
    }

    /// Bounds where usvg lays out the glyphs of the `text` element `node`,
    /// which inherits `parent`, and hands the bounds to its content in
    /// `inherited`: how far from the origin a glyph may lie, at most its
    /// largest position, every shift, and twice every advance, which text
    /// anchoring may undo; and whether a glyph may be rotated, along a path,
    /// by `rotate` or top to bottom, or stretched to a text length.
    fn layout(
        &mut self,
        node: Node<'a, 'input>,
        parent: Inherited<'a>,
        inherited: &mut Inherited<'a>,
    ) -> Result<(), ProviderError> {
        let percent = self.percent_of(inherited);
        let mut rotated = inherited.vertical;
        let mut lengths = false;
        let mut adjusted = node.ancestors().any(stretches);
        let (mut x, mut y, mut carry, mut largest) = (0.0f32, 0.0f32, 0.0f32, 0.0f32);
        // Each element with what it inherits, how far below the text it
        // lies, and the shifts of its baseline usvg resolves through every
        // ancestor, its own included, for each text node within.
        let mut stack = vec![(node, parent, 0u64, 0u64)];
        while let Some((element, parent, below, shifts)) = stack.pop() {
            self.walked += 1;
            let own = self.hands(parent, element)?;
            let font = f32::from_bits(own.font);
            largest = largest.max(font);
            let level = self.level.saturating_add(below);
            // usvg parses each of these lists for every copy it lays out,
            // resolving every length in `em` or `ex` through every
            // ancestor.
            let mut listed = 0u64;
            let mut em = 0u64;
            for name in ["x", "y", "dx", "dy", "rotate", "textLength"] {
                if let Some(list) = tree::attribute(element, name) {
                    listed = listed.saturating_add(list.len() as u64);
                    em = em.saturating_add(u64::from(list_lengths(list).1));
                }
            }
            self.spend(listed.saturating_mul(LIST_TEXT_NANOS))?;
            self.walk(em.saturating_mul(EM_WALK_NANOS), level)?;
            let shifted = own.local[BASELINE_SLOT].is_some_and(|(value, _)| {
                Length::from_str(value.0.trim()).is_ok_and(|length| {
                    matches!(
                        length.unit,
                        LengthUnit::Em | LengthUnit::Ex | LengthUnit::Percent
                    )
                })
            });
            let shifts = shifts.saturating_add(u64::from(shifted));
            let list = |name: &str| {
                tree::attribute(element, name)
                    .into_iter()
                    .flat_map(LengthListParser::from)
                    .filter_map(Result::ok)
                    .map(move |length| resolve(length, font, percent))
            };
            x = x.max(list("x").fold(0.0, f32::max));
            y = y.max(list("y").fold(0.0, f32::max));
            carry += list("dx").sum::<f32>()
                + list("dy").sum::<f32>()
                + 2.0 * list("textLength").sum::<f32>();
            carry += own.local[BASELINE_SLOT]
                .map_or(0.0, |(value, _)| baseline_shift(value.0, font, percent));
            rotated |= tree::attribute(element, "rotate").is_some();
            lengths |= tree::attribute(element, "textLength").is_some();
            adjusted |= stretches(element);
            if element.has_tag_name("textPath") {
                rotated = true;
                carry += self.path_reach(element)?;
            }
            let advance =
                ADVANCE_REACH * font + f32::from_bits(own.letter) + f32::from_bits(own.word);
            // usvg makes a `tref` a span holding one text node of the text
            // it copies.
            if element.has_tag_name("tref")
                && self.tree.trefs.contains(&element.id())
                && let Some((_, copied)) = self.copied(element)?.0
            {
                let characters = copied.chars;
                if characters > 0 {
                    carry += 2.0 * characters as f32 * advance;
                    self.walk(
                        TEXT_NODE_WALK_NANOS.saturating_add(shifts.saturating_mul(EM_WALK_NANOS)),
                        level,
                    )?;
                }
            }
            for child in element.children() {
                if child.is_element() {
                    // Only spans usvg keeps place glyphs: never a `text`
                    // within this one.
                    if self.tree.kept.contains(&child.id()) {
                        stack.push((child, own, below.saturating_add(1), shifts));
                    }
                } else if child.is_text()
                    && let Some(text) = child.text()
                {
                    carry += 2.0 * text.chars().count() as f32 * advance;
                    self.walk(
                        TEXT_NODE_WALK_NANOS.saturating_add(shifts.saturating_mul(EM_WALK_NANOS)),
                        level,
                    )?;
                }
            }
        }
        inherited.text = true;
        // Alignment to a baseline may move a glyph by its font size.
        inherited.reach = (x + y + carry + ADVANCE_REACH * largest).to_bits();
        inherited.rotated = rotated;
        inherited.stretched = lengths && adjusted;
        Ok(())
    }

    /// How far from the origin the path a `textPath` follows reaches, its
    /// own transform applied as usvg applies it.
    fn path_reach(&mut self, text_path: Node<'a, 'input>) -> Result<f32, ProviderError> {
        let Some(target) = tree::href(text_path).and_then(|id| self.link(id)) else {
            return Ok(0.0);
        };
        let declared = self.cascade(target)?.declared;
        let bound = Bound::of(&placed(
            Inherited::default(),
            target,
            &declared,
            self.percent,
        ));
        let inherited = self.context(target)?;
        let shape = self.shape(target, &inherited);
        Ok(bound.shift + bound.scale * shape.magnitude)
    }

    /// What converting the path a `textPath` follows holds, once more for
    /// each `textPath`, counting the time a percentage `startOffset` takes
    /// to measure the whole path, which usvg spends with or without fonts.
    fn followed(&mut self, text_path: Node<'a, 'input>) -> Result<u64, ProviderError> {
        let Some(shape) = self.path_of(text_path)? else {
            return Ok(0);
        };
        if shape.runaway {
            return Err(too_big());
        }
        if tree::attribute(text_path, "startOffset").is_some_and(|offset| offset.contains('%'))
            && let Some(course) = self.course(text_path)?
        {
            self.spend(course.lengthening())?;
        }
        Ok(shape.points.saturating_mul(POINT_BYTES))
    }

    /// The clip paths, masks and filters `node` converts for itself, which
    /// it hands its children as `handed`.
    fn own(
        &mut self,
        node: Node<'a, 'input>,
        handed: &Inherited<'a>,
        depth: usize,
    ) -> Result<u64, ProviderError> {
        let mut bytes = 0u64;
        for (slot, edge) in Edge::OWN {
            if let Some((list, _)) = handed.local[slot] {
                match edge {
                    Edge::Filter => self.regions(node, list, handed)?,
                    Edge::Mask => self.masked(node, list, handed)?,
                    _ => {}
                }
                let callers = self.callers();
                bytes = bytes.saturating_add(self.listed(node, list, edge, depth)?);
                self.resolve_callers(callers, handed, node, depth)?;
            }
        }
        Ok(bytes)
    }

    /// What `node` converts for the value `list` of the property it
    /// follows by `edge`, each time: a clip path's or mask's one link, or
    /// every filter a filter list names or builds, with the time usvg takes
    /// to look each name up and to build each filter function. A list is
    /// read once, whatever elements hold it, however many copies convert
    /// it, unless a link usvg drops makes its price depend on the element
    /// and what is open around it.
    fn listed(
        &mut self,
        node: Node<'a, 'input>,
        list: Spelled<'a>,
        edge: Edge,
        depth: usize,
    ) -> Result<u64, ProviderError> {
        let key = (node.id(), list, edge);
        let around = self.frame();
        let conditions = self.conditions;
        let known = self
            .lists
            .get(&(list, edge, conditions))
            .map(|&priced| (priced, false));
        if let Some((priced, dropped)) = known.or_else(|| {
            self.scoped_lists
                .get(&(key, around, conditions))
                .map(|&priced| (priced, true))
        }) {
            self.dropped |= dropped;
            self.add_counts(priced.counts, 1);
            self.check_callers()?;
            self.replay_transient(priced.transient);
            self.spend(priced.nanos)?;
            self.walk(priced.per_level, self.level)?;
            return Ok(priced.bytes);
        }
        let (nanos, outer) = (self.nanos, std::mem::take(&mut self.dropped));
        let before = self.built;
        let held = self.open_transient();
        let priced = self.read_list(node, list.0, edge, depth);
        let transient = self.close_transient(held);
        let dropped = self.dropped;
        self.dropped |= outer;
        let priced = priced?;
        self.collect(edge, priced.built);
        let priced = Resource {
            nanos: self.nanos - nanos,
            counts: self.counted_since(before),
            transient,
            ..priced
        };
        if dropped {
            self.scoped_lists.insert((key, around, conditions), priced);
        } else {
            self.lists.insert((list, edge, conditions), priced);
        }
        self.walk(priced.per_level, self.level)?;
        Ok(priced.bytes)
    }

    /// Counts `built` more clip paths, masks or filters, by `edge`, which
    /// usvg collects once its tree is built.
    fn collect(&mut self, edge: Edge, built: u64) {
        let kind = match edge {
            Edge::ClipPath => Collected::ClipPath,
            Edge::Mask => Collected::Mask,
            _ => Collected::Filter,
        };
        self.count(kind, built);
    }

    /// Counts `built` more distinct ones of `kind`, each visited once.
    fn count(&mut self, kind: Collected, built: u64) {
        for index in [kind as usize, KINDS + kind as usize] {
            self.built[index] = self.built[index].saturating_add(built);
        }
    }

    /// Counts `visits` more visits to ones of `kind` already counted.
    fn visit(&mut self, kind: Collected, visits: u64) {
        let index = KINDS + kind as usize;
        self.built[index] = self.built[index].saturating_add(visits);
    }

    /// Counts what `counts` holds, `times` over.
    fn add_counts(&mut self, counts: Counts, times: u64) {
        for (count, add) in self.built.iter_mut().zip(counts) {
            *count = count.saturating_add(add.saturating_mul(times));
        }
    }

    /// What has been counted since the counts were `before`.
    fn counted_since(&self, before: Counts) -> Counts {
        let mut since = self.built;
        for (count, was) in since.iter_mut().zip(before) {
            *count = count.saturating_sub(was);
        }
        since
    }

    /// Starts taking a price kept for reuse: what it holds only while it
    /// converts is measured from what is held so far. Answers the most
    /// held before, for [`Self::close_transient`].
    fn open_transient(&mut self) -> u64 {
        std::mem::replace(&mut self.transient, self.pending)
    }

    /// Ends taking a price, answering the most it held at once beyond what
    /// was held when it began.
    fn close_transient(&mut self, outer: u64) -> u64 {
        let within = self.transient.saturating_sub(self.pending);
        self.transient = self.transient.max(outer);
        within
    }

    /// Reuses a price that held `within` at most beyond what was held when
    /// it was taken, on top of what is held now.
    fn replay_transient(&mut self, within: u64) {
        self.transient = self.transient.max(self.pending.saturating_add(within));
    }

    /// Reads `list` for [`Self::listed`] as usvg parses it.
    fn read_list(
        &mut self,
        node: Node<'a, 'input>,
        list: &'a str,
        edge: Edge,
        depth: usize,
    ) -> Result<Resource, ProviderError> {
        let mut bytes = 0u64;
        if edge != Edge::Filter {
            // One link, and nothing after it.
            let mut built = 0;
            if let Ok(link) = FuncIRI::from_str(list) {
                bytes = self.reference(link.0, node, edge, depth)?.bytes;
                built = 1;
            }
            return Ok(Resource {
                bytes,
                built,
                ..Resource::default()
            });
        }
        // usvg builds every filter before a value it cannot parse, holding
        // them through the conversions of those after, then drops them
        // all, and the list with them, which then builds nothing it
        // collects. A filter an element names stays in its cache to the
        // end, a bounding-box one under an id of its own; a function, and
        // the list's slot for each, go. What the filters it names build
        // within is counted all the same, as what is converted once there
        // is never counted again.
        let malformed = FilterValueListParser::from(list).any(|value| value.is_err());
        let base = self.pending;
        let (mut built, mut held, mut walks) = (0u64, 0u64, 0u64);
        for value in FilterValueListParser::from(list) {
            let Ok(value) = value else {
                break;
            };
            let (kept, dropped) = if let FilterValue::Url(id) = value {
                // Only a link to a filter builds one.
                if self
                    .link(id)
                    .is_some_and(|linked| linked.has_tag_name("filter"))
                {
                    built += 1;
                }
                self.spend(FILTER_REF_NANOS)?;
                let resource = self.reference(id, node, edge, depth)?;
                (resource.bytes, LIST_SLOT_BYTES)
            } else {
                built += 1;
                self.spend(FILTER_FUNCTION_NANOS)?;
                // Each length in `em` or `ex` resolves the font size
                // through every ancestor, and a shadow without a colour
                // looks for one through them.
                let relative = |length: &Length| {
                    u64::from(matches!(length.unit, LengthUnit::Em | LengthUnit::Ex))
                };
                walks = walks.saturating_add(match &value {
                    FilterValue::Blur(std_dev) => relative(std_dev),
                    FilterValue::DropShadow {
                        color,
                        dx,
                        dy,
                        std_dev,
                    } => {
                        relative(dx) + relative(dy) + relative(std_dev) + u64::from(color.is_none())
                    }
                    _ => 0,
                });
                (0, FILTER_FUNCTION_BYTES)
            };
            if malformed {
                bytes = bytes.saturating_add(kept);
                held = held.saturating_add(dropped);
                self.pending = base.saturating_add(held);
                self.transient = self.transient.max(self.pending);
            } else if dropped != LIST_SLOT_BYTES {
                // A list that parses keeps its filters, the functions too.
                bytes = bytes.saturating_add(kept).saturating_add(dropped);
            } else {
                bytes = bytes.saturating_add(kept);
            }
        }
        self.pending = base;
        if malformed {
            built = 0;
        }
        Ok(Resource {
            bytes,
            built,
            per_level: walks.saturating_mul(EM_WALK_NANOS),
            ..Resource::default()
        })
    }

    /// The markers a shape copies at its vertices, with `paints`, the
    /// bytes of its fill and stroke and what each builds that usvg
    /// collects, which each copy of a marker's shape painting with them
    /// copies.
    fn marked(
        &mut self,
        node: Node<'a, 'input>,
        inherited: &Inherited<'a>,
        paints: [PaintCost; 2],
        depth: usize,
    ) -> Result<u64, ProviderError> {
        let shape = self.shape(node, inherited);
        // Every vertex usvg may place a marker on, and the two ends.
        let vertices = shape.segments.saturating_add(shape.moves).saturating_add(2);
        let mut bytes = 0u64;
        for (index, copies) in [(MARKER_START, 1), (MARKER_MID, vertices), (MARKER_END, 1)] {
            let Some(id) = inherited.refs[index] else {
                continue;
            };
            if let Some(marker) = self.link(id.0).filter(|link| link.has_tag_name("marker")) {
                // usvg resolves its lengths against its own font size.
                let font = f32::from_bits(self.context(marker)?.font);
                sized_marker(marker, inherited, self.percent_of(inherited), font)?;
            }
            // usvg converts the marker with the shape's fill and stroke
            // standing for the context's, in a state it clones.
            let outer = self.conditions.context_dashes;
            self.conditions.context_dashes = if pen(inherited).is_some() {
                inherited.dashes
            } else {
                0
            };
            let marker = self.reference(id.0, node, Edge::Marker, depth);
            self.conditions.context_dashes = outer;
            let marker = marker?;
            // Its shapes painting with this shape's paints, through the
            // copies within it too, count for this shape alone.
            let shapes = [marker.counts[MARKED_FILLS], marker.counts[MARKED_STROKES]];
            let mut own = marker.counts;
            for slot in [MARKED_FILLS, MARKED_STROKES] {
                self.built[slot] = self.built[slot].saturating_sub(marker.counts[slot]);
                own[slot] = 0;
            }
            let mut each = marker.bytes;
            // Converting the marker once is counted already.
            self.spend(marker.nanos.saturating_mul(copies - 1))?;
            self.add_counts(own, copies - 1);
            self.check_callers()?;
            // Each copy of each such shape gets its own copy of the paint,
            // with the paint servers within it; a paint that stands for an
            // outer marker's or caller's passes them on.
            for (&shapes, paint) in shapes.iter().zip(paints) {
                let shapes_here = shapes.saturating_mul(copies);
                match paint {
                    PaintCost::None => {}
                    PaintCost::Paint(paint, counts) => {
                        each = each.saturating_add(shapes.saturating_mul(paint));
                        self.add_counts(counts, shapes_here);
                        if shapes > 0 {
                            self.capture(paint, counts)?;
                        }
                    }
                    PaintCost::Standing(standing) => {
                        self.built[standing] = self.built[standing].saturating_add(shapes_here);
                    }
                }
            }
            bytes = bytes.saturating_add(each.saturating_mul(copies));
            if marker.bytes > 0
                && let Some(marker) = self.link(id.0)
            {
                // Unless it overflows, usvg clips the marker with one clip
                // path for the shape, which each copy holds.
                let overflow = self.context(marker)?.local[OVERFLOW_SLOT];
                if matches!(
                    overflow.map(|(value, _)| value.0),
                    None | Some("hidden" | "scroll")
                ) {
                    bytes = bytes.saturating_add(CLIP_BYTES);
                    self.count(Collected::ClipPath, 1);
                    self.visit(Collected::ClipPath, copies - 1);
                }
                self.placed_marker(marker, inherited, &shape, depth)?;
            }
        }
        Ok(bytes)
    }

    /// Prices again, for what usvg strokes in absolute coordinates, a
    /// marker's content placed at a shape's vertices: moved there, rotated
    /// to its `orient`, and scaled by the stroke width and view box.
    fn placed_marker(
        &mut self,
        marker: Node<'a, 'input>,
        inherited: &Inherited<'a>,
        shape: &Shape,
        depth: usize,
    ) -> Result<(), ProviderError> {
        // usvg resolves its lengths against its own font size.
        let font = f32::from_bits(self.context(marker)?.font);
        let percent = self.percent_of(inherited);
        let length = |name: &str, default: f32| {
            tree::attribute(marker, name)
                .and_then(|value| length(value, font, percent))
                .unwrap_or(default)
        };
        let units = if tree::attribute(marker, "markerUnits") == Some("userSpaceOnUse") {
            1.0
        } else {
            f32::from_bits(inherited.width)
        };
        let (view, origin) = match tree::attribute(marker, "viewBox")
            .and_then(|value| ViewBox::from_str(value).ok())
        {
            Some(view_box) => (
                viewport_scale(
                    length("markerWidth", 3.0),
                    length("markerHeight", 3.0),
                    &view_box,
                ),
                narrow(view_box.x.abs() + view_box.y.abs()),
            ),
            None => (1.0, 0.0),
        };
        let rotating = tree::attribute(marker, "orient").is_some_and(|orient| orient.trim() != "0");
        let mut bound = Bound::of(inherited)
            .moved(shape.magnitude)
            .scaled(units * view)
            .moved(length("refX", 0.0) + length("refY", 0.0) + origin)
            .coarse();
        bound.skewed |= rotating;
        if !bound.skewed
            || !self
                .markers
                .insert((marker.id(), bound.scale.to_bits(), bound.shift.to_bits()))
        {
            return Ok(());
        }
        let mut context = self.context(marker)?;
        bound.store(&mut context);
        let level = self.level_of(marker);
        self.fixed_level(level, |survey| {
            for child in marker.children().filter(Node::is_element) {
                survey.element(child, context, depth + 1)?;
            }
            Ok(())
        })
    }

    /// What `from` copies by naming `id` through `edge`: the resource's
    /// content, priced once, or nothing when conversion would not follow it.
    fn reference(
        &mut self,
        id: &'a str,
        from: Node<'a, 'input>,
        edge: Edge,
        depth: usize,
    ) -> Result<Resource, ProviderError> {
        let Some(node) = self.link(id) else {
            return Ok(Resource::default());
        };
        if !edge.reaches(node.tag_name().name()) {
            return Ok(Resource::default());
        }
        let conditions = self.conditions;
        if let Some(&resource) = self.resources.get(&(node.id(), conditions)) {
            self.add_counts(again(resource.counts, edge), 1);
            self.check_callers()?;
            self.replay_transient(resource.transient);
            self.spend(resource.nanos)?;
            return Ok(resource);
        }
        let around = self.frame();
        if let Some(&resource) = self.scoped.get(&(node.id(), edge, around, conditions)) {
            self.dropped = true;
            self.add_counts(again(resource.counts, edge), 1);
            self.check_callers()?;
            self.replay_transient(resource.transient);
            self.spend(resource.nanos)?;
            return Ok(resource);
        }
        if self.open.iter().any(|&(open, _, _)| open == node.id()) {
            if self.dropped_by_usvg(from, node.id(), edge)? {
                self.dropped = true;
                return Ok(Resource::default());
            }
            return Err(cycle());
        }
        let (nanos, before) = (self.nanos, self.built);
        let outer = self.open_frame(node.id(), edge, from);
        let held = self.open_transient();
        let resource = self.content(node, depth + 1);
        let transient = self.close_transient(held);
        let dropped = self.close_frame(outer);
        let resource = Resource {
            nanos: self.nanos - nanos,
            counts: self.counted_since(before),
            transient,
            ..resource?
        };
        if dropped {
            self.scoped
                .insert((node.id(), edge, around, conditions), resource);
        } else {
            self.resources.insert((node.id(), conditions), resource);
        }
        Ok(resource)
    }

    /// The number of the innermost open frame, or none's.
    fn frame(&self) -> u64 {
        self.frames.last().copied().unwrap_or(0)
    }

    /// Opens a frame for `node` reached by `edge` from `from`, answering
    /// whether a reference was dropped before it, for
    /// [`Self::close_frame`].
    fn open_frame(&mut self, node: NodeId, edge: Edge, from: Node<'a, 'input>) -> bool {
        self.framed += 1;
        self.open.push((node, edge, from));
        self.frames.push(self.framed);
        std::mem::take(&mut self.dropped)
    }

    /// Closes the innermost frame, answering whether a reference was
    /// dropped within it.
    fn close_frame(&mut self, outer: bool) -> bool {
        self.open.pop();
        self.frames.pop();
        let dropped = self.dropped;
        self.dropped |= outer;
        dropped
    }

    /// Whether usvg drops a reference from `from` to `target`, already
    /// being priced, by `edge`, as its marker stack and `fix_recursive_*`
    /// passes do: a marker named inside its own content; a link of a
    /// pattern's fill or stroke, or a clip path's, mask's or filter's own
    /// kind, that an element within it declares, naming it directly or
    /// through what it names, where an element declares a link back; and
    /// an `feImage` target whose own filter names the filter the `feImage`
    /// lies in. Every other cycle recurses without end in usvg.
    fn dropped_by_usvg(
        &mut self,
        from: Node<'a, 'input>,
        target: NodeId,
        edge: Edge,
    ) -> Result<bool, ProviderError> {
        if edge == Edge::Marker {
            return Ok(self
                .open
                .iter()
                .any(|&(open, reached, _)| open == target && reached == Edge::Marker));
        }
        // usvg checks copies of `use` content as the resource's own.
        let mut resources = self
            .open
            .iter()
            .rev()
            .filter(|(_, reached, _)| *reached != Edge::Use);
        let (Some(&(top, reached, opener)), below) = (resources.next(), resources.next().copied())
        else {
            return Ok(false);
        };
        if reached == Edge::Image {
            return Ok(edge == Edge::Filter
                && from.id() == top
                && opener
                    .parent_element()
                    .is_some_and(|filter| filter.id() == target));
        }
        let Some(index) = edge.property() else {
            return Ok(false);
        };
        if top == target {
            return Ok(self.declared_link(from, index, top)? == Some(target));
        }
        Ok(reached == edge
            && below.is_some_and(|(below, _, _)| below == target)
            && self.declared_link(opener, index, target)? == Some(top)
            && self.declared_link(from, index, top)? == Some(target))
    }

    /// What usvg's `fix_recursive_*` passes read for `from`'s value of the
    /// property at `index` within `resource`: what the value links to, as
    /// the element declaring it holds it, when that lies within the
    /// resource in usvg's tree, copies included.
    fn declared_link(
        &mut self,
        from: Node<'a, 'input>,
        index: usize,
        resource: NodeId,
    ) -> Result<Option<NodeId>, ProviderError> {
        let path = self.tree_path(from)?;
        let mut declaring = None;
        for (at, &node) in path.iter().enumerate() {
            let cascade = self.cascade(node)?;
            if cascade.declared[index].is_some() || cascade.inherits & 1 << index != 0 {
                declaring = Some(at);
                break;
            }
            if node.id() == resource {
                return Ok(None);
            }
        }
        let Some(at) = declaring else {
            return Ok(None);
        };
        let above = &path[at..];
        if !above.iter().any(|node| node.id() == resource) {
            return Ok(None);
        }
        let handed = self.tree_context(above)?;
        let id = if matches!(index, FILL | STROKE) {
            handed.refs[index]
                .map(|id| id.0)
                .filter(|id| *id != CONTEXT_FILL && *id != CONTEXT_STROKE)
        } else {
            LOCAL
                .iter()
                .position(|&each| each == index)
                .and_then(|slot| handed.local[slot])
                .and_then(|(value, _)| FuncIRI::from_str(value.0).ok())
                .map(|link| link.0)
        };
        Ok(id.and_then(|id| self.link(id)).map(|node| node.id()))
    }

    /// What the first element of `path`, its ancestry in usvg's tree from
    /// [`Self::tree_path`], hands its children there.
    fn tree_context(&mut self, path: &[Node<'a, 'input>]) -> Result<Inherited<'a>, ProviderError> {
        if !self
            .open
            .iter()
            .any(|&(_, reached, _)| reached == Edge::Use)
        {
            return self.context(path[0]);
        }
        let mut inherited = Inherited::default();
        for &element in path.iter().rev() {
            inherited = self.hands(inherited, element)?;
        }
        Ok(inherited)
    }

    /// `node` and its ancestors in usvg's tree as far as what is open goes,
    /// `node` lying in what opened last: above the root of a copy being
    /// priced, the `use` that makes it, and in what lies around that; but
    /// above a resource being priced, which usvg converts where the XML
    /// holds it, the XML's ancestors, whatever copies are open.
    fn tree_path(&self, node: Node<'a, 'input>) -> Result<Vec<Node<'a, 'input>>, ProviderError> {
        let mut path = Vec::new();
        let mut frames = self.open.len();
        let mut next = Some(node);
        while let Some(element) = next {
            if path.len() > 2 * MAX_DEPTH {
                return Err(too_big());
            }
            path.push(element);
            next = match self.open[..frames]
                .iter()
                .rposition(|&(open, _, _)| open == element.id())
            {
                Some(at) if self.open[at].1 == Edge::Use => {
                    frames = at;
                    Some(self.open[at].2)
                }
                Some(_) => {
                    frames = 0;
                    element.parent_element()
                }
                None => element.parent_element(),
            };
        }
        Ok(path)
    }

    /// Whether the stop `stop` may cascade a `stop-color` of
    /// `currentColor`: its attribute, its `style` or a rule says so, or
    /// says `inherit`, which usvg resolves from the gradient around.
    fn current_color(&self, stop: Node) -> bool {
        self.current_stops
            || tree::attribute(stop, "stop-color").is_some_and(current)
            || stop.attribute("style").is_some_and(|style| {
                DeclarationTokenizer::from(style).any(|declaration| {
                    declaration.name == "stop-color" && current(declaration.value)
                })
            })
    }

    /// What converting a resource's content builds, at the resource's own
    /// level of usvg's tree. Its absolute transforms start over at the
    /// resource, as usvg's do.
    fn content(&mut self, node: Node<'a, 'input>, depth: usize) -> Result<Resource, ProviderError> {
        let level = self.level_of(node);
        self.fixed_level(level, |survey| survey.content_here(node, depth))
    }

    /// [`Self::content`] at the resource's level.
    fn content_here(
        &mut self,
        node: Node<'a, 'input>,
        depth: usize,
    ) -> Result<Resource, ProviderError> {
        let name = node.tag_name().name();
        if matches!(name, "linearGradient" | "radialGradient") {
            let stops: Vec<Node> = node
                .children()
                .filter(|child| {
                    self.tree.kept.contains(&child.id()) && tree::known(*child) == Some("stop")
                })
                .collect();
            // A gradient without stops takes its template's.
            return match tree::href(node) {
                Some(template) if stops.is_empty() => {
                    self.reference(template, node, Edge::Template, depth)
                }
                _ => {
                    // usvg converts the stops at every conversion, a
                    // gradient that comes out a color uncached, removing
                    // the middle of three with equal offsets one by one.
                    if !narrowed_offsets(&stops) {
                        return Err(too_big());
                    }
                    let count = stops.len() as u64;
                    self.spend(stop_removals(&stops).saturating_mul(count) / STOP_MOVES_PER_NANO)?;
                    // A stop of `currentColor` looks for its colour through
                    // every ancestor.
                    for stop in stops {
                        if self.current_color(stop) {
                            let level = self.level_of(stop);
                            self.walk(INHERIT_WALK_NANOS, level)?;
                        }
                    }
                    Ok(Resource {
                        bytes: count.saturating_mul(STOP_BYTES),
                        ..Resource::default()
                    })
                }
            };
        }
        if name == "pattern"
            && !node
                .children()
                .any(|child| self.tree.kept.contains(&child.id()))
            && let Some(template) = tree::href(node)
        {
            // A pattern without content takes its template's.
            return self.reference(template, node, Edge::Template, depth);
        }
        if name == "filter"
            && !node
                .children()
                .any(|child| self.tree.kept.contains(&child.id()))
            && let Some(template) = tree::href(node)
        {
            // A filter without primitives takes the first of its templates'
            // that has some, while they are filters, and converts them,
            // with all they build, at every conversion.
            if self
                .link(template)
                .is_some_and(|linked| linked.has_tag_name("filter"))
            {
                return self.reference(template, node, Edge::Primitives, depth);
            }
            return Ok(Resource::default());
        }
        let mut bytes = 0u64;
        // A clip path or mask can be clipped or masked in turn.
        if matches!(name, "clipPath" | "mask") {
            let local = self.context(node)?.local;
            let edge = if name == "mask" {
                Edge::Mask
            } else {
                Edge::ClipPath
            };
            let (slot, kind) = if name == "mask" {
                (1, Collected::Mask)
            } else {
                (0, Collected::ClipPath)
            };
            // One link, read as usvg reads it, and nothing after it.
            if let Some((value, _)) = local[slot]
                && let Ok(FuncIRI(id)) = FuncIRI::from_str(value.0)
            {
                bytes = bytes.saturating_add(self.reference(id, node, edge, depth)?.bytes);
                // usvg collects the linked one beside this one.
                if self
                    .link(id)
                    .is_some_and(|linked| edge.reaches(linked.tag_name().name()))
                {
                    self.count(kind, 1);
                }
            }
        }
        let mut inherited = self.context(node)?;
        inherited.clipped = name == "clipPath";
        inherited.sizing = self.conditions.sizing;
        inherited.context_dashes = self.conditions.context_dashes;
        rebase(&mut inherited, f32::from_bits(self.conditions.percent));
        inherited.context = match name {
            "marker" => [Some(Spelled(MARKED_FILL)), Some(Spelled(MARKED_STROKE))],
            "mask" | "pattern" | "filter" => {
                [Some(Spelled(CALLER_FILL)), Some(Spelled(CALLER_STROKE))]
            }
            _ => inherited.context,
        };
        inherited.unbounded = match name {
            "marker" | "pattern" => true,
            "mask" => tree::attribute(node, "maskContentUnits")
                .is_some_and(|units| units.trim() == "objectBoundingBox"),
            _ => false,
        };
        // What converts the content holds the state it cloned for it.
        let base = self.pending;
        self.hold_context_dashes(inherited.context_dashes);
        for child in node.children().filter(Node::is_element) {
            bytes = bytes.saturating_add(self.element(child, inherited, depth + 1)?);
        }
        self.pending = base;
        if name == "filter" {
            bytes = bytes.saturating_add(self.primitive_payloads(node)?);
        }
        Ok(Resource {
            bytes,
            ..Resource::default()
        })
    }

    /// What usvg allocates for the primitives of `filter` each time it
    /// converts it, beyond their elements: every number list it parses,
    /// kept or not, at 8 bytes a number for the list's growth, and the time
    /// parsing takes; each `result` name, which it copies twice; and each
    /// input name, which it copies, and for an input missing or naming no
    /// earlier result, the previous primitive's result it clones instead,
    /// having compared the name with every earlier result.
    fn primitive_payloads(&mut self, filter: Node<'a, 'input>) -> Result<u64, ProviderError> {
        let mut bytes = 0u64;
        // Every earlier result, and those named, which a generated name
        // skips, with the index the next generated name takes.
        let mut results: HashSet<Cow<str>> = HashSet::new();
        let mut named: HashSet<&str> = HashSet::new();
        let mut index = 1u64;
        // The earlier results by length, which a name is compared with
        // byte by byte when its length is theirs.
        let mut lengths: HashMap<u64, u64> = HashMap::new();
        let mut earlier = 0u64;
        let mut previous = None;
        let (mut compared, mut compared_bytes) = (0u64, 0u64);
        for child in filter.children() {
            let Some(name) = tree::known(child).filter(|name| PRIMITIVES.contains(name)) else {
                continue;
            };
            if (name == "feConvolveMatrix" && !orderable(child)) || !readable(child, name) {
                return Err(too_big());
            }
            let lists: &[&str] = match name {
                "feColorMatrix" => &["values"],
                "feConvolveMatrix" => &["kernelMatrix"],
                "feMorphology" => &["radius"],
                "feTurbulence" => &["baseFrequency"],
                _ => &[],
            };
            let functions = (name == "feComponentTransfer")
                .then(|| {
                    child
                        .children()
                        .filter(|function| tree::known(*function).is_some())
                })
                .into_iter()
                .flatten()
                .filter_map(|function| tree::attribute(function, "tableValues"));
            for list in lists
                .iter()
                .filter_map(|&list| tree::attribute(child, list))
                .chain(functions)
            {
                let numbers = NumberListParser::from(list)
                    .take_while(Result::is_ok)
                    .count() as u64;
                bytes = bytes.saturating_add(numbers.saturating_mul(8));
                self.spend((list.len() as u64).saturating_mul(LIST_TEXT_NANOS))?;
            }
            let inputs: &[&str] = match name {
                "feBlend" | "feComposite" | "feDisplacementMap" => &["in", "in2"],
                "feFlood" | "feImage" | "feTurbulence" | "feMerge" => &[],
                _ => &["in"],
            };
            // A merge takes an input from each child usvg's parse keeps,
            // whatever it is.
            let merged: Vec<Option<&str>> = if name == "feMerge" {
                child
                    .children()
                    .filter(|node| self.tree.kept.contains(&node.id()))
                    .map(|node| tree::attribute(node, "in"))
                    .collect()
            } else {
                Vec::new()
            };
            for input in inputs
                .iter()
                .map(|&input| tree::attribute(child, input))
                .chain(merged)
            {
                let copied = match input {
                    None => previous.unwrap_or(0),
                    Some(
                        "SourceGraphic" | "SourceAlpha" | "BackgroundImage" | "BackgroundAlpha"
                        | "FillPaint" | "StrokePaint",
                    ) => 0,
                    Some(input) => {
                        compared = compared.saturating_add(earlier);
                        let length = input.len() as u64;
                        compared_bytes = compared_bytes.saturating_add(
                            lengths
                                .get(&length)
                                .copied()
                                .unwrap_or(0)
                                .saturating_mul(length),
                        );
                        let unknown = if results.contains(input) {
                            0
                        } else {
                            previous.unwrap_or(0)
                        };
                        (input.len() as u64).saturating_add(unknown)
                    }
                };
                bytes = bytes.saturating_add(copied);
            }
            index += 1;
            let (result, length) = match tree::attribute(child, "result") {
                Some(result) => {
                    named.insert(result);
                    results.insert(Cow::Borrowed(result));
                    (result.len() as u64, result.len() as u64)
                }
                // `result` and the next number no result is named by.
                None => {
                    let mut generated = format!("result{}", index - 1);
                    while named.contains(generated.as_str()) {
                        generated = format!("result{index}");
                        index += 1;
                    }
                    let length = generated.len() as u64;
                    results.insert(Cow::Owned(generated));
                    (RESULT_NAME_BYTES, length)
                }
            };
            *lengths.entry(length).or_default() += 1;
            bytes = bytes.saturating_add(result.saturating_mul(2));
            previous = Some(result);
            earlier += 1;
        }
        self.spend(
            compared
                .saturating_mul(COLLECT_PAIR_NANOS)
                .saturating_add(compared_bytes / COMPARED_BYTES_PER_NANO),
        )?;
        Ok(bytes)
    }

    /// A `use` or `feImage` target, copied whole with what the reference
    /// hands it: a `use` its own context, an `feImage` the target's.
    fn instance(
        &mut self,
        id: &'a str,
        reference: Node<'a, 'input>,
        inherited: Inherited<'a>,
        depth: usize,
    ) -> Result<u64, ProviderError> {
        let edge = if reference.has_tag_name("use") {
            Edge::Use
        } else {
            Edge::Image
        };
        // A `use` names the first element of the XML with the id, which
        // usvg copies when it knows it; an `feImage` names a link.
        let target = match edge {
            Edge::Use => self
                .tree
                .ids
                .get(id)
                .map(|&(node, _)| node)
                .filter(|&node| tree::known(node).is_some()),
            _ => self.link(id),
        };
        let Some(node) = target else {
            return Ok(0);
        };
        if edge == Edge::Use {
            self.spend(self.tree.search(node))?;
        }
        let inherited = match (edge, node.parent_element()) {
            // usvg keeps the size a `use` gives an `svg` for every `svg`
            // within, until another such `use`.
            (Edge::Use, _) if node.has_tag_name("svg") => Inherited {
                sizing: Sizing {
                    given: tree::attribute(reference, "width").is_some()
                        || tree::attribute(reference, "height").is_some(),
                    size: inherited.size,
                },
                ..inherited
            },
            (Edge::Use, _) => inherited,
            // A span of copied text inherits through the `use` that
            // copies it.
            (_, Some(parent)) => match self.tree.copied.get(id).cloned() {
                Some(chain) => match Tree::copy_parent(node, &chain) {
                    Some((parent, Some(copy))) => self.copy_context(parent, &copy)?,
                    Some((parent, None)) => self.context(parent)?,
                    None => Inherited::default(),
                },
                None => self.context(parent)?,
            },
            (_, None) => Inherited::default(),
        };
        // usvg converts what an `feImage` names with the filter's state,
        // the paints of what the filter converts for included.
        let inherited = if edge == Edge::Image {
            Inherited {
                context: [Some(Spelled(CALLER_FILL)), Some(Spelled(CALLER_STROKE))],
                sizing: self.conditions.sizing,
                context_dashes: self.conditions.context_dashes,
                ..rebased(inherited, f32::from_bits(self.conditions.percent))
            }
        } else {
            inherited
        };
        // A copy lies below its `use`; what an `feImage` names converts
        // where the XML holds it.
        if edge == Edge::Image {
            let level = self.level_of(node).saturating_sub(1);
            return self.fixed_level(level, |survey| {
                survey.instance_here(node, edge, reference, inherited, depth)
            });
        }
        self.instance_here(node, edge, reference, inherited, depth)
    }

    /// [`Self::instance`] of `node`, reached by `edge` from `reference`,
    /// below the level converting now.
    fn instance_here(
        &mut self,
        node: Node<'a, 'input>,
        edge: Edge,
        reference: Node<'a, 'input>,
        inherited: Inherited<'a>,
        depth: usize,
    ) -> Result<u64, ProviderError> {
        let key = (node.id(), inherited);
        let around = self.frame();
        let known = self.instances.get(&key).map(|&instance| (instance, false));
        if let Some((instance, dropped)) = known.or_else(|| {
            self.scoped_instances
                .get(&(node.id(), edge, inherited, around))
                .map(|&instance| (instance, true))
        }) {
            // Each copy is parsed and converted again.
            self.dropped |= dropped;
            self.add_counts(instance.counts, 1);
            self.check_callers()?;
            self.replay_transient(instance.transient);
            self.work(instance.work)?;
            self.spend(instance.nanos)?;
            self.deeper(&instance)?;
            return Ok(instance.bytes);
        }
        if self.open.iter().any(|&(open, _, _)| open == node.id()) {
            return Err(cycle());
        }
        let (matches, nanos, before, per_level) =
            (self.matches, self.nanos, self.built, self.per_level);
        let outer = self.open_frame(node.id(), edge, reference);
        let held = self.open_transient();
        let bytes = self.element(node, inherited, depth + 1);
        let transient = self.close_transient(held);
        let dropped = self.close_frame(outer);
        let bytes = bytes?;
        let instance = Instance {
            bytes,
            work: self.matches - matches,
            nanos: self.nanos - nanos,
            counts: self.counted_since(before),
            transient,
            level: self.level,
            per_level: self.per_level - per_level,
        };
        if dropped {
            self.scoped_instances
                .insert((node.id(), edge, inherited, around), instance);
        } else {
            self.instances.insert(key, instance);
        }
        Ok(bytes)
    }

    /// Counts again what a copy priced at a shallower level of usvg's tree
    /// takes for each level deeper it lies now, and keeps what it takes for
    /// each level toward what is being priced.
    fn deeper(&mut self, instance: &Instance) -> Result<(), ProviderError> {
        let levels = self.level.saturating_sub(instance.level);
        self.per_level = self.per_level.saturating_add(instance.per_level);
        self.spend(instance.per_level.saturating_mul(levels))
    }

    /// Runs `price` at `level` of usvg's tree, wherever what converts now
    /// lies: what it walks takes no more however deep that is, so it is
    /// kept out of what is counted for each level.
    fn fixed_level<T>(
        &mut self,
        level: u64,
        price: impl FnOnce(&mut Self) -> Result<T, ProviderError>,
    ) -> Result<T, ProviderError> {
        let (outer, per_level) = (std::mem::replace(&mut self.level, level), self.per_level);
        let priced = price(self);
        self.level = outer;
        self.per_level = per_level;
        priced
    }

    /// What `node` hands its children: its ancestors' inherited values with
    /// its own applied. Transforms are not included: resources start them
    /// over.
    fn context(&mut self, node: Node<'a, 'input>) -> Result<Inherited<'a>, ProviderError> {
        let mut path = Vec::new();
        let mut inherited = Inherited::default();
        for ancestor in node.ancestors().filter(Node::is_element) {
            if let Some(&known) = self.contexts.get(&ancestor.id()) {
                inherited = known;
                break;
            }
            path.push(ancestor);
            if path.len() > MAX_DEPTH {
                return Err(too_big());
            }
        }
        for ancestor in path.into_iter().rev() {
            inherited = self.hands(inherited, ancestor)?;
            self.remember(size_of::<(NodeId, Inherited)>() as u64)?;
            self.contexts.insert(ancestor.id(), inherited);
        }
        Ok(inherited)
    }

    /// What `node` hands its children within the copy `chain` makes, as
    /// [`Self::context`], through the `use` elements that make the copy.
    fn copy_context(
        &mut self,
        node: Node<'a, 'input>,
        chain: &Rc<tree::Chain<'a, 'input>>,
    ) -> Result<Inherited<'a>, ProviderError> {
        let mut path = Vec::new();
        let mut inherited = Inherited::default();
        let mut next = Some((node, Some(Rc::clone(chain))));
        while let Some((element, copy)) = next {
            let Some(copy) = copy else {
                // The `use` in place that makes the outermost copy.
                inherited = self.context(element)?;
                break;
            };
            let key = (element.id(), Rc::as_ptr(&copy) as usize);
            if let Some(&known) = self.copy_contexts.get(&key) {
                inherited = known;
                break;
            }
            if path.len() > MAX_DEPTH {
                return Err(too_big());
            }
            next = Tree::copy_parent(element, &copy);
            path.push((element, key));
        }
        for (element, key) in path.into_iter().rev() {
            inherited = self.hands(inherited, element)?;
            self.remember(size_of::<((NodeId, usize), Inherited)>() as u64)?;
            self.copy_contexts.insert(key, inherited);
        }
        Ok(inherited)
    }

    /// The cascaded properties of `node`, as usvg cascades them: attributes,
    /// then CSS rules in specificity order, then `style`, a later value
    /// replacing an earlier one unless that was `!important`. Matching
    /// counts its steps and gives up past the cascade's remaining work, and
    /// the survey's own matching counts as work, whatever later prices the
    /// element.
    fn cascade(&mut self, node: Node<'a, 'input>) -> Result<Cascade<'a>, ProviderError> {
        if let Some(kept) = self.cascades.get(&node.id()) {
            return Ok(kept.cascade());
        }
        let mut declarations = Vec::new();
        let mut walks = (0u32, 0u32);
        let add = |walks: &mut (u32, u32), (lengths, inherits): (u32, u32)| {
            walks.0 = walks.0.saturating_add(lengths);
            walks.1 = walks.1.saturating_add(inherits);
        };
        for attribute in node.attributes() {
            if tree::copied(attribute.namespace()) {
                add(&mut walks, walks_of(attribute.value()));
                limited(attribute.name(), attribute.value())?;
                declare(
                    &mut declarations,
                    attribute.name(),
                    attribute.value(),
                    false,
                    true,
                );
            }
        }
        let work = Cell::new(0u64);
        let limit = self.max_matches.saturating_sub(self.matches);
        let mut copies = 0u64;
        for (rule, &rule_walks) in self.sheet.rules.iter().zip(&self.rule_walks) {
            work.set(work.get() + 1);
            let element = Css {
                node,
                work: &work,
                limit,
            };
            let matched = rule.selector.matches(&element);
            if work.get() > limit {
                return Err(ProviderError::LimitExceeded(Limit::Deadline));
            }
            if matched {
                add(&mut walks, rule_walks);
                for declaration in &rule.declarations {
                    limited(declaration.name, declaration.value)?;
                    declare(
                        &mut declarations,
                        declaration.name,
                        declaration.value,
                        declaration.important,
                        false,
                    );
                    copies = copies.saturating_add(copied(declaration.name, declaration.value));
                }
            }
        }
        if let Some(style) = node.attribute("style") {
            for declaration in DeclarationTokenizer::from(style) {
                add(&mut walks, walks_of(declaration.value));
                limited(declaration.name, declaration.value)?;
                declare(
                    &mut declarations,
                    declaration.name,
                    declaration.value,
                    declaration.important,
                    false,
                );
                copies = copies.saturating_add(copied(declaration.name, declaration.value));
            }
        }
        let settled = settle(&declarations, Ancestry::None);
        let declared = settled.map(|outcome| match outcome {
            Outcome::Fixed(value) => Some(value),
            _ => None,
        });
        let inherits = declarations
            .iter()
            .filter(|declaration| {
                declaration.value.text == "inherit" && declaration.index != TRANSFORM
            })
            .fold(0u32, |bits, declaration| bits | 1 << declaration.index);
        // The values each `inherit` takes for each ancestry, kept but for
        // those an `inherit` that nothing replaces takes.
        let mut plain_inherits = 0u32;
        let mut outcomes = Vec::new();
        if inherits != 0 {
            let plain = settle(&declarations, Ancestry::Plain);
            let important = settle(&declarations, Ancestry::Important);
            for index in (0..PROPERTIES.len()).filter(|index| inherits & 1 << index != 0) {
                let taken = [settled[index], plain[index], important[index]];
                if is_plain_inherit(index, &taken) {
                    plain_inherits |= 1 << index;
                } else {
                    outcomes.push((slot(index), taken));
                }
            }
        }
        let cascade = Cascade {
            declared,
            inherits,
            copies,
            work: work.get(),
            em: walks.0,
            inherit_walks: walks.1,
        };
        self.work(cascade.work)?;
        let kept = Kept {
            declared: declared
                .iter()
                .enumerate()
                .filter_map(|(index, value)| value.map(|value| (slot(index), value)))
                .collect(),
            outcomes: outcomes.into(),
            plain_inherits,
            inherits,
            copies,
            work: work.get(),
            em: walks.0,
            inherit_walks: walks.1,
        };
        self.remember(kept.bytes())?;
        self.cascades.insert(node.id(), kept);
        Ok(cascade)
    }

    /// Counts `bytes` more of the survey's own tables, refusing them past
    /// the budget.
    fn remember(&mut self, bytes: u64) -> Result<(), ProviderError> {
        // A map holds up to twice its entries' room as it grows.
        self.memo = self.memo.saturating_add(bytes.saturating_mul(2));
        if self.memo > self.budget {
            return Err(too_big());
        }
        Ok(())
    }
    /// What `node` hands its children where its parent hands `parent`:
    /// the parent's inherited values with its own applied, an `inherit`
    /// resolved as usvg's parse resolves it, the texts among them in their
    /// one spelling.
    fn hands(
        &mut self,
        parent: Inherited<'a>,
        node: Node<'a, 'input>,
    ) -> Result<Inherited<'a>, ProviderError> {
        let cascade = self.cascade(node)?;
        let mut own = [None; PROPERTIES.len()];
        let mut handed = parent;
        for (index, slot_value) in own.iter_mut().enumerate() {
            let bit = 1u32 << index;
            let local = LOCAL.iter().position(|&each| each == index);
            let ancestry = match local {
                Some(slot) => parent.local[slot].map(|(_, important)| important),
                None => (parent.present & bit != 0).then_some(parent.important & bit != 0),
            };
            let ancestry = match ancestry {
                None => Ancestry::None,
                Some(false) => Ancestry::Plain,
                Some(true) => Ancestry::Important,
            };
            match self.outcome(node.id(), &cascade, index, ancestry) {
                Outcome::Fixed(value) => {
                    *slot_value = Some(value);
                    if inheritable(index) {
                        handed.present |= bit;
                        if value.important {
                            handed.important |= bit;
                        } else {
                            handed.important &= !bit;
                        }
                    }
                }
                // A local property copies the parent's own value. An
                // inherited one keeps what the parent hands down, but a
                // length usvg copies as written and resolves again here.
                Outcome::Ancestor => {
                    let raw = RAW.iter().position(|&each| each == index);
                    *slot_value = match (local, raw) {
                        (Some(slot), _) => parent.local[slot].map(|(text, important)| Value {
                            text: text.0,
                            important,
                        }),
                        (None, Some(slot)) => parent.raw[slot].map(|text| Value {
                            text: text.0,
                            important: parent.important & bit != 0,
                        }),
                        (None, None) => None,
                    };
                }
                // usvg puts `visible` in for an `overflow` it cannot copy.
                Outcome::Fallback if index == OVERFLOW => {
                    *slot_value = Some(Value {
                        text: "visible",
                        important: false,
                    });
                }
                Outcome::Fallback if inheritable(index) => {
                    handed.present |= bit;
                    handed.important &= !bit;
                    // The default it puts in is absolute.
                    if let Some(slot) = RAW.iter().position(|&each| each == index) {
                        handed.raw[slot] = None;
                    }
                }
                Outcome::Fallback | Outcome::Absent => {}
            }
            if let Some(slot) = local {
                handed.local[slot] = slot_value.map(|value| (Spelled(value.text), value.important));
            }
            if let Some(slot) = RAW.iter().position(|&each| each == index)
                && let Some(value) = slot_value
            {
                handed.raw[slot] = Some(Spelled(value.text));
            }
        }
        let mut inherited = inherit(handed, &own, self.percent_of(&parent));
        inherited.shift_list = if node.has_tag_name("text") {
            0
        } else {
            inherited
                .shift_list
                .saturating_add(u32::from(inherited.local[BASELINE_SLOT].is_some()))
        };
        for slot in inherited
            .refs
            .iter_mut()
            .chain(std::iter::once(&mut inherited.family))
        {
            if let Some(text) = *slot {
                *slot = Some(self.spelling(text.0));
            }
        }
        for slot in &mut inherited.local {
            if let Some((text, important)) = *slot {
                *slot = Some((self.spelling(text.0), important));
            }
        }
        for slot in &mut inherited.raw {
            if let Some(text) = *slot {
                *slot = Some(self.spelling(text.0));
            }
        }
        if let Some(value) = own[STROKE_DASHARRAY] {
            let (values, bytes, em) = self.dash_list(value.text);
            inherited.dashes = inherited.dashes.max(values);
            inherited.dash_text = inherited.dash_text.max(bytes);
            inherited.dash_em = inherited.dash_em.max(em);
        }
        Ok(inherited)
    }

    /// The value of the property at `index` on `node`, whose cascade is
    /// `cascade`, where the ancestor an `inherit` copies holds `ancestry`.
    fn outcome(
        &self,
        node: NodeId,
        cascade: &Cascade<'a>,
        index: usize,
        ancestry: Ancestry,
    ) -> Outcome<'a> {
        if cascade.inherits & 1 << index != 0
            && let Some(kept) = self.cascades.get(&node)
        {
            if kept.plain_inherits & 1 << index != 0 {
                return plain_inherit(index)[ancestry as usize];
            }
            if let Some((_, outcomes)) = kept
                .outcomes
                .iter()
                .find(|&&(kept, _)| usize::from(kept) == index)
            {
                return outcomes[ancestry as usize];
            }
        }
        cascade.declared[index].map_or(Outcome::Absent, Outcome::Fixed)
    }

    /// The values usvg parses of the dash list `text`, as many as it reads
    /// before an error, its bytes, and its values in `em` or `ex`; counted
    /// once per slice.
    fn dash_list(&mut self, text: &'a str) -> (u32, u32, u32) {
        *self.dash_lists.entry(Spelled(text)).or_insert_with(|| {
            let (values, em) = list_lengths(text);
            (values, u32::try_from(text.len()).unwrap_or(u32::MAX), em)
        })
    }

    /// The one spelling of `text`: the first slice read with its text. A
    /// slice is looked up by its text only the first time it is read, so
    /// texts are read once each, however many elements inherit them.
    fn spelling(&mut self, text: &'a str) -> Spelled<'a> {
        let slice = Spelled(text);
        if let Some(&spelling) = self.spellings.get(&slice) {
            return spelling;
        }
        let spelling = Spelled(if let Some(&first) = self.spelled.get(text) {
            first
        } else {
            self.spelled.insert(text);
            text
        });
        self.spellings.insert(slice, spelling);
        spelling
    }

    /// The faces usvg draws a span declaring `font-family: family` with,
    /// and what it makes of the list, looked up in the fonts once per
    /// spelling.
    fn query(&mut self, family: Option<Spelled<'a>>) -> (Arc<[ID]>, Listed) {
        if let Some((faces, listed)) = self.queries.get(&family) {
            return (Arc::clone(faces), *listed);
        }
        let (faces, listed) = self.glyphs.query(family.map(|family| family.0));
        self.queries.insert(family, (Arc::clone(&faces), listed));
        (faces, listed)
    }

    /// The element a paint, clip, mask, filter, marker, template,
    /// `textPath` or `feImage` link to `id` takes. A long id is looked up
    /// once per slice, so that copies do not hash it again; a short one
    /// every time, so that its every occurrence keeps no entry.
    fn link(&mut self, id: &'a str) -> Option<Node<'a, 'input>> {
        if id.len() < LINKED_ID {
            return self.tree.links.get(id).copied();
        }
        if let Some(&node) = self.linked.get(&Spelled(id)) {
            return node;
        }
        let node = self.tree.links.get(id).copied();
        self.linked.insert(Spelled(id), node);
        node
    }
}

/// The pen usvg strokes an element with, none when it strokes nothing.
fn pen(inherited: &Inherited) -> Option<Pen> {
    let width = f32::from_bits(inherited.width);
    (inherited.stroked && !inherited.clipped && width > 0.0 && width.is_finite()).then_some(Pen {
        width,
        round: inherited.round_joins || inherited.round_caps,
    })
}

/// A place as bits, to key a map.
fn place_key(place: Place) -> [u32; 3] {
    match place {
        Place::Exact { res_scale } => [0, res_scale.to_bits(), 0],
        Place::Bounded { scale, shift } => [1, scale.to_bits(), shift.to_bits()],
        Place::Moved { magnitude } => [2, magnitude.to_bits(), 0],
    }
}

/// What usvg's document tree holds for one parse of `node`: the element,
/// the attributes beyond those its rate covers, and the declarations
/// copied onto it.
fn parsed(node: Node, cascade: &Cascade) -> u64 {
    let attributes = node
        .attributes()
        .filter(|attribute| tree::copied(attribute.namespace()))
        .count() as u64;
    ELEMENT_BYTES
        .saturating_add(
            attributes
                .saturating_sub(COVERED_ATTRIBUTES)
                .saturating_mul(ATTRIBUTE_BYTES),
        )
        .saturating_add(cascade.copies)
}

/// Bytes usvg copies for one applied declaration; `marker` and `font` are
/// shorthands it writes as several.
fn copied(name: &str, value: &str) -> u64 {
    let copies = match name {
        "marker" => 3,
        "font" => FONT_DECLARATIONS,
        _ => 1,
    };
    (value.len() as u64)
        .saturating_add(DECLARATION_BYTES)
        .saturating_mul(copies)
}

/// The walks through every ancestor usvg makes for a declared value: one
/// for each length in `em` or `ex` it may resolve, a length or a list of
/// them, and one for `inherit`, which it looks up as it builds its tree.
fn walks_of(value: &str) -> (u32, u32) {
    if value == "inherit" {
        return (0, 1);
    }
    let lengths = value.matches("em").count() + value.matches("ex").count();
    (u32::try_from(lengths).unwrap_or(u32::MAX), 0)
}

/// Records one declaration of a cascaded property, an attribute's when
/// `attribute`; in a style, `marker` sets all three markers and `font` the
/// font's size and family.
fn declare<'a>(
    declarations: &mut Vec<Declaration<'a>>,
    name: &str,
    text: &'a str,
    important: bool,
    attribute: bool,
) {
    let mut set = |index: usize, text: &'a str| {
        declarations.push(Declaration {
            index,
            value: Value { text, important },
            attribute,
        });
    };
    // usvg expands the shorthands only in style sheets and `style`; as
    // attributes they are no property it reads.
    match name {
        "marker" if !attribute => {
            for index in [MARKER_START, MARKER_MID, MARKER_END] {
                set(index, text);
            }
        }
        "font" if !attribute => {
            if let Ok(font) = FontShorthand::from_str(text) {
                set(FONT_SIZE, font.font_size);
                set(FONT_FAMILY, font.font_family);
            }
        }
        _ => {
            if let Some(index) = PROPERTIES.iter().position(|property| *property == name) {
                set(index, text);
            }
        }
    }
}

/// What an element hands its children: its own value of each inherited
/// property, unless it declares none or `inherit`.
fn inherit<'a>(
    mut inherited: Inherited<'a>,
    declared: &Declared<'a>,
    percent: f32,
) -> Inherited<'a> {
    let own = |index: usize| {
        declared[index]
            .map(|value| value.text.trim())
            .filter(|text| *text != "inherit")
    };
    for (index, slot) in inherited.refs.iter_mut().enumerate() {
        // usvg reads a fill or stroke as `svgtypes` parses a paint, as
        // written: only `inherit` exactly was resolved, and any other
        // spelling of it paints nothing. It reads a marker as one link.
        if index <= STROKE {
            if let Some(value) = declared[index] {
                *slot = match Paint::from_str(value.text) {
                    Ok(Paint::FuncIRI(id, _)) => Some(Spelled(id)),
                    Ok(Paint::ContextFill) => Some(Spelled(CONTEXT_FILL)),
                    Ok(Paint::ContextStroke) => Some(Spelled(CONTEXT_STROKE)),
                    _ => None,
                };
            }
        } else if let Some(text) = own(index) {
            *slot = FuncIRI::from_str(text).ok().map(|link| Spelled(link.0));
        }
    }
    if let Some(text) = own(STROKE) {
        inherited.stroked = text != "none";
    }
    let parent = f32::from_bits(inherited.font);
    if let Some(size) = own(FONT_SIZE).and_then(|text| font_size(text, parent, percent)) {
        inherited.font = size.to_bits();
    }
    let font = f32::from_bits(inherited.font);
    if let Some(text) = own(STROKE_WIDTH)
        && let Ok(width) = Length::from_str(text)
    {
        inherited.width = resolve(width, font, percent).to_bits();
        inherited.exact_width =
            matches!(width.unit, LengthUnit::None | LengthUnit::Px) && width.number >= 0.0;
    }
    if let Some(text) = own(LINE_JOIN) {
        inherited.round_joins = text == "round";
    }
    if let Some(text) = own(LINE_CAP) {
        inherited.round_caps = text == "round";
    }
    if let Some(text) = own(FONT_FAMILY) {
        inherited.family = Some(Spelled(text));
    }
    if let Some(text) = own(LETTER_SPACING) {
        inherited.letter = spacing(text, font, percent).to_bits();
    }
    if let Some(text) = own(WORD_SPACING) {
        inherited.word = spacing(text, font, percent).to_bits();
    }
    if let Some(text) = own(WRITING_MODE) {
        inherited.vertical = text.starts_with("tb") || text.starts_with("vertical");
    }
    // usvg splits a cascaded `text-decoration` at spaces, and finds each
    // line in any ancestor.
    if let Some(value) = declared[TEXT_DECORATION] {
        for (bit, line) in ["underline", "overline", "line-through"]
            .into_iter()
            .enumerate()
        {
            if value.text.split(' ').any(|word| word == line) {
                inherited.decorations |= 1 << bit;
            }
        }
    }
    inherited
}

/// The lengths usvg reads of the list `text`, up to an error, and those of
/// them in `em` or `ex`, which it resolves through every ancestor.
fn list_lengths(text: &str) -> (u32, u32) {
    let (mut values, mut em) = (0u32, 0u32);
    for length in LengthListParser::from(text).flatten() {
        values = values.saturating_add(1);
        if matches!(length.unit, LengthUnit::Em | LengthUnit::Ex) {
            em = em.saturating_add(1);
        }
    }
    (values, em)
}

/// A letter or word spacing in user units, as large as usvg could resolve
/// it; `normal` and what usvg cannot read are none.
fn spacing(text: &str, font: f32, percent: f32) -> f32 {
    length(text, font, percent).unwrap_or(0.0)
}

/// How far a `baseline-shift` may move a glyph: a length, or its font size
/// for `sub` and `super`.
fn baseline_shift(text: &str, font: f32, percent: f32) -> f32 {
    match text.trim() {
        "sub" | "super" => font,
        other => length(other, font, percent).unwrap_or(0.0),
    }
}

/// Whether an element stretches its glyphs to its text length.
fn stretches(node: Node) -> bool {
    tree::attribute(node, "lengthAdjust").is_some_and(|value| value.trim() == "spacingAndGlyphs")
}

/// `value` rounded up to a power of two, so few distinct ones arise; a
/// value that is not positive stays as it is.
fn coarse(value: f32) -> f32 {
    if value > 0.0 {
        2f32.powf(value.log2().ceil()).max(value)
    } else {
        value
    }
}

/// What `node` hands its children of its absolute transform as usvg 0.46
/// computes it: its parent's followed by its own `transform`, and by a
/// `use` element's position or an `svg` or `symbol` element's viewport.
/// usvg applies a `use` element's transform again before its position, and
/// a nested `svg` element's again before its position and after its view
/// box, though not on every path; the root's goes within its view box's.
fn placed<'a>(
    mut inherited: Inherited<'a>,
    node: Node,
    declared: &Declared,
    percent: f32,
) -> Inherited<'a> {
    let font = f32::from_bits(inherited.font);
    let length =
        |name: &str| tree::attribute(node, name).and_then(|value| length(value, font, percent));
    // A `use` sizes only the symbol it names, but every `svg` within the
    // `svg` it names.
    let given = std::mem::take(&mut inherited.size).map(f32::from_bits);
    let sizing = inherited.sizing.size.map(f32::from_bits);
    let mut bound = Bound::of(&inherited);
    // The attribute, and a declaration that may replace it: both, to be safe.
    let attribute = tree::attribute(node, "transform");
    let declaration = declared[TRANSFORM]
        .map(|value| value.text)
        .filter(|text| Some(*text) != attribute);
    let matrices: Vec<Matrix> = [attribute, declaration]
        .into_iter()
        .flatten()
        .filter_map(|text| Matrix::from_str(text).ok())
        .collect();
    // An origin moves the transform there and back.
    let origin =
        tree::attribute(node, "transform-origin").map_or(0.0, |value| origin(value, font, percent));
    let own = |mut bound: Bound, again: bool| {
        for &matrix in &matrices {
            bound = bound.moved(origin);
            bound = if again {
                bound.again(matrix)
            } else {
                bound.then(matrix)
            };
            bound = bound.moved(origin);
        }
        bound
    };
    let name = node.tag_name().name();
    let root = name == "svg" && node.parent_element().is_none();
    // usvg puts the root's own transform within its view box's.
    if !root {
        bound = own(bound, false);
    }
    let position = length("x").unwrap_or(0.0) + length("y").unwrap_or(0.0);
    match name {
        "use" => {
            bound = own(bound, true).moved(position);
            inherited.size =
                [length("width"), length("height")].map(|side| side.unwrap_or(0.0).to_bits());
        }
        "svg" | "symbol" => {
            // usvg places the root at the origin, its viewport the size of
            // its view box unless it says otherwise.
            if !root {
                if name == "svg" {
                    bound = own(bound, true);
                }
                bound = bound.moved(position);
            }
            let view_box =
                tree::attribute(node, "viewBox").and_then(|value| ViewBox::from_str(value).ok());
            let symbol = name == "symbol";
            // The root's percentages take its view box's sides, or usvg's
            // default size of 100 by 100 without one.
            let side = |index: usize, name: &str, view: f64| {
                let own = tree::attribute(node, name)
                    .and_then(|value| Length::from_str(value.trim()).ok());
                let view = if root && view_box.is_none() {
                    100.0
                } else {
                    view
                };
                match own {
                    _ if symbol && given[index] > 0.0 => given[index],
                    _ if !symbol && sizing[index] > 0.0 => sizing[index],
                    Some(own) if root && own.unit == LengthUnit::Percent => {
                        narrow((view * own.number / 100.0).abs())
                    }
                    Some(own) => resolve(own, font, percent),
                    None if root => narrow(view.abs()),
                    None => percent,
                }
            };
            let views = view_box.map_or((0.0, 0.0), |view_box| (view_box.w, view_box.h));
            let (width, height) = (side(0, "width", views.0), side(1, "height", views.1));
            // Percentages within resolve against the view box, or the size,
            // which a `use` may give from above only.
            let least = f32::from_bits(inherited.least);
            let least_side = |index: usize, name: &str| {
                let given = if symbol { given[index] } else { sizing[index] };
                if given > 0.0 {
                    return 0.0;
                }
                match tree::attribute(node, name)
                    .and_then(|value| Length::from_str(value.trim()).ok())
                {
                    Some(own) if own.unit == LengthUnit::Percent => {
                        let view = if root {
                            if view_box.is_some() {
                                narrow(views.0.min(views.1))
                            } else {
                                100.0
                            }
                        } else {
                            least
                        };
                        narrow(f64::from(view) * own.number / 100.0)
                    }
                    Some(own) if own.number > 0.0 => resolve(own, font, percent),
                    Some(_) => 0.0,
                    None if root => 100.0,
                    None => least,
                }
            };
            inherited.least = match view_box {
                Some(view_box) => narrow(view_box.w.min(view_box.h).max(0.0)),
                None => least_side(0, "width").min(least_side(1, "height")),
            }
            .to_bits();
            // What a viewport resolves percentages against: its view box, or
            // its size, sized as usvg sizes it, the root's in its own `em`.
            let view = narrow(views.0.abs().max(views.1.abs()));
            rebase(&mut inherited, percent.max(width).max(height).max(view));
            if let Some(view_box) = view_box {
                // Aligning the view box moves it at most the viewport's size.
                bound = bound
                    .moved(width + height)
                    .scaled(viewport_scale(width, height, &view_box))
                    .moved(narrow(view_box.x.abs() + view_box.y.abs()));
            }
            if root {
                bound = own(bound, false);
            } else if name == "svg" {
                bound = own(bound, true);
            }
        }
        _ => {}
    }
    bound.store(&mut inherited);
    inherited
}

/// Whether a `stop-color` of `value` may be `currentColor` once usvg
/// resolves it: that, or `inherit`, which may copy it.
fn current(value: &str) -> bool {
    matches!(value, "currentColor" | "inherit")
}

/// The state of usvg's an element inheriting `inherited` converts the
/// resources it references with.
fn conditions(inherited: &Inherited) -> Conditions {
    Conditions {
        sizing: inherited.sizing,
        context_dashes: inherited.context_dashes,
        percent: inherited.percent,
    }
}

/// Raises the most a percentage may resolve against within `inherited` to
/// `percent`, resolving again the widths and spacings it holds as
/// percentages, which usvg resolves where it uses them.
fn rebase(inherited: &mut Inherited, percent: f32) {
    let percent = percent.min(f32::MAX);
    if percent <= f32::from_bits(inherited.percent) {
        return;
    }
    inherited.percent = percent.to_bits();
    let font = f32::from_bits(inherited.font);
    for (slot, held) in [
        (1, &mut inherited.width),
        (2, &mut inherited.letter),
        (3, &mut inherited.word),
    ] {
        if let Some(text) = inherited.raw[slot]
            && let Ok(length) = Length::from_str(text.0.trim())
            && length.unit == LengthUnit::Percent
        {
            *held = f32::from_bits(*held)
                .max(resolve(length, font, percent))
                .to_bits();
        }
    }
}

/// `inherited` with [`rebase`] applied.
fn rebased(mut inherited: Inherited, percent: f32) -> Inherited {
    rebase(&mut inherited, percent);
    inherited
}

/// The most a view box scales its content to fill `width` by `height`.
fn viewport_scale(width: f32, height: f32, view_box: &ViewBox) -> f32 {
    narrow(
        (f64::from(width) / view_box.w)
            .abs()
            .max((f64::from(height) / view_box.h).abs()),
    )
}

/// Refuses `marker`, on a shape inheriting `inherited`, whose view box
/// usvg 0.46 would fit into a size it unwraps: its width and height,
/// resolved against the marker's own font size and the shape's viewport,
/// times the stroke's width in `f32`, which may pass any `f32` or round to
/// nothing, even for a shape it does not stroke. Its sizes from above, a
/// percentage at the largest viewport, must lie below the top of
/// [`MARKER_SIZES`], and from below, at the least, above its bottom.
///
/// # Errors
///
/// [`Limit::Memory`](lt_format_api::Limit::Memory) for such a marker.
fn sized_marker(
    marker: Node,
    inherited: &Inherited,
    percent: f32,
    font: f32,
) -> Result<(), ProviderError> {
    if !tree::attribute(marker, "viewBox")
        .and_then(|value| ViewBox::from_str(value).ok())
        .is_some_and(|view_box| view_box.w > 0.0 && view_box.h > 0.0)
    {
        return Ok(());
    }
    let least = least_percent(inherited);
    let three = Length::new_number(3.0);
    let read = |name: &str| {
        tree::attribute(marker, name)
            .and_then(|value| Length::from_str(value.trim()).ok())
            .unwrap_or(three)
    };
    let (units, least_units) = if tree::attribute(marker, "markerUnits") == Some("userSpaceOnUse") {
        (1.0, 1.0)
    } else {
        let width = f32::from_bits(inherited.width);
        let least_width = match inherited.raw[1]
            .and_then(|text| Length::from_str(text.0.trim()).ok())
        {
            Some(length) if length.unit == LengthUnit::Percent => least_length(length, font, least),
            _ => width,
        };
        (f64::from(width), f64::from(least_width))
    };
    // usvg draws no marker of a side or stroke width that is not positive.
    let sides = [read("markerWidth"), read("markerHeight")];
    if units == 0.0 || sides.iter().any(|side| side.number <= 0.0) {
        return Ok(());
    }
    let sized = sides.iter().all(|&side| {
        f64::from(resolve(side, font, percent)) * units <= MARKER_SIZES.1
            && f64::from(least_length(side, font, least)) * least_units >= MARKER_SIZES.0
    });
    if sized { Ok(()) } else { Err(too_big()) }
}

/// The least a percentage may resolve against within `inherited`: none
/// where usvg may scale it beyond what the survey bounds.
fn least_percent(inherited: &Inherited) -> f32 {
    if inherited.unbounded {
        0.0
    } else {
        f32::from_bits(inherited.least)
    }
}

/// `length` as small as usvg could resolve it: a percentage against the
/// least viewport `least`, anything else as [`resolve`] does.
fn least_length(length: Length, font: f32, least: f32) -> f32 {
    if length.unit == LengthUnit::Percent {
        narrow((length.number * f64::from(least) / 100.0).abs())
    } else {
        resolve(length, font, least)
    }
}

/// How far a `transform-origin` may lie from the origin: its lengths, and
/// its keywords at the largest viewport.
fn origin(value: &str, font: f32, percent: f32) -> f32 {
    value
        .split_ascii_whitespace()
        .map(|part| match part {
            "left" | "top" => 0.0,
            "center" | "right" | "bottom" => percent,
            _ => length(part, font, percent).unwrap_or(percent),
        })
        .sum()
}

/// A length in user units, as large as usvg could resolve it: a percentage
/// against the largest viewport, `em` and `ex` against the font size.
fn length(text: &str, font: f32, percent: f32) -> Option<f32> {
    Length::from_str(text.trim())
        .ok()
        .map(|length| resolve(length, font, percent))
}

fn resolve(length: Length, font: f32, percent: f32) -> f32 {
    let scale = match length.unit {
        LengthUnit::None | LengthUnit::Px => 1.0,
        LengthUnit::In => 96.0,
        LengthUnit::Cm => 96.0 / 2.54,
        LengthUnit::Mm => 96.0 / 25.4,
        LengthUnit::Pt => 4.0 / 3.0,
        LengthUnit::Pc => 16.0,
        LengthUnit::Em => f64::from(font),
        LengthUnit::Ex => f64::from(font) / 2.0,
        LengthUnit::Percent => f64::from(percent) / 100.0,
    };
    narrow((length.number * scale).abs())
}

/// A font size given the parent's. usvg scales the parent's by 1.2 for each
/// step a keyword lies from `medium`, the absolute ones too.
fn font_size(text: &str, parent: f32, percent: f32) -> Option<f32> {
    let step = match text {
        "xx-small" => Some(-3),
        "x-small" => Some(-2),
        "small" | "smaller" => Some(-1),
        "medium" => Some(0),
        "large" | "larger" => Some(1),
        "x-large" => Some(2),
        "xx-large" => Some(3),
        _ => None,
    };
    if let Some(step) = step {
        return Some(parent * 1.2f32.powi(step));
    }
    let length = Length::from_str(text).ok()?;
    Some(if length.unit == LengthUnit::Percent {
        narrow((f64::from(parent) * length.number / 100.0).abs())
    } else {
        resolve(length, parent, percent)
    })
}

/// usvg's conversion of a resolved length or coordinate to `f32`.
#[expect(
    clippy::cast_possible_truncation,
    reason = "usvg resolves lengths and coordinates to f32 the same way"
)]
fn narrow(value: f64) -> f32 {
    value as f32
}

/// The ids `url(#id)` names in `text`, quoted or not.
fn urls(text: &str) -> impl Iterator<Item = &str> {
    text.split("url(").skip(1).filter_map(|rest| {
        let inner = rest.split(')').next()?.trim().trim_matches(['\'', '"']);
        inner.strip_prefix('#').filter(|id| !id.is_empty())
    })
}

/// The distinct characters, in order, of the text usvg may draw: within
/// the `text` elements and spans it keeps, and what each `tref` it keeps
/// copies. A set of every character holds them, whatever the text's size.
fn drawn_characters(document: &Document, tree: &Tree) -> Vec<char> {
    const CHARACTERS: usize = 0x11_0000;
    let mut seen = vec![0u64; CHARACTERS / 64];
    let mut mark = |text: &str| {
        for character in text.chars() {
            let at = character as usize;
            seen[at / 64] |= 1 << (at % 64);
        }
    };
    // Each text node is read once, however many targets of a `tref` hold
    // it: a target's content is the nodes after it in document order up to
    // its last descendant, and the spans of every target, merged, are
    // passed in one walk of the document.
    let targets: Vec<Node> = tree
        .trefs
        .iter()
        .filter_map(|&tref| {
            let tref = document.get_node(tref)?;
            tree::xml_href(tref).and_then(|id| tree.ids.get(id))
        })
        .map(|&(target, _)| target)
        .collect();
    let mut spans: Vec<(usize, usize)> = targets
        .iter()
        .map(|target| {
            let at = target.id().get_usize();
            (at, tree.ends[at])
        })
        .collect();
    spans.sort_unstable();
    let mut merged: Vec<(usize, usize)> = Vec::new();
    for (start, end) in spans {
        match merged.last_mut() {
            Some(last) if start <= last.1 => last.1 = last.1.max(end),
            _ => merged.push((start, end)),
        }
    }
    let mut spans = merged.into_iter().peekable();
    for node in document.descendants() {
        let at = node.id().get_usize();
        while spans.next_if(|&(_, end)| end < at).is_some() {}
        let copied = spans.peek().is_some_and(|&(start, _)| start <= at);
        if let Some(text) = node.text()
            && node.is_text()
            && (copied
                || node.parent_element().is_some_and(|parent| {
                    tree.kept.contains(&parent.id())
                        && (parent.has_tag_name("text")
                            || TEXTUAL.contains(&parent.tag_name().name()))
                }))
        {
            mark(text);
        }
    }
    (0..CHARACTERS)
        .filter(|&at| seen[at / 64] & (1 << (at % 64)) != 0)
        .filter_map(|at| char::from_u32(u32::try_from(at).ok()?))
        .collect()
}

/// An image's `data:` URL, which usvg decodes.
fn data_url<'a>(node: Node<'a, '_>) -> Option<&'a str> {
    let url = tree::attribute(node, "href")?;
    // `data-url` reads the scheme past leading control characters and
    // spaces, skipping tabs and line breaks within it.
    let mut scheme = url
        .trim_start_matches(|character| character <= ' ')
        .bytes()
        .filter(|byte| !matches!(byte, b'\t' | b'\n' | b'\r'));
    b"data:"
        .iter()
        .all(|want| {
            scheme
                .next()
                .is_some_and(|got| got.eq_ignore_ascii_case(want))
        })
        .then_some(url)
}

/// The largest viewport a percentage could resolve against: every `svg`
/// element's view box and absolute size, and at least the largest render.
fn viewport(document: &Document) -> f32 {
    let mut largest = 16_384.0f32;
    for svg in document
        .descendants()
        .filter(|node| node.has_tag_name("svg"))
    {
        if let Some(view_box) =
            tree::attribute(svg, "viewBox").and_then(|value| ViewBox::from_str(value).ok())
        {
            largest = largest.max(narrow(view_box.w.abs().max(view_box.h.abs())));
        }
        for name in ["width", "height"] {
            if let Some(size) = tree::attribute(svg, name)
                .and_then(|value| Length::from_str(value).ok())
                .filter(|length| length.unit != LengthUnit::Percent)
            {
                largest = largest.max(resolve(size, DEFAULT_FONT_SIZE, 0.0));
            }
        }
    }
    largest
}

/// An element as simplecss matches selectors against it, as usvg does,
/// counting each step of a match and failing every step past `limit`.
#[derive(Clone, Copy)]
struct Css<'a, 'input, 'work> {
    node: Node<'a, 'input>,
    work: &'work Cell<u64>,
    limit: u64,
}

impl Css<'_, '_, '_> {
    fn step(&self) -> bool {
        let work = self.work.get() + 1;
        self.work.set(work);
        work <= self.limit
    }
}

impl Element for Css<'_, '_, '_> {
    fn parent_element(&self) -> Option<Self> {
        if !self.step() {
            return None;
        }
        self.node
            .parent_element()
            .map(|node| Self { node, ..*self })
    }

    fn prev_sibling_element(&self) -> Option<Self> {
        if !self.step() {
            return None;
        }
        self.node
            .prev_sibling_element()
            .map(|node| Self { node, ..*self })
    }

    fn has_local_name(&self, local_name: &str) -> bool {
        self.step() && self.node.tag_name().name() == local_name
    }

    fn attribute_matches(&self, local_name: &str, operator: AttributeOperator) -> bool {
        if !self.step() {
            return false;
        }
        // The test reads the attributes for the name, and the value whole.
        let value = self.node.attribute(local_name);
        let read = self.node.attributes().len() + value.map_or(0, str::len);
        self.work
            .set(self.work.get().saturating_add(read as u64 / SELECTOR_BYTES));
        value.is_some_and(|value| operator.matches(value))
    }

    fn pseudo_class_matches(&self, class: PseudoClass) -> bool {
        self.step()
            && matches!(class, PseudoClass::FirstChild)
            && self.node.prev_sibling_element().is_none()
    }
}

/// Refuses XML whose parse would take too long, and answers the bytes
/// roxmltree's namespace lists would hold ([`preflight`]).
///
/// # Errors
///
/// [`Limit::Deadline`] once parsing would pass the limit.
pub(super) fn parse_time(text: &[u8]) -> Result<u64, ProviderError> {
    preflight::preflight(text)
}

/// Bytes roxmltree holds per node or attribute: 72 measured.
pub(super) const XML_BYTES: u64 = 80;

/// An upper bound on what roxmltree builds from `text`, whose entity
/// references expand to at most `expansion` bytes: every node and
/// attribute it could hold, the values it copies to normalize them, and
/// the expanded text with its own nodes.
pub(super) fn xml_bound(text: &[u8], expansion: u64) -> u64 {
    // Every element, comment and instruction opens with `<`, a text node
    // lies between two of them, and every attribute has an `=`.
    let opens = text.iter().filter(|&&byte| byte == b'<').count() as u64;
    let equals = text.iter().filter(|&&byte| byte == b'=').count() as u64;
    let nodes = opens
        .saturating_mul(2)
        .saturating_add(equals)
        .saturating_add(1)
        .saturating_add(expansion / 2);
    nodes
        .saturating_mul(XML_BYTES)
        .saturating_add(text.len() as u64)
        .saturating_add(expansion)
}

/// What roxmltree built: every node and attribute at [`XML_BYTES`], and
/// every value it copied out of the text to normalize it.
pub(super) fn xml_bytes(document: &Document) -> u64 {
    let input = document.input_text().as_bytes().as_ptr_range();
    let copied = |value: &str| {
        if value.is_empty() || input.contains(&value.as_ptr()) {
            0
        } else {
            value.len() as u64
        }
    };
    let mut bytes = 0u64;
    for node in document.descendants() {
        bytes = bytes.saturating_add(XML_BYTES);
        if node.is_text() {
            bytes = bytes.saturating_add(node.text().map_or(0, copied));
        }
        for attribute in node.attributes() {
            bytes = bytes
                .saturating_add(XML_BYTES)
                .saturating_add(copied(attribute.value()));
        }
    }
    bytes
}

#[cfg(test)]
mod tests;
