//! What the still provider declares for a BMP, QOI, DDS or GIF covers what
//! its decode holds, as a counting allocator measures it: the decoder's
//! buffers, the metadata it keeps while it decodes, and the provider's
//! source reader.

#[path = "../../../fixtures/large-stills/allocation.rs"]
mod allocation;

use std::io::Cursor;
use std::sync::atomic::Ordering;

use allocation::{LIVE, PEAK};
use image::{ImageFormat, Rgba, RgbaImage};
use lt_format_api::{
    ByteSource, DecodeRequest, DecodeTarget, FormatProvider as _, FrameShape, FrameSink,
    ProviderError, ReadError,
};
use lt_image::ImageProvider;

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

/// What the provider declares for `file`, and the most its decode holds
/// beyond what the open session holds.
fn decoded(file: &[u8]) -> (u64, u64) {
    let mut session = ImageProvider::default()
        .open(Box::new(Memory(file.to_vec())))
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

fn encoded(width: u32, height: u32, format: ImageFormat) -> Vec<u8> {
    let image = RgbaImage::from_pixel(width, height, Rgba([10, 20, 30, 255]));
    let mut out = Vec::new();
    match format {
        ImageFormat::Jpeg => image::DynamicImage::ImageRgba8(image)
            .to_rgb8()
            .write_to(&mut Cursor::new(&mut out), format),
        _ => image.write_to(&mut Cursor::new(&mut out), format),
    }
    .unwrap();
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

fn encoded_as<P>(width: u32, height: u32, pixel: P, format: ImageFormat) -> Vec<u8>
where
    P: image::PixelWithColorType<Subpixel = u8>,
    [u8]: image::EncodableLayout,
{
    let mut out = Vec::new();
    image::ImageBuffer::from_pixel(width, height, pixel)
        .write_to(&mut Cursor::new(&mut out), format)
        .unwrap();
    out
}

/// A DDS of `width` by `height` in `four_cc` blocks, all zero.
fn dds(width: u32, height: u32, four_cc: &[u8; 4]) -> Vec<u8> {
    let mut header = [0; 124];
    for (at, value) in [
        (0, 124),
        (4, 0x1007),
        (8, height),
        (12, width),
        (72, 32),
        (76, 4),
        (104, 0x1000),
    ] {
        header[at..at + 4].copy_from_slice(&u32::to_le_bytes(value));
    }
    header[80..84].copy_from_slice(four_cc);
    let block = if four_cc == b"DXT1" { 8 } else { 16 };
    let blocks = width.div_ceil(4) * height.div_ceil(4) * block;
    [&b"DDS "[..], &header, &vec![0; blocks as usize]].concat()
}

/// `gif` with its logical screen set to `width` by `height`.
fn screen(mut gif: Vec<u8>, width: u16, height: u16) -> Vec<u8> {
    gif[6..8].copy_from_slice(&width.to_le_bytes());
    gif[8..10].copy_from_slice(&height.to_le_bytes());
    gif
}

#[test]
fn decoding_a_still_holds_no_more_than_declared() {
    let mib = 1 << 20;
    let mut both = gif_with(b"XMP DataXMP", mib);
    let icc = gif_with(b"ICCRGBG1012", mib);
    let image = both.len() - 17;
    both.splice(image..image, icc[19..icc.len() - 17].iter().copied());
    let large = encoded(2000, 2000, ImageFormat::Gif);
    let cases = [
        ("a 1 × 1 GIF", gif_with(b"NETSCAPE2.0", 0)),
        ("a GIF with 4 MiB of XMP", gif_with(b"XMP DataXMP", 4 * mib)),
        (
            "a GIF with a 4 MiB ICC profile",
            gif_with(b"ICCRGBG1012", 4 * mib),
        ),
        ("a GIF with 1 MiB of XMP and of ICC", both),
        // A frame past the screen decodes into a frame of its own.
        (
            "a 2000 × 2000 frame on a 1 × 1 screen",
            screen(large.clone(), 1, 1),
        ),
        (
            "a 2000 × 2000 frame on a wider screen",
            screen(large, 2001, 2000),
        ),
        ("a 300 × 200 GIF", encoded(300, 200, ImageFormat::Gif)),
        ("a 1 × 1 BMP", encoded(1, 1, ImageFormat::Bmp)),
        ("a 300 × 200 BMP", encoded(300, 200, ImageFormat::Bmp)),
        (
            "a 300 × 200 RGB BMP",
            encoded_as(300, 200, image::Rgb([1, 2, 3]), ImageFormat::Bmp),
        ),
        (
            "a 4000 × 1 palette BMP",
            encoded_as(4000, 1, image::Luma([7]), ImageFormat::Bmp),
        ),
        ("a 1 × 1 QOI", encoded(1, 1, ImageFormat::Qoi)),
        (
            "a 4000 × 1 RGB QOI",
            encoded_as(4000, 1, image::Rgb([1, 2, 3]), ImageFormat::Qoi),
        ),
        ("a 4 × 4 DXT1 DDS", dds(4, 4, b"DXT1")),
        ("a 4096 × 4 DXT5 DDS", dds(4096, 4, b"DXT5")),
        ("a 4096 × 8 DXT1 DDS", dds(4096, 8, b"DXT1")),
        ("a 1 × 1 ICO", encoded(1, 1, ImageFormat::Ico)),
        ("a 1 × 1 TIFF", encoded(1, 1, ImageFormat::Tiff)),
    ];
    let short: Vec<String> = cases
        .into_iter()
        .filter_map(|(name, file)| {
            let (declared, held) = decoded(&file);
            (held > declared).then(|| format!("{name}: held {held} B, declared {declared} B"))
        })
        .collect();
    assert!(short.is_empty(), "{short:#?}");
}
