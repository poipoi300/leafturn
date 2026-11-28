//! The time usvg takes to break its tree's recursive resources once it has
//! built it, before it converts anything.
//!
//! For fills and strokes into patterns, and clip paths, masks and filters
//! into their own kind, usvg walks every element of its tree for the
//! resources of the kind. Within each, a pattern copied by a `use`
//! included, it walks every element, and for each whose property links
//! anywhere, it walks every element of what the link names, for one that
//! links back. Each link back it finds is set to `none`, and the walk starts
//! over from the first resource, so a pass is made for every one, plus the
//! last that finds none.
//!
//! The survey counts a pass over the tree as usvg's parse builds it, in
//! place and through every copy, by the rules [`tree`](super::tree) keeps
//! elements by, and bounds the links back by the elements within the
//! resources, or within what their links name, that link to a resource of
//! the kind. A property of `inherit` takes the value usvg's parse gave it:
//! a fill's or stroke's nearest ancestor's in the tree, a copy's within the
//! `use`, and a clip path's, mask's or filter's parent's.
//!
//! usvg then reads, for every `feImage` of its tree, the filter list of
//! the element it links to whole, in one pass.

use std::collections::{HashMap, HashSet};

use lt_format_api::{Limit, ProviderError};
use resvg::usvg::roxmltree::{Node, NodeId};

use super::{
    CLIP_PATH, FILL, FILTER, HREF_NANOS, MASK, MAX_DEPTH, MAX_NANOS, STROKE, Survey, too_big, tree,
    urls,
};

/// Nanoseconds usvg takes per element of its tree on one of these walks:
/// a pattern of 200 links to a group of 1,000 elements took 7 ms a pass in
/// a debug build, 35 ns an element.
pub(super) const FIX_NANOS: u64 = 48;

/// Nanoseconds usvg takes per byte of a filter list it reads for an
/// `feImage`: 200 copies of one linking to a 2 MB list took 12.5 s in a
/// debug build, 31 ns a byte.
const FILTER_LIST_NANOS: u64 = 32;

/// The property each walk reads, by its index in the cascade, and the
/// resource it breaks.
const WALKS: [(usize, &str); 5] = [
    (FILL, "pattern"),
    (STROKE, "pattern"),
    (CLIP_PATH, "clipPath"),
    (MASK, "mask"),
    (FILTER, "filter"),
];

/// What one walk meets within an element of usvg's tree, in place or
/// copied, with what it holds.
#[derive(Clone, Copy, Debug, Default)]
struct Within {
    /// Elements and text nodes.
    nodes: u64,
    /// Time to walk them, reading the property of each.
    walk: u64,
    /// Elements whose property links to a resource of the kind.
    back: u64,
    /// For each element whose property links anywhere, the time to walk
    /// what it names, and its elements that link to a resource of the kind.
    linked_walk: u64,
    linked_back: u64,
    /// Over the resources of the kind within: the time a pass takes over
    /// each, and the links back it may find there.
    pass: u64,
    found: u64,
    /// The time to read the filter lists the `feImage` elements link to.
    images: u64,
}

impl Within {
    fn add(&mut self, other: Self) {
        self.nodes = self.nodes.saturating_add(other.nodes);
        self.walk = self.walk.saturating_add(other.walk);
        self.back = self.back.saturating_add(other.back);
        self.linked_walk = self.linked_walk.saturating_add(other.linked_walk);
        self.linked_back = self.linked_back.saturating_add(other.linked_back);
        self.pass = self.pass.saturating_add(other.pass);
        self.found = self.found.saturating_add(other.found);
        self.images = self.images.saturating_add(other.images);
    }
}

/// A value `inherit` resolves to, compared by where it lies.
type Context = Option<(usize, usize)>;

fn context(value: Option<&str>) -> Context {
    value.map(|value| (value.as_ptr() as usize, value.len()))
}

/// One walk's state: what each element with an id holds, by whether it
/// lies within text, whether its links were followed and what `inherit`
/// resolves to there, the targets of `use` elements being copied, and the
/// values elements hold in place, by property.
struct Walk<'a> {
    property: usize,
    kind: &'static str,
    known: HashMap<(NodeId, bool, bool, Context), Within>,
    open: HashSet<NodeId>,
    placed: HashMap<(NodeId, usize), Option<&'a str>>,
}

/// Whether a property is inherited, so that `inherit` takes the nearest
/// ancestor's value rather than the parent's.
const fn inherited(property: usize) -> bool {
    matches!(property, FILL | STROKE)
}

impl<'a, 'input> Survey<'a, 'input> {
    /// Counts the time usvg takes to break recursive patterns, clip paths,
    /// masks and filters in the tree it builds from `root`.
    ///
    /// # Errors
    ///
    /// [`Limit::Deadline`](lt_format_api::Limit::Deadline) once the passes
    /// would take too long, and [`Limit::Memory`](lt_format_api::Limit::Memory)
    /// for copies nested past [`MAX_DEPTH`].
    pub(super) fn fixes(&mut self, root: Node<'a, 'input>) -> Result<(), ProviderError> {
        for (property, kind) in WALKS {
            let mut walk = Walk {
                property,
                kind,
                known: HashMap::new(),
                open: HashSet::new(),
                placed: HashMap::new(),
            };
            let tree = self.within(&mut walk, root, false, true, None, 0)?;
            // Each pass walks the whole tree for the resources, then each.
            let pass = tree
                .nodes
                .saturating_mul(FIX_NANOS)
                .saturating_add(tree.pass);
            self.spend(pass.saturating_mul(tree.found.saturating_add(1)))?;
            self.spend(tree.images)?;
        }
        Ok(())
    }

    /// What `walk` meets within `node` as usvg's tree holds it, `textual`
    /// when it lies within a `text` element, where `inherit` resolves to
    /// `inherit`. Links are followed only when `follow`: what a link names
    /// is walked for links back, not beyond.
    fn within(
        &mut self,
        walk: &mut Walk<'a>,
        node: Node<'a, 'input>,
        textual: bool,
        follow: bool,
        inherit: Option<&'a str>,
        depth: usize,
    ) -> Result<Within, ProviderError> {
        if depth > 2 * MAX_DEPTH {
            return Err(too_big());
        }
        let Some(name) = tree::known(node) else {
            return Ok(Within::default());
        };
        if name == "style" || (textual && !tree::span(node, name)) {
            return Ok(Within::default());
        }
        let key = (node.id(), textual, follow, context(inherit));
        if let Some(&known) = walk.known.get(&key) {
            return Ok(known);
        }
        let (mut within, value) = self.met(walk, node, follow, inherit, depth)?;
        // What `inherit` resolves to within it.
        let inherit = if inherited(walk.property) {
            value.or(inherit)
        } else {
            value
        };
        if name == "use" && !textual {
            let target = tree::xml_href(node)
                .and_then(|id| self.tree.ids.get(id))
                .map(|&(target, _)| target);
            // usvg skips a `use` that would copy itself.
            if let Some(target) = target
                && walk.open.insert(target.id())
            {
                let copied = self.within(walk, target, false, follow, inherit, depth + 1);
                walk.open.remove(&target.id());
                within.add(copied?);
            }
        } else if !(textual && name == "tref") {
            let textual = textual || name == "text";
            for child in node.children() {
                if textual && child.is_text() {
                    within.nodes = within.nodes.saturating_add(1);
                    within.walk = within.walk.saturating_add(FIX_NANOS);
                } else if child.is_element() {
                    within.add(self.within(walk, child, textual, follow, inherit, depth + 1)?);
                }
            }
        } else {
            // The text a `tref` copies.
            within.nodes = within.nodes.saturating_add(1);
            within.walk = within.walk.saturating_add(FIX_NANOS);
        }
        if follow && name == walk.kind {
            let pass = within.walk.saturating_add(within.linked_walk);
            let found = within.back.saturating_add(within.linked_back);
            within.pass = within.pass.saturating_add(pass);
            within.found = within.found.saturating_add(found);
        }
        if node.attribute("id").is_some() {
            walk.known.insert(key, within);
        }
        // Counting time as it goes keeps a document that passes the limit
        // from being walked to its end.
        if within.pass > MAX_NANOS {
            return Err(ProviderError::LimitExceeded(Limit::Deadline));
        }
        Ok(within)
    }

    /// What `walk` meets at the element `node` itself, where `inherit`
    /// resolves to `inherit`: its property, and when `follow`, what that
    /// links to. With the value usvg gives the property there.
    fn met(
        &mut self,
        walk: &mut Walk<'a>,
        node: Node<'a, 'input>,
        follow: bool,
        inherit: Option<&'a str>,
        depth: usize,
    ) -> Result<(Within, Option<&'a str>), ProviderError> {
        let mut own = Within {
            nodes: 1,
            walk: FIX_NANOS,
            ..Within::default()
        };
        if follow && walk.property == FILL && node.has_tag_name("feImage") {
            own.images = self.image(walk, node)?;
        }
        let Some(value) = self.value(node, walk.property, inherit)? else {
            return Ok((own, None));
        };
        own.walk = own
            .walk
            .saturating_add((value.len() as u64).saturating_mul(HREF_NANOS));
        let Some(linked) = urls(value).next().and_then(|id| self.link(id)) else {
            return Ok((own, Some(value)));
        };
        if linked.has_tag_name(walk.kind) {
            own.back = 1;
        }
        if follow {
            let around = self.placed_context(walk, linked, walk.property)?;
            let named = self.within(walk, linked, false, false, around, depth + 1)?;
            own.linked_walk = named.walk;
            own.linked_back = named.back;
        }
        Ok((own, Some(value)))
    }

    /// The value usvg gives `property` on `node`, where `inherit` resolves
    /// to `inherit`.
    fn value(
        &mut self,
        node: Node<'a, 'input>,
        property: usize,
        inherit: Option<&'a str>,
    ) -> Result<Option<&'a str>, ProviderError> {
        let declared = self.cascade(node)?.declared[property].map(|value| value.text);
        Ok(match declared {
            Some("inherit") => inherit,
            declared => declared,
        })
    }

    /// The value `property` holds on `node` in place.
    fn placed_value(
        &mut self,
        walk: &mut Walk<'a>,
        node: Node<'a, 'input>,
        property: usize,
    ) -> Result<Option<&'a str>, ProviderError> {
        if let Some(&value) = walk.placed.get(&(node.id(), property)) {
            return Ok(value);
        }
        let around = self.placed_context(walk, node, property)?;
        let value = self.value(node, property, around)?;
        walk.placed.insert((node.id(), property), value);
        Ok(value)
    }

    /// What `inherit` resolves to on `node` in place: its parent's value,
    /// or for an inherited property, its nearest ancestor's.
    fn placed_context(
        &mut self,
        walk: &mut Walk<'a>,
        node: Node<'a, 'input>,
        property: usize,
    ) -> Result<Option<&'a str>, ProviderError> {
        let Some(parent) = node.parent_element() else {
            return Ok(None);
        };
        let value = self.placed_value(walk, parent, property)?;
        if value.is_some() || !inherited(property) {
            return Ok(value);
        }
        self.placed_context(walk, parent, property)
    }

    /// The time usvg takes, for the `feImage` element `node`, to resolve its
    /// link and read the filter list of what it names.
    fn image(&mut self, walk: &mut Walk<'a>, node: Node<'a, 'input>) -> Result<u64, ProviderError> {
        let link = tree::attribute(node, "href").map_or(0, str::len) as u64;
        let mut nanos = link.saturating_mul(HREF_NANOS);
        if let Some(linked) = tree::href(node).and_then(|id| self.link(id)) {
            let list = self.placed_value(walk, linked, FILTER)?.map_or(0, str::len) as u64;
            nanos = nanos.saturating_add(list.saturating_mul(FILTER_LIST_NANOS));
        }
        Ok(nanos)
    }
}
