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

use std::collections::HashMap;
use std::ops::Range;
use std::sync::Arc;

use lt_format_api::ProviderError;
use resvg::usvg::fontdb::ID;
use resvg::usvg::roxmltree::{Node, NodeId};
use svgtypes::LengthListParser;

use super::{CLUSTER_BYTES, Inherited, Survey, inherit, too_big, tree};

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

/// What usvg lays out of one `text` element.
pub(super) struct Laid<'a, 'input> {
    /// Every character, in order.
    pub chars: Arc<[char]>,
    /// Each span's element, whose style it takes, and its characters.
    runs: Vec<(Node<'a, 'input>, Range<usize>)>,
    /// Where chunks start, ascending from the first character.
    breaks: Vec<usize>,
    /// Characters within each element, its descendants' included.
    pub within: HashMap<NodeId, u64>,
    /// The characters each element holds itself.
    pub own: HashMap<NodeId, Vec<Range<usize>>>,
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
        let mut within = HashMap::new();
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
                        if let Some(copied) = self.copied(node).0 {
                            let texts: Vec<&'a str> = copied
                                .descendants()
                                .filter(Node::is_text)
                                .filter_map(|text| text.text())
                                .collect();
                            steps
                                .extend(texts.into_iter().rev().map(|text| Step::Text(node, text)));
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
                    if chars.len() > start {
                        runs.push((owner, start..chars.len()));
                        own.entry(owner.id()).or_default().push(start..chars.len());
                    }
                }
                Step::Leave(node, start) => {
                    let count = chars.len() - start;
                    within.insert(node.id(), count as u64);
                    if node.tag_name().name() == "textPath" {
                        breaks.push(chars.len());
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
        let laid = Arc::new(Laid {
            chars: chars.into(),
            runs,
            breaks,
            within,
            own,
        });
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
    /// knows, and the element tests usvg makes to find and read it: it
    /// looks through the XML from its start for the first element with
    /// the id, then collects every text node within it.
    pub(super) fn copied(&mut self, tref: Node<'a, 'input>) -> (Option<Node<'a, 'input>>, u64) {
        let Some(id) = tree::xml_href(tref) else {
            return (None, 0);
        };
        let Some(&(target, tests)) = self.tree.ids.get(id) else {
            return (None, self.tree.nodes);
        };
        if tree::known(target).is_none() {
            return (None, tests);
        }
        let read = *self
            .subtrees
            .entry(target.id())
            .or_insert_with(|| target.descendants().count() as u64);
        (Some(target), tests.saturating_add(read))
    }

    /// What usvg holds and does when it parses a `tref` it copies text
    /// into: the copy, and the element tests that found it.
    ///
    /// # Errors
    ///
    /// [`Limit::Deadline`](lt_format_api::Limit::Deadline) once the tests
    /// pass the cascade's limit.
    pub(super) fn tref(&mut self, node: Node<'a, 'input>) -> Result<u64, ProviderError> {
        if !self.tree.trefs.contains(&node.id()) {
            return Ok(0);
        }
        let (copied, tests) = self.copied(node);
        self.work(tests)?;
        Ok(copied.map_or(0, |copied| {
            copied
                .descendants()
                .filter(Node::is_text)
                .filter_map(|node| node.text())
                .map(|text| text.len() as u64)
                .sum::<u64>()
                .saturating_add(super::DECLARATION_BYTES)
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
        let key = (text.id(), inherited.family);
        let nanos = if let Some(&nanos) = self.layouts.get(&key) {
            nanos
        } else {
            let nanos = self.layout_nanos(text, inherited, laid)?;
            self.layouts.insert(key, nanos);
            nanos
        };
        self.spend(nanos)
    }

    /// The time usvg takes to lay `laid` out, each span drawn with the
    /// family its element declares or inherits from `inherited`.
    fn layout_nanos(
        &mut self,
        text: Node<'a, 'input>,
        inherited: Inherited<'a>,
        laid: &Laid<'a, 'input>,
    ) -> Result<u64, ProviderError> {
        let families = self.families(text, inherited)?;
        let faces = self.glyphs.faces();
        let mut nanos = 0u64;
        let mut first = 0;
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
                let Some(family) = families.get(&owner.id()) else {
                    continue;
                };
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
            }
        }
        Ok(nanos)
    }

    /// The faces of the family each element within the `text` element
    /// `text` draws its spans with, inherited from `inherited` down.
    fn families(
        &mut self,
        text: Node<'a, 'input>,
        inherited: Inherited<'a>,
    ) -> Result<HashMap<NodeId, Arc<[ID]>>, ProviderError> {
        let mut families = HashMap::new();
        let mut stack = vec![(text, inherited)];
        while let Some((node, inherited)) = stack.pop() {
            families.insert(node.id(), self.glyphs.family(inherited.family));
            if node.tag_name().name() == "tref" {
                continue;
            }
            for child in node.children() {
                if self.tree.kept.contains(&child.id()) {
                    let declared = self.cascade(child)?.declared;
                    stack.push((child, inherit(inherited, &declared, self.percent)));
                }
            }
        }
        Ok(families)
    }
}
