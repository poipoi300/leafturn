//! What usvg 0.46 lays out of a `text` element, and how long laying it out
//! takes.
//!
//! usvg collects a text element's characters into chunks: a chunk starts at
//! the first character, at every character an `x` or `y` places, and at the
//! first character within and after a `textPath`. Each text node, or the
//! text a `tref` copies, is a span within its chunk. Laying a chunk out
//! shapes the whole chunk once for each of its spans with the span's face,
//! and again for each face it falls back to, searching every face for one
//! with a missing character; merging the spans' glyphs and placing clusters
//! then takes time that grows with the square of the chunk.
//!
//! Each span is a copy of its element's parsed `font-family` list, one for
//! every chunk the element's text runs into. Laying a text element out
//! looks each span's list up in its cache, and runs `fontdb`'s query for it
//! when the cache has no face for it: once per list and style when the list
//! finds a face, and for every span when it finds none.
//!
//! A chunk along a `textPath` measures the arc length of every segment of
//! the path, checks every glyph not yet placed against each, and finds
//! where each glyph lies on its segment by inverting the arc length. kurbo
//! measures to an accuracy of half a unit over the scale of the text's
//! absolute transform: it halves a curve until an error estimate falls
//! below the accuracy, at most 20 levels deep, and inverts by root finding
//! that stops once the parameter is known to the accuracy over the
//! segment's length. How long both take depends on the curve's size
//! against the accuracy, measured here by octaves of its control polygon.
//! Past 2^30 times the accuracy from the origin, rounding noise in kurbo's
//! subsegments keeps it halving to the last level, and past about 2^54 the
//! root finding cannot narrow the parameter as far as asked and never ends.
//! A text whose transform's scale the survey cannot bound, in a marker, a
//! mask sized to the masked element or a pattern, could reach either. A
//! percentage `startOffset` makes usvg measure the whole path first, at an
//! accuracy of half a unit.

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;

use lt_format_api::ProviderError;
use resvg::usvg::fontdb::ID;
use resvg::usvg::roxmltree::{Document, Node, NodeId};
use svgtypes::LengthListParser;

use resvg::tiny_skia::{Path, PathSegment, Point};

use super::super::fonts::Listed;
use super::shapes::{self, Shape};
use super::{Bound, CLUSTER_BYTES, Inherited, Survey, coarse, placed, too_big, tree};

/// Nanoseconds usvg takes to shape one character once, rounded up from the
/// slowest measured: Noto Nastaliq Urdu at 13 to 15 µs, against Tibetan at
/// 2.7 to 4.4 µs and Latin at 0.15 to 0.4 µs.
pub(super) const SHAPE_NANOS: u64 = 16_384;
/// Nanoseconds per byte of a chunk per character of it that merging spans'
/// glyphs and placing clusters take: 0.2 measured for Latin and 0.45 for
/// text of many scripts, per character squared.
pub(super) const QUAD_NANOS: u64 = 1;
/// Nanoseconds usvg's fallback takes per face to find one with a missing
/// character; 0.66 µs measured.
pub(super) const FACE_NANOS: u64 = 1_024;
/// Nanoseconds `fontdb`'s query takes per name per face it compares the
/// name with: 1.1 measured, 1.4 for names as long as the commonest family
/// name that differ from it only in their last byte.
pub(super) const FAMILY_NANOS: u64 = 2;
/// Nanoseconds each span takes per name of its `font-family` list to parse,
/// copy and look up: 116 measured with one span per text element, 48 with
/// ten.
pub(super) const NAME_NANOS: u64 = 128;
/// Nanoseconds a chunk along a `textPath` takes per segment per glyph to
/// check the glyph against the segment, 0.3 measured.
pub(super) const ALONG_NANOS: u64 = 1;
/// Nanoseconds kurbo 0.13 takes per node of its arc length recursion: 12
/// to 21.1 measured, the most for trees of 24-point quadratures.
pub(super) const NODE_NANOS: u64 = 32;
/// Nanoseconds each root-finding step of inverting an arc length takes
/// besides measuring its subsegment: up to 42.1 measured.
pub(super) const STEP_NANOS: u64 = 64;
/// The most recursion nodes kurbo's `arclen` took measuring a curve as
/// usvg builds one for a text path, by the octave of its control polygon
/// against the accuracy (`floor(log2(polygon / accuracy))`, the first
/// covering every curve under 2^1), when no coordinate lies 2^30 times the
/// accuracy or more from the origin. Found by searching 28 million cubic,
/// quadratic and straight segments, random and built around cusps, double
/// reversals, triple points, loops and coincident points, at every size and
/// offset within that bound, then climbing from the worst of each octave;
/// made non-decreasing.
pub(super) const ARCLEN_NODES: [u16; 34] = [
    1, 1, 1, 1, 1, 1, 1, 1, 5, 11, 15, 19, 23, 27, 31, 35, 39, 43, 47, 51, 55, 59, 63, 67, 75, 75,
    79, 83, 91, 91, 91, 103, 103, 103,
];
/// The most nodes `inv_arclen` took in all its arc length calls placing a
/// glyph on such a curve, found by the same search. It took at most two
/// root-finding steps more than the octave.
pub(super) const INVERSE_NODES: [u16; 34] = [
    1, 3, 5, 6, 7, 8, 13, 16, 22, 31, 42, 56, 65, 74, 85, 96, 113, 132, 149, 170, 180, 196, 228,
    228, 251, 274, 280, 291, 336, 337, 342, 342, 342, 364,
];
/// How many times the most found [`ARCLEN_NODES`] and [`INVERSE_NODES`]
/// allow.
pub(super) const NODES_MARGIN: u64 = 2;
/// The farthest a path may lie from the text's origin against the
/// accuracy. Within it kurbo's rounding cannot reach its error threshold
/// at any level: its subsegments are computed to within ten units in the
/// last place of their coordinates, which is 2^-52 of them, and the
/// threshold falls to 2^-20 of the accuracy over up to 35 root-finding
/// steps, so rounding counts from 2^31.7 on. Past it, measured: a cusp's
/// subsegment took 2^21 nodes, every level full; and a segment over 2^54
/// times the accuracy never finished being inverted.
pub(super) const MAX_REACH: f32 = 1_073_741_824.0;
/// The most nodes any arc length call takes: a full tree 20 levels deep.
pub(super) const MAX_ARCLEN_NODES: u64 = (1 << 21) - 1;
/// Octaves of control polygon kept per path, from 2^-160 units up.
const OCTAVES: usize = 300;
const FIRST_OCTAVE: i32 = -160;

/// The faces each element's spans draw with, and what usvg makes of their
/// `font-family` list, by element.
type Families = HashMap<NodeId, (Arc<[ID]>, Listed)>;

/// A bound on the scale usvg measures a text element's paths at, as bits:
/// its absolute transform's, at least 1, with room for rounding; `None`
/// when the survey cannot bound it.
pub(super) type Accuracy = Option<u32>;

/// A path a `textPath` follows, as usvg measures it: its segments by the
/// octave of their control polygon, each close counted, in the path's own
/// units, and bounds on the path's own transform: how much it may scale a
/// distance, and how far from the text's origin a point may lie.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Course {
    octaves: Box<[u64; OCTAVES]>,
    stretch: f32,
    reach: f32,
}

impl Course {
    /// The bound usvg's accuracy in `inherited`'s text allows on how much
    /// its absolute transform scales a distance: the survey's, at least 1,
    /// doubled for rounding.
    pub(super) fn accuracy(inherited: &Inherited) -> Accuracy {
        let scale = 2.0 * f32::from_bits(inherited.scale).max(1.0);
        (!inherited.unbounded && scale.is_finite()).then(|| coarse(scale).to_bits())
    }

    /// Nanoseconds kurbo takes measuring every segment once, and placing
    /// one glyph, at an accuracy of half a unit over `scale`; `None` when
    /// rounding noise could take it to its full depth or keep it inverting
    /// forever.
    fn measuring(&self, scale: f32) -> Option<(u64, u64)> {
        // usvg's accuracy is 0.5 / scale, so a length over the accuracy is
        // twice it times the scale.
        let against = 2.0 * scale;
        let within = self.reach * against <= MAX_REACH;
        if !within {
            return None;
        }
        let (mut nodes, mut top) = (0u64, None);
        for (octave, nodes_each) in self.octaves(against) {
            nodes = nodes.saturating_add(nodes_each);
            top = top.max(Some(octave));
        }
        let glyph = top.map_or(0, |octave| {
            let steps = u64::try_from(octave).map_or(u64::MAX, |octave| octave + 3);
            u64::from(INVERSE_NODES[octave])
                .saturating_mul(NODES_MARGIN * NODE_NANOS)
                .saturating_add(steps.saturating_mul(STEP_NANOS))
        });
        Some((nodes.saturating_mul(NODES_MARGIN * NODE_NANOS), glyph))
    }

    /// Nanoseconds usvg takes measuring the whole path for a percentage
    /// `startOffset`, at an accuracy of half a unit: every curve its full
    /// depth when rounding noise may drive kurbo there.
    pub(super) fn lengthening(&self) -> u64 {
        if self.reach * 2.0 <= MAX_REACH {
            let nodes = self
                .octaves(2.0)
                .fold(0u64, |sum, (_, nodes)| sum.saturating_add(nodes));
            nodes.saturating_mul(NODES_MARGIN * NODE_NANOS)
        } else {
            self.segments()
                .saturating_mul(MAX_ARCLEN_NODES)
                .saturating_mul(NODE_NANOS)
        }
    }

    pub(super) fn segments(&self) -> u64 {
        self.octaves.iter().sum()
    }

    /// Each octave of curve against an accuracy `1 / against` that holds
    /// segments, with the arc length nodes they take together. A polygon in
    /// the path's units is at most `stretch` times as long in the text's,
    /// times `sqrt(2)` since the bound is on the larger coordinate.
    fn octaves(&self, against: f32) -> impl Iterator<Item = (usize, u64)> + '_ {
        let factor = f64::from(against) * f64::from(self.stretch) * std::f64::consts::SQRT_2;
        #[expect(
            clippy::cast_possible_truncation,
            reason = "clamped well within i64; NaN, which the reach rules out, gives 0"
        )]
        let shift = factor.log2().ceil().clamp(-1e4, 1e4) as i64;
        let last = ARCLEN_NODES.len() - 1;
        self.octaves
            .iter()
            .zip(i64::from(FIRST_OCTAVE)..)
            .filter(|&(&count, _)| count > 0)
            .map(move |(&count, octave)| {
                let octave = usize::try_from(octave + shift).map_or(0, |octave| octave.min(last));
                (
                    octave,
                    count.saturating_mul(u64::from(ARCLEN_NODES[octave])),
                )
            })
    }
}

/// The octave of a control polygon `length` long, as [`Course`] indexes
/// it: `floor(log2(length))`, read from its exponent. Zero and subnormal
/// lengths fall in the first octave kept, and longer ones than kept in the
/// last.
pub(super) fn octave(length: f64) -> usize {
    let exponent = i64::try_from((length.to_bits() >> 52) & 0x7FF).unwrap_or(0) - 1023;
    if length <= 0.0 {
        return 0;
    }
    usize::try_from(exponent - i64::from(FIRST_OCTAVE)).map_or(0, |octave| octave.min(OCTAVES - 1))
}

/// The control polygon of every segment of `path` as kurbo measures it for
/// usvg: a line as a cubic with its inner points on it, a quadratic raised
/// to a cubic, a close as a line back to its subpath's start.
pub(super) fn polygons(path: &Path) -> impl Iterator<Item = f64> + '_ {
    let distance = |a: Point, b: Point| {
        (f64::from(b.x) - f64::from(a.x)).hypot(f64::from(b.y) - f64::from(a.y))
    };
    let (mut start, mut last) = (Point::zero(), Point::zero());
    path.segments().filter_map(move |segment| {
        let (length, end) = match segment {
            PathSegment::MoveTo(point) => {
                (start, last) = (point, point);
                return None;
            }
            PathSegment::LineTo(point) => (distance(last, point), point),
            PathSegment::QuadTo(control, point) => {
                let raised = kurbo::QuadBez::new(
                    (f64::from(last.x), f64::from(last.y)),
                    (f64::from(control.x), f64::from(control.y)),
                    (f64::from(point.x), f64::from(point.y)),
                )
                .raise();
                (cubic_polygon(&raised), point)
            }
            PathSegment::CubicTo(first, second, point) => {
                let cubic = kurbo::CubicBez::new(
                    (f64::from(last.x), f64::from(last.y)),
                    (f64::from(first.x), f64::from(first.y)),
                    (f64::from(second.x), f64::from(second.y)),
                    (f64::from(point.x), f64::from(point.y)),
                );
                (cubic_polygon(&cubic), point)
            }
            PathSegment::Close => (distance(last, start), start),
        };
        last = end;
        Some(length)
    })
}

fn cubic_polygon(cubic: &kurbo::CubicBez) -> f64 {
    (cubic.p1 - cubic.p0).hypot() + (cubic.p2 - cubic.p1).hypot() + (cubic.p3 - cubic.p2).hypot()
}

/// What usvg lays out of one `text` element.
pub(super) struct Laid<'a, 'input> {
    /// Every character, in order.
    pub chars: Arc<[char]>,
    /// Each span's element, whose style it takes, and its characters.
    runs: Vec<(Node<'a, 'input>, Range<usize>)>,
    /// Where chunks start, ascending from the first character.
    breaks: Vec<usize>,
    /// Each `textPath` usvg follows and the characters within it, in order.
    paths: Vec<(Node<'a, 'input>, Range<usize>)>,
    /// The characters within each element, its descendants' included.
    extents: HashMap<NodeId, Range<usize>>,
    /// The spans usvg makes of the runs before each, and of them all.
    spans: Vec<u64>,
    /// The characters each element holds itself.
    pub own: HashMap<NodeId, Vec<Range<usize>>>,
}

/// What an element a `tref` copies holds: its nodes, which usvg reads,
/// and its text nodes, a range of [`Texts`], with their bytes and
/// characters.
#[derive(Clone, Copy, Debug)]
pub(super) struct Subtree {
    pub nodes: u64,
    pub texts: (usize, usize),
    pub bytes: u64,
    pub chars: usize,
}

/// The document's text nodes in document order, by node number, with the
/// bytes and characters before each: the text nodes within an element
/// are a run of them, whose totals two subtractions give.
pub(super) struct Texts {
    ids: Vec<u32>,
    bytes: Vec<u64>,
    chars: Vec<u64>,
}

impl Texts {
    fn of(document: &Document) -> Self {
        let mut texts = Texts {
            ids: Vec::new(),
            bytes: vec![0],
            chars: vec![0],
        };
        let (mut bytes, mut chars) = (0u64, 0u64);
        for node in document.descendants() {
            if let Some(text) = node.text().filter(|_| node.is_text()) {
                bytes = bytes.saturating_add(text.len() as u64);
                chars = chars.saturating_add(text.chars().count() as u64);
                texts.ids.push(node.id().get());
                texts.bytes.push(bytes);
                texts.chars.push(chars);
            }
        }
        texts
    }

    /// Bytes the index holds.
    fn held(&self) -> u64 {
        (size_of_val(&*self.ids) + size_of_val(&*self.bytes) + size_of_val(&*self.chars)) as u64
    }

    /// The text nodes within the element numbered `first`, whose content
    /// ends at node `last`.
    fn within(&self, first: usize, last: usize) -> Subtree {
        let start = self.ids.partition_point(|&id| id as usize <= first);
        let end = self.ids.partition_point(|&id| id as usize <= last);
        Subtree {
            nodes: (last - first + 1) as u64,
            texts: (start, end),
            bytes: self.bytes[end] - self.bytes[start],
            chars: usize::try_from(self.chars[end] - self.chars[start]).unwrap_or(usize::MAX),
        }
    }

    /// The text nodes of `subtree` in `document`.
    pub fn of_subtree<'a, 'input>(
        &self,
        document: &'a Document<'input>,
        subtree: Subtree,
    ) -> impl DoubleEndedIterator<Item = &'a str> {
        self.ids[subtree.texts.0..subtree.texts.1]
            .iter()
            .filter_map(|&id| {
                document
                    .get_node(NodeId::new(id))
                    .and_then(|node| node.text())
            })
    }
}

impl Laid<'_, '_> {
    /// The characters `node` holds itself.
    pub fn own_chars(&self, node: NodeId) -> Vec<char> {
        self.own
            .get(&node)
            .into_iter()
            .flatten()
            .flat_map(|range| self.chars[range.clone()].iter().copied())
            .collect()
    }

    /// The spans usvg makes of the text `node` holds itself: one for each
    /// chunk each of its text nodes runs into.
    pub fn pieces(&self, node: NodeId) -> u64 {
        self.own
            .get(&node)
            .into_iter()
            .flatten()
            .map(|range| self.split(range))
            .sum()
    }

    /// The characters within `node`, its descendants' included, and the
    /// spans usvg makes of them.
    pub fn within(&self, node: NodeId) -> (u64, u64) {
        let Some(extent) = self.extents.get(&node) else {
            return (0, 0);
        };
        let first = self
            .runs
            .partition_point(|(_, run)| run.start < extent.start);
        let last = self.runs.partition_point(|(_, run)| run.start < extent.end);
        (extent.len() as u64, self.spans[last] - self.spans[first])
    }

    /// The spans usvg makes of `range`: one for each chunk it runs into.
    fn split(&self, range: &Range<usize>) -> u64 {
        let starts = self.breaks.partition_point(|&start| start <= range.start);
        let within = self.breaks.partition_point(|&start| start < range.end) - starts;
        1 + within as u64
    }
}

/// A step of the walk over a text element.
enum Step<'a, 'input> {
    Enter(Node<'a, 'input>),
    Leave(Node<'a, 'input>, usize),
    Text(Node<'a, 'input>, &'a str),
}

impl<'a, 'input> Survey<'a, 'input> {
    /// What usvg lays out of the `text` element `text`, which usvg keeps.
    ///
    /// # Errors
    ///
    /// [`Limit::Memory`](lt_format_api::Limit::Memory) when its characters
    /// alone, each holding a cluster, pass the budget.
    pub(super) fn laid(
        &mut self,
        text: Node<'a, 'input>,
    ) -> Result<Arc<Laid<'a, 'input>>, ProviderError> {
        if let Some(laid) = self.laid.get(&text.id()) {
            return Ok(Arc::clone(laid));
        }
        let most = self.budget / CLUSTER_BYTES;
        let mut chars: Vec<char> = Vec::new();
        let mut runs = Vec::new();
        let mut breaks = vec![0];
        let mut paths = Vec::new();
        let mut extents = HashMap::new();
        let mut own: HashMap<NodeId, Vec<Range<usize>>> = HashMap::new();
        let mut steps = vec![Step::Enter(text)];
        while let Some(step) = steps.pop() {
            match step {
                Step::Enter(node) => {
                    let start = chars.len();
                    let name = node.tag_name().name();
                    if name == "textPath" {
                        breaks.push(start);
                    }
                    steps.push(Step::Leave(node, start));
                    if name == "tref" {
                        if let Some((target, copied)) = self.copied(node)?.0
                            && let Some(texts) = self.texts.clone()
                        {
                            steps.extend(
                                texts
                                    .of_subtree(target.document(), copied)
                                    .rev()
                                    .map(|text| Step::Text(node, text)),
                            );
                        }
                        continue;
                    }
                    for child in node.children().rev() {
                        if let Some(text) = child.text().filter(|_| child.is_text()) {
                            steps.push(Step::Text(node, text));
                        } else if self.tree.kept.contains(&child.id()) {
                            steps.push(Step::Enter(child));
                        }
                    }
                }
                Step::Text(owner, text) => {
                    let start = chars.len();
                    chars.extend(text.chars());
                    if chars.len() as u64 > most {
                        return Err(too_big());
                    }
                    if chars.len() == start {
                        continue;
                    }
                    // usvg joins the text a `tref` copies into one span.
                    let joined = owner.tag_name().name() == "tref"
                        && runs
                            .last()
                            .is_some_and(|(last, range): &(Node, Range<usize>)| {
                                *last == owner && range.end == start
                            });
                    if joined {
                        if let Some((_, range)) = runs.last_mut() {
                            range.end = chars.len();
                        }
                        if let Some(range) = own
                            .get_mut(&owner.id())
                            .and_then(|ranges| ranges.last_mut())
                        {
                            range.end = chars.len();
                        }
                    } else {
                        runs.push((owner, start..chars.len()));
                        own.entry(owner.id()).or_default().push(start..chars.len());
                    }
                }
                Step::Leave(node, start) => {
                    let count = chars.len() - start;
                    extents.insert(node.id(), start..chars.len());
                    if node.tag_name().name() == "textPath" {
                        breaks.push(chars.len());
                        // usvg follows only a text element's own text paths.
                        if node.parent() == Some(text) {
                            paths.push((node, start..chars.len()));
                        }
                        continue;
                    }
                    // A text, span or copy places as many of its characters
                    // as its lists give positions.
                    for name in ["x", "y"] {
                        let placed = tree::attribute(node, name)
                            .map_or(0, |list| LengthListParser::from(list).flatten().count());
                        breaks.extend(start..start + placed.min(count));
                    }
                }
            }
        }
        breaks.sort_unstable();
        breaks.dedup();
        breaks.retain(|&start| start < chars.len());
        let mut laid = Laid {
            chars: chars.into(),
            runs,
            breaks,
            paths,
            extents,
            spans: Vec::new(),
            own,
        };
        laid.spans = std::iter::once(0)
            .chain(laid.runs.iter().scan(0u64, |spans, (_, run)| {
                *spans = spans.saturating_add(laid.split(run));
                Some(*spans)
            }))
            .collect();
        let laid = Arc::new(laid);
        self.laid.insert(text.id(), Arc::clone(&laid));
        Ok(laid)
    }

    /// The text element `node` lies in, when usvg lays one out for it.
    pub(super) fn laid_of(&self, node: Node<'a, 'input>) -> Option<Arc<Laid<'a, 'input>>> {
        let text = node
            .ancestors()
            .find(|ancestor| ancestor.tag_name().name() == "text")?;
        self.laid.get(&text.id()).cloned()
    }

    /// The element a `tref` copies the text of, when usvg finds one it
    /// knows, with what it holds, and the element tests usvg makes to find
    /// and read it: it looks through the XML from its start for the first
    /// element with the id, then collects every text node within it. The
    /// survey reads each such element once, however many copy it, from
    /// one index of the document's text nodes, both counted as its own.
    ///
    /// # Errors
    ///
    /// [`Limit::Memory`](lt_format_api::Limit::Memory) once the survey's
    /// own tables pass the budget.
    pub(super) fn copied(
        &mut self,
        tref: Node<'a, 'input>,
    ) -> Result<(Option<(Node<'a, 'input>, Subtree)>, u64), ProviderError> {
        let Some(id) = tree::xml_href(tref) else {
            return Ok((None, 0));
        };
        let Some(&(target, tests)) = self.tree.ids.get(id) else {
            return Ok((None, self.tree.nodes));
        };
        if tree::known(target).is_none() {
            return Ok((None, tests));
        }
        let subtree = match self.subtrees.get(&target.id()) {
            Some(&subtree) => subtree,
            None => {
                let texts = match &self.texts {
                    Some(texts) => Rc::clone(texts),
                    None => {
                        let texts = Rc::new(Texts::of(target.document()));
                        self.remember(texts.held())?;
                        Rc::clone(self.texts.insert(texts))
                    }
                };
                let first = target.id().get_usize();
                let subtree = texts.within(first, self.tree.ends[first]);
                self.remember(size_of::<(NodeId, Subtree)>() as u64)?;
                self.subtrees.insert(target.id(), subtree);
                subtree
            }
        };
        Ok((Some((target, subtree)), tests.saturating_add(subtree.nodes)))
    }

    /// What usvg holds and does when it parses a `tref` it copies text
    /// into: the copy, a text node like any other, and the element tests
    /// that found it.
    ///
    /// # Errors
    ///
    /// [`Limit::Deadline`](lt_format_api::Limit::Deadline) once the tests
    /// pass the cascade's limit.
    pub(super) fn tref(&mut self, node: Node<'a, 'input>) -> Result<u64, ProviderError> {
        if !self.tree.trefs.contains(&node.id()) {
            return Ok(0);
        }
        let (copied, tests) = self.copied(node)?;
        self.work(tests)?;
        Ok(copied.map_or(0, |(_, copied)| {
            super::TEXT_NODE_BYTES.saturating_add(copied.bytes.saturating_mul(2))
        }))
    }

    /// Counts the time usvg takes to lay out the `text` element `text`,
    /// which inherits `inherited` and holds `laid`.
    ///
    /// # Errors
    ///
    /// [`Limit::Deadline`](lt_format_api::Limit::Deadline) once conversion
    /// would take too long.
    pub(super) fn lay_out(
        &mut self,
        text: Node<'a, 'input>,
        inherited: Inherited<'a>,
        laid: &Laid<'a, 'input>,
    ) -> Result<(), ProviderError> {
        let accuracy = Course::accuracy(&inherited);
        let key = (text.id(), inherited.family, accuracy);
        let nanos = if let Some(&nanos) = self.layouts.get(&key) {
            nanos
        } else {
            let nanos = self.layout_nanos(text, inherited, accuracy, laid)?;
            self.layouts.insert(key, nanos);
            nanos
        };
        self.spend(nanos)
    }

    /// The time usvg takes to lay `laid` out, each span drawn with the
    /// family its element declares or inherits from `inherited`, its text
    /// paths measured at `accuracy`.
    ///
    /// # Errors
    ///
    /// [`Limit::Deadline`](lt_format_api::Limit::Deadline) for glyphs along
    /// a path usvg may never finish measuring.
    fn layout_nanos(
        &mut self,
        text: Node<'a, 'input>,
        inherited: Inherited<'a>,
        accuracy: Accuracy,
        laid: &Laid<'a, 'input>,
    ) -> Result<u64, ProviderError> {
        let families = self.families(text, inherited)?;
        let faces = self.glyphs.faces();
        let mut queried = HashSet::new();
        // What measuring each text path takes per chunk and per glyph, and
        // its segments.
        let mut measured: HashMap<NodeId, (u64, u64, u64)> = HashMap::new();
        let mut nanos = 0u64;
        let mut first = 0;
        let mut along = laid.paths.iter().peekable();
        for (index, &start) in laid.breaks.iter().enumerate() {
            let end = laid
                .breaks
                .get(index + 1)
                .copied()
                .unwrap_or(laid.chars.len());
            let chunk = &laid.chars[start..end];
            let count = chunk.len() as u64;
            while laid.runs[first].1.end <= start {
                first += 1;
            }
            // Rounds by the first face of each span's family.
            let mut rounds: HashMap<ID, u64> = HashMap::new();
            let mut shaped = false;
            for (owner, _) in laid.runs[first..]
                .iter()
                .take_while(|(_, range)| range.start < end)
            {
                let Some((family, listed)) = families.get(&owner.id()) else {
                    continue;
                };
                // Spans of one element share a list and style, so the query
                // runs once for them when it finds a face. It may run once for
                // several elements whose lists and styles match; it is
                // counted once for each.
                nanos = nanos.saturating_add(listed.names.saturating_mul(NAME_NANOS));
                if family.is_empty() || queried.insert(owner.id()) {
                    nanos = nanos.saturating_add(
                        listed
                            .compared
                            .saturating_mul(faces)
                            .saturating_mul(FAMILY_NANOS),
                    );
                }
                let Some(&face) = family.first() else {
                    continue;
                };
                let times = match rounds.get(&face) {
                    Some(&times) => times,
                    None => {
                        let times = self.glyphs.rounds(family, chunk);
                        rounds.insert(face, times);
                        times
                    }
                };
                shaped = true;
                nanos = nanos
                    .saturating_add(times.saturating_mul(count).saturating_mul(SHAPE_NANOS))
                    .saturating_add((times - 1).saturating_mul(faces).saturating_mul(FACE_NANOS));
            }
            if shaped {
                let bytes: u64 = chunk
                    .iter()
                    .map(|character| character.len_utf8() as u64)
                    .sum();
                nanos =
                    nanos.saturating_add(bytes.saturating_mul(count).saturating_mul(QUAD_NANOS));
                while along.next_if(|(_, within)| within.end <= start).is_some() {}
                if let Some(&&(path, ref within)) = along.peek()
                    && within.contains(&start)
                {
                    let (per_chunk, per_glyph, segments) =
                        if let Some(&known) = measured.get(&path.id()) {
                            known
                        } else {
                            let known = match self.course(path)? {
                                Some(course) if course.segments() > 0 => {
                                    let scale = accuracy.map(f32::from_bits);
                                    let (chunk, glyph) = scale
                                        .and_then(|scale| course.measuring(scale))
                                        .ok_or(ProviderError::LimitExceeded(
                                            lt_format_api::Limit::Deadline,
                                        ))?;
                                    (chunk, glyph, course.segments())
                                }
                                _ => (0, 0, 0),
                            };
                            measured.insert(path.id(), known);
                            known
                        };
                    let each = per_glyph.saturating_add(segments.saturating_mul(ALONG_NANOS));
                    nanos = nanos
                        .saturating_add(per_chunk)
                        .saturating_add(count.saturating_mul(each));
                }
            }
        }
        Ok(nanos)
    }

    /// The path the `textPath` `text_path` follows, as the survey counts
    /// it, when usvg finds one.
    pub(super) fn path_of(
        &mut self,
        text_path: Node<'a, 'input>,
    ) -> Result<Option<Shape>, ProviderError> {
        let Some(target) = tree::href(text_path).and_then(|id| self.link(id)) else {
            return Ok(None);
        };
        let inherited = self.context(target)?;
        Ok(Some(self.shape(target, &inherited)))
    }

    /// The path the `textPath` `text_path` follows, as usvg measures it,
    /// when usvg finds one; read once per path.
    pub(super) fn course(
        &mut self,
        text_path: Node<'a, 'input>,
    ) -> Result<Option<Course>, ProviderError> {
        let Some(target) = tree::href(text_path).and_then(|id| self.link(id)) else {
            return Ok(None);
        };
        if let Some(course) = self.courses.get(&target.id()) {
            return Ok(Some(course.clone()));
        }
        let declared = self.cascade(target)?.declared;
        let bound = Bound::of(&placed(
            Inherited::default(),
            target,
            &declared,
            self.percent,
        ));
        let inherited = self.context(target)?;
        let shape = self.shape(target, &inherited);
        let mut octaves = Box::new([0u64; OCTAVES]);
        if shape.segments > 0 && !shape.runaway {
            let font = f32::from_bits(inherited.font);
            if let Some(path) = shapes::path(target, font, self.percent) {
                for length in polygons(&path) {
                    octaves[octave(length)] += 1;
                }
            }
        }
        let course = Course {
            octaves,
            stretch: bound.scale,
            reach: bound.shift + bound.scale * shape.magnitude,
        };
        self.courses.insert(target.id(), course.clone());
        Ok(Some(course))
    }

    /// The faces of the family each element within the `text` element
    /// `text` draws its spans with, inherited from `inherited` down, and
    /// what usvg makes of its `font-family` list.
    fn families(
        &mut self,
        text: Node<'a, 'input>,
        inherited: Inherited<'a>,
    ) -> Result<Families, ProviderError> {
        let mut families = HashMap::new();
        let mut stack = vec![(text, inherited)];
        while let Some((node, inherited)) = stack.pop() {
            families.insert(node.id(), self.query(inherited.family));
            if node.tag_name().name() == "tref" {
                continue;
            }
            for child in node.children() {
                if self.tree.kept.contains(&child.id()) {
                    stack.push((child, self.hands(inherited, child)?));
                }
            }
        }
        Ok(families)
    }
}
