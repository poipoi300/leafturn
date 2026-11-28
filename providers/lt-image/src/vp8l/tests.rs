use std::io::{self, BufRead, Cursor, Read, Seek, SeekFrom};

use lt_format_api::ProviderError;

use super::{
    Bits, GROUP_BYTES, NODE_BYTES, alpha_peak, image_peak, lossless_peak, palette_bytes,
    plane_distance,
};

#[path = "../../tests/support/vp8l.rs"]
pub(crate) mod writer;

use writer::{
    Code, Entropy, Group, Image, LOSSY_VP8, Rng, Style, SubImage, Token, Transform, adversarial,
    anmf, chunk, random_image, riff, still, vp8x,
};

/// image-webp's decode of a whole file, or its refusal.
fn decode(file: &[u8]) -> Result<Vec<u8>, String> {
    let mut decoder =
        image_webp::WebPDecoder::new(Cursor::new(file)).map_err(|error| error.to_string())?;
    let mut pixels = vec![0; decoder.output_buffer_size().unwrap()];
    decoder
        .read_image(&mut pixels)
        .map_err(|error| error.to_string())?;
    Ok(pixels)
}

fn peak(image: &Image) -> Result<u64, ProviderError> {
    lossless_peak(&image.write()[..], (image.width, image.height))
}

/// The scan and image-webp both refuse `image`.
fn refused(image: &Image, case: &str) {
    assert!(
        matches!(peak(image), Err(ProviderError::Corrupt(_))),
        "the scan took {case}"
    );
    assert!(
        decode(&still(&image.write())).is_err(),
        "image-webp took {case}"
    );
}

const GRAY: [u8; 4] = [90, 90, 90, 255];

#[test]
fn random_bitstreams_are_refused_exactly_where_image_webp_refuses_them() {
    let (mut decoded, mut refused) = (0, 0);
    for seed in 0..2000 {
        let mut rng = Rng::new(seed);
        let (image, fault) = random_image(&mut rng, seed % 3 == 0);
        let (mut vp8l, start) = image.write_marked();
        let cut = (seed % 7 == 0).then(|| rng.below(u32::try_from(vp8l.len()).unwrap()) as usize);
        if let Some(cut) = cut {
            vp8l.truncate(cut);
        }
        let scanned = lossless_peak(&vp8l[..], (image.width, image.height));
        let file = still(&vp8l);
        let webp = std::panic::catch_unwind(|| decode(&file))
            .unwrap_or_else(|_| panic!("image-webp panicked on seed {seed}"));
        match (&scanned, &webp) {
            (Ok(_), Ok(_)) => decoded += 1,
            (Err(_), Err(_)) => refused += 1,
            // A cut in the main image's pixels, which the scan stops before.
            (Ok(_), Err(_)) if cut.is_some_and(|cut| cut * 8 >= start) => {}
            _ => panic!(
                "seed {seed}, {fault:?}, cut {cut:?}: the scan gave {scanned:?}, image-webp {webp:?}"
            ),
        }
    }
    assert!(
        decoded > 1100 && refused > 600,
        "{decoded} decoded and {refused} refused"
    );
}

#[test]
fn headers_transforms_and_caches_outside_the_format_are_refused() {
    let image = Image::constant(4, 3, GRAY);
    let mut wrong = image.write();
    wrong[0] = 0x2e;
    assert!(lossless_peak(&wrong[..], (4, 3)).is_err());
    assert!(decode(&still(&wrong)).is_err());
    let mut version = image.write();
    version[4] |= 0x20;
    assert!(lossless_peak(&version[..], (4, 3)).is_err());
    assert!(decode(&still(&version)).is_err());
    // A container that sizes the bitstream otherwise.
    assert!(lossless_peak(&image.write()[..], (5, 3)).is_err());
    let canvas = riff(&[vp8x(0x10, 5, 3), chunk(b"VP8L", &image.write())]);
    assert!(decode(&canvas).is_err());
    assert!(lossless_peak(&image.write()[..], (4, 3)).is_ok());

    let twice = Image {
        transforms: vec![Transform::SubtractGreen, Transform::SubtractGreen],
        ..image.clone()
    };
    refused(&twice, "a transform used twice");
    for bits in [0, 12, 15] {
        let cache = Image {
            cache: Some(bits),
            ..image.clone()
        };
        refused(&cache, "colour cache bits outside 1 to 11");
        let mut sub = SubImage::constant(GRAY);
        sub.cache = Some(bits);
        let transform = Image {
            transforms: vec![Transform::Predictor(2, sub)],
            ..image.clone()
        };
        refused(&transform, "a transform image's cache bits outside 1 to 11");
    }
}

/// `image` with `code` written for its first group's code `slot`.
fn replacing(image: &Image, slot: usize, code: Code) -> Image {
    Image {
        replaced: Some((0, slot, code)),
        ..image.clone()
    }
}

/// Code-length code lengths in storage order for symbols `(symbol,
/// length)`, as raw fields.
fn code_length_code(stored: usize, lengths: &[(usize, u32)]) -> Vec<(u32, u32)> {
    const ORDER: [usize; 19] = [
        17, 18, 0, 1, 2, 3, 4, 5, 16, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15,
    ];
    let mut fields = vec![(0, 1), (u32::try_from(stored - 4).unwrap(), 4)];
    for symbol in &ORDER[..stored] {
        let length = lengths
            .iter()
            .find(|(at, _)| at == symbol)
            .map_or(0, |&(_, length)| length);
        fields.push((length, 3));
    }
    fields
}

#[test]
fn prefix_codes_outside_the_format_are_refused() {
    let image = Image::constant(4, 3, GRAY);
    refused(
        &replacing(&image, 4, Code::One(40)),
        "a simple distance symbol past 39",
    );
    refused(
        &replacing(&image, 4, Code::Two(1, 41)),
        "a second simple distance symbol past 39",
    );
    refused(
        &replacing(&image, 4, Code::Raw(code_length_code(4, &[]))),
        "a code-length code without symbols",
    );
    refused(
        &replacing(&image, 4, Code::Raw(code_length_code(4, &[(0, 1), (1, 2)]))),
        "an incomplete code-length code",
    );
    // A four-bit code over the lengths 0 to 15, then 41 code lengths for a
    // 40-symbol alphabet.
    let flat: Vec<(usize, u32)> = (0..16).map(|symbol| (symbol, 4)).collect();
    let mut overlong = code_length_code(19, &flat);
    overlong.extend([(1, 1), (2, 3), (39, 6)]);
    refused(
        &replacing(&image, 4, Code::Raw(overlong)),
        "more code lengths than symbols",
    );
    // A code-length code of only 18: 50 zeros for 40 symbols, then of only
    // 16 and 17.
    for (symbol, extra) in [(18, (39, 7)), (16, (3, 2)), (17, (7, 3))] {
        let mut fields = code_length_code(9, &[(symbol, 1)]);
        fields.push((0, 1));
        for _ in 0..8 {
            fields.push(extra);
        }
        refused(
            &replacing(&image, 4, Code::Raw(fields)),
            "code lengths repeated past the alphabet",
        );
    }
    refused(
        &replacing(&image, 4, Code::Lengths(vec![0; 40], Style::Flat)),
        "a code without symbols",
    );
    let mut lengths = vec![0; 40];
    lengths[..2].copy_from_slice(&[1, 2]);
    refused(
        &replacing(&image, 4, Code::Lengths(lengths, Style::Runs)),
        "an incomplete code",
    );
    // A one-symbol normal code reads like a simple one.
    let mut single = vec![0; 40];
    single[7] = 5;
    let one = replacing(&image, 4, Code::Lengths(single, Style::Trimmed));
    assert!(peak(&one).is_ok());
    assert!(decode(&still(&one.write())).is_ok());
}

#[test]
fn over_subscribed_codes_are_refused_though_image_webp_builds_one() {
    // 65 symbols of one bit and 512 of ten: twice 33 times the code space,
    // which image-webp's 16-bit check wraps past. Its group is never used.
    let mut lengths = vec![0; 280 + 512];
    lengths[..65].fill(1);
    lengths[65..65 + 512].fill(10);
    let mut unused = Group::constant(GRAY);
    unused.0[0] = Code::Lengths(lengths, Style::Flat);
    let image = Image {
        cache: Some(9),
        entropy: Some(Entropy {
            bits: 2,
            image: SubImage::constant([0, 1, 0, 0]),
            map: vec![1; 2],
        }),
        groups: vec![unused, Group::constant(GRAY)],
        ..Image::constant(8, 3, GRAY)
    };
    assert!(decode(&still(&image.write())).is_ok());
    assert!(matches!(peak(&image), Err(ProviderError::Corrupt(_))));
    // Twice the code space reaching 15 bits overflows that check, which
    // panics in a debug image-webp; the scan refuses it.
    let mut lengths = vec![0; 256];
    lengths[..3].fill(1);
    for (at, length) in (3..16).zip(2..15) {
        lengths[at] = length;
    }
    lengths[16..18].fill(15);
    let image = replacing(
        &Image::constant(4, 3, GRAY),
        1,
        Code::Lengths(lengths, Style::Runs),
    );
    assert!(matches!(peak(&image), Err(ProviderError::Corrupt(_))));
}

/// A predictor transform over an 8 by 8 image, its 2 by 2 image written
/// with `tokens`: gray literals and copies of 2 or 4 pixels by distance
/// codes 2 or 3.
fn with_transform_tokens(tokens: Vec<Token>) -> Image {
    let mut group = Group::constant(GRAY);
    let mut lengths = vec![0; 280];
    lengths[90] = 1;
    lengths[256 + 1] = 2;
    lengths[256 + 3] = 2;
    group.0[0] = Code::Lengths(lengths, Style::Runs);
    group.0[4] = Code::Two(1, 2);
    Image {
        transforms: vec![Transform::Predictor(
            2,
            SubImage {
                cache: None,
                group,
                tokens,
            },
        )],
        ..Image::constant(8, 8, GRAY)
    }
}

#[test]
fn copies_outside_a_sub_image_are_refused() {
    let literal = Token::Literal(GRAY);
    // Distance code 2 is the previous pixel, 3 the pixel above and left.
    let valid = with_transform_tokens(vec![
        literal,
        Token::Copy {
            length: 2,
            distance: 2,
        },
        literal,
    ]);
    assert!(peak(&valid).is_ok());
    assert!(decode(&still(&valid.write())).is_ok());
    refused(
        &with_transform_tokens(vec![
            Token::Copy {
                length: 2,
                distance: 2,
            },
            literal,
            literal,
        ]),
        "a copy from before the image",
    );
    refused(
        &with_transform_tokens(vec![
            literal,
            Token::Copy {
                length: 2,
                distance: 3,
            },
            literal,
        ]),
        "a copy from above and left of the first row",
    );
    refused(
        &with_transform_tokens(vec![
            literal,
            Token::Copy {
                length: 4,
                distance: 2,
            },
        ]),
        "a copy past the image's end",
    );
}

#[test]
fn sub_images_read_without_bits_when_their_codes_have_one_symbol() {
    // A transform image of one colour, and one of cache reads only.
    let mut cached = Group::constant(GRAY);
    let mut lengths = vec![0; 280 + 4];
    lengths[280 + 3] = 1;
    cached.0[0] = Code::Lengths(lengths, Style::Trimmed);
    let read_from_cache = SubImage {
        cache: Some(2),
        group: cached,
        tokens: vec![Token::Cache(3)],
    };
    let image = Image {
        transforms: vec![
            Transform::Colour(2, SubImage::constant([1, 2, 3, 4])),
            Transform::Predictor(2, read_from_cache.clone()),
        ],
        ..Image::constant(4, 4, GRAY)
    };
    assert!(peak(&image).is_ok());
    assert!(decode(&still(&image.write())).is_ok());
    // An entropy image read from the clear cache names group 0 only; one
    // painted names the group of its red and green.
    let entropy = |image: SubImage, map: u16, groups: usize| Image {
        entropy: Some(Entropy {
            bits: 2,
            image,
            map: vec![map; 1],
        }),
        groups: vec![Group::constant(GRAY); groups],
        ..Image::constant(4, 4, GRAY)
    };
    let painted = entropy(SubImage::constant([1, 4, 0, 0]), 0x104, 0x105);
    let cleared = entropy(read_from_cache, 0, 1);
    for image in [&painted, &cleared] {
        assert!(peak(image).is_ok());
        assert!(decode(&still(&image.write())).is_ok());
    }
    // The entropy image's RGBA pixel and its 4-entry colour cache, beside
    // its own vector of 4 groups.
    assert_eq!(peak(&cleared).unwrap(), 4 + 16 + 4 * GROUP_BYTES);
    // Its one group number beside the group vector grown from 256 to 512.
    assert_eq!(peak(&painted).unwrap(), 2 + (256 + 512) * GROUP_BYTES);
    // A stream that ends inside the last group the entropy image names.
    let mut short = painted.write();
    short.truncate(short.len() - 2);
    assert!(lossless_peak(&short[..], (4, 4)).is_err());
    assert!(decode(&still(&short)).is_err());
}

#[test]
fn the_entropy_image_names_groups_by_its_largest_literal() {
    // Literals, copies by distance and cache reads: the largest group is a
    // literal's, wherever the copies and reads land.
    let tokens = vec![
        Token::Literal([0, 2, 0, 0]),
        Token::Literal([0, 5, 0, 0]),
        Token::Copy {
            length: 3,
            distance: 2,
        },
        Token::Cache(1),
        Token::Cache(0),
        Token::Literal([0, 1, 0, 0]),
        Token::Copy {
            length: 1,
            distance: 1,
        },
    ];
    // Greens 1, 2 and 5, copies of 1 and 3 pixels, and both cache keys.
    let mut group = Group::constant([0; 4]);
    let mut green = vec![0; 280 + 2];
    for symbol in [1, 2, 5, 258, 280, 281] {
        green[symbol] = 3;
    }
    green[256] = 2;
    group.0[0] = Code::Lengths(green, Style::Runs);
    group.0[4] = Code::Two(0, 1);
    let map = writer_values(&tokens, 3, Some(1));
    let image = Image {
        entropy: Some(Entropy {
            bits: 2,
            image: SubImage {
                cache: Some(1),
                group,
                tokens,
            },
            map: map.clone(),
        }),
        groups: (0..6)
            .map(|at| Group::constant([at * 30, 20, 20, 255]))
            .collect(),
        ..Image::constant(12, 12, GRAY)
    };
    assert_eq!(map.iter().max(), Some(&5));
    let pixels = decode(&still(&image.write())).unwrap();
    // Each 4 by 4 block shows its group's red.
    for (block, &group) in map.iter().enumerate() {
        let (x, y) = (block % 3 * 4, block / 3 * 4);
        let red = pixels[(y * 12 + x) * 4];
        assert_eq!(u16::from(red), group * 30, "block {block}");
    }
    assert!(peak(&image).is_ok());
}

/// The groups a sub-image's tokens name, decoded as image-webp does.
fn writer_values(tokens: &[Token], width: u32, cache: Option<u32>) -> Vec<u16> {
    let mut pixels: Vec<[u8; 4]> = Vec::new();
    let mut table = vec![[0u8; 4]; cache.map_or(0, |bits| 1 << bits)];
    let hash = |[red, green, blue, alpha]: [u8; 4], bits: u32| {
        (0x1e35_a7bd_u32.wrapping_mul(u32::from_be_bytes([alpha, red, green, blue])) >> (32 - bits))
            as usize
    };
    for token in tokens {
        match *token {
            Token::Literal(colour) => {
                pixels.push(colour);
                if let Some(bits) = cache {
                    table[hash(colour, bits)] = colour;
                }
            }
            Token::Copy { length, distance } => {
                let back = writer::plane_distance(width, distance);
                for _ in 0..length {
                    let colour = pixels[pixels.len() - back];
                    pixels.push(colour);
                    if back != 1
                        && let Some(bits) = cache
                    {
                        table[hash(colour, bits)] = colour;
                    }
                }
            }
            Token::Cache(key) => pixels.push(table[usize::from(key)]),
        }
    }
    pixels
        .iter()
        .map(|&[red, green, ..]| u16::from_be_bytes([red, green]))
        .collect()
}

#[test]
fn a_group_charges_its_tables_trees_and_vector_as_image_webp_builds_them() {
    // One group of five one-symbol codes: only the vector of four groups.
    assert_eq!(peak(&Image::constant(5, 5, GRAY)).unwrap(), 4 * GROUP_BYTES);
    // Each group of the adversarial image holds a 1,024-entry table and a
    // tree of 4,096 nodes, built beside the code's 2,328 `u16` lengths,
    // after the colour cache and the entropy image's group number.
    let group = 4 * 1024 + 4096 * NODE_BYTES;
    let held = (4 << 11) + 2;
    let lengths = 2 * 2328;
    // The last group's build is the peak while the vector has room.
    assert_eq!(
        peak(&adversarial(16, 16, 4, GRAY)).unwrap(),
        held + 4 * GROUP_BYTES + 4 * group + lengths
    );
    // Once the vector is past 8 groups, growing it is: 16 groups beside 32.
    assert_eq!(
        peak(&adversarial(16, 16, 17, GRAY)).unwrap(),
        held + 17 * group + (16 + 32) * GROUP_BYTES
    );
    let thousand = peak(&adversarial(16, 16, 1000, GRAY)).unwrap();
    assert!(thousand > 1000 * group && thousand < 1000 * group + (1 << 20));
}

#[test]
fn palette_tables_follow_image_webp() {
    assert_eq!(palette_bytes(2, 10), 256 * 32 + 2);
    assert_eq!(palette_bytes(4, 10), 256 * 16 + 3);
    assert_eq!(palette_bytes(16, 10), 256 * 8 + 5);
    assert_eq!(palette_bytes(17, 10), 17 * 4 + 256 * 4);
    assert_eq!(palette_bytes(200, 10), 200 * 4 + 400 * 4);
    assert_eq!(palette_bytes(256, 10), 256 * 4);
    // Indexing applies after the main codes are freed, beside the palette.
    let palette = Image {
        transforms: vec![Transform::Indexing(2, SubImage::constant(GRAY))],
        ..Image::constant(16, 2, GRAY)
    };
    assert_eq!(peak(&palette).unwrap(), 8 + 2 * 4 + palette_bytes(2, 16));
    assert!(decode(&still(&palette.write())).is_ok());
}

#[test]
fn distances_follow_the_neighbourhood_map() {
    assert_eq!(plane_distance(10, 1), 10, "the pixel above");
    assert_eq!(plane_distance(10, 2), 1, "the pixel before");
    assert_eq!(plane_distance(10, 4), 9, "above and right");
    assert_eq!(plane_distance(1, 4), 1, "nothing before the first pixel");
    assert_eq!(plane_distance(10, 121), 1);
    assert_eq!(plane_distance(10, 1000), 880);
}

#[test]
fn the_bit_reader_refills_where_image_webp_does() {
    let input = [0xa5; 16];
    let mut bits = Bits {
        reader: &input[..],
        buffer: 0,
        count: 0,
    };
    bits.fill().unwrap();
    assert_eq!(bits.count, 56);
    assert_eq!(bits.read(3).unwrap(), 0b101);
    bits.fill().unwrap();
    assert_eq!(bits.count, 53 | 56);
    // A read past the buffered bits fails, though the input has more, as
    // image-webp's does between refills.
    bits.consume(60).unwrap();
    assert!(bits.consume(2).is_err());
    let mut short = Bits {
        reader: &input[..3],
        buffer: 0,
        count: 0,
    };
    assert_eq!(short.read(16).unwrap(), 0xa5a5);
    assert_eq!(short.count, 8);
    assert!(short.read(9).is_err());
}

/// A lossy 3 by 2 still with an `ALPH` chunk.
fn lossy_with_alpha(flags: u8, alpha: &[u8]) -> Vec<u8> {
    riff(&[vp8x(flags, 3, 2), chunk(b"ALPH", alpha), LOSSY_VP8.to_vec()])
}

#[test]
fn alpha_chunks_hold_a_header_byte_then_a_bitstream_without_a_header() {
    let image = Image {
        transforms: vec![Transform::SubtractGreen],
        ..adversarial(3, 2, 3, [0, 77, 0, 0])
    };
    let mut alpha = vec![1];
    alpha.extend(image.write_headless());
    let expected = peak(&image).unwrap();
    assert_eq!(alpha_peak(&alpha[..], (3, 2)).unwrap(), expected);
    let file = lossy_with_alpha(0x10, &alpha);
    // image-webp takes the alpha from the lossless image's green.
    let pixels = decode(&file).unwrap();
    assert!(pixels.chunks(4).all(|pixel| pixel[3] == 77));
    assert_eq!(image_peak(Cursor::new(&file), (3, 2)).unwrap(), expected);
    // Raw alpha, and headers image-webp refuses.
    assert_eq!(alpha_peak(&[0, 1, 2, 3, 4, 5, 6][..], (3, 2)).unwrap(), 0);
    for header in [0x21, 0x31, 0x02, 0x03] {
        let mut damaged = alpha.clone();
        damaged[0] = header;
        assert!(alpha_peak(&damaged[..], (3, 2)).is_err());
        assert!(decode(&lossy_with_alpha(0x10, &damaged)).is_err());
    }
    assert_eq!(alpha_peak(&[][..], (3, 2)), Err(ProviderError::Truncated));
    // Without the alpha flag the chunk is ignored, and with it a missing
    // chunk decodes nothing losslessly.
    assert_eq!(
        image_peak(Cursor::new(lossy_with_alpha(0, &alpha)), (3, 2)).unwrap(),
        0
    );
    let no_alpha = riff(&[vp8x(0x10, 3, 2), LOSSY_VP8.to_vec()]);
    assert_eq!(image_peak(Cursor::new(no_alpha), (3, 2)).unwrap(), 0);
    // A canvas no keyframe can match never decodes its alpha.
    let wide = riff(&[
        vp8x(0x10, 16_384, 2),
        chunk(b"ALPH", &alpha),
        LOSSY_VP8.to_vec(),
    ]);
    assert_eq!(image_peak(Cursor::new(wide), (16_384, 2)).unwrap(), 0);
}

#[test]
fn the_bitstream_priced_is_the_one_read_image_decodes() {
    let image = adversarial(6, 4, 3, [10, 20, 30, 255]);
    let vp8l = image.write();
    let expected = peak(&image).unwrap();
    let simple = still(&vp8l);
    assert_eq!(image_peak(Cursor::new(&simple), (6, 4)).unwrap(), expected);
    let lossy = riff(&[LOSSY_VP8.to_vec()]);
    assert_eq!(image_peak(Cursor::new(lossy), (3, 2)).unwrap(), 0);
    let extended = riff(&[vp8x(0x10, 6, 4), chunk(b"VP8L", &vp8l)]);
    assert_eq!(
        image_peak(Cursor::new(&extended), (6, 4)).unwrap(),
        expected
    );
    assert_eq!(decode(&extended).unwrap(), decode(&simple).unwrap());

    // A frame chunk in a still: read_data files its first chunk, so a
    // lossless image there decodes in place of the lossy one.
    let other = Image::constant(3, 2, [200, 100, 50, 255]);
    let filed = riff(&[
        vp8x(0x10, 3, 2),
        LOSSY_VP8.to_vec(),
        anmf(3, 2, &[chunk(b"VP8L", &other.write())]),
    ]);
    assert_eq!(decode(&filed).unwrap(), [200, 100, 50, 255].repeat(6));
    assert_eq!(
        image_peak(Cursor::new(&filed), (3, 2)).unwrap(),
        peak(&other).unwrap()
    );
    // Its second header is read from just past the first, here from inside
    // an `ALPH` payload that starts like a `VP8L` header, and files the
    // next chunk's payload as the lossless image.
    let lossless = other.write();
    let mut alpha = b"VP8L".to_vec();
    alpha.extend_from_slice(&u32::try_from(lossless.len()).unwrap().to_le_bytes());
    let hidden = riff(&[
        vp8x(0x10, 3, 2),
        LOSSY_VP8.to_vec(),
        anmf(3, 2, &[chunk(b"ALPH", &alpha), chunk(b"XYZW", &lossless)]),
    ]);
    assert_eq!(decode(&hidden).unwrap(), [200, 100, 50, 255].repeat(6));
    assert_eq!(
        image_peak(Cursor::new(&hidden), (3, 2)).unwrap(),
        peak(&other).unwrap()
    );
    // A frame chunk whose first chunk header is cut short.
    let mut cut = riff(&[
        vp8x(0x10, 3, 2),
        LOSSY_VP8.to_vec(),
        chunk(b"ANMF", &[0; 16]),
    ]);
    cut.extend_from_slice(b"VP8");
    assert_eq!(
        image_peak(Cursor::new(&cut), (3, 2)),
        Err(ProviderError::Truncated)
    );
    assert!(image_webp::WebPDecoder::new(Cursor::new(&cut)).is_err());
}

#[test]
fn an_animation_prices_its_first_frame() {
    let first = adversarial(4, 2, 3, GRAY);
    let animation = |frame: Vec<u8>| {
        let mut anim = vec![0; 4];
        anim.extend_from_slice(&0u16.to_le_bytes());
        riff(&[vp8x(0x12, 4, 2), chunk(b"ANIM", &anim), frame])
    };
    let lossless = animation(anmf(4, 2, &[chunk(b"VP8L", &first.write())]));
    assert!(decode(&lossless).is_ok());
    assert_eq!(
        image_peak(Cursor::new(&lossless), (4, 2)).unwrap(),
        peak(&first).unwrap()
    );
    let alpha_image = adversarial(3, 2, 3, GRAY);
    let mut alpha = vec![1];
    alpha.extend(alpha_image.write_headless());
    let with_alpha = animation(anmf(3, 2, &[chunk(b"ALPH", &alpha), LOSSY_VP8.to_vec()]));
    assert!(decode(&with_alpha).is_ok());
    assert_eq!(
        image_peak(Cursor::new(&with_alpha), (4, 2)).unwrap(),
        peak(&alpha_image).unwrap()
    );
    let lossy = animation(anmf(3, 2, &[LOSSY_VP8.to_vec()]));
    assert_eq!(image_peak(Cursor::new(lossy), (4, 2)).unwrap(), 0);
    // Frames image-webp refuses before decoding: outside the canvas, past
    // 16,384 pixels, a frame chunk too small for its fields, and an image
    // chunk past the frame.
    let outside = animation(anmf(5, 2, &[chunk(b"VP8L", &first.write())]));
    let huge = animation(anmf(16_385, 2, &[chunk(b"VP8L", &first.write())]));
    let mut small = anmf(4, 2, &[chunk(b"VP8L", &first.write())]);
    small[4..8].copy_from_slice(&31u32.to_le_bytes());
    let mut overrun = anmf(4, 2, &[chunk(b"VP8L", &first.write())]);
    overrun[28..32].copy_from_slice(&u32::MAX.to_le_bytes());
    // A frame chunk with no room for the keyframe after its alpha.
    let mut alpha_overrun = anmf(3, 2, &[chunk(b"ALPH", &alpha), LOSSY_VP8.to_vec()]);
    let room = 24 + alpha.len().next_multiple_of(2);
    alpha_overrun[4..8].copy_from_slice(&u32::try_from(room).unwrap().to_le_bytes());
    for frame in [
        outside,
        huge,
        animation(small),
        animation(overrun),
        animation(alpha_overrun),
    ] {
        assert!(decode(&frame).is_err());
        assert_eq!(image_peak(Cursor::new(&frame), (4, 2)).unwrap(), 0);
    }
    // No frame, or a frame cut short.
    let mut anim = vec![0; 6];
    anim[4] = 1;
    let empty = riff(&[vp8x(0x12, 4, 2), chunk(b"ANIM", &anim)]);
    assert_eq!(image_peak(Cursor::new(empty), (4, 2)).unwrap(), 0);
    let mut cut = animation(anmf(4, 2, &[chunk(b"VP8L", &first.write())]));
    cut.truncate(cut.len() - first.write().len() - 4);
    assert_eq!(image_peak(Cursor::new(cut), (4, 2)).unwrap(), 0);
}

/// A seekable input whose reads fail past `good` bytes.
struct Failing {
    bytes: Cursor<Vec<u8>>,
    good: u64,
}

impl Read for Failing {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if self.bytes.position() >= self.good {
            return Err(io::Error::other("gone"));
        }
        self.bytes.read(out)
    }
}

impl BufRead for Failing {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        if self.bytes.position() >= self.good {
            return Err(io::Error::other("gone"));
        }
        self.bytes.fill_buf()
    }

    fn consume(&mut self, amount: usize) {
        self.bytes.consume(amount);
    }
}

impl Seek for Failing {
    fn seek(&mut self, target: SeekFrom) -> io::Result<u64> {
        self.bytes.seek(target)
    }
}

#[test]
fn input_failures_reach_the_caller() {
    let image = Image::constant(4, 2, GRAY);
    let file = riff(&[vp8x(0x10, 4, 2), chunk(b"VP8L", &image.write())]);
    for good in [0, 20, 25, 32, 36] {
        let failing = Failing {
            bytes: Cursor::new(file.clone()),
            good,
        };
        assert!(
            matches!(image_peak(failing, (4, 2)), Err(ProviderError::Corrupt(message)) if message.contains("gone")),
            "failing after {good} bytes"
        );
    }
    // Inside the bitstream, with eight bytes ahead and with fewer.
    let payload = image.write();
    for (bytes, good) in [(payload.clone(), 3), (payload[..5].to_vec(), 2)] {
        let failing = Failing {
            bytes: Cursor::new(bytes),
            good,
        };
        assert!(lossless_peak(failing, (4, 2)).is_err());
    }
}
