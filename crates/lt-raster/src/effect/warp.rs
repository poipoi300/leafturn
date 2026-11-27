//! Spatial effects: each output pixel samples the source elsewhere. Samples
//! are bilinear on premultiplied colour with edges clamped, the sampler
//! state WPF's hardware path gives shader effects; the pixel's own texel is
//! read exactly.

use std::f32::consts::{PI, TAU};

use lt_core::effect::EffectType;

use super::{Premultiplied, PreparedPass, RenderScale, encode, encode_premultiplied, point::fract};

/// The Blend SDK `Pixelate.ps` grid for coarseness `pixelation` on a
/// `width` × `height` image: `[columns per pixel, rows per pixel, half a
/// brick in pixels, brick width, brick height]`.
///
/// A brick is `1 / (1 - p)` device pixels along the longer side, with `p`
/// the coarseness, or 0.999 when the coarseness is 1 or more, as the shader
/// computes it from WPF's derivatives of the texture coordinates; bricks are
/// square in image fractions, so on a non-square image they share its
/// aspect ratio. The preview scales them by its resolution.
pub(super) fn pixelate_grid(
    pixelation: f64,
    width: f64,
    height: f64,
    scale: RenderScale,
) -> [f64; 5] {
    let p = if pixelation < 1.0 { pixelation } else { 0.999 };
    let brick = 1.0 / (1.0 - p) * f64::from(scale.resolution) / width.max(height);
    let bricks = 1.0 / brick;
    let (across, down) = (bricks / width, bricks / height);
    [across, down, 0.5 / across, 1.0 / across, 1.0 / down]
}

pub(super) fn pixel(pass: &PreparedPass, source: &Premultiplied, x: u32, y: u32) -> [u8; 4] {
    let c = &pass.constants;
    let size = pass.size;
    #[allow(clippy::cast_precision_loss)] // Pixel indices are far below 2^24.
    let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
    let (u, v) = (px * size[2], py * size[3]);
    match pass.kind {
        EffectType::Sharpen => {
            let (amount, offset) = (c[0], c[1]);
            let centre = source.texel(x, y);
            let minus = source.sample(size, u - offset, v - offset);
            let plus = source.sample(size, u + offset, v + offset);
            let rgb: [f32; 3] =
                std::array::from_fn(|i| centre[i] + minus[i] * amount - plus[i] * amount);
            encode_premultiplied([rgb[0], rgb[1], rgb[2], centre[3]])
        }
        EffectType::Embossed => {
            let (amount, offset) = (c[0], c[1]);
            let alpha = source.texel(x, y)[3];
            // The shader shows the premultiplied result; with no coverage
            // nothing shows, and the preview's upscale would otherwise carry
            // the colour into the margin's neighbours.
            if alpha <= 0.0 {
                return [0; 4];
            }
            // The shipped shader adds `r + g + b / 3`: only blue is divided.
            let relief =
                |p: [f32; 4]| (amount * p[1] + amount * p[0]) + amount * p[2] * (1.0 / 3.0);
            let minus = relief(source.sample(size, u - offset, v - offset));
            let plus = relief(source.sample(size, u + offset, v + offset));
            encode([
                (c[4] - minus) + plus,
                (c[5] - minus) + plus,
                (c[6] - minus) + plus,
                alpha,
            ])
        }
        EffectType::Pixelate => {
            let row = (py * c[1]).floor();
            // Rows are whole numbers from zero; odd ones shift half a brick.
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let odd = (row as u32) & 1 == 1;
            let shift = if odd { c[2] } else { 0.0 };
            let column = ((px + shift) * c[0]).floor();
            encode_premultiplied(
                source.bilinear((column + 0.5) * c[3] - 0.5, (row + 0.5) * c[4] - 0.5),
            )
        }
        EffectType::Magnify => {
            let (cx, cy, scale, inner, outer, ring) = (c[0], c[1], c[2], c[3], c[4], c[5]);
            let (dx, dy) = offset(c, size, px, py);
            let distance = (dx * dx + dy * dy).sqrt();
            let (su, sv) = if distance >= outer {
                (u, v)
            } else {
                let (mu, mv) = (dx * scale + cx, dy * scale + cy);
                if distance >= inner {
                    let t = (distance - inner) * ring;
                    let weight = (libm::cosf(PI * t) + 1.0) * 0.5;
                    (u + (mu - u) * weight, v + (mv - v) * weight)
                } else {
                    (mu, mv)
                }
            };
            encode_premultiplied(source.sample(size, su, sv))
        }
        EffectType::Ripple => {
            let (cx, cy, magnitude, frequency, phase) = (c[0], c[1], c[2], c[3], c[4]);
            let (dx, dy) = offset(c, size, px, py);
            let distance = (dx * dx + dy * dy).sqrt();
            let angle = reduce(frequency * distance + phase);
            let (sine, cosine) = (libm::sinf(angle), libm::cosf(angle));
            let falloff = (1.0 - distance).clamp(0.0, 1.0);
            let falloff = falloff * falloff;
            let reach = distance + magnitude * sine * falloff;
            let light = (cosine * falloff).clamp(0.0, 1.0) * 0.2 + 0.8;
            // The shader's direction is undefined at the centre itself;
            // Leafturn points it along +x. Offsets are exact there, so
            // every device agrees which pixel that is.
            let (ux, uy) = if distance > 0.0 {
                (dx / distance, dy / distance)
            } else {
                (1.0, 0.0)
            };
            let sample = source.sample(size, cx + reach * ux, cy + reach * uy);
            encode_premultiplied([
                sample[0] * light,
                sample[1] * light,
                sample[2] * light,
                sample[3],
            ])
        }
        EffectType::Swirl => {
            let (cx, cy, twist) = (c[0], c[1], c[2]);
            let (dx, dy) = offset(c, size, px, py);
            let distance = (dx * dx + dy * dy).sqrt();
            let angle = reduce(twist * distance);
            let (sine, cosine) = (libm::sinf(angle), libm::cosf(angle));
            let (su, sv) = (
                cx + (dx * cosine - dy * sine),
                cy + (dx * sine + dy * cosine),
            );
            encode_premultiplied(source.sample(size, su, sv))
        }
        kind => unreachable!("{kind:?} is not a spatial effect"),
    }
}

/// The offset in image fractions from the effect's centre to the pixel
/// centre `(px, py)`, measured in pixels first: the difference is exact, so
/// near the centre it carries no rounding that a later normalization or
/// rotation would magnify differently on each device.
fn offset(c: &[f32; 16], size: [f32; 4], px: f32, py: f32) -> (f32, f32) {
    ((px - c[12]) * size[2], (py - c[13]) * size[3])
}

/// An angle wrapped into `[-π, π)`, as the shaders reduce arguments before
/// `sincos`, so sine and cosine stay accurate on every GPU.
pub(super) fn reduce(angle: f32) -> f32 {
    fract(angle * (1.0 / TAU) + 0.5) * TAU - PI
}
