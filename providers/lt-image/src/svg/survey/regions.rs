//! The regions usvg 0.46 gives filters in units of the bounding box of
//! what they filter, read before usvg converts them.
//!
//! usvg multiplies a filter's region, and an `feFlood`'s or `feImage`'s
//! subregion, by the box of what its element draws, and every other
//! primitive's subregion by the region, building each with an unwrapping
//! `NonZeroRect::from_xywh`. That panics when a product or a sum is past
//! any `f32`, or is not positive, or when a width added to a position far
//! larger leaves it where it was.
//!
//! The survey knows the box exactly for a shape, whose path it builds as
//! usvg does, and computes the region as usvg does. For a group, a copy or
//! an image it bounds how far from the origin the box may lie, not how
//! small it may be: a region covering the box, starting at or before it
//! and ending at or after it, is at least as wide as the box, which no
//! position within the box absorbs, so only a region that could reach past
//! any `f32` is refused besides one that does not cover the box. Where the
//! survey does not bound the box, for text and nested viewports, it admits
//! a covering region at most four boxes across, which only content past a
//! ninth of `f32`'s range would overflow.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::str::FromStr;

use lt_format_api::ProviderError;
use resvg::tiny_skia::NonZeroRect;
use resvg::usvg::roxmltree::{Node, NodeId};
use svgtypes::{FilterValue, FilterValueListParser, Length, LengthUnit, Transform as Matrix};

use super::{
    Bound, Inherited, MARKER_END, MARKER_MID, MARKER_START, MAX_DEPTH, PRIMITIVES, Spelled, Survey,
    TRANSFORM, length, origin, shapes, too_big, tree,
};

/// How far from the origin each element's box may lie, by element and the
/// bits of the font size and viewport it resolves lengths against.
pub(super) type Reaches = HashMap<(NodeId, u32, u32), Option<f32>>;

/// The shapes usvg draws as one path, whose box is the path's.
const SHAPES: [&str; 7] = [
    "rect", "circle", "ellipse", "line", "polyline", "polygon", "path",
];
/// The shapes usvg places markers on, which join their box.
const MARKED: [&str; 4] = ["path", "line", "polyline", "polygon"];
/// The elements whose children make up their box.
const GROUPS: [&str; 3] = ["g", "a", "switch"];
/// The elements that draw where they lie.
const DRAWN: [&str; 13] = [
    "rect", "circle", "ellipse", "line", "polyline", "polygon", "path", "g", "a", "switch", "use",
    "image", "text",
];
/// The most boxes across a covering region may be around a box the survey
/// does not bound.
const MAX_UNBOUNDED_REGION: f64 = 4.0;
/// usvg's resolution, for lengths in physical units.
const DPI: f32 = 96.0;

/// The box of what an element draws, as the survey knows it.
#[derive(Clone, Copy, Debug)]
enum Boxed {
    /// None: usvg builds no filter that needs it.
    Empty,
    /// The box itself.
    Exact(NonZeroRect),
    /// A box no point of which lies farther from the origin.
    Within(f32),
    /// A box the survey does not bound.
    Unbounded,
}

impl Boxed {
    fn within(reach: Option<f32>) -> Self {
        match reach {
            Some(reach) if reach.is_finite() => Self::Within(reach),
            _ => Self::Unbounded,
        }
    }
}

/// What a filter list asks of the box of what its element draws: the
/// filters it names, each once, and whether it holds a blur or shadow
/// function, whose region is two boxes across, or another, whose region is
/// 1.2.
pub(super) struct Needs<'a, 'input> {
    filters: Vec<Node<'a, 'input>>,
    blur: bool,
    other: bool,
}

/// A primitive's subregion in units of the bounding box: of what its
/// element draws for an `feFlood` or `feImage`, else of the region; and
/// whether it gives any side.
struct Sub {
    boxed: bool,
    rect: NonZeroRect,
    given: bool,
}

/// A filter's regions as usvg reads them, whatever element it filters.
pub(super) struct Spec {
    /// Whether its region is in units of the bounding box.
    bounded: bool,
    /// Its region, none where it is not known.
    region: Option<NonZeroRect>,
    /// Whether usvg cannot build its region, and drops it.
    dropped: bool,
    /// Its primitives' subregions in units of the bounding box, up to the
    /// first usvg cannot build.
    subs: Vec<Sub>,
}

impl Spec {
    /// Refuses the filter around `object` where usvg would panic building
    /// its region or a subregion.
    fn check(&self, object: Boxed) -> Result<(), ProviderError> {
        if self.dropped {
            return Ok(());
        }
        let region = match self.region {
            Some(region) if self.bounded => fit(region, object)?,
            region => region,
        };
        for sub in &self.subs {
            if sub.boxed {
                fit(sub.rect, object)?;
                continue;
            }
            match region {
                Some(region) => {
                    within(region, sub.rect)?;
                }
                // Around a region it does not know, the survey admits only
                // the whole of it.
                None if !sub.given => {}
                None => return Err(too_big()),
            }
        }
        Ok(())
    }
}

/// The filter lists read, by spelling.
pub(super) type Lists<'a, 'input> = HashMap<Spelled<'a>, Rc<Needs<'a, 'input>>>;
/// The filters read, by element.
pub(super) type Specs = HashMap<NodeId, Rc<Spec>>;

impl<'a, 'input> Survey<'a, 'input> {
    /// Refuses the filter list `list` of `node`, which hands its children
    /// `handed`, when usvg would build a region of one of its filters, or
    /// a subregion of a primitive, past what `NonZeroRect` holds.
    ///
    /// # Errors
    ///
    /// [`Limit::Memory`](lt_format_api::Limit::Memory) for such a filter.
    pub(super) fn regions(
        &mut self,
        node: Node<'a, 'input>,
        list: Spelled<'a>,
        handed: &Inherited<'a>,
    ) -> Result<(), ProviderError> {
        // usvg builds no filter within a clip path.
        if handed.clipped {
            return Ok(());
        }
        let needs = self.needs(list)?;
        if needs.filters.is_empty() && !needs.blur && !needs.other {
            return Ok(());
        }
        let object = self.object_box(node, handed, 0)?;
        if matches!(object, Boxed::Empty) {
            return Ok(());
        }
        if needs.blur {
            fit(rect(-0.5, -0.5, 2.0, 2.0), object)?;
        }
        if needs.other {
            fit(rect(-0.1, -0.1, 1.2, 1.2), object)?;
        }
        for &filter in &needs.filters {
            let spec = self.spec(filter)?;
            spec.check(object)?;
        }
        Ok(())
    }

    /// What `list` asks of the box, read once per list.
    fn needs(&mut self, list: Spelled<'a>) -> Result<Rc<Needs<'a, 'input>>, ProviderError> {
        if let Some(needs) = self.region_lists.get(&list) {
            return Ok(Rc::clone(needs));
        }
        let mut needs = Needs {
            filters: Vec::new(),
            blur: false,
            other: false,
        };
        let mut named = HashSet::new();
        for value in FilterValueListParser::from(list.0) {
            // usvg stops at an error, having built those before.
            let Ok(value) = value else {
                break;
            };
            match value {
                FilterValue::Url(id) => {
                    if let Some(filter) = self.link(id).filter(|link| link.has_tag_name("filter"))
                        && named.insert(filter.id())
                    {
                        needs.filters.push(filter);
                    }
                }
                FilterValue::Blur(_) | FilterValue::DropShadow { .. } => needs.blur = true,
                _ => needs.other = true,
            }
        }
        self.remember(
            (size_of::<(Spelled, Rc<Needs>, Needs)>() + size_of_val(&*needs.filters)) as u64,
        )?;
        let needs = Rc::new(needs);
        self.region_lists.insert(list, Rc::clone(&needs));
        Ok(needs)
    }

    /// `filter`'s regions as usvg reads them, read once per filter.
    fn spec(&mut self, filter: Node<'a, 'input>) -> Result<Rc<Spec>, ProviderError> {
        if let Some(spec) = self.filter_specs.get(&filter.id()) {
            return Ok(Rc::clone(spec));
        }
        let bounded = self.units(filter, "filterUnits", true);
        let font = f32::from_bits(self.context(filter)?.font);
        // A side usvg cannot read takes the default, -10% from the box and
        // 120% of it, in user space of the viewport.
        let side = |survey: &mut Self, name: &str, default: f32| match survey
            .inherited_attribute(filter, name)
            .and_then(|text| Length::from_str(text).ok())
        {
            Some(length) => fraction(length, bounded, font),
            None => bounded.then_some(default),
        };
        let lengths = [
            side(self, "x", -0.1),
            side(self, "y", -0.1),
            side(self, "width", 1.2),
            side(self, "height", 1.2),
        ];
        // A region usvg cannot build drops the filter. One in user space
        // against the viewport, which the survey bounds rather than knows,
        // is not known.
        let (region, dropped) = match lengths {
            [Some(x), Some(y), Some(width), Some(height)] => {
                let region = [x, y, width, height].into_rect();
                (region, region.is_none())
            }
            _ => (None, false),
        };
        let mut subs = Vec::new();
        if !dropped
            && self.units(filter, "primitiveUnits", false)
            && let Some(holder) = self.primitives_of(filter)
        {
            for primitive in holder.children() {
                let Some(name) = tree::known(primitive).filter(|name| PRIMITIVES.contains(name))
                else {
                    continue;
                };
                let font = f32::from_bits(self.context(primitive)?.font);
                let given = ["x", "y", "width", "height"].map(|name| {
                    tree::attribute(primitive, name)
                        .and_then(|text| Length::from_str(text).ok())
                        .and_then(|length| fraction(length, true, font))
                });
                let defaults = [0.0, 0.0, 1.0, 1.0];
                let Some(sub) = [0, 1, 2, 3]
                    .map(|at| given[at].unwrap_or(defaults[at]))
                    .into_rect()
                else {
                    // usvg stops reading primitives at one without a region.
                    break;
                };
                subs.push(Sub {
                    boxed: matches!(name, "feFlood" | "feImage"),
                    rect: sub,
                    given: given.iter().any(Option::is_some),
                });
            }
        }
        self.remember((size_of::<(NodeId, Rc<Spec>, Spec)>() + size_of_val(&*subs)) as u64)?;
        let spec = Rc::new(Spec {
            bounded,
            region,
            dropped,
            subs,
        });
        self.filter_specs.insert(filter.id(), Rc::clone(&spec));
        Ok(spec)
    }

    /// Whether `filter` takes `name` in units of the bounding box, through
    /// the filters it names, or `default` when none says.
    fn units(&mut self, filter: Node<'a, 'input>, name: &str, default: bool) -> bool {
        match self.inherited_attribute(filter, name) {
            Some("objectBoundingBox") => true,
            Some("userSpaceOnUse") => false,
            _ => default,
        }
    }

    /// The attribute `name` of `filter`, or of the first filter it names
    /// in turn that has it.
    fn inherited_attribute(&mut self, filter: Node<'a, 'input>, name: &str) -> Option<&'a str> {
        let mut link = filter;
        for _ in 0..MAX_DEPTH {
            if let Some(value) = tree::attribute(link, name) {
                return Some(value);
            }
            link = tree::href(link)
                .and_then(|id| self.link(id))
                .filter(|next| next.has_tag_name("filter"))?;
        }
        None
    }

    /// The first filter from `filter` along the filters it names that has
    /// children, whose primitives usvg converts.
    fn primitives_of(&mut self, filter: Node<'a, 'input>) -> Option<Node<'a, 'input>> {
        let mut link = filter;
        for _ in 0..MAX_DEPTH {
            if link.has_children() {
                return Some(link);
            }
            link = tree::href(link)
                .and_then(|id| self.link(id))
                .filter(|next| next.has_tag_name("filter"))?;
        }
        None
    }

    /// The box of what `node`, which hands its children `handed`, draws.
    fn object_box(
        &mut self,
        node: Node<'a, 'input>,
        handed: &Inherited<'a>,
        depth: usize,
    ) -> Result<Boxed, ProviderError> {
        let name = node.tag_name().name();
        if name == "image" {
            return Ok(Boxed::within(image_reach(
                node,
                handed,
                self.percent_of(handed),
            )));
        }
        if !SHAPES.contains(&name) {
            // A copy's position may lie in its box.
            let font = f32::from_bits(handed.font);
            let percent = self.percent_of(handed);
            let position = if name == "use" {
                ["x", "y"]
                    .map(|side| {
                        tree::attribute(node, side)
                            .and_then(|value| length(value, font, percent))
                            .map_or(0.0, f32::abs)
                    })
                    .iter()
                    .sum()
            } else {
                0.0
            };
            return Ok(Boxed::within(
                self.reach(node, handed, depth)?
                    .map(|reach| reach + position),
            ));
        }
        let marked = [MARKER_START, MARKER_MID, MARKER_END]
            .iter()
            .any(|&slot| handed.refs[slot].is_some());
        if marked && MARKED.contains(&name) {
            return Ok(Boxed::Unbounded);
        }
        let shape = self.shape(node, handed);
        if !shape.exact {
            return Ok(Boxed::within(Some(shape.magnitude)));
        }
        let percent = self.percent_of(handed);
        Ok(
            match shapes::path(node, f32::from_bits(handed.font), percent)
                .and_then(|path| path.compute_tight_bounds())
                .and_then(|bounds| bounds.to_non_zero_rect())
            {
                Some(bounds) => Boxed::Exact(bounds),
                None => Boxed::Empty,
            },
        )
    }

    /// How far from the origin the box of what `node`, which hands its
    /// children `handed`, draws may lie, in its own units; none when the
    /// survey does not bound it. Counted once per element, font size and
    /// viewport.
    fn reach(
        &mut self,
        node: Node<'a, 'input>,
        handed: &Inherited<'a>,
        depth: usize,
    ) -> Result<Option<f32>, ProviderError> {
        if depth > MAX_DEPTH {
            return Ok(None);
        }
        let key = (node.id(), handed.font, self.percent_of(handed).to_bits());
        if let Some(&reach) = self.reaches.get(&key) {
            return Ok(reach);
        }
        let name = node.tag_name().name();
        let reach = if GROUPS.contains(&name) {
            let mut farthest = Some(0.0f32);
            for child in node.children() {
                if farthest.is_none() {
                    break;
                }
                if self.tree.kept.contains(&child.id()) {
                    let child_reach = self.child_reach(child, handed, depth + 1)?;
                    farthest = farthest.zip(child_reach).map(|(far, near)| far.max(near));
                }
            }
            farthest
        } else if name == "use" {
            match tree::xml_href(node)
                .and_then(|id| self.tree.ids.get(id).map(|&(target, _)| target))
            {
                Some(target) => self.child_reach(target, handed, depth + 1)?,
                None => Some(0.0),
            }
        } else {
            None
        };
        self.remember(size_of::<((NodeId, u32, u32), Option<f32>)>() as u64)?;
        self.reaches.insert(key, reach);
        Ok(reach)
    }

    /// How far from the origin the box of what `child`, within an element
    /// that hands it `parent`, draws may lie, in its parent's units.
    fn child_reach(
        &mut self,
        child: Node<'a, 'input>,
        parent: &Inherited<'a>,
        depth: usize,
    ) -> Result<Option<f32>, ProviderError> {
        let Some(name) = tree::known(child).filter(|name| DRAWN.contains(name)) else {
            return Ok(Some(0.0));
        };
        let handed = self.hands(*parent, child)?;
        let font = f32::from_bits(handed.font);
        let percent = self.percent_of(&handed);
        let side = |name: &str| {
            tree::attribute(child, name).and_then(|value| length(value, font, percent))
        };
        let own = if SHAPES.contains(&name) {
            match self.object_box(child, &handed, depth)? {
                Boxed::Empty => Some(0.0),
                Boxed::Exact(bounds) => Some(
                    bounds
                        .left()
                        .abs()
                        .max(bounds.right().abs())
                        .max(bounds.top().abs())
                        .max(bounds.bottom().abs()),
                ),
                Boxed::Within(reach) => Some(reach),
                Boxed::Unbounded => None,
            }
        } else if name == "image" {
            image_reach(child, &handed, percent)
        } else {
            self.reach(child, &handed, depth)?
        };
        let Some(own) = own else {
            return Ok(None);
        };
        // Its own transform, with an origin moved there and back, as
        // [`placed`](super::placed) bounds it, and a copy's position.
        let declared = self.cascade(child)?.declared[TRANSFORM].map(|value| value.text);
        let attribute = tree::attribute(child, "transform");
        let origin = tree::attribute(child, "transform-origin")
            .map_or(0.0, |value| origin(value, font, percent).abs());
        let mut bound = Bound {
            skewed: false,
            scale: 1.0,
            shift: 0.0,
        };
        for text in [attribute, declared.filter(|text| Some(*text) != attribute)]
            .into_iter()
            .flatten()
        {
            if let Ok(matrix) = Matrix::from_str(text) {
                bound = bound.moved(origin).then(matrix).moved(origin);
            }
        }
        if name == "use" {
            bound = bound.moved(side("x").unwrap_or(0.0).abs() + side("y").unwrap_or(0.0).abs());
        }
        let reach = bound.shift + bound.scale * own;
        Ok(reach.is_finite().then_some(reach))
    }
}

/// How far from the origin an image's box may lie: its viewport, when it
/// gives its size, else its raster's, which the survey does not bound.
fn image_reach(image: Node, handed: &Inherited, percent: f32) -> Option<f32> {
    let font = f32::from_bits(handed.font);
    let side =
        |name: &str| tree::attribute(image, name).and_then(|value| length(value, font, percent));
    let (width, height) = (side("width")?, side("height")?);
    Some(
        side("x").unwrap_or(0.0).abs()
            + side("y").unwrap_or(0.0).abs()
            + width.abs()
            + height.abs(),
    )
}

/// A rect of four values in the order `x`, `y`, `width` and `height`.
trait IntoRect {
    fn into_rect(self) -> Option<NonZeroRect>;
}

impl IntoRect for [f32; 4] {
    fn into_rect(self) -> Option<NonZeroRect> {
        NonZeroRect::from_xywh(self[0], self[1], self[2], self[3])
    }
}

fn rect(x: f32, y: f32, width: f32, height: f32) -> NonZeroRect {
    NonZeroRect::from_xywh(x, y, width, height).expect("a fixed region")
}

/// A length of a region in units of the bounding box as usvg resolves it,
/// a percentage a fraction; in user units, none for a percentage, which
/// usvg resolves against a viewport the survey bounds rather than knows.
fn fraction(length: Length, bounded: bool, font: f32) -> Option<f32> {
    #[expect(clippy::cast_possible_truncation, reason = "usvg narrows so")]
    let number = length.number as f32;
    Some(match length.unit {
        LengthUnit::None | LengthUnit::Px => number,
        LengthUnit::Percent if bounded => number / 100.0,
        LengthUnit::Percent => return None,
        LengthUnit::Em => number * font,
        LengthUnit::Ex => number * font / 2.0,
        LengthUnit::In => number * DPI,
        LengthUnit::Cm => number * DPI / 2.54,
        LengthUnit::Mm => number * DPI / 25.4,
        LengthUnit::Pt => number * DPI / 72.0,
        LengthUnit::Pc => number * DPI / 6.0,
    })
}

/// `rect`, in fractions of `object`, as usvg's `bbox_transform` builds it:
/// the region itself when the box is exact.
///
/// # Errors
///
/// [`Limit::Memory`](lt_format_api::Limit::Memory) for a region usvg
/// would panic building, or the survey cannot rule that out for.
fn fit(rect: NonZeroRect, object: Boxed) -> Result<Option<NonZeroRect>, ProviderError> {
    let covering = f64::from(rect.left()) <= 0.0
        && f64::from(rect.left()) + f64::from(rect.width()) >= 1.0
        && f64::from(rect.top()) <= 0.0
        && f64::from(rect.top()) + f64::from(rect.height()) >= 1.0;
    // Boxes across, either way from the box's corner.
    let across = (f64::from(rect.left().abs()) + f64::from(rect.width()))
        .max(f64::from(rect.top().abs()) + f64::from(rect.height()));
    match object {
        Boxed::Empty => Ok(None),
        Boxed::Exact(bounds) => within(rect, bounds).map(Some),
        Boxed::Within(reach)
            if covering
                && across * 2.0 * f64::from(reach) + f64::from(reach)
                    <= f64::from(f32::MAX) / 2.0 =>
        {
            Ok(None)
        }
        Boxed::Unbounded if covering && across <= MAX_UNBOUNDED_REGION => Ok(None),
        Boxed::Within(_) | Boxed::Unbounded => Err(too_big()),
    }
}

/// usvg's `rect.bbox_transform(bounds)`, which unwraps the rect it builds.
///
/// # Errors
///
/// [`Limit::Memory`](lt_format_api::Limit::Memory) where it would panic.
fn within(rect: NonZeroRect, bounds: NonZeroRect) -> Result<NonZeroRect, ProviderError> {
    let x = rect.x() * bounds.width() + bounds.x();
    let y = rect.y() * bounds.height() + bounds.y();
    let width = rect.width() * bounds.width();
    let height = rect.height() * bounds.height();
    NonZeroRect::from_xywh(x, y, width, height).ok_or_else(too_big)
}

#[cfg(test)]
mod tests;
