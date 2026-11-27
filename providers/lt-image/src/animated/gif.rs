//! GIF frames through the `gif` crate.
//!
//! The scan reads every frame's metadata without running LZW. A NETSCAPE2.0
//! loop count of 0 repeats forever and n repeats n times after the first
//! play, so the animation plays n + 1 times, as Chromium and Firefox do; a
//! GIF without one plays once. Delays are declared in centiseconds.
//! Disposal "unspecified" and "keep" both leave the frame in place, and a
//! transparent index is the only alpha, so frames always blend over.

use std::io::BufReader;

use gif::{
    ColorOutput, DecodeOptions, Decoder, DecodingError, DisposalMethod, MemoryLimit, Repeat,
};
use lt_format_api::{Blend, Disposal, FrameTiming, MAX_FRAMES, PlayCount, ProviderError};

use super::{Animation, FrameInfo, Frames, Layout, Shared, SharedReader};

/// Reads the logical screen, frame metadata and loop count. `None` when a
/// truncated or damaged stream leaves fewer than two whole frames: the
/// still provider then decides what to show.
pub(super) fn scan(source: &Shared) -> Result<Option<Animation>, ProviderError> {
    let mut options = options();
    options.skip_frame_decoding(true);
    let Ok(mut decoder) = options.read_info(source.reader()) else {
        return Ok(None);
    };
    let (width, height) = (u32::from(decoder.width()), u32::from(decoder.height()));
    if width == 0 || height == 0 {
        return Ok(None);
    }
    let mut frames = Vec::new();
    loop {
        match decoder.next_frame_info() {
            Ok(Some(frame)) => frames.push(FrameInfo {
                x: u32::from(frame.left),
                y: u32::from(frame.top),
                width: u32::from(frame.width),
                height: u32::from(frame.height),
                timing: FrameTiming {
                    delay_ms: u32::from(frame.delay) * 10,
                    disposal: match frame.dispose {
                        DisposalMethod::Any | DisposalMethod::Keep => Disposal::None,
                        DisposalMethod::Background => Disposal::Background,
                        DisposalMethod::Previous => Disposal::Previous,
                    },
                    blend: Blend::Over,
                },
            }),
            Ok(None) => break,
            // The frame being skipped when the stream broke is incomplete.
            Err(_) => {
                frames.pop();
                break;
            }
        }
        if frames.len() > MAX_FRAMES {
            break;
        }
    }
    // RGBA output decodes through a plane of palette indices, a byte a pixel.
    let staging = frames
        .iter()
        .map(|frame| u64::from(frame.width) * u64::from(frame.height))
        .max()
        .unwrap_or(0);
    Ok(Some(Animation {
        width,
        height,
        frames,
        plays: match decoder.repeat() {
            Repeat::Infinite => PlayCount::Forever,
            Repeat::Finite(repeats) => PlayCount::Times(u32::from(repeats) + 1),
        },
        orientation: 0,
        staging,
        layout: Layout::Gif,
    }))
}

/// Decodes frames in stream order.
pub(super) fn frames(source: &Shared) -> Result<Box<dyn Frames>, ProviderError> {
    let decoder = options().read_info(source.reader()).map_err(gif_error)?;
    Ok(Box::new(GifFrames(decoder)))
}

fn options() -> DecodeOptions {
    let mut options = DecodeOptions::new();
    options.set_color_output(ColorOutput::RGBA);
    options.set_memory_limit(MemoryLimit::Bytes(
        super::codec_limit().try_into().expect("a non-zero limit"),
    ));
    options
}

struct GifFrames(Decoder<BufReader<SharedReader>>);

impl Frames for GifFrames {
    /// Decodes straight into `out`, which holds the only copy of the frame:
    /// its size was budgeted at open, and the scan checked it then.
    fn next(&mut self, frame: &FrameInfo, out: &mut Vec<u8>) -> Result<usize, ProviderError> {
        let decoded = self
            .0
            .next_frame_info()
            .map_err(gif_error)?
            .ok_or(ProviderError::Truncated)?;
        if (u32::from(decoded.width), u32::from(decoded.height)) != (frame.width, frame.height) {
            return Err(ProviderError::Corrupt(
                "GIF frame changed after open".into(),
            ));
        }
        out.clear();
        out.resize(self.0.buffer_size(), 0);
        self.0.read_into_buffer(out).map_err(gif_error)?;
        Ok(frame.width as usize * 4)
    }
}

fn gif_error(error: DecodingError) -> ProviderError {
    match error {
        DecodingError::Io(error) => super::super::io_error(error),
        DecodingError::OutOfMemory | DecodingError::MemoryLimit => super::memory(),
        DecodingError::UnexpectedEof => ProviderError::Truncated,
        other => ProviderError::Corrupt(other.to_string()),
    }
}
