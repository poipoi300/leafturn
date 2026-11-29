//! The rects usvg 0.46 builds in units of the bounding box of what an
//! element draws, read before usvg converts them: a filter's region and
//! its primitives' subregions, a mask's region and a pattern's tile.
//!
//! usvg multiplies such a rect by the box of what its element draws,
//! building each with an unwrapping `NonZeroRect::from_xywh`. That panics
//! when a product or a sum is past any `f32`, or is not positive, or when
//! a width added to a position far larger leaves it where it was.
//!
//! The survey knows the box exactly for a shape without markers, whose path
//! it builds as usvg does, and computes the rect as usvg does. Elsewhere it
//! bounds how far from the origin the box may lie, not how small it may
//! be: through groups, copies, nested viewports, markers, images and text,
//! each child's own transform applied. A rect covering the box, starting at
//! or before it and ending at or after it, is at least as wide as the box,
//! which no position within the box absorbs, so a filter's or mask's region
//! is refused only when it could reach past any `f32` or does not cover the
//! box. A pattern's tile, a fraction of the box, is admitted on `rect`,
//! `circle`, and `ellipse` with a proven least box where the tile stands
//! beside the box's position (at least `2^-22` of it), and elsewhere only
//! when the tile covers the box.

use std::collections::{HashMap, HashSet};
use std::f32::consts::SQRT_2;
use std::rc::Rc;
use std::str::FromStr;

use lt_format_api::ProviderError;
use resvg::tiny_skia::{NonZeroRect, Rect};
use resvg::usvg::roxmltree::{Node, NodeId};
use svgtypes::{
    Align, AspectRatio, FilterValue, FilterValueListParser, FuncIRI, Length, LengthListParser,
    LengthUnit, Transform as Matrix, ViewBox,
};

use super::{
    ADVANCE_REACH, BASELINE_SLOT, Bound, Inherited, MARKER_END, MARKER_MID, MARKER_SIZES,
    MARKER_START, MAX_DEPTH, PRIMITIVES, Spelled, Survey, TRANSFORM, baseline_shift, data_url,
    least_length, least_percent, length, morphology_radii, origin, resolve, shapes, too_big, tree,
    viewport_scale,
};

/// How far from the origin each element's box may lie, by element, the
/// bits of the font size and viewport it resolves lengths against, and of
/// the sizes a `use` gives a `symbol` or `svg` within.
pub(super) type Reaches = HashMap<(NodeId, u32, u32, [u32; 2], [u32; 2]), Option<f32>>;
/// The tight bounds of each shape's path, by the same key.
pub(super) type Bounds = HashMap<(NodeId, u32, u32), Option<Rect>>;

/// The shapes usvg draws as one path, whose box is the path's, and on
/// which usvg places markers that join their box.
const SHAPES: [&str; 7] = [
    "rect", "circle", "ellipse", "line", "polyline", "polygon", "path",
];
/// The elements whose children make up their box in their own units.
const GROUPS: [&str; 6] = ["g", "a", "switch", "svg", "symbol", "marker"];
/// The elements usvg converts a group for, which takes their clip path,
/// mask and filters, and which draw where they lie within one.
const DRAWN: [&str; 14] = [
    "rect", "circle", "ellipse", "line", "polyline", "polygon", "path", "g", "a", "switch", "use",
    "image", "text", "svg",
];
/// The longest side of a raster usvg keeps, which bounds how far an image
/// fits it beyond the side the image gives.
const RASTER_EDGE: f32 = super::super::MAX_EDGE as f32;
/// A side that stands beside a position in `f32`: at least 2^-22 of it,
/// two steps of its last place.
const STEPS: f64 = 2.384_185_791_015_625e-7;
/// usvg's resolution, for lengths in physical units.
const DPI: f32 = 96.0;

/// The box of what an element draws, as the survey knows it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Boxed {
    /// None: usvg builds nothing that needs it.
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
    /// The largest morphology radius among them, which usvg multiplies by
    /// the box's sides and unwraps, in units of the bounding box.
    radius: f32,
    /// Its `feImage` elements drawing a `data:` raster, which usvg fits to
    /// their subregion's size.
    images: Vec<ImageFit>,
}

/// A side of the subregion an `feImage` fits a raster to: from above and
/// below in user units, a fraction of the box's, or not known.
#[derive(Clone, Copy, Debug)]
enum Side {
    User(f32, f32),
    Boxed(f32),
    Unknown,
}

/// The subregion's sides an `feImage` fits a raster to, and how.
struct ImageFit {
    sides: [Side; 2],
    aspect: AspectRatio,
}

impl Spec {
    /// Refuses the filter around `object` where usvg would panic building
    /// its region or a subregion.
    fn check(&self, object: Boxed) -> Result<(), ProviderError> {
        if self.dropped {
            return Ok(());
        }
        let scaled = match object {
            _ if self.radius == 0.0 => true,
            Boxed::Empty => true,
            Boxed::Exact(bounds) => {
                (self.radius * bounds.width()).is_finite()
                    && (self.radius * bounds.height()).is_finite()
            }
            Boxed::Within(reach) => {
                f64::from(self.radius) * 2.0 * f64::from(reach) <= f64::from(f32::MAX)
            }
            Boxed::Unbounded => false,
        };
        if !scaled {
            return Err(too_big());
        }
        'images: for image in &self.images {
            let mut up = [0.0; 2];
            let mut low = [0.0; 2];
            for (index, side) in image.sides.iter().enumerate() {
                (up[index], low[index]) = match (*side, object) {
                    (Side::User(most, least), _) => (most, least),
                    // usvg builds no filter in units of a box it lacks.
                    (Side::Boxed(_), Boxed::Empty) => continue 'images,
                    (Side::Boxed(fraction), Boxed::Exact(bounds)) => {
                        let size = fraction * [bounds.width(), bounds.height()][index];
                        (size.abs(), size.abs())
                    }
                    _ => return Err(too_big()),
                };
            }
            raster_fits(
                (0.0, 0.0),
                ((up[0], up[1]), (low[0], low[1])),
                image.aspect,
                false,
            )?;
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

/// A mask's region or a pattern's tile in units of the bounding box, none
/// where usvg reads it in user space or cannot build it.
pub(super) type Areas = HashMap<NodeId, Option<NonZeroRect>>;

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
        // usvg builds no filter within a clip path, nor for the root.
        if handed.clipped || !converts_group(node) {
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

    /// Refuses the mask `list` of `node`, which hands its children
    /// `handed`, when usvg would build the region of it, or of a mask it
    /// names in turn, in units of the bounding box past what `NonZeroRect`
    /// holds.
    ///
    /// # Errors
    ///
    /// [`Limit::Memory`](lt_format_api::Limit::Memory) for such a mask.
    pub(super) fn masked(
        &mut self,
        node: Node<'a, 'input>,
        list: Spelled<'a>,
        handed: &Inherited<'a>,
    ) -> Result<(), ProviderError> {
        if handed.clipped || !converts_group(node) {
            return Ok(());
        }
        let mut link = FuncIRI::from_str(list.0)
            .ok()
            .and_then(|link| self.link(link.0))
            .filter(|mask| mask.has_tag_name("mask"));
        let mut object = None;
        let mut seen = HashSet::new();
        while let Some(mask) = link {
            if !seen.insert(mask.id()) {
                break;
            }
            if let Some(area) = self.mask_area(mask)? {
                let object = match object {
                    Some(object) => object,
                    None => *object.insert(self.object_box(node, handed, 0)?),
                };
                fit(area, object)?;
            }
            // A mask usvg builds with the mask it names in turn, around the
            // same box.
            link = self.context(mask)?.local[1]
                .and_then(|(value, _)| FuncIRI::from_str(value.0).ok())
                .and_then(|link| self.link(link.0))
                .filter(|next| next.has_tag_name("mask"));
        }
        Ok(())
    }

    /// Refuses a paint of `node`, which inherits `inherited`, by `server`,
    /// a pattern whose tile usvg would build in units of the bounding box
    /// past what `NonZeroRect` holds: the box of the text a span lies in,
    /// of a copy whose content paints with it as its context, or of the
    /// shape's own path, a basic shape's no smaller than its sides at the
    /// least viewport.
    ///
    /// # Errors
    ///
    /// [`Limit::Memory`](lt_format_api::Limit::Memory) for such a pattern.
    pub(super) fn patterned(
        &mut self,
        node: Node<'a, 'input>,
        inherited: &Inherited<'a>,
        server: Node<'a, 'input>,
    ) -> Result<(), ProviderError> {
        if !server.has_tag_name("pattern") {
            return Ok(());
        }
        let Some(tile) = self.pattern_area(server)? else {
            return Ok(());
        };
        let (object, least) = if node
            .ancestors()
            .any(|ancestor| ancestor.has_tag_name("text"))
        {
            // The text's box, as its layout bounds it where it is laid out.
            if !inherited.text {
                return Ok(());
            }
            (Boxed::within(Some(f32::from_bits(inherited.reach))), None)
        } else if node.has_tag_name("use") {
            (self.object_box(node, inherited, 0)?, None)
        } else {
            (self.path_box(node, inherited)?, least_box(node, inherited))
        };
        fit_tile(tile, object, least)
    }

    /// Refuses the `image` element `node`, which inherits `inherited`,
    /// whose `data:` raster usvg would fit to its viewport past `f32`: a
    /// side it does not give scaled as the raster's aspect, or both the
    /// raster's own.
    ///
    /// # Errors
    ///
    /// [`Limit::Memory`](lt_format_api::Limit::Memory) for such an image.
    pub(super) fn imaged(
        &self,
        node: Node<'a, 'input>,
        inherited: &Inherited<'a>,
    ) -> Result<(), ProviderError> {
        if inherited.clipped || data_url(node).is_none() {
            return Ok(());
        }
        let font = f32::from_bits(inherited.font);
        let percent = self.percent_of(inherited);
        let least = least_percent(inherited);
        let read = |name: &str| {
            tree::attribute(node, name).and_then(|value| Length::from_str(value.trim()).ok())
        };
        let (width, height) = (read("width"), read("height"));
        // usvg draws no image of a side that is not positive.
        if [width, height]
            .iter()
            .flatten()
            .any(|side| side.number <= 0.0)
        {
            return Ok(());
        }
        let sides = |length: Length| {
            (
                resolve(length, font, percent),
                least_length(length, font, least),
            )
        };
        let (up, low) = match (width.map(sides), height.map(sides)) {
            (Some(width), Some(height)) => ((width.0, height.0), (width.1, height.1)),
            (Some(width), None) => (
                (width.0, width.0 * RASTER_EDGE),
                (width.1, width.1 / RASTER_EDGE),
            ),
            (None, Some(height)) => (
                (height.0 * RASTER_EDGE, height.0),
                (height.1 / RASTER_EDGE, height.1),
            ),
            (None, None) => ((RASTER_EDGE, RASTER_EDGE), (1.0, 1.0)),
        };
        let position = |name: &str| read(name).map_or(0.0, |side| resolve(side, font, percent));
        let shaped = width.is_none() || height.is_none();
        raster_fits(
            (position("x"), position("y")),
            (up, low),
            aspect(node),
            shaped,
        )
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
        // A side usvg cannot read takes the default, -10% from the box and
        // 120% of it, in user space of the viewport.
        let mut lengths = [None; 4];
        for (slot, (name, default)) in
            lengths
                .iter_mut()
                .zip([("x", -0.1), ("y", -0.1), ("width", 1.2), ("height", 1.2)])
        {
            *slot = match self.side(filter, name)? {
                Some((length, font)) => fraction(length, bounded, font),
                None => bounded.then_some(default),
            };
        }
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
        let mut radius = 0.0f32;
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
                if name == "feMorphology"
                    && let Some((x, y)) = morphology_radii(primitive)
                {
                    radius = radius.max(x).max(y);
                }
                subs.push(Sub {
                    boxed: matches!(name, "feFlood" | "feImage"),
                    rect: sub,
                    given: given.iter().any(Option::is_some),
                });
            }
        }
        let mut images = Vec::new();
        if !dropped && let Some(holder) = self.primitives_of(filter) {
            let boxed = self.units(filter, "primitiveUnits", false);
            for primitive in holder.children() {
                if tree::known(primitive) != Some("feImage") || data_url(primitive).is_none() {
                    continue;
                }
                let aspect = aspect(primitive);
                if aspect.align == Align::None {
                    continue;
                }
                let font = f32::from_bits(self.context(primitive)?.font);
                let sides = [(0, "width"), (1, "height")].map(|(index, name)| {
                    let given = tree::attribute(primitive, name)
                        .and_then(|text| Length::from_str(text.trim()).ok());
                    if boxed {
                        return match given {
                            Some(length) => {
                                fraction(length, true, font).map_or(Side::Unknown, Side::Boxed)
                            }
                            None => Side::Boxed(1.0),
                        };
                    }
                    match given {
                        Some(length) if length.unit == LengthUnit::Percent => Side::Unknown,
                        Some(length) => {
                            let size = resolve(length, font, 0.0);
                            Side::User(size, size)
                        }
                        None => match region {
                            Some(region) => {
                                let size = [region.width(), region.height()][index];
                                if bounded {
                                    Side::Boxed(size)
                                } else {
                                    Side::User(size, size)
                                }
                            }
                            None => Side::Unknown,
                        },
                    }
                });
                images.push(ImageFit { sides, aspect });
            }
        }
        self.remember(
            (size_of::<(NodeId, Rc<Spec>, Spec)>() + size_of_val(&*subs) + size_of_val(&*images))
                as u64,
        )?;
        let spec = Rc::new(Spec {
            bounded,
            region,
            dropped,
            subs,
            radius,
            images,
        });
        self.filter_specs.insert(filter.id(), Rc::clone(&spec));
        Ok(spec)
    }

    /// `mask`'s region in units of the bounding box, read once per mask:
    /// none in user space or where usvg cannot build it, and skips the
    /// mask. A mask names no template.
    fn mask_area(&mut self, mask: Node<'a, 'input>) -> Result<Option<NonZeroRect>, ProviderError> {
        if let Some(&area) = self.areas.get(&mask.id()) {
            return Ok(area);
        }
        let area = if tree::attribute(mask, "maskUnits") == Some("userSpaceOnUse") {
            None
        } else {
            let font = f32::from_bits(self.context(mask)?.font);
            let side = |name: &str, default: f32| {
                tree::attribute(mask, name)
                    .and_then(|text| Length::from_str(text).ok())
                    .map_or(Some(default), |length| fraction(length, true, font))
            };
            [
                side("x", -0.1),
                side("y", -0.1),
                side("width", 1.2),
                side("height", 1.2),
            ]
            .into_iter()
            .collect::<Option<Vec<f32>>>()
            .and_then(|sides| [sides[0], sides[1], sides[2], sides[3]].into_rect())
        };
        self.remember(size_of::<(NodeId, Option<NonZeroRect>)>() as u64)?;
        self.areas.insert(mask.id(), area);
        Ok(area)
    }

    /// `pattern`'s tile in units of the bounding box, through the patterns
    /// it names, read once per pattern: none in user space or where usvg
    /// cannot build it, and skips the pattern.
    fn pattern_area(
        &mut self,
        pattern: Node<'a, 'input>,
    ) -> Result<Option<NonZeroRect>, ProviderError> {
        if let Some(&area) = self.areas.get(&pattern.id()) {
            return Ok(area);
        }
        let bounded = self
            .inherited_attribute(pattern, "patternUnits", "pattern")
            .is_none_or(|(_, units)| units != "userSpaceOnUse");
        let mut sides = [Some(0.0); 4];
        if bounded {
            for (slot, name) in sides.iter_mut().zip(["x", "y", "width", "height"]) {
                if let Some((length, font)) = self.templated_side(pattern, name, "pattern")? {
                    *slot = fraction(length, true, font);
                }
            }
        }
        let area = match sides {
            [Some(x), Some(y), Some(width), Some(height)] if bounded => {
                [x, y, width, height].into_rect()
            }
            _ => None,
        };
        self.remember(size_of::<(NodeId, Option<NonZeroRect>)>() as u64)?;
        self.areas.insert(pattern.id(), area);
        Ok(area)
    }

    /// The length `name` of `filter`, or of the first filter it names in
    /// turn that has it, with the font size of the element holding it,
    /// which usvg resolves it against.
    fn side(
        &mut self,
        filter: Node<'a, 'input>,
        name: &str,
    ) -> Result<Option<(Length, f32)>, ProviderError> {
        self.templated_side(filter, name, "filter")
    }

    /// The length `name` of `node`, or of the first element named `tag` it
    /// names in turn that has it, with the font size of the element
    /// holding it.
    fn templated_side(
        &mut self,
        node: Node<'a, 'input>,
        name: &str,
        tag: &str,
    ) -> Result<Option<(Length, f32)>, ProviderError> {
        let Some((holder, text)) = self.inherited_attribute(node, name, tag) else {
            return Ok(None);
        };
        let Ok(length) = Length::from_str(text) else {
            return Ok(None);
        };
        let font = f32::from_bits(self.context(holder)?.font);
        Ok(Some((length, font)))
    }

    /// Whether `filter` takes `name` in units of the bounding box, through
    /// the filters it names, or `default` when none says.
    fn units(&mut self, filter: Node<'a, 'input>, name: &str, default: bool) -> bool {
        match self.inherited_attribute(filter, name, "filter") {
            Some((_, "objectBoundingBox")) => true,
            Some((_, "userSpaceOnUse")) => false,
            _ => default,
        }
    }

    /// The attribute `name` of `node`, or of the first element named `tag`
    /// it names in turn that has it, with the element holding it.
    fn inherited_attribute(
        &mut self,
        node: Node<'a, 'input>,
        name: &str,
        tag: &str,
    ) -> Option<(Node<'a, 'input>, &'a str)> {
        let mut link = node;
        for _ in 0..MAX_DEPTH {
            if let Some(value) = tree::attribute(link, name) {
                return Some((link, value));
            }
            link = tree::href(link)
                .and_then(|id| self.link(id))
                .filter(|next| next.has_tag_name(tag))?;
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

    /// The box of what `node`, which hands its children `handed`, draws,
    /// as usvg's group for it takes it: in the units of its children, for
    /// a nested `svg` in its parent's too, which usvg's group around it
    /// takes, and for a copy of a `symbol` through the copy's own
    /// transform too.
    fn object_box(
        &mut self,
        node: Node<'a, 'input>,
        handed: &Inherited<'a>,
        depth: usize,
    ) -> Result<Boxed, ProviderError> {
        let name = node.tag_name().name();
        let font = f32::from_bits(handed.font);
        let percent = self.percent_of(handed);
        if name == "image" {
            return Ok(Boxed::within(Some(image_reach(node, font, percent))));
        }
        let sized = handed.sizing.size.map(f32::from_bits);
        if SHAPES.contains(&name) {
            if !self.marks(node, handed) {
                return self.path_box(node, handed);
            }
            let path = self.shape_reach(node, handed)?;
            return Ok(Boxed::within(self.markers_reach(handed, path, depth)?));
        }
        if name == "text" {
            return Ok(Boxed::within(if handed.text {
                Some(f32::from_bits(handed.reach))
            } else {
                self.text_reach(node, *handed)?
            }));
        }
        let Some(inner) = self.reach(node, handed, depth)? else {
            return Ok(Boxed::Unbounded);
        };
        let reach = match name {
            "svg" => inner.max(viewport_reach(node, sized, font, percent, inner, true)),
            "use" => {
                // A copy's position may lie in its box.
                let position = position(node, font, percent);
                let copied = inner + position;
                let symbol = tree::xml_href(node)
                    .and_then(|id| self.tree.ids.get(id))
                    .is_some_and(|&(target, _)| target.has_tag_name("symbol"));
                if symbol {
                    let bound = self.own_bound(node, font, percent)?;
                    copied.max(bound.shift + bound.scale * copied)
                } else {
                    copied
                }
            }
            _ => inner,
        };
        Ok(Boxed::within(Some(reach)))
    }

    /// Whether usvg places markers on `node`, which inherits `inherited`.
    fn marks(&self, node: Node, inherited: &Inherited) -> bool {
        SHAPES.contains(&node.tag_name().name())
            && [MARKER_START, MARKER_MID, MARKER_END]
                .iter()
                .any(|&slot| inherited.refs[slot].is_some())
    }

    /// The box of the path of the shape `node`, which inherits `inherited`.
    fn path_box(
        &mut self,
        node: Node<'a, 'input>,
        inherited: &Inherited<'a>,
    ) -> Result<Boxed, ProviderError> {
        let shape = self.shape(node, inherited);
        if !shape.exact {
            return Ok(Boxed::within(Some(shape.magnitude)));
        }
        Ok(
            match self
                .path_bounds(node, inherited)?
                .and_then(|bounds| bounds.to_non_zero_rect())
            {
                Some(bounds) => Boxed::Exact(bounds),
                None => Boxed::Empty,
            },
        )
    }

    /// How far from the origin the path of the shape `node`, which inherits
    /// `inherited`, reaches: a line's too, which joins a group's box though
    /// it has no area.
    fn shape_reach(
        &mut self,
        node: Node<'a, 'input>,
        inherited: &Inherited<'a>,
    ) -> Result<f32, ProviderError> {
        let shape = self.shape(node, inherited);
        if !shape.exact {
            return Ok(shape.magnitude);
        }
        Ok(self.path_bounds(node, inherited)?.map_or(0.0, |bounds| {
            bounds
                .left()
                .abs()
                .max(bounds.right().abs())
                .max(bounds.top().abs())
                .max(bounds.bottom().abs())
        }))
    }

    /// The tight bounds of the exact path of the shape `node`, which
    /// inherits `inherited`, built once per shape, font size and viewport.
    fn path_bounds(
        &mut self,
        node: Node<'a, 'input>,
        inherited: &Inherited<'a>,
    ) -> Result<Option<Rect>, ProviderError> {
        let percent = self.percent_of(inherited);
        let key = (node.id(), inherited.font, percent.to_bits());
        if let Some(&bounds) = self.bounds.get(&key) {
            return Ok(bounds);
        }
        let bounds = shapes::path(node, f32::from_bits(inherited.font), percent)
            .and_then(|path| path.compute_tight_bounds());
        self.remember(size_of::<((NodeId, u32, u32), Option<Rect>)>() as u64)?;
        self.bounds.insert(key, bounds);
        Ok(bounds)
    }

    /// How far from the origin the markers of a shape inheriting
    /// `inherited`, whose path reaches `path`, may lie, its
    /// path's included: each marker's content placed at a vertex, rotated,
    /// scaled by the stroke width and view box, and moved by its reference
    /// point. A marker within itself usvg skips.
    fn markers_reach(
        &mut self,
        inherited: &Inherited<'a>,
        path: f32,
        depth: usize,
    ) -> Result<Option<f32>, ProviderError> {
        let percent = self.percent_of(inherited);
        let mut farthest = 0.0f32;
        for slot in [MARKER_START, MARKER_MID, MARKER_END] {
            let Some(marker) = inherited.refs[slot]
                .and_then(|id| self.link(id.0))
                .filter(|marker| marker.has_tag_name("marker"))
            else {
                continue;
            };
            if self.reaching.contains(&marker.id()) {
                continue;
            }
            let context = self.context(marker)?;
            // usvg resolves its lengths against its own font size.
            let font = f32::from_bits(context.font);
            self.reaching.insert(marker.id());
            let content = self.reach(marker, &context, depth + 1);
            self.reaching.remove(&marker.id());
            let Some(content) = content? else {
                return Ok(None);
            };
            let side = |name: &str, default: f32| {
                tree::attribute(marker, name)
                    .and_then(|value| length(value, font, percent))
                    .unwrap_or(default)
            };
            let units = if tree::attribute(marker, "markerUnits") == Some("userSpaceOnUse") {
                1.0
            } else {
                f32::from_bits(inherited.width)
            };
            let (view, corner) = match tree::attribute(marker, "viewBox")
                .and_then(|value| ViewBox::from_str(value).ok())
            {
                Some(view_box) => (
                    viewport_scale(
                        side("markerWidth", 3.0),
                        side("markerHeight", 3.0),
                        &view_box,
                    ),
                    super::narrow(view_box.x.abs() + view_box.y.abs()),
                ),
                None => (1.0, 0.0),
            };
            let reference = side("refX", 0.0).abs() + side("refY", 0.0).abs() + corner;
            farthest = farthest.max(SQRT_2 * units * view * (content + reference));
        }
        let reach = path + farthest;
        Ok(reach.is_finite().then_some(reach))
    }

    /// How far from the origin the glyphs of the `text` element `text`,
    /// which hands its spans `own`, may lie, as the layout's bound takes
    /// it: its largest position, every shift, and twice every advance,
    /// which text anchoring may undo, and a font size more for alignment.
    /// Counted once per element, font size and viewport.
    fn text_reach(
        &mut self,
        text: Node<'a, 'input>,
        own: Inherited<'a>,
    ) -> Result<Option<f32>, ProviderError> {
        let percent = self.percent_of(&own);
        let key = (
            text.id(),
            own.font,
            percent.to_bits(),
            own.size,
            own.sizing.size,
        );
        if let Some(&reach) = self.reaches.get(&key) {
            return Ok(reach);
        }
        let (mut x, mut y, mut carry, mut largest) = (0.0f32, 0.0f32, 0.0f32, 0.0f32);
        let mut stack = vec![(text, own)];
        while let Some((element, own)) = stack.pop() {
            let font = f32::from_bits(own.font);
            largest = largest.max(font);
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
            if element.has_tag_name("textPath") {
                carry += self.path_reach(element)?;
            }
            let advance =
                ADVANCE_REACH * font + f32::from_bits(own.letter) + f32::from_bits(own.word);
            if element.has_tag_name("tref")
                && self.tree.trefs.contains(&element.id())
                && let Some((_, copied)) = self.copied(element)?.0
            {
                carry += 2.0 * copied.chars as f32 * advance;
            }
            for child in element.children() {
                if child.is_element() {
                    if self.tree.kept.contains(&child.id()) {
                        let handed = self.hands(own, child)?;
                        stack.push((child, handed));
                    }
                } else if let Some(text) = child.text().filter(|_| child.is_text()) {
                    carry += 2.0 * text.chars().count() as f32 * advance;
                }
            }
        }
        let reach = x + y + carry + ADVANCE_REACH * largest;
        let reach = reach.is_finite().then_some(reach);
        self.remember(size_of::<((NodeId, u32, u32, [u32; 2], [u32; 2]), Option<f32>)>() as u64)?;
        self.reaches.insert(key, reach);
        Ok(reach)
    }

    /// How far from the origin the box of what `node`, which hands its
    /// children `handed`, draws may lie, in its children's units; none
    /// when the survey does not bound it. Counted once per element, font
    /// size and viewport. An element within itself, which usvg skips,
    /// adds nothing.
    fn reach(
        &mut self,
        node: Node<'a, 'input>,
        handed: &Inherited<'a>,
        depth: usize,
    ) -> Result<Option<f32>, ProviderError> {
        if depth > MAX_DEPTH {
            return Ok(None);
        }
        let key = (
            node.id(),
            handed.font,
            self.percent_of(handed).to_bits(),
            handed.size,
            handed.sizing.size,
        );
        if let Some(&reach) = self.reaches.get(&key) {
            return Ok(reach);
        }
        if !self.reaching.insert(node.id()) {
            return Ok(Some(0.0));
        }
        let reach = self.reach_of(node, handed, depth);
        self.reaching.remove(&node.id());
        let reach = reach?;
        self.remember(size_of::<((NodeId, u32, u32, [u32; 2], [u32; 2]), Option<f32>)>() as u64)?;
        self.reaches.insert(key, reach);
        Ok(reach)
    }

    /// What `node` hands its children within an element handing it
    /// `parent`, its viewport and the sizes a `use` gives placed as the
    /// survey's walk places them.
    fn step(
        &mut self,
        parent: Inherited<'a>,
        node: Node<'a, 'input>,
    ) -> Result<Inherited<'a>, ProviderError> {
        let handed = self.hands(parent, node)?;
        let percent = self.percent_of(&handed);
        let declared = self.cascade(node)?.declared;
        Ok(super::placed(handed, node, &declared, percent))
    }

    /// [`Self::reach`], uncounted.
    fn reach_of(
        &mut self,
        node: Node<'a, 'input>,
        handed: &Inherited<'a>,
        depth: usize,
    ) -> Result<Option<f32>, ProviderError> {
        let name = node.tag_name().name();
        if GROUPS.contains(&name) {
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
            return Ok(farthest);
        }
        if name == "text" {
            return self.text_reach(node, *handed);
        }
        if name != "use" {
            return Ok(None);
        }
        let Some(target) =
            tree::xml_href(node).and_then(|id| self.tree.ids.get(id).map(|&(target, _)| target))
        else {
            return Ok(Some(0.0));
        };
        // The copy in the state the `use` converts it with.
        let copying = self.owning(node, handed);
        if !target.has_tag_name("symbol") {
            return self.child_reach(target, &copying, depth + 1);
        }
        // A symbol's content in the viewport the copy sizes, its own
        // transform and position ignored.
        let given = copying.size.map(f32::from_bits);
        let context = self.step(copying, target)?;
        let Some(inner) = self.reach(target, &context, depth + 1)? else {
            return Ok(None);
        };
        let font = f32::from_bits(context.font);
        let percent = self.percent_of(&context);
        let reach = viewport_reach(target, given, font, percent, inner, false);
        Ok(reach.is_finite().then_some(reach))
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
        let handed = self.step(*parent, child)?;
        let font = f32::from_bits(handed.font);
        let percent = self.percent_of(&handed).max(self.percent_of(parent));
        let own = if SHAPES.contains(&name) {
            let path = self.shape_reach(child, &handed)?;
            if self.marks(child, &handed) {
                self.markers_reach(&handed, path, depth)?
            } else {
                Some(path)
            }
        } else if name == "image" {
            Some(image_reach(child, font, percent))
        } else if name == "svg" {
            let sized = parent.sizing.size.map(f32::from_bits);
            self.reach(child, &handed, depth)?
                .map(|inner| viewport_reach(child, sized, font, percent, inner, true))
        } else if name == "use" {
            // Its position, then its own transform.
            self.reach(child, &handed, depth)?
                .map(|inner| inner + position(child, font, percent))
        } else {
            self.reach(child, &handed, depth)?
        };
        let Some(own) = own else {
            return Ok(None);
        };
        let bound = self.own_bound(child, font, percent)?;
        let reach = bound.shift + bound.scale * own;
        Ok(reach.is_finite().then_some(reach))
    }

    /// The bound of `node`'s own transform, with an origin moved there and
    /// back, as [`placed`](super::placed) bounds it.
    fn own_bound(
        &mut self,
        node: Node<'a, 'input>,
        font: f32,
        percent: f32,
    ) -> Result<Bound, ProviderError> {
        let declared = self.cascade(node)?.declared[TRANSFORM].map(|value| value.text);
        let attribute = tree::attribute(node, "transform");
        let origin = tree::attribute(node, "transform-origin")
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
        Ok(bound)
    }
}

/// Whether usvg converts a group for `node` that takes its clip path, mask
/// and filters: a graphic element or a nested viewport, never the root.
fn converts_group(node: Node) -> bool {
    let name = node.tag_name().name();
    // A `symbol` too, as the `use` that copies it converts it.
    (DRAWN.contains(&name) || name == "symbol") && node.parent_element().is_some()
}

/// How far a `use` element's position may move what it copies.
fn position(node: Node, font: f32, percent: f32) -> f32 {
    ["x", "y"]
        .map(|side| {
            tree::attribute(node, side)
                .and_then(|value| length(value, font, percent))
                .map_or(0.0, f32::abs)
        })
        .iter()
        .sum()
}

/// How far from the origin content reaching `inner` within the viewport of
/// `node`, a nested `svg` or a `symbol`, may lie in its parent's units:
/// moved to its position when `positioned`, and scaled and moved by its
/// view box to its size, or the width and height `sized` a `use` gives
/// where positive.
fn viewport_reach(
    node: Node,
    sized: [f32; 2],
    font: f32,
    percent: f32,
    inner: f32,
    positioned: bool,
) -> f32 {
    let size = |index: usize, name: &str| {
        if sized[index] > 0.0 {
            return sized[index];
        }
        tree::attribute(node, name)
            .and_then(|value| length(value, font, percent))
            .unwrap_or(percent)
            .abs()
    };
    let moved = if positioned {
        position(node, font, percent)
    } else {
        0.0
    };
    match tree::attribute(node, "viewBox").and_then(|value| ViewBox::from_str(value).ok()) {
        Some(view_box) if view_box.w > 0.0 && view_box.h > 0.0 => {
            let (width, height) = (size(0, "width"), size(1, "height"));
            let scale = viewport_scale(width, height, &view_box);
            let corner = super::narrow(
                view_box.x.abs() + view_box.y.abs() + view_box.w.abs() + view_box.h.abs(),
            );
            // Alignment moves the content by at most its size either way.
            moved + width + height + scale * (inner + corner)
        }
        _ => moved + inner,
    }
}

/// How far from the origin an image's box may lie: its position and the
/// raster fitted to its viewport, a side it does not give scaled as the
/// raster's aspect, which no raster usvg keeps takes past
/// [`RASTER_EDGE`] to one, and a view box sliced to cover it past its
/// sides by as much.
fn image_reach(image: Node, font: f32, percent: f32) -> f32 {
    let side =
        |name: &str| tree::attribute(image, name).and_then(|value| length(value, font, percent));
    let (width, height) = match (side("width"), side("height")) {
        (Some(width), Some(height)) => (width.abs(), height.abs()),
        (Some(width), None) => (width.abs(), width.abs() * RASTER_EDGE),
        (None, Some(height)) => (height.abs() * RASTER_EDGE, height.abs()),
        (None, None) => (RASTER_EDGE, RASTER_EDGE),
    };
    let scale = if aspect(image).slice {
        RASTER_EDGE
    } else {
        1.0
    };
    side("x").unwrap_or(0.0).abs() + side("y").unwrap_or(0.0).abs() + (width + height) * scale
}

/// `node`'s `preserveAspectRatio`, as usvg reads it.
fn aspect(node: Node) -> AspectRatio {
    tree::attribute(node, "preserveAspectRatio")
        .and_then(|value| AspectRatio::from_str(value).ok())
        .unwrap_or_default()
}

/// Refuses a raster of at most [`RASTER_EDGE`] a side that usvg would fit
/// by `aspect` into a viewport at `position`, of sides at most `up` and at
/// least `low`, past `f32`: multiplying a side by the raster's, which may
/// pass any `f32`, dividing by the other's, which may round to nothing,
/// and placing each fitted side where a position far larger absorbs it. A
/// viewport `shaped` as the raster, which gives at most one side, keeps
/// its sides where it lies.
///
/// # Errors
///
/// [`Limit::Memory`](lt_format_api::Limit::Memory) for such an image, or
/// one a side of which the survey does not bound from below.
fn raster_fits(
    position: (f32, f32),
    (up, low): ((f32, f32), (f32, f32)),
    aspect: AspectRatio,
    shaped: bool,
) -> Result<(), ProviderError> {
    if aspect.align == Align::None {
        return Ok(());
    }
    let edge = f64::from(RASTER_EDGE);
    let most = f64::from(up.0.max(up.1));
    let least = f64::from(low.0.min(low.1));
    if most * edge * 2.0 > f64::from(f32::MAX) || least / edge < MARKER_SIZES.0 {
        return Err(too_big());
    }
    // Each fitted side, and how far its far edge may lie: met within the
    // viewport, at least its smaller side over the raster's aspect;
    // sliced over it, at least its own side, at most its larger one times
    // the aspect.
    let placed = [(position.0, up.0, low.0), (position.1, up.1, low.1)]
        .into_iter()
        .all(|(position, up, low)| {
            let (position, up, low) = (f64::from(position.abs()), f64::from(up), f64::from(low));
            let (small, far) = if shaped {
                (low, position * 2.0)
            } else if aspect.slice {
                (low, position + 2.0 * most * edge)
            } else {
                (least / edge, position + 2.0 * up)
            };
            small >= far * STEPS
        });
    if placed { Ok(()) } else { Err(too_big()) }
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

/// Whether `rect`, in fractions of a box, covers the box.
fn covers(rect: NonZeroRect) -> bool {
    f64::from(rect.left()) <= 0.0
        && f64::from(rect.left()) + f64::from(rect.width()) >= 1.0
        && f64::from(rect.top()) <= 0.0
        && f64::from(rect.top()) + f64::from(rect.height()) >= 1.0
}

/// Whether `rect`, in fractions of a box no point of which lies past
/// `reach`, stays within `f32` however the box lies: its corner and its
/// far side, each at most `|x| + |width|` boxes from the box's corner.
fn finite_around(rect: NonZeroRect, reach: f32) -> bool {
    let reach = f64::from(reach);
    let across = (f64::from(rect.left().abs()) + f64::from(rect.width()))
        .max(f64::from(rect.top().abs()) + f64::from(rect.height()));
    across * 2.0 * reach + reach <= f64::from(f32::MAX) / 2.0
}

/// `rect`, in fractions of `object`, as usvg's `bbox_transform` builds it:
/// the region itself when the box is exact.
///
/// # Errors
///
/// [`Limit::Memory`](lt_format_api::Limit::Memory) for a region usvg
/// would panic building, or the survey cannot rule that out for.
fn fit(rect: NonZeroRect, object: Boxed) -> Result<Option<NonZeroRect>, ProviderError> {
    match object {
        Boxed::Empty => Ok(None),
        Boxed::Exact(bounds) => within(rect, bounds).map(Some),
        Boxed::Within(reach) if covers(rect) && finite_around(rect, reach) => Ok(None),
        Boxed::Within(_) | Boxed::Unbounded => Err(too_big()),
    }
}

/// A pattern's tile `rect`, in fractions of `object`, as usvg builds it:
/// around a box the survey only bounds, within `f32` and, unless it covers
/// the box, a fraction of a box no smaller than `least` that no position
/// within its reach absorbs.
///
/// # Errors
///
/// [`Limit::Memory`](lt_format_api::Limit::Memory) for a tile usvg would
/// panic building, or the survey cannot rule that out for.
fn fit_tile(
    rect: NonZeroRect,
    object: Boxed,
    least: Option<(f32, f32)>,
) -> Result<(), ProviderError> {
    match object {
        Boxed::Empty => Ok(()),
        Boxed::Exact(bounds) => within(rect, bounds).map(|_| ()),
        Boxed::Within(reach) if finite_around(rect, reach) => {
            if covers(rect) {
                return Ok(());
            }
            let Some((width, height)) = least else {
                return Err(too_big());
            };
            let reach = f64::from(reach);
            // The tile's side at the least box, beside its farthest corner.
            let wide = |position: f32, size: f32, least: f32| {
                let side = f64::from(size) * f64::from(least);
                let far = reach * (1.0 + 2.0 * f64::from(position.abs()) + 2.0 * f64::from(size));
                side >= f64::from(f32::MIN_POSITIVE) && side >= far * STEPS
            };
            if wide(rect.x(), rect.width(), width) && wide(rect.y(), rect.height(), height) {
                Ok(())
            } else {
                Err(too_big())
            }
        }
        Boxed::Within(_) | Boxed::Unbounded => Err(too_big()),
    }
}

/// The least sides of the box of the basic shape `node`, which inherits
/// `inherited`: a rect's sides, a circle's or ellipse's diameters, each at
/// the least viewport; none for any other shape, or one the survey does
/// not bound from below.
fn least_box(node: Node, inherited: &Inherited) -> Option<(f32, f32)> {
    let font = f32::from_bits(inherited.font);
    let least = least_percent(inherited);
    let read = |name: &str| {
        tree::attribute(node, name)
            .and_then(|value| Length::from_str(value.trim()).ok())
            .filter(|length| length.number > 0.0)
            .map(|length| least_length(length, font, least))
            .filter(|&side| side > 0.0)
    };
    match node.tag_name().name() {
        "rect" => Some((read("width")?, read("height")?)),
        "circle" => read("r").map(|radius| (2.0 * radius, 2.0 * radius)),
        "ellipse" => {
            let (rx, ry) = (read("rx"), read("ry"));
            Some((2.0 * rx.or(ry)?, 2.0 * ry.or(rx)?))
        }
        _ => None,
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
