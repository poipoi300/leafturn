//! Animated GIF, APNG and animated WebP over the format provider contract
//! (PLAN §§5.4, 6.5; RFC 163).
//!
//! `describe` reports every frame's declared delay, disposal and blend and
//! the play count. `decode(index)` returns the whole canvas after frame
//! `index` drew: one compositor applies the three containers' disposal and
//! blend rules, so the host never composites. A session keeps the canvas
//! and its decoder between calls, so playing forward costs one frame per
//! call; an earlier index starts again from the first frame.
//!
//! A source with fewer than two frames, more than [`MAX_FRAMES`] frames, or
//! a canvas above the animation budget answers `unsupported`, and the still
//! providers show its first frame as Phase 1 did.

mod apng;
mod canvas;
#[cfg(any(test, feature = "fixtures"))]
pub mod fixtures;
mod gif;
mod pin;
#[cfg(test)]
mod tests;
mod webp;

use std::io::{self, Read, Seek, SeekFrom};
use std::sync::{Arc, Mutex, PoisonError};

use lt_format_api::{
    AccessClass, AlphaMode, ByteSource, ColorInfo, DecodeModes, DecodeRequest, DecodeTarget,
    Description, FormatProvider, FrameShape, FrameSink, FrameTiming, Limit, MAX_FRAMES,
    MAX_READ_BYTES, MediaClass, PixelFormat, PlayCount, ProbeResult, ProviderError, ProviderInfo,
    Session,
};

use canvas::{Canvas, Rect};

/// Canvas bytes above which an animation opens as a still instead.
const MAX_CANVAS_BYTES: u64 = 24 << 20;

/// The most a decode may hold, the host's working-set limit
/// (`WORKING_BYTES` in lt-format-host). An animation whose session would
/// need more opens as a still instead.
pub(crate) const MAX_WORKING_SET: u64 = 128 << 20;

/// What a session holds beyond what it prices: its source reader, the
/// codecs' fixed state and the bounded chunks the png crate keeps.
const MARGIN: u64 = 1 << 20;

/// The longest canvas edge an animation may have.
const MAX_EDGE: u32 = 16_384;

/// The probe score: above the still providers, which also claim these
/// signatures, so an animated source plays.
const SCORE: u8 = 110;

/// Buffered reads per decoder.
const CHUNK: usize = 64 << 10;

/// The animated-raster decoder for GIF, APNG and animated WebP.
pub struct AnimatedProvider {
    info: ProviderInfo,
    workspace_limit: Option<u64>,
    describe_only: bool,
}

impl Default for AnimatedProvider {
    fn default() -> Self {
        Self {
            info: ProviderInfo {
                id: Self::ID.into(),
                version: env!("CARGO_PKG_VERSION").into(),
                media: vec![MediaClass::AnimatedRaster],
                extensions: ["gif", "png", "apng", "webp"].map(String::from).into(),
            },
            workspace_limit: None,
            describe_only: false,
        }
    }
}

impl AnimatedProvider {
    /// Stable registry identifier.
    pub const ID: &'static str = "org.leafturn.image.animated";

    /// Constructs a reader decoder for an admitted provider workspace.
    #[must_use]
    pub fn with_workspace_limit(bytes: u64) -> Self {
        Self {
            workspace_limit: Some(bytes.min(MAX_WORKING_SET)),
            ..Self::default()
        }
    }

    /// Scans the source under the same workspace limit and exposes its
    /// description without allocating the canvas or opening a frame decoder.
    #[must_use]
    pub fn describe_only(mut self) -> Self {
        self.describe_only = true;
        self
    }
}

/// An animated container.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Container {
    Gif,
    Png,
    Webp,
}

impl Container {
    /// The container a head may hold an animation in. Any GIF may; a PNG
    /// only with `acTL` before the first `IDAT`, or with no `IDAT` in the
    /// head yet; a WebP only with the `VP8X` animation flag.
    fn sniff(head: &[u8]) -> Option<Self> {
        if head.starts_with(b"GIF87a") || head.starts_with(b"GIF89a") {
            return Some(Self::Gif);
        }
        if apng::may_animate(head) {
            return Some(Self::Png);
        }
        webp::is_animated(head).then_some(Self::Webp)
    }
}

impl FormatProvider for AnimatedProvider {
    fn info(&self) -> &ProviderInfo {
        &self.info
    }

    fn probe(&mut self, head: &[u8], _: Option<&str>) -> Result<ProbeResult, ProviderError> {
        Ok(
            Container::sniff(head).map_or(ProbeResult::NOT_MINE, |_| ProbeResult {
                score: SCORE,
                media: MediaClass::AnimatedRaster,
                access: AccessClass::Random,
            }),
        )
    }

    fn open(&mut self, source: Box<dyn ByteSource>) -> Result<Box<dyn Session>, ProviderError> {
        let mut head = [0; 64];
        let read = source.read_at(0, &mut head)?;
        let container = Container::sniff(&head[..read]).ok_or(ProviderError::Unsupported)?;
        self.check_scan_workspace(0)?;
        let source = Shared(Arc::new(Mutex::new(source)));
        let animation = match container {
            Container::Gif => gif::scan(&source, self.workspace_limit)?,
            Container::Png => {
                self.check_scan_workspace(
                    scan_table_bytes::<apng::ScanEntry>() + scan_table_bytes::<FrameInfo>(),
                )?;
                apng::scan(&source)?
            }
            Container::Webp => {
                // The lossless walk retains only prefix tables for one sub-image.
                // The EXIF copy and the two growing frame tables are the wider
                // allocations. MARGIN covers those parser and reader buffers.
                self.check_scan_workspace(
                    scan_table_bytes::<webp::Bitstream>()
                        + scan_table_bytes::<FrameInfo>()
                        + super::MAX_METADATA_BYTES as u64,
                )?;
                webp::scan(&source)?
            }
        };
        let Some(animation) = animation.filter(Animation::fits) else {
            return Err(ProviderError::Unsupported);
        };
        let mut description = animation.description();
        if let Some(limit) = self.workspace_limit {
            if let Layout::Gif(_, pin) = &animation.layout {
                description.peak_working_set += pin.bytes();
            }
            if description.peak_working_set > limit {
                return Err(ProviderError::LimitExceeded(Limit::Memory));
            }
        }
        if self.describe_only {
            return Ok(Box::new(AnimationDescription(description)));
        }
        let canvas = Canvas::new(animation.width, animation.height)?;
        Ok(Box::new(AnimatedSession {
            description,
            source,
            layout: animation.layout,
            frames: animation.frames,
            canvas,
            decoder: None,
            drawn: 0,
            scratch: Vec::new(),
        }))
    }
}

struct AnimationDescription(Description);

impl Session for AnimationDescription {
    fn describe(&mut self) -> Result<Description, ProviderError> {
        Ok(self.0.clone())
    }

    fn decode(&mut self, _: &DecodeRequest, _: &mut dyn FrameSink) -> Result<(), ProviderError> {
        Err(ProviderError::Unsupported)
    }
}

impl AnimatedProvider {
    fn check_scan_workspace(&self, heap: u64) -> Result<(), ProviderError> {
        if self
            .workspace_limit
            .is_some_and(|limit| heap + MARGIN > limit)
        {
            return Err(ProviderError::LimitExceeded(Limit::Memory));
        }
        Ok(())
    }
}

fn scan_table_bytes<T>() -> u64 {
    // The walk can append one entry beyond MAX_FRAMES before refusing it.
    // During that growth the MAX_FRAMES allocation and its double coexist.
    (3 * MAX_FRAMES * size_of::<T>()) as u64
}

/// What a container scan found.
struct Animation {
    width: u32,
    height: u32,
    frames: Vec<FrameInfo>,
    plays: PlayCount,
    orientation: u8,
    /// The codec's own memory beyond the decoded frame: GIF's plane of
    /// palette indices and its XMP and ICC buffers, APNG's whole-image
    /// buffer and its `eXIf` buffers, or a staged WebP frame and its
    /// decoding planes.
    staging: u64,
    layout: Layout,
}

/// Where a container's frames come from.
enum Layout {
    /// With the most the gif crate's plane of palette indices holds, and
    /// the head its extensions were priced from.
    Gif(u64, Arc<pin::Pin>),
    /// With the most the png crate's `eXIf` buffers hold.
    Png(u64),
    Webp(Arc<[webp::Bitstream]>),
}

impl Animation {
    /// Whether the animation plays here rather than opening as a still.
    fn fits(&self) -> bool {
        self.frames.len() > 1
            && self.frames.len() <= MAX_FRAMES
            && self.width.max(self.height) <= MAX_EDGE
            && rgba_bytes(self.width, self.height) <= MAX_CANVAS_BYTES
            && self.peak_working_set() <= MAX_WORKING_SET
    }

    /// The most a session holds at once: the canvas, the area saved for
    /// restore-to-previous, the largest decoded frame, which a GIF frame
    /// hanging off its screen can make larger than the canvas, the codec's
    /// own memory, the frame tables, and a margin for the rest.
    fn peak_working_set(&self) -> u64 {
        let frame = self
            .frames
            .iter()
            .map(|frame| rgba_bytes(frame.width, frame.height))
            .max()
            .unwrap_or(0);
        rgba_bytes(self.width, self.height)
            .saturating_mul(2)
            .saturating_add(frame)
            .saturating_add(self.staging)
            .saturating_add(self.tables())
            .saturating_add(MARGIN)
    }

    /// What the frame tables hold, as the scan builds them and the session
    /// keeps them. A scan's list of frames, and WebP's list of bitstreams,
    /// grows by doubling, so it holds up to three times its entries while
    /// it moves, and twice them after; WebP's then becomes a shared table
    /// beside it. APNG copies its list into a second one. The description
    /// keeps a timing a frame, and so does the copy `describe` returns.
    fn tables(&self) -> u64 {
        let streams = match self.layout {
            Layout::Webp(_) => size_of::<webp::Bitstream>(),
            Layout::Gif(..) | Layout::Png(_) => 0,
        };
        let entry = 3 * (size_of::<apng::ScanEntry>() + streams)
            + size_of::<FrameInfo>()
            + 2 * size_of::<FrameTiming>();
        (self.frames.len() as u64).saturating_mul(entry as u64)
    }

    fn description(&self) -> Description {
        Description {
            width: self.width,
            height: self.height,
            format: PixelFormat::Rgba8,
            alpha: AlphaMode::Straight,
            frames: self.frames.iter().map(|frame| frame.timing).collect(),
            plays: self.plays,
            page_count: 0,
            orientation: self.orientation,
            icc_profile: None,
            color: ColorInfo::default(),
            modes: DecodeModes {
                full: true,
                ..DecodeModes::default()
            },
            vector: false,
            peak_working_set: self.peak_working_set(),
        }
    }
}

/// One frame as its container declares it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FrameInfo {
    x: u32,
    y: u32,
    width: u32,
    height: u32,
    timing: FrameTiming,
}

/// Decodes one container's frames in order.
trait Frames: Send {
    /// Decodes the next frame into `out` as straight RGBA rows and returns
    /// the row stride in bytes.
    fn next(&mut self, frame: &FrameInfo, out: &mut Vec<u8>) -> Result<usize, ProviderError>;
}

struct AnimatedSession {
    source: Shared,
    layout: Layout,
    description: Description,
    frames: Vec<FrameInfo>,
    canvas: Canvas,
    /// Positioned before frame `drawn`.
    decoder: Option<Box<dyn Frames>>,
    /// Frames composited onto the canvas since the last restart.
    drawn: usize,
    scratch: Vec<u8>,
}

impl AnimatedSession {
    fn restart(&mut self) -> Result<(), ProviderError> {
        self.decoder = None;
        self.canvas.reset();
        self.drawn = 0;
        self.decoder = Some(match &self.layout {
            Layout::Gif(plane, pin) => gif::frames(&self.source, *plane, pin)?,
            &Layout::Png(exif) => apng::frames(&self.source, self.canvas.size(), exif)?,
            Layout::Webp(streams) => webp::frames(&self.source, Arc::clone(streams)),
        });
        Ok(())
    }

    /// Composites frames until the canvas shows `index`.
    fn advance(&mut self, index: usize) -> Result<(), ProviderError> {
        if self.drawn > index + 1 || self.decoder.is_none() {
            self.restart()?;
        }
        while self.drawn <= index {
            let frame = self.frames[self.drawn];
            let decoder = self.decoder.as_mut().expect("restart installed a decoder");
            let stride = decoder.next(&frame, &mut self.scratch)?;
            let clip = Rect::clipped(
                frame.x,
                frame.y,
                frame.width,
                frame.height,
                self.canvas.size(),
            );
            self.canvas.draw(
                &self.scratch,
                stride,
                clip,
                frame.timing.blend,
                frame.timing.disposal,
            );
            self.drawn += 1;
        }
        Ok(())
    }
}

impl Session for AnimatedSession {
    fn describe(&mut self) -> Result<Description, ProviderError> {
        Ok(self.description.clone())
    }

    fn decode(
        &mut self,
        request: &DecodeRequest,
        sink: &mut dyn FrameSink,
    ) -> Result<(), ProviderError> {
        if request.target != DecodeTarget::Full {
            return Err(ProviderError::Unsupported);
        }
        let index = usize::try_from(request.index).unwrap_or(usize::MAX);
        if index >= self.frames.len() {
            return Err(ProviderError::OutputRejected(format!(
                "frame {index} outside {} frames",
                self.frames.len()
            )));
        }
        if let Err(error) = self.advance(index) {
            // A failed frame leaves the decoder mid-stream; start over next time.
            self.decoder = None;
            return Err(error);
        }
        let (width, height) = self.canvas.size();
        sink.reserve(FrameShape {
            width,
            height,
            format: PixelFormat::Rgba8,
            alpha: AlphaMode::Straight,
        })?;
        sink.write_rows(0, self.canvas.pixels())?;
        sink.commit()
    }
}

/// The session's source, shared by its scan and its decoders.
#[derive(Clone)]
struct Shared(Arc<Mutex<Box<dyn ByteSource>>>);

impl Shared {
    fn len(&self) -> Option<u64> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).len()
    }

    /// Fills `buf` from `offset`, in reads no larger than the contract allows.
    fn read_exact_at(&self, mut offset: u64, mut buf: &mut [u8]) -> Result<(), ProviderError> {
        let source = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        while !buf.is_empty() {
            let take = buf.len().min(MAX_READ_BYTES as usize);
            let read = source.read_at(offset, &mut buf[..take])?;
            if read == 0 {
                return Err(ProviderError::Truncated);
            }
            offset += read as u64;
            buf = &mut buf[read..];
        }
        Ok(())
    }

    /// A buffered reader from the start of the source.
    fn reader(&self) -> io::BufReader<SharedReader> {
        io::BufReader::with_capacity(
            CHUNK,
            SharedReader {
                source: self.clone(),
                position: 0,
            },
        )
    }
}

/// A positioned `std::io` view of a shared source.
struct SharedReader {
    source: Shared,
    position: u64,
}

impl Read for SharedReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let take = buf.len().min(MAX_READ_BYTES as usize);
        let read = self
            .source
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .read_at(self.position, &mut buf[..take])
            .map_err(io::Error::other)?;
        self.position += read as u64;
        Ok(read)
    }
}

impl Seek for SharedReader {
    fn seek(&mut self, target: SeekFrom) -> io::Result<u64> {
        let position = match target {
            SeekFrom::Start(offset) => Some(offset),
            SeekFrom::Current(delta) => self.position.checked_add_signed(delta),
            SeekFrom::End(delta) => self
                .source
                .len()
                .and_then(|len| len.checked_add_signed(delta)),
        };
        self.position = position.ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "seek outside the source")
        })?;
        Ok(self.position)
    }
}

/// Milliseconds of a `numerator / denominator` seconds delay, rounded.
fn delay_ms(numerator: u32, denominator: u32) -> u32 {
    let denominator = u64::from(denominator.max(1));
    let ms = (u64::from(numerator) * 1000 + denominator / 2) / denominator;
    u32::try_from(ms).unwrap_or(u32::MAX)
}

/// A frame rectangle a container requires to lie on its canvas.
fn check_inside(frame: &FrameInfo, canvas: (u32, u32)) -> Result<(), ProviderError> {
    let inside = frame.width > 0
        && frame.height > 0
        && frame
            .x
            .checked_add(frame.width)
            .is_some_and(|right| right <= canvas.0)
        && frame
            .y
            .checked_add(frame.height)
            .is_some_and(|bottom| bottom <= canvas.1);
    if inside {
        Ok(())
    } else {
        Err(ProviderError::Corrupt(format!(
            "frame {}x{} at ({}, {}) outside the {}x{} canvas",
            frame.width, frame.height, frame.x, frame.y, canvas.0, canvas.1
        )))
    }
}

/// A canvas size, or an error when it is empty.
fn canvas_size(width: u32, height: u32) -> Result<(u32, u32), ProviderError> {
    if width == 0 || height == 0 {
        return Err(ProviderError::Corrupt("empty animation canvas".into()));
    }
    Ok((width, height))
}

/// Bytes of RGBA pixels at a size.
fn rgba_bytes(width: u32, height: u32) -> u64 {
    (u64::from(width) * u64::from(height)).saturating_mul(4)
}

/// Empties `out` and makes room for `bytes` without growing by doubling:
/// a smaller buffer goes before the exact one is allocated, so the frame
/// buffer never holds more than the largest frame it was asked for.
fn reserve_frame(out: &mut Vec<u8>, bytes: usize) {
    out.clear();
    if out.capacity() < bytes {
        drop(std::mem::take(out));
        out.reserve_exact(bytes);
    }
}

/// The memory limit for a codec's own allocations.
const fn codec_limit() -> u64 {
    MAX_CANVAS_BYTES * 2
}

/// The error for a codec allocation over its limit.
const fn memory() -> ProviderError {
    ProviderError::LimitExceeded(Limit::Memory)
}
