//! Animated WebP frames: a RIFF walk for the canvas, the loop count and
//! the frame headers; each frame's bitstream decodes alone through
//! `image-webp`.
//!
//! The loop count is already the total play count, 0 for forever, and
//! durations are milliseconds. image-webp's own animation path skips
//! disposal unless a background colour is set and keeps its canvas across
//! a reset, so every frame is wrapped as a standalone image and composited
//! by the shared canvas instead.

use std::io::{BufReader, Cursor, Read as _};
use std::sync::Arc;

use image_webp::WebPDecoder;
use lt_format_api::{Blend, Disposal, FrameTiming, MAX_FRAMES, PlayCount, ProviderError};

use super::{Animation, FrameInfo, Frames, Layout, Shared, SharedReader, check_inside};

/// Whether a head is a WebP whose `VP8X` chunk sets the animation flag.
pub(super) fn is_animated(head: &[u8]) -> bool {
    head.len() > 20
        && head.starts_with(b"RIFF")
        && &head[8..16] == b"WEBPVP8X"
        && head[20] & 0x02 != 0
}

/// Where one frame's encoded image lies in the source.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Bitstream {
    /// `VP8 ` or `VP8L`.
    kind: [u8; 4],
    offset: u64,
    len: u32,
    /// The `ALPH` chunk of a lossy frame.
    alpha: Option<(u64, u32)>,
}

impl Bitstream {
    /// Bytes of the standalone image this frame becomes.
    fn staged_bytes(&self) -> u64 {
        let alpha = self.alpha.map_or(0, |(_, len)| u64::from(len) + 9);
        12 + 18 + alpha + u64::from(self.len) + 9
    }
}

/// A sequential walk with relative skips, so that buffered bytes survive.
struct Walk {
    reader: BufReader<SharedReader>,
    position: u64,
}

impl Walk {
    fn read<const N: usize>(&mut self) -> Option<[u8; N]> {
        let mut bytes = [0; N];
        self.reader.read_exact(&mut bytes).ok()?;
        self.position += N as u64;
        Some(bytes)
    }

    /// Skips forward; a skip past the end shows when the next read fails.
    fn skip_to(&mut self, target: u64) -> Option<()> {
        let delta = i64::try_from(target.checked_sub(self.position)?).ok()?;
        self.reader.seek_relative(delta).ok()?;
        self.position = target;
        Some(())
    }
}

fn u24(bytes: &[u8]) -> u32 {
    u32::from_le_bytes([bytes[0], bytes[1], bytes[2], 0])
}

fn u32le(bytes: &[u8]) -> u32 {
    u32::from_le_bytes(bytes[..4].try_into().expect("four bytes"))
}

/// Walks the RIFF chunks. `None` for a WebP that is not animated, or a
/// stream that breaks before two whole frames.
pub(super) fn scan(source: &Shared) -> Result<Option<Animation>, ProviderError> {
    let mut walk = Walk {
        reader: source.reader(),
        position: 0,
    };
    let Some(riff) = walk.read::<12>() else {
        return Ok(None);
    };
    if !riff.starts_with(b"RIFF") || &riff[8..] != b"WEBP" {
        return Ok(None);
    }
    // A stream cut short ends where its bytes do, not where RIFF says.
    let end = (8 + u64::from(u32le(&riff[4..]))).min(source.len().unwrap_or(u64::MAX));
    let mut canvas = None;
    let mut plays = PlayCount::Forever;
    let mut orientation = 0;
    let mut frames = Vec::new();
    let mut streams = Vec::new();
    while walk.position + 8 <= end && frames.len() <= MAX_FRAMES {
        let Some(header) = walk.read::<8>() else {
            break;
        };
        let size = u32le(&header[4..]);
        let next = walk.position + u64::from(size) + u64::from(size & 1);
        if next > end {
            break;
        }
        match &header[..4] {
            b"VP8X" if size >= 10 => {
                let Some(fields) = walk.read::<10>() else {
                    break;
                };
                if fields[0] & 0x02 == 0 {
                    return Ok(None);
                }
                canvas = Some((u24(&fields[4..]) + 1, u24(&fields[7..]) + 1));
            }
            b"ANIM" if size >= 6 => {
                let Some(fields) = walk.read::<6>() else {
                    break;
                };
                plays = match u16::from_le_bytes([fields[4], fields[5]]) {
                    0 => PlayCount::Forever,
                    times => PlayCount::Times(u32::from(times)),
                };
            }
            b"ANMF" if size >= 16 => {
                let Some(fields) = walk.read::<16>() else {
                    break;
                };
                let Some(stream) = frame_bitstream(&mut walk, next)? else {
                    break;
                };
                frames.push(FrameInfo {
                    x: u24(&fields) * 2,
                    y: u24(&fields[3..]) * 2,
                    width: u24(&fields[6..]) + 1,
                    height: u24(&fields[9..]) + 1,
                    timing: FrameTiming {
                        delay_ms: u24(&fields[12..]),
                        disposal: if fields[15] & 0x01 == 0 {
                            Disposal::None
                        } else {
                            Disposal::Background
                        },
                        blend: if fields[15] & 0x02 == 0 {
                            Blend::Over
                        } else {
                            Blend::Source
                        },
                    },
                });
                streams.push(stream);
            }
            b"EXIF" => {
                let len = usize::try_from(size).unwrap_or(usize::MAX);
                if len <= super::super::MAX_METADATA_BYTES {
                    let mut exif = vec![0; len];
                    if walk.reader.read_exact(&mut exif).is_err() {
                        break;
                    }
                    walk.position += u64::from(size);
                    orientation = super::super::orientation(Some(exif));
                }
            }
            _ => {}
        }
        if walk.skip_to(next).is_none() {
            break;
        }
    }
    let Some((width, height)) = canvas else {
        return Ok(None);
    };
    for frame in &frames {
        check_inside(frame, (width, height))?;
    }
    // A frame decodes from its staged copy. image-webp copies a lossy
    // frame's partitions while reading them, at most three times their size
    // as its buffers grow, and decodes through planes under two frames of
    // RGBA: YUV, and an alpha plane decoded as lossless RGBA.
    let staging = streams
        .iter()
        .zip(&frames)
        .map(|(stream, frame)| {
            stream.staged_bytes().saturating_mul(4)
                + super::rgba_bytes(frame.width, frame.height) * 2
        })
        .max()
        .unwrap_or(0);
    Ok(Some(Animation {
        width,
        height,
        frames,
        plays,
        orientation,
        staging,
        layout: Layout::Webp(streams.into()),
    }))
}

/// Finds the image chunks inside one `ANMF` payload that ends at `end`.
/// `None` when the stream breaks inside it.
fn frame_bitstream(walk: &mut Walk, end: u64) -> Result<Option<Bitstream>, ProviderError> {
    let mut alpha = None;
    while walk.position + 8 <= end {
        let Some(header) = walk.read::<8>() else {
            return Ok(None);
        };
        let size = u32le(&header[4..]);
        let offset = walk.position;
        let next = offset + u64::from(size) + u64::from(size & 1);
        if next > end {
            return Err(ProviderError::Corrupt(
                "WebP frame chunk overruns its frame".into(),
            ));
        }
        match &header[..4] {
            b"ALPH" => alpha = Some((offset, size)),
            kind @ (b"VP8 " | b"VP8L") => {
                if alpha.is_some() && kind == b"VP8L" {
                    return Err(ProviderError::Corrupt(
                        "WebP alpha before a lossless frame".into(),
                    ));
                }
                return Ok(Some(Bitstream {
                    kind: kind.try_into().expect("four bytes"),
                    offset,
                    len: size,
                    alpha,
                }));
            }
            // Unknown chunks inside a frame are ignored, as the container
            // specification asks.
            _ => {}
        }
        if walk.skip_to(next).is_none() {
            return Ok(None);
        }
    }
    Err(ProviderError::Corrupt("WebP frame without an image".into()))
}

/// Decodes the frames in order, each from its own bitstream.
pub(super) fn frames(source: &Shared, streams: Arc<[Bitstream]>) -> Box<dyn Frames> {
    Box::new(WebpFrames {
        source: source.clone(),
        streams,
        next: 0,
        staged: Vec::new(),
    })
}

struct WebpFrames {
    source: Shared,
    streams: Arc<[Bitstream]>,
    next: usize,
    staged: Vec<u8>,
}

impl WebpFrames {
    /// Wraps a frame's chunks as a standalone WebP. A frame with alpha, or
    /// a lossless one, gets a `VP8X` header with the alpha flag, so that
    /// image-webp returns RGBA whatever the lossless alpha hint says. The
    /// canvas that header declares is the frame's, so the image chunk must
    /// match the frame: the lossless decoder checks its own header, and a
    /// lossy keyframe is checked here.
    fn stage(&mut self, stream: &Bitstream, frame: &FrameInfo) -> Result<(), ProviderError> {
        let staged = &mut self.staged;
        staged.clear();
        staged.extend_from_slice(b"RIFF\0\0\0\0WEBP");
        if stream.alpha.is_some() || &stream.kind == b"VP8L" {
            staged.extend_from_slice(b"VP8X\x0a\0\0\0\x10\0\0\0");
            staged.extend_from_slice(&(frame.width - 1).to_le_bytes()[..3]);
            staged.extend_from_slice(&(frame.height - 1).to_le_bytes()[..3]);
        }
        let chunks = stream.alpha.map(|alpha| (*b"ALPH", alpha));
        for (kind, (offset, len)) in chunks
            .into_iter()
            .chain([(stream.kind, (stream.offset, stream.len))])
        {
            staged.extend_from_slice(&kind);
            staged.extend_from_slice(&len.to_le_bytes());
            let start = staged.len();
            staged.resize(start + len as usize, 0);
            self.source.read_exact_at(offset, &mut staged[start..])?;
            if kind == *b"VP8 "
                && super::super::keyframe_size(&staged[start..])
                    != Some((frame.width, frame.height))
            {
                return Err(ProviderError::Corrupt(
                    "WebP frame and keyframe sizes differ".into(),
                ));
            }
            if len % 2 == 1 {
                staged.push(0);
            }
        }
        let riff = u32::try_from(staged.len() - 8).map_err(|_| super::memory())?;
        staged[4..8].copy_from_slice(&riff.to_le_bytes());
        Ok(())
    }
}

impl Frames for WebpFrames {
    fn next(&mut self, frame: &FrameInfo, out: &mut Vec<u8>) -> Result<usize, ProviderError> {
        let stream = *self
            .streams
            .get(self.next)
            .ok_or(ProviderError::Truncated)?;
        self.next += 1;
        self.stage(&stream, frame)?;
        let mut decoder = WebPDecoder::new(Cursor::new(self.staged.as_slice()))
            .map_err(super::super::webp_error)?;
        decoder.set_memory_limit(usize::try_from(super::codec_limit()).expect("fits usize"));
        let size = decoder.output_buffer_size().ok_or_else(super::memory)?;
        out.clear();
        out.resize(size, 0);
        decoder.read_image(out).map_err(super::super::webp_error)?;
        if !decoder.has_alpha() {
            let pixels = frame.width as usize * frame.height as usize;
            out.resize(pixels * 4, 0);
            for index in (0..pixels).rev() {
                let rgb = [out[index * 3], out[index * 3 + 1], out[index * 3 + 2]];
                out[index * 4..index * 4 + 4].copy_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
            }
        }
        Ok(frame.width as usize * 4)
    }
}
