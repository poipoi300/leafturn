//! WPF's `BlurEffect`: a separable Gaussian with a radius in whole pixels,
//! run on premultiplied colour with transparent black beyond the edges.
//!
//! WPF's default Performance bias, which NeeView keeps, adds each group of
//! taps into an 8-bit target, rounding once per group. Leafturn keeps the
//! horizontal result in `f32`, as WPF's Quality bias does, and rounds once
//! at the end; the Performance result scatters around it.

use std::f64::consts::TAU;
use std::num::NonZeroUsize;

use super::{Premultiplied, PreparedPass, RenderScale, encode_premultiplied};
use crate::compose::bands;
use crate::image::{Bgra8Image, pixel_offset};

/// WPF's largest blur radius, in output pixels.
pub const MAX_BLUR_RADIUS: u32 = 100;

/// The radius in output pixels WPF blurs with for the `Radius` property
/// `radius` at `scale`.
///
/// WPF truncates the property to whole pixels, scales it in `f32` by the
/// element's scale to the device (here the device scale times the render
/// resolution), truncates again and caps the result at
/// [`MAX_BLUR_RADIUS`]. Negative and NaN radii and scales blur nothing.
#[must_use]
pub fn blur_radius(radius: f64, scale: RenderScale) -> u32 {
    // `as` truncates towards zero and saturates, NaN and negatives to 0:
    // WPF's casts on every value its property and transforms allow.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let local = radius as u32;
    #[allow(clippy::cast_precision_loss)] // WPF converts to `float` too.
    let scaled = local as f32 * (scale.device * scale.resolution);
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let scaled = scaled as u32;
    scaled.min(MAX_BLUR_RADIUS)
}

/// WPF's Gaussian weights for taps 0 to `radius`, capped at
/// [`MAX_BLUR_RADIUS`].
///
/// The standard deviation is a third of the radius. Each weight is computed
/// in `f64` and narrowed to `f32`; the narrowed weights of all
/// `2 × radius + 1` taps are summed in `f64`, and the remainder to 1 is
/// shared equally among them. A radius of 0 is the single weight 1, for
/// WPF skips the blur there.
#[must_use]
pub fn blur_weights(radius: u32) -> Vec<f32> {
    let radius = radius.min(MAX_BLUR_RADIUS);
    if radius == 0 {
        return vec![1.0];
    }
    let deviation = f64::from(radius) / 3.0;
    let mut sum = 0.0;
    // WPF narrows each weight to `float` and widens it back for the sum.
    #[allow(clippy::cast_possible_truncation)]
    let mut weights: Vec<f32> = (0..=radius)
        .map(|tap| {
            let at = f64::from(tap);
            let weight = (1.0 / (deviation * TAU.sqrt()))
                * libm::exp(-(at * at) / (2.0 * deviation * deviation));
            let narrowed = weight as f32;
            // Taps either side of the centre count twice, added one by one
            // as WPF adds them.
            sum += f64::from(narrowed);
            if tap > 0 {
                sum += f64::from(narrowed);
            }
            narrowed
        })
        .collect();
    #[allow(clippy::cast_possible_truncation)]
    let share = ((1.0 - sum) / (2.0 * f64::from(radius) + 1.0)) as f32;
    for weight in &mut weights {
        *weight += share;
    }
    weights
}

/// Blurs `image` into `out`: across each row, then down each column, taps
/// summed from `-radius` to `radius`.
pub(super) fn render(
    pass: &PreparedPass,
    image: &Bgra8Image,
    out: &mut Bgra8Image,
    threads: NonZeroUsize,
) {
    let weights = &pass.weights;
    if weights.len() <= 1 {
        out.as_bytes_mut().copy_from_slice(image.as_bytes());
        return;
    }
    let source = Premultiplied::new(image);
    let width = usize::try_from(image.width()).expect("width fits usize");
    let height = usize::try_from(image.height()).expect("height fits usize");
    let mut across = vec![[0.0f32; 4]; source.texels.len()];
    rows(&mut across, width, threads, |row, y| {
        let line = &source.texels[y * width..(y + 1) * width];
        for (x, out) in row.iter_mut().enumerate() {
            *out = taps(weights, x, width, |at| line[at]);
        }
    });
    let across = &across;
    bands(out, threads, |band, band_width, first_row| {
        let row_bytes = pixel_offset(band_width, 0, 1);
        for (y, row) in (first_row..).zip(band.chunks_exact_mut(row_bytes)) {
            let y = usize::try_from(y).expect("row fits usize");
            for (x, out) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                let sum = taps(weights, y, height, |at| across[at * width + x]);
                *out = encode_premultiplied(sum);
            }
        }
        0
    });
}

/// `Σ weight(|i|) × texel(centre + i)` for `i` from `-radius` to `radius`,
/// texels outside `0..len` transparent. Skipping them adds nothing, so the
/// sum is the same as adding their zeros.
fn taps(weights: &[f32], centre: usize, len: usize, texel: impl Fn(usize) -> [f32; 4]) -> [f32; 4] {
    let radius = weights.len() - 1;
    let mut sum = [0.0f32; 4];
    let first = centre.saturating_sub(radius);
    let last = (centre + radius).min(len - 1);
    for at in first..=last {
        let weight = weights[at.abs_diff(centre)];
        let value = texel(at);
        for (total, channel) in sum.iter_mut().zip(value) {
            *total += weight * channel;
        }
    }
    sum
}

/// Fills each `width`-texel row of `data` from `fill(row, y)`, rows split
/// across threads.
fn rows(
    data: &mut [[f32; 4]],
    width: usize,
    threads: NonZeroUsize,
    fill: impl Fn(&mut [[f32; 4]], usize) + Sync,
) {
    let height = data.len() / width;
    let per_band = height.div_ceil(threads.get());
    let fill = &fill;
    std::thread::scope(|scope| {
        for (band, first_row) in data
            .chunks_mut(per_band * width)
            .zip((0..).step_by(per_band))
        {
            scope.spawn(move || {
                for (y, row) in (first_row..).zip(band.chunks_exact_mut(width)) {
                    fill(row, y);
                }
            });
        }
    });
}
