//! APNG frames: a chunk walk for the frame controls, the `png` crate for
//! pixels.
//!
//! `num_plays` is already the total play count, 0 for forever. A frame
//! delay of `delay_num / delay_den` seconds reads a zero denominator as 100,
//! and a first frame that disposes to previous disposes to background, as
//! the specification says. When the first `fcTL` follows the `IDAT`, the
//! default image is not part of the animation and is skipped.
//!
//! The png crate buffers every `eXIf` chunk whole, keeps one in its `Info`
//! for the session, and never shrinks the buffer it read it through, so
//! the scan prices them from the chunk headers ([`Exif`]), up to the last
//! image data, as the decoder reads a chunk only on its way to some. Every
//! decode reads through [`Chunks`], which refuses an `eXIf` past that
//! price before the decoder reads it. It is told to skip text and `iCCP`
//! chunks, and it skips every other chunk it does not know; the bounded
//! chunks it keeps, at most 1.1 KiB together, fall within the session's
//! margin.

use std::io::{self, BufReader, Read, Seek, SeekFrom};

use lt_format_api::{Blend, Disposal, FrameTiming, MAX_FRAMES, PlayCount, ProviderError};
use png::{ColorType, DecodingError, Limits, Reader, Transformations};

use super::{Animation, FrameInfo, Frames, Layout, Shared, SharedReader, check_inside};

const SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];

/// The bytes the png crate's chunk buffer starts with
/// (`CHUNK_BUFFER_SIZE`).
const CHUNK_BUFFER: u64 = 128;

/// What the png crate holds for the `eXIf` chunks of a stream. It reads a
/// chunk into one buffer that doubles from [`CHUNK_BUFFER`] until the
/// chunk fits, keeps the largest size it reached for the whole session,
/// and copies the first chunk it accepts into `Info` at its exact length.
/// It skips a chunk whose CRC fails after buffering it, so the copy may be
/// of any chunk, and refuses a later one as a duplicate, but only once it
/// has been buffered. Growing the buffer holds the old one and the new one
/// together.
#[derive(Clone, Copy, Debug)]
pub(super) struct Exif {
    buffer: u64,
    /// The largest chunk so far, which the copy may be of.
    copy: u64,
    peak: u64,
}

impl Exif {
    pub(super) const fn new() -> Self {
        Self {
            buffer: CHUNK_BUFFER,
            copy: 0,
            peak: 0,
        }
    }

    /// Adds the next `eXIf` chunk of `length` bytes.
    pub(super) fn chunk(&mut self, length: u32) {
        let length = u64::from(length);
        let buffer = length.max(CHUNK_BUFFER).next_power_of_two();
        if buffer > self.buffer {
            // The last doubling copies half the new size into it.
            let held = self.copy + buffer / 2 + buffer;
            self.peak = self.peak.max(held);
            self.buffer = buffer;
        }
        self.copy = self.copy.max(length);
        self.peak = self.peak.max(self.buffer + self.copy);
    }

    /// The most the decoder holds for them at once, which its session
    /// also holds when the last frame has decoded.
    pub(super) const fn peak(&self) -> u64 {
        self.peak
    }
}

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

/// A frame control as the scan lists it, and whether it precedes the
/// image data. The largest entry of any container's scan list.
pub(super) type ScanEntry = (FrameInfo, bool);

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
    let mut frames: Vec<ScanEntry> = Vec::new();
    // Frame controls read, kept or not.
    let mut seen = 0;
    let mut image_data = false;
    let mut complete = false;
    // The decoder reads an `eXIf` chunk only on its way to image data, so
    // those it passes count once data follows them.
    let (mut exif, mut passed) = (Exif::new(), Exif::new());
    // Whether a frame control waits for its data: the decoder keeps only
    // the last of two in a row. And whether the last one was kept.
    let (mut awaiting, mut kept) = (false, false);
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
        let (kind, fixed): (Control, u8) = match &header[4..] {
            b"IHDR" => (Control::Ihdr, 13),
            b"acTL" if !image_data && length == 8 => (Control::Actl, 8),
            b"fcTL" => (Control::Fctl, 26),
            b"IEND" => {
                complete = true;
                break;
            }
            kind => {
                if kind == b"eXIf" {
                    passed.chunk(length);
                } else {
                    image_data |= kind == b"IDAT";
                    if kind == b"IDAT" || kind == b"fdAT" {
                        exif = passed;
                        awaiting = false;
                    }
                }
                if reader.seek_relative(i64::from(length) + 4).is_err() {
                    break;
                }
                continue;
            }
        };
        if length != u32::from(fixed) {
            return Err(ProviderError::Corrupt(
                "PNG control chunk of the wrong length".into(),
            ));
        }
        let mut payload = [0; 26];
        let mut crc = [0; 4];
        if reader
            .read_exact(&mut payload[..usize::from(fixed)])
            .is_err()
        {
            break;
        }
        if reader.read_exact(&mut crc).is_err() {
            // The fcTL header already ended the preceding frame's data.
            complete = matches!(kind, Control::Fctl);
            break;
        }
        let field =
            |at: usize| u32::from_be_bytes(payload[at..at + 4].try_into().expect("four bytes"));
        match kind {
            // The decoder sizes its rows from the first; pricing a later one
            // would undercount them.
            Control::Ihdr if canvas.is_some() => {
                return Err(ProviderError::Corrupt("a second PNG IHDR".into()));
            }
            Control::Ihdr => canvas = Some((field(0), field(4))),
            // The decoder skips an ancillary chunk whose CRC fails, so a
            // bad `acTL` counts as absent and a later valid one may still
            // animate the file.
            Control::Actl if !crc_ok(&header[4..], &payload[..8], crc) => {}
            // A second one could lower the frame count after the controls
            // it allowed were kept; the stream is not a valid APNG.
            Control::Actl if control.is_some() => return Ok(None),
            // The decoder ignores a chunk the specification forbids — no
            // frames, a count past 2^31 - 1, or a length other than 8 — and
            // reads the file as a still; a later one may then animate it.
            Control::Actl => {
                let (declared, plays) = (field(0), field(4));
                if (1..=0x7fff_ffff).contains(&declared) && plays <= 0x7fff_ffff {
                    control = Some((declared, plays));
                }
            }
            // The decoder skips a bad-CRC `fcTL`, then fails on the `fdAT`
            // after it (or on a later `fcTL`'s sequence number). Earlier
            // frames already ended at this chunk's header, so stop here
            // and keep them whole.
            Control::Fctl if !crc_ok(&header[4..], &payload[..26], crc) => {
                complete = true;
                break;
            }
            // The decoder replaces the first, so the frames would no longer
            // match its own; the stream is not a valid APNG.
            Control::Fctl if awaiting => return Ok(None),
            Control::Fctl => {
                awaiting = true;
                let frame = frame_control(&payload)?;
                seen += 1;
                // Only the declared frames are kept, so a table the
                // description does not price never builds up. Before
                // `acTL`, only the default image's control may come.
                let wanted = control.map_or(frames.is_empty(), |(declared, _)| {
                    frames.len() < declared as usize
                });
                if wanted {
                    frames.push((frame, !image_data));
                }
                kept = wanted;
            }
        }
    }
    let (Some((width, height)), Some((declared, plays))) = (canvas, control) else {
        return Ok(None);
    };
    // The walk stops at the frame past the cap, so what follows would read
    // that stop as a cut stream and drop the evidence.
    if frames.len() > MAX_FRAMES && declared as usize > MAX_FRAMES {
        return Err(ProviderError::Unsupported);
    }
    if awaiting {
        // A frame without data: decoding it would read on to `IEND`,
        // through every chunk on the way.
        if kept {
            frames.pop();
        }
    } else if !complete && seen == frames.len() {
        // The frame whose data the stream cut is incomplete, unless another
        // control followed it.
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
        // whole image, and buffers the `eXIf` chunks.
        staging: super::rgba_bytes(width, height).saturating_add(exif.peak()),
        layout: Layout::Png(exif.peak()),
    }))
}

/// Fixed-length control chunks whose payload [`scan`] reads.
#[derive(Clone, Copy)]
enum Control {
    Ihdr,
    Actl,
    Fctl,
}

/// Whether `crc` matches the PNG CRC-32 of `kind` followed by `payload`.
fn crc_ok(kind: &[u8], payload: &[u8], crc: [u8; 4]) -> bool {
    let mut hasher = crc32fast::Hasher::new();
    hasher.update(kind);
    hasher.update(payload);
    hasher.finalize() == u32::from_be_bytes(crc)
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

/// Decodes frames in stream order on the `canvas` the scan priced, and
/// within the `eXIf` buffers it priced at `exif`.
pub(super) fn frames(
    source: &Shared,
    canvas: (u32, u32),
    exif: u64,
) -> Result<Box<dyn Frames>, ProviderError> {
    // The png crate takes each frame's output line from its byte limit and
    // never gives it back, so a long animation would exhaust any limit. The
    // scan has priced the one buffer it leaves unbounded, and the reader
    // holds it to that price.
    let limits = Limits { bytes: usize::MAX };
    let reader = BufReader::with_capacity(super::CHUNK, Chunks::new(source, exif));
    let mut decoder = png::Decoder::new_with_limits(reader, limits);
    decoder.set_transformations(
        Transformations::EXPAND | Transformations::STRIP_16 | Transformations::ALPHA,
    );
    decoder.set_ignore_text_chunk(true);
    decoder.set_ignore_iccp_chunk(true);
    // Every frame's rows take the size of this canvas, so it must be the one
    // the scan priced, before `read_info` allocates the unfiltering rows.
    if decoder.read_header_info().map_err(png_error)?.size() != canvas {
        return Err(ProviderError::Corrupt(
            "APNG canvas changed after open".into(),
        ));
    }
    let reader = decoder.read_info().map_err(png_error)?;
    Ok(Box::new(PngFrames {
        skip_default: reader.info().frame_control().is_none(),
        reader,
        rows: Vec::new(),
    }))
}

/// The stream as the png crate reads it, a chunk at a time: an `eXIf`
/// chunk that would take its buffers past the price is refused before the
/// decoder reads a byte of it. Its header alone passes, as the decoder
/// reads the header after the last frame's data without the chunk.
pub(super) struct Chunks {
    inner: SharedReader,
    exif: Exif,
    priced: u64,
    /// A chunk header read ahead, and how much of it has been served.
    header: [u8; 8],
    held: usize,
    served: usize,
    /// Bytes left of the signature or of the chunk being read, its CRC
    /// included.
    body: u64,
    /// Whether the chunk being read is an `eXIf` past the price.
    refused: bool,
    /// Whether the stream has ended, after which nothing more is read, so
    /// that a source that grows again is never read unchecked.
    ended: bool,
}

impl Chunks {
    /// The stream of `source`, holding its `eXIf` buffers to `priced`.
    pub(super) fn new(source: &Shared, priced: u64) -> Self {
        Self {
            inner: source.reader().into_inner(),
            exif: Exif::new(),
            priced,
            header: [0; 8],
            held: 0,
            served: 0,
            body: SIGNATURE.len() as u64,
            refused: false,
            ended: false,
        }
    }

    /// Reads the next chunk header and checks it.
    fn next_header(&mut self) -> io::Result<()> {
        let mut held = 0;
        while held < self.header.len() {
            match self.inner.read(&mut self.header[held..])? {
                0 => break,
                read => held += read,
            }
        }
        (self.held, self.served) = (held, 0);
        if held < self.header.len() {
            // The stream ends here, which the decoder reports.
            self.ended = true;
            return Ok(());
        }
        let length = u32::from_be_bytes(self.header[..4].try_into().expect("four bytes"));
        if &self.header[4..] == b"eXIf" {
            let mut exif = self.exif;
            exif.chunk(length);
            self.refused = exif.peak() > self.priced;
            self.exif = exif;
        } else {
            self.refused = false;
        }
        self.body = u64::from(length) + 4;
        Ok(())
    }
}

impl Read for Chunks {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.served == self.held && self.body == 0 && !self.ended {
            self.next_header()?;
        }
        if self.served < self.held {
            let take = buf.len().min(self.held - self.served);
            buf[..take].copy_from_slice(&self.header[self.served..self.served + take]);
            self.served += take;
            return Ok(take);
        }
        if self.ended || buf.is_empty() {
            return Ok(0);
        }
        if self.refused {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "APNG metadata changed after open",
            ));
        }
        let take = usize::try_from(self.body).map_or(buf.len(), |body| buf.len().min(body));
        let read = self.inner.read(&mut buf[..take])?;
        self.ended = read == 0;
        self.body -= read as u64;
        Ok(read)
    }
}

/// The png crate asks for `Seek` but reads in order; only the position
/// is answered.
impl Seek for Chunks {
    fn seek(&mut self, target: SeekFrom) -> io::Result<u64> {
        match target {
            SeekFrom::Current(0) => Ok(self.inner.position - (self.held - self.served) as u64),
            _ => Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "an APNG decode reads in order",
            )),
        }
    }
}

struct PngFrames {
    reader: Reader<BufReader<Chunks>>,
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
        super::reserve_frame(out, width * frame.height as usize * 4);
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
