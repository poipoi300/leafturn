//! The XML as usvg 0.46 builds its tree from it: the elements it keeps, the
//! attributes it copies onto them, and the ids and `href` links it
//! resolves between them.
//!
//! usvg keeps an element it knows, in no namespace or the SVG one, when it
//! keeps the element's parent and reads its children: a `use` gets copies of
//! what it names instead, and a `text` element reads only its spans
//! (`tspan`, `a`, `tref` without its children, and `textPath` directly
//! within the `text`). It copies an attribute in no namespace or the SVG,
//! XLink or XML one, and reads the first of a name. Most links resolve by
//! the last kept element with the id; a `use` or `tref` resolves by the
//! first element of the XML with it, kept or not. What a kept `use` copies
//! is kept by the same rules, wherever it lies, but without its ids, which
//! only its text's spans keep.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use lt_format_api::ProviderError;
use resvg::usvg::roxmltree::{Document, Node, NodeId};

use super::{ATTRIBUTE_NANOS, HREF_NANOS, SEARCH_NANOS, SVG_NS, XLINK_NS, cycle};

const XML_NS: &str = "http://www.w3.org/XML/1998/namespace";

/// The elements usvg 0.46 knows; it drops any other with its content.
const ELEMENTS: [&str; 53] = [
    "a",
    "circle",
    "clipPath",
    "defs",
    "ellipse",
    "feBlend",
    "feColorMatrix",
    "feComponentTransfer",
    "feComposite",
    "feConvolveMatrix",
    "feDiffuseLighting",
    "feDisplacementMap",
    "feDistantLight",
    "feDropShadow",
    "feFlood",
    "feFuncA",
    "feFuncB",
    "feFuncG",
    "feFuncR",
    "feGaussianBlur",
    "feImage",
    "feMerge",
    "feMergeNode",
    "feMorphology",
    "feOffset",
    "fePointLight",
    "feSpecularLighting",
    "feSpotLight",
    "feTile",
    "feTurbulence",
    "filter",
    "g",
    "image",
    "line",
    "linearGradient",
    "marker",
    "mask",
    "path",
    "pattern",
    "polygon",
    "polyline",
    "radialGradient",
    "rect",
    "stop",
    "style",
    "svg",
    "switch",
    "symbol",
    "text",
    "textPath",
    "tref",
    "tspan",
    "use",
];

/// Whether usvg copies an attribute in `namespace` onto its tree.
pub(super) fn copied(namespace: Option<&str>) -> bool {
    matches!(namespace, None | Some(SVG_NS | XLINK_NS | XML_NS))
}

/// An attribute as usvg reads it from its tree: the first in source order
/// named `name` in no namespace or the SVG, XLink or XML one.
pub(super) fn attribute<'a>(node: Node<'a, '_>, name: &str) -> Option<&'a str> {
    node.attributes()
        .find(|attribute| attribute.name() == name && copied(attribute.namespace()))
        .map(|attribute| attribute.value())
}

/// The name usvg parses `node` as, when it is an element usvg knows.
pub(super) fn known<'a>(node: Node<'a, '_>) -> Option<&'a str> {
    let name = node.tag_name().name();
    (node.is_element()
        && matches!(node.tag_name().namespace(), None | Some(SVG_NS))
        && ELEMENTS.contains(&name))
    .then_some(name)
}

/// Whether usvg reads the element `node`, named `name`, as a span when it
/// lies within a `text` element: `tspan`, `a`, `tref`, or a `textPath`
/// directly within the `text`. A span keeps its id even within a copy.
pub(super) fn span(node: Node, name: &str) -> bool {
    matches!(name, "tspan" | "a" | "tref")
        || (name == "textPath"
            && node
                .parent()
                .is_some_and(|parent| parent.tag_name().name() == "text"))
}

/// The `use` elements a span in usvg's tree is copied through: the one
/// that copies `target`, and the copy that one lies in, up to a `use` in
/// place.
pub(super) struct Chain<'a, 'input> {
    pub copier: Node<'a, 'input>,
    pub target: Node<'a, 'input>,
    pub outer: Option<Rc<Chain<'a, 'input>>>,
}

/// Where the content of each node of `document` ends: the number of its
/// last descendant, or its own, by node number in document order.
fn ends(document: &Document) -> Vec<usize> {
    let nodes: Vec<Node> = document.descendants().collect();
    let mut ends = vec![0usize; document.root().id().get_usize() + nodes.len()];
    for node in nodes.iter().rev() {
        let at = node.id().get_usize();
        ends[at] = node
            .last_child()
            .map_or(at, |child| ends[child.id().get_usize()]);
    }
    ends
}

/// The time usvg takes to parse `node` once: to read each of its
/// attributes, and for a `use`, to look its link up by two names and
/// resolve it.
pub(super) fn parse_nanos(node: Node) -> u64 {
    let attributes = node.attributes().len() as u64;
    let mut nanos = attributes.saturating_mul(ATTRIBUTE_NANOS);
    if node.has_tag_name("use") {
        nanos = nanos.saturating_add(link_nanos(node));
    }
    nanos
}

/// The time usvg takes to look up and resolve the link of the `use` element
/// `node`, whether or not it names anything.
fn link_nanos(node: Node) -> u64 {
    let attributes = node.attributes().len() as u64;
    let link = node
        .attribute((XLINK_NS, "href"))
        .or_else(|| node.attribute("href"))
        .map_or(0, |link| link.len() as u64);
    attributes
        .saturating_mul(2 * ATTRIBUTE_NANOS)
        .saturating_add(link.saturating_mul(HREF_NANOS))
}

/// The id a link names, read as usvg reads an IRI.
fn iri(value: &str) -> Option<&str> {
    svgtypes::IRI::from_str(value).ok().map(|iri| iri.0)
}

/// The id an element's `href` names in usvg's tree.
pub(super) fn href<'a>(node: Node<'a, '_>) -> Option<&'a str> {
    iri(attribute(node, "href")?)
}

/// The id a `use` or `tref` names, which usvg reads from the XML,
/// `xlink:href` before `href`.
pub(super) fn xml_href<'a>(node: Node<'a, '_>) -> Option<&'a str> {
    iri(node
        .attribute((XLINK_NS, "href"))
        .or_else(|| node.attribute("href"))?)
}

/// What usvg's tree makes of a document.
pub(super) struct Tree<'a, 'input> {
    /// The elements usvg keeps, in place or as a copy a `use` makes.
    pub kept: HashSet<NodeId>,
    /// The `tref` elements usvg copies text into: those it keeps within a
    /// `text` element.
    pub trefs: HashSet<NodeId>,
    /// usvg's links: each id to the last element with it in usvg's tree,
    /// in place or a span of copied text.
    pub links: HashMap<&'a str, Node<'a, 'input>>,
    /// For each id linked to a span of copied text, the `use` elements
    /// that copy it there.
    pub copied: HashMap<&'a str, Rc<Chain<'a, 'input>>>,
    /// The first element of the XML with each id, which a `use` or `tref`
    /// names, and the nodes usvg's search for it visits.
    pub ids: HashMap<&'a str, (Node<'a, 'input>, u64)>,
    /// Nodes in the XML, which a search for a missing id visits.
    pub nodes: u64,
    /// Where each node's content ends, by node number: the number of its
    /// last descendant in document order.
    pub ends: Vec<usize>,
    /// The `use` elements of the SVG namespace that link to each element,
    /// by node number, as usvg's check for a `use` that leads back finds
    /// them.
    uses_to: HashMap<NodeId, Vec<usize>>,
    /// What usvg's search of the XML within an element for a `use` that
    /// leads back takes, as a running total in document order: see
    /// [`Self::search`].
    searched: Vec<u64>,
}

impl<'a, 'input> Tree<'a, 'input> {
    pub(super) fn of(document: &'a Document<'input>) -> Self {
        let mut ids = HashMap::new();
        let mut nodes = 0u64;
        let mut searched = vec![0];
        let mut total = 0u64;
        for node in document.descendants() {
            nodes += 1;
            if let Some(id) = node.attribute("id") {
                ids.entry(id).or_insert((node, nodes));
            }
            // usvg visits every node, and resolves the link of every `use`.
            let link = if node.has_tag_name("use") {
                link_nanos(node)
            } else {
                0
            };
            total = total.saturating_add(SEARCH_NANOS).saturating_add(link);
            searched.push(total);
        }
        let mut kept = HashSet::new();
        let mut trefs = HashSet::new();
        // Elements a kept `use` copies, which usvg keeps wherever they lie
        // in the XML: within an element it drops, or a `use`'s children.
        let mut copied = HashSet::new();
        // Each node with whether it lies within a `text` element.
        let mut stack = vec![(document.root_element(), false)];
        while let Some((node, textual)) = stack.pop() {
            let Some(name) = known(node) else {
                continue;
            };
            if name == "style" || (textual && !span(node, name)) {
                continue;
            }
            kept.insert(node.id());
            if textual && name == "tref" {
                trefs.insert(node.id());
            } else if name == "use" {
                if let Some(&(target, _)) = xml_href(node).and_then(|id| ids.get(id))
                    && copied.insert(target.id())
                {
                    stack.push((target, false));
                }
            } else {
                let textual = textual || name == "text";
                stack.extend(node.children().map(|child| (child, textual)));
            }
        }
        let ends = ends(document);
        let mut uses_to: HashMap<NodeId, Vec<usize>> = HashMap::new();
        for node in document.descendants() {
            if node.has_tag_name((SVG_NS, "use"))
                && let Some(&(target, _)) = xml_href(node).and_then(|id| ids.get(id))
            {
                uses_to
                    .entry(target.id())
                    .or_default()
                    .push(node.id().get_usize());
            }
        }
        let mut tree = Self {
            kept,
            trefs,
            links: HashMap::new(),
            copied: HashMap::new(),
            ids,
            nodes,
            ends,
            uses_to,
            searched,
        };
        tree.link(document);
        tree
    }

    /// Links each id to the last element with it in usvg's tree. usvg
    /// drops the ids of what a `use` copies, but the spans of copied text
    /// keep theirs, and lie where the `use` that copies them does, just
    /// after it. Walking usvg's tree from its end, the first of an id met
    /// stands. A copy holds the same whatever copies it, as usvg skips a
    /// `use` that leads back to itself, so a target already copied later
    /// adds nothing and is not walked again.
    fn link(&mut self, document: &'a Document<'input>) {
        // Each node with whether it lies within a `text` element, the
        // copy it lies in, and whether its content has been walked.
        let mut stack = vec![(document.root_element(), false, None, false)];
        let mut applied = HashSet::new();
        while let Some((node, textual, chain, walked)) = stack.pop() {
            let Some(name) = known(node) else {
                continue;
            };
            if name == "style" || (textual && !span(node, name)) {
                continue;
            }
            if walked {
                let Some(id) = attribute(node, "id") else {
                    continue;
                };
                match chain {
                    None => {
                        self.links.entry(id).or_insert(node);
                    }
                    Some(chain) if textual && !self.links.contains_key(id) => {
                        self.links.insert(id, node);
                        self.copied.insert(id, chain);
                    }
                    Some(_) => {}
                }
                continue;
            }
            stack.push((node, textual, chain.clone(), true));
            if textual && name == "tref" {
                continue;
            }
            if name == "use" {
                if let Some(target) = self.copies(node)
                    && applied.insert(target.id())
                {
                    let chain = Rc::new(Chain {
                        copier: node,
                        target,
                        outer: chain,
                    });
                    stack.push((target, false, Some(chain), false));
                }
                continue;
            }
            let textual = textual || name == "text";
            stack.extend(
                node.children()
                    .filter(Node::is_element)
                    .map(|child| (child, textual, chain.clone(), false)),
            );
        }
    }

    /// What the `use` element `node` copies in usvg's tree: the first
    /// element of the XML with the id it names, when usvg knows it, unless
    /// that is the `use` itself, or a `use` anywhere within it, whatever
    /// usvg drops, links back to the `use` or to it.
    pub(super) fn copies(&self, node: Node<'a, 'input>) -> Option<Node<'a, 'input>> {
        let &(target, _) = xml_href(node).and_then(|id| self.ids.get(id))?;
        let skipped = target == node
            || known(target).is_none()
            || self.leads(node, target)
            || self.leads(target, target);
        (!skipped).then_some(target)
    }

    /// Whether a `use` of the SVG namespace within `within` links to
    /// `target`.
    fn leads(&self, target: Node, within: Node) -> bool {
        let Some(uses) = self.uses_to.get(&target.id()) else {
            return false;
        };
        let start = within.id().get_usize();
        let first = uses.partition_point(|&at| at <= start);
        uses.get(first).is_some_and(|&at| at <= self.ends[start])
    }

    /// The node usvg's tree holds above `node` within the copy `chain`
    /// makes: its parent in the XML, or at the copy's root, the `use`
    /// that makes it, with the copy that `use` lies in.
    pub(super) fn copy_parent(
        node: Node<'a, 'input>,
        chain: &Rc<Chain<'a, 'input>>,
    ) -> Option<(Node<'a, 'input>, Option<Rc<Chain<'a, 'input>>>)> {
        if node == chain.target {
            Some((chain.copier, chain.outer.clone()))
        } else {
            Some((node.parent_element()?, Some(Rc::clone(chain))))
        }
    }

    /// The time usvg takes, at every `use` that names `target`, to search
    /// all of the XML within it, whatever it drops, and resolve the link
    /// of every `use` in there, for one that leads back to the `use`.
    pub(super) fn search(&self, target: Node) -> u64 {
        // Nodes are numbered in document order, so those within `target`
        // follow it up to its last descendant.
        let at = target.id().get_usize();
        self.searched[self.ends[at] + 1] - self.searched[at + 1]
    }

    /// Refuses a gradient, pattern or filter whose `href` templates loop.
    ///
    /// usvg follows a template chain while it stays within the element's
    /// kind, and stops only at a link back to the element it started from
    /// or to the element itself, so a chain that runs into a loop
    /// elsewhere never ends. Every loop is refused; usvg could not use one
    /// anyway. Only an element with an id can be named, or lie on a loop.
    ///
    /// # Errors
    ///
    /// [`ProviderError::Corrupt`] for a chain that loops.
    pub(super) fn templates_end(&self) -> Result<(), ProviderError> {
        let kind = |node: Node| match node.tag_name().name() {
            "linearGradient" | "radialGradient" => Some(0),
            "pattern" => Some(1),
            "filter" => Some(2),
            _ => None,
        };
        // Elements whose chain is known to end.
        let mut ending = HashSet::new();
        for &start in self.links.values() {
            let Some(own) = kind(start) else {
                continue;
            };
            let mut walked = HashSet::from([start.id()]);
            let mut node = start;
            while let Some(&next) = href(node).and_then(|id| self.links.get(id)) {
                if next == node || kind(next) != Some(own) || ending.contains(&next.id()) {
                    break;
                }
                if !walked.insert(next.id()) {
                    return Err(cycle());
                }
                node = next;
            }
            ending.extend(walked);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
