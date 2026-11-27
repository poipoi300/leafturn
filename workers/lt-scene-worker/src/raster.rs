//! Deterministic CPU rasterizer.
//!
//! The confined worker draws with this path. A wgpu device has no `ioctl` on
//! the codec seccomp list, so a GPU submit after confinement falls back here.
//! The same camera and the same lambert term feed the GPU shader, which is
//! why a shaded-pixel count can be compared across the two.

use lt_format_api::SceneTick;
use lt_format_api::scene::scene_viewport_fits;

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
        draw_triangle(
            &mut image, &mut depth, width, height, bgra, triangle, &framed,
        );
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

fn draw_triangle(
    image: &mut [u8],
    depth: &mut [f32],
    width: u32,
    height: u32,
    bgra: bool,
    triangle: &crate::parse::Triangle,
    framed: &FrameCamera,
) {
    let mut screen = [[0.0_f32; 2]; 3];
    let mut inv_w = [0.0_f32; 3];
    for (index, position) in triangle.position.iter().enumerate() {
        let clip = math::transform_point(&framed.mvp, *position);
        if clip[3] <= 1.0e-4 {
            return;
        }
        let inverse = 1.0 / clip[3];
        inv_w[index] = inverse;
        screen[index] = [
            (clip[0] * inverse * 0.5 + 0.5) * width as f32,
            (0.5 - clip[1] * inverse * 0.5) * height as f32,
        ];
    }
    let area = edge(screen[0], screen[1], screen[2]);
    if area.abs() < 1.0e-4 {
        return;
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
    let color = shade(triangle.color, triangle.normal, framed.light);
    let (min_x, max_x, min_y, max_y) = bounds(&screen, width, height);
    for y in min_y..max_y {
        for x in min_x..max_x {
            let point = [x as f32 + 0.5, y as f32 + 0.5];
            let w0 = edge(screen[1], screen[2], point);
            let w1 = edge(screen[2], screen[0], point);
            let w2 = edge(screen[0], screen[1], point);
            if w0 < 0.0 || w1 < 0.0 || w2 < 0.0 {
                continue;
            }
            let closer = (w0 * inv_w[0] + w1 * inv_w[1] + w2 * inv_w[2]) / area;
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
