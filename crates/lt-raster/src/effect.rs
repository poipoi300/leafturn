//! The CPU reference for the shared effect graph (`lt_core::effect`):
//! escape-ladder rung 2 for effects, and the oracle `lt-fx` is held to.
//!
//! [`prepare`] turns one effect into the `f32` constants its pass reads,
//! computed once, so this reference and the WGSL path start from the same
//! numbers. [`render`] evaluates a prepared pass and [`apply_chain`] runs a
//! whole chain. The maths follows NeeView 46.3: its own HLSL for Level,
//! HSV, Color select and Colorize, the `Microsoft.Expression.Effects` 4.5
//! pixel shaders it binds for Bloom, Monochrome, Color tone, Sharpen,
//! Embossed, Pixelate, Magnify, Ripple and Swirl, and WPF's `BlurEffect`.
//! RFC 0178 states each formula and the tolerance the GPU path keeps.
//!
//! Effects work on sRGB-encoded values from 0 to 1, the space WPF's pixel
//! shaders see, never on linear light. Colour effects read straight colour
//! and keep alpha; spatial effects sample premultiplied colour, so
//! transparent texels never bleed into their neighbours, and divide alpha
//! out afterwards. Shader-effect samples are bilinear with edges clamped,
//! as WPF's hardware path sets its samplers; Blur reads transparent black
//! beyond the edge, as WPF clears its margins. Each pass writes straight
//! BGRA8, rounded to the nearest code.
//!
//! Only basic IEEE operations and `libm`'s portable `sinf`, `cosf` and
//! `exp` are used, so every platform computes the same bytes.

mod blur;
mod point;
mod warp;

use std::num::NonZeroUsize;

use lt_core::effect::{Effect, EffectChain, EffectType, Magnify, Ripple, Swirl};

use crate::compose::bands;
use crate::image::{Bgra8Image, pixel_offset};

pub use blur::{MAX_BLUR_RADIUS, blur_radius, blur_weights};

/// The pixel density a pass runs at, for parameters measured in pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RenderScale {
    /// Device pixels per logical pixel: the window's scale factor. Blur's
    /// radius scales with it, as WPF scales effect radii by the transform
    /// to the device.
    pub device: f32,
    /// Output pixels per device pixel: 1 at full resolution, a third for
    /// the reader's preview. Blur's radius and Pixelate's bricks scale with
    /// it, so a preview looks like the full render.
    pub resolution: f32,
}

impl RenderScale {
    /// One output pixel per logical pixel, as export and print at the
    /// source's size use.
    pub const UNIT: Self = Self {
        device: 1.0,
        resolution: 1.0,
    };

    /// This scale with each component that is not a positive finite number
    /// replaced by 1: such a component has no density to scale by, and
    /// would make Pixelate's bricks infinite.
    #[must_use]
    pub fn sanitized(self) -> Self {
        let valid = |value: f32| {
            if value.is_finite() && value > 0.0 {
                value
            } else {
                1.0
            }
        };
        Self {
            device: valid(self.device),
            resolution: valid(self.resolution),
        }
    }
}

/// One effect made ready to run on an image of a known size: the constants
/// both the CPU reference and the GPU shader read, computed once.
#[derive(Clone, Debug, PartialEq)]
pub struct PreparedPass {
    /// Which effect runs.
    pub kind: EffectType,
    /// `[width, height, 1 / width, 1 / height]` of the image.
    pub size: [f32; 4],
    /// The effect's constants, in the slots [`prepare`] fills for each
    /// effect and the WGSL shader reads.
    pub constants: [f32; 16],
    /// Colorize's gradient as straight RGBA from 0 to 1, entry `x` standing
    /// for luminance `x / 255`.
    pub lut: Option<Box<[[f32; 4]; 256]>>,
    /// Blur's weights for taps 0 to the radius; the radius is one less than
    /// their count, and a radius of 0 leaves the image as it is.
    pub weights: Vec<f32>,
}

/// Prepares `effect` for an image `width` by `height` pixels rendered at
/// `scale`. The effect and the scale are sanitized first, so any parameter
/// values yield finite constants.
#[must_use]
pub fn prepare(effect: &Effect, width: u32, height: u32, scale: RenderScale) -> PreparedPass {
    let effect = effect.sanitized();
    let scale = scale.sanitized();
    // Narrowing to f32 is how WPF passes every double to its shaders.
    #[allow(clippy::cast_possible_truncation)]
    let f = |value: f64| value as f32;
    let (w, h) = (f64::from(width.max(1)), f64::from(height.max(1)));
    let mut constants = [0.0f32; 16];
    let mut lut = None;
    let mut weights = Vec::new();
    match &effect {
        Effect::Level(level) => {
            let span = level.white - level.black;
            let p = level.center;
            let values = [
                level.black,
                if span == 0.0 { 0.0 } else { 1.0 / span },
                f64::from(u8::from(span == 0.0)),
                p,
                if p > 0.0 { (1.0 - p) / p } else { 0.0 },
                if p < 1.0 { p / (1.0 - p) } else { 0.0 },
                1.0 - p,
                f64::from(u8::from(p >= 1.0)),
                level.minimum,
                level.maximum - level.minimum,
            ];
            fill(&mut constants, values.map(f));
        }
        Effect::Hsv(hsv) => {
            fill(
                &mut constants,
                [hsv.hue / 360.0, hsv.saturation, hsv.value].map(f),
            );
        }
        Effect::ColorSelect(select) => {
            let zero = select.curve == 0.0;
            fill(
                &mut constants,
                [
                    select.hue / 360.0,
                    select.range * 0.5,
                    if zero {
                        0.0
                    } else {
                        f64::from(point::UPSTREAM_PI) / select.curve
                    },
                    f64::from(u8::from(zero)),
                ]
                .map(f),
            );
        }
        Effect::Colorize(colorize) => {
            constants[0] = f(colorize.luminance_weight);
            let bytes = colorize.lut().expect("sanitized points number two or more");
            lut =
                Some(Box::new(bytes.map(|entry| {
                    entry.map(|channel| f32::from(channel) / 255.0)
                })));
        }
        Effect::Blur(settings) => {
            weights = blur_weights(blur_radius(settings.radius, scale));
        }
        Effect::Bloom(bloom) => {
            let one = bloom.threshold >= 1.0;
            fill(
                &mut constants,
                [
                    bloom.threshold,
                    if one {
                        0.0
                    } else {
                        1.0 / (1.0 - bloom.threshold)
                    },
                    f64::from(u8::from(one)),
                    bloom.base_intensity,
                    bloom.bloom_intensity,
                    bloom.base_saturation,
                    bloom.bloom_saturation,
                ]
                .map(f),
            );
        }
        Effect::Monochrome(mono) => fill(&mut constants, mono.color.unit()),
        Effect::ColorTone(tone) => {
            fill(&mut constants, [f(tone.desaturation), f(tone.tone_amount)]);
            constants[4..8].copy_from_slice(&tone.light_color.unit());
            constants[8..12].copy_from_slice(&tone.dark_color.unit());
        }
        Effect::Sharpen(sharpen) => {
            // NeeView binds `Height` through `DoubleConstMulConverter`
            // with coefficient 0.001.
            fill(
                &mut constants,
                [sharpen.amount, sharpen.height * 0.001].map(f),
            );
        }
        Effect::Embossed(emboss) => {
            fill(
                &mut constants,
                [emboss.amount, emboss.height * 0.001].map(f),
            );
            constants[4..8].copy_from_slice(&emboss.color.unit());
        }
        Effect::Pixelate(pixelate) => {
            fill(
                &mut constants,
                warp::pixelate_grid(pixelate.pixelation, w, h, scale).map(f),
            );
        }
        Effect::Magnify(magnify) => {
            // The shader's own guards: radii at or below zero become
            // 0.0001, and an outer radius inside the inner one moves just
            // outside it.
            let inner = if magnify.inner_radius > 0.0 {
                magnify.inner_radius
            } else {
                0.0001
            };
            let outer = if magnify.outer_radius > 0.0 {
                magnify.outer_radius
            } else {
                0.0001
            };
            let outer = if outer - inner >= 0.0 {
                outer
            } else {
                inner + 0.0001
            };
            let ring = outer - inner;
            fill(
                &mut constants,
                [
                    magnify.center.x,
                    magnify.center.y,
                    1.0 - magnify.amount,
                    inner,
                    outer,
                    if ring > 0.0 { 1.0 / ring } else { 0.0 },
                ]
                .map(f),
            );
        }
        Effect::Ripple(ripple) => {
            fill(
                &mut constants,
                [
                    ripple.center.x,
                    ripple.center.y,
                    ripple.magnitude,
                    ripple.frequency,
                    ripple.phase,
                ]
                .map(f),
            );
        }
        Effect::Swirl(swirl) => {
            fill(
                &mut constants,
                [swirl.center.x, swirl.center.y, swirl.twist_amount].map(f),
            );
        }
    }
    if let Effect::Magnify(Magnify { center, .. })
    | Effect::Ripple(Ripple { center, .. })
    | Effect::Swirl(Swirl { center, .. }) = &effect
    {
        // The centre in pixels, so offsets from it are exact differences
        // of pixel positions: zero at the centre itself on every device.
        constants[12] = f(center.x * w);
        constants[13] = f(center.y * h);
    }
    PreparedPass {
        kind: effect.kind(),
        size: [f(w), f(h), f(1.0 / w), f(1.0 / h)],
        constants,
        lut,
        weights,
    }
}

fn fill<const N: usize>(constants: &mut [f32; 16], values: [f32; N]) {
    constants[..N].copy_from_slice(&values);
}

/// Evaluates one prepared pass over `image`, splitting rows across
/// `threads`. The pass must have been prepared for the image's size.
///
/// # Panics
///
/// Panics when the pass was prepared for a different size.
#[must_use]
pub fn render(pass: &PreparedPass, image: &Bgra8Image, threads: NonZeroUsize) -> Bgra8Image {
    let (width, height) = (image.width(), image.height());
    let mut out = Bgra8Image::filled(width, height, [0; 4]);
    if out.as_bytes().is_empty() {
        return out;
    }
    #[allow(clippy::cast_precision_loss)] // Image sides are far below 2^24.
    let size = [width as f32, height as f32];
    assert_eq!(
        [pass.size[0], pass.size[1]],
        size,
        "the pass was prepared for another size"
    );
    match pass.kind {
        EffectType::Blur => blur::render(pass, image, &mut out, threads),
        EffectType::Sharpen
        | EffectType::Embossed
        | EffectType::Pixelate
        | EffectType::Magnify
        | EffectType::Ripple
        | EffectType::Swirl => {
            let source = Premultiplied::new(image);
            per_pixel(&mut out, threads, |x, y| warp::pixel(pass, &source, x, y));
        }
        _ => per_pixel(&mut out, threads, |x, y| {
            point::pixel(pass, straight(image.pixel(x, y)))
        }),
    }
    out
}

/// Runs every pass of `chain` over `image`, first to last.
#[must_use]
pub fn apply_chain(
    chain: &EffectChain,
    image: &Bgra8Image,
    scale: RenderScale,
    threads: NonZeroUsize,
) -> Bgra8Image {
    chain
        .passes()
        .iter()
        .fold(image.clone(), |current, effect| {
            let pass = prepare(effect, current.width(), current.height(), scale);
            render(&pass, &current, threads)
        })
}

/// Fills every pixel of `out` from `pixel(x, y)`, rows split across threads.
fn per_pixel(
    out: &mut Bgra8Image,
    threads: NonZeroUsize,
    pixel: impl Fn(u32, u32) -> [u8; 4] + Sync,
) {
    bands(out, threads, |band, width, first_row| {
        for (y, row) in (first_row..).zip(band.chunks_exact_mut(pixel_offset(width, 0, 1))) {
            for (x, out) in (0u32..).zip(row.as_chunks_mut::<4>().0) {
                *out = pixel(x, y);
            }
        }
        0
    });
}

/// A source texel's straight RGBA from its BGRA bytes.
fn straight(bgra: [u8; 4]) -> [f32; 4] {
    [bgra[2], bgra[1], bgra[0], bgra[3]].map(|code| f32::from(code) / 255.0)
}

/// The nearest code to a value, saturating.
fn quantize(value: f32) -> u8 {
    // The clamp bounds the value to the u8 range; NaN saturates to 0.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let code = (value.clamp(0.0, 1.0) * 255.0 + 0.5).floor() as u8;
    code
}

/// Straight RGBA to BGRA bytes.
fn encode(rgba: [f32; 4]) -> [u8; 4] {
    [
        quantize(rgba[2]),
        quantize(rgba[1]),
        quantize(rgba[0]),
        quantize(rgba[3]),
    ]
}

/// Premultiplied RGBA to straight BGRA bytes; no coverage is transparent
/// black.
fn encode_premultiplied(rgba: [f32; 4]) -> [u8; 4] {
    let alpha = rgba[3];
    if alpha <= 0.0 {
        return [0; 4];
    }
    encode([rgba[0] / alpha, rgba[1] / alpha, rgba[2] / alpha, alpha])
}

/// `a + (b - a) * t` per channel, the interpolation both paths spell out.
fn lerp4(a: [f32; 4], b: [f32; 4], t: f32) -> [f32; 4] {
    std::array::from_fn(|i| a[i] + (b[i] - a[i]) * t)
}

/// The source as premultiplied RGBA, for spatial sampling.
struct Premultiplied {
    width: u32,
    height: u32,
    texels: Vec<[f32; 4]>,
}

impl Premultiplied {
    fn new(image: &Bgra8Image) -> Self {
        let texels = image
            .as_bytes()
            .as_chunks::<4>()
            .0
            .iter()
            .map(|&bgra| {
                let [r, g, b, a] = straight(bgra);
                [r * a, g * a, b * a, a]
            })
            .collect();
        Self {
            width: image.width(),
            height: image.height(),
            texels,
        }
    }

    fn texel(&self, x: u32, y: u32) -> [f32; 4] {
        self.texels[usize::try_from(u64::from(y) * u64::from(self.width) + u64::from(x))
            .expect("texel index fits usize")]
    }

    /// The texel at a whole-texel position, edges clamped.
    fn clamped(&self, x: f32, y: f32) -> [f32; 4] {
        self.texel(clamp_index(x, self.width), clamp_index(y, self.height))
    }

    /// Bilinear interpolation at texel-space `(x, y)`, where texel centres
    /// sit at whole numbers, with edges clamped.
    fn bilinear(&self, x: f32, y: f32) -> [f32; 4] {
        let (x0, y0) = (x.floor(), y.floor());
        let (fx, fy) = (x - x0, y - y0);
        let top = lerp4(self.clamped(x0, y0), self.clamped(x0 + 1.0, y0), fx);
        let bottom = lerp4(
            self.clamped(x0, y0 + 1.0),
            self.clamped(x0 + 1.0, y0 + 1.0),
            fx,
        );
        lerp4(top, bottom, fy)
    }

    /// Bilinear interpolation at image-fraction `(u, v)`.
    fn sample(&self, size: [f32; 4], u: f32, v: f32) -> [f32; 4] {
        self.bilinear(u * size[0] - 0.5, v * size[1] - 0.5)
    }
}

/// A whole-number texel coordinate clamped into `0..len`.
fn clamp_index(at: f32, len: u32) -> u32 {
    let last = len - 1;
    if at > 0.0 {
        // Whole numbers up to the last index convert exactly.
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            clippy::cast_precision_loss
        )]
        let index = at.min(last as f32) as u32;
        index.min(last)
    } else {
        // Negative positions and NaN clamp to the first texel.
        0
    }
}

#[cfg(test)]
mod tests;
