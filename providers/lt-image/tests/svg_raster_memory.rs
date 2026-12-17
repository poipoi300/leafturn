//! What rendering an SVG declares covers what decoding an embedded raster
//! holds, as a counting allocator measures it: the decoder's own buffers,
//! its rows and padding, and none of the metadata it would keep. Each
//! raster is drawn onto a 1 × 1 target, whose band leaves nothing to hide
//! a shortfall in.

#[path = "../../../fixtures/large-stills/allocation.rs"]
mod allocation;

use std::io::Cursor;
use std::sync::atomic::Ordering;

use allocation::{LIVE, PEAK};
use image::{ImageFormat, Rgba, RgbaImage};
use lt_format_api::{
    ByteSource, DecodeRequest, DecodeTarget, FormatProvider, FrameShape, FrameSink, ProviderError,
    ReadError,
};
use lt_image::SvgProvider;

struct Memory(Vec<u8>);

impl ByteSource for Memory {
    fn len(&self) -> Option<u64> {
        Some(self.0.len() as u64)
    }

    fn read_at(&self, offset: u64, bytes: &mut [u8]) -> Result<usize, ReadError> {
        let start = usize::try_from(offset)
            .unwrap_or(usize::MAX)
            .min(self.0.len());
        let len = bytes.len().min(self.0.len() - start);
        bytes[..len].copy_from_slice(&self.0[start..start + len]);
        Ok(len)
    }
}

/// A sink that keeps nothing, so that only the session's memory counts.
struct Discard;

impl FrameSink for Discard {
    fn reserve(&mut self, _: FrameShape) -> Result<(), ProviderError> {
        Ok(())
    }

    fn write_rows(&mut self, _: u32, _: &[u8]) -> Result<(), ProviderError> {
        Ok(())
    }

    fn commit(&mut self) -> Result<(), ProviderError> {
        Ok(())
    }
}

/// `bytes` in base64, for a `data:` URL.
fn base64(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for group in bytes.chunks(3) {
        let value = group.iter().enumerate().fold(0_u32, |value, (at, &byte)| {
            value | u32::from(byte) << (16 - 8 * at)
        });
        for at in 0..4 {
            out.push(if at <= group.len() {
                char::from(DIGITS[(value >> (18 - 6 * at)) as usize & 63])
            } else {
                '='
            });
        }
    }
    out
}

/// What drawing `raster` of `mime` onto a 1 × 1 target declares, and the
/// most decoding it holds beyond what opening holds.
fn measure(mime: &str, raster: &[u8]) -> (u64, u64) {
    let svg = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="1" height="1"><image width="1" height="1" href="data:{mime};base64,{}"/></svg>"#,
        base64(raster)
    );
    let mut session = SvgProvider::default()
        .open(Box::new(Memory(svg.into_bytes())))
        .unwrap();
    let declared = session.describe().unwrap().peak_working_set;
    let baseline = LIVE.load(Ordering::Relaxed);
    PEAK.store(baseline, Ordering::Relaxed);
    let request = DecodeRequest {
        index: 0,
        target: DecodeTarget::Full,
    };
    session.decode(&request, &mut Discard).unwrap();
    (declared, (PEAK.load(Ordering::Relaxed) - baseline) as u64)
}

fn encoded(image: &RgbaImage, format: ImageFormat) -> Vec<u8> {
    let mut out = Vec::new();
    match format {
        ImageFormat::Jpeg => image::DynamicImage::ImageRgba8(image.clone())
            .to_rgb8()
            .write_to(&mut Cursor::new(&mut out), format),
        _ => image.write_to(&mut Cursor::new(&mut out), format),
    }
    .unwrap();
    out
}

fn noise(width: u32, height: u32) -> RgbaImage {
    let mut state = 163_u32;
    RgbaImage::from_fn(width, height, |_, _| {
        state = state.wrapping_mul(1_103_515_245).wrapping_add(12_345);
        let [red, green, blue, alpha] = state.to_le_bytes();
        Rgba([red, green, blue, alpha | 1])
    })
}

/// The CRC of a PNG chunk's kind and payload.
fn crc(bytes: &[u8]) -> u32 {
    !bytes.iter().fold(u32::MAX, |crc, &byte| {
        (0..8).fold(crc ^ u32::from(byte), |crc, _| {
            (crc >> 1) ^ (0xedb8_8320 & (crc & 1).wrapping_neg())
        })
    })
}

/// `png` with a chunk of `kind` holding `payload` before its image data.
fn with_chunk(png: &[u8], kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let at = png.windows(4).position(|window| window == b"IDAT").unwrap() - 4;
    let mut chunk = u32::try_from(payload.len()).unwrap().to_be_bytes().to_vec();
    let body = [&kind[..], payload].concat();
    chunk.extend_from_slice(&body);
    chunk.extend_from_slice(&crc(&body).to_be_bytes());
    [&png[..at], &chunk, &png[at..]].concat()
}

/// `jpeg` with `count` ICC profile segments of 65,533 bytes after its
/// start of image.
fn with_profile(jpeg: &[u8], count: u8) -> Vec<u8> {
    let mut out = jpeg[..2].to_vec();
    for index in 1..=count {
        out.extend_from_slice(&[0xff, 0xe2, 0xff, 0xff]);
        out.extend_from_slice(b"ICC_PROFILE\0");
        out.extend_from_slice(&[index, count]);
        out.resize(out.len() + 65_533 - 14, 0);
    }
    out.extend_from_slice(&jpeg[2..]);
    out
}

/// A 1 × 1 GIF with an application extension named `name` holding `bytes`
/// in full sub-blocks before its image.
fn gif_with(name: &[u8; 11], bytes: usize) -> Vec<u8> {
    let mut out = b"GIF89a\x01\0\x01\0\x80\0\0\0\0\0\xff\xff\xff".to_vec();
    out.extend_from_slice(&[0x21, 0xff, 11]);
    out.extend_from_slice(name);
    for _ in 0..bytes / 255 {
        out.push(255);
        out.resize(out.len() + 255, b'x');
    }
    out.push(0);
    out.extend_from_slice(b",\0\0\0\0\x01\0\x01\0\0\x02\x02\x44\x01\0;");
    out
}

#[test]
fn rendering_an_embedded_raster_holds_no_more_than_declared() {
    let pixel = noise(1, 1);
    let png = encoded(&pixel, ImageFormat::Png);
    let jpeg = encoded(&pixel, ImageFormat::Jpeg);
    let mib = 1 << 20;
    let cases: Vec<(&str, &str, Vec<u8>)> = vec![
        ("a 1 × 1 PNG", "image/png", png.clone()),
        (
            "a 16,384 × 1 PNG",
            "image/png",
            encoded(&noise(16_384, 1), ImageFormat::Png),
        ),
        (
            "a 1 × 16,384 PNG",
            "image/png",
            encoded(&noise(1, 16_384), ImageFormat::Png),
        ),
        (
            "a PNG with 4 MiB of text",
            "image/png",
            with_chunk(
                &png,
                b"tEXt",
                &[&b"key\0"[..], &vec![b'v'; 4 * mib]].concat(),
            ),
        ),
        (
            "a PNG with an unknown 4 MiB chunk",
            "image/png",
            with_chunk(&png, b"abCd", &vec![7; 4 * mib]),
        ),
        (
            "a PNG with 4 MiB of EXIF",
            "image/png",
            with_chunk(&png, b"eXIf", &[&b"MM\0*"[..], &vec![0; 4 * mib]].concat()),
        ),
        ("a 1 × 1 JPEG", "image/jpeg", jpeg.clone()),
        (
            "a JPEG with 160 ICC profile chunks",
            "image/jpeg",
            with_profile(&jpeg, 160),
        ),
        (
            "a 16,384 × 1 JPEG",
            "image/jpeg",
            encoded(&noise(16_384, 1), ImageFormat::Jpeg),
        ),
        (
            "a progressive 16,384 × 1 JPEG sampled 2 × 4",
            "image/jpeg",
            include_bytes!("../../../fixtures/svg-rasters/wide-progressive.jpg").to_vec(),
        ),
        (
            "a progressive 1 × 16,384 JPEG sampled 4 × 2",
            "image/jpeg",
            include_bytes!("../../../fixtures/svg-rasters/tall-progressive.jpg").to_vec(),
        ),
        (
            "a progressive 1 × 16,384 CMYK JPEG",
            "image/jpeg",
            include_bytes!("../../../fixtures/svg-rasters/tall-cmyk.jpg").to_vec(),
        ),
        ("a 1 × 1 GIF", "image/gif", gif_with(b"NETSCAPE2.0", 0)),
        (
            "a GIF with 4 MiB of XMP",
            "image/gif",
            gif_with(b"XMP DataXMP", 4 * mib),
        ),
        (
            "a GIF with a 4 MiB ICC profile",
            "image/gif",
            gif_with(b"ICCRGBG1012", 4 * mib),
        ),
        (
            "a 1 × 1 lossless WebP",
            "image/webp",
            encoded(&pixel, ImageFormat::WebP),
        ),
        (
            "a lossy WebP with alpha",
            "image/webp",
            include_bytes!("../../../fixtures/webp-lossless/lossy-alpha.webp").to_vec(),
        ),
    ];
    let short: Vec<String> = cases
        .into_iter()
        .filter_map(|(name, mime, raster)| {
            let (declared, held) = measure(mime, &raster);
            (held > declared).then(|| format!("{name}: held {held} B, declared {declared} B"))
        })
        .collect();
    assert!(short.is_empty(), "{short:#?}");
}
