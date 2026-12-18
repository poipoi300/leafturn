//! Bundled SVG rendering through resvg (PLAN §7; RFC 163).
//!
//! The document is parsed once at open; every decode renders the vector
//! tree again at the requested size, so a larger target is a sharper
//! raster, never an upscaled one. The resource policy:
//!
//! - Nothing is fetched. An `image` or `feImage` reference that is not a
//!   `data:` URL is dropped, so neither a path, a `file:` URL nor a network
//!   URL is opened. A `data:` image must sniff as PNG, JPEG, GIF or WebP
//!   within the raster limits; a nested SVG image is dropped.
//! - Fonts come from [`SvgFonts`]: none by default, so text is not drawn
//!   and the output is the same on every machine, or the system's installed
//!   fonts without those that draw colour glyphs (`fonts`). Document fonts
//!   (`@font-face`, SVG fonts) are never loaded.
//! - Opening is priced before usvg converts the document (`survey`). A
//!   document whose XML tree, conversion copies, stroke outlines and text
//!   would hold more than [`SvgProvider::input_credit`] of its size, that
//!   nests deeper than 1,024 levels, whose arcs or strokes could not be
//!   bounded, or whose references form a cycle, is refused.
//! - Rendering is planned before resvg draws (`plan`). Bands are as tall as
//!   the band, the layers resvg allocates for it and the render's tiles,
//!   filter buffers and decoded rasters allow within 128 MiB, and at least
//!   as tall as resvg's layer windows need to cut no layer a filter reads
//!   or a deeper layer starts from. A render that cannot fit, or whose
//!   bands together would take longer than about 23.5 s, is refused.
//! - The intrinsic size is the document's width and height in CSS pixels,
//!   rounded up, then scaled down to fit 16,384 pixels per edge and 64 MiB.
//!   Every render obeys the same bounds.
//! - usvg and resvg recurse once per level of nesting, so they run on a
//!   thread whose stack holds the deepest nesting the survey admits.

mod css;
mod embedded;
mod fonts;
mod plan;
mod stroke;
mod survey;

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::thread::{Scope, ScopedJoinHandle};

use lt_format_api::{
    AccessClass, AlphaMode, ByteSource, ColorInfo, DecodeModes, DecodeRequest, DecodeTarget,
    Description, FormatProvider, FrameShape, FrameSink, Limit, MAX_PROBE_HEAD, MAX_READ_BYTES,
    MediaClass, PixelFormat, PlayCount, ProbeResult, ProviderError, ProviderInfo, Session,
    vector_size,
};
use resvg::tiny_skia::{Pixmap, PremultipliedColorU8, Transform};
use resvg::usvg::{self, ImageHrefResolver, ImageKind, Tree, fontdb, roxmltree};

/// The largest SVG document read into memory.
pub const MAX_SVG_BYTES: u64 = 32 << 20;
/// Largest decoded SVG frame in bytes.
pub const MAX_SVG_FRAME_BYTES: u64 = super::MAX_DECODE_BYTES;
/// Largest chunk of pixels the SVG worker publishes before the host takes it.
pub const MAX_SVG_TRANSFER_BYTES: u64 = 16 << 20;

/// The longest edge any render may have.
const MAX_EDGE: u32 = 16_384;

/// The most opening a document may hold.
const OPEN_BYTES: u64 = 128 << 20;
/// What opening any document may hold, however small. Of 1,797 documents
/// measured, the heaviest held 4.8 MB; the survey priced none of them
/// below what it held, and every one within 12 MiB besides its eight bytes
/// a byte.
const OPEN_FLOOR: u64 = 16 << 20;
/// What opening may hold per byte of document; those documents held 7 per
/// byte at the median.
const OPEN_PER_BYTE: u64 = 8;

/// The band being drawn, the one being written, and resvg's layers.
const BAND_BYTES: u64 = 32 << 20;
/// Tiles, filter buffers, decoded rasters and path scratch.
const FIXED_BYTES: u64 = 96 << 20;
/// What a whole render may take, over all its bands, in visits of the
/// cheapest node, 350 ns each: about 23.5 s.
const MAX_WORK: u64 = 1 << 26;
/// A stack for usvg's and resvg's recursion at the survey's nesting limit.
const STACK_BYTES: usize = 64 << 20;

/// Where SVG text finds its fonts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SvgFonts {
    /// No fonts: text is not drawn, and every machine renders the same.
    #[default]
    None,
    /// The fonts installed on the system, loaded once per process, without
    /// faces that draw colour glyphs. A family the system lacks falls back
    /// to its serif family, and text that still matches nothing is not
    /// drawn.
    System,
}

impl SvgFonts {
    fn database(self) -> Arc<fontdb::Database> {
        static EMPTY: OnceLock<Arc<fontdb::Database>> = OnceLock::new();
        static SYSTEM: OnceLock<Arc<fontdb::Database>> = OnceLock::new();
        match self {
            Self::None => Arc::clone(EMPTY.get_or_init(|| Arc::new(fontdb::Database::new()))),
            Self::System => Arc::clone(SYSTEM.get_or_init(|| Arc::new(fonts::system()))),
        }
    }
}

/// The built-in SVG renderer.
pub struct SvgProvider {
    info: ProviderInfo,
    fonts: SvgFonts,
    worker_fonts: Option<Arc<fontdb::Database>>,
}

impl Default for SvgProvider {
    fn default() -> Self {
        Self::new(SvgFonts::None)
    }
}

impl SvgProvider {
    /// Stable registry identifier.
    pub const ID: &'static str = "org.leafturn.image.svg";

    /// What this provider reports as its version. Kept thumbnails and
    /// cached decodes are keyed by it, so bump the `+rN` decoder revision in
    /// any change that can alter the pixels or colour metadata it renders
    /// for the same bytes, including moving a codec dependency's pin.
    pub const VERSION: &'static str = concat!(env!("CARGO_PKG_VERSION"), "+r1");

    /// A renderer whose text uses `fonts`.
    #[must_use]
    pub fn new(fonts: SvgFonts) -> Self {
        Self {
            info: ProviderInfo {
                id: Self::ID.into(),
                version: Self::VERSION.into(),
                media: vec![MediaClass::Still],
                extensions: vec!["svg".into()],
            },
            fonts,
            worker_fonts: None,
        }
    }

    /// Prepares the font bytes the worker will need after filesystem access
    /// is removed. Construct this before the worker handshake, while there
    /// is no document to parse. A renderer panic exits the worker so its
    /// supervisor can discard its sessions and restart it.
    #[must_use]
    pub fn for_worker() -> Self {
        Self {
            worker_fonts: Some(Arc::new(fonts::snapshot(&fonts::system()))),
            ..Self::default()
        }
    }

    /// Bytes opening a document of `encoded` bytes may hold: its text, the
    /// XML tree and everything conversion builds. Opening refuses a
    /// document that would need more.
    #[must_use]
    pub const fn input_credit(encoded: u64) -> u64 {
        let credit = OPEN_FLOOR.saturating_add(encoded.saturating_mul(OPEN_PER_BYTE));
        if credit < OPEN_BYTES {
            credit
        } else {
            OPEN_BYTES
        }
    }
}

impl FormatProvider for SvgProvider {
    fn info(&self) -> &ProviderInfo {
        &self.info
    }

    fn probe(
        &mut self,
        head: &[u8],
        name_hint: Option<&str>,
    ) -> Result<ProbeResult, ProviderError> {
        // A prolog longer than the head hides the root, so a `.svg` name
        // claims it weakly and `open` checks the root.
        let score = if root_is_svg(head) {
            ROOT_SCORE
        } else if head.len() >= MAX_PROBE_HEAD
            && prolog_may_continue(head)
            && name_hint.is_some_and(has_svg_extension)
        {
            HINTED_SCORE
        } else {
            return Ok(ProbeResult::NOT_MINE);
        };
        Ok(ProbeResult {
            score,
            media: MediaClass::Still,
            access: AccessClass::Random,
        })
    }

    fn open(&mut self, source: Box<dyn ByteSource>) -> Result<Box<dyn Session>, ProviderError> {
        let text = String::from_utf8(read_document(&*source)?)
            .map_err(|_| ProviderError::Corrupt("SVG is not UTF-8".into()))?;
        if !root_is_svg(text.as_bytes()) {
            return Err(ProviderError::Unsupported);
        }
        let in_worker = self.worker_fonts.is_some();
        let (tree, peak_working_set) = deep(in_worker, || {
            let tree = parse(&text, || {
                self.worker_fonts
                    .clone()
                    .unwrap_or_else(|| self.fonts.database())
            })?;
            let full = Render::plan(&tree, intrinsic(&tree))
                .map_or(BAND_BYTES + FIXED_BYTES, |render| render.bytes);
            Ok((tree, full))
        })?;
        let (width, height) = intrinsic(&tree);
        let description = Description {
            width,
            height,
            format: PixelFormat::Rgba8,
            alpha: AlphaMode::Straight,
            frames: Vec::new(),
            plays: PlayCount::ONCE,
            page_count: 0,
            orientation: 0,
            icc_profile: None,
            color: ColorInfo::default(),
            modes: DecodeModes {
                full: true,
                scaled: true,
                region: false,
            },
            vector: true,
            peak_working_set,
        };
        Ok(Box::new(SvgSession {
            tree,
            description,
            in_worker,
        }))
    }
}

struct SvgSession {
    tree: Tree,
    description: Description,
    in_worker: bool,
}

impl SvgSession {
    /// The output size of `target`, within the render limits.
    fn size(&self, target: DecodeTarget) -> Result<(u32, u32), ProviderError> {
        let (width, height) = (self.description.width, self.description.height);
        let (width, height) = match target {
            DecodeTarget::Full => (width, height),
            DecodeTarget::Scaled(edge) => vector_size(width, height, edge.max(1)),
            DecodeTarget::Region(_) => return Err(ProviderError::Unsupported),
        };
        if width > MAX_EDGE
            || height > MAX_EDGE
            || u64::from(width) * u64::from(height) * 4 > MAX_SVG_FRAME_BYTES
        {
            return Err(ProviderError::LimitExceeded(Limit::OutputBytes));
        }
        Ok((width, height))
    }
}

impl Session for SvgSession {
    fn describe(&mut self) -> Result<Description, ProviderError> {
        Ok(self.description.clone())
    }

    fn working_set(&self, target: DecodeTarget) -> Option<u64> {
        let size = self.size(target).ok()?;
        let tree = &self.tree;
        Some(
            deep(self.in_worker, || Render::plan(tree, size))
                .map_or(BAND_BYTES + FIXED_BYTES, |render| render.bytes),
        )
    }

    fn decode(
        &mut self,
        request: &DecodeRequest,
        sink: &mut dyn FrameSink,
    ) -> Result<(), ProviderError> {
        if request.index != 0 {
            return Err(ProviderError::Unsupported);
        }
        let (width, height) = self.size(request.target)?;
        sink.reserve(FrameShape {
            width,
            height,
            format: PixelFormat::Rgba8,
            alpha: AlphaMode::Straight,
        })?;
        let tree = &self.tree;
        // The sink stays on this thread; bands come to it one at a time.
        let (bands, received) = mpsc::sync_channel::<(u32, Vec<u8>)>(0);
        std::thread::scope(|scope| {
            let renderer = spawn_deep(scope, move || {
                let render = Render::plan(tree, (width, height))?;
                let transform = scale(tree, (width, height));
                for top in (0..height).step_by(render.rows as usize) {
                    // Every band, the last too, renders as many rows, so
                    // that resvg fits its layers to the same windows.
                    let mut pixmap = Pixmap::new(width, render.rows)
                        .ok_or(ProviderError::LimitExceeded(Limit::Memory))?;
                    #[expect(clippy::cast_precision_loss, reason = "rows stay below 2^24")]
                    let shift = transform.post_translate(0.0, -(top as f32));
                    resvg::render(tree, shift, &mut pixmap.as_mut());
                    let mut pixels = pixmap.take();
                    let rows = render.rows.min(height - top);
                    pixels.truncate(width as usize * rows as usize * 4);
                    demultiply(&mut pixels);
                    if bands.send((top, pixels)).is_err() {
                        // The sink refused a band; nothing more is wanted.
                        break;
                    }
                }
                Ok(())
            })?;
            let mut written = Ok(());
            for (top, pixels) in &received {
                written = if self.in_worker {
                    write_worker_rows(sink, width, top, &pixels)
                } else {
                    sink.write_rows(top, &pixels)
                };
                if written.is_err() {
                    break;
                }
            }
            drop(received);
            let rendered = join(renderer, self.in_worker);
            written.and(rendered)
        })?;
        sink.commit()
    }
}

/// Publish complete rows in chunks so a zoomed frame can use a bounded
/// share of the arena's resident pages. The host acknowledges each chunk.
fn write_worker_rows(
    sink: &mut dyn FrameSink,
    width: u32,
    mut first_row: u32,
    pixels: &[u8],
) -> Result<(), ProviderError> {
    let row_bytes = width as usize * 4;
    let rows = usize::try_from(MAX_SVG_TRANSFER_BYTES).expect("16 MiB fits usize") / row_bytes;
    for chunk in pixels.chunks(rows * row_bytes) {
        sink.write_rows(first_row, chunk)?;
        first_row += u32::try_from(chunk.len() / row_bytes).expect("rows fit u32");
    }
    Ok(())
}

/// How one target renders: rows per band and the bytes it holds at worst,
/// once the time all its bands take is priced within [`MAX_WORK`].
struct Render {
    rows: u32,
    bytes: u64,
}

impl Render {
    fn plan(tree: &Tree, (width, height): (u32, u32)) -> Result<Self, ProviderError> {
        let transform = scale(tree, (width, height));
        let mut plan = plan::plan(tree.root(), transform, width)?;
        let spare = FIXED_BYTES
            .checked_sub(plan.peak.fixed)
            .ok_or(ProviderError::LimitExceeded(Limit::Memory))?;
        let rows = Self::rows(&plan, (width, height), spare)?;
        let bands = plan::Bands {
            width,
            rows,
            count: height.div_ceil(rows),
        };
        plan.time(
            tree.root(),
            transform,
            bands,
            MAX_WORK.saturating_mul(plan::VISIT_NANOS),
        )?;
        Ok(Self {
            rows,
            bytes: band_bytes(width, rows)
                .saturating_add(plan.peak.layers.bytes(rows))
                .saturating_add(plan.peak.fixed),
        })
    }

    /// The tallest bands whose rows and layers fit [`BAND_BYTES`], no
    /// shorter than resvg's layer windows need and cutting no layer that
    /// must stay whole. When none fits, the shortest such bands that fit
    /// it together with the `spare` bytes the render leaves of
    /// [`FIXED_BYTES`].
    fn rows(
        plan: &plan::Plan,
        (width, height): (u32, u32),
        spare: u64,
    ) -> Result<u32, ProviderError> {
        let row = band_bytes(width, 1);
        let layers = plan.peak.layers;
        // The most rows within `budget`: layers whole beside the band, or
        // cut to five bands each.
        let most = |budget: u64| {
            let whole = budget.checked_sub(layers.area).map_or(0, |rest| rest / row);
            let cut = budget / row.saturating_add(layers.row.saturating_mul(5));
            u32::try_from(whole.max(cut))
                .unwrap_or(u32::MAX)
                .min(height)
        };
        let fewest = u32::try_from(plan.windows.rows)
            .unwrap_or(u32::MAX)
            .clamp(1, height);
        let spares = |rows: &u32| plan.windows.spares(*rows, height.div_ceil(*rows));
        let within = most(BAND_BYTES);
        (fewest..=within)
            .rev()
            .find(spares)
            .or_else(|| (fewest.max(within + 1)..=most(BAND_BYTES + spare)).find(spares))
            .ok_or(ProviderError::LimitExceeded(Limit::Memory))
    }
}

/// Bytes of `rows` rows of a band `width` wide, drawn and written.
fn band_bytes(width: u32, rows: u32) -> u64 {
    u64::from(width) * u64::from(rows) * 4 * 2
}

/// The transform that draws `tree` at `width` × `height`.
#[expect(clippy::cast_precision_loss, reason = "edges stay below 2^24")]
fn scale(tree: &Tree, (width, height): (u32, u32)) -> Transform {
    let size = tree.size();
    Transform::from_scale(width as f32 / size.width(), height as f32 / size.height())
}

/// Straight RGBA from tiny-skia's premultiplied pixels, in place.
fn demultiply(pixels: &mut [u8]) {
    for pixel in pixels.as_chunks_mut::<4>().0 {
        if let Some(color) = PremultipliedColorU8::from_rgba(pixel[0], pixel[1], pixel[2], pixel[3])
        {
            let color = color.demultiply();
            *pixel = [color.red(), color.green(), color.blue(), color.alpha()];
        }
    }
}

/// The intrinsic size, bounded.
fn intrinsic(tree: &Tree) -> (u32, u32) {
    let size = tree.size();
    bounded(ceil_pixels(size.width()), ceil_pixels(size.height()))
}

/// Runs `work` on a thread whose stack holds usvg's and resvg's deepest
/// recursion. Workers exit on a renderer panic. In-process callers get a
/// typed error.
fn deep<T: Send>(
    in_worker: bool,
    work: impl FnOnce() -> Result<T, ProviderError> + Send,
) -> Result<T, ProviderError> {
    std::thread::scope(|scope| join(spawn_deep(scope, work)?, in_worker))
}

fn spawn_deep<'scope, T: Send + 'scope>(
    scope: &'scope Scope<'scope, '_>,
    work: impl FnOnce() -> Result<T, ProviderError> + Send + 'scope,
) -> Result<ScopedJoinHandle<'scope, Result<T, ProviderError>>, ProviderError> {
    std::thread::Builder::new()
        .name("lt-svg".into())
        .stack_size(STACK_BYTES)
        .spawn_scoped(scope, work)
        .map_err(|_| ProviderError::LimitExceeded(Limit::Memory))
}

fn join<T>(
    handle: ScopedJoinHandle<'_, Result<T, ProviderError>>,
    in_worker: bool,
) -> Result<T, ProviderError> {
    match handle.join() {
        Ok(result) => result,
        Err(panic) if in_worker => std::panic::resume_unwind(panic),
        Err(_) => Err(ProviderError::Corrupt("the SVG renderer failed".into())),
    }
}

/// Parses a document under the resource policy, refusing one whose opening
/// would hold more than [`SvgProvider::input_credit`] of its size.
fn parse(text: &str, fonts: impl FnOnce() -> Arc<fontdb::Database>) -> Result<Tree, ProviderError> {
    let budget = SvgProvider::input_credit(text.len() as u64);
    let namespaces = survey::parse_time(text.as_bytes())?;
    let expansion = entity_expansion(text.as_bytes());
    if (text.len() as u64)
        .saturating_add(survey::xml_bound(text.as_bytes(), expansion))
        .saturating_add(namespaces)
        > budget
    {
        return Err(ProviderError::LimitExceeded(Limit::Memory));
    }
    let document = roxmltree::Document::parse_with_options(
        text,
        roxmltree::ParsingOptions {
            allow_dtd: true,
            nodes_limit: u32::MAX,
            entity_resolver: None,
        },
    )
    .map_err(|error| ProviderError::Corrupt(error.to_string()))?;
    // roxmltree's namespace lists stay held while usvg converts.
    let held = (text.len() as u64)
        .saturating_add(survey::xml_bytes(&document))
        .saturating_add(namespaces);
    let fontdb = fonts();
    survey::price(&document, &fontdb, budget.saturating_sub(held))?;
    let seen = Mutex::new(Seen::new());
    let options = usvg::Options {
        resources_dir: None,
        image_href_resolver: ImageHrefResolver {
            resolve_data: Box::new(move |_, data, _| embedded_image(data, &seen)),
            resolve_string: Box::new(|_, _| None),
        },
        fontdb,
        ..usvg::Options::default()
    };
    // usvg reports its own element limit as roxmltree's node limit.
    Tree::from_xmltree(&document, &options).map_err(|error| match error {
        usvg::Error::ElementsLimitReached
        | usvg::Error::ParsingFailed(roxmltree::Error::NodesLimitReached) => {
            ProviderError::LimitExceeded(Limit::Memory)
        }
        other => ProviderError::Corrupt(other.to_string()),
    })
}

/// Reads the whole document under [`MAX_SVG_BYTES`].
fn read_document(source: &dyn ByteSource) -> Result<Vec<u8>, ProviderError> {
    if source.len().is_some_and(|len| len > MAX_SVG_BYTES) {
        return Err(ProviderError::LimitExceeded(Limit::ReadBytes));
    }
    // Sources know their length; the text is read into exactly that.
    let known = source.len().and_then(|len| usize::try_from(len).ok());
    let mut text = Vec::with_capacity(known.unwrap_or(0));
    let mut chunk = vec![0; MAX_READ_BYTES as usize];
    loop {
        let read = source.read_at(text.len() as u64, &mut chunk)?;
        if read == 0 {
            return Ok(text);
        }
        if (text.len() + read) as u64 > MAX_SVG_BYTES {
            return Err(ProviderError::LimitExceeded(Limit::ReadBytes));
        }
        text.extend_from_slice(&chunk[..read]);
    }
}

/// Whole pixels covering a CSS length, at least one.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "float to integer casts saturate; `bounded` then clamps the size"
)]
fn ceil_pixels(length: f32) -> u32 {
    (length.ceil() as u32).max(1)
}

/// Scales an intrinsic size down, keeping its aspect ratio, until it fits
/// the edge and byte limits.
fn bounded(width: u32, height: u32) -> (u32, u32) {
    let edge = width.max(height);
    let pixels = super::MAX_DECODE_BYTES / 4;
    let area = u64::from(width) * u64::from(height);
    if edge <= MAX_EDGE && area <= pixels {
        return (width, height);
    }
    // The longest edge that keeps the area within the byte limit, less a
    // pixel at a time while rounding the short edge up overshoots it.
    let short = width.min(height).max(1);
    let by_area = (pixels * u64::from(edge) / u64::from(short)).isqrt();
    let mut longest = u32::try_from(by_area)
        .unwrap_or(u32::MAX)
        .clamp(1, MAX_EDGE);
    loop {
        let (w, h) = vector_size(width, height, longest);
        if u64::from(w) * u64::from(h) <= pixels || longest == 1 {
            return (w, h);
        }
        longest -= 1;
    }
}

/// The embedded images a document's parse has resolved, by the bytes kept
/// of each.
type Seen = HashMap<Arc<Vec<u8>>, Option<ImageKind>>;

/// The kind usvg holds an image's kept bytes as.
type Kind = fn(Arc<Vec<u8>>) -> ImageKind;

/// A `data:` image kept only when it sniffs as a raster resvg decodes and
/// decoding it fits the raster limits, cut to what its decoder draws from;
/// everything else, nested SVG included, is dropped. usvg resolves an
/// image again for each `use` that copies it, so the same bytes already
/// `seen` take their first verdict and share their first copy: the tree
/// holds them once, and the plan reads their raster once.
fn embedded_image(data: Arc<Vec<u8>>, seen: &Mutex<Seen>) -> Option<ImageKind> {
    let (kind, data): (Kind, _) = match imagesize::image_type(&data).ok()? {
        imagesize::ImageType::Png => (ImageKind::PNG, embedded::png(data)?),
        imagesize::ImageType::Jpeg => (ImageKind::JPEG, embedded::jpeg(data)?),
        imagesize::ImageType::Gif => (ImageKind::GIF, embedded::gif(data)?),
        imagesize::ImageType::Webp => (ImageKind::WEBP, data),
        _ => return None,
    };
    let mut seen = seen.lock().ok()?;
    seen.entry(Arc::clone(&data))
        .or_insert_with(|| {
            let blob = imagesize::blob_size(&data).ok()?;
            let blob_ok = blob.width > 0
                && blob.height > 0
                && u32::try_from(blob.width.max(blob.height)).is_ok_and(|side| side <= MAX_EDGE);
            if !blob_ok {
                return None;
            }
            let kind = kind(data);
            let raster = plan::raster(&kind)?;
            (raster.size.0.max(raster.size.1) <= MAX_EDGE && raster.bytes <= FIXED_BYTES)
                .then_some(kind)
        })
        .clone()
}

/// The probe score of a document whose root is `svg`.
const ROOT_SCORE: u8 = 100;

/// The probe score of a `.svg` file whose head ends before its root.
const HINTED_SCORE: u8 = 20;

/// Whether `head` ends inside the prolog, or inside the root's name, so that
/// the rest of the document may still show an `svg` root.
fn prolog_may_continue(head: &[u8]) -> bool {
    match walk_prolog(head) {
        Walked::Root(prolog) => !prolog.root[1..]
            .iter()
            .any(|&byte| byte.is_ascii_whitespace() || byte == b'>' || byte == b'/'),
        Walked::Cut => true,
        Walked::NotProlog => false,
    }
}

/// Whether a file name ends in `.svg`, in any case.
fn has_svg_extension(name: &str) -> bool {
    let file = name.rsplit(['/', '\\']).next().unwrap_or(name);
    file.rsplit_once('.')
        .is_some_and(|(_, extension)| extension.eq_ignore_ascii_case("svg"))
}

/// Whether the first element after the prolog is an `svg` root, prefixed
/// or not. Text that ends before the root element shows is not SVG.
fn root_is_svg(head: &[u8]) -> bool {
    prolog(head).is_some_and(|prolog| {
        let after = &prolog.root[1..];
        let end = after
            .iter()
            .position(|&byte| byte.is_ascii_whitespace() || byte == b'>' || byte == b'/');
        end.is_some_and(|end| {
            let name = &after[..end];
            name == b"svg" || name.ends_with(b":svg")
        })
    })
}

/// The parts of a document around its prolog.
struct Prolog<'a> {
    /// The DOCTYPE declaration after `<!DOCTYPE`, internal subset included.
    doctype: Option<&'a [u8]>,
    /// The text from the root element's `<` on.
    root: &'a [u8],
}

/// Walks the byte order mark, XML declaration, processing instructions,
/// comments and DOCTYPE before the root element.
fn prolog(text: &[u8]) -> Option<Prolog<'_>> {
    match walk_prolog(text) {
        Walked::Root(prolog) => Some(prolog),
        Walked::Cut | Walked::NotProlog => None,
    }
}

/// Where a walk through the prolog stopped.
enum Walked<'a> {
    /// At the root element.
    Root(Prolog<'a>),
    /// Inside a declaration, comment or DOCTYPE that does not end, or at the
    /// end of the text: more text could go on to a root. A DOCTYPE that
    /// roxmltree refuses also stops here.
    Cut,
    /// At text that no prolog holds.
    NotProlog,
}

fn walk_prolog(text: &[u8]) -> Walked<'_> {
    let mut rest = text.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(text);
    let mut doctype = None;
    loop {
        rest = rest.trim_ascii_start();
        let next = if let Some(after) = rest.strip_prefix(b"<?") {
            skip_past(after, b"?>")
        } else if let Some(after) = rest.strip_prefix(b"<!--") {
            skip_past(after, b"-->")
        } else if let Some(after) = rest.strip_prefix(b"<!DOCTYPE") {
            skip_doctype(after).inspect(|end| {
                doctype = Some(&after[..after.len() - end.len()]);
            })
        } else if rest.starts_with(b"<") {
            return Walked::Root(Prolog {
                doctype,
                root: rest,
            });
        } else if rest.is_empty() {
            return Walked::Cut;
        } else {
            return Walked::NotProlog;
        };
        let Some(next) = next else {
            return Walked::Cut;
        };
        rest = next;
    }
}

fn skip_past<'a>(text: &'a [u8], end: &[u8]) -> Option<&'a [u8]> {
    let at = text.windows(end.len()).position(|window| window == end)?;
    Some(&text[at + end.len()..])
}

/// Skips a DOCTYPE as roxmltree reads it, so that every entity value lies
/// inside the declaration [`entity_expansion`] measures: the name and
/// external ID, whose literals may hold anything but their quote, then an
/// internal subset of entity declarations, quoted the same way, comments,
/// processing instructions, and element, attribute-list and notation
/// declarations, which end at their first `>`. `None` for a DOCTYPE
/// roxmltree refuses too.
fn skip_doctype(text: &[u8]) -> Option<&[u8]> {
    let rest = unquoted(text, b"[>")?;
    let mut rest = match rest.split_first() {
        Some((b'[', subset)) => subset,
        _ => return Some(&rest[1..]),
    };
    loop {
        rest = rest.trim_ascii_start();
        rest = if rest.starts_with(b"<!ENTITY") {
            &unquoted(rest, b">")?[1..]
        } else if let Some(after) = rest.strip_prefix(b"<!--") {
            skip_past(after, b"-->")?
        } else if let Some(after) = rest.strip_prefix(b"<?") {
            skip_past(after, b"?>")?
        } else if let Some(after) = rest.strip_prefix(b"]") {
            return after.trim_ascii_start().strip_prefix(b">");
        } else if [&b"<!ELEMENT"[..], b"<!ATTLIST", b"<!NOTATION"]
            .iter()
            .any(|start| rest.starts_with(start))
        {
            skip_past(rest, b">")?
        } else {
            return None;
        };
    }
}

/// The text from the first of `ends` outside quoted literals.
fn unquoted<'a>(text: &'a [u8], ends: &[u8]) -> Option<&'a [u8]> {
    let mut quote = None;
    let at = text.iter().position(|&byte| match quote {
        Some(open) => {
            if byte == open {
                quote = None;
            }
            false
        }
        None if byte == b'"' || byte == b'\'' => {
            quote = Some(byte);
            false
        }
        None => ends.contains(&byte),
    })?;
    Some(&text[at..])
}

/// An upper bound on the text entity references can expand to. Each
/// general reference in the document expands to at most the whole DOCTYPE,
/// and to at most 256 times that when entities refer to entities, which is
/// all roxmltree resolves from one reference.
fn entity_expansion(text: &[u8]) -> u64 {
    let Some(Prolog {
        doctype: Some(doctype),
        root,
    }) = prolog(text)
    else {
        return 0;
    };
    let nesting = if doctype.contains(&b'&') { 256 } else { 1 };
    let references = root
        .windows(2)
        .filter(|pair| pair[0] == b'&' && pair[1] != b'#')
        .count();
    let predefined: usize = ["&amp;", "&lt;", "&gt;", "&quot;", "&apos;"]
        .iter()
        .map(|name| {
            root.windows(name.len())
                .filter(|window| window == &name.as_bytes())
                .count()
        })
        .sum();
    (references.saturating_sub(predefined) as u64)
        .saturating_mul(doctype.len() as u64)
        .saturating_mul(nesting)
}

#[cfg(test)]
mod tests;
