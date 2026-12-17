//! GIF frames through the `gif` crate.
//!
//! The scan reads every frame's metadata without running LZW. A NETSCAPE2.0
//! loop count of 0 repeats forever and n repeats n times after the first
//! play, so the animation plays n + 1 times, as Chromium and Firefox do; a
//! GIF without one plays once. Delays are declared in centiseconds.
//! Disposal "unspecified" and "keep" both leave the frame in place, and a
//! transparent index is the only alpha, so frames always blend over.
//!
//! The gif crate gathers the XMP and ICC application extensions that
//! precede the first image into buffers it keeps for the session, a
//! sub-block at a time, so the scan prices them ([`Extensions`]), and
//! every decoder reads them through a [`Pin`] of the bytes priced.

use std::io::{self, BufReader, Read, Seek};
use std::sync::Arc;

use gif::{
    ColorOutput, DecodeOptions, Decoder, DecodingError, DisposalMethod, MemoryLimit, Repeat,
};
use lt_format_api::{Blend, Disposal, FrameTiming, MAX_FRAMES, PlayCount, ProviderError};

use super::pin::{Pin, Pinned};
use super::{Animation, FrameInfo, Frames, Layout, Shared};

/// The application extension that carries XMP, as the gif crate names it.
const XMP: &[u8; 11] = b"XMP DataXMP";

/// The application extension that carries an ICC profile.
const ICC: &[u8; 11] = b"ICCRGBG1012";

/// The buffer an application extension's sub-blocks go to.
#[derive(Clone, Copy)]
enum Kind {
    Xmp,
    Icc,
}

/// A buffer the gif crate extends with each sub-block of an extension. It
/// grows as `Vec::try_reserve` does, to at least twice its capacity.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Gathered {
    len: u64,
    capacity: u64,
}

impl Gathered {
    /// Appends `additional` bytes. The old and new capacity, which a
    /// growth holds together, when it grew.
    pub(super) fn extend(&mut self, additional: u64) -> Option<(u64, u64)> {
        self.len += additional;
        if self.len <= self.capacity {
            return None;
        }
        let old = self.capacity;
        self.capacity = (old * 2).max(self.len).max(8);
        Some((old, self.capacity))
    }
}

/// What the gif crate holds for the application extensions ahead of the
/// first image, where it reads them. A later one is skipped, and a second
/// of a kind replaces the first, so the walk follows the same order.
#[derive(Debug, Default)]
pub(super) struct Extensions {
    xmp: Gathered,
    icc: Gathered,
    peak: u64,
    /// Where the walk stopped: past the byte that ends the extensions.
    end: u64,
    /// What stopped it: that byte, or the stream's failure or end.
    ended: Option<io::Error>,
}

impl Extensions {
    /// Walks the header and the extensions after it, as far as the stream
    /// goes.
    pub(super) fn walk(reader: &mut BufReader<impl Read + Seek>) -> Self {
        let mut extensions = Self::default();
        extensions.ended = extensions.header(reader).err();
        extensions.end = reader.stream_position().unwrap_or(u64::MAX);
        extensions
    }

    /// The most the decoder holds for them at once.
    pub(super) const fn peak(&self) -> u64 {
        self.peak
    }

    fn header(&mut self, reader: &mut BufReader<impl Read + Seek>) -> io::Result<()> {
        let mut screen = [0; 13];
        reader.read_exact(&mut screen)?;
        skip_palette(reader, screen[10])?;
        while byte(reader)? == 0x21 {
            let label = byte(reader)?;
            self.extension(reader, label == 0xff)?;
        }
        Ok(())
    }

    /// One extension: its sub-blocks, up to the terminator. The first of
    /// an application extension names it.
    fn extension(
        &mut self,
        reader: &mut BufReader<impl Read + Seek>,
        application: bool,
    ) -> io::Result<()> {
        let mut kind = None;
        let mut named = !application;
        loop {
            let len = byte(reader)?;
            if len == 0 {
                return Ok(());
            }
            if named {
                if let Some(kind) = kind {
                    self.gather(kind, u64::from(len));
                }
                reader.seek_relative(i64::from(len))?;
                continue;
            }
            named = true;
            let mut name = [0; 11];
            if len == 11 {
                reader.read_exact(&mut name)?;
            } else {
                reader.seek_relative(i64::from(len))?;
            }
            kind = match &name {
                XMP => {
                    self.xmp = Gathered::default();
                    Some(Kind::Xmp)
                }
                ICC => {
                    self.icc = Gathered::default();
                    Some(Kind::Icc)
                }
                _ => None,
            };
        }
    }

    /// Appends a sub-block of `len` bytes to the `kind` buffer. XMP keeps
    /// each sub-block's length byte.
    fn gather(&mut self, kind: Kind, len: u64) {
        let (buffer, other, additional) = match kind {
            Kind::Xmp => (&mut self.xmp, self.icc.capacity, len + 1),
            Kind::Icc => (&mut self.icc, self.xmp.capacity, len),
        };
        if let Some((old, new)) = buffer.extend(additional) {
            self.peak = self.peak.max(other + old + new);
        }
    }
}

/// The plane of palette indices RGBA output decodes through. The gif crate
/// keeps it for the decoder's life and grows it with `Vec::resize`, never
/// shrinking it: a byte a pixel for a frame, a row's for an interlaced one,
/// which it decodes a row at a time. Growing past its capacity holds the
/// old block beside one at least twice as large.
#[derive(Debug, Default)]
pub(super) struct Plane {
    len: u64,
    capacity: u64,
    peak: u64,
}

impl Plane {
    /// Grows the plane as decoding the next frame does.
    pub(super) fn frame(&mut self, width: u16, height: u16, interlaced: bool) {
        let need = if interlaced {
            u64::from(width)
        } else {
            u64::from(width) * u64::from(height)
        };
        if need <= self.len {
            return;
        }
        self.len = need;
        if need > self.capacity {
            let grown = (self.capacity * 2).max(need).max(8);
            self.peak = self.peak.max(self.capacity + grown);
            self.capacity = grown;
        }
    }

    /// The most the plane holds at once.
    pub(super) const fn peak(&self) -> u64 {
        self.peak
    }
}

/// How many images, in stream order, reach the terminator of their data:
/// the frames a stream that broke still holds whole. A block that is neither
/// an extension nor an image, such as the trailer, ends the count.
fn whole_images(reader: &mut BufReader<impl Read + Seek>) -> Result<usize, ProviderError> {
    let mut whole = 0;
    let mut walk = || -> io::Result<()> {
        let mut screen = [0; 13];
        reader.read_exact(&mut screen)?;
        skip_palette(reader, screen[10])?;
        loop {
            match byte(reader)? {
                0x21 => {
                    byte(reader)?;
                    skip_sub_blocks(reader)?;
                }
                0x2C => {
                    let mut descriptor = [0; 9];
                    reader.read_exact(&mut descriptor)?;
                    skip_palette(reader, descriptor[8])?;
                    // The LZW minimum code size, then at least one sub-block.
                    // The gif crate reads the byte after the code size as a
                    // sub-block length even when it is zero, so an image
                    // without data does not decode.
                    byte(reader)?;
                    let first = byte(reader)?;
                    if first == 0 {
                        return Ok(());
                    }
                    reader.seek_relative(i64::from(first))?;
                    skip_sub_blocks(reader)?;
                    whole += 1;
                }
                _ => return Ok(()),
            }
        }
    };
    match walk() {
        Ok(()) => Ok(whole),
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => Ok(whole),
        Err(error) if error.kind() == io::ErrorKind::InvalidData => Err(changed()),
        Err(error) => Err(super::super::io_error(error)),
    }
}

/// Skips the colour table a screen or image descriptor's `packed` field
/// declares.
fn skip_palette(reader: &mut BufReader<impl Read + Seek>, packed: u8) -> io::Result<()> {
    if packed & 0x80 != 0 {
        let colors = 2i64 << (packed & 7);
        reader.seek_relative(3 * colors)?;
    }
    Ok(())
}

/// Skips sub-blocks up to and including their terminator.
fn skip_sub_blocks(reader: &mut BufReader<impl Read + Seek>) -> io::Result<()> {
    loop {
        match byte(reader)? {
            0 => return Ok(()),
            len => reader.seek_relative(i64::from(len))?,
        }
    }
}

fn byte(reader: &mut impl Read) -> io::Result<u8> {
    let mut byte = [0];
    reader.read_exact(&mut byte)?;
    Ok(byte[0])
}

fn changed() -> ProviderError {
    ProviderError::Corrupt("the GIF changed as it opened".into())
}

/// Reads the logical screen, frame metadata and loop count. `None` when a
/// truncated or damaged stream leaves fewer than two whole frames: the
/// still provider then decides what to show.
pub(super) fn scan(
    source: &Shared,
    workspace_limit: Option<u64>,
) -> Result<Option<Animation>, ProviderError> {
    // The decoder gathers these as it opens, so a GIF whose buffers alone
    // pass the budget opens as a still before they are allocated.
    let walked = Extensions::walk(&mut source.reader());
    match walked.ended {
        None => {}
        // A GIF cut short before its first image holds no frame.
        Some(error) if error.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Some(error) => return Err(super::super::io_error(error)),
    }
    let extensions = walked.peak().saturating_add(super::MARGIN);
    if let Some(limit) = workspace_limit {
        let tables = super::scan_table_bytes::<FrameInfo>() + super::scan_table_bytes::<u64>();
        if extensions
            .saturating_add(tables)
            .saturating_add(Pin::peak_bytes(walked.end))
            > limit
        {
            return Err(ProviderError::LimitExceeded(lt_format_api::Limit::Memory));
        }
    } else if extensions > super::MAX_WORKING_SET {
        return Ok(None);
    }
    // Every decoder reads the bytes walked as they were, here too: the
    // bytes the walk read, whether or not the source knows its length, up
    // to the byte that ended the extensions, which the second walk must
    // meet where the first did.
    let pin = Pin::of(source, walked.end)?;
    if pin.len() < walked.end {
        return Err(changed());
    }
    let extensions = Extensions::walk(&mut pin.reader(source));
    match extensions.ended {
        None => {}
        // A block that hashes otherwise, or a source now shorter.
        Some(error)
            if matches!(
                error.kind(),
                io::ErrorKind::InvalidData | io::ErrorKind::UnexpectedEof
            ) =>
        {
            return Err(changed());
        }
        Some(error) => return Err(super::super::io_error(error)),
    }
    if (extensions.peak(), extensions.end) != (walked.peak(), walked.end) {
        return Err(changed());
    }
    let extensions = extensions.peak();
    let mut options = options();
    options.skip_frame_decoding(true);
    let mut decoder = match options.read_info(pin.reader(source)) {
        Ok(decoder) => decoder,
        Err(DecodingError::Io(error)) if error.kind() == io::ErrorKind::InvalidData => {
            return Err(changed());
        }
        Err(DecodingError::Io(error)) if error.kind() != io::ErrorKind::UnexpectedEof => {
            return Err(super::super::io_error(error));
        }
        Err(_) => return Ok(None),
    };
    let (width, height) = (u32::from(decoder.width()), u32::from(decoder.height()));
    if width == 0 || height == 0 {
        return Ok(None);
    }
    let mut frames = Vec::new();
    let mut peaks = Vec::new();
    let mut plane = Plane::default();
    loop {
        match decoder.next_frame_info() {
            Ok(Some(frame)) => {
                plane.frame(frame.width, frame.height, frame.interlaced);
                peaks.push(plane.peak());
                frames.push(FrameInfo {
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
                });
            }
            Ok(None) => break,
            Err(DecodingError::Io(error)) if error.kind() == io::ErrorKind::InvalidData => {
                return Err(changed());
            }
            Err(DecodingError::Io(error)) if error.kind() != io::ErrorKind::UnexpectedEof => {
                return Err(super::super::io_error(error));
            }
            // The stream broke while the decoder skipped the last frame's
            // data or read the blocks after it, which its error does not
            // tell apart: keep the frames whose data ended.
            Err(_) => {
                let whole = whole_images(&mut pin.reader(source))?;
                frames.truncate(whole);
                peaks.truncate(whole);
                break;
            }
        }
        if frames.len() > MAX_FRAMES {
            break;
        }
    }
    let plane = peaks.last().copied().unwrap_or(0);
    let staging = plane.saturating_add(extensions);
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
        layout: Layout::Gif(plane, pin),
    }))
}

/// Decodes frames in stream order from the bytes `pin` holds, while the
/// plane of palette indices stays within the `plane` the scan priced.
pub(super) fn frames(
    source: &Shared,
    plane: u64,
    pin: &Arc<Pin>,
) -> Result<Box<dyn Frames>, ProviderError> {
    let decoder = options().read_info(pin.reader(source)).map_err(gif_error)?;
    Ok(Box::new(GifFrames {
        decoder,
        plane: Plane::default(),
        priced: plane,
    }))
}

fn options() -> DecodeOptions {
    let mut options = DecodeOptions::new();
    options.set_color_output(ColorOutput::RGBA);
    options.set_memory_limit(MemoryLimit::Bytes(
        super::codec_limit().try_into().expect("a non-zero limit"),
    ));
    options
}

struct GifFrames {
    decoder: Decoder<BufReader<Pinned>>,
    /// The decoder's plane as it grows here, and the most the scan priced.
    plane: Plane,
    priced: u64,
}

impl Frames for GifFrames {
    /// Decodes straight into `out`, which holds the only copy of the frame:
    /// its size was budgeted at open, and the scan checked it then.
    fn next(&mut self, frame: &FrameInfo, out: &mut Vec<u8>) -> Result<usize, ProviderError> {
        let decoded = self
            .decoder
            .next_frame_info()
            .map_err(gif_error)?
            .ok_or(ProviderError::Truncated)?;
        // A frame no longer interlaced needs a whole plane, not a row.
        self.plane
            .frame(decoded.width, decoded.height, decoded.interlaced);
        if (u32::from(decoded.width), u32::from(decoded.height)) != (frame.width, frame.height)
            || self.plane.peak() > self.priced
        {
            return Err(ProviderError::Corrupt(
                "GIF frame changed after open".into(),
            ));
        }
        super::reserve_frame(out, self.decoder.buffer_size());
        out.resize(self.decoder.buffer_size(), 0);
        self.decoder.read_into_buffer(out).map_err(gif_error)?;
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
