//! Deterministic CPU rasterizer.
//!
//! The confined worker draws with this path. A wgpu device has no `ioctl` on
//! the codec seccomp list, so a GPU submit after confinement falls back here.
//! The same camera and the same lambert term feed the GPU shader, which is
//! why a shaded-pixel count can be compared across the two.

use lt_format_api::SceneTick;
use lt_format_api::scene::{MAX_SCENE_EDGE, scene_viewport_fits};

use crate::math::{self, Mat4};
use crate::parse::Scene;

/// Background stored in the still preview (RGBA) and the stream (BGRA).
pub const BACKGROUND: [u8; 3] = [32, 34, 40];

// At maximum zoom the nearest point on the bounding sphere still has
// positive depth beyond the near plane (distance is 1.12 times the radius).
const MAX_ZOOM_IN: i32 = 600;

const LIGHT: [f32; 3] = [0.35, 0.8, 0.45];

/// Orbit camera. Angles are radians. Zoom and pan use the tick's units and
/// accumulate across ticks until `reset`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Camera {
    /// Radians around Y. Zero looks from +Z.
    pub yaw: f32,
    /// Radians above the XZ plane.
    pub pitch: f32,
    /// Accumulated zoom thousandths. Positive moves closer.
    pub zoom: i32,
    /// Accumulated horizontal pan, thousandths of the scene radius.
    pub pan_x: i32,
    /// Accumulated vertical pan, thousandths of the scene radius.
    pub pan_y: i32,
}

impl Camera {
    /// The framing used for a still preview and after a camera reset.
    #[must_use]
    pub const fn framed() -> Self {
        Self {
            yaw: 0.6,
            pitch: 0.4,
            zoom: 0,
            pan_x: 0,
            pan_y: 0,
        }
    }

    /// Applies one host tick. `reset` restores the framing first.
    pub fn apply(&mut self, tick: SceneTick) {
        if tick.reset {
            *self = Self::framed();
        }
        let millidegree = std::f32::consts::PI / 180_000.0;
        self.yaw =
            (self.yaw + tick.orbit_yaw as f32 * millidegree).rem_euclid(std::f32::consts::TAU);
        self.pitch = (self.pitch + tick.orbit_pitch as f32 * millidegree).clamp(-1.2, 1.2);
        self.zoom = self.zoom.saturating_add(tick.zoom).clamp(-800, MAX_ZOOM_IN);
        self.pan_x = self.pan_x.saturating_add(tick.pan_x).clamp(-4_000, 4_000);
        self.pan_y = self.pan_y.saturating_add(tick.pan_y).clamp(-4_000, 4_000);
    }
}

/// View, projection and the world-space centre the camera frames.
pub struct FrameCamera {
    pub mvp: Mat4,
    pub light: [f32; 3],
}

pub fn frame_camera(scene: &Scene, camera: &Camera, width: u32, height: u32) -> FrameCamera {
    let (center, radius) = scene.center_radius();
    let factor = 1.0 - camera.zoom.clamp(-800, MAX_ZOOM_IN) as f32 / 1000.0;
    let distance = radius * 2.8 * factor;
    let (sp, cp) = camera.pitch.sin_cos();
    let (sy, cy) = camera.yaw.sin_cos();
    let offset = [cp * sy, sp, cp * cy];
    let eye = math::add(center, math::scale(offset, distance));
    let view = math::look_at(eye, center, [0.0, 1.0, 0.0]);
    let right = math::right_axis(&view);
    let up = math::cross(offset, right);
    let slide = math::add(
        math::scale(right, camera.pan_x as f32 / 1000.0 * radius),
        math::scale(up, camera.pan_y as f32 / 1000.0 * radius),
    );
    let eye = math::add(eye, slide);
    let target = math::add(center, slide);
    let view = math::look_at(eye, target, [0.0, 1.0, 0.0]);
    let aspect = width as f32 / height.max(1) as f32;
    let projection = math::perspective(45.0_f32.to_radians(), aspect, radius * 0.05, radius * 40.0);
    FrameCamera {
        mvp: math::mul(&projection, &view),
        light: math::normalize(LIGHT),
    }
}

/// The most work one view may take: 64 layers of a full 512² view.
///
/// A draw visits, on each row a triangle spans, the pixels between its edges
/// plus a pixel either side, and pays one more for setting the row up.
/// [`raster_work`] counts that before anything is drawn, and the renderer
/// refuses a view past this budget: a few thousand stacked screen-filling
/// triangles would otherwise hold the worker for many seconds. A closed mesh
/// covers each pixel a few times over, front and back, and thin slivers cost
/// their area plus their rows, so real models stay far below 64 layers.
pub const MAX_RASTER_WORK: u64 = 64 * (MAX_SCENE_EDGE as u64) * (MAX_SCENE_EDGE as u64);

/// The work [`render`] would do for this view: for every row of every drawn
/// triangle, one for the row and one per pixel it tests.
#[must_use]
pub fn raster_work(scene: &Scene, camera: &Camera, width: u32, height: u32) -> u64 {
    if !scene_viewport_fits(width, height) || scene.triangles.is_empty() {
        return 0;
    }
    let framed = frame_camera(scene, camera, width, height);
    scene
        .triangles
        .iter()
        .filter_map(|triangle| project(triangle, &framed, width, height))
        .map(|projected| projected.work())
        .sum()
}

/// Rasterizes `scene` into tightly packed RGBA or BGRA bytes.
#[must_use]
pub fn render(scene: &Scene, camera: &Camera, width: u32, height: u32, bgra: bool) -> Vec<u8> {
    if !scene_viewport_fits(width, height) {
        return Vec::new();
    }
    let pixels = width as usize * height as usize;
    let mut image = vec![0_u8; pixels * 4];
    fill_background(&mut image, bgra);
    if scene.triangles.is_empty() {
        return image;
    }
    let framed = frame_camera(scene, camera, width, height);
    let mut depth = vec![0.0_f32; pixels];
    for triangle in &scene.triangles {
        if let Some(projected) = project(triangle, &framed, width, height) {
            let color = shade(triangle.color, triangle.normal, framed.light);
            draw(&mut image, &mut depth, width, bgra, color, &projected);
        }
    }
    image
}

fn fill_background(image: &mut [u8], bgra: bool) {
    let pixel = if bgra {
        [BACKGROUND[2], BACKGROUND[1], BACKGROUND[0], 255]
    } else {
        [BACKGROUND[0], BACKGROUND[1], BACKGROUND[2], 255]
    };
    for chunk in image.as_chunks_mut::<4>().0 {
        *chunk = pixel;
    }
}

/// A triangle in screen space, wound so its inside is positive, with its
/// clamped pixel bounds.
struct Projected {
    screen: [[f32; 2]; 3],
    inv_w: [f32; 3],
    area: f32,
    bounds: (u32, u32, u32, u32),
}

impl Projected {
    /// Winds `screen` so its inside is positive, or `None` without area.
    fn new(screen: [[f32; 2]; 3], inv_w: [f32; 3], width: u32, height: u32) -> Option<Self> {
        let area = edge(screen[0], screen[1], screen[2]);
        if area.abs() < 1.0e-4 {
            return None;
        }
        // Flip so the positive side is inside. Faces are drawn from both sides.
        let (screen, inv_w, area) = if area < 0.0 {
            (
                [screen[0], screen[2], screen[1]],
                [inv_w[0], inv_w[2], inv_w[1]],
                -area,
            )
        } else {
            (screen, inv_w, area)
        };
        Some(Self {
            screen,
            inv_w,
            area,
            bounds: bounds(&screen, width, height),
        })
    }

    /// The edge functions at a pixel centre: all three are non-negative inside.
    fn weights(&self, point: [f32; 2]) -> [f32; 3] {
        let [a, b, c] = self.screen;
        [edge(b, c, point), edge(c, a, point), edge(a, b, point)]
    }

    /// The columns of row `y` to test: those whose centres the three edges
    /// allow, widened by a pixel either side so rounding in the solve never
    /// drops a pixel the exact test keeps. Empty when the row misses.
    fn span(&self, y: u32) -> std::ops::Range<u32> {
        let (min_x, max_x, _, _) = self.bounds;
        let row = y as f32 + 0.5;
        let (mut low, mut high) = (f32::NEG_INFINITY, f32::INFINITY);
        let [a, b, c] = self.screen;
        for (from, to) in [(b, c), (c, a), (a, b)] {
            // edge(from, to, [x, row]) = slope * x - offset, linear in x.
            let slope = to[1] - from[1];
            let offset = slope * from[0] + (row - from[1]) * (to[0] - from[0]);
            if slope > 0.0 {
                low = low.max(offset / slope);
            } else if slope < 0.0 {
                high = high.min(offset / slope);
            } else if offset > 0.0 {
                return min_x..min_x;
            }
        }
        // A centre at `x + 0.5` lies in [low, high]. `max` and `min` skip a
        // NaN quotient, and the projected corners are finite, so both bounds
        // are numbers or infinities that the clamp brings into the bounds.
        let column = |centre: f32| (centre - 0.5).clamp(min_x as f32, max_x as f32);
        // Both are clamped to `min_x..=max_x`, which is within a 512 view.
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let (first, last) = (column(low).ceil() as u32, column(high).floor() as u32);
        let start = first.saturating_sub(1).max(min_x);
        let end = last.saturating_add(2).min(max_x);
        start..end.max(start)
    }

    /// One for each row of the bounds and one for each pixel its span tests.
    fn work(&self) -> u64 {
        let (_, _, min_y, max_y) = self.bounds;
        (min_y..max_y)
            .map(|y| {
                let span = self.span(y);
                1 + u64::from(span.end - span.start)
            })
            .sum()
    }
}

/// Projects a triangle, or `None` when it is behind the camera or has no area.
fn project(
    triangle: &crate::parse::Triangle,
    framed: &FrameCamera,
    width: u32,
    height: u32,
) -> Option<Projected> {
    let mut screen = [[0.0_f32; 2]; 3];
    let mut inv_w = [0.0_f32; 3];
    for (index, position) in triangle.position.iter().enumerate() {
        let clip = math::transform_point(&framed.mvp, *position);
        if clip[3] <= 1.0e-4 {
            return None;
        }
        let inverse = 1.0 / clip[3];
        inv_w[index] = inverse;
        screen[index] = [
            (clip[0] * inverse * 0.5 + 0.5) * width as f32,
            (0.5 - clip[1] * inverse * 0.5) * height as f32,
        ];
    }
    Projected::new(screen, inv_w, width, height)
}

fn draw(
    image: &mut [u8],
    depth: &mut [f32],
    width: u32,
    bgra: bool,
    color: [u8; 3],
    projected: &Projected,
) {
    let (_, _, min_y, max_y) = projected.bounds;
    for y in min_y..max_y {
        for x in projected.span(y) {
            let point = [x as f32 + 0.5, y as f32 + 0.5];
            let [w0, w1, w2] = projected.weights(point);
            if w0 < 0.0 || w1 < 0.0 || w2 < 0.0 {
                continue;
            }
            let inv_w = projected.inv_w;
            let closer = (w0 * inv_w[0] + w1 * inv_w[1] + w2 * inv_w[2]) / projected.area;
            let index = y as usize * width as usize + x as usize;
            if closer <= depth[index] {
                continue;
            }
            depth[index] = closer;
            let start = index * 4;
            let pixel = if bgra {
                [color[2], color[1], color[0], 255]
            } else {
                [color[0], color[1], color[2], 255]
            };
            image[start..start + 4].copy_from_slice(&pixel);
        }
    }
}

fn shade(color: [u8; 3], normal: [f32; 3], light: [f32; 3]) -> [u8; 3] {
    let lambert = 0.28 + 0.72 * math::dot(normal, light).abs();
    let channel = |value: u8| -> u8 {
        let shaded = (f32::from(value) * lambert).round().clamp(0.0, 255.0);
        // `shaded` is in 0..=255, which is exactly representable and fits a byte.
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        {
            shaded as u8
        }
    };
    [channel(color[0]), channel(color[1]), channel(color[2])]
}

fn edge(from: [f32; 2], to: [f32; 2], point: [f32; 2]) -> f32 {
    (point[0] - from[0]) * (to[1] - from[1]) - (point[1] - from[1]) * (to[0] - from[0])
}

fn bounds(screen: &[[f32; 2]; 3], width: u32, height: u32) -> (u32, u32, u32, u32) {
    let mut min_x = width;
    let mut max_x = 0;
    let mut min_y = height;
    let mut max_y = 0;
    for point in screen {
        // The viewport is at most 512, so the conversion is exact.
        #[allow(clippy::cast_precision_loss)]
        let (limit_x, limit_y) = (width as f32, height as f32);
        let x = point[0].floor().clamp(0.0, limit_x);
        let y = point[1].floor().clamp(0.0, limit_y);
        // The viewport is at most 512, so these coordinates fit u32 exactly.
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let (x, y) = (x as u32, y as u32);
        min_x = min_x.min(x);
        max_x = max_x.max(x.saturating_add(1).min(width));
        min_y = min_y.min(y);
        max_y = max_y.max(y.saturating_add(1).min(height));
    }
    (min_x, max_x, min_y, max_y)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse::Triangle;

    #[test]
    fn maximum_zoom_and_pan_keep_geometry_beyond_the_near_plane() {
        let scene = crate::parse::parse(&crate::fixture::cube_glb(), |_| unreachable!()).unwrap();
        let mut camera = Camera::framed();
        for _ in 0..3 {
            camera.apply(SceneTick {
                orbit_pitch: 180_000,
                pan_y: -4_000,
                zoom: 350,
                ..SceneTick::default()
            });
        }
        let frame = frame_camera(&scene, &camera, 64, 64);
        for point in scene
            .triangles
            .iter()
            .flat_map(|triangle| triangle.position)
        {
            let [_, _, z, w] = math::transform_point(&frame.mvp, point);
            assert!(w > 0.0 && z >= 0.0, "near plane intersects {point:?}");
        }
    }

    #[test]
    fn raster_work_counts_the_pixels_a_draw_tests() {
        let cube = crate::parse::parse(&crate::fixture::cube_glb(), |_| unreachable!()).unwrap();
        let camera = Camera::framed();
        let work = raster_work(&cube, &camera, 64, 64);
        // Twelve triangles, each bounded by the 64² view.
        assert!(work > 64 && work <= 12 * 64 * 64, "{work}");
        assert_eq!(raster_work(&cube, &camera, 0, 64), 0);
        let empty = Scene {
            triangles: Vec::new(),
            bounds: lt_format_api::SceneBounds::default(),
        };
        assert_eq!(raster_work(&empty, &camera, 64, 64), 0);
    }

    #[test]
    fn a_view_past_the_work_budget_is_refused_before_it_is_drawn() {
        let one = crate::parse::parse(&crate::fixture::stacked_triangle_glb(1), |_| unreachable!())
            .unwrap();
        let camera = Camera::framed();
        let edge = MAX_SCENE_EDGE;
        let layer = raster_work(&one, &camera, edge, edge);
        // The triangle covers about a seventh of the view.
        assert!(layer > u64::from(edge) * u64::from(edge) / 10, "{layer}");
        let fits = usize::try_from(MAX_RASTER_WORK / layer).unwrap();
        let mut renderer = crate::gpu::Renderer::cpu();
        let under = crate::parse::parse(
            &crate::fixture::stacked_triangle_glb(fits),
            |_| unreachable!(),
        )
        .unwrap();
        assert!(raster_work(&under, &camera, edge, edge) <= MAX_RASTER_WORK);
        assert_eq!(
            renderer.render(&under, &camera, edge, edge, false).unwrap(),
            render(&one, &camera, edge, edge, false),
            "drawing one triangle again changes nothing"
        );
        let over = crate::parse::parse(
            &crate::fixture::stacked_triangle_glb(fits + 1),
            |_| unreachable!(),
        )
        .unwrap();
        assert_eq!(
            renderer.render(&over, &camera, edge, edge, false),
            Err(lt_format_api::ProviderError::LimitExceeded(
                lt_format_api::Limit::Deadline
            ))
        );
        // A smaller view of the same scene tests fewer pixels and fits.
        assert!(renderer.render(&over, &camera, 64, 64, false).is_ok());
    }

    /// Screen-space triangles of every awkward shape: large, tiny, thin in
    /// each direction, with level edges, partly or wholly outside the view,
    /// and with corners on pixel centres and edges.
    fn awkward_triangles(edge: f32) -> Vec<[[f32; 2]; 3]> {
        let mut triangles = vec![
            [[10.0, 10.0], [500.0, 40.0], [200.0, 480.0]],
            [[0.5, 0.5], [3.5, 0.5], [0.5, 3.5]],
            [[100.0, 100.0], [101.0, 100.2], [100.3, 101.0]],
            [[0.0, 0.0], [edge, 0.0], [edge, edge]],
            [[-300.0, 200.0], [700.0, 250.0], [256.0, 900.0]],
            [[600.0, 600.0], [700.0, 600.0], [650.0, 700.0]],
            [[20.0, 30.0], [490.0, 31.0], [20.0, 32.0]],
            [[30.0, 20.0], [31.0, 490.0], [32.0, 20.0]],
            [[5.0, 5.0], [507.0, 506.0], [6.0, 7.0]],
            // A level bottom edge between pixel centres: its last row misses.
            [[10.0, 50.2], [100.0, 50.2], [50.0, 5.0]],
        ];
        triangles.extend(fan(edge, 64));
        triangles
    }

    /// A disc of radius 250 around the view's centre as a fan of `slivers`
    /// triangles: a cylinder cap as a CAD tool exports it.
    fn fan(edge: f32, slivers: u16) -> Vec<[[f32; 2]; 3]> {
        let centre = edge / 2.0;
        let rim = |step: u16| {
            let angle = f32::from(step) * std::f32::consts::TAU / f32::from(slivers);
            [centre + 250.0 * angle.cos(), centre + 250.0 * angle.sin()]
        };
        (0..slivers)
            .map(|step| [[centre, centre], rim(step), rim(step + 1)])
            .collect()
    }

    #[test]
    fn a_rows_span_keeps_every_pixel_its_edges_allow_and_little_more() {
        let edge = MAX_SCENE_EDGE;
        for screen in awkward_triangles(edge as f32) {
            for winding in [screen, [screen[0], screen[2], screen[1]]] {
                let Some(projected) = Projected::new(winding, [1.0; 3], edge, edge) else {
                    panic!("{winding:?} has area");
                };
                let (min_x, max_x, min_y, max_y) = projected.bounds;
                for y in min_y..max_y {
                    let span = projected.span(y);
                    let inside: Vec<u32> = (min_x..max_x)
                        .filter(|&x| {
                            let point = [x as f32 + 0.5, y as f32 + 0.5];
                            projected.weights(point).iter().all(|&w| w >= 0.0)
                        })
                        .collect();
                    assert!(
                        inside.iter().all(|x| span.contains(x)),
                        "{winding:?} row {y}: {inside:?} outside {span:?}"
                    );
                    let slack = (span.end - span.start)
                        .saturating_sub(u32::try_from(inside.len()).unwrap());
                    assert!(slack <= 3, "{winding:?} row {y}: {span:?} for {inside:?}");
                }
            }
        }
    }

    #[test]
    fn a_fan_of_slivers_costs_its_area_and_rows_not_its_boxes() {
        let edge = MAX_SCENE_EDGE;
        let disc: Vec<Projected> = fan(edge as f32, 256)
            .into_iter()
            .map(|screen| Projected::new(screen, [1.0; 3], edge, edge).unwrap())
            .collect();
        let layer = u64::from(edge) * u64::from(edge);
        let boxes: u64 = disc
            .iter()
            .map(|projected| {
                let (min_x, max_x, min_y, max_y) = projected.bounds;
                u64::from(max_x - min_x) * u64::from(max_y - min_y)
            })
            .sum();
        let work: u64 = disc.iter().map(Projected::work).sum();
        // The disc covers three quarters of the view; its slivers' boxes
        // would have charged it about nineteen layers.
        assert!(boxes > 16 * layer, "{boxes}");
        assert!(work < 2 * layer, "{work}");
    }

    #[test]
    fn empty_and_zero_viewport_renders_cleanly() {
        let empty = Scene {
            triangles: Vec::new(),
            bounds: lt_format_api::SceneBounds::default(),
        };
        let cam = Camera::framed();
        assert!(render(&empty, &cam, 0, 8, false).is_empty());
        let bg = render(&empty, &cam, 4, 4, false);
        assert_eq!(bg.len(), 64);
        assert!(
            bg.as_chunks::<4>()
                .0
                .iter()
                .all(|px| *px == [BACKGROUND[0], BACKGROUND[1], BACKGROUND[2], 255])
        );
    }

    #[test]
    fn degenerate_and_behind_camera_triangles_do_not_panic() {
        let scene = Scene {
            triangles: vec![
                Triangle {
                    position: [[0.0, 0.0, 0.0], [0.0, 0.0, 0.0], [0.0, 0.0, 0.0]],
                    normal: [0.0, 0.0, 1.0],
                    color: [255, 0, 0],
                },
                Triangle {
                    position: [[0.0, 0.0, 100.0], [1.0, 0.0, 100.0], [0.0, 1.0, 100.0]],
                    normal: [0.0, 0.0, 1.0],
                    color: [0, 255, 0],
                },
            ],
            bounds: lt_format_api::SceneBounds::default(),
        };
        let mut cam = Camera::framed();
        cam.apply(SceneTick {
            orbit_pitch: 180_000,
            zoom: 900,
            pan_x: 4_000,
            pan_y: -4_000,
            viewport_w: 16,
            viewport_h: 16,
            ..SceneTick::default()
        });
        assert!((cam.pitch - 1.2).abs() < 1e-6);
        assert_eq!(cam.zoom, MAX_ZOOM_IN);
        let out = render(&scene, &cam, 16, 16, true);
        assert_eq!(out.len(), 16 * 16 * 4);
    }
}
