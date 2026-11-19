//! Per-frame draw plans for the direct tile path.
//!
//! A plan lists the sprites one viewport paints, in paint order, and the
//! tiles it still wants, most urgent first. Every renderer consumes the same
//! plan, so the GPUI painter and the CPU reference agree on what is visible.

use std::collections::BTreeSet;

use crate::geom::{Affine, Rect};
use crate::pyramid::{Pyramid, TileKey, TileRange};

/// What a viewport shows.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct View {
    /// Maps level-0 source pixels to device pixels.
    pub source_to_device: Affine,
    /// The visible device rectangle.
    pub viewport: Rect,
}

impl View {
    /// Level-0 source pixels spanned by one device pixel, on average.
    #[must_use]
    pub fn source_per_device(&self) -> f64 {
        1.0 / self.source_to_device.mean_scale()
    }

    /// Quantises the view so every tile edge of `level` lands on a whole
    /// device pixel: the scale becomes a whole number of device pixels per
    /// tile span and the translation a whole number of pixels, keeping the
    /// viewport centre's source point within one device pixel. GPUI rounds
    /// both destinations and atlas sub-rectangles to whole pixels, so only a
    /// snapped view samples every tile with the same phase as one unsplit
    /// image.
    ///
    /// # Errors
    ///
    /// Returns [`PlanError::NotAxisAligned`] for rotated, sheared or mirrored views.
    pub fn snapped_to_tiles(&self, pyramid: &Pyramid, level: u8) -> Result<Self, PlanError> {
        let (sx, sy) = self
            .source_to_device
            .positive_axis_scale()
            .ok_or(PlanError::NotAxisAligned)?;
        let span = f64::from(pyramid.grid().interior()) * pyramid.level_scale(level);
        let quantise = |scale: f64| (scale * span).round().max(1.0) / span;
        let (qx, qy) = (quantise(sx), quantise(sy));
        let middle = self.viewport.center();
        let anchor = self
            .source_to_device
            .invert()
            .expect("positive axis scales are invertible")
            .apply(middle);
        Ok(Self {
            source_to_device: Affine {
                a: qx,
                d: qy,
                e: (middle.x - qx * anchor.x).round(),
                f: (middle.y - qy * anchor.y).round(),
                ..Affine::IDENTITY
            },
            viewport: self.viewport,
        })
    }

    /// The part of `image` inside the viewport, in source coordinates.
    ///
    /// # Panics
    ///
    /// Panics when the view's map is singular.
    #[must_use]
    pub fn visible_source(&self, image: &Rect) -> Rect {
        self.source_to_device
            .invert()
            .expect("view map must be invertible")
            .map_rect_bounds(&self.viewport)
            .intersect(image)
    }
}

/// Why a draw is in the plan.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Layer {
    /// A resident tile of another level standing in for the missing detail
    /// tile `stands_in_for`.
    Fallback {
        /// The visible detail tile this draw covers for.
        stands_in_for: TileKey,
    },
    /// A resident tile of the selected level.
    Detail,
}

/// One sprite draw.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TileDraw {
    /// The tile to paint.
    pub key: TileKey,
    /// Why it is painted.
    pub layer: Layer,
    /// Device rectangle covered by the tile interior. Edges are snapped to
    /// whole device pixels from one transform, so neighbours share edges.
    pub interior: Rect,
    /// Device rectangle of the whole sprite, interior plus gutters, scaled
    /// consistently with `interior`.
    pub sprite: Rect,
    /// The draw must not paint outside this device rectangle.
    pub clip: Rect,
}

/// Knobs for [`plan_frame`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PlanOptions {
    /// How many levels above the detail level preview tiles come from.
    pub preview_levels: u8,
    /// Device pixels around the viewport whose tiles are prefetched.
    pub prefetch_margin: f64,
}

impl Default for PlanOptions {
    fn default() -> Self {
        Self {
            preview_levels: 2,
            prefetch_margin: 256.0,
        }
    }
}

/// The draws and demands of one frame.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FramePlan {
    /// The detail level.
    pub level: u8,
    /// Draws in paint order: fallbacks first, then detail.
    pub draws: Vec<TileDraw>,
    /// Tiles to fetch, most urgent first: the top level, which keeps a
    /// coarse underlay available everywhere, previews for uncovered areas,
    /// visible detail nearest the viewport centre, then prefetch.
    pub wanted: Vec<TileKey>,
    /// Detail tiles intersecting the viewport.
    pub visible_detail: usize,
    /// Visible detail tiles not yet resident, nearest the viewport centre
    /// first.
    pub missing: Vec<TileKey>,
    /// Visible detail tiles with neither detail nor a fallback.
    pub uncovered_detail: usize,
}

impl FramePlan {
    /// Whether every visible detail tile is drawn at the selected level.
    #[must_use]
    pub fn is_complete(&self) -> bool {
        self.missing.is_empty()
    }
}

/// A view the direct tile path cannot draw.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlanError {
    /// The direct path draws only unrotated, unmirrored scales; other views go
    /// through the compositor.
    NotAxisAligned,
}

/// Plans one frame of `pyramid` at detail `level`.
///
/// # Errors
///
/// Returns [`PlanError::NotAxisAligned`] for rotated, sheared or mirrored views.
pub fn plan_frame(
    pyramid: &Pyramid,
    view: &View,
    level: u8,
    options: PlanOptions,
    is_resident: impl Fn(TileKey) -> bool,
) -> Result<FramePlan, PlanError> {
    let map = view.source_to_device;
    map.positive_axis_scale().ok_or(PlanError::NotAxisAligned)?;
    let visible = view.visible_source(&pyramid.bounds());
    let mut plan = FramePlan {
        level,
        ..FramePlan::default()
    };
    if visible.is_empty() {
        return Ok(plan);
    }

    let device_rect = |key: TileKey| {
        map.map_rect_bounds(&pyramid.tile_source_rect(key))
            .round_edges()
    };
    let centre = view.viewport.center();
    let by_distance = |keys: &mut Vec<TileKey>| {
        keys.sort_by(|&a, &b| {
            let da = distance_squared(device_rect(a).center(), centre);
            let db = distance_squared(device_rect(b).center(), centre);
            da.total_cmp(&db).then(a.cmp(&b))
        });
    };

    let image = map.map_rect_bounds(&pyramid.bounds()).round_edges();
    let detail_clip = view.viewport.intersect(&image);
    let detail = pyramid.tiles_covering(level, &visible);
    let mut fallbacks = Vec::new();
    let mut missing = Vec::new();
    let mut uncovered = BTreeSet::new();
    for key in detail.iter() {
        plan.visible_detail += 1;
        if is_resident(key) {
            plan.draws
                .push(draw(pyramid, &map, key, Layer::Detail, detail_clip));
            continue;
        }
        missing.push(key);
        let clip = device_rect(key).intersect(&view.viewport);
        let layer = Layer::Fallback { stands_in_for: key };
        match fallback_for(pyramid, key, &is_resident) {
            Some(range) => fallbacks.extend(
                range
                    .iter()
                    .map(|ancestor| draw(pyramid, &map, ancestor, layer, clip)),
            ),
            None => {
                uncovered.insert(key);
            }
        }
    }
    plan.uncovered_detail = uncovered.len();
    plan.draws.splice(0..0, fallbacks);

    let preview_level = level
        .saturating_add(options.preview_levels)
        .min(pyramid.top_level());
    let mut previews: Vec<TileKey> = if preview_level == level {
        Vec::new()
    } else {
        uncovered
            .iter()
            .flat_map(|&key| {
                pyramid
                    .tiles_covering(preview_level, &pyramid.tile_source_rect(key))
                    .iter()
                    .collect::<Vec<_>>()
            })
            .filter(|&key| !is_resident(key))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    };
    by_distance(&mut previews);
    by_distance(&mut missing);

    let inverse = map.invert().expect("axis scale is invertible");
    let margin_source = inverse
        .map_rect_bounds(&view.viewport.inflate(options.prefetch_margin))
        .intersect(&pyramid.bounds());
    let mut prefetch: Vec<TileKey> = pyramid
        .tiles_covering(level, &margin_source)
        .iter()
        .filter(|key| !contains(&detail, *key) && !is_resident(*key))
        .collect();
    by_distance(&mut prefetch);

    let top = pyramid.tiles_covering(pyramid.top_level(), &pyramid.bounds());
    let mut seen = BTreeSet::new();
    plan.wanted = top
        .iter()
        .filter(|&key| !is_resident(key))
        .chain(previews)
        .chain(missing.iter().copied())
        .chain(prefetch)
        .filter(|&key| seen.insert(key))
        .collect();
    plan.missing = missing;
    Ok(plan)
}

fn contains(range: &TileRange, key: TileKey) -> bool {
    key.level == range.level && range.cols.contains(&key.col) && range.rows.contains(&key.row)
}

fn distance_squared(a: crate::geom::Point, b: crate::geom::Point) -> f64 {
    (a.x - b.x).powi(2) + (a.y - b.y).powi(2)
}

/// The resident tiles that fully stand in for a missing tile: the next finer
/// level first, so a zoom-out keeps showing the old detail, then coarser
/// levels from nearest to coarsest.
fn fallback_for(
    pyramid: &Pyramid,
    missing: TileKey,
    is_resident: &impl Fn(TileKey) -> bool,
) -> Option<TileRange> {
    let area = pyramid.tile_source_rect(missing);
    let finer = missing.level.checked_sub(1);
    let coarser = (missing.level + 1)..=pyramid.top_level();
    finer
        .into_iter()
        .chain(coarser)
        .map(|level| pyramid.tiles_covering(level, &area))
        .find(|range| range.iter().all(is_resident))
}

fn draw(pyramid: &Pyramid, map: &Affine, key: TileKey, layer: Layer, clip: Rect) -> TileDraw {
    // Map the whole footprint so texels keep their scale; the clip trims any
    // overhang past the image edge.
    let interior = map
        .map_rect_bounds(&pyramid.tile_footprint(key))
        .round_edges();
    let span = f64::from(pyramid.grid().interior());
    let gutter = f64::from(pyramid.grid().gutter());
    let gx = gutter * interior.width() / span;
    let gy = gutter * interior.height() / span;
    TileDraw {
        key,
        layer,
        interior,
        sprite: Rect::new(
            interior.min.x - gx,
            interior.min.y - gy,
            interior.max.x + gx,
            interior.max.y + gy,
        ),
        clip,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;
    use crate::geom::{Point, floor_clamped};
    use crate::pyramid::TileGrid;

    fn fit_view(pyramid: &Pyramid, scale: f64, origin: (f64, f64)) -> View {
        let _ = pyramid;
        View {
            source_to_device: Affine::scale(scale, scale)
                .then(Affine::translate(origin.0, origin.1)),
            viewport: Rect::from_size(2560.0, 1440.0),
        }
    }

    #[test]
    fn rotated_views_are_refused() {
        let pyramid = Pyramid::new(1000, 1000, TileGrid::DEFAULT);
        let view = View {
            source_to_device: Affine::rotate(0.1),
            viewport: Rect::from_size(100.0, 100.0),
        };
        assert_eq!(
            plan_frame(&pyramid, &view, 0, PlanOptions::default(), |_| true),
            Err(PlanError::NotAxisAligned)
        );
    }

    #[test]
    fn an_offscreen_image_plans_nothing() {
        let pyramid = Pyramid::new(1000, 1000, TileGrid::DEFAULT);
        let plan = plan_frame(
            &pyramid,
            &fit_view(&pyramid, 1.0, (5000.0, 0.0)),
            0,
            PlanOptions::default(),
            |_| false,
        )
        .expect("axis aligned");
        assert!(plan.draws.is_empty() && plan.wanted.is_empty() && plan.is_complete());
    }

    #[test]
    fn resident_detail_tiles_tile_the_viewport_without_gaps_or_overlap() {
        let pyramid = Pyramid::new(24_000, 16_000, TileGrid::DEFAULT);
        for scale in [1.0, 0.8, 0.6667, 0.5, 1.25 * 0.73] {
            let view = fit_view(&pyramid, scale, (-1234.37, -987.61));
            let level = pyramid.select_level(view.source_per_device(), None, 0.0);
            let plan = plan_frame(&pyramid, &view, level, PlanOptions::default(), |_| true)
                .expect("axis aligned");
            assert!(plan.is_complete());
            assert_eq!(plan.draws.len(), plan.visible_detail);
            let mut coverage = vec![0u8; 2560 * 1440];
            for draw in &plan.draws {
                assert_eq!(draw.layer, Layer::Detail);
                assert_eq!(draw.interior, draw.interior.round_edges());
                let visible = draw.interior.intersect(&draw.clip);
                let columns =
                    floor_clamped(visible.min.x, 2560)..floor_clamped(visible.max.x, 2560);
                for y in floor_clamped(visible.min.y, 1440)..floor_clamped(visible.max.y, 1440) {
                    for x in columns.clone() {
                        coverage[(y * 2560 + x) as usize] += 1;
                    }
                }
            }
            assert!(
                coverage.iter().all(|&n| n == 1),
                "gap or overlap at {scale}"
            );
        }
    }

    #[test]
    fn sprite_rects_extend_the_interior_by_the_scaled_gutter() {
        let pyramid = Pyramid::new(2000, 2000, TileGrid::new(500, 2));
        let view = fit_view(&pyramid, 1.5, (0.0, 0.0));
        let plan =
            plan_frame(&pyramid, &view, 0, PlanOptions::default(), |_| true).expect("axis aligned");
        let first = plan.draws.first().expect("a draw");
        assert_eq!(first.interior, Rect::new(0.0, 0.0, 750.0, 750.0));
        assert_eq!(first.sprite, Rect::new(-3.0, -3.0, 753.0, 753.0));
    }

    #[test]
    fn missing_detail_falls_back_to_resident_coarser_tiles_clipped_to_the_gap() {
        let pyramid = Pyramid::new(4000, 4000, TileGrid::new(500, 1));
        let view = View {
            source_to_device: Affine::IDENTITY,
            viewport: Rect::from_size(1000.0, 1000.0),
        };
        let gap = TileKey {
            level: 0,
            col: 1,
            row: 1,
        };
        let plan = plan_frame(&pyramid, &view, 0, PlanOptions::default(), |key| key != gap)
            .expect("axis aligned");
        assert_eq!(plan.missing, [gap]);
        assert_eq!(plan.uncovered_detail, 0);
        let fallback = plan.draws.first().expect("fallback first");
        assert_eq!(fallback.layer, Layer::Fallback { stands_in_for: gap });
        assert_eq!(
            fallback.key,
            TileKey {
                level: 1,
                col: 0,
                row: 0
            }
        );
        assert_eq!(fallback.clip, Rect::new(500.0, 500.0, 1000.0, 1000.0));
        assert!(plan.draws[1..].iter().all(|d| d.layer == Layer::Detail));
        assert_eq!(plan.wanted.first(), Some(&gap));
    }

    #[test]
    fn a_zoom_out_keeps_painting_resident_finer_detail() {
        let pyramid = Pyramid::new(4000, 4000, TileGrid::new(500, 1));
        let view = View {
            source_to_device: Affine::scale(0.5, 0.5),
            viewport: Rect::from_size(1000.0, 1000.0),
        };
        let plan = plan_frame(&pyramid, &view, 1, PlanOptions::default(), |key| {
            key.level == 0
        })
        .expect("axis aligned");
        assert_eq!(plan.uncovered_detail, 0);
        let first = plan.draws.first().expect("draws");
        assert_eq!(first.key.level, 0);
        assert!(matches!(first.layer, Layer::Fallback { .. }));
    }

    #[test]
    fn an_empty_cache_asks_for_previews_before_centre_out_detail() {
        let pyramid = Pyramid::new(24_000, 16_000, TileGrid::DEFAULT);
        let view = fit_view(&pyramid, 0.5, (-3000.0, -2000.0));
        let level = pyramid.select_level(view.source_per_device(), None, 0.0);
        assert_eq!(level, 1);
        let plan = plan_frame(&pyramid, &view, level, PlanOptions::default(), |_| false)
            .expect("axis aligned");
        assert_eq!(plan.uncovered_detail, plan.visible_detail);
        // The single top-level tile comes first, so a coarse underlay is
        // always on its way.
        assert_eq!(
            plan.wanted[0],
            TileKey {
                level: 6,
                col: 0,
                row: 0
            }
        );
        let previews: Vec<_> = plan.wanted[1..]
            .iter()
            .take_while(|k| k.level == 3)
            .collect();
        assert!(!previews.is_empty());
        let detail = &plan.wanted[1 + previews.len()..1 + previews.len() + plan.missing.len()];
        assert_eq!(detail, plan.missing.as_slice());
        assert!(detail.iter().all(|k| k.level == 1));
        let centre = view.viewport.center();
        let distance = |k: &TileKey| {
            let r = view
                .source_to_device
                .map_rect_bounds(&pyramid.tile_source_rect(*k))
                .round_edges();
            distance_squared(r.center(), centre)
        };
        assert!(
            detail
                .windows(2)
                .all(|w| distance(&w[0]) <= distance(&w[1]))
        );
        let prefetch = &plan.wanted[1 + previews.len() + plan.missing.len()..];
        assert!(!prefetch.is_empty());
        assert!(prefetch.iter().all(|k| k.level == 1));
        let unique: HashSet<_> = plan.wanted.iter().collect();
        assert_eq!(unique.len(), plan.wanted.len());
    }

    #[test]
    fn the_top_level_needs_no_separate_preview() {
        let pyramid = Pyramid::new(400, 300, TileGrid::DEFAULT);
        let view = fit_view(&pyramid, 1.0, (0.0, 0.0));
        let plan = plan_frame(&pyramid, &view, 0, PlanOptions::default(), |_| false)
            .expect("axis aligned");
        assert_eq!(
            plan.wanted,
            [TileKey {
                level: 0,
                col: 0,
                row: 0
            }]
        );
        assert_eq!(plan.uncovered_detail, 1);
    }

    #[test]
    fn snapped_views_put_every_tile_edge_on_a_device_pixel() {
        let pyramid = Pyramid::new(24_000, 16_000, TileGrid::DEFAULT);
        for (scale, origin) in [
            (0.37, (-1234.37, -987.61)),
            (1.25, (-77.7, 12.2)),
            (1.5, (3.3, 4.4)),
            (0.8, (0.5, 0.5)),
        ] {
            let view = fit_view(&pyramid, scale, origin);
            let level = pyramid.select_level(view.source_per_device(), None, 0.0);
            let snapped = view
                .snapped_to_tiles(&pyramid, level)
                .expect("axis aligned");
            let map = snapped.source_to_device;
            let span = 510.0 * pyramid.level_scale(level);
            assert!(
                ((map.a - scale) * span).abs() <= 0.5 + 1e-9,
                "scale moved by more than half a pixel per tile"
            );
            let centre = view.viewport.center();
            let before = view.source_to_device.invert().unwrap().apply(centre);
            let after = map.invert().unwrap().apply(centre);
            assert!(
                (before.x - after.x).abs() * map.a <= 1.0
                    && (before.y - after.y).abs() * map.d <= 1.0
            );
            for edge in 0..10 {
                let device = map.apply(Point::new(f64::from(edge) * span, f64::from(edge) * span));
                assert!(
                    (device.x - device.x.round()).abs() < 1e-6,
                    "{scale}: x edge {edge} at {}",
                    device.x
                );
                assert!(
                    (device.y - device.y.round()).abs() < 1e-6,
                    "{scale}: y edge {edge} at {}",
                    device.y
                );
            }
            let plan =
                plan_frame(&pyramid, &snapped, level, PlanOptions::default(), |_| true).unwrap();
            let exact = |r: Rect| map.map_rect_bounds(&r);
            for draw in plan.draws {
                let unsnapped = exact(pyramid.tile_footprint(draw.key));
                assert!((unsnapped.min.x - draw.interior.min.x).abs() < 1e-6);
                assert!((unsnapped.max.y - draw.interior.max.y).abs() < 1e-6);
            }
        }
        let rotated = View {
            source_to_device: Affine::rotate(0.2),
            viewport: Rect::from_size(10.0, 10.0),
        };
        assert_eq!(
            rotated.snapped_to_tiles(&pyramid, 0),
            Err(PlanError::NotAxisAligned)
        );
    }

    #[test]
    fn overhanging_last_tiles_are_clipped_to_the_image() {
        let pyramid = Pyramid::new(1001, 1001, TileGrid::new(250, 1));
        let view = View {
            source_to_device: Affine::scale(0.25, 0.25),
            viewport: Rect::from_size(400.0, 400.0),
        };
        // Level 3 is 126×126 at 8 source pixels each: one tile, 1008 source px wide.
        let plan = plan_frame(&pyramid, &view, 3, PlanOptions::default(), |_| true).unwrap();
        assert_eq!(plan.draws.len(), 1);
        let draw = plan.draws.first().expect("one tile");
        // The sprite is a whole span (250 level px · 8 · 0.25 = 500 device px).
        assert_eq!(draw.interior, Rect::new(0.0, 0.0, 500.0, 500.0));
        assert_eq!(
            draw.clip,
            Rect::new(0.0, 0.0, 250.0, 250.0),
            "the image is 1001 · 0.25 = 250.25 px wide"
        );
    }

    #[test]
    fn partial_edge_tiles_keep_the_span_and_whole_pixel_edges_when_snapped() {
        // 24000 is not a multiple of 510, so column 47 and row 31 are partial.
        let pyramid = Pyramid::new(24_000, 16_000, TileGrid::DEFAULT);
        let view = View {
            source_to_device: Affine::scale(1.25, 1.25).then(Affine::translate(
                -(24_000.0 * 1.25) + 1700.3,
                -(16_000.0 * 1.25) + 900.7,
            )),
            viewport: Rect::from_size(2560.0, 1440.0),
        };
        let snapped = view.snapped_to_tiles(&pyramid, 0).expect("axis aligned");
        let plan = plan_frame(&pyramid, &snapped, 0, PlanOptions::default(), |_| true)
            .expect("axis aligned");
        let span = 510.0 * snapped.source_to_device.a;
        assert!(
            plan.draws
                .iter()
                .any(|d| d.key.col == 47 && d.key.row == 31),
            "the corner tile is visible"
        );
        for draw in &plan.draws {
            for edge in [
                draw.interior.min.x,
                draw.interior.max.x,
                draw.interior.min.y,
                draw.interior.max.y,
            ] {
                assert!(
                    (edge - edge.round()).abs() < 1e-9,
                    "{:?} has a fractional edge",
                    draw.key
                );
            }
            assert!(
                (draw.interior.width() - span).abs() < 1e-9,
                "{:?} is stretched",
                draw.key
            );
            assert!(
                (draw.interior.height() - span).abs() < 1e-9,
                "{:?} is stretched",
                draw.key
            );
        }
        let image = snapped
            .source_to_device
            .map_rect_bounds(&pyramid.bounds())
            .round_edges();
        assert!(
            plan.draws
                .iter()
                .all(|d| d.clip.max.x <= image.max.x && d.clip.max.y <= image.max.y)
        );
    }

    #[test]
    fn the_resident_top_tile_covers_every_gap_at_any_zoom() {
        let pyramid = Pyramid::new(24_000, 16_000, TileGrid::DEFAULT);
        let top = TileKey {
            level: pyramid.top_level(),
            col: 0,
            row: 0,
        };
        for scale in [0.09, 0.3, 1.0, 2.5] {
            let view = fit_view(&pyramid, scale, (-1000.0, -700.0));
            let level = pyramid.select_level(view.source_per_device(), None, 0.0);
            let plan = plan_frame(&pyramid, &view, level, PlanOptions::default(), |key| {
                key == top
            })
            .expect("axis aligned");
            assert_eq!(plan.uncovered_detail, 0, "a gap at {scale}");
            assert!(!plan.wanted.contains(&top));
        }
    }
}
