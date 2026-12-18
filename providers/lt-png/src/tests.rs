use std::sync::Mutex;

use lt_format_api::{FrameBuf, OutputContract};

use super::*;

struct Memory {
    bytes: Vec<u8>,
    budget: Mutex<Option<usize>>,
}

impl Memory {
    fn boxed(bytes: Vec<u8>) -> Box<dyn ByteSource> {
        Box::new(Self {
            bytes,
            budget: Mutex::new(None),
        })
    }
}

impl ByteSource for Memory {
    fn len(&self) -> Option<u64> {
        Some(self.bytes.len() as u64)
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize, ReadError> {
        let mut budget = self.budget.lock().unwrap();
        if let Some(left) = budget.as_mut() {
            *left = left
                .checked_sub(buf.len())
                .ok_or(ReadError::BudgetExhausted)?;
        }
        let start = usize::try_from(offset).unwrap().min(self.bytes.len());
        let count = buf.len().min(self.bytes.len() - start);
        buf[..count].copy_from_slice(&self.bytes[start..start + count]);
        Ok(count)
    }
}

fn encode(width: u32, height: u32, color: ColorType, depth: BitDepth, data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, width, height);
    encoder.set_color(color);
    encoder.set_depth(depth);
    if color == ColorType::Indexed {
        encoder.set_palette(vec![0, 0, 0, 255, 0, 0, 0, 255, 0]);
        encoder.set_trns(vec![255, 128, 0]);
    }
    let mut writer = encoder.write_header().unwrap();
    writer.write_image_data(data).unwrap();
    writer.finish().unwrap();
    out
}

/// A deterministic pattern; the fixtures in `tests/fixtures` hold it too.
fn rgba(width: u32, height: u32) -> Vec<u8> {
    (0..width * height)
        .flat_map(|i| [i * 7, i * 13, i / 3, 255 - i % 256].map(|value| value.to_le_bytes()[0]))
        .collect()
}

fn decode(png: Vec<u8>, target: DecodeTarget) -> Result<lt_format_api::Frame, ProviderError> {
    let mut session = PngProvider::default().open(Memory::boxed(png))?;
    let description = session.describe()?;
    let contract = OutputContract::for_request(&description, 0, target, u64::MAX)?;
    let mut buf = FrameBuf::new(contract);
    session.decode(&DecodeRequest { index: 0, target }, &mut buf)?;
    buf.finish()
}

fn crop(pixels: &[u8], width: u32, region: Region) -> Vec<u8> {
    (region.y..region.y + region.height)
        .flat_map(|y| {
            let start = ((y * width + region.x) * 4) as usize;
            pixels[start..start + region.width as usize * 4].to_vec()
        })
        .collect()
}

#[test]
fn probe_recognises_only_the_png_signature() {
    let mut provider = PngProvider::default();
    let png = encode(1, 1, ColorType::Rgba, BitDepth::Eight, &[0; 4]);
    assert_eq!(provider.probe(&png, None).unwrap().score, 100);
    assert_eq!(
        provider.probe(b"GIF89a", Some("x.png")).unwrap(),
        ProbeResult::NOT_MINE
    );
    assert_eq!(provider.info().id, "org.leafturn.png");
}

#[test]
fn rgba_decodes_to_the_encoded_pixels() {
    let pixels = rgba(37, 23);
    let frame = decode(
        encode(37, 23, ColorType::Rgba, BitDepth::Eight, &pixels),
        DecodeTarget::Full,
    )
    .unwrap();
    assert_eq!(frame.pixels, pixels);
    assert_eq!(frame.shape.alpha, AlphaMode::Straight);
}

fn adam7(width: u32) -> Vec<u8> {
    let path = format!(
        "{}/tests/fixtures/rgba-{width}-adam7.png",
        env!("CARGO_MANIFEST_DIR")
    );
    std::fs::read(path).unwrap()
}

#[test]
fn interlaced_images_match_their_progressive_twin() {
    let frame = decode(adam7(41), DecodeTarget::Full).unwrap();
    assert_eq!(frame.pixels, rgba(41, 19));
}

#[test]
fn regions_crop_progressive_and_interlaced_images() {
    let pixels = rgba(64, 48);
    let region = Region {
        x: 5,
        y: 9,
        width: 30,
        height: 20,
    };
    for png in [
        encode(64, 48, ColorType::Rgba, BitDepth::Eight, &pixels),
        adam7(64),
    ] {
        let frame = decode(png, DecodeTarget::Region(region)).unwrap();
        assert_eq!(frame.pixels, crop(&pixels, 64, region));
    }
}

#[test]
fn other_layouts_expand_to_rgba8() {
    let gray = decode(
        encode(2, 1, ColorType::Grayscale, BitDepth::Eight, &[10, 200]),
        DecodeTarget::Full,
    )
    .unwrap();
    assert_eq!(gray.pixels, [10, 10, 10, 255, 200, 200, 200, 255]);
    assert_eq!(gray.shape.alpha, AlphaMode::Opaque);
    let gray_alpha = decode(
        encode(1, 1, ColorType::GrayscaleAlpha, BitDepth::Eight, &[9, 99]),
        DecodeTarget::Full,
    )
    .unwrap();
    assert_eq!(gray_alpha.pixels, [9, 9, 9, 99]);
    let indexed = decode(
        encode(3, 1, ColorType::Indexed, BitDepth::Eight, &[0, 1, 2]),
        DecodeTarget::Full,
    )
    .unwrap();
    assert_eq!(indexed.pixels, [0, 0, 0, 255, 255, 0, 0, 128, 0, 255, 0, 0]);
    assert_eq!(indexed.shape.alpha, AlphaMode::Straight);
}

/// Big-endian PNG samples as the little-endian bytes of `Rgba16`.
fn le(samples: &[u16]) -> Vec<u8> {
    samples
        .iter()
        .flat_map(|sample| sample.to_le_bytes())
        .collect()
}

fn be(samples: &[u16]) -> Vec<u8> {
    samples
        .iter()
        .flat_map(|sample| sample.to_be_bytes())
        .collect()
}

fn describe(png: Vec<u8>) -> Description {
    PngProvider::default()
        .open(Memory::boxed(png))
        .unwrap()
        .describe()
        .unwrap()
}

#[test]
fn sixteen_bit_layouts_keep_their_depth_as_little_endian_rgba16() {
    let rgb = encode(1, 1, ColorType::Rgb, BitDepth::Sixteen, &[1, 2, 3, 4, 5, 6]);
    let description = describe(rgb.clone());
    assert_eq!(description.format, PixelFormat::Rgba16);
    assert_eq!(description.alpha, AlphaMode::Opaque);
    assert_eq!(description.color.bit_depth, 16);
    let frame = decode(rgb, DecodeTarget::Full).unwrap();
    assert_eq!(frame.shape.format, PixelFormat::Rgba16);
    assert_eq!(frame.pixels, le(&[0x0102, 0x0304, 0x0506, 0xffff]));

    let gray = decode(
        encode(
            2,
            1,
            ColorType::Grayscale,
            BitDepth::Sixteen,
            &be(&[0x1234, 0xabcd]),
        ),
        DecodeTarget::Full,
    )
    .unwrap();
    assert_eq!(
        gray.pixels,
        le(&[
            0x1234, 0x1234, 0x1234, 0xffff, 0xabcd, 0xabcd, 0xabcd, 0xffff
        ])
    );
    let gray_alpha = decode(
        encode(
            1,
            1,
            ColorType::GrayscaleAlpha,
            BitDepth::Sixteen,
            &be(&[0x1234, 0x5678]),
        ),
        DecodeTarget::Full,
    )
    .unwrap();
    assert_eq!(gray_alpha.pixels, le(&[0x1234, 0x1234, 0x1234, 0x5678]));
    assert_eq!(gray_alpha.shape.alpha, AlphaMode::Straight);

    // A 16-bit tRNS colour is transparent only where every sample matches.
    let mut keyed = Vec::new();
    let mut encoder = png::Encoder::new(&mut keyed, 2, 1);
    encoder.set_color(ColorType::Rgb);
    encoder.set_depth(BitDepth::Sixteen);
    encoder.set_trns(be(&[0x0102, 0x0304, 0x0506]));
    let mut writer = encoder.write_header().unwrap();
    writer
        .write_image_data(&be(&[0x0102, 0x0304, 0x0506, 0x0102, 0x0304, 0x0507]))
        .unwrap();
    writer.finish().unwrap();
    assert_eq!(describe(keyed.clone()).alpha, AlphaMode::Straight);
    assert_eq!(
        decode(keyed, DecodeTarget::Full).unwrap().pixels,
        le(&[0x0102, 0x0304, 0x0506, 0, 0x0102, 0x0304, 0x0507, 0xffff])
    );

    // Shallow layouts stay RGBA8.
    let shallow = encode(2, 1, ColorType::Grayscale, BitDepth::Four, &[0x1f]);
    assert_eq!(describe(shallow).format, PixelFormat::Rgba8);
}

#[test]
fn ten_bit_levels_that_eight_bits_merge_stay_distinct() {
    // 512 and 513 of 1023, scaled to 16 bits, both round to 128 of 255.
    let (low, high) = (512 << 6, 513 << 6);
    assert_eq!((low + 128) / 257, (high + 128) / 257);
    let pixels: Vec<u16> = [low, high, low, 0xffff, high, low, high, 0x8000].into();
    let frame = decode(
        encode(2, 1, ColorType::Rgba, BitDepth::Sixteen, &be(&pixels)),
        DecodeTarget::Full,
    )
    .unwrap();
    assert_eq!(frame.pixels, le(&pixels));
}

#[test]
fn regions_of_a_sixteen_bit_image_crop_its_full_decode() {
    let samples: Vec<u16> = (0..64 * 48 * 4_u16)
        .map(|i| i.wrapping_mul(2_741))
        .collect();
    let png = encode(64, 48, ColorType::Rgba, BitDepth::Sixteen, &be(&samples));
    let region = Region {
        x: 5,
        y: 9,
        width: 30,
        height: 20,
    };
    let full = decode(png.clone(), DecodeTarget::Full).unwrap();
    let frame = decode(png, DecodeTarget::Region(region)).unwrap();
    assert_eq!(frame.shape.format, PixelFormat::Rgba16);
    let expected: Vec<u8> = (region.y..region.y + region.height)
        .flat_map(|y| {
            let start = ((y * 64 + region.x) * 8) as usize;
            full.pixels[start..start + region.width as usize * 8].to_vec()
        })
        .collect();
    assert_eq!(frame.pixels, expected);
}

#[test]
fn large_frames_reach_the_sink_in_bounded_batches() {
    struct Counting(FrameBuf, Vec<usize>);
    impl FrameSink for Counting {
        fn reserve(&mut self, shape: FrameShape) -> Result<(), ProviderError> {
            self.0.reserve(shape)
        }
        fn write_rows(&mut self, first_row: u32, pixels: &[u8]) -> Result<(), ProviderError> {
            self.1.push(pixels.len());
            self.0.write_rows(first_row, pixels)
        }
        fn commit(&mut self) -> Result<(), ProviderError> {
            self.0.commit()
        }
    }
    let pixels = rgba(512, 512);
    let mut session = PngProvider::default()
        .open(Memory::boxed(encode(
            512,
            512,
            ColorType::Rgba,
            BitDepth::Eight,
            &pixels,
        )))
        .unwrap();
    let contract = OutputContract::for_request(
        &session.describe().unwrap(),
        0,
        DecodeTarget::Full,
        u64::MAX,
    )
    .unwrap();
    let mut sink = Counting(FrameBuf::new(contract), Vec::new());
    session
        .decode(
            &DecodeRequest {
                index: 0,
                target: DecodeTarget::Full,
            },
            &mut sink,
        )
        .unwrap();
    assert_eq!(sink.1, [WRITE_BATCH; 4]);
    assert_eq!(sink.0.finish().unwrap().pixels, pixels);
}

#[test]
fn malformed_inputs_fail_with_typed_errors() {
    let mut provider = PngProvider::default();
    assert_eq!(
        provider.open(Memory::boxed(b"not a png".to_vec())).err(),
        Some(ProviderError::Unsupported)
    );
    let png = encode(16, 16, ColorType::Rgba, BitDepth::Eight, &rgba(16, 16));
    let truncated = png[..png.len() - 40].to_vec();
    assert_eq!(
        decode(truncated, DecodeTarget::Full).err(),
        Some(ProviderError::Truncated)
    );
    assert_eq!(
        decode(png[..20].to_vec(), DecodeTarget::Full).err(),
        Some(ProviderError::Truncated)
    );
    let mut corrupt = png.clone();
    corrupt[16] ^= 0xff;
    assert!(matches!(
        decode(corrupt, DecodeTarget::Full),
        Err(ProviderError::Corrupt(_))
    ));
}

#[test]
fn unsupported_targets_are_refused() {
    let png = encode(4, 4, ColorType::Rgba, BitDepth::Eight, &rgba(4, 4));
    let mut session = PngProvider::default().open(Memory::boxed(png)).unwrap();
    let mut buf = FrameBuf::new(
        OutputContract::for_request(
            &session.describe().unwrap(),
            0,
            DecodeTarget::Full,
            u64::MAX,
        )
        .unwrap(),
    );
    for request in [
        DecodeRequest {
            index: 0,
            target: DecodeTarget::Scaled(2),
        },
        DecodeRequest {
            index: 1,
            target: DecodeTarget::Full,
        },
    ] {
        assert_eq!(
            session.decode(&request, &mut buf),
            Err(ProviderError::Unsupported)
        );
    }
    assert_eq!(session.list(0, 10), Err(ProviderError::Unsupported));
}

#[test]
fn read_budget_and_sink_rejections_propagate() {
    let png = encode(64, 64, ColorType::Rgba, BitDepth::Eight, &rgba(64, 64));
    let source = Memory {
        bytes: png.clone(),
        budget: Mutex::new(None),
    };
    let mut session = PngProvider::default().open(Box::new(source)).unwrap();
    let description = session.describe().unwrap();
    let small = OutputContract::for_request(&description, 0, DecodeTarget::Full, 100).unwrap();
    let full = DecodeRequest {
        index: 0,
        target: DecodeTarget::Full,
    };
    assert_eq!(
        session.decode(&full, &mut FrameBuf::new(small)),
        Err(ProviderError::LimitExceeded(Limit::OutputBytes))
    );
    let starved = Memory {
        bytes: png,
        budget: Mutex::new(Some(READ_CHUNK as usize + 8)),
    };
    let mut session = PngProvider::default().open(Box::new(starved)).unwrap();
    let contract =
        OutputContract::for_request(&description, 0, DecodeTarget::Full, u64::MAX).unwrap();
    assert_eq!(
        session.decode(&full, &mut FrameBuf::new(contract)),
        Err(ProviderError::LimitExceeded(Limit::ReadBytes))
    );
}

#[test]
fn working_set_covers_the_deinterlace_buffer() {
    assert_eq!(working_set(10, 10, true), 800 + 160 + WRITE_BATCH as u64);
    assert_eq!(working_set(10, 10, false), 160 + WRITE_BATCH as u64);
}

#[test]
fn a_full_png_decode_checks_expansion_before_reserving_the_frame() {
    struct RejectReservation;
    impl FrameSink for RejectReservation {
        fn reserve(&mut self, _: FrameShape) -> Result<(), ProviderError> {
            Err(ProviderError::OutputRejected(
                "unexpected reservation".into(),
            ))
        }
        fn write_rows(&mut self, _: u32, _: &[u8]) -> Result<(), ProviderError> {
            unreachable!()
        }
        fn commit(&mut self) -> Result<(), ProviderError> {
            unreachable!()
        }
    }
    let mut bytes = Vec::new();
    let mut writer = png::Encoder::new(&mut bytes, 8192, 4096)
        .write_header()
        .unwrap();
    writer.write_chunk(png::chunk::IDAT, &[]).unwrap();
    writer.finish().unwrap();
    let mut session = PngProvider::default().open(Memory::boxed(bytes)).unwrap();
    let result = session.decode(
        &DecodeRequest {
            index: 0,
            target: DecodeTarget::Full,
        },
        &mut RejectReservation,
    );
    assert_eq!(
        result,
        Err(ProviderError::LimitExceeded(Limit::OutputBytes))
    );
}

#[test]
fn the_reader_skips_large_profiles_while_preserving_pixel_metadata() {
    use std::borrow::Cow;

    let mut bytes = Vec::new();
    let mut info = png::Info::with_size(1, 1);
    info.color_type = ColorType::Rgba;
    info.icc_profile = Some(Cow::Owned(vec![42; 2 << 20]));
    info.pixel_dims = Some(png::PixelDimensions {
        xppu: 2,
        yppu: 3,
        unit: png::Unit::Meter,
    });
    let mut writer = png::Encoder::with_info(&mut bytes, info)
        .unwrap()
        .write_header()
        .unwrap();
    writer.write_image_data(&[1, 2, 3, 4]).unwrap();
    writer.finish().unwrap();

    let mut reader = PngProvider::reader()
        .open(Memory::boxed(bytes.clone()))
        .unwrap();
    let description = reader.describe().unwrap();
    assert!(description.icc_profile.is_none());
    assert_eq!(
        reader.pixel_aspect().map(|(w, h)| (w.get(), h.get())),
        Some((3, 2))
    );
    let contract = OutputContract::for_request(&description, 0, DecodeTarget::Full, 4).unwrap();
    let mut sink = FrameBuf::new(contract);
    reader
        .decode(
            &DecodeRequest {
                index: 0,
                target: DecodeTarget::Full,
            },
            &mut sink,
        )
        .unwrap();
    assert_eq!(sink.finish().unwrap().pixels, [1, 2, 3, 4]);
    let mut complete = PngProvider::default().open(Memory::boxed(bytes)).unwrap();
    assert_eq!(
        complete.describe().unwrap().icc_profile.unwrap().len(),
        2 << 20
    );
    assert!(description.color.icc_oversized);
}

#[test]
fn a_profile_at_the_cap_survives_the_widest_line() {
    use std::borrow::Cow;

    for (depth, bytes_per_pixel) in [(BitDepth::Eight, 4), (BitDepth::Sixteen, 8)] {
        let mut bytes = Vec::new();
        let mut info = png::Info::with_size(16_384, 1);
        info.color_type = ColorType::Rgba;
        info.bit_depth = depth;
        info.icc_profile = Some(Cow::Owned(vec![42; MAX_ICC_PROFILE_BYTES]));
        let mut writer = png::Encoder::with_info(&mut bytes, info)
            .unwrap()
            .write_header()
            .unwrap();
        writer
            .write_image_data(&vec![0; 16_384 * bytes_per_pixel])
            .unwrap();
        writer.finish().unwrap();
        let description = describe(bytes);
        assert_eq!(
            description.icc_profile.map(|profile| profile.len()),
            Some(MAX_ICC_PROFILE_BYTES),
            "{depth:?}"
        );
        assert!(!description.color.icc_oversized);
    }
}

#[test]
fn reader_preserves_bounded_icc_cicp_bit_depth_and_color_model() {
    use std::borrow::Cow;

    let mut bytes = Vec::new();
    let mut info = png::Info::with_size(2, 1);
    info.color_type = ColorType::Rgb;
    info.bit_depth = BitDepth::Sixteen;
    info.icc_profile = Some(Cow::Owned(vec![7; 512]));
    let mut writer = png::Encoder::with_info(&mut bytes, info)
        .unwrap()
        .write_header()
        .unwrap();
    writer
        .write_chunk(png::chunk::cICP, &[12, 13, 0, 1])
        .unwrap();
    writer
        .write_image_data(&[255, 0, 0, 0, 0, 0, 0, 0, 255, 0, 0, 0])
        .unwrap();
    writer.finish().unwrap();

    let mut session = PngProvider::reader().open(Memory::boxed(bytes)).unwrap();
    let description = session.describe().unwrap();
    assert_eq!(description.icc_profile.as_deref(), Some(&[7u8; 512][..]));
    assert_eq!(
        description.color,
        ColorInfo {
            model: ColorModel::Rgb,
            bit_depth: 16,
            cicp: Some(Cicp::DISPLAY_P3),
            icc_oversized: false,
            icc_cap_bytes: Some(u32::try_from(READER_MAX_ICC_PROFILE_BYTES).unwrap()),
        }
    );

    let gray = encode(2, 1, ColorType::Grayscale, BitDepth::Eight, &[10, 200]);
    let mut gray_session = PngProvider::reader().open(Memory::boxed(gray)).unwrap();
    let gray_desc = gray_session.describe().unwrap();
    assert_eq!(gray_desc.color.model, ColorModel::Gray);
    assert_eq!(gray_desc.color.bit_depth, 8);
    assert_eq!(gray_desc.alpha, AlphaMode::Opaque);
}

#[test]
fn default_provider_bounds_oversized_iccp_inflation_and_flags_cap() {
    use std::borrow::Cow;

    // 4 MiB all-zero ICC compresses to ~4 KiB on disk; the default provider
    // must cap parser inflation at MAX_ICC_PROFILE_BYTES (2 MiB) instead of
    // inflating up to png's 64 MiB default limit.
    let mut bytes = Vec::new();
    let mut info = png::Info::with_size(1, 1);
    info.color_type = ColorType::Rgba;
    info.icc_profile = Some(Cow::Owned(vec![0; 4 << 20]));
    let mut writer = png::Encoder::with_info(&mut bytes, info)
        .unwrap()
        .write_header()
        .unwrap();
    writer.write_image_data(&[10, 20, 30, 255]).unwrap();
    writer.finish().unwrap();

    let mut session = PngProvider::default().open(Memory::boxed(bytes)).unwrap();
    let desc = session.describe().unwrap();
    assert!(desc.icc_profile.is_none());
    assert!(desc.color.icc_oversized);
    assert_eq!(
        desc.color.icc_cap_bytes,
        Some(u32::try_from(MAX_ICC_PROFILE_BYTES).unwrap())
    );
    let contract = OutputContract::for_request(&desc, 0, DecodeTarget::Full, 4).unwrap();
    let mut sink = FrameBuf::new(contract);
    session
        .decode(
            &DecodeRequest {
                index: 0,
                target: DecodeTarget::Full,
            },
            &mut sink,
        )
        .unwrap();
    assert_eq!(sink.finish().unwrap().pixels, [10, 20, 30, 255]);
}
