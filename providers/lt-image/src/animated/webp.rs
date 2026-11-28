//! Animated WebP frames: a RIFF walk for the canvas, the loop count and
//! the frame headers; each frame's bitstream decodes alone through
//! `image-webp`.
//!
//! The loop count is already the total play count, 0 for forever, and
//! durations are milliseconds. image-webp's own animation path skips
//! disposal unless a background colour is set and keeps its canvas across
//! a reset, so every frame is wrapped as a standalone image and composited
//! by the shared canvas instead.

use std::io::{BufRead, BufReader, Cursor, Read as _};
use std::ops::Range;
use std::sync::Arc;

use image_webp::WebPDecoder;
use lt_format_api::{Blend, Disposal, FrameTiming, MAX_FRAMES, PlayCount, ProviderError};

use super::{Animation, FrameInfo, Frames, Layout, Shared, SharedReader, check_inside};
use crate::{vp8, vp8l};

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
    /// What image-webp's lossless decoder holds for the `VP8L` chunk, or
    /// for a lossless `ALPH` chunk.
    lossless: u64,
    /// The largest partition buffer a `VP8 ` chunk declares but cannot
    /// fill.
    unbacked: u64,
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

    fn read_vec(&mut self, len: u64) -> Option<Vec<u8>> {
        let mut bytes = vec![0; usize::try_from(len).ok()?];
        self.reader.read_exact(&mut bytes).ok()?;
        self.position += len;
        Some(bytes)
    }

    /// The largest partition buffer the `VP8 ` payload of `len` bytes here
    /// declares but cannot fill, reading only its first bytes and its
    /// partition sizes. A payload the source cuts short fails to stage
    /// before image-webp reads it, so it is counted as filled.
    fn unbacked(&mut self, len: u32) -> u64 {
        let start = self.position;
        let head = (vp8::HEAD_BYTES as u64).min(u64::from(len));
        let Some(layout) = self.read_vec(head).and_then(|bytes| {
            let layout = vp8::layout(&bytes)?;
            Some((layout, bytes))
        }) else {
            return 0;
        };
        let (layout, bytes) = layout;
        let range = layout.sizes();
        let mut sizes = Vec::new();
        if !range.is_empty() && range.end <= u64::from(len) {
            let within = |at: u64| usize::try_from(at.min(head)).expect("within the head");
            sizes.extend_from_slice(&bytes[within(range.start)..within(range.end)]);
            let from = range.start.max(head);
            if range.end > from {
                match self
                    .skip_to(start + from)
                    .and_then(|()| self.read_vec(range.end - from))
                {
                    Some(rest) => sizes.extend(rest),
                    None => return 0,
                }
            }
        }
        layout.unbacked(len, &sizes)
    }

    /// Skips forward; a skip past the end shows when the next read fails.
    fn skip_to(&mut self, target: u64) -> Option<()> {
        let delta = i64::try_from(target.checked_sub(self.position)?).ok()?;
        self.reader.seek_relative(delta).ok()?;
        self.position = target;
        Some(())
    }

    /// Prices the `kind` payload of `len` bytes here in a frame of `size`,
    /// reading as little of it as the pre-scan needs. A bitstream the
    /// pre-scan refuses is refused again before its decode, so it is priced
    /// at nothing.
    fn price(&mut self, kind: [u8; 4], len: u32, size: (u32, u32)) -> u64 {
        let mut payload = (&mut self.reader).take(u64::from(len));
        let peak = lossless_peak(kind, &mut payload, size).unwrap_or(0);
        self.position += u64::from(len) - payload.limit();
        peak
    }
}

/// What image-webp's lossless decoder holds for a frame's `VP8L` payload,
/// or its `ALPH` payload, whose alpha decodes after a keyframe of the
/// frame's size, at most 16,383 pixels a side.
fn lossless_peak(
    kind: [u8; 4],
    payload: impl BufRead,
    (width, height): (u32, u32),
) -> Result<u64, ProviderError> {
    if &kind == b"VP8L" {
        return vp8l::lossless_peak(payload, (width, height));
    }
    match (u16::try_from(width), u16::try_from(height)) {
        (Ok(width), Ok(height)) if width < 16_384 && height < 16_384 => {
            vp8l::alpha_peak(payload, (width, height))
        }
        _ => Ok(0),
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
                let (width, height) = (u24(&fields[6..]) + 1, u24(&fields[9..]) + 1);
                let Some(stream) = frame_bitstream(&mut walk, next, (width, height))? else {
                    break;
                };
                frames.push(FrameInfo {
                    x: u24(&fields) * 2,
                    y: u24(&fields[3..]) * 2,
                    width,
                    height,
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
    // A frame decodes from its staged copy, in one buffer the size of the
    // largest that every frame reuses. image-webp copies a lossy frame's
    // partitions while reading them, and decodes through planes under two
    // frames of RGBA: YUV, and an alpha plane decoded as lossless RGBA. A
    // lossless bitstream adds its prefix codes and transform images.
    let decoding = streams
        .iter()
        .zip(&frames)
        .map(|(stream, frame)| {
            let partitions = if &stream.kind == b"VP8 " {
                crate::Keyframe {
                    size: (frame.width, frame.height),
                    len: stream.len,
                    unbacked: stream.unbacked,
                }
                .partitions()
            } else {
                0
            };
            partitions + super::rgba_bytes(frame.width, frame.height) * 2 + stream.lossless
        })
        .max()
        .unwrap_or(0);
    let staging = staged_capacity(&streams) + decoding;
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

/// Finds the image chunks inside one `ANMF` payload of a `size` frame
/// that ends at `end`, and prices its lossless bitstream. `None` when the
/// stream breaks inside it.
fn frame_bitstream(
    walk: &mut Walk,
    end: u64,
    size: (u32, u32),
) -> Result<Option<Bitstream>, ProviderError> {
    let mut alpha = None;
    let mut alpha_peak = 0;
    while walk.position + 8 <= end {
        let Some(header) = walk.read::<8>() else {
            return Ok(None);
        };
        let len = u32le(&header[4..]);
        let offset = walk.position;
        let next = offset + u64::from(len) + u64::from(len & 1);
        if next > end {
            return Err(ProviderError::Corrupt(
                "WebP frame chunk overruns its frame".into(),
            ));
        }
        match &header[..4] {
            b"ALPH" => {
                alpha = Some((offset, len));
                alpha_peak = walk.price(*b"ALPH", len, size);
            }
            kind @ (b"VP8 " | b"VP8L") => {
                if alpha.is_some() && kind == b"VP8L" {
                    return Err(ProviderError::Corrupt(
                        "WebP alpha before a lossless frame".into(),
                    ));
                }
                let kind: [u8; 4] = kind.try_into().expect("four bytes");
                let (lossless, unbacked) = if &kind == b"VP8L" {
                    (walk.price(kind, len, size), 0)
                } else {
                    (alpha_peak, walk.unbacked(len))
                };
                return Ok(Some(Bitstream {
                    kind,
                    offset,
                    len,
                    alpha,
                    lossless,
                    unbacked,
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

/// The bytes of the largest standalone image a frame becomes.
fn staged_capacity(streams: &[Bitstream]) -> u64 {
    streams
        .iter()
        .map(Bitstream::staged_bytes)
        .max()
        .unwrap_or(0)
}

/// Decodes the frames in order, each from its own bitstream.
pub(super) fn frames(source: &Shared, streams: Arc<[Bitstream]>) -> Box<dyn Frames> {
    // Staging fills this exactly once at most, so it never grows: a buffer
    // that doubled, or kept a larger frame's growth, would pass its price.
    let capacity = usize::try_from(staged_capacity(&streams))
        .expect("the scan priced the staged frames within the working set");
    Box::new(WebpFrames {
        source: source.clone(),
        streams,
        next: 0,
        staged: Vec::with_capacity(capacity),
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
    fn stage(&mut self, stream: &Bitstream, frame: &FrameInfo) -> Result<Payloads, ProviderError> {
        let staged = &mut self.staged;
        let mut payloads = Payloads::default();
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
            if kind == *b"VP8 " {
                payloads.lossy = Some(start..staged.len());
            } else {
                payloads.lossless = Some(start..staged.len());
            }
            if len % 2 == 1 {
                staged.push(0);
            }
        }
        let riff = u32::try_from(staged.len() - 8).map_err(|_| super::memory())?;
        staged[4..8].copy_from_slice(&riff.to_le_bytes());
        Ok(payloads)
    }
}

/// Where a staged frame's payloads lie: its `VP8L` or `ALPH` payload, and
/// its `VP8 ` one.
#[derive(Default)]
struct Payloads {
    lossless: Option<Range<usize>>,
    lossy: Option<Range<usize>>,
}

impl Frames for WebpFrames {
    fn next(&mut self, frame: &FrameInfo, out: &mut Vec<u8>) -> Result<usize, ProviderError> {
        let stream = *self
            .streams
            .get(self.next)
            .ok_or(ProviderError::Truncated)?;
        self.next += 1;
        // Priced again, a bitstream image-webp would refuse fails here
        // before reaching it, and one that changed since the scan stays
        // within what the session declared.
        let kind = if stream.alpha.is_some() {
            *b"ALPH"
        } else {
            stream.kind
        };
        let Payloads { lossless, lossy } = self.stage(&stream, frame)?;
        if let Some(payload) = lossless
            && lossless_peak(kind, &self.staged[payload], (frame.width, frame.height))?
                > stream.lossless
        {
            return Err(super::memory());
        }
        if let Some(payload) = lossy
            && vp8::unbacked(&self.staged[payload]) > stream.unbacked
        {
            return Err(super::memory());
        }
        let mut decoder = WebPDecoder::new(Cursor::new(self.staged.as_slice()))
            .map_err(super::super::webp_error)?;
        decoder.set_memory_limit(usize::try_from(super::codec_limit()).expect("fits usize"));
        let size = decoder.output_buffer_size().ok_or_else(super::memory)?;
        let rgba = frame.width as usize * frame.height as usize * 4;
        out.clear();
        if out.capacity() < rgba {
            // Room for the RGBA an opaque frame becomes, so the buffer never
            // grows by doubling; the old block goes first.
            drop(std::mem::take(out));
            out.reserve_exact(rgba);
        }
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
