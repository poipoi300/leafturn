//! Deterministic animated fixtures, made by the codecs' own encoders, for
//! the tests here and in the host (RFC 163). Every frame is lossless, so a
//! decode can be compared byte for byte.

use lt_format_api::{Blend, Disposal};

/// Straight RGBA red.
pub const RED: [u8; 4] = [255, 0, 0, 255];
/// Straight RGBA green.
pub const GREEN: [u8; 4] = [0, 255, 0, 255];
/// Straight RGBA blue.
pub const BLUE: [u8; 4] = [0, 0, 255, 255];
/// Transparent black.
pub const CLEAR: [u8; 4] = [0; 4];
/// The `VP8 ` chunk of a flat 3 by 2 gray lossy WebP, generated with
/// libwebp.
pub const LOSSY: &[u8] = b"VP8 \x18\0\0\0\x30\x01\0\x9d\x01\x2a\x03\0\x02\0\0\xc0\x12\x25\xa4\0\x03\x70\0\xfe\xf1\xd3\x80\0";

/// One frame: a rectangle of straight RGBA pixels and how it plays.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    /// Left edge on the canvas.
    pub x: u32,
    /// Top edge on the canvas.
    pub y: u32,
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// `width × height` pixels, row by row.
    pub pixels: Vec<[u8; 4]>,
    /// Display time in milliseconds; GIF keeps centiseconds.
    pub delay_ms: u32,
    /// What happens before the next frame.
    pub disposal: Disposal,
    /// How the frame combines with the canvas. GIF always blends over.
    pub blend: Blend,
}

impl Frame {
    /// A solid `color` rectangle shown for `delay_ms`, kept in place and
    /// blended over the canvas.
    #[must_use]
    pub fn solid(x: u32, y: u32, width: u32, height: u32, color: [u8; 4], delay_ms: u32) -> Self {
        Self {
            x,
            y,
            width,
            height,
            pixels: vec![color; (width * height) as usize],
            delay_ms,
            disposal: Disposal::None,
            blend: Blend::Over,
        }
    }

    /// The same frame with another disposal.
    #[must_use]
    pub const fn disposing(mut self, disposal: Disposal) -> Self {
        self.disposal = disposal;
        self
    }

    /// The same frame with another blend.
    #[must_use]
    pub const fn blending(mut self, blend: Blend) -> Self {
        self.blend = blend;
        self
    }

    fn rgba(&self) -> Vec<u8> {
        self.pixels.concat()
    }
}

/// A GIF. `repeats` is the NETSCAPE2.0 loop count, where 0 repeats forever;
/// `None` writes no loop extension, so the animation plays once.
///
/// # Panics
///
/// For a frame with partial alpha, more than 255 colours or a size beyond
/// what GIF stores.
#[must_use]
pub fn gif(width: u16, height: u16, frames: &[Frame], repeats: Option<u16>) -> Vec<u8> {
    let mut out = Vec::new();
    let mut encoder = gif::Encoder::new(&mut out, width, height, &[]).expect("GIF header");
    if let Some(repeats) = repeats {
        encoder
            .set_repeat(if repeats == 0 {
                gif::Repeat::Infinite
            } else {
                gif::Repeat::Finite(repeats)
            })
            .expect("loop extension");
    }
    for frame in frames {
        let mut palette: Vec<[u8; 3]> = Vec::new();
        let transparent = frame.pixels.iter().any(|pixel| pixel[3] == 0);
        let indices = frame
            .pixels
            .iter()
            .map(|pixel| {
                assert!(pixel[3] == 0 || pixel[3] == 255, "GIF alpha is binary");
                if pixel[3] == 0 {
                    return 0;
                }
                let rgb = [pixel[0], pixel[1], pixel[2]];
                let found = palette.iter().position(|entry| *entry == rgb);
                let index = found.unwrap_or_else(|| {
                    palette.push(rgb);
                    palette.len() - 1
                });
                u8::try_from(index + 1).expect("at most 255 colours")
            })
            .collect::<Vec<_>>();
        let mut table = vec![0; 3];
        table.extend(palette.concat());
        encoder
            .write_frame(&gif::Frame {
                left: u16::try_from(frame.x).expect("GIF offset"),
                top: u16::try_from(frame.y).expect("GIF offset"),
                width: u16::try_from(frame.width).expect("GIF size"),
                height: u16::try_from(frame.height).expect("GIF size"),
                delay: u16::try_from(frame.delay_ms / 10).expect("GIF delay"),
                dispose: match frame.disposal {
                    Disposal::None => gif::DisposalMethod::Keep,
                    Disposal::Background => gif::DisposalMethod::Background,
                    Disposal::Previous => gif::DisposalMethod::Previous,
                },
                transparent: transparent.then_some(0),
                palette: Some(table),
                buffer: indices.into(),
                ..gif::Frame::default()
            })
            .expect("GIF frame");
    }
    drop(encoder);
    out
}

/// An APNG of RGBA frames that plays `plays` times, 0 for forever. With a
/// `default` colour, a solid default image precedes the animation and is not
/// part of it; otherwise the first frame is the default image and must
/// cover the canvas.
///
/// # Panics
///
/// When the encoder refuses a frame.
#[must_use]
pub fn apng(
    width: u32,
    height: u32,
    frames: &[Frame],
    plays: u32,
    default: Option<[u8; 4]>,
) -> Vec<u8> {
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder
        .set_animated(u32::try_from(frames.len()).expect("frame count"), plays)
        .expect("acTL");
    encoder
        .set_sep_def_img(default.is_some())
        .expect("default image");
    let mut writer = encoder.write_header().expect("PNG header");
    if let Some(color) = default {
        writer
            .write_image_data(&color.repeat((width * height) as usize))
            .expect("default image");
    }
    for frame in frames {
        writer.reset_frame_position().expect("fcTL");
        writer
            .set_frame_dimension(frame.width, frame.height)
            .expect("fcTL");
        writer.set_frame_position(frame.x, frame.y).expect("fcTL");
        writer
            .set_frame_delay(u16::try_from(frame.delay_ms).expect("APNG delay"), 1000)
            .expect("fcTL");
        writer
            .set_dispose_op(match frame.disposal {
                Disposal::None => png::DisposeOp::None,
                Disposal::Background => png::DisposeOp::Background,
                Disposal::Previous => png::DisposeOp::Previous,
            })
            .expect("fcTL");
        writer
            .set_blend_op(match frame.blend {
                Blend::Source => png::BlendOp::Source,
                Blend::Over => png::BlendOp::Over,
            })
            .expect("fcTL");
        writer.write_image_data(&frame.rgba()).expect("APNG frame");
    }
    writer.finish().expect("IEND");
    out
}

/// One `ANMF` frame's header fields, for hand-built WebP containers.
#[must_use]
pub fn anmf_header(frame: &Frame) -> [u8; 16] {
    assert!(
        frame.x.is_multiple_of(2) && frame.y.is_multiple_of(2),
        "WebP offsets are even"
    );
    let mut header = [0; 16];
    let fields = [
        frame.x / 2,
        frame.y / 2,
        frame.width - 1,
        frame.height - 1,
        frame.delay_ms,
    ];
    for (at, value) in fields.into_iter().enumerate() {
        header[at * 3..at * 3 + 3].copy_from_slice(&value.to_le_bytes()[..3]);
    }
    header[15] = u8::from(frame.blend == Blend::Source) << 1
        | u8::from(frame.disposal == Disposal::Background);
    header
}

/// A RIFF chunk, padded to an even length.
#[must_use]
pub fn chunk(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut out = kind.to_vec();
    out.extend_from_slice(
        &u32::try_from(payload.len())
            .expect("chunk size")
            .to_le_bytes(),
    );
    out.extend_from_slice(payload);
    if payload.len() % 2 == 1 {
        out.push(0);
    }
    out
}

/// An animated WebP container: `VP8X` with the animation and alpha flags,
/// `ANIM` with `loops` (0 forever), then one `ANMF` per entry with its
/// header and the given image chunks.
#[must_use]
pub fn webp_container(
    width: u32,
    height: u32,
    loops: u16,
    frames: &[([u8; 16], Vec<u8>)],
) -> Vec<u8> {
    let mut vp8x = vec![0x12, 0, 0, 0];
    vp8x.extend_from_slice(&(width - 1).to_le_bytes()[..3]);
    vp8x.extend_from_slice(&(height - 1).to_le_bytes()[..3]);
    let mut anim = vec![0; 4];
    anim.extend_from_slice(&loops.to_le_bytes());
    let mut body = b"WEBP".to_vec();
    body.extend(chunk(b"VP8X", &vp8x));
    body.extend(chunk(b"ANIM", &anim));
    for (header, image) in frames {
        let mut payload = header.to_vec();
        payload.extend_from_slice(image);
        body.extend(chunk(b"ANMF", &payload));
    }
    chunk(b"RIFF", &body)
}

/// The `VP8L` chunk of a frame encoded losslessly.
///
/// # Panics
///
/// When the encoder refuses the frame.
#[must_use]
pub fn lossless(frame: &Frame) -> Vec<u8> {
    let mut encoded = Vec::new();
    image_webp::WebPEncoder::new(&mut encoded)
        .encode(
            &frame.rgba(),
            frame.width,
            frame.height,
            image_webp::ColorType::Rgba8,
        )
        .expect("lossless WebP");
    // Past the 12-byte RIFF header sits the only chunk.
    encoded.split_off(12)
}

/// An animated WebP of lossless frames that plays `loops` times, 0 for
/// forever.
#[must_use]
pub fn webp(width: u32, height: u32, frames: &[Frame], loops: u16) -> Vec<u8> {
    let frames: Vec<_> = frames
        .iter()
        .map(|frame| (anmf_header(frame), lossless(frame)))
        .collect();
    webp_container(width, height, loops, &frames)
}

/// The canvas a sequence of frames should leave after each frame, by the
/// rules of RFC 163, for comparing decodes against. Partial alpha is not
/// modelled; fixtures use opaque or transparent pixels.
#[must_use]
pub fn expected(width: u32, height: u32, frames: &[Frame]) -> Vec<Vec<[u8; 4]>> {
    let mut canvas = vec![CLEAR; (width * height) as usize];
    let mut owed: Option<(&Frame, Vec<[u8; 4]>)> = None;
    let mut out = Vec::new();
    for frame in frames {
        if let Some((last, saved)) = owed.take() {
            for ((_, slot), before) in cells(last, width, height).zip(saved) {
                match last.disposal {
                    Disposal::None => {}
                    Disposal::Background => canvas[slot] = CLEAR,
                    Disposal::Previous => canvas[slot] = before,
                }
            }
        }
        let saved = cells(frame, width, height)
            .map(|(_, slot)| canvas[slot])
            .collect();
        for (index, slot) in cells(frame, width, height) {
            let pixel = frame.pixels[index];
            if frame.blend == Blend::Source || pixel[3] != 0 {
                canvas[slot] = pixel;
            }
        }
        owed = Some((frame, saved));
        out.push(canvas.clone());
    }
    out
}

/// Each on-canvas cell of a frame: its index in the frame and on the canvas.
fn cells(frame: &Frame, width: u32, height: u32) -> impl Iterator<Item = (usize, usize)> + '_ {
    (0..frame.height).flat_map(move |row| {
        (0..frame.width).filter_map(move |column| {
            let (x, y) = (frame.x + column, frame.y + row);
            (x < width && y < height).then(|| {
                (
                    (row * frame.width + column) as usize,
                    (y * width + x) as usize,
                )
            })
        })
    })
}
