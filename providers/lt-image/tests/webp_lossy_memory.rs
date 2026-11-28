//! What the still provider declares for a lossy WebP covers what decoding
//! it holds, as a counting allocator measures it: image-webp's YUV planes,
//! its copies of the frame's partitions, an alpha plane decoded as lossless
//! RGBA, and the RGBA an opaque image becomes.
//!
//! Generated inputs under MIT OR Apache-2.0; `fixtures/webp-lossless`
//! describes the libwebp file.

#[path = "../../../fixtures/large-stills/allocation.rs"]
mod allocation;
#[path = "support/vp8.rs"]
mod vp8;
#[path = "support/vp8l.rs"]
mod vp8l;

use std::io::Cursor;
use std::slice;
use std::sync::atomic::Ordering;

use allocation::{LIVE, PEAK};
use image_webp::WebPDecoder;
use lt_format_api::{
    ByteSource, DecodeRequest, DecodeTarget, FormatProvider as _, FrameShape, FrameSink,
    ProviderError, ReadError,
};
use lt_image::{AnimatedProvider, ImageProvider};
use vp8l::{anmf, chunk, riff, vp8x};

/// What the provider holds beside image-webp throughout a decode, which
/// [`held`] leaves out: its source reader and image-webp's chunk index.
const READING: u64 = (64 << 10) + (1 << 10);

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

/// What the provider declares for `file`.
fn declared(file: &[u8]) -> u64 {
    let mut session = ImageProvider::default()
        .open(Box::new(Memory(file.to_vec())))
        .unwrap();
    session.describe().unwrap().peak_working_set
}

/// The most the still provider's decode of `file` holds beyond its output:
/// image-webp's buffer and what `read_image` allocates beside it, then for
/// an opaque image the RGBA it becomes. Also whether it decoded.
fn held(file: &[u8]) -> (u64, bool) {
    let mut decoder = WebPDecoder::new(Cursor::new(file)).unwrap();
    let (width, height) = decoder.dimensions();
    let count = decoder.output_buffer_size().unwrap();
    let baseline = LIVE.load(Ordering::Relaxed);
    PEAK.store(baseline, Ordering::Relaxed);
    let mut output = vec![0; count];
    let decoded = decoder.read_image(&mut output).is_ok();
    let held = (PEAK.load(Ordering::Relaxed) - baseline) as u64;
    if decoder.has_alpha() || !decoded {
        (held, decoded)
    } else {
        let rgba = 4 * u64::from(width) * u64::from(height);
        (held.max(count as u64 + rgba), decoded)
    }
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

/// A `VP8 ` chunk with `extra` zero bytes after its data, which image-webp
/// reads into its last partition and never decodes.
fn padded(vp8: &[u8], extra: usize) -> Vec<u8> {
    let mut payload = vp8[8..].to_vec();
    payload.resize(payload.len() + extra, 0);
    chunk(b"VP8 ", &payload)
}

/// The most an animated session holds while it decodes `file`'s first two
/// frames, or fails to, and the working set it declared.
fn animated(file: Vec<u8>) -> (u64, u64) {
    let source: Box<dyn ByteSource> = Box::new(Memory(file));
    let baseline = LIVE.load(Ordering::Relaxed);
    PEAK.store(baseline, Ordering::Relaxed);
    let mut session = AnimatedProvider::default().open(source).unwrap();
    let declared = session.describe().unwrap().peak_working_set;
    for index in 0..2 {
        let request = DecodeRequest {
            index,
            target: DecodeTarget::Full,
        };
        // A frame that fails to decode has already allocated.
        let _ = session.decode(&request, &mut Discard);
    }
    (declared, (PEAK.load(Ordering::Relaxed) - baseline) as u64)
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

#[test]
fn declared_working_sets_cover_what_lossy_decodes_hold() {
    let file = include_bytes!("../../../fixtures/webp-lossless/lossy-alpha.webp");
    let (alpha, vp8) = (find(file, b"ALPH"), find(file, b"VP8 "));
    let (width, height) = (512, 384);
    let animation = |frames: [&[Vec<u8>]; 2], flags| {
        riff(&[
            vp8x(flags, width, height),
            chunk(b"ANIM", &[0; 6]),
            anmf(width, height, frames[0]),
            anmf(width, height, frames[1]),
        ])
    };
    let padded_vp8 = |extra| padded(&vp8, extra);
    // A 16 by 16 keyframe of 118 bytes declaring seven 16 MiB partitions,
    // which image-webp allocates one at a time and fails at the first.
    let starved = chunk(b"VP8 ", &vp8::declaring(16, 16, &[0xff_ffff; 7], 4));
    let starved_animation = riff(&[
        vp8x(0x02, 16, 16),
        chunk(b"ANIM", &[0; 6]),
        anmf(16, 16, slice::from_ref(&starved)),
        anmf(16, 16, slice::from_ref(&starved)),
    ]);
    let (declared_starved, (held_starved, decoded)) = (
        declared(&riff(slice::from_ref(&starved))),
        held(&riff(slice::from_ref(&starved))),
    );
    assert!(!decoded && held_starved > 16 << 20);
    assert!(
        held_starved <= declared_starved && declared_starved <= held_starved + READING + (64 << 10),
        "starved: {held_starved} held, {declared_starved} declared"
    );
    // Padding a partition, which image-webp reads whole, makes a small
    // image hold far more than its pixels.
    for (case, file) in [
        ("libwebp's lossy alpha", file.to_vec()),
        ("its colour alone", riff(slice::from_ref(&vp8))),
        ("padded", riff(&[padded_vp8(3 << 20)])),
        (
            "padded with alpha",
            riff(&[
                vp8x(0x10, width, height),
                alpha.clone(),
                padded_vp8(3 << 20),
            ]),
        ),
        (
            "an animation's padded first frame",
            animation([&[padded_vp8(9 << 20)], slice::from_ref(&vp8)], 0x02),
        ),
    ] {
        let (declared, (held, decoded)) = (declared(&file), held(&file));
        assert!(decoded, "{case}");
        assert!(held <= declared, "{case}: {held} held, {declared} declared");
        // Close enough not to refuse what fits.
        assert!(
            declared <= held + held / 4 + READING + (64 << 10),
            "{case}: {held} held, {declared} declared"
        );
    }
    for (case, file) in [
        (
            "plain",
            animation([slice::from_ref(&vp8), slice::from_ref(&vp8)], 0x02),
        ),
        (
            "padded",
            animation([&[padded_vp8(9 << 20)], slice::from_ref(&vp8)], 0x02),
        ),
        (
            "padded with alpha",
            animation(
                [
                    &[alpha.clone(), padded_vp8(9 << 20)],
                    &[alpha.clone(), vp8.clone()],
                ],
                0x12,
            ),
        ),
        // An odd payload, whose padding byte would double a buffer that
        // the payload had just filled.
        (
            "padded to an odd length",
            animation(
                [
                    &[padded_vp8((9 << 20) + 1 - (vp8.len() % 2))],
                    slice::from_ref(&vp8),
                ],
                0x02,
            ),
        ),
        ("starved", starved_animation),
    ] {
        let (declared, held) = animated(file);
        assert!(
            held <= declared,
            "animated {case}: {held} held, {declared} declared"
        );
    }
}
