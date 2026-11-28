//! What the still provider declares for a WebP covers what its decode
//! holds, as a counting allocator measures it: image-webp's buffers, the
//! RGBA an opaque image becomes, and the provider's own source readers.
//!
//! Generated inputs under MIT OR Apache-2.0; `fixtures/webp-lossless`
//! describes the libwebp files.

#[path = "../../../fixtures/large-stills/allocation.rs"]
mod allocation;
#[path = "support/vp8l.rs"]
mod vp8l;

use std::sync::atomic::Ordering;

use allocation::{LIVE, PEAK};
use lt_format_api::{
    ByteSource, DecodeRequest, DecodeTarget, FormatProvider as _, FrameShape, FrameSink,
    ProviderError, ReadError,
};
use lt_image::ImageProvider;
use vp8l::{Code, Group, Image, Style, SubImage, Token, Transform, anmf, chunk, riff, still, vp8x};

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

/// `file`'s chunk of `kind`, whole.
fn find(file: &[u8], kind: &[u8; 4]) -> Vec<u8> {
    let mut at = 12;
    loop {
        let len = u32::from_le_bytes(file[at + 4..at + 8].try_into().unwrap()) as usize;
        let end = at + 8 + len + len % 2;
        if &file[at..at + 4] == kind {
            return file[at..end].to_vec();
        }
        at = end;
    }
}

#[test]
fn decoding_a_webp_still_holds_no_more_than_declared() {
    let lossy = include_bytes!("../../../fixtures/webp-lossless/lossy-alpha.webp");
    let colour = find(lossy, b"VP8 ");
    let opaque = Image {
        alpha: false,
        ..Image::constant(256, 256, [1, 2, 3, 255])
    };
    let frame = chunk(b"VP8L", &Image::constant(256, 256, [1, 2, 3, 4]).write());
    // A transform image read with the widest codes the pre-scan keeps: the
    // 2,328 symbols an 11-bit colour cache gives green, all used.
    let mut green = vec![11; 1768];
    green.resize(2328, 12);
    let widest = SubImage {
        cache: Some(11),
        group: Group([
            Code::Lengths(green, Style::Flat),
            Code::uniform(256, 256, 8),
            Code::uniform(256, 256, 8),
            Code::uniform(256, 256, 8),
            Code::uniform(40, 32, 5),
        ]),
        tokens: vec![Token::Literal([1, 2, 3, 4]); 16],
    };
    let mut transformed = Image::constant(16, 16, [1, 2, 3, 255]);
    transformed.transforms = vec![Transform::Predictor(2, widest)];
    let cases = [
        ("libwebp's lossy with alpha", lossy.to_vec()),
        ("its colour alone", riff(std::slice::from_ref(&colour))),
        (
            "an animation's lossy first frame",
            riff(&[
                vp8x(0x02, 512, 384),
                chunk(b"ANIM", &[0; 6]),
                anmf(512, 384, std::slice::from_ref(&colour)),
                anmf(512, 384, std::slice::from_ref(&colour)),
            ]),
        ),
        (
            "a 1 × 1 lossless",
            still(&Image::constant(1, 1, [1, 2, 3, 4]).write()),
        ),
        ("an opaque 256 × 256 lossless", still(&opaque.write())),
        (
            "a 256 × 256 lossless with alpha",
            still(&Image::constant(256, 256, [1, 2, 3, 4]).write()),
        ),
        (
            "an animation's lossless first frame",
            riff(&[
                vp8x(0x12, 256, 256),
                chunk(b"ANIM", &[0; 6]),
                anmf(256, 256, std::slice::from_ref(&frame)),
                anmf(256, 256, std::slice::from_ref(&frame)),
            ]),
        ),
        (
            "a transform read with the widest codes",
            still(&transformed.write()),
        ),
        (
            "libwebp's lossless alpha",
            include_bytes!("../../../fixtures/webp-lossless/alpha.webp").to_vec(),
        ),
        (
            "libwebp's lossless texture",
            include_bytes!("../../../fixtures/webp-lossless/texture.webp").to_vec(),
        ),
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
