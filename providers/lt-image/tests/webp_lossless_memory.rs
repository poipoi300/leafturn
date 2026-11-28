//! What the still provider declares for a lossless WebP is what
//! image-webp's lossless decoder allocates, as a counting allocator
//! measures it, on adversarial, generated and libwebp-encoded streams.
//!
//! Generated inputs under MIT OR Apache-2.0; `fixtures/webp-lossless`
//! describes the libwebp files.

#[path = "../../../fixtures/large-stills/allocation.rs"]
mod allocation;
#[path = "support/vp8l.rs"]
mod vp8l;

use std::io::Cursor;
use std::sync::atomic::Ordering;

use allocation::{LIVE, PEAK};
use image_webp::WebPDecoder;
use lt_format_api::{AlphaMode, ByteSource, FormatProvider as _, ReadError};
use lt_image::ImageProvider;
use vp8l::{Rng, adversarial, chunk, random_image, riff, still, vp8x};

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

/// What the provider holds beside image-webp throughout a decode: its
/// source reader and image-webp's chunk index.
const READING: u64 = (64 << 10) + (1 << 10);
/// What the frame check or the pre-scan holds beside that before the
/// decode: its own reader and the prefix codes it keeps.
const SCAN: u64 = (64 << 10) + (12 << 10);

/// What the provider declares for `file`, and image-webp's buffer for it:
/// RGBA for an image with alpha, or three bytes a pixel and the RGBA an
/// opaque image becomes.
fn declared(file: &[u8]) -> (u64, u64) {
    let mut session = ImageProvider::default()
        .open(Box::new(Memory(file.to_vec())))
        .unwrap();
    let description = session.describe().unwrap();
    let pixels = u64::from(description.width) * u64::from(description.height);
    let buffers = if description.alpha == AlphaMode::Opaque {
        7 * pixels
    } else {
        4 * pixels
    };
    (description.peak_working_set, buffers)
}

/// The most image-webp holds while `read_image` decodes `file`, beyond
/// its output and the RGBA copy it decodes an opaque image into.
fn measure(file: &[u8]) -> u64 {
    let mut decoder = WebPDecoder::new(Cursor::new(file)).unwrap();
    let mut output = vec![0; decoder.output_buffer_size().unwrap()];
    let (width, height) = decoder.dimensions();
    let baseline = LIVE.load(Ordering::Relaxed);
    PEAK.store(baseline, Ordering::Relaxed);
    decoder.read_image(&mut output).unwrap();
    let held = (PEAK.load(Ordering::Relaxed) - baseline) as u64;
    if decoder.has_alpha() {
        held
    } else {
        held - 4 * u64::from(width) * u64::from(height)
    }
}

/// Lossless stills from image-webp's own encoder.
fn encoded(width: u32, height: u32, alpha: bool) -> Vec<u8> {
    let channels = if alpha { 4 } else { 3 };
    let pixels: Vec<u8> = (0..width * height * channels)
        .map(|at| u8::try_from((at * 37 + at / 7) % 251).unwrap())
        .collect();
    let colour = if alpha {
        image_webp::ColorType::Rgba8
    } else {
        image_webp::ColorType::Rgb8
    };
    let mut file = Vec::new();
    image_webp::WebPEncoder::new(&mut file)
        .encode(&pixels, width, height, colour)
        .unwrap();
    file
}

#[test]
fn declared_working_sets_are_what_image_webp_allocates() {
    let mut cases: Vec<(String, Vec<u8>)> = Vec::new();
    for groups in [1, 2, 17, 300, 1500] {
        let image = adversarial(16, 16, groups, [10, 20, 30, 255]);
        cases.push((
            format!("{groups} adversarial groups"),
            still(&image.write()),
        ));
    }
    for (width, height, alpha) in [(1, 1, true), (33, 17, false), (64, 64, true)] {
        cases.push((
            format!("image-webp's {width} by {height}"),
            encoded(width, height, alpha),
        ));
    }
    let alpha = include_bytes!("../../../fixtures/webp-lossless/alpha.webp");
    for (name, file) in [
        (
            "texture",
            include_bytes!("../../../fixtures/webp-lossless/texture.webp").as_slice(),
        ),
        (
            "texture-fast",
            include_bytes!("../../../fixtures/webp-lossless/texture-fast.webp"),
        ),
        ("alpha", alpha),
        (
            "four-colours",
            include_bytes!("../../../fixtures/webp-lossless/four-colours.webp"),
        ),
        (
            "many-colours",
            include_bytes!("../../../fixtures/webp-lossless/many-colours.webp"),
        ),
        (
            "mosaic",
            include_bytes!("../../../fixtures/webp-lossless/mosaic.webp"),
        ),
    ] {
        cases.push((format!("libwebp's {name}"), file.to_vec()));
    }
    // The same bitstream in the extended format.
    cases.push((
        "libwebp's alpha in VP8X".into(),
        riff(&[vp8x(0x10, 64, 48), chunk(b"VP8L", &alpha[20..])]),
    ));
    let mut rng = Rng::new(163);
    while cases.len() < 200 {
        let (image, _) = random_image(&mut rng, false);
        cases.push((format!("generated {}", cases.len()), still(&image.write())));
    }
    // The pre-scan follows image-webp's allocations one by one, so the two
    // agree to the byte: an estimate below would let a stream past its
    // budget, and one above would refuse what fits. Each stream is declared
    // as what its decode holds, measured here, or as what the pre-scan
    // holds beside the decoder when that is more.
    for (case, file) in &cases {
        let (declared, buffers) = declared(file);
        let decode = buffers + measure(file);
        assert_eq!(declared, READING + decode.max(SCAN), "{case}");
    }
}
