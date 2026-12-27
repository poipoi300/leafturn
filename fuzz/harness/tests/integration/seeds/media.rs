//! Raster stills: one valid file per format, then headers that lie about
//! their size, truncated scans and compressed bombs.

use std::io::{Cursor, Write};

use image::codecs::gif::GifEncoder;
use image::{Delay, DynamicImage, Frame, GrayImage, ImageFormat, RgbImage, RgbaImage};
use lt_raster::image::Bgra8Image;
use lt_raster::thumbnail::{ThumbnailPolicy, render};

use crate::seeds::{Bytes, Seeds, find, patch};

pub(crate) fn gradient(width: u32, height: u32) -> RgbaImage {
    RgbaImage::from_fn(width, height, |x, y| {
        let [r, g] = [x, y].map(|v| u8::try_from(v * 255 / width.max(height)).unwrap());
        image::Rgba([r, g, r ^ g, 255 - r / 2])
    })
}

pub(crate) fn encode(image: DynamicImage, format: ImageFormat) -> Vec<u8> {
    let mut out = Cursor::new(Vec::new());
    image
        .write_to(&mut out, format)
        .expect("an in-memory image");
    out.into_inner()
}

fn rgb(width: u32, height: u32) -> DynamicImage {
    DynamicImage::ImageRgb8(DynamicImage::ImageRgba8(gradient(width, height)).to_rgb8())
}

fn jpeg(width: u32, height: u32) -> Vec<u8> {
    encode(rgb(width, height), ImageFormat::Jpeg)
}

/// An `APP1` Exif segment holding only an orientation, after `SOI`.
fn with_orientation(jpeg: &[u8], orientation: u16) -> Vec<u8> {
    let tiff = Bytes::default()
        .raw(b"II*\0")
        .u32(8)
        .u16(1)
        .u16(0x0112)
        .u16(3)
        .u32(1)
        .u16(orientation)
        .u16(0)
        .u32(0)
        .done();
    let mut segment = b"Exif\0\0".to_vec();
    segment.extend(tiff);
    let length = u16::try_from(segment.len() + 2).unwrap();
    let mut out = jpeg[..2].to_vec();
    out.extend([0xFF, 0xE1]);
    out.extend(length.to_be_bytes());
    out.extend(segment);
    out.extend(&jpeg[2..]);
    out
}

/// One IFD entry whose value fits its four bytes.
fn entry(tag: u16, kind: u16, count: u32, value: u32) -> Vec<u8> {
    Bytes::default()
        .u16(tag)
        .u16(kind)
        .u32(count)
        .u32(value)
        .done()
}

const SHORT: u16 = 3;
const LONG: u16 = 4;

/// A little-endian TIFF: one IFD at offset 8, then `tail` (which entries
/// may point into, counting from `8 + ifd length`).
fn tiff(entries: &[Vec<u8>], tail: &[u8]) -> Vec<u8> {
    let count = u16::try_from(entries.len()).unwrap();
    let mut out = Bytes::default().raw(b"II*\0").u32(8).u16(count).done();
    for entry in entries {
        out.extend(entry);
    }
    out.extend(0_u32.to_le_bytes());
    out.extend(tail);
    out
}

/// Where `tail` starts in a [`tiff`] of `entries` entries.
fn tail_at(entries: usize) -> u32 {
    u32::try_from(8 + 2 + 12 * entries + 4).unwrap()
}

/// An uncompressed RGB TIFF cut into `tile` × `tile` tiles, with one tile of
/// pixels present.
fn tiled_tiff(width: u32, height: u32, tile: u32) -> Vec<u8> {
    let tail = tail_at(11);
    let bits = tail;
    let pixels = tail + 6;
    let tile_bytes = tile * tile * 3;
    tiff(
        &[
            entry(256, LONG, 1, width),
            entry(257, LONG, 1, height),
            entry(258, SHORT, 3, bits),
            entry(259, SHORT, 1, 1),
            entry(262, SHORT, 1, 2),
            entry(277, SHORT, 1, 3),
            entry(284, SHORT, 1, 1),
            entry(322, SHORT, 1, tile),
            entry(323, SHORT, 1, tile),
            entry(324, LONG, 1, pixels),
            entry(325, LONG, 1, tile_bytes),
        ],
        &Bytes::default()
            .u16(8)
            .u16(8)
            .u16(8)
            .raw(&vec![0x7f; usize::try_from(tile_bytes).unwrap()])
            .done(),
    )
}

pub(crate) fn images(seeds: &mut Seeds<'_>) {
    seeds.accepted("jpeg-baseline-8x8", jpeg(8, 8));
    seeds.accepted(
        "jpeg-gray-16x16",
        encode(
            DynamicImage::ImageLuma8(GrayImage::from_fn(16, 16, |x, y| {
                image::Luma([u8::try_from(x * 16 + y).unwrap()])
            })),
            ImageFormat::Jpeg,
        ),
    );
    seeds.accepted("jpeg-exif-orientation-6", with_orientation(&jpeg(8, 4), 6));
    let mut huge = jpeg(8, 8);
    let sof = find(&huge, &[0xFF, 0xC0], 0);
    patch(&mut huge, sof + 5, &[0xFF, 0xDC, 0xFF, 0xDC]);
    seeds.rejected("jpeg-sof-claims-65500-square", huge);
    let whole = jpeg(32, 32);
    seeds.either(
        "jpeg-truncated-mid-scan",
        whole[..whole.len() * 3 / 5].to_vec(),
    );

    seeds.accepted(
        "gif-rgba-8x8",
        encode(DynamicImage::ImageRgba8(gradient(8, 8)), ImageFormat::Gif),
    );
    let mut animated = Vec::new();
    {
        let mut encoder = GifEncoder::new(&mut animated);
        let frames = (0..3)
            .map(|i| Frame::from_parts(gradient(6, 4), i, 0, Delay::from_numer_denom_ms(40, 1)));
        encoder.encode_frames(frames).expect("an in-memory GIF");
    }
    seeds.accepted("gif-animated-3-frames", animated);
    let canvas = Bytes::default()
        .raw(b"GIF89a")
        .u16(u16::MAX)
        .u16(u16::MAX)
        .raw(&[0x80, 0, 0])
        .raw(&[0, 0, 0, 255, 255, 255])
        .raw(&[0x2C])
        .u16(0)
        .u16(0)
        .u16(1)
        .u16(1)
        .raw(&[0, 2, 2, 0x44, 0x01, 0, 0x3B])
        .done();
    seeds.rejected("gif-canvas-65535-square", canvas);

    seeds.accepted("bmp-rgb-4x4", encode(rgb(4, 4), ImageFormat::Bmp));
    let bmp = Bytes::default()
        .raw(b"BM")
        .u32(70)
        .u32(0)
        .u32(54)
        .u32(40)
        .u32(0x7FFF_FFFF)
        .u32(1)
        .u16(1)
        .u16(24)
        .raw(&[0; 24])
        .raw(&[0; 16])
        .done();
    seeds.rejected("bmp-width-2147483647", bmp);

    seeds.accepted(
        "tiff-strips-rgba-8x8",
        encode(DynamicImage::ImageRgba8(gradient(8, 8)), ImageFormat::Tiff),
    );
    seeds.accepted("tiff-tiled-16x16", tiled_tiff(16, 16, 16));
    seeds.rejected(
        "tiff-tiled-claims-65536-square",
        tiled_tiff(65_536, 65_536, 16),
    );
    let strip_tail = tail_at(8);
    let strips = tiff(
        &[
            entry(256, LONG, 1, u32::MAX),
            entry(257, LONG, 1, u32::MAX),
            entry(258, SHORT, 1, 8),
            entry(259, SHORT, 1, 1),
            entry(262, SHORT, 1, 1),
            entry(273, LONG, 1, strip_tail),
            entry(278, LONG, 1, 1),
            entry(279, LONG, 1, 4),
        ],
        &[0; 4],
    );
    seeds.rejected("tiff-strips-claim-u32-max-square", strips);
    let bigtiff = Bytes::default()
        .raw(b"II+\0")
        .u16(8)
        .u16(0)
        .u64(16)
        .u64(7)
        .done();
    seeds.rejected("bigtiff-truncated-ifd", bigtiff);

    seeds.accepted(
        "webp-lossless-8x8",
        encode(DynamicImage::ImageRgba8(gradient(8, 8)), ImageFormat::WebP),
    );
    // An extended WebP whose 16 × 16 canvas holds a lossy frame header that
    // claims 2000 × 2000: the frame must be checked before its planes exist.
    let vp8 = Bytes::default()
        .raw(&[0x50, 0x01, 0x00, 0x9d, 0x01, 0x2a])
        .u16(2000)
        .u16(2000)
        .raw(&[0; 6])
        .done();
    let mut chunks = Bytes::default()
        .raw(b"VP8X")
        .u32(10)
        .raw(&[0, 0, 0, 0, 15, 0, 0, 15, 0, 0])
        .raw(b"VP8 ")
        .u32(u32::try_from(vp8.len()).unwrap())
        .raw(&vp8)
        .done();
    let mut webp = Bytes::default()
        .raw(b"RIFF")
        .u32(u32::try_from(chunks.len() + 4).unwrap())
        .raw(b"WEBP")
        .done();
    webp.append(&mut chunks);
    seeds.rejected("webp-vp8-frame-larger-than-canvas", webp);

    seeds.accepted(
        "ico-rgba-16x16",
        encode(DynamicImage::ImageRgba8(gradient(16, 16)), ImageFormat::Ico),
    );
    seeds.accepted(
        "qoi-rgba-8x8",
        encode(DynamicImage::ImageRgba8(gradient(8, 8)), ImageFormat::Qoi),
    );
    let mut dds = b"DDS ".to_vec();
    dds.extend(
        Bytes::default()
            .u32(124)
            .u32(0x1007)
            .u32(u32::MAX)
            .u32(u32::MAX)
            .done(),
    );
    dds.resize(128, 0);
    seeds.rejected("dds-header-claims-u32-max-square", dds);
}

/// One PNG chunk with its CRC.
fn chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
    let mut out = u32::try_from(data.len()).unwrap().to_be_bytes().to_vec();
    out.extend(kind);
    out.extend(data);
    let mut covered = kind.to_vec();
    covered.extend(data);
    out.extend(crc32fast::hash(&covered).to_be_bytes());
    out
}

fn ihdr(width: u32, height: u32, depth: u8, color: u8) -> Vec<u8> {
    let mut data = width.to_be_bytes().to_vec();
    data.extend(height.to_be_bytes());
    data.extend([depth, color, 0, 0, 0]);
    chunk(b"IHDR", &data)
}

fn zlib(data: &[u8]) -> Vec<u8> {
    let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::best());
    encoder.write_all(data).expect("in memory");
    encoder.finish().expect("in memory")
}

const SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";

fn png(
    width: u32,
    height: u32,
    color: png::ColorType,
    depth: png::BitDepth,
    data: &[u8],
) -> Vec<u8> {
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, width, height);
    encoder.set_color(color);
    encoder.set_depth(depth);
    if color == png::ColorType::Indexed {
        encoder.set_palette(vec![0, 0, 0, 255, 0, 0, 0, 255, 0]);
        encoder.set_trns(vec![255, 128, 0]);
    }
    let mut writer = encoder.write_header().expect("in memory");
    writer.write_image_data(data).expect("in memory");
    writer.finish().expect("in memory");
    out
}

pub(crate) fn pngs(seeds: &mut Seeds<'_>) {
    let rgba = gradient(4, 4).into_raw();
    seeds.accepted(
        "rgba-4x4",
        png(4, 4, png::ColorType::Rgba, png::BitDepth::Eight, &rgba),
    );
    seeds.accepted(
        "gray16-3x2",
        png(
            3,
            2,
            png::ColorType::Grayscale,
            png::BitDepth::Sixteen,
            &[1; 12],
        ),
    );
    seeds.accepted(
        "indexed-trns-4x2",
        png(
            4,
            2,
            png::ColorType::Indexed,
            png::BitDepth::Eight,
            &[0, 1, 2, 1, 2, 1, 0, 0],
        ),
    );
    seeds.accepted(
        "gray-1bit-9x3",
        png(
            9,
            3,
            png::ColorType::Grayscale,
            png::BitDepth::One,
            &[0xAA, 0x80, 0x55, 0x00, 0xFF, 0x80],
        ),
    );
    let mut animated = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut animated, 2, 2);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_animated(2, 0).expect("two frames");
        let mut writer = encoder.write_header().expect("in memory");
        writer.write_image_data(&[255; 16]).expect("in memory");
        writer.write_image_data(&[7; 16]).expect("in memory");
        writer.finish().expect("in memory");
    }
    seeds.accepted("apng-two-frames", animated);

    let mut huge = SIGNATURE.to_vec();
    huge.extend(ihdr(0x7FFF_FFFF, 0x7FFF_FFFF, 8, 6));
    huge.extend(chunk(b"IDAT", &zlib(&[0; 64])));
    huge.extend(chunk(b"IEND", &[]));
    seeds.rejected("ihdr-claims-2147483647-square", huge);

    // 2048 × 2048 gray rows of zeros: 4 MiB of filtered rows in about 4 KiB,
    // 16 MiB once expanded to RGBA.
    let mut bomb = SIGNATURE.to_vec();
    bomb.extend(ihdr(2048, 2048, 8, 0));
    bomb.extend(chunk(b"IDAT", &zlib(&vec![0; 2048 * 2049])));
    bomb.extend(chunk(b"IEND", &[]));
    seeds.either("idat-zlib-bomb-2048-square", bomb);

    let mut icc = b"bomb\0\0".to_vec();
    icc.extend(zlib(&vec![0; 4 << 20]));
    let mut profile = SIGNATURE.to_vec();
    profile.extend(ihdr(1, 1, 8, 6));
    profile.extend(chunk(b"iCCP", &icc));
    profile.extend(chunk(b"IDAT", &zlib(&[0, 1, 2, 3, 4])));
    profile.extend(chunk(b"IEND", &[]));
    seeds.either("iccp-zlib-bomb-4mib", profile);

    let whole = png(
        16,
        16,
        png::ColorType::Rgba,
        png::BitDepth::Eight,
        &gradient(16, 16).into_raw(),
    );
    let idat = find(&whole, b"IDAT", 0);
    seeds.rejected("idat-truncated", whole[..idat + 20].to_vec());
    let mut crc = whole.clone();
    // The last byte of the IDAT chunk's CRC sits before IEND's length. The
    // decoder has the whole frame before it reaches that CRC, so the page
    // still shows.
    let iend = find(&crc, b"IEND", 0);
    crc[iend - 5] ^= 0xFF;
    seeds.accepted("idat-crc-mismatch", crc);
    let mut header = whole.clone();
    // The signature, IHDR's length, type and 13 bytes, then its CRC.
    header[8 + 4 + 4 + 13] ^= 0xFF;
    seeds.rejected("ihdr-crc-mismatch", header);
}

/// Animations in each container, with every disposal and blend, then
/// counts and canvases that lie and a stream cut short.
pub(crate) fn animations(seeds: &mut Seeds<'_>) {
    use lt_format_api::{Blend, Disposal};
    use lt_image::fixtures::{self, BLUE, CLEAR, Frame as Still, GREEN, LOSSY, RED};

    // WebP stores offsets halved, so every frame starts on an even pixel.
    let frames = [
        Still::solid(0, 0, 4, 4, RED, 40),
        Still::solid(2, 2, 2, 2, GREEN, 0).disposing(Disposal::Background),
        Still::solid(0, 2, 4, 2, BLUE, 100).disposing(Disposal::Previous),
    ];
    seeds.accepted(
        "gif-disposals-looping",
        fixtures::gif(4, 4, &frames, Some(0)),
    );
    let sourced = [
        frames[0].clone(),
        frames[1].clone().blending(Blend::Source),
        frames[2].clone(),
    ];
    seeds.accepted(
        "apng-source-blend-after-a-default-image",
        fixtures::apng(4, 4, &sourced, 2, Some(CLEAR)),
    );
    seeds.accepted("webp-lossless-disposals", fixtures::webp(4, 4, &sourced, 0));
    let lossy = Still::solid(0, 0, 3, 2, CLEAR, 50);
    seeds.accepted(
        "webp-lossy-then-lossless",
        fixtures::webp_container(
            4,
            4,
            1,
            &[
                (fixtures::anmf_header(&lossy), LOSSY.to_vec()),
                (
                    fixtures::anmf_header(&frames[1]),
                    fixtures::lossless(&frames[1]),
                ),
            ],
        ),
    );
    // One image is a still, which this provider leaves to the still provider.
    seeds.rejected("gif-one-frame", fixtures::gif(4, 4, &frames[..1], None));

    // A count within the specification's cap plays the frames the stream
    // holds; one past it makes the decoder ignore `acTL`, leaving a still.
    let declaring = |count: u32| {
        let mut file = fixtures::apng(4, 4, &frames[..2], 0, None);
        let at = find(&file, b"acTL", 0);
        patch(&mut file, at + 4, &count.to_be_bytes());
        let crc = crc32fast::hash(&file[at..at + 12]);
        patch(&mut file, at + 12, &crc.to_be_bytes());
        file
    };
    seeds.accepted(
        "apng-actl-claims-2-31-minus-1-frames",
        declaring(0x7FFF_FFFF),
    );
    seeds.rejected("apng-actl-claims-u32-max-frames", declaring(u32::MAX));
    // Ancillary control chunks whose CRC fails are skipped by `png`: a bad
    // `acTL` leaves a still, and a bad third `fcTL` stops the walk while
    // keeping the two frames before it playable.
    let mut bad_actl = fixtures::apng(4, 4, &frames[..2], 0, None);
    let at = find(&bad_actl, b"acTL", 0);
    bad_actl[at + 15] ^= 0xFF;
    seeds.rejected("apng-actl-bad-crc", bad_actl);
    let mut bad_fctl = fixtures::apng(4, 4, &frames, 0, None);
    let at = find(&bad_fctl, b"fcTL", 2);
    bad_fctl[at + 33] ^= 0xFF;
    seeds.accepted("apng-third-fctl-bad-crc", bad_fctl);
    // Canvases past the working set are left to the still provider. The
    // logical screen, after `GIF89a`.
    let mut screen = fixtures::gif(4, 4, &frames[..2], Some(0));
    patch(&mut screen, 6, &[0xFF; 4]);
    seeds.rejected("gif-screen-65535-square", screen);
    // The canvas, after `RIFF`, its size, `WEBP`, `VP8X`, its size and flags.
    let mut canvas = fixtures::webp(4, 4, &frames[..2], 0);
    patch(&mut canvas, 24, &[0xFF; 6]);
    seeds.rejected("webp-canvas-16m-square", canvas);
    // Cut after the last frame's code-size byte: the two frames before it play.
    let mut cut = fixtures::gif(4, 4, &frames, Some(0));
    cut.truncate(cut.len() - 6);
    seeds.accepted("gif-cut-in-its-last-frame", cut);
    // Frame 0 decodes, but frame 1's `fdAT` payload is damaged: the harness
    // must reject because it walks later frames as well as frame 0.
    let mut bad_apng = fixtures::apng(4, 4, &frames[..2], 0, None);
    let fdat = find(&bad_apng, b"fdAT", 0);
    let len = u32::from_be_bytes(bad_apng[fdat - 4..fdat].try_into().unwrap()) as usize;
    bad_apng[fdat + 8] ^= 0xFF;
    let crc = crc32fast::hash(&bad_apng[fdat..fdat + 4 + len]);
    patch(&mut bad_apng, fdat + 4 + len, &crc.to_be_bytes());
    seeds.rejected("apng-second-frame-damaged", bad_apng);
    // Same check on WebP: frame 0 decodes, frame 1's VP8L payload is damaged.
    let mut bad_webp = fixtures::webp(4, 4, &sourced[..2], 0);
    let vp8l = find(&bad_webp, b"VP8L", 1);
    bad_webp[vp8l + 8] ^= 0xFF;
    seeds.rejected("webp-second-frame-damaged", bad_webp);
}

pub(crate) fn thumbnails(seeds: &mut Seeds<'_>) {
    let page = Bgra8Image::from_fn(128, 96, |x, y| {
        [u8::try_from(x).unwrap(), u8::try_from(y).unwrap(), 90, 255]
    });
    let rendered = render(&page, ThumbnailPolicy::default()).expect("a page renders");
    seeds.accepted("rendered-128x96", rendered.jpeg);
    seeds.accepted(
        "gray-40x30",
        encode(
            DynamicImage::ImageLuma8(GrayImage::from_pixel(40, 30, image::Luma([77]))),
            ImageFormat::Jpeg,
        ),
    );
    let wide = DynamicImage::ImageRgb8(RgbImage::from_pixel(2048, 8, image::Rgb([1, 2, 3])));
    seeds.rejected("jpeg-2048x8-over-the-cap", encode(wide, ImageFormat::Jpeg));
    let whole = jpeg(64, 64);
    seeds.either("jpeg-truncated", whole[..whole.len() / 2].to_vec());
    seeds.rejected(
        "not-a-jpeg",
        b"\xFF\xD8\xFF\xE0 but nothing after the marker\n".to_vec(),
    );
}

/// A seed made with an outside tool, read from the corpus.
pub(crate) fn checked_in(target: &str, name: &str) -> Vec<u8> {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../corpus")
        .join(target)
        .join(name);
    std::fs::read(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

/// Big-endian `u32` fields of a HEIF box, `skip` bytes after its type.
fn box_fields(heif: &mut [u8], kind: &[u8], skip: usize, values: &[u32]) {
    let at = find(heif, kind, 0) + kind.len() + skip;
    for (i, value) in values.iter().enumerate() {
        patch(heif, at + 4 * i, &value.to_be_bytes());
    }
}

/// The `heif-enc` file, broken the ways a hostile or damaged file is.
pub(crate) fn heifs(seeds: &mut Seeds<'_>) {
    let heic = checked_in("probe_heif", "heic-16x12");
    seeds.rejected(
        "heic-truncated-mid-file",
        heic[..heic.len() * 6 / 10].to_vec(),
    );
    let ftyp = u32::from_be_bytes(heic[..4].try_into().unwrap()) as usize;
    seeds.rejected("heic-ftyp-only", heic[..ftyp].to_vec());
    // `ispe`: version and flags, then the width and height. Which sizes
    // libheif refuses before decoding depends on its version.
    for (name, size) in [
        ("heic-ispe-u32-max-square", u32::MAX),
        ("heic-ispe-zero-by-zero", 0),
    ] {
        let mut lying = heic.clone();
        box_fields(&mut lying, b"ispe", 4, &[size, size]);
        seeds.either(name, lying);
    }
    let mut garbled = heic.clone();
    let hvcc = find(&garbled, b"hvcC", 0);
    let size = u32::from_be_bytes(garbled[hvcc - 4..hvcc].try_into().unwrap()) as usize;
    garbled[hvcc + 4..hvcc - 4 + size].fill(0xFF);
    seeds.rejected("heic-hvcc-garbled", garbled);
    let mut mdat = heic.clone();
    let at = find(&mdat, b"mdat", 0);
    patch(&mut mdat, at - 4, &u32::MAX.to_be_bytes());
    seeds.either("heic-mdat-claims-4gib", mdat);
}
