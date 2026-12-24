//! Lossless WebPs whose prefix codes make image-webp allocate far more
//! than their pixels: every provider that decodes WebP refuses them past
//! its budget, and counts them within it.
//!
//! Generated inputs under MIT OR Apache-2.0.

#[path = "../support/vp8.rs"]
mod vp8;
#[path = "../support/vp8l.rs"]
mod vp8l;

use std::sync::{Arc, Mutex};

use lt_format_api::{
    ByteSource, DecodeRequest, DecodeTarget, FormatProvider, Frame, FrameBuf, Limit,
    OutputContract, ProviderError, ReadError, Session,
};
use lt_image::{AnimatedProvider, ImageProvider, SvgProvider};
use vp8l::{LOSSY_VP8, adversarial, anmf, chunk, riff, still, vp8x};

/// Groups that make image-webp hold about 133 MiB.
const HUGE: u16 = 2000;
/// Groups that make it hold about 4.3 MiB.
const PRICED: u16 = 64;
/// What image-webp holds for each adversarial group: a 1,024-entry table
/// and a tree of 4,096 two-word nodes.
const GROUP_BYTES: u64 = 4 * 1024 + 4096 * 2 * (usize::BITS / 8) as u64;
const COLOUR: [u8; 4] = [10, 20, 30, 255];

/// Copies what `source` holds at `offset` into `bytes`.
fn read(source: &[u8], offset: u64, bytes: &mut [u8]) -> usize {
    let start = usize::try_from(offset)
        .unwrap_or(usize::MAX)
        .min(source.len());
    let len = bytes.len().min(source.len() - start);
    bytes[..len].copy_from_slice(&source[start..start + len]);
    len
}

struct Memory(Vec<u8>);

impl ByteSource for Memory {
    fn len(&self) -> Option<u64> {
        Some(self.0.len() as u64)
    }

    fn read_at(&self, offset: u64, bytes: &mut [u8]) -> Result<usize, ReadError> {
        Ok(read(&self.0, offset, bytes))
    }
}

/// A source whose bytes can change after open.
struct Swappable(Arc<Mutex<Vec<u8>>>);

impl ByteSource for Swappable {
    fn len(&self) -> Option<u64> {
        Some(self.0.lock().unwrap().len() as u64)
    }

    fn read_at(&self, offset: u64, bytes: &mut [u8]) -> Result<usize, ReadError> {
        Ok(read(&self.0.lock().unwrap(), offset, bytes))
    }
}

/// A session `provider` opened over `before`, whose source then holds
/// `after`.
fn swapped(mut provider: impl FormatProvider, before: Vec<u8>, after: Vec<u8>) -> Box<dyn Session> {
    let bytes = Arc::new(Mutex::new(before));
    let session = provider
        .open(Box::new(Swappable(Arc::clone(&bytes))))
        .unwrap();
    *bytes.lock().unwrap() = after;
    session
}

fn decode(session: &mut dyn Session, index: u32) -> Result<Frame, ProviderError> {
    let description = session.describe()?;
    let target = DecodeTarget::Full;
    let contract = OutputContract::for_request(&description, index, target, 64 << 20)?;
    let mut sink = FrameBuf::new(contract);
    session.decode(&DecodeRequest { index, target }, &mut sink)?;
    sink.finish()
}

/// An `ALPH` payload compressed losslessly with `groups` adversarial
/// groups, its alpha 200.
fn alpha(groups: u16) -> Vec<u8> {
    let mut payload = vec![1];
    payload.extend(adversarial(3, 2, groups, [0, 200, 0, 0]).write_headless());
    payload
}

fn anim() -> Vec<u8> {
    chunk(b"ANIM", &[0; 6])
}

#[test]
fn stills_refuse_prefix_codes_past_their_working_set() {
    let lossless = adversarial(16, 16, HUGE, COLOUR).write();
    let outcomes: Vec<_> = [
        ("simple", still(&lossless)),
        (
            "extended",
            riff(&[vp8x(0x10, 16, 16), chunk(b"VP8L", &lossless)]),
        ),
        (
            "lossy with lossless alpha",
            riff(&[
                vp8x(0x10, 3, 2),
                chunk(b"ALPH", &alpha(HUGE)),
                LOSSY_VP8.to_vec(),
            ]),
        ),
        (
            "an animation's first frame",
            riff(&[
                vp8x(0x12, 16, 16),
                anim(),
                anmf(16, 16, &[chunk(b"VP8L", &lossless)]),
            ]),
        ),
    ]
    .into_iter()
    .map(|(case, file)| {
        let opened = ImageProvider::default().open(Box::new(Memory(file)));
        (case, opened.err())
    })
    .collect();
    let refused = Some(ProviderError::LimitExceeded(Limit::Memory));
    assert!(
        outcomes.iter().all(|(_, outcome)| *outcome == refused),
        "{outcomes:?}"
    );
    let priced = still(&adversarial(16, 16, PRICED, COLOUR).write());
    let mut session = ImageProvider::default()
        .open(Box::new(Memory(priced)))
        .unwrap();
    let description = session.describe().unwrap();
    assert!(description.peak_working_set > u64::from(PRICED) * GROUP_BYTES);
    assert_eq!(decode(&mut *session, 0).unwrap().pixels, COLOUR.repeat(256));
}

#[test]
fn animations_count_lossless_frames_and_alpha_in_their_working_set() {
    let first = anmf(
        16,
        16,
        &[chunk(b"VP8L", &adversarial(16, 16, 1, COLOUR).write())],
    );
    let animation = |second| riff(&[vp8x(0x12, 16, 16), anim(), first.clone(), second]);
    let lossless = |groups| {
        let frame = adversarial(16, 16, groups, COLOUR).write();
        anmf(16, 16, &[chunk(b"VP8L", &frame)])
    };
    let lossy = |groups| anmf(3, 2, &[chunk(b"ALPH", &alpha(groups)), LOSSY_VP8.to_vec()]);
    // Past the budget, the animation opens as a still instead.
    let outcomes: Vec<_> = [("lossless", lossless(HUGE)), ("lossy", lossy(HUGE))]
        .into_iter()
        .map(|(case, second)| {
            let opened = AnimatedProvider::default().open(Box::new(Memory(animation(second))));
            (case, opened.err())
        })
        .collect();
    assert!(
        outcomes
            .iter()
            .all(|(_, outcome)| *outcome == Some(ProviderError::Unsupported)),
        "{outcomes:?}"
    );
    for second in [lossless(PRICED), lossy(PRICED)] {
        let mut session = AnimatedProvider::default()
            .open(Box::new(Memory(animation(second))))
            .unwrap();
        let description = session.describe().unwrap();
        assert!(description.peak_working_set > u64::from(PRICED) * GROUP_BYTES);
        assert_eq!(decode(&mut *session, 0).unwrap().pixels, COLOUR.repeat(256));
        assert_eq!(decode(&mut *session, 1).unwrap().pixels.len(), 16 * 16 * 4);
    }
}

#[test]
fn codes_that_grew_after_open_are_refused_at_decode() {
    let (small, large) = (
        adversarial(16, 16, 1, COLOUR).write(),
        adversarial(16, 16, PRICED, COLOUR).write(),
    );
    // Bytes past the bitstream are never read, so the chunk keeps its
    // length when the larger bitstream replaces it.
    let mut padded = small.clone();
    padded.resize(large.len(), 0);
    let refused = Some(ProviderError::LimitExceeded(Limit::Memory));
    let mut image = swapped(ImageProvider::default(), still(&padded), still(&large));
    assert_eq!(decode(&mut *image, 0).err(), refused);
    let animation = |second: &[u8]| {
        riff(&[
            vp8x(0x12, 16, 16),
            anim(),
            anmf(16, 16, &[chunk(b"VP8L", &small)]),
            anmf(16, 16, &[chunk(b"VP8L", second)]),
        ])
    };
    let mut animated = swapped(
        AnimatedProvider::default(),
        animation(&padded),
        animation(&large),
    );
    assert_eq!(
        decode(&mut *animated, 0).unwrap().pixels,
        COLOUR.repeat(256)
    );
    assert_eq!(decode(&mut *animated, 1).err(), refused);
}

#[test]
fn partitions_declared_after_open_are_refused_at_decode() {
    // Of the same length, the second declares a 16 MiB partition that its
    // payload cannot fill.
    let backed = vp8::declaring(16, 16, &[2, 2, 2], 6);
    let starved = vp8::declaring(16, 16, &[0xff_ffff, 2, 2], 6);
    assert_eq!(backed.len(), starved.len());
    let refused = Some(ProviderError::LimitExceeded(Limit::Memory));
    let mut image = swapped(
        ImageProvider::default(),
        riff(&[chunk(b"VP8 ", &backed)]),
        riff(&[chunk(b"VP8 ", &starved)]),
    );
    assert_eq!(decode(&mut *image, 0).err(), refused);
    let animation = |second: &[u8]| {
        riff(&[
            vp8x(0x02, 16, 16),
            anim(),
            anmf(3, 2, &[LOSSY_VP8.to_vec()]),
            anmf(16, 16, &[chunk(b"VP8 ", second)]),
        ])
    };
    let mut animated = swapped(
        AnimatedProvider::default(),
        animation(&backed),
        animation(&starved),
    );
    assert!(decode(&mut *animated, 0).is_ok());
    assert_eq!(decode(&mut *animated, 1).err(), refused);
}

#[test]
fn an_alpha_wider_than_any_keyframe_is_refused_unpriced() {
    // Priced as the frame's alpha, these codes would not fit; the frame is
    // refused before its alpha decodes, so they are not priced.
    let animation = riff(&[
        vp8x(0x12, 16_384, 16),
        anim(),
        anmf(
            16,
            16,
            &[chunk(b"VP8L", &adversarial(16, 16, 1, COLOUR).write())],
        ),
        anmf(
            16_384,
            1,
            &[chunk(b"ALPH", &alpha(HUGE)), LOSSY_VP8.to_vec()],
        ),
    ]);
    let mut session = AnimatedProvider::default()
        .open(Box::new(Memory(animation)))
        .unwrap();
    assert!(session.describe().unwrap().peak_working_set < 16 << 20);
    assert!(matches!(
        decode(&mut *session, 1),
        Err(ProviderError::Corrupt(message)) if message.contains("keyframe")
    ));
}

fn base64(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for group in bytes.chunks(3) {
        let value = group.iter().enumerate().fold(0u32, |sum, (at, &byte)| {
            sum | u32::from(byte) << (16 - 8 * at)
        });
        for at in 0..4 {
            out.push(if at <= group.len() {
                char::from(DIGITS[(value >> (18 - 6 * at) & 63) as usize])
            } else {
                '='
            });
        }
    }
    out
}

/// A 4 by 4 SVG that draws `webp` over its whole area.
fn render_svg(webp: &[u8]) -> Vec<u8> {
    let svg = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="4" height="4"><image width="4" height="4" xlink:href="data:image/webp;base64,{}"/></svg>"#,
        base64(webp)
    );
    let mut session = SvgProvider::default()
        .open(Box::new(Memory(svg.into_bytes())))
        .unwrap();
    decode(&mut *session, 0).unwrap().pixels
}

#[test]
fn svg_drops_embedded_webps_whose_codes_pass_its_budget() {
    let huge = adversarial(16, 16, HUGE, COLOUR).write();
    // A bitstream the pre-scan refuses is dropped as well.
    for dropped in [&huge[..], &huge[..12]] {
        let pixels = render_svg(&still(dropped));
        assert!(pixels.iter().all(|&byte| byte == 0), "the WebP was drawn");
    }
    let drawn = render_svg(&still(&adversarial(16, 16, PRICED, COLOUR).write()));
    assert_eq!(&drawn[20..24], COLOUR);
}
