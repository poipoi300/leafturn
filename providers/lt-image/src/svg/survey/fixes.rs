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
//! `use`, and a clip path's, mask's or filter's parent's, and with it
//! whether that was `!important`, which a later declaration of the
//! element's own leaves in place.
//!
//! usvg then reads, for every `feImage` of its tree, the filter list of
//! the element it links to whole, in one pass, and gathers that element
//! once for every name in the list that is the `feImage`'s parent's id,
//! into one list of them all.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use lt_format_api::{Limit, ProviderError};
use resvg::usvg::roxmltree::{Node, NodeId};
use svgtypes::{FilterValue, FilterValueListParser};

use super::{
    Ancestry, CLIP_PATH, FILL, FILTER, HREF_NANOS, MASK, MAX_DEPTH, MAX_NANOS, Outcome, STROKE,
    Survey, too_big, tree, urls,
};
use tree::{Chain, Tree};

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
    /// The time to read the filter lists the `feImage` elements link to,
    /// and the elements usvg gathers from them.
    images: u64,
    gathered: u64,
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
        self.gathered = self.gathered.saturating_add(other.gathered);
    }
}

/// A value usvg's tree holds of a property, with whether it is
/// `!important`; none for none, or for the default an `inherit` with no
/// value to copy puts in, which links nowhere.
type Resolved<'a> = Option<(&'a str, bool)>;

/// Text compared by where it lies.
type At = (usize, usize);

fn at(text: &str) -> At {
    (text.as_ptr() as usize, text.len())
}

/// Where an element lies: within text, its links followed, within a copy,
/// what `inherit` resolves to there, and its parent's id in usvg's tree,
/// which a copy has none of.
type Key = (NodeId, bool, bool, bool, Option<(At, bool)>, At);

/// One walk's state: what each element with an id holds, by where it lies,
/// the targets of `use` elements being copied, what each element holds in
/// place by property, with what it hands its children, the same for the
/// elements above a span of copied text, by copy and property, and the
/// times an element's filter list names an id.
struct Walk<'a> {
    property: usize,
    kind: &'static str,
    known: HashMap<Key, Within>,
    open: HashSet<NodeId>,
    placed: HashMap<(NodeId, usize), (Resolved<'a>, Resolved<'a>)>,
    copied: HashMap<(NodeId, usize, usize), (Resolved<'a>, Resolved<'a>)>,
    named: HashMap<(NodeId, At), u64>,
}

/// Bytes of a node id in usvg's tree.
const NODE_ID_BYTES: u64 = 4;

/// Whether a property is inherited, so that `inherit` takes the nearest
/// ancestor's value rather than the parent's.
const fn inherited(property: usize) -> bool {
    matches!(property, FILL | STROKE)
}

/// Where in usvg's tree a walk meets an element: within a `text` element,
/// where `inherit` resolves to `inherit`; with its links followed, or only
/// read; within what a `use` copies, which holds no ids; and with the id
/// of its parent there.
#[derive(Clone, Copy)]
struct Place<'a> {
    textual: bool,
    follow: bool,
    copy: bool,
    parent: &'a str,
}

/// How a parent of `inherit`'s value hands it on.
const fn ancestry(inherit: Resolved) -> Ancestry {
    match inherit {
        None => Ancestry::None,
        Some((_, false)) => Ancestry::Plain,
        Some((_, true)) => Ancestry::Important,
    }
}

impl<'a, 'input> Survey<'a, 'input> {
    /// Counts the time usvg takes to break recursive patterns, clip paths,
    /// masks and filters in the tree it builds from `root`.
    ///
    /// # Errors
    ///
    /// [`Limit::Deadline`](lt_format_api::Limit::Deadline) once the passes
    /// would take too long, and [`Limit::Memory`](lt_format_api::Limit::Memory)
    /// for copies nested past [`MAX_DEPTH`], or for a list of what the
    /// `feImage` elements link to that holds more than `room`.
    pub(super) fn fixes(&mut self, root: Node<'a, 'input>, room: u64) -> Result<(), ProviderError> {
        for (property, kind) in WALKS {
            let mut walk = Walk {
                property,
                kind,
                known: HashMap::new(),
                open: HashSet::new(),
                placed: HashMap::new(),
                copied: HashMap::new(),
                named: HashMap::new(),
            };
            let place = Place {
                textual: false,
                follow: true,
                copy: false,
                parent: "",
            };
            let tree = self.within(&mut walk, root, place, None, 0)?;
            // usvg's list of node ids grows by doubling, holding the old
            // block beside the new as it grows the last time.
            let capacity = tree
                .gathered
                .checked_next_power_of_two()
                .unwrap_or(u64::MAX);
            if capacity.saturating_mul(NODE_ID_BYTES).saturating_mul(3) / 2 > room {
                return Err(too_big());
            }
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

    /// What `walk` meets within `node` as usvg's tree holds it at `place`,
    /// where `inherit` resolves to `inherit`. Links are followed only when
    /// `place` says: what a link names is walked for links back, not
    /// beyond.
    fn within(
        &mut self,
        walk: &mut Walk<'a>,
        node: Node<'a, 'input>,
        place: Place<'a>,
        inherit: Resolved<'a>,
        depth: usize,
    ) -> Result<Within, ProviderError> {
        if depth > 2 * MAX_DEPTH {
            return Err(too_big());
        }
        let Some(name) = tree::known(node) else {
            return Ok(Within::default());
        };
        let Place {
            textual,
            follow,
            copy,
            parent,
        } = place;
        if name == "style" || (textual && !tree::span(node, name)) {
            return Ok(Within::default());
        }
        let key = (
            node.id(),
            textual,
            follow,
            copy,
            inherit.map(|(text, important)| (at(text), important)),
            at(parent),
        );
        if let Some(&known) = walk.known.get(&key) {
            return Ok(known);
        }
        let (mut within, value) = self.met(walk, node, place, inherit, depth)?;
        // The id usvg's tree holds for it, which a copy drops.
        let id = if copy {
            ""
        } else {
            tree::attribute(node, "id").unwrap_or_default()
        };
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
                let place = Place {
                    textual: false,
                    follow,
                    copy: true,
                    parent: id,
                };
                let copied = self.within(walk, target, place, inherit, depth + 1);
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
                    let place = Place {
                        textual,
                        follow,
                        copy,
                        parent: id,
                    };
                    within.add(self.within(walk, child, place, inherit, depth + 1)?);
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
        if tree::attribute(node, "id").is_some() {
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
        place: Place<'a>,
        inherit: Resolved<'a>,
        depth: usize,
    ) -> Result<(Within, Resolved<'a>), ProviderError> {
        let mut own = Within {
            nodes: 1,
            walk: FIX_NANOS,
            ..Within::default()
        };
        let follow = place.follow;
        if follow && walk.property == FILL && node.has_tag_name("feImage") {
            (own.images, own.gathered) = self.image(walk, node, place.parent)?;
        }
        let resolved = self.value(node, walk.property, inherit)?;
        let Some((value, _)) = resolved else {
            return Ok((own, None));
        };
        own.walk = own
            .walk
            .saturating_add((value.len() as u64).saturating_mul(HREF_NANOS));
        let Some((id, linked)) = urls(value).next().and_then(|id| Some((id, self.link(id)?)))
        else {
            return Ok((own, resolved));
        };
        if linked.has_tag_name(walk.kind) {
            own.back = 1;
        }
        if follow {
            let (around, place) = match self.tree.copied.get(id).cloned() {
                // A span of copied text inherits through the `use` that
                // copies it. Its parent there, a span too, keeps its id,
                // unless it is the `text` element.
                Some(chain) => {
                    let around = match Tree::copy_parent(linked, &chain) {
                        Some((parent, Some(copy))) => {
                            self.in_copy(walk, parent, &copy, walk.property)?.1
                        }
                        Some((parent, None)) => self.placed(walk, parent, walk.property)?.1,
                        None => None,
                    };
                    let parent = linked
                        .parent_element()
                        .filter(|parent| !parent.has_tag_name("text"))
                        .and_then(|parent| tree::attribute(parent, "id"))
                        .unwrap_or_default();
                    let place = Place {
                        textual: true,
                        follow: false,
                        copy: true,
                        parent,
                    };
                    (around, place)
                }
                None => {
                    let around = self.placed_context(walk, linked, walk.property)?;
                    let place = Place {
                        textual: false,
                        follow: false,
                        copy: false,
                        parent: linked
                            .parent_element()
                            .and_then(|parent| tree::attribute(parent, "id"))
                            .unwrap_or_default(),
                    };
                    (around, place)
                }
            };
            let named = self.within(walk, linked, place, around, depth + 1)?;
            own.linked_walk = named.walk;
            own.linked_back = named.back;
        }
        Ok((own, resolved))
    }

    /// The value usvg gives `property` on `node`, where `inherit` resolves
    /// to `inherit`.
    fn value(
        &mut self,
        node: Node<'a, 'input>,
        property: usize,
        inherit: Resolved<'a>,
    ) -> Result<Resolved<'a>, ProviderError> {
        let cascade = self.cascade(node)?;
        Ok(
            match self.outcome(node.id(), &cascade, property, ancestry(inherit)) {
                Outcome::Fixed(value) => Some((value.text, value.important)),
                Outcome::Ancestor => inherit,
                Outcome::Absent | Outcome::Fallback => None,
            },
        )
    }

    /// The value `property` holds on `node` in place, and what `inherit`
    /// resolves to in its children: its own value, or for an inherited
    /// property, its nearest ancestor's when it holds none.
    ///
    /// The ancestors are resolved once each, from the nearest already
    /// known down, without a frame for each.
    fn placed(
        &mut self,
        walk: &mut Walk<'a>,
        node: Node<'a, 'input>,
        property: usize,
    ) -> Result<(Resolved<'a>, Resolved<'a>), ProviderError> {
        let mut path = Vec::new();
        let mut around = None;
        let mut next = Some(node);
        while let Some(element) = next {
            if let Some(&(_, handed)) = walk.placed.get(&(element.id(), property)) {
                around = handed;
                break;
            }
            path.push(element);
            next = element.parent_element();
        }
        for element in path.into_iter().rev() {
            let value = self.value(element, property, around)?;
            let handed = if inherited(property) {
                value.or(around)
            } else {
                value
            };
            walk.placed
                .insert((element.id(), property), (value, handed));
            around = handed;
        }
        Ok(walk.placed[&(node.id(), property)])
    }

    /// The value `property` holds on `node` in place.
    fn placed_value(
        &mut self,
        walk: &mut Walk<'a>,
        node: Node<'a, 'input>,
        property: usize,
    ) -> Result<Resolved<'a>, ProviderError> {
        Ok(self.placed(walk, node, property)?.0)
    }

    /// What `inherit` resolves to on `node` in place: its parent's value,
    /// or for an inherited property, its nearest ancestor's.
    fn placed_context(
        &mut self,
        walk: &mut Walk<'a>,
        node: Node<'a, 'input>,
        property: usize,
    ) -> Result<Resolved<'a>, ProviderError> {
        match node.parent_element() {
            Some(parent) => Ok(self.placed(walk, parent, property)?.1),
            None => Ok(None),
        }
    }

    /// The value `property` holds on `node` within the copy `chain` makes,
    /// and what `inherit` resolves to in its children: as [`Self::placed`],
    /// through the `use` elements that make the copy.
    fn in_copy(
        &mut self,
        walk: &mut Walk<'a>,
        node: Node<'a, 'input>,
        chain: &Rc<Chain<'a, 'input>>,
        property: usize,
    ) -> Result<(Resolved<'a>, Resolved<'a>), ProviderError> {
        let mut path = Vec::new();
        let mut around = None;
        let mut next = Some((node, Some(Rc::clone(chain))));
        while let Some((element, copy)) = next {
            let Some(copy) = copy else {
                // The `use` in place that makes the outermost copy.
                around = self.placed(walk, element, property)?.1;
                break;
            };
            let key = (element.id(), Rc::as_ptr(&copy) as usize, property);
            if let Some(&(_, handed)) = walk.copied.get(&key) {
                around = handed;
                break;
            }
            if path.len() > MAX_DEPTH {
                return Err(too_big());
            }
            next = Tree::copy_parent(element, &copy);
            path.push((element, key));
        }
        for (element, key) in path.into_iter().rev() {
            let value = self.value(element, property, around)?;
            let handed = if inherited(property) {
                value.or(around)
            } else {
                value
            };
            walk.copied.insert(key, (value, handed));
            around = handed;
        }
        Ok(walk.copied[&(node.id(), Rc::as_ptr(chain) as usize, property)])
    }

    /// For the `feImage` element `node`, whose parent in usvg's tree has
    /// the id `parent`: the time usvg takes to resolve its link and read the
    /// filter list of what it names, and the times it gathers that
    /// element, once for each name in the list that is `parent`.
    fn image(
        &mut self,
        walk: &mut Walk<'a>,
        node: Node<'a, 'input>,
        parent: &'a str,
    ) -> Result<(u64, u64), ProviderError> {
        let link = tree::attribute(node, "href").map_or(0, str::len) as u64;
        let mut nanos = link.saturating_mul(HREF_NANOS);
        let mut gathered = 0;
        if let Some(id) = tree::href(node)
            && let Some(linked) = self.link(id)
            && let Some((list, _)) = match self.tree.copied.get(id).cloned() {
                Some(chain) => self.in_copy(walk, linked, &chain, FILTER)?.0,
                None => self.placed_value(walk, linked, FILTER)?,
            }
        {
            nanos = nanos.saturating_add((list.len() as u64).saturating_mul(FILTER_LIST_NANOS));
            gathered = *walk
                .named
                .entry((linked.id(), at(parent)))
                .or_insert_with(|| {
                    FilterValueListParser::from(list)
                        .flatten()
                        .filter(|value| matches!(value, FilterValue::Url(url) if *url == parent))
                        .count() as u64
                });
        }
        Ok((nanos, gathered))
    }
}
