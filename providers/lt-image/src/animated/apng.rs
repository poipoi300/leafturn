//! APNG frames: a chunk walk for the frame controls, the `png` crate for
//! pixels.
//!
//! `num_plays` is already the total play count, 0 for forever. A frame
//! delay of `delay_num / delay_den` seconds reads a zero denominator as 100,
//! and a first frame that disposes to previous disposes to background, as
//! the specification says. When the first `fcTL` follows the `IDAT`, the
//! default image is not part of the animation and is skipped.

use std::io::{BufReader, Read as _};

use lt_format_api::{Blend, Disposal, FrameTiming, MAX_FRAMES, PlayCount, ProviderError};
use png::{ColorType, DecodingError, Limits, Reader, Transformations};

use super::{Animation, FrameInfo, Frames, Layout, Shared, SharedReader, check_inside};

const SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];

/// Whether a head may begin an APNG: a PNG whose `acTL` precedes the first
/// `IDAT`, or whose head ends before either shows.
pub(super) fn may_animate(head: &[u8]) -> bool {
    let Some(mut rest) = head.strip_prefix(&SIGNATURE) else {
        return false;
    };
    while let Some((header, _)) = rest.split_first_chunk::<8>() {
        match &header[4..] {
            b"acTL" => return true,
            b"IDAT" => return false,
            _ => {}
        }
        let length = u32::from_be_bytes(header[..4].try_into().expect("four bytes")) as usize;
        let Some(next) = length.checked_add(12).and_then(|skip| rest.get(skip..)) else {
            break;
        };
        rest = next;
    }
    true
}

/// Walks the chunks for the canvas, the animation control and every frame
/// control. `None` for a PNG that is not animated, or a stream that breaks
/// before two whole frames.
pub(super) fn scan(source: &Shared) -> Result<Option<Animation>, ProviderError> {
    let mut reader = source.reader();
    let mut signature = [0; 8];
    if reader.read_exact(&mut signature).is_err() || signature != SIGNATURE {
        return Ok(None);
    }
    let mut canvas = None;
    let mut control = None;
    let mut frames = Vec::new();
    let mut image_data = false;
    let mut complete = false;
    while frames.len() <= MAX_FRAMES {
        let mut header = [0; 8];
        if reader.read_exact(&mut header).is_err() {
            break;
        }
        let length = u32::from_be_bytes(header[..4].try_into().expect("four bytes"));
        if length > 0x7fff_ffff {
            return Err(ProviderError::Corrupt(
                "PNG chunk length above 2^31 - 1".into(),
            ));
        }
        let mut payload = [0; 26];
        let fixed = match &header[4..] {
            b"IHDR" => 13,
            b"acTL" if !image_data => 8,
            b"fcTL" => 26,
            b"IEND" => {
                complete = true;
                break;
            }
            kind => {
                image_data |= kind == b"IDAT";
                0
            }
        };
        if fixed > 0 {
            if length != fixed {
                return Err(ProviderError::Corrupt(
                    "PNG control chunk of the wrong length".into(),
                ));
            }
            if reader.read_exact(&mut payload[..fixed as usize]).is_err() {
                break;
            }
        }
        let field =
            |at: usize| u32::from_be_bytes(payload[at..at + 4].try_into().expect("four bytes"));
        match &header[4..] {
            b"IHDR" => canvas = Some((field(0), field(4))),
            b"acTL" if !image_data => control = Some((field(0), field(4))),
            b"fcTL" => frames.push((frame_control(&payload)?, !image_data)),
            _ => {}
        }
        if reader.seek_relative(i64::from(length - fixed) + 4).is_err() {
            break;
        }
    }
    let (Some((width, height)), Some((declared, plays))) = (canvas, control) else {
        return Ok(None);
    };
    if !complete {
        // The frame whose data the stream cut is incomplete.
        frames.pop();
    }
    frames.truncate(declared as usize);
    let canvas = super::canvas_size(width, height)?;
    let mut infos = Vec::with_capacity(frames.len());
    for (index, (mut frame, before_image)) in frames.into_iter().enumerate() {
        check_inside(&frame, canvas)?;
        if index == 0 {
            if before_image
                && (frame.x, frame.y, frame.width, frame.height) != (0, 0, width, height)
            {
                return Err(ProviderError::Corrupt(
                    "the default image frame must cover the canvas".into(),
                ));
            }
            if frame.timing.disposal == Disposal::Previous {
                frame.timing.disposal = Disposal::Background;
            }
        }
        infos.push(frame);
    }
    Ok(Some(Animation {
        width,
        height,
        frames: infos,
        plays: if plays == 0 {
            PlayCount::Forever
        } else {
            PlayCount::Times(plays)
        },
        orientation: 0,
        // The png crate expands each frame into a buffer the size of the
        // whole image.
        staging: super::rgba_bytes(width, height),
        layout: Layout::Png,
    }))
}

/// One `fcTL` payload, past its sequence number.
fn frame_control(payload: &[u8; 26]) -> Result<FrameInfo, ProviderError> {
    let field = |at: usize| u32::from_be_bytes(payload[at..at + 4].try_into().expect("four bytes"));
    let short = |at: usize| u32::from(u16::from_be_bytes([payload[at], payload[at + 1]]));
    let denominator = match short(22) {
        0 => 100,
        denominator => denominator,
    };
    Ok(FrameInfo {
        width: field(4),
        height: field(8),
        x: field(12),
        y: field(16),
        timing: FrameTiming {
            delay_ms: super::delay_ms(short(20), denominator),
            disposal: match payload[24] {
                0 => Disposal::None,
                1 => Disposal::Background,
                2 => Disposal::Previous,
                _ => return Err(ProviderError::Corrupt("unknown APNG dispose_op".into())),
            },
            blend: match payload[25] {
                0 => Blend::Source,
                1 => Blend::Over,
                _ => return Err(ProviderError::Corrupt("unknown APNG blend_op".into())),
            },
        },
    })
}

/// Decodes frames in stream order.
pub(super) fn frames(source: &Shared) -> Result<Box<dyn Frames>, ProviderError> {
    let bytes = usize::try_from(super::codec_limit()).expect("the codec limit fits usize");
    let mut decoder = png::Decoder::new_with_limits(source.reader(), Limits { bytes });
    decoder.set_transformations(
        Transformations::EXPAND | Transformations::STRIP_16 | Transformations::ALPHA,
    );
    decoder.set_ignore_text_chunk(true);
    decoder.set_ignore_iccp_chunk(true);
    let reader = decoder.read_info().map_err(png_error)?;
    Ok(Box::new(PngFrames {
        skip_default: reader.info().frame_control().is_none(),
        reader,
        rows: Vec::new(),
    }))
}

struct PngFrames {
    reader: Reader<BufReader<SharedReader>>,
    skip_default: bool,
    rows: Vec<u8>,
}

impl Frames for PngFrames {
    fn next(&mut self, frame: &FrameInfo, out: &mut Vec<u8>) -> Result<usize, ProviderError> {
        if std::mem::take(&mut self.skip_default) {
            self.reader.next_frame_info().map_err(png_error)?;
        }
        let size = self.reader.output_buffer_size().ok_or_else(super::memory)?;
        self.rows.resize(size, 0);
        let output = self.reader.next_frame(&mut self.rows).map_err(png_error)?;
        if (output.width, output.height) != (frame.width, frame.height) {
            return Err(ProviderError::Corrupt(
                "APNG frame changed after open".into(),
            ));
        }
        let samples = output.color_type.samples();
        // Interlaced frames are expanded at the stride of the whole image.
        let stride = if self.reader.info().interlaced {
            self.reader.info().width as usize * samples
        } else {
            output.line_size
        };
        let width = frame.width as usize;
        out.clear();
        for row in self.rows.chunks(stride).take(frame.height as usize) {
            let row = &row[..width * samples];
            match output.color_type {
                ColorType::Rgba => out.extend_from_slice(row),
                ColorType::GrayscaleAlpha => out.extend(
                    row.as_chunks::<2>()
                        .0
                        .iter()
                        .flat_map(|&[gray, alpha]| [gray, gray, gray, alpha]),
                ),
                other => {
                    return Err(ProviderError::Corrupt(format!(
                        "APNG expanded to {other:?}"
                    )));
                }
            }
        }
        Ok(width * 4)
    }
}

fn png_error(error: DecodingError) -> ProviderError {
    match error {
        DecodingError::IoError(error) => super::super::io_error(error),
        DecodingError::LimitsExceeded => super::memory(),
        other => ProviderError::Corrupt(other.to_string()),
    }
}
