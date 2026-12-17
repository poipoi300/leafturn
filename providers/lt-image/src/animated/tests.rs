use std::io::Read as _;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use lt_format_api::{
    AlphaMode, Blend, ByteSource, DecodeRequest, DecodeTarget, Description, Disposal,
    FormatProvider, FrameBuf, Limit, MAX_FRAMES, MediaClass, OutputContract, PixelFormat,
    PlayCount, ProbeResult, ProviderError, ReadError, Session,
};

use super::fixtures::{self, BLUE, CLEAR, Frame, GREEN, LOSSY, RED};
use super::{AnimatedProvider, MAX_CANVAS_BYTES, SCORE, delay_ms};
use crate::tests::Bytes;

fn open(bytes: Vec<u8>) -> Result<Box<dyn Session>, ProviderError> {
    AnimatedProvider::default().open(Box::new(Bytes(bytes)))
}

fn frame(session: &mut dyn Session, index: u32) -> Result<Vec<[u8; 4]>, ProviderError> {
    let description = session.describe()?;
    let target = DecodeTarget::Full;
    let contract = OutputContract::for_request(&description, index, target, u64::MAX)?;
    let mut sink = FrameBuf::new(contract);
    session.decode(&DecodeRequest { index, target }, &mut sink)?;
    Ok(sink.finish()?.pixels.as_chunks::<4>().0.to_vec())
}

fn delays(description: &Description) -> Vec<u32> {
    description
        .frames
        .iter()
        .map(|frame| frame.delay_ms)
        .collect()
}

fn disposals(description: &Description) -> Vec<Disposal> {
    description
        .frames
        .iter()
        .map(|frame| frame.disposal)
        .collect()
}

fn blends(description: &Description) -> Vec<Blend> {
    description.frames.iter().map(|frame| frame.blend).collect()
}

/// Every frame decodes to the canvas the frames should leave, in order and
/// out of order.
fn plays_as_expected(session: &mut dyn Session, width: u32, height: u32, frames: &[Frame]) {
    let expected = fixtures::expected(width, height, frames);
    for (index, canvas) in expected.iter().enumerate() {
        let decoded = frame(session, u32::try_from(index).unwrap()).unwrap();
        assert_eq!(&decoded, canvas, "frame {index}");
    }
    let last = expected.len() - 1;
    for index in [last, 0, last, 1, 1, 0] {
        let decoded = frame(session, u32::try_from(index).unwrap()).unwrap();
        assert_eq!(decoded, expected[index], "seek to {index}");
    }
}

/// Frames at even offsets, as WebP stores them, on a 4 by 2 canvas.
fn even_frames() -> Vec<Frame> {
    vec![
        Frame::solid(0, 0, 4, 2, RED, 30),
        Frame::solid(2, 0, 2, 2, BLUE, 30).disposing(Disposal::Background),
    ]
}

/// Four frames that exercise each disposal on a 4 by 2 canvas.
fn disposal_frames() -> Vec<Frame> {
    vec![
        Frame::solid(0, 0, 4, 2, RED, 0),
        Frame::solid(2, 0, 2, 2, BLUE, 10).disposing(Disposal::Background),
        Frame::solid(0, 1, 2, 1, GREEN, 20).disposing(Disposal::Previous),
        Frame::solid(1, 0, 2, 1, BLUE, 1000),
    ]
}

#[test]
fn signatures_that_may_animate_claim_above_the_still_providers() {
    let mut provider = AnimatedProvider::default();
    assert_eq!(provider.info().id, AnimatedProvider::ID);
    assert_eq!(provider.info().media, [MediaClass::AnimatedRaster]);
    let claims = |provider: &mut AnimatedProvider, head: &[u8]| provider.probe(head, None).unwrap();
    let gif = fixtures::gif(4, 2, &disposal_frames(), None);
    let apng = fixtures::apng(4, 2, &disposal_frames(), 0, None);
    let webp = fixtures::webp(4, 2, &even_frames(), 0);
    for head in [&gif[..], &apng, &webp] {
        assert_eq!(
            claims(&mut provider, head),
            ProbeResult {
                score: SCORE,
                media: MediaClass::AnimatedRaster,
                access: lt_format_api::AccessClass::Random,
            }
        );
    }
    let mut still_png = Vec::new();
    image::RgbaImage::new(2, 2)
        .write_to(
            &mut std::io::Cursor::new(&mut still_png),
            image::ImageFormat::Png,
        )
        .unwrap();
    let mut still_webp = Vec::new();
    image::RgbaImage::new(2, 2)
        .write_to(
            &mut std::io::Cursor::new(&mut still_webp),
            image::ImageFormat::WebP,
        )
        .unwrap();
    for head in [&still_png[..], &still_webp, b"garbage", &apng[..20]] {
        let claimed = claims(&mut provider, head) != ProbeResult::NOT_MINE;
        // A PNG head that ends before acTL or IDAT may still animate.
        assert_eq!(claimed, head == &apng[..20], "{head:?}");
    }
}

#[test]
fn gif_frames_keep_their_delays_disposal_and_play_count() {
    let frames = disposal_frames();
    let mut session = open(fixtures::gif(4, 2, &frames, Some(2))).unwrap();
    let description = session.describe().unwrap();
    assert_eq!((description.width, description.height), (4, 2));
    assert_eq!(
        (description.format, description.alpha),
        (PixelFormat::Rgba8, AlphaMode::Straight)
    );
    assert_eq!(
        delays(&description),
        [0, 10, 20, 1000],
        "declared, before display norms"
    );
    assert_eq!(
        disposals(&description),
        [
            Disposal::None,
            Disposal::Background,
            Disposal::Previous,
            Disposal::None
        ]
    );
    assert_eq!(blends(&description), [Blend::Over; 4]);
    assert_eq!(
        description.plays,
        PlayCount::Times(3),
        "two repeats after the first play"
    );
    assert!(description.modes.full && !description.modes.scaled && !description.vector);
    // The canvas and the area it saves, the largest frame and its indices,
    // and the frame tables.
    assert_eq!(
        description.peak_working_set,
        2 * 32 + 32 + 8 + tables(4, 0) + (1 << 20)
    );
    assert!(description.clone().checked().is_ok());
    plays_as_expected(&mut *session, 4, 2, &frames);

    let forever = open(fixtures::gif(4, 2, &frames, Some(0)))
        .unwrap()
        .describe()
        .unwrap();
    assert_eq!(forever.plays, PlayCount::Forever);
    let once = open(fixtures::gif(4, 2, &frames, None))
        .unwrap()
        .describe()
        .unwrap();
    assert_eq!(once.plays, PlayCount::ONCE);
}

#[test]
fn gif_transparency_blends_and_frames_past_the_screen_are_cut() {
    let mut hole = Frame::solid(0, 0, 2, 2, BLUE, 50);
    hole.pixels[0] = CLEAR;
    let frames = [
        Frame::solid(0, 0, 3, 2, RED, 50),
        hole,
        // Declared 4 by 4 from (2, 1) on a 3 by 2 screen: one pixel shows.
        Frame::solid(2, 1, 4, 4, GREEN, 50),
        // Wholly past the right and the bottom edges: nothing shows.
        Frame::solid(5, 0, 2, 2, BLUE, 50).disposing(Disposal::Background),
        Frame::solid(0, 9, 2, 2, BLUE, 50).disposing(Disposal::Previous),
    ];
    let mut session = open(fixtures::gif(3, 2, &frames, None)).unwrap();
    plays_as_expected(&mut *session, 3, 2, &frames);
    for index in [2, 4] {
        assert_eq!(
            frame(&mut *session, index).unwrap(),
            [RED, BLUE, RED, BLUE, BLUE, GREEN]
        );
    }
}

#[test]
fn a_gif_cut_short_keeps_every_frame_whose_data_ended() {
    let frames = disposal_frames();
    let expected = fixtures::expected(4, 2, &frames);
    let whole = fixtures::gif(4, 2, &frames, None);
    // Every image carries its own palette, so the first three frames' GIF,
    // less its trailer, ends where the fourth image's blocks begin: its
    // control extension (8 bytes), descriptor (10), palette (6), LZW code
    // size (1), then its data's sub-blocks.
    let three = fixtures::gif(4, 2, &frames[..3], None);
    let fourth = three.len() - 1;
    assert_eq!(whole[..fourth], three[..fourth]);
    let mut ends: Vec<(usize, usize)> = [0, 1, 8, 12, 20, 24, 25, 26]
        .map(|into| (fourth + into, 3))
        .into();
    // Without its data's terminator, three; without only the trailer, four.
    ends.extend([(whole.len() - 2, 3), (whole.len() - 1, 4)]);
    for (end, whole_frames) in ends {
        let mut session = open(whole[..end].to_vec()).unwrap();
        let kept = session.describe().unwrap().frames.len();
        assert_eq!(kept, whole_frames, "cut at {end} of {}", whole.len());
        for (index, expected) in expected.iter().enumerate().take(kept) {
            let index = u32::try_from(index).unwrap();
            assert_eq!(&frame(&mut *session, index).unwrap(), expected);
        }
    }
    // A block the decoder does not know ends the stream as the trailer does.
    let mut unknown = three;
    unknown[fourth] = 0x99;
    assert_eq!(open(unknown).unwrap().describe().unwrap().frames.len(), 3);
}

#[test]
fn single_frame_damaged_or_oversized_gifs_open_as_stills() {
    let one = fixtures::gif(2, 2, &[Frame::solid(0, 0, 2, 2, RED, 0)], None);
    assert!(matches!(open(one), Err(ProviderError::Unsupported)));
    let frames = disposal_frames();
    let whole = fixtures::gif(4, 2, &frames, None);
    // Cut inside the last frame's data: three whole frames remain.
    let mut cut = open(whole[..whole.len() - 3].to_vec()).unwrap();
    assert_eq!(cut.describe().unwrap().frames.len(), 3);
    assert_eq!(
        frame(&mut *cut, 2).unwrap(),
        fixtures::expected(4, 2, &frames)[2]
    );
    // Cut inside the first frame: nothing to animate.
    assert!(matches!(
        open(whole[..40].to_vec()),
        Err(ProviderError::Unsupported)
    ));
    assert!(matches!(
        open(whole[..12].to_vec()),
        Err(ProviderError::Unsupported)
    ));
    // A canvas over the animation budget plays as a still.
    let side = u16::try_from((MAX_CANVAS_BYTES / 4).isqrt() + 1).unwrap();
    let big = fixtures::gif(side, side, &frames, None);
    assert!(matches!(open(big), Err(ProviderError::Unsupported)));
    let empty = fixtures::gif(0, 2, &frames[..1], None);
    assert!(matches!(open(empty), Err(ProviderError::Unsupported)));
}

#[test]
fn apng_frames_blend_dispose_and_count_plays_as_declared() {
    let frames = vec![
        Frame::solid(0, 0, 4, 2, RED, 40),
        Frame::solid(1, 0, 2, 2, BLUE, 25)
            .disposing(Disposal::Previous)
            .blending(Blend::Source),
        Frame::solid(0, 0, 2, 1, CLEAR, 1)
            .disposing(Disposal::Background)
            .blending(Blend::Source),
        Frame::solid(2, 1, 2, 1, GREEN, 65_535),
    ];
    let mut session = open(fixtures::apng(4, 2, &frames, 2, None)).unwrap();
    let description = session.describe().unwrap();
    assert_eq!(delays(&description), [40, 25, 1, 65_535]);
    assert_eq!(
        blends(&description),
        [Blend::Over, Blend::Source, Blend::Source, Blend::Over]
    );
    assert_eq!(description.plays, PlayCount::Times(2));
    plays_as_expected(&mut *session, 4, 2, &frames);
    let forever = open(fixtures::apng(4, 2, &frames, 0, None))
        .unwrap()
        .describe()
        .unwrap();
    assert_eq!(forever.plays, PlayCount::Forever);
}

#[test]
fn a_separate_apng_default_image_is_not_a_frame() {
    let frames = [
        Frame::solid(0, 0, 2, 2, BLUE, 30).disposing(Disposal::Previous),
        Frame::solid(1, 1, 1, 1, GREEN, 30),
    ];
    let mut session = open(fixtures::apng(2, 2, &frames, 1, Some(RED))).unwrap();
    let description = session.describe().unwrap();
    assert_eq!(description.frames.len(), 2);
    // A first frame that disposes to previous disposes to background.
    assert_eq!(description.frames[0].disposal, Disposal::Background);
    assert_eq!(frame(&mut *session, 0).unwrap(), [BLUE; 4]);
    assert_eq!(
        frame(&mut *session, 1).unwrap(),
        [CLEAR, CLEAR, CLEAR, GREEN]
    );
}

/// Rewrites a field of the `index`th `fcTL` payload and updates its CRC.
fn patch_fctl(png: &mut [u8], index: usize, at: usize, bytes: &[u8]) {
    let kind_at = png
        .windows(4)
        .enumerate()
        .filter(|(_, window)| window == b"fcTL")
        .nth(index)
        .unwrap()
        .0;
    let start = kind_at + 4;
    png[start + at..start + at + bytes.len()].copy_from_slice(bytes);
    let crc = crc32fast::hash(&png[kind_at..start + 26]);
    png[start + 26..start + 30].copy_from_slice(&crc.to_be_bytes());
}

#[test]
fn apng_controls_outside_the_specification_are_refused() {
    let frames = disposal_frames();
    let apng = fixtures::apng(4, 2, &frames, 0, None);
    let mut outside = apng.clone();
    patch_fctl(&mut outside, 1, 12, &9u32.to_be_bytes());
    assert!(matches!(open(outside), Err(ProviderError::Corrupt(_))));
    let mut small_default = apng.clone();
    patch_fctl(&mut small_default, 0, 4, &3u32.to_be_bytes());
    assert!(matches!(
        open(small_default),
        Err(ProviderError::Corrupt(_))
    ));
    for at in [24, 25] {
        let mut unknown = apng.clone();
        patch_fctl(&mut unknown, 1, at, &[7]);
        assert!(
            matches!(open(unknown), Err(ProviderError::Corrupt(_))),
            "byte {at}"
        );
    }
    let mut short = apng.clone();
    let fctl = short
        .windows(4)
        .position(|window| window == b"fcTL")
        .unwrap();
    short[fctl - 4..fctl].copy_from_slice(&25u32.to_be_bytes());
    assert!(matches!(open(short), Err(ProviderError::Corrupt(_))));
    let mut huge = apng.clone();
    huge[fctl - 4..fctl].copy_from_slice(&u32::MAX.to_be_bytes());
    assert!(matches!(open(huge), Err(ProviderError::Corrupt(_))));
    // A zero denominator means hundredths of a second.
    let mut hundredths = apng;
    patch_fctl(&mut hundredths, 1, 20, &[0, 5, 0, 0]);
    let description = open(hundredths).unwrap().describe().unwrap();
    assert_eq!(description.frames[1].delay_ms, 50);
}

#[test]
fn a_second_ihdr_is_refused_and_frames_decode_on_the_priced_canvas() {
    let apng = fixtures::apng(4, 2, &disposal_frames(), 0, None);
    // The decoder would size its rows from a first IHDR of 4,096 pixels
    // square, while the frames fit the 4 by 2 one after it.
    let mut first = apng[8..33].to_vec();
    first[8..12].copy_from_slice(&4096u32.to_be_bytes());
    first[12..16].copy_from_slice(&4096u32.to_be_bytes());
    let doubled = [&apng[..8], &first, &apng[8..]].concat();
    assert!(matches!(open(doubled), Err(ProviderError::Corrupt(_))));
    // A decoder whose canvas is not the one priced allocates no rows.
    assert!(matches!(
        super::apng::frames(&shared(apng.clone()), (2, 2), u64::MAX),
        Err(ProviderError::Corrupt(_))
    ));
    assert!(super::apng::frames(&shared(apng), (4, 2), u64::MAX).is_ok());
}

/// A 1 by 1 APNG of `count` frames whose `acTL` declares `declared`, for
/// the scan alone: control CRCs are valid and the image data is not.
fn apng_of(count: u32, declared: u32) -> Vec<u8> {
    let chunk = |kind: &[u8; 4], payload: &[u8]| {
        let mut out = u32::try_from(payload.len()).unwrap().to_be_bytes().to_vec();
        out.extend_from_slice(kind);
        out.extend_from_slice(payload);
        let crc = crc32fast::hash(&out[4..]);
        out.extend_from_slice(&crc.to_be_bytes());
        out
    };
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    out.extend(chunk(b"IHDR", &[0, 0, 0, 1, 0, 0, 0, 1, 8, 6, 0, 0, 0]));
    out.extend(chunk(b"acTL", &[declared.to_be_bytes(), [0; 4]].concat()));
    for index in 0..count {
        let mut control = (2 * index).to_be_bytes().to_vec();
        for field in [1u32, 1, 0, 0] {
            control.extend_from_slice(&field.to_be_bytes());
        }
        control.extend_from_slice(&[0, 1, 0, 10, 0, 0]);
        out.extend(chunk(b"fcTL", &control));
        if index == 0 {
            out.extend(chunk(b"IDAT", &[0; 8]));
        } else {
            out.extend(chunk(
                b"fdAT",
                &[(2 * index + 1).to_be_bytes(), [0; 4]].concat(),
            ));
        }
    }
    out.extend(chunk(b"IEND", &[]));
    out
}

#[test]
fn an_actl_the_decoder_ignores_leaves_the_png_a_still() {
    let frames = disposal_frames();
    let apng = fixtures::apng(4, 2, &frames, 0, None);
    let at = apng
        .windows(4)
        .position(|window| window == b"acTL")
        .unwrap();
    let declaring = |count: u32, plays: u32| {
        let mut file = apng.clone();
        file[at + 4..at + 8].copy_from_slice(&count.to_be_bytes());
        file[at + 8..at + 12].copy_from_slice(&plays.to_be_bytes());
        let crc = crc32fast::hash(&file[at..at + 12]);
        file[at + 12..at + 16].copy_from_slice(&crc.to_be_bytes());
        file
    };
    // The specification caps both counts at 2^31 - 1 and forbids no frames;
    // the decoder ignores such a chunk and reads the file as a still.
    for (count, plays) in [(0, 0), (0x8000_0000, 0), (u32::MAX, 0), (4, 0x8000_0000)] {
        assert!(
            matches!(
                open(declaring(count, plays)),
                Err(ProviderError::Unsupported)
            ),
            "{count} frames, {plays} plays"
        );
    }
    // A wrong-length `acTL` is also ignored by the decoder, leaving a still.
    let mut short_actl = Vec::new();
    short_actl.extend_from_slice(&4u32.to_be_bytes());
    short_actl.extend_from_slice(b"acTL");
    short_actl.extend_from_slice(&2u32.to_be_bytes());
    let crc = crc32fast::hash(&short_actl[4..12]);
    short_actl.extend_from_slice(&crc.to_be_bytes());
    let wrong_len = [&apng[..at - 4], &short_actl, &apng[at + 16..]].concat();
    assert!(matches!(open(wrong_len), Err(ProviderError::Unsupported)));
    // An ignored `acTL` followed by a valid one before `IDAT` still animates,
    // whether the ignored one had a zero count or the wrong length.
    let mut zero_actl = Vec::new();
    zero_actl.extend_from_slice(&8u32.to_be_bytes());
    zero_actl.extend_from_slice(b"acTL");
    zero_actl.extend_from_slice(&[0; 8]);
    let crc = crc32fast::hash(&zero_actl[4..16]);
    zero_actl.extend_from_slice(&crc.to_be_bytes());
    for ignored in [&zero_actl[..], &short_actl[..]] {
        let followed = [&apng[..at - 4], ignored, &apng[at - 4..]].concat();
        let mut session = open(followed).unwrap();
        assert_eq!(session.describe().unwrap().frames.len(), frames.len());
        for (index, expected) in fixtures::expected(4, 2, &frames).iter().enumerate() {
            let index = u32::try_from(index).unwrap();
            assert_eq!(&frame(&mut *session, index).unwrap(), expected);
        }
    }
    // A count within the cap but past the frames present plays those.
    let mut session = open(declaring(0x7FFF_FFFF, 0x7FFF_FFFF)).unwrap();
    let description = session.describe().unwrap();
    assert_eq!(description.plays, PlayCount::Times(0x7FFF_FFFF));
    assert_eq!(description.frames.len(), frames.len());
    for (index, expected) in fixtures::expected(4, 2, &frames).iter().enumerate() {
        let index = u32::try_from(index).unwrap();
        assert_eq!(&frame(&mut *session, index).unwrap(), expected);
    }
}

/// Byte offset of the CRC for the `index`th chunk of `kind`.
fn chunk_crc_at(png: &[u8], kind: &[u8; 4], index: usize) -> usize {
    let mut at = 8;
    let mut seen = 0;
    loop {
        let len = u32::from_be_bytes(png[at..at + 4].try_into().unwrap()) as usize;
        if &png[at + 4..at + 8] == kind {
            if seen == index {
                return at + 8 + len;
            }
            seen += 1;
        }
        at += 12 + len;
    }
}

fn corrupt_chunk_crc(png: &mut [u8], kind: &[u8; 4], index: usize) {
    let at = chunk_crc_at(png, kind, index);
    png[at + 3] ^= 0xFF;
}

#[test]
fn an_actl_with_a_bad_crc_counts_as_absent() {
    let frames = disposal_frames();
    let apng = fixtures::apng(4, 2, &frames, 0, None);
    let mut bad = apng.clone();
    corrupt_chunk_crc(&mut bad, b"acTL", 0);
    // `png 0.18.1` skips the bad-CRC ancillary `acTL` and sees a still.
    let reader = png::Decoder::new(std::io::Cursor::new(&bad))
        .read_info()
        .unwrap();
    assert!(reader.info().animation_control().is_none());
    assert!(matches!(open(bad), Err(ProviderError::Unsupported)));

    // A bad-CRC `acTL` before a valid one still animates, as does a bad-CRC
    // `acTL` after a valid one before `IDAT`.
    let at = apng
        .windows(4)
        .position(|window| window == b"acTL")
        .unwrap()
        - 4;
    let mut bad_actl = apng[at..at + 20].to_vec();
    bad_actl[19] ^= 0xFF;
    for (label, file) in [
        (
            "bad acTL before valid acTL",
            [&apng[..at], &bad_actl, &apng[at..]].concat(),
        ),
        (
            "valid acTL before bad acTL",
            [&apng[..at + 20], &bad_actl, &apng[at + 20..]].concat(),
        ),
    ] {
        let mut session = open(file).unwrap_or_else(|err| panic!("{label}: {err:?}"));
        assert_eq!(session.describe().unwrap().frames.len(), frames.len());
        plays_as_expected(&mut *session, 4, 2, &frames);
    }

    // A bad-CRC `acTL`, then the default frame's `fcTL`, then a valid `acTL`
    // before `IDAT`, also animates in `png 0.18.1`.
    let idat = apng
        .windows(4)
        .position(|window| window == b"IDAT")
        .unwrap()
        - 4;
    let valid_actl = &apng[at..at + 20];
    let reordered = [
        &apng[..at],
        &bad_actl,
        &apng[at + 20..idat],
        valid_actl,
        &apng[idat..],
    ]
    .concat();
    let mut session = open(reordered).unwrap();
    assert_eq!(session.describe().unwrap().frames.len(), frames.len());
    plays_as_expected(&mut *session, 4, 2, &frames);
}

#[test]
fn an_fctl_with_a_bad_crc_stops_the_walk_and_keeps_earlier_frames_whole() {
    let frames = disposal_frames();
    let apng = fixtures::apng(4, 2, &frames, 0, None);

    // Establish what `png 0.18.1` does on `fdAT` after a skipped bad-CRC
    // `fcTL`: frame 0 and frame 1 decode cleanly, then frame 2's `fdAT`
    // fails with `UnexpectedRestartOfDataChunkSequence`.
    let mut bad_third = apng.clone();
    corrupt_chunk_crc(&mut bad_third, b"fcTL", 2);
    let mut reader = png::Decoder::new(std::io::Cursor::new(&bad_third))
        .read_info()
        .unwrap();
    let mut buf = vec![0; reader.output_buffer_size().unwrap()];
    assert!(reader.next_frame(&mut buf).is_ok(), "frame 0 decodes");
    assert!(reader.next_frame(&mut buf).is_ok(), "frame 1 decodes");
    let err = reader.next_frame(&mut buf).unwrap_err();
    assert!(
        err.to_string().contains("Unexpected restart"),
        "unexpected png error on fdAT after bad-CRC fcTL: {err}"
    );

    // Scan stops at the bad-CRC third `fcTL` and keeps the two frames before it.
    let mut session = open(bad_third).unwrap();
    assert_eq!(session.describe().unwrap().frames.len(), 2);
    plays_as_expected(&mut *session, 4, 2, &frames[..2]);

    // Same for a separate default image: the two frames before the third
    // `fcTL` stay playable.
    let mut sep_bad_third = fixtures::apng(4, 2, &frames, 0, Some(RED));
    corrupt_chunk_crc(&mut sep_bad_third, b"fcTL", 2);
    let mut session = open(sep_bad_third).unwrap();
    assert_eq!(session.describe().unwrap().frames.len(), 2);
    plays_as_expected(&mut *session, 4, 2, &frames[..2]);

    // A bad-CRC `fcTL` on frame 0 or frame 1 leaves fewer than two frames,
    // so the file opens as a still.
    for index in [0, 1] {
        let mut bad = apng.clone();
        corrupt_chunk_crc(&mut bad, b"fcTL", index);
        assert!(
            matches!(open(bad), Err(ProviderError::Unsupported)),
            "bad fcTL {index} must open as a still"
        );
    }

    // Even if a bit flip in the third `fcTL` also corrupts `dispose_op`, the
    // bad CRC takes precedence so the two whole frames before it still play.
    let mut bad_payload = apng.clone();
    let fctl2 = bad_payload
        .windows(4)
        .enumerate()
        .filter(|(_, window)| window == b"fcTL")
        .nth(2)
        .unwrap()
        .0
        + 4;
    bad_payload[fctl2 + 24] = 7;
    let mut session = open(bad_payload).unwrap();
    assert_eq!(session.describe().unwrap().frames.len(), 2);
    plays_as_expected(&mut *session, 4, 2, &frames[..2]);

    // A valid `fcTL` with no `fdAT`, followed by a bad-CRC `fcTL`, must not
    // keep the data-less frame.
    let mut without_fdat2 = apng.clone();
    let fdat2_start = without_fdat2
        .windows(4)
        .enumerate()
        .filter(|(_, window)| window == b"fdAT")
        .nth(1)
        .unwrap()
        .0
        - 4;
    let fdat2_len = u32::from_be_bytes(
        without_fdat2[fdat2_start..fdat2_start + 4]
            .try_into()
            .unwrap(),
    ) as usize;
    without_fdat2.drain(fdat2_start..fdat2_start + 12 + fdat2_len);
    corrupt_chunk_crc(&mut without_fdat2, b"fcTL", 3);
    let mut session = open(without_fdat2).unwrap();
    assert_eq!(session.describe().unwrap().frames.len(), 2);
    plays_as_expected(&mut *session, 4, 2, &frames[..2]);

    // An `eXIf` chunk after the last kept frame's data and before the bad-CRC
    // `fcTL` is never read by the decoder and must not inflate the working set.
    let mut plain_two = apng.clone();
    corrupt_chunk_crc(&mut plain_two, b"fcTL", 2);
    let base_ws = working_set(plain_two.clone());
    let with_exif = png_with(&plain_two, b"fcTL", 2, b"eXIf", 1 << 20);
    assert_eq!(working_set(with_exif), base_ws);
}

#[test]
fn a_truncated_fctl_crc_keeps_earlier_frames_whole() {
    let frames = disposal_frames();
    let mut file = fixtures::apng(4, 2, &frames, 0, None);
    let crc_at = chunk_crc_at(&file, b"fcTL", 2);
    file.truncate(crc_at + 3);

    let mut session = open(file).unwrap();
    assert_eq!(session.describe().unwrap().frames.len(), 2);
    plays_as_expected(&mut *session, 4, 2, &frames[..2]);
}

#[test]
fn apngs_past_the_frame_cap_open_as_stills() {
    let cap = u32::try_from(MAX_FRAMES).unwrap();
    let frames = |bytes| open(bytes).map(|mut session| session.describe().unwrap().frames.len());
    assert_eq!(frames(apng_of(cap, cap)), Ok(MAX_FRAMES));
    assert_eq!(
        frames(apng_of(cap + 1, cap + 1)),
        Err(ProviderError::Unsupported)
    );
    // Frames past the declared count are not part of the animation.
    assert_eq!(frames(apng_of(cap + 1, cap)), Ok(MAX_FRAMES));
    assert_eq!(frames(apng_of(cap, 2)), Ok(2));
    // A control after the last declared frame shows its data is whole.
    let cut = apng_of(3, 2);
    assert_eq!(frames(cut[..cut.len() - 12].to_vec()), Ok(2));
    let cut = apng_of(3, 3);
    assert_eq!(frames(cut[..cut.len() - 12].to_vec()), Ok(2));
    // A second `acTL` before the image data, which could lower the count
    // after the controls it allowed were kept, leaves the file a still.
    let file = apng_of(5, 5);
    let actl = file
        .windows(4)
        .position(|window| window == b"acTL")
        .unwrap()
        - 4;
    let mut second = [&[0, 0, 0, 8][..], b"acTL", &[0, 0, 0, 2, 0, 0, 0, 0]].concat();
    let crc = crc32fast::hash(&second[4..]);
    second.extend_from_slice(&crc.to_be_bytes());
    let doubled = [&file[..actl + 20], &second, &file[actl + 20..]].concat();
    assert_eq!(frames(doubled), Err(ProviderError::Unsupported));
}

#[test]
fn still_short_or_damaged_pngs_are_left_to_the_png_provider() {
    let mut still = Vec::new();
    image::RgbaImage::new(2, 2)
        .write_to(
            &mut std::io::Cursor::new(&mut still),
            image::ImageFormat::Png,
        )
        .unwrap();
    assert!(matches!(open(still), Err(ProviderError::Unsupported)));
    let one = fixtures::apng(2, 2, &[Frame::solid(0, 0, 2, 2, RED, 10)], 0, None);
    assert!(matches!(open(one), Err(ProviderError::Unsupported)));
    let frames = disposal_frames();
    let apng = fixtures::apng(4, 2, &frames, 0, None);
    // Without IEND, the last frame may be incomplete and is dropped.
    let cut = apng[..apng.len() - 12].to_vec();
    assert_eq!(open(cut).unwrap().describe().unwrap().frames.len(), 3);
    assert!(matches!(
        open(apng[..60].to_vec()),
        Err(ProviderError::Unsupported)
    ));
    let mut zero = apng.clone();
    zero[16..20].copy_from_slice(&0u32.to_be_bytes());
    assert!(matches!(open(zero), Err(ProviderError::Corrupt(_))));
    let mut wrong = apng;
    wrong[0] = 0;
    assert!(matches!(super::apng::scan(&shared(wrong)), Ok(None)));
}

#[test]
fn grayscale_apng_frames_expand_to_rgba() {
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, 2, 1);
    encoder.set_color(png::ColorType::GrayscaleAlpha);
    encoder.set_animated(2, 1).unwrap();
    let mut writer = encoder.write_header().unwrap();
    writer.write_image_data(&[10, 255, 20, 0]).unwrap();
    writer.write_image_data(&[30, 255, 40, 255]).unwrap();
    writer.finish().unwrap();
    let mut session = open(out).unwrap();
    assert_eq!(
        frame(&mut *session, 0).unwrap(),
        [[10, 10, 10, 255], [20, 20, 20, 0]]
    );
    assert_eq!(
        frame(&mut *session, 1).unwrap(),
        [[30, 30, 30, 255], [40, 40, 40, 255]]
    );
}

#[test]
fn webp_frames_blend_dispose_and_count_loops_as_declared() {
    let frames = vec![
        Frame::solid(0, 0, 4, 2, RED, 70),
        Frame::solid(2, 0, 2, 2, BLUE, 0).disposing(Disposal::Background),
        Frame::solid(0, 0, 2, 2, GREEN, 5).blending(Blend::Source),
        Frame::solid(2, 0, 2, 2, CLEAR, 9).blending(Blend::Source),
    ];
    let mut session = open(fixtures::webp(4, 2, &frames, 3)).unwrap();
    let description = session.describe().unwrap();
    assert_eq!(delays(&description), [70, 0, 5, 9]);
    assert_eq!(
        disposals(&description),
        [
            Disposal::None,
            Disposal::Background,
            Disposal::None,
            Disposal::None
        ]
    );
    assert_eq!(description.plays, PlayCount::Times(3));
    plays_as_expected(&mut *session, 4, 2, &frames);
    let forever = open(fixtures::webp(4, 2, &frames, 0))
        .unwrap()
        .describe()
        .unwrap();
    assert_eq!(forever.plays, PlayCount::Forever);
}

fn lossy_gray() -> [u8; 4] {
    let mut riff = b"RIFF\x24\0\0\0WEBP".to_vec();
    riff.extend_from_slice(LOSSY);
    let mut decoder = image_webp::WebPDecoder::new(std::io::Cursor::new(riff)).unwrap();
    let mut rgb = [0; 18];
    decoder.read_image(&mut rgb).unwrap();
    [rgb[0], rgb[1], rgb[2], 255]
}

#[test]
fn lossy_webp_frames_with_and_without_alpha_composite() {
    let base = Frame::solid(0, 0, 4, 2, RED, 10);
    let gray = Frame::solid(0, 0, 3, 2, CLEAR, 10);
    let mut alpha = vec![0];
    alpha.extend([255, 0, 255, 0, 255, 0]);
    let mut masked = super::fixtures::chunk(b"ALPH", &alpha);
    masked.extend_from_slice(LOSSY);
    let mut unknown = super::fixtures::chunk(b"XYZW", b"ignored");
    unknown.extend_from_slice(LOSSY);
    let webp = fixtures::webp_container(
        4,
        2,
        1,
        &[
            (fixtures::anmf_header(&base), fixtures::lossless(&base)),
            (fixtures::anmf_header(&gray), masked),
            (
                fixtures::anmf_header(&gray.clone().blending(Blend::Source)),
                unknown,
            ),
        ],
    );
    let mut session = open(webp).unwrap();
    let g = lossy_gray();
    assert_eq!(
        frame(&mut *session, 1).unwrap(),
        [g, RED, g, RED, RED, g, RED, RED]
    );
    assert_eq!(
        frame(&mut *session, 2).unwrap(),
        [g, g, g, RED, g, g, g, RED]
    );
    // A keyframe larger than its frame is refused before image-webp sizes
    // its planes from it, with alpha or without.
    let mut huge = LOSSY.to_vec();
    huge[14..18].copy_from_slice(&[0xff, 0x3f, 0xff, 0x3f]);
    let mut masked_huge = super::fixtures::chunk(b"ALPH", &alpha);
    masked_huge.extend_from_slice(&huge);
    for image in [masked_huge, huge] {
        let webp = fixtures::webp_container(
            4,
            2,
            1,
            &[
                (fixtures::anmf_header(&base), fixtures::lossless(&base)),
                (fixtures::anmf_header(&gray), image),
            ],
        );
        let mut session = open(webp).unwrap();
        assert!(matches!(
            frame(&mut *session, 1),
            Err(ProviderError::Corrupt(message)) if message.contains("keyframe")
        ));
    }
}

/// The frame tables of `frames` frames whose bitstream entries take
/// `streams` bytes each.
fn tables(frames: u64, streams: u64) -> u64 {
    let entry = 3 * (size_of::<super::apng::ScanEntry>() as u64 + streams)
        + size_of::<super::FrameInfo>() as u64
        + 2 * size_of::<lt_format_api::FrameTiming>() as u64;
    frames * entry
}

#[test]
fn working_sets_count_frames_past_the_screen_and_each_codec_s_buffers() {
    let rgba = |frame: &Frame| u64::from(frame.width * frame.height * 4);
    // A GIF frame may be declared larger than its screen: its pixels and
    // its plane of palette indices count, not the screen's, with the
    // 8-byte plane of the first frame that the second outgrows.
    let frames = [
        Frame::solid(0, 0, 2, 2, RED, 10),
        Frame::solid(0, 0, 64, 64, BLUE, 10),
    ];
    let mut gif = fixtures::gif(2, 2, &frames, None);
    let description = open(gif.clone()).unwrap().describe().unwrap();
    assert_eq!(
        description.peak_working_set,
        2 * 16 + 64 * 64 * 4 + 8 + 64 * 64 + tables(2, 0) + (1 << 20)
    );
    // Declared 6000 by 6000, that frame needs more than the host allows,
    // so the GIF opens as a still.
    let descriptor = gif
        .windows(9)
        .position(|bytes| bytes == [0x2c, 0, 0, 0, 0, 64, 0, 64, 0])
        .unwrap();
    gif[descriptor + 5..descriptor + 9].copy_from_slice(&[0x70, 0x17, 0x70, 0x17]);
    assert!(matches!(open(gif), Err(ProviderError::Unsupported)));
    // The png crate expands each frame into a whole-image buffer.
    let frames = even_frames();
    let mut apng = open(fixtures::apng(4, 2, &frames, 0, None)).unwrap();
    assert_eq!(
        apng.describe().unwrap().peak_working_set,
        2 * 32 + 32 + 32 + tables(2, 0) + (1 << 20)
    );
    // A WebP frame decodes from a staged copy the size of the largest,
    // through planes, and a lossless one through its prefix codes; lossy
    // partitions are measured in `tests/webp_lossy_memory.rs`.
    let staged = |frame: &Frame| {
        let image = fixtures::lossless(frame);
        12 + 18 + u64::from(u32::from_le_bytes(image[4..8].try_into().unwrap())) + 9
    };
    let codes = |frame: &Frame| {
        crate::vp8l::lossless_peak(&fixtures::lossless(frame)[8..], (frame.width, frame.height))
            .unwrap()
    };
    let codec = frames.iter().map(staged).max().unwrap()
        + frames
            .iter()
            .map(|frame| 2 * rgba(frame) + codes(frame))
            .max()
            .unwrap();
    let mut webp = open(fixtures::webp(4, 2, &frames, 0)).unwrap();
    let streams = size_of::<super::webp::Bitstream>() as u64;
    assert_eq!(
        webp.describe().unwrap().peak_working_set,
        2 * 32 + 32 + codec + tables(2, streams) + (1 << 20)
    );
}

#[test]
fn webp_frames_outside_the_container_rules_are_refused() {
    let frame = Frame::solid(0, 0, 2, 2, RED, 10);
    let header = fixtures::anmf_header(&frame);
    let image = fixtures::lossless(&frame);
    let container = |frames: &[([u8; 16], Vec<u8>)]| fixtures::webp_container(2, 2, 0, frames);
    let valid = (header, image.clone());
    let mut late_alpha = fixtures::chunk(b"ALPH", &[0, 1, 2, 3, 4]);
    late_alpha.extend_from_slice(&image);
    let outside = fixtures::anmf_header(&Frame::solid(2, 0, 2, 2, RED, 10));
    let mut overrun = image.clone();
    overrun[4..8].copy_from_slice(&1000u32.to_le_bytes());
    for (case, frames) in [
        (
            "alpha before lossless",
            vec![valid.clone(), (header, late_alpha)],
        ),
        (
            "no image",
            vec![valid.clone(), (header, fixtures::chunk(b"XYZW", b"x"))],
        ),
        (
            "outside the canvas",
            vec![valid.clone(), (outside, image.clone())],
        ),
        (
            "chunk past its frame",
            vec![valid.clone(), (header, overrun)],
        ),
    ] {
        assert!(
            matches!(open(container(&frames)), Err(ProviderError::Corrupt(_))),
            "{case}"
        );
    }
    // A frame whose bitstream disagrees with its header fails on decode.
    let wide = fixtures::lossless(&Frame::solid(0, 0, 1, 2, RED, 10));
    let mut session = open(container(&[valid.clone(), (header, wide)])).unwrap();
    assert!(matches!(
        self::frame(&mut *session, 1),
        Err(ProviderError::Corrupt(_))
    ));
    // A failed frame restarts the decoder, so earlier frames still decode.
    assert_eq!(self::frame(&mut *session, 0).unwrap(), [RED; 4]);
    let truncated = container(&[valid.clone(), valid.clone()]);
    let cut = open(truncated[..truncated.len() - 8].to_vec());
    assert!(matches!(cut, Err(ProviderError::Unsupported)));
    assert!(matches!(
        open(container(&[valid])),
        Err(ProviderError::Unsupported)
    ));
}

#[test]
fn webp_without_the_animation_flag_or_canvas_is_not_animated() {
    let frame = Frame::solid(0, 0, 2, 2, RED, 10);
    let frames = vec![(fixtures::anmf_header(&frame), fixtures::lossless(&frame)); 2];
    let mut still = fixtures::webp_container(2, 2, 0, &frames);
    still[20] &= !0x02;
    assert_eq!(super::webp::scan(&shared(still)).unwrap().map(|_| ()), None);
    let mut no_canvas = fixtures::webp_container(2, 2, 0, &frames);
    no_canvas[12..16].copy_from_slice(b"VP8Y");
    assert!(super::webp::scan(&shared(no_canvas)).unwrap().is_none());
    let mut not_webp = fixtures::webp_container(2, 2, 0, &frames);
    not_webp[8] = b'X';
    assert!(super::webp::scan(&shared(not_webp)).unwrap().is_none());
    assert!(
        super::webp::scan(&shared(b"RIFF".to_vec()))
            .unwrap()
            .is_none()
    );
}

#[test]
fn webp_exif_orientation_reaches_the_description() {
    let frame = Frame::solid(0, 0, 2, 2, RED, 10);
    let mut webp = fixtures::webp(2, 2, &[frame.clone(), frame], 0);
    // Big-endian EXIF with one IFD entry: orientation 6.
    let exif = b"MM\0\x2a\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01\0\x06\0\0\0\0\0\0";
    webp.extend(fixtures::chunk(b"EXIF", exif));
    let riff = u32::try_from(webp.len() - 8).unwrap();
    webp[4..8].copy_from_slice(&riff.to_le_bytes());
    assert_eq!(open(webp).unwrap().describe().unwrap().orientation, 6);
}

fn shared(bytes: Vec<u8>) -> super::Shared {
    super::Shared(Arc::new(Mutex::new(Box::new(Bytes(bytes)))))
}

/// A source whose bytes can change after open.
struct Swappable(Arc<Mutex<Vec<u8>>>);

impl ByteSource for Swappable {
    fn len(&self) -> Option<u64> {
        Some(self.0.lock().unwrap().len() as u64)
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize, ReadError> {
        Bytes(self.0.lock().unwrap().clone()).read_at(offset, buf)
    }
}

#[test]
fn a_source_that_changes_or_fails_after_open_fails_the_decode() {
    let frames = disposal_frames();
    for (original, changed) in [
        (
            fixtures::gif(4, 2, &frames, None),
            fixtures::gif(2, 2, &[Frame::solid(0, 0, 2, 2, RED, 0)], None),
        ),
        (
            fixtures::apng(4, 2, &frames, 0, None),
            fixtures::apng(2, 2, &[Frame::solid(0, 0, 2, 2, RED, 10)], 0, None),
        ),
        (fixtures::gif(4, 2, &frames, None), b"GIF89a".to_vec()),
        (fixtures::apng(4, 2, &frames, 0, None), b"\x89PNG".to_vec()),
    ] {
        let bytes = Arc::new(Mutex::new(original));
        let mut session = AnimatedProvider::default()
            .open(Box::new(Swappable(Arc::clone(&bytes))))
            .unwrap();
        *bytes.lock().unwrap() = changed;
        assert!(frame(&mut *session, 1).is_err());
    }
    let wrong_target = open(fixtures::gif(4, 2, &frames, None)).unwrap().decode(
        &DecodeRequest {
            index: 0,
            target: DecodeTarget::Scaled(2),
        },
        &mut FrameBuf::new(OutputContract {
            size: lt_format_api::ExpectedSize::Exact {
                width: 1,
                height: 1,
            },
            format: PixelFormat::Rgba8,
            alpha: AlphaMode::Straight,
            max_bytes: 4,
        }),
    );
    assert_eq!(wrong_target, Err(ProviderError::Unsupported));
    let mut session = open(fixtures::gif(4, 2, &frames, None)).unwrap();
    let mut sink = FrameBuf::new(OutputContract {
        size: lt_format_api::ExpectedSize::Exact {
            width: 4,
            height: 2,
        },
        format: PixelFormat::Rgba8,
        alpha: AlphaMode::Straight,
        max_bytes: 32,
    });
    let beyond = DecodeRequest {
        index: 4,
        target: DecodeTarget::Full,
    };
    assert!(matches!(
        session.decode(&beyond, &mut sink),
        Err(ProviderError::OutputRejected(_))
    ));
    let mut tight = FrameBuf::new(OutputContract {
        size: lt_format_api::ExpectedSize::Exact {
            width: 4,
            height: 2,
        },
        format: PixelFormat::Rgba8,
        alpha: AlphaMode::Straight,
        max_bytes: 31,
    });
    assert_eq!(
        session.decode(
            &DecodeRequest {
                index: 0,
                target: DecodeTarget::Full
            },
            &mut tight
        ),
        Err(ProviderError::LimitExceeded(Limit::OutputBytes))
    );
}

/// A source whose reads fail after `good` bytes.
struct Failing {
    bytes: Vec<u8>,
    good: u64,
}

impl ByteSource for Failing {
    fn len(&self) -> Option<u64> {
        None
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize, ReadError> {
        if offset + buf.len() as u64 > self.good && offset < self.bytes.len() as u64 {
            return Err(ReadError::Io("gone".into()));
        }
        Bytes(self.bytes.clone()).read_at(offset, buf)
    }
}

#[test]
fn shared_reads_stay_bounded_and_report_the_source_failure() {
    let source = super::Shared(Arc::new(Mutex::new(Box::new(Failing {
        bytes: fixtures::webp(4, 2, &even_frames(), 0),
        good: 64,
    }))));
    assert_eq!(source.len(), None);
    let mut buf = [0; 16];
    assert!(source.read_exact_at(0, &mut buf).is_ok());
    assert_eq!(
        source.read_exact_at(60, &mut buf),
        Err(ProviderError::Truncated)
    );
    assert_eq!(
        source.read_exact_at(1 << 30, &mut buf),
        Err(ProviderError::Truncated),
        "a read past the end ends early"
    );
    let mut reader = source.reader().into_inner();
    use std::io::{Read as _, Seek as _, SeekFrom};
    assert_eq!(reader.seek(SeekFrom::Current(4)).unwrap(), 4);
    assert!(
        reader.seek(SeekFrom::End(0)).is_err(),
        "the length is unknown"
    );
    assert!(reader.seek(SeekFrom::Current(-5)).is_err());
    assert_eq!(reader.read(&mut buf).unwrap(), 16);
    assert!(reader.read(&mut [0; 64]).is_err());
}

#[test]
fn delays_round_to_the_nearest_millisecond() {
    assert_eq!(delay_ms(1, 3), 333);
    assert_eq!(delay_ms(2, 3), 667);
    assert_eq!(delay_ms(5, 0), 5000, "a zero denominator never divides");
    assert_eq!(delay_ms(u32::MAX, 1), u32::MAX);
}

/// `file` with a chunk of `kind` holding `length` zeros inserted before the
/// `nth` chunk of kind `before`. The scan reads headers, not checksums.
fn png_with(file: &[u8], before: &[u8; 4], nth: usize, kind: &[u8; 4], length: usize) -> Vec<u8> {
    let mut at = 8;
    let mut seen = 0;
    while &file[at + 4..at + 8] != before || seen < nth {
        seen += usize::from(&file[at + 4..at + 8] == before);
        let len = u32::from_be_bytes(file[at..at + 4].try_into().unwrap()) as usize;
        at += 12 + len;
    }
    let mut chunk = u32::try_from(length).unwrap().to_be_bytes().to_vec();
    chunk.extend_from_slice(kind);
    chunk.resize(chunk.len() + length + 4, 0);
    [&file[..at], &chunk, &file[at..]].concat()
}

fn working_set(file: Vec<u8>) -> u64 {
    open(file).unwrap().describe().unwrap().peak_working_set
}

#[test]
fn the_png_decoders_exif_buffer_is_priced_as_it_grows() {
    use super::apng::Exif;
    let peak = |lengths: &[u32]| {
        let mut exif = Exif::new();
        for &length in lengths {
            exif.chunk(length);
        }
        exif.peak()
    };
    assert_eq!(
        peak(&[]),
        0,
        "the buffer it starts with is within the margin"
    );
    assert_eq!(peak(&[100]), 128 + 100, "a copy beside the buffer");
    assert_eq!(
        peak(&[128]),
        256,
        "a chunk that fills the buffer does not grow it"
    );
    // 129 bytes double the buffer to 256 while the first chunk's copy stays.
    assert_eq!(peak(&[100, 129]), 100 + 128 + 256);
    assert_eq!(peak(&[129]), 256 + 129, "the copy beside the grown buffer");
    // A power of two fits exactly. The doubling holds the old buffer, then
    // the copy is made beside the new.
    assert_eq!(peak(&[1 << 20]), 2 << 20);
    assert_eq!(peak(&[(1 << 20) + 1]), (2 << 20) + (1 << 20) + 1);
    // A duplicate is refused only after it is buffered: it grows the
    // buffer, holding the first chunk's copy, and gets no copy of its own.
    assert_eq!(peak(&[1 << 20, 3 << 20]), (1 << 20) + (2 << 20) + (4 << 20));
    assert_eq!(peak(&[3 << 20, 1 << 20]), (4 << 20) + (3 << 20));
    assert_eq!(
        peak(&[0]),
        128,
        "an empty chunk is a copy of nothing beside the buffer"
    );
    assert!(
        peak(&[i32::MAX as u32]) > super::MAX_WORKING_SET,
        "a chunk that cannot fit the host's working set"
    );
}

#[test]
fn an_apng_declares_the_exif_chunks_the_decoder_reads() {
    let file = fixtures::apng(4, 2, &even_frames(), 0, None);
    let plain = working_set(file.clone());
    let with =
        |before: &[u8; 4], nth, length| working_set(png_with(&file, before, nth, b"eXIf", length));
    // Before the frames, and between them: the buffer and its copy.
    assert_eq!(with(b"fcTL", 0, 1 << 20), plain + (2 << 20));
    assert_eq!(with(b"fcTL", 1, 1 << 20), plain + (2 << 20));
    // The decoder stops where the last frame's data ends.
    assert_eq!(with(b"IEND", 0, 1 << 20), plain);
    let first = png_with(&file, b"fcTL", 0, b"eXIf", 1 << 20);
    let both = png_with(&first, b"fcTL", 1, b"eXIf", 3 << 20);
    assert_eq!(working_set(both), plain + (1 << 20) + (2 << 20) + (4 << 20));
    // Other chunks the decoder skips or bounds add nothing.
    for kind in [b"tEXt", b"zTXt", b"iTXt", b"iCCP", b"sPLT", b"prVt"] {
        assert_eq!(with_kind(&file, kind), plain, "{kind:?}");
    }
}

fn with_kind(file: &[u8], kind: &[u8; 4]) -> u64 {
    working_set(png_with(file, b"fcTL", 0, kind, 1 << 20))
}

/// An application extension of sub-blocks `name` then `blocks`.
fn extension(label: u8, name: &[u8], blocks: &[usize]) -> Vec<u8> {
    let mut out = vec![0x21, label];
    for block in std::iter::once(name.to_vec()).chain(blocks.iter().map(|&len| vec![b'x'; len])) {
        out.push(u8::try_from(block.len()).unwrap());
        out.extend_from_slice(&block);
    }
    out.push(0);
    out
}

/// The most the gif crate holds for the extensions in `stream`, after a
/// header whose screen descriptor carries `flags`.
fn gathered(flags: u8, stream: &[u8]) -> u64 {
    let mut file = b"GIF89a\x04\0\x02\0".to_vec();
    file.extend_from_slice(&[flags, 0, 0]);
    file.extend_from_slice(stream);
    let mut reader = std::io::BufReader::new(std::io::Cursor::new(file));
    super::gif::Extensions::walk(&mut reader).peak()
}

const XMP_NAME: &[u8] = b"XMP DataXMP";
const ICC_NAME: &[u8] = b"ICCRGBG1012";

#[test]
fn the_gif_decoders_xmp_and_icc_buffers_are_priced_as_they_grow() {
    // XMP keeps a length byte with each sub-block: 256, 512 then 523 bytes,
    // in buffers of 256, 512 and 1,024. The last growth holds the 512 it
    // grew from beside the 1,024.
    let xmp = extension(0xff, XMP_NAME, &[255, 255, 10]);
    assert_eq!(gathered(0, &xmp), 512 + 1024);
    // An ICC profile does not: 255, 510 then 520 bytes.
    let icc = extension(0xff, ICC_NAME, &[255, 255, 10]);
    assert_eq!(gathered(0, &icc), 510 + 1020);
    // The other buffer stays while one grows.
    let both = [xmp.clone(), icc.clone()].concat();
    assert_eq!(gathered(0, &both), 1024 + 510 + 1020);
    // A second XMP replaces the first, which was held until then.
    let small = extension(0xff, XMP_NAME, &[10]);
    assert_eq!(gathered(0, &[xmp.clone(), small].concat()), 512 + 1024);
    // A global colour table, then extensions of other kinds, hold nothing.
    let others = [
        extension(0xff, b"NETSCAPE2.0", &[3]),
        extension(0xfe, b"a comment", &[200]),
        extension(0xff, b"XMP DataXM", &[255]),
        extension(0xff, &[b'x'; 12], &[255]),
    ]
    .concat();
    assert_eq!(gathered(0x81, &[vec![0; 12], others].concat()), 0);
    assert_eq!(
        gathered(0x81, &[vec![0; 12], xmp.clone()].concat()),
        512 + 1024
    );
    // The extensions end where the first image begins, and the decoder
    // reads no later extension.
    let image = [vec![0x2c], vec![0; 9], xmp.clone()].concat();
    assert_eq!(gathered(0, &image), 0);
    // A stream cut short is priced as far as it goes.
    assert_eq!(gathered(0, &xmp[..200]), 256);
    assert_eq!(gathered(0, &xmp[..300]), 256 + 512);
    assert_eq!(gathered(0, &[]), 0);
    assert_eq!(gathered(0, &[0x21]), 0);
    // A name that is not eleven bytes names nothing.
    let short = [
        vec![0x21, 0xff, 10],
        XMP_NAME[..10].to_vec(),
        vec![5, 1, 2, 3, 4, 5, 0],
    ]
    .concat();
    assert_eq!(gathered(0, &short), 0);
}

#[test]
fn a_gif_declares_the_extensions_the_decoder_gathers() {
    let file = fixtures::gif(4, 2, &even_frames(), None);
    assert_eq!(file[10], 0x80, "a global colour table of two colours");
    let plain = working_set(file.clone());
    let with = |extension: &[u8]| working_set([&file[..19], extension, &file[19..]].concat());
    let xmp = extension(0xff, XMP_NAME, &[255, 255, 10]);
    assert_eq!(with(&xmp), plain + 512 + 1024);
    let icc = extension(0xff, ICC_NAME, &[255, 255, 10]);
    assert_eq!(with(&icc), plain + 510 + 1020);
    assert_eq!(with(&extension(0xfe, b"a comment", &[200])), plain);
}

#[test]
fn the_reader_cap_refuses_gif_metadata_before_constructing_the_decoder() {
    struct CountedHead {
        bytes: Bytes,
        starts: Arc<AtomicUsize>,
    }

    impl ByteSource for CountedHead {
        fn len(&self) -> Option<u64> {
            self.bytes.len()
        }

        fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize, ReadError> {
            if offset == 0 {
                self.starts.fetch_add(1, Ordering::Relaxed);
            }
            self.bytes.read_at(offset, buf)
        }
    }

    let xmp = extension(0xff, XMP_NAME, &vec![255; 32_768]);
    let gif = fixtures::gif(4, 2, &even_frames(), None);
    let file = [&gif[..19], &xmp, &gif[19..]].concat();
    assert!(open(file.clone()).is_ok());
    let starts = Arc::new(AtomicUsize::new(0));
    let source = CountedHead {
        bytes: Bytes(file),
        starts: Arc::clone(&starts),
    };
    let result = AnimatedProvider::with_workspace_limit(8 << 20).open(Box::new(source));
    assert!(matches!(
        result,
        Err(ProviderError::LimitExceeded(Limit::Memory))
    ));
    // The signature read and extension walk both start at the head. The
    // pin and decoder must never read it again after refusal.
    assert_eq!(starts.load(Ordering::Relaxed), 2);
}

#[test]
fn small_animations_open_with_the_readers_low_memory_workspace() {
    let frames = even_frames();
    for file in [
        fixtures::gif(4, 2, &frames, None),
        fixtures::apng(4, 2, &frames, 1, None),
        fixtures::webp(4, 2, &frames, 1),
    ] {
        let limit = 24 << 20;
        let mut measured = AnimatedProvider::with_workspace_limit(limit)
            .describe_only()
            .open(Box::new(Bytes(file.clone())))
            .unwrap();
        let mut session = AnimatedProvider::with_workspace_limit(limit)
            .open(Box::new(Bytes(file)))
            .unwrap();
        let description = session.describe().unwrap();
        assert_eq!(measured.describe().unwrap(), description);
        assert!(description.peak_working_set <= limit);
        assert_eq!(frame(&mut *measured, 1), Err(ProviderError::Unsupported));
        assert!(!frame(&mut *session, 1).unwrap().is_empty());
    }
}

/// A source that ends at `cut` bytes until it is told to hold all of them.
struct Cut(Arc<Mutex<(Vec<u8>, usize)>>);

impl ByteSource for Cut {
    fn len(&self) -> Option<u64> {
        None
    }

    fn read_at(&self, offset: u64, bytes: &mut [u8]) -> Result<usize, ReadError> {
        let state = self.0.lock().unwrap();
        let (file, cut) = (&state.0, state.1);
        let start = usize::try_from(offset).unwrap().min(cut);
        let len = bytes.len().min(cut - start);
        bytes[..len].copy_from_slice(&file[start..start + len]);
        Ok(len)
    }
}

#[test]
fn an_apng_stream_that_ends_reads_nothing_more_though_its_source_grows() {
    let plain = fixtures::apng(4, 2, &even_frames(), 0, None);
    let iend = plain.len() - 12;
    let file = png_with(&plain, b"IEND", 0, b"eXIf", 1 << 20);
    // The stream ends three bytes into the `eXIf` chunk's header.
    let state = Arc::new(Mutex::new((file.clone(), iend + 3)));
    let source = super::Shared(Arc::new(Mutex::new(Box::new(Cut(Arc::clone(&state))))));
    let mut chunks = super::apng::Chunks::new(&source, 0);
    let mut read = Vec::new();
    chunks.read_to_end(&mut read).unwrap();
    assert_eq!(read, file[..iend + 3]);
    state.lock().unwrap().1 = file.len();
    let mut more = [0; 64];
    assert_eq!(chunks.read(&mut more).unwrap(), 0);
}

#[test]
fn a_gif_empty_lzw_frame_is_not_counted_whole() {
    let one = fixtures::gif(2, 2, &[Frame::solid(0, 0, 2, 2, RED, 10)], None);
    let mut two = one[..one.len() - 1].to_vec();
    // Image descriptor + 2-color local palette + LZW code size 2 + immediate
    // zero sub-block length + trailer: gif 0.14.2 desyncs on this frame.
    two.extend_from_slice(&[0x2C, 0, 0, 0, 0, 2, 0, 2, 0, 0x80]);
    two.extend_from_slice(&[0, 0, 0, 255, 0, 0]);
    two.extend_from_slice(&[2, 0x00, 0x3B]);
    assert!(matches!(open(two), Err(ProviderError::Unsupported)));
}

#[test]
fn a_dropped_truncated_gif_frame_leaves_the_plane_price() {
    let two_frames = [
        Frame::solid(0, 0, 4, 2, RED, 10),
        Frame::solid(0, 0, 4, 2, BLUE, 10),
    ];
    let two = fixtures::gif(4, 2, &two_frames, None);
    let plain_ws = working_set(two.clone());

    // A truncated 3rd frame declaring 16,000 x 16,000 must not refuse the two
    // whole frames before it.
    let mut huge = two[..two.len() - 1].to_vec();
    huge.extend_from_slice(&[0x2C, 0, 0, 0, 0, 0x80, 0x3E, 0x80, 0x3E, 0x80]);
    huge.extend_from_slice(&[0, 0, 0, 255, 0, 0]);
    huge.extend_from_slice(&[2, 10, 0x44]);
    let mut session = open(huge).unwrap();
    let desc = session.describe().unwrap();
    assert_eq!(desc.frames.len(), 2);
    assert_eq!(desc.peak_working_set, plain_ws);

    // Nor may a smaller cut frame inflate the priced plane.
    let mut medium = two[..two.len() - 1].to_vec();
    medium.extend_from_slice(&[0x2C, 0, 0, 0, 0, 0xE8, 0x03, 0xE8, 0x03, 0x80]);
    medium.extend_from_slice(&[0, 0, 0, 255, 0, 0]);
    medium.extend_from_slice(&[2, 10, 0x44]);
    let medium_desc = open(medium).unwrap().describe().unwrap();
    assert_eq!(medium_desc.frames.len(), 2);
    assert_eq!(medium_desc.peak_working_set, plain_ws);
}

#[test]
fn a_gif_scan_propagates_io_errors_and_pinned_head_changes() {
    struct FailPast {
        bytes: Vec<u8>,
        good: usize,
    }
    impl ByteSource for FailPast {
        fn len(&self) -> Option<u64> {
            None
        }
        fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize, ReadError> {
            let off = usize::try_from(offset).unwrap();
            if off >= self.good {
                return Err(ReadError::Io("disk gone".into()));
            }
            let take = buf.len().min(self.good - off).min(self.bytes.len() - off);
            buf[..take].copy_from_slice(&self.bytes[off..off + take]);
            Ok(take)
        }
    }

    let frames = disposal_frames();
    let whole = fixtures::gif(4, 2, &frames, None);
    let two = fixtures::gif(4, 2, &frames[..2], None);
    let err = AnimatedProvider::default()
        .open(Box::new(FailPast {
            bytes: whole.clone(),
            good: two.len() - 1,
        }))
        .err();
    assert_eq!(err, Some(ProviderError::Truncated));

    struct FlipAt {
        zero_reads: Mutex<usize>,
        before: Vec<u8>,
        after: Vec<u8>,
        flip_on: usize,
    }
    impl ByteSource for FlipAt {
        fn len(&self) -> Option<u64> {
            None
        }
        fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize, ReadError> {
            let mut count = self.zero_reads.lock().unwrap();
            if offset == 0 {
                *count += 1;
            }
            let data = if *count >= self.flip_on {
                &self.after
            } else {
                &self.before
            };
            Bytes(data.clone()).read_at(offset, buf)
        }
    }

    let cut = whole[..whole.len() - 4].to_vec();
    let mut mutated = cut.clone();
    mutated[6] ^= 0xFF;
    // Zero-read #5 is the decoder walk, #6 is `whole_images`.
    for flip_on in [5, 6] {
        let err = AnimatedProvider::default()
            .open(Box::new(FlipAt {
                zero_reads: Mutex::new(0),
                before: cut.clone(),
                after: mutated.clone(),
                flip_on,
            }))
            .err();
        assert!(
            matches!(err, Some(ProviderError::Corrupt(_))),
            "flip_on={flip_on}: {err:?}"
        );
    }
}
