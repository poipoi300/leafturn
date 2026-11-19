//! The cost of decoding one 512² sprite from JPEG, measured on this machine.
//!
//! The probe's test card produces sprites almost for free, so latency runs
//! inject a per-sprite CPU cost. This module measures that cost: sprites are
//! encoded as baseline JPEG at a reader-typical quality, then decoded and
//! swizzled to BGRA as a provider would. Photo-like content carries
//! deterministic grain, so it compresses like a scan rather than a ramp.

use std::time::{Duration, Instant};

use image::ImageEncoder as _;
use image::codecs::jpeg::JpegEncoder;
use lt_core::pyramid::{Pyramid, TileKey};
use lt_raster::image::Bgra8Image;
use lt_raster::source::{Pattern, SpriteSource as _, TestCard};

/// Content to encode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Content {
    /// The probe's smooth test card.
    Scene,
    /// The test card plus per-pixel grain, which compresses like a photo.
    Grain,
}

fn grain(x: u32, y: u32) -> i16 {
    // A fixed integer hash: identical on every run and platform.
    let mut h = x.wrapping_mul(0x9E37_79B1) ^ y.wrapping_mul(0x85EB_CA77);
    h ^= h >> 15;
    h = h.wrapping_mul(0x2C1B_3C6D);
    h ^= h >> 12;
    i16::try_from(h % 49).expect("below 49") - 24
}

/// One sprite of `key` as RGB, with grain when asked.
#[must_use]
pub fn sprite_rgb(card: &TestCard, key: TileKey, content: Content) -> (u32, u32, Vec<u8>) {
    let sprite = card.sprite(key);
    let (w, h) = (sprite.width(), sprite.height());
    let mut rgb = Vec::with_capacity(sprite.as_bytes().len() / 4 * 3);
    for y in 0..h {
        for x in 0..w {
            let [b, g, r, _] = sprite.pixel(x, y);
            let noise = if content == Content::Grain {
                grain(x, y)
            } else {
                0
            };
            for channel in [r, g, b] {
                let value = (i16::from(channel) + noise).clamp(0, 255);
                rgb.push(u8::try_from(value).expect("clamped to u8"));
            }
        }
    }
    (w, h, rgb)
}

/// Encodes RGB pixels as baseline JPEG.
///
/// # Panics
///
/// Panics when the encoder rejects the buffer, which means a size mismatch.
#[must_use]
pub fn encode_jpeg(width: u32, height: u32, rgb: &[u8], quality: u8) -> Vec<u8> {
    let mut bytes = Vec::new();
    JpegEncoder::new_with_quality(&mut bytes, quality)
        .write_image(rgb, width, height, image::ExtendedColorType::Rgb8)
        .expect("RGB buffer matches its size");
    bytes
}

/// Decodes a JPEG into a BGRA sprite, as a provider hands it to the host.
///
/// # Panics
///
/// Panics when the bytes are not a JPEG this module produced.
#[must_use]
pub fn decode_bgra(jpeg: &[u8]) -> Bgra8Image {
    let decoded = image::load_from_memory_with_format(jpeg, image::ImageFormat::Jpeg)
        .expect("JPEG produced by encode_jpeg")
        .into_rgba8();
    let (width, height) = decoded.dimensions();
    let mut bytes = decoded.into_raw();
    for pixel in bytes.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    Bgra8Image::from_raw(width, height, bytes)
}

/// Decode times of `sprites` level-0 sprites of the 24k × 16k page, each
/// decoded `repeats` times, plus the mean encoded size in bytes.
#[must_use]
pub fn measure(
    pyramid: &Pyramid,
    content: Content,
    quality: u8,
    sprites: u32,
    repeats: u32,
) -> (Vec<Duration>, usize) {
    let card = TestCard::new(pyramid.clone(), Pattern::Scene, Duration::ZERO);
    let cols = pyramid.level(0).cols;
    let encoded: Vec<Vec<u8>> = (0..sprites)
        .map(|i| {
            let key = TileKey {
                level: 0,
                col: (i * 7) % cols,
                row: (i * 3) % pyramid.level(0).rows,
            };
            let (w, h, rgb) = sprite_rgb(&card, key, content);
            encode_jpeg(w, h, &rgb, quality)
        })
        .collect();
    let mean_size = encoded.iter().map(Vec::len).sum::<usize>() / encoded.len().max(1);
    let mut times = Vec::new();
    for _ in 0..repeats {
        for jpeg in &encoded {
            let started = Instant::now();
            let sprite = decode_bgra(jpeg);
            times.push(started.elapsed());
            std::hint::black_box(sprite);
        }
    }
    (times, mean_size)
}

#[cfg(test)]
mod tests {
    use lt_core::pyramid::TileGrid;

    use super::*;

    #[test]
    fn decoded_sprites_keep_their_size_and_colour_order() {
        let card = TestCard::new(
            Pyramid::new(2000, 2000, TileGrid::DEFAULT),
            Pattern::Scene,
            Duration::ZERO,
        );
        let key = TileKey {
            level: 0,
            col: 1,
            row: 1,
        };
        let (w, h, rgb) = sprite_rgb(&card, key, Content::Scene);
        let decoded = decode_bgra(&encode_jpeg(w, h, &rgb, 95));
        assert_eq!((decoded.width(), decoded.height()), (512, 512));
        let original = card.sprite(key).pixel(100, 100);
        let round_trip = decoded.pixel(100, 100);
        for channel in 0..3 {
            assert!(
                original[channel].abs_diff(round_trip[channel]) <= 8,
                "{original:?} vs {round_trip:?}"
            );
        }
        assert_eq!(round_trip[3], 255);
    }

    #[test]
    fn grain_makes_sprites_compress_like_photos() {
        let pyramid = Pyramid::new(2000, 2000, TileGrid::DEFAULT);
        let (_, smooth) = measure(&pyramid, Content::Scene, 90, 2, 1);
        let (times, grainy) = measure(&pyramid, Content::Grain, 90, 2, 2);
        assert_eq!(times.len(), 4);
        assert!(grainy > 2 * smooth, "grain {grainy} B vs smooth {smooth} B");
    }

    #[test]
    fn grain_is_bounded_and_deterministic() {
        let values: Vec<i16> = (0..1000).map(|i| grain(i, i * 3)).collect();
        assert!(values.iter().all(|v| (-24..=24).contains(v)));
        assert_eq!(
            values,
            (0..1000).map(|i| grain(i, i * 3)).collect::<Vec<_>>()
        );
        assert!(values.iter().any(|&v| v < -10) && values.iter().any(|&v| v > 10));
    }
}

/// Decode times of one whole grainy page of `width × height` at `quality`,
/// decoded `repeats` times, plus its encoded size. A plain JPEG page must be
/// decoded whole before any of its tiles exists.
#[must_use]
pub fn measure_page(width: u32, height: u32, quality: u8, repeats: u32) -> (Vec<Duration>, usize) {
    let mut rgb = Vec::with_capacity(lt_raster::image::byte_len(width, height) / 4 * 3);
    for y in 0..height {
        for x in 0..width {
            let [b, g, r, _] = Pattern::Scene.sample(x, y, width, height);
            for channel in [r, g, b] {
                let value = (i16::from(channel) + grain(x, y)).clamp(0, 255);
                rgb.push(u8::try_from(value).expect("clamped to u8"));
            }
        }
    }
    let jpeg = encode_jpeg(width, height, &rgb, quality);
    let times = (0..repeats)
        .map(|_| {
            let started = Instant::now();
            std::hint::black_box(decode_bgra(&jpeg));
            started.elapsed()
        })
        .collect();
    (times, jpeg.len())
}

/// Writes decode-time summaries for smooth and grainy sprites at `quality`.
///
/// # Errors
///
/// Fails when the output cannot be written.
pub fn report(
    out: &mut dyn std::io::Write,
    pyramid: &Pyramid,
    quality: u8,
    sprites: u32,
    repeats: u32,
) -> std::io::Result<()> {
    for content in [Content::Scene, Content::Grain] {
        let (times, mean_bytes) = measure(pyramid, content, quality, sprites, repeats);
        let line = serde_json::json!({
            "content": format!("{content:?}"),
            "quality": quality,
            "sprite_edge": pyramid.grid().sprite_edge(),
            "mean_jpeg_bytes": mean_bytes,
            "decode_ms": crate::bench::summary(times.iter().map(|t| t.as_secs_f64() * 1e3).collect()),
        });
        writeln!(out, "{line}")?;
        out.flush()?;
    }
    Ok(())
}

/// Writes the whole-page decode summary of a `width × height` page.
///
/// # Errors
///
/// Fails when the output cannot be written.
pub fn report_page(
    out: &mut dyn std::io::Write,
    width: u32,
    height: u32,
    quality: u8,
    repeats: u32,
) -> std::io::Result<()> {
    let (times, bytes) = measure_page(width, height, quality, repeats);
    let line = serde_json::json!({
        "content": "GrainPage",
        "width": width,
        "height": height,
        "quality": quality,
        "jpeg_bytes": bytes,
        "decode_ms": crate::bench::summary(times.iter().map(|t| t.as_secs_f64() * 1e3).collect()),
    });
    writeln!(out, "{line}")?;
    out.flush()
}

#[cfg(test)]
mod report_tests {
    use lt_core::pyramid::TileGrid;

    use super::*;

    #[test]
    fn the_report_covers_both_contents() {
        let mut out = Vec::new();
        report(
            &mut out,
            &Pyramid::new(2000, 2000, TileGrid::DEFAULT),
            90,
            1,
            1,
        )
        .expect("writes to memory");
        let text = String::from_utf8(out).expect("utf-8");
        assert_eq!(text.lines().count(), 2);
        assert!(text.contains("\"Grain\"") && text.contains("\"decode_ms\""));
    }

    #[test]
    fn whole_pages_report_their_size_and_decode_times() {
        let mut out = Vec::new();
        report_page(&mut out, 300, 200, 90, 2).expect("writes to memory");
        let line: serde_json::Value = serde_json::from_slice(&out).expect("JSON");
        assert_eq!(
            (line["width"].as_u64(), line["decode_ms"]["n"].as_u64()),
            (Some(300), Some(2))
        );
        assert!(line["jpeg_bytes"].as_u64() > Some(0));
    }
}
