//! A viewport-sized raster presented through the GPUI atlas at device 1:1,
//! with the image effects of the book's profile run over it.

use std::{num::NonZeroUsize, sync::Arc, time::Duration};

use gpui_kit::{
    AppContext as _, ContentMask, Context, Corners, RenderImage, Styled as _, Task, Window, canvas,
};
use lt_core::{
    effect::EffectChain,
    geom::{Rect, ceil_clamped},
};
use lt_raster::{
    compose::Filter,
    effect::{self, RenderScale},
    export::{ExportError, check_export_buffer_budget},
    image::Bgra8Image,
    source::SpriteSource,
    viewport::{self, Layer, Resolution},
};

use crate::page::{logical_bounds, mask_bounds, render_image};

use super::ReaderView;

const REST: Duration = Duration::from_millis(100);
const THREADS: NonZeroUsize = NonZeroUsize::new(4).unwrap();

/// Image effects to run over a composite.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Effects {
    /// The passes, first to run first; never empty.
    pub chain: EffectChain,
    /// The window's device pixels per logical pixel, which effect radii
    /// scale with.
    pub device: f32,
}

#[derive(Clone)]
pub(super) struct Scene {
    layers: Vec<Layer>,
    /// Each layer's page source. A layer's own source can be a snapshot of
    /// the page with more of its tiles rendered; see [`Self::refine`].
    pages: Vec<Arc<dyn SpriteSource>>,
    extent: Rect,
    filter: Filter,
    effects: Option<Effects>,
}

/// How a scene differs from the one before it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Change {
    Same,
    /// The same pages in the same place, with more of their tiles rendered.
    Refined,
    /// Anything else: the view moved, or a page changed.
    Moved,
}

impl Scene {
    /// The composite of `layers` within `canvas`. With effects it covers the
    /// whole canvas, since NeeView runs them over the entire view
    /// (`PageFrames.EffectPanel` wraps the scroll viewer): their coordinates
    /// span the view, and a blur spreads into the margins.
    pub fn new(
        layers: Vec<Layer>,
        canvas: Rect,
        filter: Filter,
        effects: Option<Effects>,
    ) -> Option<Self> {
        let canvas = canvas.round_edges();
        let extent = layers
            .iter()
            .map(|layer| layer.source_to_device.map_rect_bounds(&layer.crop))
            .reduce(|left, right| {
                Rect::new(
                    left.min.x.min(right.min.x),
                    left.min.y.min(right.min.y),
                    left.max.x.max(right.max.x),
                    left.max.y.max(right.max.y),
                )
            })?;
        // Include every device pixel centre on the transformed edge. The
        // inverse map clips each sample to its exact source crop.
        let extent = if effects.is_some() {
            canvas
        } else {
            Rect::new(
                extent.min.x.floor(),
                extent.min.y.floor(),
                extent.max.x.ceil(),
                extent.max.y.ceil(),
            )
            .intersect(&canvas)
        };
        (!extent.is_empty()).then_some(Self {
            pages: layers.iter().map(|layer| layer.source.clone()).collect(),
            layers,
            extent,
            filter,
            effects,
        })
    }

    /// The layers, back to front.
    pub fn layers(&self) -> &[Layer] {
        &self.layers
    }

    /// The device rectangle the layers are composited in.
    pub const fn extent(&self) -> Rect {
        self.extent
    }

    /// How the layers are sampled.
    pub const fn filter(&self) -> Filter {
        self.filter
    }

    /// Samples layer `index` from `source`, a snapshot of the same page.
    pub fn refine(&mut self, index: usize, source: Arc<dyn SpriteSource>) {
        self.layers[index].source = source;
    }

    fn change(&self, next: &Self) -> Change {
        let placed = self.extent == next.extent
            && self.filter == next.filter
            && self.effects == next.effects
            && self.layers.len() == next.layers.len()
            && self
                .pages
                .iter()
                .zip(&next.pages)
                .all(|(old, new)| Arc::ptr_eq(old, new))
            && self.layers.iter().zip(&next.layers).all(|(old, new)| {
                old.crop == new.crop && old.source_to_device == new.source_to_device
            });
        if !placed {
            Change::Moved
        } else if self
            .layers
            .iter()
            .zip(&next.layers)
            .all(|(old, new)| Arc::ptr_eq(&old.source, &new.source))
        {
            Change::Same
        } else {
            Change::Refined
        }
    }

    fn render(&self, resolution: Resolution) -> Bgra8Image {
        let image = viewport::render(&self.layers, self.extent, self.filter, resolution, THREADS);
        let Some(effects) = &self.effects else {
            return image;
        };
        let scale = RenderScale {
            device: effects.device,
            resolution: match resolution {
                Resolution::Preview => 1.0 / 3.0,
                Resolution::Full => 1.0,
            },
        };
        effect::apply_chain(&effects.chain, &image, scale, THREADS)
    }

    pub fn output_pixels(&self) -> Result<Bgra8Image, ExportError> {
        check_export_buffer_budget(
            ceil_clamped(self.extent.width(), u32::MAX),
            ceil_clamped(self.extent.height(), u32::MAX),
        )?;
        Ok(self.render(Resolution::Full))
    }

    pub fn can_export_view(&self) -> bool {
        !self
            .layers
            .iter()
            .any(|layer| layer.source.uses_bitmap_preview())
    }
}

#[derive(Default)]
struct Refinement {
    generation: u64,
    settled: bool,
    pending: bool,
    submitted: Option<Resolution>,
}

impl Refinement {
    fn invalidate(&mut self) {
        self.generation += 1;
        self.settled = false;
        self.submitted = None;
    }

    fn start(&mut self) -> Option<(u64, Resolution)> {
        if self.pending {
            return None;
        }
        let resolution = if self.settled {
            Resolution::Full
        } else {
            Resolution::Preview
        };
        if self.submitted == Some(resolution) {
            return None;
        }
        self.pending = true;
        self.submitted = Some(resolution);
        Some((self.generation, resolution))
    }

    fn finish(&mut self, generation: u64) -> bool {
        self.pending = false;
        self.generation == generation
    }
}

#[derive(Default)]
pub(super) struct Compositor {
    scene: Option<Scene>,
    refinement: Refinement,
    settle: Option<Task<()>>,
    shown: Option<(Rect, Arc<RenderImage>)>,
    retired: Option<Arc<RenderImage>>,
}

impl Compositor {
    pub fn source_changed(&mut self) {
        if self.scene.take().is_some() {
            self.refinement.invalidate();
        }
        self.settle = None;
    }

    pub fn clear(&mut self, window: &mut Window) {
        self.source_changed();
        if let Some((_, shown)) = self.shown.take() {
            drop_atlas(window, shown);
        }
        self.drop_retired(window);
    }

    /// What is on screen: the composite's identity, and whether the pending
    /// scene has settled to full resolution.
    #[cfg(test)]
    pub fn presented(&self) -> (Option<usize>, bool) {
        (
            self.shown
                .as_ref()
                .map(|(_, image)| Arc::as_ptr(image) as usize),
            self.refinement.settled,
        )
    }

    /// The composite on screen.
    #[cfg(test)]
    pub fn shown(&self) -> Option<Arc<RenderImage>> {
        self.shown.as_ref().map(|(_, image)| image.clone())
    }

    /// The source of the scene the composite is being made for.
    #[cfg(test)]
    pub fn scene_source(&self) -> Option<Arc<dyn lt_raster::source::SpriteSource>> {
        self.scene
            .as_ref()
            .and_then(|scene| scene.layers.first())
            .map(|layer| layer.source.clone())
    }

    /// Whether the view `next` shows has rested long enough for a
    /// full-resolution composite.
    pub fn at_rest(&self, next: &Scene) -> bool {
        self.refinement.settled
            && self
                .scene
                .as_ref()
                .is_some_and(|current| current.change(next) != Change::Moved)
    }

    /// Makes `next` the scene to composite and says how it differs from the
    /// one before.
    fn replace(&mut self, next: Scene) -> Change {
        let change = self
            .scene
            .as_ref()
            .map_or(Change::Moved, |current| current.change(&next));
        match change {
            Change::Same => {}
            // Sharper tiles for the view on screen: composite again at the
            // resolution it has reached, without restarting its rest. Before
            // it rests, the full-resolution composite will use them anyway.
            Change::Refined => {
                self.scene = Some(next);
                if self.refinement.settled {
                    self.refinement.submitted = None;
                }
            }
            Change::Moved => {
                self.refinement.invalidate();
                self.scene = Some(next);
            }
        }
        change
    }

    pub fn request(&mut self, next: Scene, window: &mut Window, cx: &mut Context<ReaderView>) {
        self.drop_retired(window);
        if self.replace(next) == Change::Moved {
            let generation = self.refinement.generation;
            let timer = cx.background_executor().timer(REST);
            self.settle = Some(cx.spawn(async move |reader, cx| {
                timer.await;
                let _ = reader.update(cx, |reader, cx| {
                    let state = &mut reader.transforms.compositor.refinement;
                    if state.generation == generation {
                        state.settled = true;
                        cx.notify();
                    }
                });
            }));
        }
        let Some((generation, resolution)) = self.refinement.start() else {
            return;
        };
        let scene = self.scene.clone().expect("a job has a scene");
        cx.spawn(async move |reader, cx| {
            let extent = scene.extent;
            let image = cx
                .background_spawn(async move { Arc::new(render_image(scene.render(resolution))) })
                .await;
            let _ = reader.update(cx, |reader, cx| {
                reader
                    .transforms
                    .compositor
                    .install(generation, extent, image);
                cx.notify();
            });
        })
        .detach();
    }

    /// Presents a finished composite, unless the view it was made for has
    /// since changed. Returns whether it was presented.
    fn install(&mut self, generation: u64, extent: Rect, image: Arc<RenderImage>) -> bool {
        let current = self.refinement.finish(generation);
        if current {
            self.retired = self.shown.replace((extent, image)).map(|(_, old)| old);
        }
        current
    }

    /// The generation a response must carry to be presented.
    #[cfg(test)]
    pub fn generation(&self) -> u64 {
        self.refinement.generation
    }

    /// The extent of the composite on screen.
    #[cfg(test)]
    pub fn extent(&self) -> Option<Rect> {
        self.shown.as_ref().map(|(extent, _)| *extent)
    }

    /// Delivers a response, as the background job does.
    #[cfg(test)]
    pub fn deliver(&mut self, generation: u64, extent: Rect, image: Arc<RenderImage>) -> bool {
        self.install(generation, extent, image)
    }

    pub fn image(&self, clip: Rect) -> Option<impl gpui_kit::IntoElement> {
        let (extent, image) = self.shown.clone()?;
        Some(
            canvas(
                |_, _, _| (),
                move |_, (), window, _| {
                    let scale = f64::from(window.scale_factor());
                    let bounds = logical_bounds(extent, scale);
                    let mask = ContentMask {
                        bounds: mask_bounds(clip.round_edges(), scale),
                    };
                    window.with_content_mask(Some(mask), |window| {
                        window
                            .paint_image(bounds, bounds, Corners::default(), image, 0, false)
                            .expect("the composite has one frame");
                    });
                },
            )
            .absolute()
            .inset_0(),
        )
    }

    fn drop_retired(&mut self, window: &mut Window) {
        if let Some(retired) = self.retired.take() {
            drop_atlas(window, retired);
        }
    }
}

fn drop_atlas(window: &mut Window, image: Arc<RenderImage>) {
    window
        .drop_image(image)
        .expect("dropping an atlas image cannot fail");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spread_scene_unions_both_transformed_pages_before_clipping() {
        use lt_core::{
            geom::Affine,
            pyramid::{Pyramid, TileGrid},
        };
        use lt_raster::source::{Pattern, TestCard};

        let crop = Rect::from_size(20.0, 10.0);
        let source = Arc::new(TestCard::new(
            Pyramid::new(20, 10, TileGrid::DEFAULT),
            Pattern::Scene,
            Duration::ZERO,
        ));
        let scene = Scene::new(
            vec![
                Layer {
                    source: source.clone(),
                    crop,
                    source_to_device: Affine::translate(-2.2, 1.2),
                },
                Layer {
                    source,
                    crop,
                    source_to_device: Affine::translate(18.5, 4.5),
                },
            ],
            Rect::from_size(40.0, 13.0),
            Filter::Bilinear,
            None,
        )
        .unwrap();
        assert_eq!(scene.extent, Rect::new(0.0, 1.0, 39.0, 13.0));
    }

    #[test]
    fn sharper_tiles_of_the_same_view_composite_again_without_restarting_its_rest() {
        use lt_core::{
            geom::Affine,
            pyramid::{Pyramid, TileGrid},
        };
        use lt_raster::source::{Pattern, TestCard};

        let card = || -> Arc<dyn SpriteSource> {
            Arc::new(TestCard::new(
                Pyramid::new(20, 10, TileGrid::DEFAULT),
                Pattern::Scene,
                Duration::ZERO,
            ))
        };
        let page = card();
        let scene = |source: &Arc<dyn SpriteSource>, x: f64| {
            Scene::new(
                vec![Layer {
                    source: source.clone(),
                    crop: Rect::from_size(20.0, 10.0),
                    source_to_device: Affine::translate(x, 0.0),
                }],
                Rect::from_size(40.0, 13.0),
                Filter::Bilinear,
                None,
            )
            .unwrap()
        };
        let sharper = |source: Arc<dyn SpriteSource>| {
            let mut next = scene(&page, 0.0);
            next.refine(0, source);
            next
        };
        let mut compositor = Compositor::default();
        assert_eq!(compositor.replace(scene(&page, 0.0)), Change::Moved);
        assert!(!compositor.at_rest(&scene(&page, 0.0)));
        let (generation, _) = compositor.refinement.start().unwrap();
        assert!(compositor.refinement.finish(generation));
        assert_eq!(compositor.replace(scene(&page, 0.0)), Change::Same);

        // Before the view rests, sharper tiles only update the scene the
        // full-resolution composite will use.
        let snapshot = card();
        assert_eq!(
            compositor.replace(sharper(snapshot.clone())),
            Change::Refined
        );
        assert_eq!(compositor.refinement.start(), None);
        compositor.refinement.settled = true;
        assert!(compositor.at_rest(&scene(&page, 0.0)));
        assert_eq!(
            compositor.refinement.start(),
            Some((generation, Resolution::Full))
        );
        assert!(compositor.refinement.finish(generation));
        assert_eq!(compositor.replace(sharper(snapshot)), Change::Same);
        assert_eq!(compositor.refinement.start(), None);

        // At rest they composite again, still at full resolution, and a
        // response for the earlier snapshot is still the view's.
        assert_eq!(compositor.replace(sharper(card())), Change::Refined);
        assert!(compositor.at_rest(&scene(&page, 0.0)));
        assert_eq!(
            compositor.refinement.start(),
            Some((generation, Resolution::Full))
        );
        assert!(compositor.refinement.finish(generation));

        // A pan, or another page at the same place, starts over.
        assert!(!compositor.at_rest(&scene(&page, 1.0)));
        assert!(!compositor.at_rest(&scene(&card(), 0.0)));
        assert_eq!(compositor.replace(scene(&card(), 0.0)), Change::Moved);
        assert!(!compositor.refinement.settled);
        assert_ne!(compositor.refinement.generation, generation);
    }

    #[test]
    fn refinement_can_only_replace_the_matching_generation() {
        let mut state = Refinement::default();
        state.invalidate();
        let (first, quality) = state.start().unwrap();
        assert_eq!(quality, Resolution::Preview);
        assert!(state.finish(first));
        assert_eq!(state.start(), None);
        state.settled = true;
        assert_eq!(state.start(), Some((first, Resolution::Full)));

        state.invalidate(); // The user turns a page during the full-resolution job.
        assert_eq!(state.start(), None);
        assert!(!state.finish(first));
        let (second, quality) = state.start().unwrap();
        assert_ne!(first, second);
        assert_eq!(quality, Resolution::Preview);
        assert!(state.finish(second));
        state.settled = true;
        assert_eq!(state.start(), Some((second, Resolution::Full)));
        assert!(state.finish(second));
        assert_eq!(state.start(), None);
    }
}
