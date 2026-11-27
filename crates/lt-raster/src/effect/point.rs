//! Colour effects: each output pixel depends only on the same source pixel.
//! Every function reads straight sRGB-encoded RGBA and keeps the source's
//! alpha, except where the upstream shader works otherwise: Colorize
//! multiplies in its gradient's alpha, Monochrome its colour's, and Bloom
//! reads and writes premultiplied colour, running its formula on alpha too.

use lt_core::effect::EffectType;

use super::{PreparedPass, encode, encode_premultiplied};

/// Luminance weights of the Blend SDK shaders (Bloom, Monochrome, Color
/// tone).
const GREY: [f32; 3] = [0.3, 0.59, 0.11];
/// BT.709 luma weights of NeeView's Colorize shader.
const LUMA: [f32; 3] = [0.2126, 0.7152, 0.0722];

pub(super) fn pixel(pass: &PreparedPass, rgba: [f32; 4]) -> [u8; 4] {
    let c = &pass.constants;
    let [r, g, b, a] = rgba;
    let rgb = [r, g, b];
    let out = match pass.kind {
        EffectType::Level => rgb.map(|channel| level(c, channel)),
        EffectType::Hsv => hsv(c, rgb),
        EffectType::ColorSelect => color_select(c, rgb),
        EffectType::Colorize => {
            return encode(colorize(pass, rgba));
        }
        EffectType::Bloom => {
            return encode_premultiplied(bloom(c, [r * a, g * a, b * a, a]));
        }
        EffectType::Monochrome => {
            return encode(monochrome(c, rgba));
        }
        EffectType::ColorTone => color_tone(c, rgb),
        kind => unreachable!("{kind:?} is not a colour effect"),
    };
    encode([out[0], out[1], out[2], a])
}

fn dot(rgb: [f32; 3], weights: [f32; 3]) -> f32 {
    rgb[0] * weights[0] + rgb[1] * weights[1] + rgb[2] * weights[2]
}

/// `x - floor(x)`, WGSL's and HLSL's `fract`.
pub(super) fn fract(x: f32) -> f32 {
    x - x.floor()
}

/// NeeView's `LevelEffect.fx`: `saturate((c - black) / (white - black))`,
/// then `bias(center, ·)`, then a lerp from minimum to maximum. When the
/// points meet, values above them are white and the rest black, as the
/// shader's infinities saturate. At centre 1 the curve's single point at
/// the white point is white, its continuous limit, where the shader
/// divides zero by zero.
fn level(c: &[f32; 16], channel: f32) -> f32 {
    let t = if c[2] > 0.0 {
        if channel > c[0] { 1.0 } else { 0.0 }
    } else {
        ((channel - c[0]) * c[1]).clamp(0.0, 1.0)
    };
    let bias = if t < c[3] {
        t * c[4]
    } else if c[7] > 0.0 {
        1.0
    } else {
        (t - c[3]) * c[5] + c[6]
    };
    c[8] + c[9] * bias
}

/// lolengine's branch-free RGB to HSV, as NeeView's shaders compute it.
pub(super) fn rgb_to_hsv(rgb: [f32; 3]) -> [f32; 3] {
    let [r, g, b] = rgb;
    let p = if g >= b {
        [g, b, 0.0, -1.0 / 3.0]
    } else {
        [b, g, -1.0, 2.0 / 3.0]
    };
    let q = if r >= p[0] {
        [r, p[1], p[2], p[0]]
    } else {
        [p[0], p[1], p[3], r]
    };
    let d = q[0] - q[3].min(q[1]);
    let e = 1.0e-10;
    [
        (q[2] + (q[3] - q[1]) / (6.0 * d + e)).abs(),
        d / (q[0] + e),
        q[0],
    ]
}

/// lolengine's HSV to RGB.
pub(super) fn hsv_to_rgb(hsv: [f32; 3]) -> [f32; 3] {
    let [h, s, v] = hsv;
    [1.0, 2.0 / 3.0, 1.0 / 3.0].map(|k| {
        let p = (fract(h + k) * 6.0 - 3.0).abs();
        v * (1.0 + ((p - 1.0).clamp(0.0, 1.0) - 1.0) * s)
    })
}

/// NeeView's `HsvEffect.fx`: rotate the hue, and move saturation and value
/// towards 0 (negative) or 1 (positive, scaled by the current value).
fn hsv(c: &[f32; 16], rgb: [f32; 3]) -> [f32; 3] {
    let [h, s, v] = rgb_to_hsv(rgb);
    let toward = |x: f32, amount: f32| {
        if amount < 0.0 {
            x + (0.0 - x) * -amount
        } else {
            x + (1.0 - x) * (amount * x)
        }
        .clamp(0.0, 1.0)
    };
    hsv_to_rgb([fract(h + c[0] + 1.0), toward(s, c[1]), toward(v, c[2])])
}

/// NeeView's `ColorSelectEffect.fx`: saturation falls off with hue distance
/// beyond half the range, over `curve`, along a raised cosine. A zero curve
/// is a hard edge, as the shader's infinities clamp.
fn color_select(c: &[f32; 16], rgb: [f32; 3]) -> [f32; 3] {
    let [h, s, v] = rgb_to_hsv(rgb);
    let distance = (fract(fract(c[0] - h + 1.0) + 0.5) - 0.5).abs();
    let beyond = distance - c[1];
    let rad = if c[3] > 0.0 {
        if beyond > 0.0 { UPSTREAM_PI } else { 0.0 }
    } else {
        (beyond * c[2]).clamp(0.0, UPSTREAM_PI)
    };
    hsv_to_rgb([h, s * (libm::cosf(rad) * 0.5 + 0.5), v])
}

/// The shaders' own approximation of π, which bounds Color select's angle.
#[allow(clippy::approx_constant)]
pub(super) const UPSTREAM_PI: f32 = 3.14;

/// NeeView's `Colorize.fx`: look the luma up in the gradient (bilinear,
/// edges clamped, as WPF samples the 256 × 1 texture), then move the
/// gradient's colour towards one with the source's luma, by
/// `LuminanceWeight`. The gradient's alpha multiplies the source's.
fn colorize(pass: &PreparedPass, rgba: [f32; 4]) -> [f32; 4] {
    let lut = pass.lut.as_ref().expect("Colorize carries its gradient");
    let weight = pass.constants[0];
    let [r, g, b, a] = rgba;
    let y = dot([r, g, b], LUMA);
    let at = y * 256.0 - 0.5;
    let floor = at.floor();
    let entry = |index: f32| {
        // Clamped into 0..=255 before the conversion.
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let index = index.clamp(0.0, 255.0) as usize;
        lut[index]
    };
    let target = super::lerp4(entry(floor), entry(floor + 1.0), at - floor);
    let [tr, tg, tb, ta] = target;
    let cb = -0.1146 * tr - 0.3854 * tg + 0.5 * tb;
    let cr = 0.5 * tr - 0.4545 * tg - 0.0455 * tb;
    let preserved = [
        y + 1.5748 * cr,
        y - 0.1873 * cb - 0.4681 * cr,
        y + 1.8556 * cb,
    ]
    .map(|channel| channel.clamp(0.0, 1.0));
    let mix = |from: f32, to: f32| from + (to - from) * weight;
    [
        mix(tr, preserved[0]),
        mix(tg, preserved[1]),
        mix(tb, preserved[2]),
        a * ta,
    ]
}

/// The Blend SDK's `Bloom.ps`: the part above the threshold, rescaled, is
/// the bloom; both bloom and base get their saturation and intensity, and
/// the base shows where the bloom does not. A threshold of 1 leaves no
/// bloom. The shader runs on all four channels of the premultiplied sample
/// WPF hands it, and WPF reads its result as premultiplied, each channel
/// clamped by the render target, so a base intensity below 1 fades the page
/// as well as darkening it.
fn bloom(c: &[f32; 16], premultiplied: [f32; 4]) -> [f32; 4] {
    let bloom = premultiplied.map(|channel| {
        if c[2] > 0.0 {
            0.0
        } else {
            ((channel - c[0]) * c[1]).clamp(0.0, 1.0)
        }
    });
    let saturate = |colour: [f32; 4], saturation: f32, intensity: f32| {
        let grey = dot([colour[0], colour[1], colour[2]], GREY);
        colour.map(|channel| (grey + (channel - grey) * saturation) * intensity)
    };
    let bloom = saturate(bloom, c[6], c[4]);
    let base = saturate(premultiplied, c[5], c[3]);
    std::array::from_fn(|i| (base[i] * (1.0 - bloom[i].clamp(0.0, 1.0)) + bloom[i]).clamp(0.0, 1.0))
}

/// The Blend SDK's `Monochrome.ps`: grey times the colour, alpha times the
/// colour's alpha. WPF works premultiplied, so the colour's alpha cancels
/// out of the straight result; with no alpha nothing shows.
fn monochrome(c: &[f32; 16], rgba: [f32; 4]) -> [f32; 4] {
    let [r, g, b, a] = rgba;
    let grey = dot([r, g, b], GREY);
    let alpha = c[3];
    if alpha <= 0.0 {
        return [0.0; 4];
    }
    [
        grey * c[0] / alpha,
        grey * c[1] / alpha,
        grey * c[2] / alpha,
        a * alpha,
    ]
}

/// The Blend SDK's `ColorTone.ps`: the colour lit by the light colour is
/// desaturated by `Desaturation`, then moved by `ToneAmount` towards the
/// mix of dark and light colours its grey selects.
fn color_tone(c: &[f32; 16], rgb: [f32; 3]) -> [f32; 3] {
    let light = [c[4], c[5], c[6]];
    let dark = [c[8], c[9], c[10]];
    let lit: [f32; 3] = std::array::from_fn(|i| light[i] * rgb[i]);
    let grey = dot(lit, GREY);
    std::array::from_fn(|i| {
        let muted = lit[i] + (grey - lit[i]) * c[0];
        let middle = dark[i] + (light[i] - dark[i]) * grey;
        muted + (middle - muted) * c[1]
    })
}
