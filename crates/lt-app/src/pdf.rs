//! Paged-document (PDF) book opening, lazy zoom-tile rendering and thumbnails.
//!
//! PDF rendering runs out of process in the confined `lt-pdf-worker` binary;
//! `lt-app` never links a PDF rasteriser in process. Each page exposes a
//! resolution pyramid up to the provider's DPI ceiling while laying out at
//! NeeView's `RenderSize`-floored dimensions (`SpriteSource::layout_size`),
//! rendering a single whole-page base image for unzoomed views and per-tile
//! `PageTarget::View` windows when zoomed in.

use std::{
    hash::{DefaultHasher, Hash as _, Hasher as _},
    path::Path,
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};

#[cfg(test)]
use std::time::Instant;

use lt_catalog::thumbnails::{ThumbnailCache, ThumbnailId};
use lt_core::{
    locator::{DecodeMember, PageLocator, PageSelector, Resolution},
    page_order::{PageHandle, PageOrder},
    pyramid::{Pyramid, TileGrid, TileKey},
};
use lt_format_api::{ColorInfo, Frame, PageGeometry, PixelFormat, ProviderError, Region};
use lt_format_host::{
    book::BookError,
    document::{
        Document, DocumentBook, DocumentListing, DocumentMetadata, DocumentOptions, PageTarget,
    },
    registry::{OpenFailure, Registry},
};
use lt_raster::{
    color::{ColorMetadata, ColorPipeline},
    image::Bgra8Image,
    source::{SpriteSource, TileRead},
    thumbnail::{ThumbnailPolicy, render_color_managed},
};
use lt_sched::{
    still::{Bytes, Device, Limits, Work},
    thumbnail::{DecodeCost, ScaleCost, Source, work as thumbnail_work},
};
use lt_settings::native::PdfArchiveSettings;
use lt_ui::reader::{
    DecodeCredit, DecodeFailure, DecodeJob, DecodeKey, DecodeOutput, DecodeUrgency, DetailHint,
    LoadedPage, Quality, ThumbnailJob, ThumbnailKey, ThumbnailSource, ThumbnailWork,
};

use crate::MIB;

/// Fixed host-side input credit for a worker-backed PDF call.
const PDF_INPUT_CREDIT: u64 = 256 * 1024;
/// Fixed host-side scratch credit for a whole-page PDF preview/detail decode.
const PDF_SCRATCH_CREDIT: u64 = 4 * MIB;
/// Maximum byte budget for the resident whole-page base render used at Fit/ActualSize.
const DETAIL_FRAME_BYTES: u64 = 16 * MIB;
/// Maximum preview edge for fast first paint (`<= 4 MiB` RGBA).
const PREVIEW_MAX_EDGE: u32 = 1024;
/// Target whole-page base edge for sharp unzoomed Fit/ActualSize without a tile storm.
const DETAIL_TARGET_EDGE: u32 = 2048;
/// Host-side scratch credit for a single 512x512 zoom tile.
const PDF_TILE_SCRATCH: u64 = 2 * MIB;
/// Poll step while waiting for a replacement worker to finish its hello.
const RESTART_POLL: Duration = Duration::from_millis(25);

static NEXT_OPEN_ID: AtomicU64 = AtomicU64::new(1);

type RestartPending = Box<dyn Fn() -> Result<bool, ProviderError> + Send + Sync>;

struct PdfSession {
    document: Mutex<Document>,
    restart_pending: RestartPending,
}

/// Builds [`DocumentOptions`] from persisted PDF settings and the active
/// maximum source size limit.
#[must_use]
pub(crate) fn document_options(
    pdf: &PdfArchiveSettings,
    maximum_source_size: Option<(u32, u32)>,
) -> DocumentOptions {
    DocumentOptions::new(
        pdf.render_size,
        maximum_source_size.unwrap_or(lt_format_host::document::MAXIMUM_SIZE),
    )
}

/// An open PDF document book owned by one reader window.
pub(crate) struct PdfBook {
    document: Arc<PdfSession>,
    meta: DocumentMetadata,
    options: DocumentOptions,
    provider_key: Arc<str>,
    /// The provider and version that render the pages, which kept
    /// thumbnails are keyed by.
    renderer: Arc<str>,
}

impl PdfBook {
    /// Opens `path` through the platform's confined PDF worker.
    pub(crate) fn open(path: &Path, options: DocumentOptions) -> Result<Self, String> {
        Self::open_with(path, options, pack::register)
    }

    /// Opens `path` using a caller-supplied registry builder (used by platform
    /// wiring and cross-platform tests).
    pub(crate) fn open_with(
        path: &Path,
        options: DocumentOptions,
        register: impl FnOnce(&mut Registry) -> Result<RestartPending, String>,
    ) -> Result<Self, String> {
        let mut documents = Registry::default();
        let restart_pending = register(&mut documents)?;
        let book = match DocumentBook::open(path, &mut documents, options) {
            Ok(book) => book,
            Err(BookError::Open(OpenFailure::NoCandidate)) => {
                if let Some((id, failure)) = documents.take_probe_failures().into_iter().next() {
                    return Err(format!("Could not open PDF ({id}) — {failure}"));
                }
                return Err(format!(
                    "Could not open PDF — {}",
                    BookError::Open(OpenFailure::NoCandidate)
                ));
            }
            Err(error) => return Err(format!("Could not open PDF — {error}")),
        };
        let (document, meta) = book.split();
        // A kept thumbnail is another provider's or version's to render again.
        let info = documents
            .info(meta.provider())
            .expect("the provider that opened the book is registered");
        let renderer: Arc<str> = format!("{}@{}", info.id, info.version).into();
        let open_id = NEXT_OPEN_ID.fetch_add(1, Ordering::Relaxed);
        let provider_key: Arc<str> = format!(
            "{}@{:?}:{:?}:#{open_id}",
            meta.provider(),
            options.render_size,
            options.maximum_size
        )
        .into();
        Ok(Self {
            document: Arc::new(PdfSession {
                document: Mutex::new(document),
                restart_pending,
            }),
            meta,
            options,
            provider_key,
            renderer,
        })
    }

    pub(crate) fn count(&self) -> usize {
        self.meta.count()
    }

    pub(crate) const fn order(&self) -> &PageOrder {
        self.meta.order()
    }

    pub(crate) fn listing(&self) -> DocumentListing {
        self.meta.listing()
    }

    pub(crate) fn name(&self, index: usize) -> Option<String> {
        self.meta.name(index)
    }

    pub(crate) fn label(&self, handle: PageHandle) -> Option<String> {
        self.meta.label(handle)
    }

    pub(crate) fn locator(&self, handle: PageHandle) -> Option<PageLocator> {
        self.meta.locator(handle)
    }

    pub(crate) fn resolve(&self, locator: &PageLocator) -> Resolution<PageHandle> {
        self.meta.resolve(locator)
    }

    /// The provider and version that render the pages, which their kept
    /// thumbnails are keyed by.
    pub(crate) fn renderer(&self) -> Arc<str> {
        Arc::clone(&self.renderer)
    }

    pub(crate) fn thumbnails(
        &self,
        cache: Option<Arc<ThumbnailCache>>,
    ) -> Arc<dyn ThumbnailSource> {
        Arc::new(PdfThumbnails {
            document: Arc::downgrade(&self.document),
            meta: self.meta.clone(),
            provider_key: Arc::clone(&self.provider_key),
            renderer: Arc::clone(&self.renderer),
            cache,
        })
    }

    pub(crate) fn job(
        &self,
        index: usize,
        quality: Quality,
        detail: Option<DetailHint>,
        _urgency: DecodeUrgency,
        limits: Limits,
    ) -> Result<DecodeJob, String> {
        let request = self
            .meta
            .order()
            .request(index)
            .ok_or("Page outside the current order")?;
        let page_index = self
            .meta
            .page_index(request.handle())
            .ok_or("Page outside the current document")?;
        let name = self
            .meta
            .label(request.handle())
            .ok_or("Page has no label")?;
        let root = self.meta.root().clone();
        let volume = root.stamp.id.map_or(0, |id| id.volume);
        let key = DecodeKey {
            source: root,
            member: Some(DecodeMember::Provider {
                provider: Arc::from(self.meta.provider()),
                occurrence: PageSelector::Member {
                    raw_name: Arc::from(name.as_bytes()),
                    duplicate: 0,
                },
            }),
            provider: Arc::clone(&self.provider_key),
            name: Arc::from(name.as_str()),
            quality,
        };
        let seed_tile = TileGrid::DEFAULT.sprite_bytes();
        let output = match quality {
            Quality::Preview => (4 * MIB + seed_tile).min(limits.decoded),
            Quality::Detail => detail
                .map_or(DETAIL_FRAME_BYTES + seed_tile, |hint| hint.peak_output)
                .min(limits.decoded),
            Quality::Scaled(_) => return Err("PDF pages use preview and detail decoding".into()),
        };
        let preview = quality == Quality::Preview;
        let scratch = PDF_SCRATCH_CREDIT.min(limits.scratch);
        let input = PDF_INPUT_CREDIT.min(limits.input);
        let mut service = DefaultHasher::new();
        self.meta.provider().hash(&mut service);
        quality.hash(&mut service);
        let [a, b, c, d, ..] = service.finish().to_le_bytes();
        let service = u32::from_le_bytes([a, b, c, d]);

        let document = Arc::downgrade(&self.document);
        let options = self.options;
        let data = Arc::new(move |cancelled: Arc<AtomicBool>, _| {
            if cancelled.load(Ordering::Acquire) {
                return Err(DecodeFailure::Page("cancelled".into()));
            }
            let geometry = geometry_with_restart_retry(&document, page_index, &cancelled)
                .map_err(DecodeFailure::Page)?;
            let plan = PageRenderPlan::new(geometry, options);
            let target_edge = if preview {
                plan.preview_edge
            } else {
                plan.detail_edge
            };
            let frame = render_with_restart_retry(
                &document,
                page_index,
                PageTarget::Fit(target_edge),
                &cancelled,
            )
            .map_err(DecodeFailure::Page)?;
            let base = frame_to_bgra(frame)?;
            let bytes = base.as_bytes().len() as u64;
            let detail_hint = (preview && plan.detail_edge > plan.preview_edge).then(|| {
                let (dw, dh) = geometry.scaled(plan.detail_edge);
                let detail_bytes = u64::from(dw) * u64::from(dh) * 4;
                DetailHint {
                    input,
                    oriented_size: plan.layout_size,
                    frame_bytes: detail_bytes,
                    frame_limit: lt_format_host::book::frame_limit(
                        lt_format_api::PixelFormat::Bgra8,
                    ),
                    peak_output: detail_bytes + TileGrid::DEFAULT.sprite_bytes(),
                    scratch,
                    narrowed: None,
                }
            });
            let allow_view_tiles = detail_hint.is_none();
            let sprites = DocumentSprites::new(
                document.clone(),
                page_index,
                geometry,
                plan.layout_size,
                plan.ceiling_edge,
                base,
                volume,
                allow_view_tiles,
            );
            Ok(DecodeOutput {
                page: LoadedPage {
                    name: name.clone(),
                    pixel_aspect: 1.0,
                    sprites: Arc::new(sprites),
                    animation: None,
                    video: None,
                    vector: None,
                },
                bytes,
                display_size: (f64::from(plan.layout_size.0), f64::from(plan.layout_size.1)),
                detail: detail_hint,
            })
        });
        Ok(DecodeJob {
            guard: None,
            key,
            work: Work {
                data: data as _,
                device: Device::Serial(volume),
                service,
                cpu: 1,
                bytes: Bytes {
                    input,
                    scratch,
                    output,
                },
            },
        })
    }
}

/// Planned layout size, preview/detail whole-page edges and zoom ceiling for a
/// single PDF page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PageRenderPlan {
    layout_size: (u32, u32),
    ceiling_edge: u32,
    preview_edge: u32,
    detail_edge: u32,
}

impl PageRenderPlan {
    fn new(geometry: PageGeometry, options: DocumentOptions) -> Self {
        // Power-of-two ceiling keeps Pyramid::level() exact against PageGeometry::scaled().
        let ceiling_edge = largest_power_of_two_le(geometry.max_edge.max(1));
        let fixed = options.fixed_size((geometry.width, geometry.height), None);
        let layout_size = if fixed.0.max(fixed.1) > ceiling_edge {
            geometry.scaled(ceiling_edge)
        } else {
            fixed
        };
        let layout_edge = layout_size.0.max(layout_size.1);
        let preview_edge = layout_edge.min(PREVIEW_MAX_EDGE).clamp(1, ceiling_edge);
        let detail_cap = max_edge_for_bytes(geometry, DETAIL_FRAME_BYTES).min(ceiling_edge);
        let detail_edge = layout_edge
            .max(DETAIL_TARGET_EDGE)
            .clamp(preview_edge, detail_cap.max(preview_edge));
        Self {
            layout_size,
            ceiling_edge,
            preview_edge,
            detail_edge,
        }
    }
}

/// Largest power of two `<= edge` (at least 1).
const fn largest_power_of_two_le(edge: u32) -> u32 {
    if edge <= 1 {
        1
    } else {
        1_u32 << (31 - edge.leading_zeros())
    }
}

/// Largest edge whose scaled RGBA8 frame stays within `max_bytes`.
fn max_edge_for_bytes(geometry: PageGeometry, max_bytes: u64) -> u32 {
    let max_pixels = (max_bytes / 4).max(1);
    let mut low = 1_u32;
    let mut high = u32::try_from(max_pixels)
        .unwrap_or(u32::MAX)
        .min(geometry.max_edge.max(1))
        .max(1);
    while low < high {
        let mid = low + (high - low).div_ceil(2);
        let (w, h) = geometry.scaled(mid);
        if u64::from(w) * u64::from(h) <= max_pixels {
            low = mid;
        } else {
            high = mid - 1;
        }
    }
    low
}

/// Converts an RGBA8 or BGRA8 worker [`Frame`] into a [`Bgra8Image`].
fn frame_to_bgra(frame: Frame) -> Result<Bgra8Image, DecodeFailure> {
    let (width, height) = (frame.shape.width, frame.shape.height);
    if width == 0 || height == 0 {
        return Err(DecodeFailure::Page("frame has zero dimensions".into()));
    }
    let swap_rb = match frame.shape.format {
        PixelFormat::Rgba8 => true,
        PixelFormat::Bgra8 => false,
        other => {
            return Err(DecodeFailure::Page(format!(
                "unsupported PDF frame format {other:?}"
            )));
        }
    };
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or_else(|| DecodeFailure::Page("frame size overflow".into()))?;
    if frame.pixels.len() != expected {
        return Err(DecodeFailure::Page("frame pixel length mismatch".into()));
    }
    let mut bgra = frame.pixels;
    for px in bgra.as_chunks_mut::<4>().0 {
        if swap_rb {
            px.swap(0, 2);
        }
        px[3] = 255;
    }
    Ok(Bgra8Image::from_raw(width, height, bgra))
}

/// Lazy zoom-responsive pyramid backed by a confined PDF document worker.
struct DocumentSprites {
    document: Weak<PdfSession>,
    page_index: u32,
    geometry: PageGeometry,
    layout_size: (u32, u32),
    pyramid: Pyramid,
    base: Bgra8Image,
    read: TileRead,
    allow_view_tiles: bool,
}

impl DocumentSprites {
    #[expect(
        clippy::too_many_arguments,
        reason = "internal constructor bundles page geometry, base raster, and tile-read metadata"
    )]
    fn new(
        document: Weak<PdfSession>,
        page_index: u32,
        geometry: PageGeometry,
        layout_size: (u32, u32),
        ceiling_edge: u32,
        base: Bgra8Image,
        volume: u64,
        allow_view_tiles: bool,
    ) -> Self {
        let (max_w, max_h) = geometry.scaled(ceiling_edge);
        let pyramid = Pyramid::new(max_w, max_h, TileGrid::DEFAULT);
        let read = TileRead {
            input: PDF_INPUT_CREDIT,
            scratch: PDF_TILE_SCRATCH,
            volume,
            serial: true,
        };
        Self {
            document,
            page_index,
            geometry,
            layout_size,
            pyramid,
            base,
            read,
            allow_view_tiles,
        }
    }

    fn preview_covers(&self, key: TileKey) -> bool {
        if !self.allow_view_tiles || key.level == self.pyramid.top_level() {
            return true;
        }
        let level = self.pyramid.level(key.level);
        let edge = level
            .width
            .max(level.height)
            .clamp(1, self.geometry.max_edge);
        let (scaled_w, scaled_h) = self.geometry.scaled(edge);
        scaled_w <= self.base.width() && scaled_h <= self.base.height()
    }
}

/// Centre-sampled coordinate mapping from a level of length `from` into `to`.
fn centre_sample(coord: u64, from: u32, to: u32) -> u32 {
    let from = u64::from(from).max(1);
    let to = u64::from(to).max(1);
    let sample = ((2 * coord + 1) * to) / (2 * from);
    u32::try_from(sample.min(to - 1)).expect("sample fits u32")
}

impl SpriteSource for DocumentSprites {
    fn pyramid(&self) -> &Pyramid {
        &self.pyramid
    }

    fn layout_size(&self) -> Option<(u32, u32)> {
        Some(self.layout_size)
    }

    fn sprite(&self, key: TileKey) -> Bgra8Image {
        let size = self.pyramid.level(key.level);
        let tile = self.pyramid.tile_rect(key);
        let gutter = i64::from(self.pyramid.grid().gutter());
        let edge = self.pyramid.grid().sprite_edge();
        let max_x = i64::from(size.width - 1);
        let max_y = i64::from(size.height - 1);
        Bgra8Image::from_fn(edge, edge, |lx, ly| {
            let x = (i64::from(tile.x) + i64::from(lx) - gutter).clamp(0, max_x);
            let y = (i64::from(tile.y) + i64::from(ly) - gutter).clamp(0, max_y);
            self.base.pixel(
                centre_sample(u64::try_from(x).unwrap_or(0), size.width, self.base.width()),
                centre_sample(
                    u64::try_from(y).unwrap_or(0),
                    size.height,
                    self.base.height(),
                ),
            )
        })
    }

    fn tile_read(&self, key: TileKey) -> Option<TileRead> {
        (!self.preview_covers(key)).then_some(self.read)
    }

    fn decode_sprite(
        &self,
        key: TileKey,
        cancelled: &Arc<AtomicBool>,
    ) -> Result<Bgra8Image, String> {
        if cancelled.load(Ordering::Acquire) {
            return Err("cancelled".into());
        }
        if self.preview_covers(key) {
            return Ok(self.sprite(key));
        }
        let level = self.pyramid.level(key.level);
        let edge = level
            .width
            .max(level.height)
            .clamp(1, self.geometry.max_edge);
        let (scaled_w, scaled_h) = self.geometry.scaled(edge);
        let tile = self.pyramid.tile_rect(key);
        let gutter = self.pyramid.grid().gutter();
        let interior = self.pyramid.grid().interior();
        let sprite_edge = self.pyramid.grid().sprite_edge();

        let x0 = tile.x.saturating_sub(gutter).min(scaled_w - 1);
        let y0 = tile.y.saturating_sub(gutter).min(scaled_h - 1);
        let x1 = tile
            .x
            .saturating_add(interior)
            .saturating_add(gutter)
            .min(scaled_w)
            .max(x0 + 1);
        let y1 = tile
            .y
            .saturating_add(interior)
            .saturating_add(gutter)
            .min(scaled_h)
            .max(y0 + 1);
        let window = Region {
            x: x0,
            y: y0,
            width: x1 - x0,
            height: y1 - y0,
        };

        let frame = render_with_restart_retry(
            &self.document,
            self.page_index,
            PageTarget::View { edge, window },
            cancelled,
        )?;
        assemble_sprite(&frame, tile.x, tile.y, gutter, sprite_edge, window)
    }
}

/// Copies an RGBA8 or BGRA8 `window` frame into a gutter-padded `sprite_edge²`
/// BGRA8 sprite, replicating the nearest edge pixel outside `[x0..x1) × [y0..y1)`.
fn assemble_sprite(
    frame: &Frame,
    tile_x: u32,
    tile_y: u32,
    gutter: u32,
    sprite_edge: u32,
    window: Region,
) -> Result<Bgra8Image, String> {
    if window.width == 0
        || window.height == 0
        || frame.shape.width != window.width
        || frame.shape.height != window.height
    {
        return Err(format!(
            "PDF view frame {}x{} did not match requested {}x{}",
            frame.shape.width, frame.shape.height, window.width, window.height
        ));
    }
    let swap_rb = match frame.shape.format {
        PixelFormat::Rgba8 => true,
        PixelFormat::Bgra8 => false,
        other => return Err(format!("unsupported PDF view frame format {other:?}")),
    };
    let expected = (window.width as usize)
        .checked_mul(window.height as usize)
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or_else(|| "PDF view frame size overflow".to_owned())?;
    if frame.pixels.len() != expected {
        return Err("PDF view frame pixel length mismatch".to_owned());
    }
    let mut out = vec![0_u8; (sprite_edge as usize) * (sprite_edge as usize) * 4];
    let src_w = frame.shape.width as usize;
    let x_min = i64::from(window.x);
    let x_max = i64::from(window.x + window.width - 1);
    let y_min = i64::from(window.y);
    let y_max = i64::from(window.y + window.height - 1);
    for ly in 0..sprite_edge {
        let py = (i64::from(tile_y) + i64::from(ly) - i64::from(gutter)).clamp(y_min, y_max);
        let sy = usize::try_from(py - y_min).expect("clamped y fits usize");
        let row_dst = (ly as usize) * (sprite_edge as usize) * 4;
        for lx in 0..sprite_edge {
            let px = (i64::from(tile_x) + i64::from(lx) - i64::from(gutter)).clamp(x_min, x_max);
            let sx = usize::try_from(px - x_min).expect("clamped x fits usize");
            let src = (sy * src_w + sx) * 4;
            let dst = row_dst + (lx as usize) * 4;
            if swap_rb {
                out[dst] = frame.pixels[src + 2];
                out[dst + 1] = frame.pixels[src + 1];
                out[dst + 2] = frame.pixels[src];
            } else {
                out[dst] = frame.pixels[src];
                out[dst + 1] = frame.pixels[src + 1];
                out[dst + 2] = frame.pixels[src + 2];
            }
            out[dst + 3] = 255;
        }
    }
    Ok(Bgra8Image::from_raw(sprite_edge, sprite_edge, out))
}

/// Private thumbnails for PDF pages (filmstrip and page-slider preview).
struct PdfThumbnails {
    document: Weak<PdfSession>,
    meta: DocumentMetadata,
    provider_key: Arc<str>,
    renderer: Arc<str>,
    cache: Option<Arc<ThumbnailCache>>,
}

impl ThumbnailSource for PdfThumbnails {
    fn job(
        &self,
        page: PageHandle,
        policy: ThumbnailPolicy,
        _credit: Option<DecodeCredit>,
        limits: Limits,
    ) -> Result<ThumbnailJob, String> {
        let page_index = self
            .meta
            .page_index(page)
            .ok_or("Page outside the current document")?;
        let name = self.meta.label(page).ok_or("Page has no label")?;
        let root = self.meta.root().clone();
        let volume = root.stamp.id.map_or(0, |id| id.volume);
        let device = Device::Serial(volume);
        let key = ThumbnailKey {
            page: DecodeKey {
                source: root,
                member: Some(DecodeMember::Provider {
                    provider: Arc::from(self.meta.provider()),
                    occurrence: PageSelector::Member {
                        raw_name: Arc::from(name.as_bytes()),
                        duplicate: 0,
                    },
                }),
                provider: Arc::clone(&self.provider_key),
                name: Arc::from(name.as_str()),
                quality: Quality::Preview,
            },
            generation: policy.generation(),
        };
        let scale = ScaleCost {
            scratch: policy.max_scratch_bytes(),
            output: policy.max_output_bytes(),
        };
        let input = PDF_INPUT_CREDIT.min(limits.input);
        let output = (2 * MIB).min(limits.decoded);
        let beyond = output.saturating_add(scale.scratch);
        let scratch = (2 * MIB).min(limits.scratch.saturating_sub(beyond)).min(
            limits
                .prefetch
                .saturating_sub(input.saturating_add(beyond).saturating_add(scale.output)),
        );
        let source = Source::<()>::Decode(DecodeCost {
            input,
            scratch,
            output,
        });

        let document = self.document.clone();
        let stored = self.cache.clone().and_then(|cache| {
            let locator = self.meta.locator(page)?;
            Some((
                cache,
                ThumbnailId::of(&locator, policy.generation(), &self.renderer),
            ))
        });
        let data: ThumbnailWork = Arc::new(move |cancelled: Arc<AtomicBool>| {
            if let Some((cache, id)) = &stored
                && let Some(image) = crate::thumbnails::recall(cache, id)
            {
                return Ok(image);
            }
            if cancelled.load(Ordering::Acquire) {
                return Err(DecodeFailure::Page("cancelled".into()));
            }
            let geometry = geometry_with_restart_retry(&document, page_index, &cancelled)
                .map_err(DecodeFailure::Page)?;
            let edge = policy.long_edge().clamp(1, geometry.max_edge);
            let frame =
                render_with_restart_retry(&document, page_index, PageTarget::Fit(edge), &cancelled)
                    .map_err(DecodeFailure::Page)?;
            let pipeline = ColorPipeline::sdr_srgb(ColorMetadata {
                info: ColorInfo::default(),
                alpha: frame.shape.alpha,
                icc_profile: None,
            });
            let thumbnail = render_color_managed(
                frame.shape.width,
                frame.shape.height,
                frame.shape.format,
                frame.pixels,
                0,
                &pipeline,
                policy,
            )
            .map_err(|error| DecodeFailure::Page(error.to_string()))?;
            if let Some((cache, id)) = &stored
                && let Err(error) = cache.put(id, &thumbnail.jpeg)
            {
                eprintln!("Could not keep a thumbnail — {error}");
            }
            Ok(thumbnail.image)
        });
        Ok(ThumbnailJob {
            key,
            work: thumbnail_work(data, &source, (device, device), scale),
            guard: None,
        })
    }
}

/// Calls `op` on the locked document, retrying once when the replacement is
/// ready. Waiting keeps neither the document nor its lock alive.
fn call_with_restart_retry<T>(
    document: &Weak<PdfSession>,
    cancelled: &Arc<AtomicBool>,
    mut op: impl FnMut(&mut Document) -> Result<T, ProviderError>,
) -> Result<T, String> {
    for attempt in 0..2 {
        if cancelled.load(Ordering::Acquire) {
            return Err("cancelled".into());
        }
        {
            let Some(session) = document.upgrade() else {
                return Err("The PDF document was closed".into());
            };
            let mut guard = session
                .document
                .lock()
                .expect("PDF document lock is never held across a panic");
            let result = op(&mut guard);
            if attempt != 0 || !matches!(result, Err(ProviderError::WorkerGone)) {
                return result.map_err(|error| error.to_string());
            }
        }
        loop {
            if cancelled.load(Ordering::Acquire) {
                return Err("cancelled".into());
            }
            let pending = document
                .upgrade()
                .ok_or_else(|| "The PDF document was closed".to_string())
                .and_then(|session| (session.restart_pending)().map_err(|err| err.to_string()))?;
            if !pending {
                break;
            }
            std::thread::sleep(RESTART_POLL);
        }
    }
    unreachable!("loop returns on attempt 1")
}

fn geometry_with_restart_retry(
    document: &Weak<PdfSession>,
    page_index: u32,
    cancelled: &Arc<AtomicBool>,
) -> Result<PageGeometry, String> {
    call_with_restart_retry(document, cancelled, |doc| doc.geometry(page_index))
}

fn render_with_restart_retry(
    document: &Weak<PdfSession>,
    page_index: u32,
    target: PageTarget,
    cancelled: &Arc<AtomicBool>,
) -> Result<Frame, String> {
    call_with_restart_retry(document, cancelled, |doc| doc.render(page_index, target))
}

#[cfg(not(target_os = "linux"))]
mod pack {
    use lt_format_host::registry::Registry;

    pub(super) fn register(_documents: &mut Registry) -> Result<super::RestartPending, String> {
        Err(super::unsupported_platform_error())
    }
}

#[cfg(any(not(target_os = "linux"), test))]
fn unsupported_platform_error() -> String {
    "The PDF document worker currently supports Linux".to_owned()
}

#[cfg(target_os = "linux")]
mod pack {
    use std::{
        ffi::OsString,
        path::{Path, PathBuf},
        sync::Mutex,
    };

    use lt_format_host::{
        registry::{Executor, Registration, Registry},
        worker::{WorkerProvider, WorkerSpec},
    };

    /// Right-sized worker arena (32 MiB) for reader previews, detail frames
    /// and 512² zoom tiles without eating 25% of the worker's 1 GiB `RLIMIT_AS`.
    const WORKER_ARENA_BYTES: u64 = 32 << 20;

    #[derive(Clone, PartialEq, Eq)]
    struct WorkerKey {
        program: PathBuf,
        library: Option<PathBuf>,
        backend: Option<OsString>,
    }

    static SHARED: Mutex<Option<(WorkerKey, WorkerProvider)>> = Mutex::new(None);

    pub(super) fn register(documents: &mut Registry) -> Result<super::RestartPending, String> {
        let program = program(
            std::env::var_os("LEAFTURN_PDF_WORKER"),
            std::env::current_exe(),
        )?;
        let library = std::env::var_os("LT_PDFIUM_LIBRARY").map(PathBuf::from);
        let backend = std::env::var_os("LT_PDF_BACKEND");
        let worker = shared_worker(&program, library.as_deref(), backend.as_deref())?;
        documents
            .register(Registration {
                provider: Box::new(worker.clone()),
                executor: Executor::Worker,
                priority: 0,
            })
            .map_err(|error| error.to_string())?;
        Ok(Box::new(move || worker.restart_pending()))
    }

    pub(super) fn program(
        configured: Option<OsString>,
        current_exe: std::io::Result<PathBuf>,
    ) -> Result<PathBuf, String> {
        let program = match configured {
            Some(path) => PathBuf::from(path),
            None => current_exe
                .map_err(|error| error.to_string())?
                .with_file_name("lt-pdf-worker"),
        };
        if !program.is_file() {
            return Err(format!(
                "PDF books need the PDF pack at {}. Set LEAFTURN_PDF_WORKER to its path.",
                program.display()
            ));
        }
        program.canonicalize().map_err(|error| error.to_string())
    }

    pub(super) fn shared_worker(
        program: &Path,
        library: Option<&Path>,
        backend: Option<&std::ffi::OsStr>,
    ) -> Result<WorkerProvider, String> {
        let key = WorkerKey {
            program: program.to_owned(),
            library: library.map(Path::to_owned),
            backend: backend.map(std::ffi::OsStr::to_owned),
        };
        let mut cache = SHARED
            .lock()
            .expect("PDF worker cache lock is never held across a panic");
        if let Some((cached_key, worker)) = cache.as_ref()
            && *cached_key == key
        {
            // Reopening a book must preserve the supervisor's failure budget.
            return Ok(worker.clone());
        }
        let mut spec = WorkerSpec::new(program.to_owned());
        spec.arena_bytes = WORKER_ARENA_BYTES;
        if let Some(library) = library {
            spec.env.push(("LT_PDFIUM_LIBRARY".into(), library.into()));
        }
        if let Some(backend) = backend {
            spec.env
                .push(("LT_PDF_BACKEND".into(), backend.to_os_string()));
        }
        let worker = WorkerProvider::start(spec).map_err(|error| {
            format!(
                "Could not start the PDF pack at {} — {error}",
                program.display()
            )
        })?;
        *cache = Some((key, worker.clone()));
        Ok(worker)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lt_format_api::{
        AccessClass, AlphaMode, ByteSource, DecodeModes, DecodeRequest, DecodeTarget, Description,
        FormatProvider, FrameShape, FrameSink, MediaClass, OutlineEntry, OutlinePage, PageView,
        PixelFormat, ProbeResult, ProviderInfo, Session,
    };
    use lt_format_host::registry::{Executor, Registration};
    use std::sync::atomic::AtomicUsize;

    /// Recorded decode/view calls and fault injection handles for [`FakePdfProvider`].
    pub(crate) struct FakePdfSpy {
        pub(crate) views: Arc<Mutex<Vec<PageView>>>,
        pub(crate) scaled: Arc<Mutex<Vec<(u32, u32)>>>,
        pub(crate) fail_first_view_gone: Arc<AtomicUsize>,
    }

    /// Scripted in-process PDF document provider for cross-platform reader tests.
    pub(crate) struct FakePdfProvider {
        info: ProviderInfo,
        pages: Vec<(u32, u32)>,
        max_edge: u32,
        outline: Vec<OutlineEntry>,
        recorded_views: Arc<Mutex<Vec<PageView>>>,
        recorded_scaled: Arc<Mutex<Vec<(u32, u32)>>>,
        fail_first_view_gone: Arc<AtomicUsize>,
    }

    impl FakePdfProvider {
        pub(crate) fn new(
            pages: Vec<(u32, u32)>,
            max_edge: u32,
            outline: Vec<OutlineEntry>,
        ) -> (Self, FakePdfSpy) {
            let views = Arc::default();
            let scaled = Arc::default();
            let gone = Arc::new(AtomicUsize::new(0));
            (
                Self {
                    info: ProviderInfo {
                        id: "test.fake-pdf".into(),
                        version: "0.1.0".into(),
                        media: vec![MediaClass::Document],
                        extensions: vec!["pdf".into()],
                    },
                    pages,
                    max_edge,
                    outline,
                    recorded_views: Arc::clone(&views),
                    recorded_scaled: Arc::clone(&scaled),
                    fail_first_view_gone: Arc::clone(&gone),
                },
                FakePdfSpy {
                    views,
                    scaled,
                    fail_first_view_gone: gone,
                },
            )
        }
    }

    impl FormatProvider for FakePdfProvider {
        fn info(&self) -> &ProviderInfo {
            &self.info
        }

        fn probe(&mut self, head: &[u8], _: Option<&str>) -> Result<ProbeResult, ProviderError> {
            Ok(if head.starts_with(b"%PDF-") {
                ProbeResult {
                    score: 95,
                    media: MediaClass::Document,
                    access: AccessClass::Random,
                }
            } else {
                ProbeResult::NOT_MINE
            })
        }

        fn open(&mut self, _: Box<dyn ByteSource>) -> Result<Box<dyn Session>, ProviderError> {
            Ok(Box::new(FakePdfSession {
                pages: self.pages.clone(),
                max_edge: self.max_edge,
                outline: self.outline.clone(),
                recorded_views: Arc::clone(&self.recorded_views),
                recorded_scaled: Arc::clone(&self.recorded_scaled),
                fail_first_view_gone: Arc::clone(&self.fail_first_view_gone),
            }))
        }
    }

    struct FakePdfSession {
        pages: Vec<(u32, u32)>,
        max_edge: u32,
        outline: Vec<OutlineEntry>,
        recorded_views: Arc<Mutex<Vec<PageView>>>,
        recorded_scaled: Arc<Mutex<Vec<(u32, u32)>>>,
        fail_first_view_gone: Arc<AtomicUsize>,
    }

    impl FakePdfSession {
        fn paint(
            sink: &mut dyn FrameSink,
            width: u32,
            height: u32,
            marker: u8,
        ) -> Result<(), ProviderError> {
            sink.reserve(FrameShape {
                width,
                height,
                format: PixelFormat::Rgba8,
                alpha: AlphaMode::Opaque,
            })?;
            let mut pixels = vec![0_u8; (width as usize) * (height as usize) * 4];
            for px in pixels.as_chunks_mut::<4>().0 {
                px[0] = marker;
                px[1] = marker.wrapping_add(40);
                px[2] = marker.wrapping_add(80);
                px[3] = 255;
            }
            sink.write_rows(0, &pixels)?;
            sink.commit()
        }
    }

    impl Session for FakePdfSession {
        fn describe(&mut self) -> Result<Description, ProviderError> {
            let (width, height) = self.pages[0];
            Ok(Description {
                width,
                height,
                format: PixelFormat::Rgba8,
                alpha: AlphaMode::Opaque,
                frames: Vec::new(),
                plays: lt_format_api::PlayCount::ONCE,
                page_count: u32::try_from(self.pages.len()).unwrap(),
                orientation: 0,
                icc_profile: None,
                color: ColorInfo::default(),
                modes: DecodeModes {
                    full: true,
                    scaled: true,
                    region: true,
                },
                vector: false,
                peak_working_set: 0,
            })
        }

        fn page_geometry(&mut self, index: u32) -> Result<PageGeometry, ProviderError> {
            let (width, height) = self.pages[index as usize];
            Ok(PageGeometry {
                width,
                height,
                max_edge: self.max_edge,
            })
        }

        fn decode(
            &mut self,
            request: &DecodeRequest,
            sink: &mut dyn FrameSink,
        ) -> Result<(), ProviderError> {
            let geom = self.page_geometry(request.index)?;
            let (w, h) = match request.target {
                DecodeTarget::Full => (geom.width, geom.height),
                DecodeTarget::Scaled(edge) => {
                    let edge = edge.min(geom.max_edge);
                    self.recorded_scaled
                        .lock()
                        .unwrap()
                        .push((request.index, edge));
                    geom.scaled(edge)
                }
                DecodeTarget::Region(region) => (region.width, region.height),
            };
            Self::paint(sink, w, h, u8::try_from(request.index % 200 + 20).unwrap())
        }

        fn decode_view(
            &mut self,
            view: &PageView,
            sink: &mut dyn FrameSink,
        ) -> Result<(), ProviderError> {
            if self.fail_first_view_gone.load(Ordering::Relaxed) > 0
                && self.fail_first_view_gone.fetch_sub(1, Ordering::Relaxed) > 0
            {
                return Err(ProviderError::WorkerGone);
            }
            self.recorded_views.lock().unwrap().push(*view);
            Self::paint(sink, view.window.width, view.window.height, 210)
        }

        fn outline(&mut self, cursor: u64, limit: u32) -> Result<OutlinePage, ProviderError> {
            let start = usize::try_from(cursor).unwrap_or(self.outline.len());
            let end = start.saturating_add(limit as usize).min(self.outline.len());
            let entries = self.outline[start..end].to_vec();
            let next = (end < self.outline.len()).then(|| u64::try_from(end).unwrap());
            Ok(OutlinePage { entries, next })
        }
    }

    fn write_sample_pdf(dir: &Path) -> std::path::PathBuf {
        let path = dir.join("sample.pdf");
        std::fs::write(&path, b"%PDF-1.7\n").unwrap();
        path
    }

    #[test]
    fn pdf_book_zoom_tiles_edge_clamping_worker_gone_retry_and_thumbnails_work() {
        let dir = tempfile::tempdir().unwrap();
        let path = write_sample_pdf(dir.path());
        // Include a 300x602 aspect ratio that tests Pyramid::level vs PageGeometry::scaled rounding.
        let (provider, spy) = FakePdfProvider::new(
            vec![(595, 842), (300, 602), (800, 600)],
            32_768,
            vec![
                OutlineEntry {
                    title: "Cover".into(),
                    depth: 0,
                    page: Some(0),
                },
                OutlineEntry {
                    title: "Part Two".into(),
                    depth: 1,
                    page: Some(2),
                },
            ],
        );
        let FakePdfSpy {
            views,
            scaled,
            fail_first_view_gone: gone,
        } = spy;
        let options = document_options(&PdfArchiveSettings::default(), None);
        let eligible_at = Arc::new(Mutex::new(None));
        let deadline = Arc::clone(&eligible_at);
        let book = PdfBook::open_with(&path, options, |registry| {
            registry
                .register(Registration {
                    provider: Box::new(provider),
                    executor: Executor::Builtin,
                    priority: 0,
                })
                .map_err(|e| e.to_string())?;
            Ok(Box::new(move || {
                Ok(deadline
                    .lock()
                    .unwrap()
                    .is_some_and(|at| Instant::now() < at))
            }))
        })
        .unwrap();

        use lt_core::page_order::PageListing as _;
        assert_eq!(book.count(), 3);
        assert_eq!(book.name(1).as_deref(), Some("002.png"));
        assert_eq!(book.listing().outline().len(), 2);

        // Preview returns layout_size = (763, 1080) and a DetailHint for the 2048px whole-page render.
        let preview_job = book
            .job(
                0,
                Quality::Preview,
                None,
                DecodeUrgency::Visible,
                Limits::default(),
            )
            .unwrap();
        let preview =
            (preview_job.work.data)(Arc::new(AtomicBool::new(false)), Default::default()).unwrap();
        assert_eq!(preview.display_size, (763.0, 1080.0));
        assert_eq!(preview.page.sprites.layout_size(), Some((763, 1080)));
        let hint = preview.detail.expect("preview asks for 2048px base detail");
        assert_eq!(hint.oriented_size, (763, 1080));

        // Detail renders ONE whole-page base image; coarse levels (including A4 L4 1448x2048
        // vs base 1447x2048) cover without calling decode_view, and the byte lease includes +1 MiB seed tile.
        assert!(
            hint.peak_output >= hint.frame_bytes + TileGrid::DEFAULT.sprite_bytes(),
            "detail lease must include the 1 MiB seed tile"
        );
        let detail_job = book
            .job(
                0,
                Quality::Detail,
                Some(hint),
                DecodeUrgency::Visible,
                Limits::low_memory(),
            )
            .unwrap();
        let detail =
            (detail_job.work.data)(Arc::new(AtomicBool::new(false)), Default::default()).unwrap();
        assert!(detail.detail.is_none());
        let pyramid = detail.page.sprites.pyramid();
        assert_eq!(pyramid.height(), 32_768);
        for level in [pyramid.top_level(), 4] {
            let key = TileKey {
                level,
                col: 0,
                row: 0,
            };
            assert!(
                detail.page.sprites.tile_read(key).is_none(),
                "level {level} must be covered by the 2048px base render"
            );
            let _ = detail
                .page
                .sprites
                .decode_sprite(key, &Arc::new(AtomicBool::new(false)))
                .unwrap();
        }
        assert!(views.lock().unwrap().is_empty());

        // Zooming into Level 2 (8192px) triggers PageTarget::View, and retries cleanly after WorkerGone.
        let second_restart = Instant::now() + Duration::from_millis(400);
        *eligible_at.lock().unwrap() = Some(second_restart);
        gone.store(1, Ordering::Relaxed);
        let zoom_key = TileKey {
            level: 2,
            col: 1,
            row: 2,
        };
        assert!(detail.page.sprites.tile_read(zoom_key).is_some());
        let sprite = detail
            .page
            .sprites
            .decode_sprite(zoom_key, &Arc::new(AtomicBool::new(false)))
            .unwrap();
        assert!(Instant::now() >= second_restart);
        assert_eq!(
            (sprite.width(), sprite.height()),
            (
                TileGrid::DEFAULT.sprite_edge(),
                TileGrid::DEFAULT.sprite_edge()
            )
        );
        assert_eq!(
            sprite.pixel(10, 10),
            [210_u8.wrapping_add(80), 210_u8.wrapping_add(40), 210, 255]
        );
        assert_eq!(views.lock().unwrap().last().unwrap().edge, 8192);

        // Edge tile on 300x602 page (where Pyramid::level(5) is 511x1024 vs scaled(1024) = 510x1024) never rejects.
        let narrow_job = book
            .job(
                1,
                Quality::Detail,
                None,
                DecodeUrgency::Visible,
                Limits::default(),
            )
            .unwrap();
        let narrow =
            (narrow_job.work.data)(Arc::new(AtomicBool::new(false)), Default::default()).unwrap();
        let edge_key = TileKey {
            level: 3,
            col: narrow.page.sprites.pyramid().level(3).cols - 1,
            row: narrow.page.sprites.pyramid().level(3).rows - 1,
        };
        let edge_sprite = narrow
            .page
            .sprites
            .decode_sprite(edge_key, &Arc::new(AtomicBool::new(false)))
            .unwrap();
        assert_eq!(edge_sprite.width(), TileGrid::DEFAULT.sprite_edge());

        // Cancelled tile returns Err immediately without invoking the worker.
        let before_views = views.lock().unwrap().len();
        assert!(
            detail
                .page
                .sprites
                .decode_sprite(zoom_key, &Arc::new(AtomicBool::new(true)))
                .is_err()
        );
        assert_eq!(views.lock().unwrap().len(), before_views);

        // Private thumbnails render under low_memory() limits and hit the cache on second run.
        let cache = crate::thumbnails::open_cache(dir.path(), Limits::low_memory()).unwrap();
        let thumbs = book.thumbnails(Some(Arc::clone(&cache)));
        let handle = book.order().request(2).unwrap().handle();
        let policy = ThumbnailPolicy::default();
        let job = thumbs
            .job(handle, policy, None, Limits::low_memory())
            .unwrap();
        assert!(job.work.bytes.total().unwrap() <= Limits::low_memory().prefetch);
        let first = (job.work.data)(Arc::new(AtomicBool::new(false))).unwrap();
        assert!(first.width() > 0 && first.height() > 0);
        let scaled_after_first = scaled.lock().unwrap().len();
        let job2 = thumbs
            .job(handle, policy, None, Limits::low_memory())
            .unwrap();
        let second = (job2.work.data)(Arc::new(AtomicBool::new(false))).unwrap();
        assert_eq!(
            (second.width(), second.height()),
            (first.width(), first.height())
        );
        assert_eq!(
            scaled.lock().unwrap().len(),
            scaled_after_first,
            "second thumbnail came from private cache"
        );

        // Dropping the book drops Document immediately; stale sprites fail cleanly rather than pinning the worker.
        let sprites = detail.page.sprites;
        // Cancelled jobs and tight thumbnail scratch budgets stay within scheduler limits.
        let cancelled_job = book
            .job(
                0,
                Quality::Preview,
                None,
                DecodeUrgency::Visible,
                Limits::default(),
            )
            .unwrap();
        assert!(
            (cancelled_job.work.data)(Arc::new(AtomicBool::new(true)), Default::default()).is_err()
        );
        let tight = Limits {
            scratch: 24 * MIB,
            ..Limits::default()
        };
        let tight_policy = ThumbnailPolicy::new(1024, 80);
        let tight_thumb = thumbs.job(handle, tight_policy, None, tight).unwrap();
        assert!(
            tight_thumb.work.bytes.scratch <= tight.scratch,
            "thumbnail scratch {} must fit tight limit {}",
            tight_thumb.work.bytes.scratch,
            tight.scratch
        );
        let uncached_handle = book.order().request(1).unwrap().handle();
        let cancelled_thumb = thumbs
            .job(uncached_handle, policy, None, Limits::low_memory())
            .unwrap();
        assert!((cancelled_thumb.work.data)(Arc::new(AtomicBool::new(true))).is_err());

        drop(book);
        assert!(
            sprites
                .decode_sprite(zoom_key, &Arc::new(AtomicBool::new(false)))
                .unwrap_err()
                .contains("closed")
        );
        assert!(unsupported_platform_error().contains("Linux"));

        // Edge-case helpers: power-of-two floor, ceiling clamp, extreme aspect binary search, frame validation.
        assert_eq!(largest_power_of_two_le(0), 1);
        assert_eq!(largest_power_of_two_le(1), 1);
        assert_eq!(largest_power_of_two_le(32_768), 32_768);
        let tiny_ceiling = PageGeometry {
            width: 595,
            height: 842,
            max_edge: 512,
        };
        let clamped_plan = PageRenderPlan::new(tiny_ceiling, DocumentOptions::default());
        assert_eq!(clamped_plan.ceiling_edge, 512);
        assert_eq!(clamped_plan.layout_size.1, 512);
        let extreme = PageGeometry {
            width: 1,
            height: u32::MAX,
            max_edge: u32::MAX,
        };
        assert!(
            max_edge_for_bytes(extreme, DETAIL_FRAME_BYTES)
                <= u32::try_from(DETAIL_FRAME_BYTES / 4).unwrap()
        );

        let bgra_frame = Frame {
            shape: FrameShape {
                width: 2,
                height: 2,
                format: PixelFormat::Bgra8,
                alpha: AlphaMode::Opaque,
            },
            pixels: vec![10, 20, 30, 0, 10, 20, 30, 0, 10, 20, 30, 0, 10, 20, 30, 0],
        };
        let converted = frame_to_bgra(bgra_frame.clone()).unwrap();
        assert_eq!(converted.pixel(0, 0), [10, 20, 30, 255]);
        let assembled = assemble_sprite(
            &bgra_frame,
            0,
            0,
            0,
            2,
            Region {
                x: 0,
                y: 0,
                width: 2,
                height: 2,
            },
        )
        .unwrap();
        assert_eq!(assembled.pixel(0, 0), [10, 20, 30, 255]);

        let zero_frame = Frame {
            shape: FrameShape {
                width: 0,
                height: 2,
                format: PixelFormat::Rgba8,
                alpha: AlphaMode::Opaque,
            },
            pixels: Vec::new(),
        };
        assert!(frame_to_bgra(zero_frame).is_err());
        let bad_fmt = Frame {
            shape: FrameShape {
                width: 1,
                height: 1,
                format: PixelFormat::Rgba16,
                alpha: AlphaMode::Opaque,
            },
            pixels: vec![0; 8],
        };
        assert!(frame_to_bgra(bad_fmt.clone()).is_err());
        assert!(
            assemble_sprite(
                &bad_fmt,
                0,
                0,
                0,
                2,
                Region {
                    x: 0,
                    y: 0,
                    width: 1,
                    height: 1,
                },
            )
            .is_err()
        );
        let short_frame = Frame {
            shape: FrameShape {
                width: 2,
                height: 2,
                format: PixelFormat::Rgba8,
                alpha: AlphaMode::Opaque,
            },
            pixels: vec![0; 4],
        };
        assert!(frame_to_bgra(short_frame.clone()).is_err());
        assert!(
            assemble_sprite(
                &short_frame,
                0,
                0,
                0,
                2,
                Region {
                    x: 0,
                    y: 0,
                    width: 2,
                    height: 2,
                },
            )
            .is_err()
        );
        assert!(
            assemble_sprite(
                &bgra_frame,
                0,
                0,
                0,
                2,
                Region {
                    x: 0,
                    y: 0,
                    width: 1,
                    height: 2,
                },
            )
            .is_err()
        );

        // Probe failures surface directly instead of "no provider recognises the source".
        struct FailingProbeProvider(ProviderInfo);
        impl FormatProvider for FailingProbeProvider {
            fn info(&self) -> &ProviderInfo {
                &self.0
            }
            fn probe(&mut self, _: &[u8], _: Option<&str>) -> Result<ProbeResult, ProviderError> {
                Err(ProviderError::WorkerGone)
            }
            fn open(&mut self, _: Box<dyn ByteSource>) -> Result<Box<dyn Session>, ProviderError> {
                Err(ProviderError::WorkerGone)
            }
        }
        let err = PdfBook::open_with(&path, options, |registry| {
            registry
                .register(Registration {
                    provider: Box::new(FailingProbeProvider(ProviderInfo {
                        id: "test.failing-pdf".into(),
                        version: "0.1.0".into(),
                        media: vec![MediaClass::Document],
                        extensions: vec!["pdf".into()],
                    })),
                    executor: Executor::Builtin,
                    priority: 0,
                })
                .map_err(|e| e.to_string())?;
            Ok(Box::new(|| Ok(false)))
        })
        .err()
        .expect("probe failure must error");
        assert!(
            err.contains("test.failing-pdf"),
            "probe failure should name provider instead of NoCandidate: {err}"
        );
    }

    #[test]
    fn pdf_thumbnails_are_rendered_again_by_another_provider_version() {
        let dir = tempfile::tempdir().unwrap();
        let path = write_sample_pdf(dir.path());
        let cache =
            crate::thumbnails::open_cache(&dir.path().join("thumbnails"), Limits::default())
                .unwrap();
        // The pages the provider at `version` scaled for the first page's
        // thumbnail.
        let renders = |version: &str| {
            let (mut provider, spy) = FakePdfProvider::new(vec![(595, 842)], 32_768, Vec::new());
            provider.info.version = version.into();
            let renderer = format!("{}@{version}", provider.info.id);
            let options = document_options(&PdfArchiveSettings::default(), None);
            let book = PdfBook::open_with(&path, options, |registry| {
                registry
                    .register(Registration {
                        provider: Box::new(provider),
                        executor: Executor::Builtin,
                        priority: 0,
                    })
                    .map_err(|e| e.to_string())?;
                Ok(Box::new(|| Ok(false)))
            })
            .unwrap();
            assert_eq!(*book.renderer(), *renderer);
            let page = book.order().request(0).unwrap().handle();
            let job = book
                .thumbnails(Some(Arc::clone(&cache)))
                .job(page, ThumbnailPolicy::default(), None, Limits::default())
                .unwrap();
            (job.work.data)(Arc::new(AtomicBool::new(false))).unwrap();
            spy.scaled.lock().unwrap().len()
        };
        assert!(renders("0.1.0") > 0);
        assert_eq!(renders("0.1.0"), 0, "the kept thumbnail is served");
        assert!(renders("0.2.0") > 0, "an upgraded provider renders again");
        assert_eq!(cache.stats().unwrap().entries, 1);
    }

    #[test]
    fn pdf_book_opens_in_reader_with_navigation_zoom_tiles_outline_and_settings() {
        use gpui_kit::{AppContext as _, Bounds, WindowBounds, WindowOptions, point, px, size};
        use lt_core::book_setting::{BookSetting, BookSettingPolicy};
        use lt_settings::native::NativeSettings;
        use lt_ui::reader::{ReaderOptions, ReaderView};

        let dir = tempfile::tempdir().unwrap();
        let path = write_sample_pdf(dir.path());
        let (provider, spy) = FakePdfProvider::new(
            vec![(595, 842), (612, 792), (595, 842)],
            32_768,
            vec![
                OutlineEntry {
                    title: "Cover".into(),
                    depth: 0,
                    page: Some(0),
                },
                OutlineEntry {
                    title: "Chapter 2".into(),
                    depth: 0,
                    page: Some(2),
                },
            ],
        );
        let FakePdfSpy { views, scaled, .. } = spy;
        let options = document_options(&PdfArchiveSettings::default(), None);
        let book = PdfBook::open_with(&path, options, |registry| {
            registry
                .register(Registration {
                    provider: Box::new(provider),
                    executor: Executor::Builtin,
                    priority: 0,
                })
                .map_err(|e| e.to_string())?;
            Ok(Box::new(|| Ok(false)))
        })
        .unwrap();

        // Reading memory records and resumes PDF pages by entry name and locator.
        let mut opened = crate::OpenedBook::Pdf(Box::new(book));
        assert_eq!(opened.name(0).as_deref(), Some("001.png"));
        let lib_path = dir.path().join("library.sqlite");
        let library = crate::remember::Library::open(&lib_path, true).unwrap();
        let shown = lt_ui::reader::Shown {
            index: 2,
            half: None,
            setting: &BookSetting::default(),
        };
        let reading = crate::remember::reading(&opened, &shown).unwrap();
        assert_eq!(reading.entry_name, "003.png");
        library.handle().record(reading);
        library.flush();
        let recalled = library
            .recall(
                opened
                    .locator(opened.order().request(0).unwrap().handle())
                    .unwrap()
                    .root
                    .path
                    .as_path(),
            )
            .unwrap();
        let resumed = crate::remember::start(
            &mut opened,
            Some(&recalled),
            &BookSettingPolicy::default(),
            &BookSetting::default(),
        )
        .unwrap();
        assert!(matches!(
            resumed,
            crate::remember::StartOutcome::Settled(Some(start)) if start.index == 2
        ));

        let count = std::num::NonZeroUsize::new(opened.count()).unwrap();
        let mut reader_book = crate::ReaderBook {
            book: opened,
            policy: lt_format_host::still::StillPolicy::default(),
            providers: crate::StillProviders::builtin(true),
            provider: Arc::from("test.fake-pdf"),
            initial: None,
            start: None,
            journal: None,
            position: std::sync::Arc::default(),
            thumbnails: None,
            title: None,
            pending: None,
            playlist: None,
        };
        assert_eq!(
            lt_ui::reader::ScheduledBook::sort(
                &mut reader_book,
                lt_core::book_setting::PageSortMode::FileName,
                0
            ),
            None
        );

        let mut app = gpui_kit::TestAppContext::single();
        let window = app.update(|cx| {
            gpui_kit::init(cx);
            lt_ui::window::open(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                        point(px(0.0), px(0.0)),
                        size(px(900.0), px(720.0)),
                    ))),
                    ..Default::default()
                },
                cx,
                |window, cx| {
                    cx.new(|cx| {
                        ReaderView::with_scheduled_loader(
                            "sample.pdf".into(),
                            ReaderOptions::default(),
                            Limits::default(),
                            move || Ok((count, reader_book)),
                            window,
                            cx,
                        )
                    })
                },
            )
            .unwrap()
        });
        let draw = |app: &mut gpui_kit::TestAppContext| {
            for _ in 0..3 {
                app.run_until_parked();
                app.update_window(window.into(), |_, window, cx| {
                    window.activate_window();
                    window.draw(cx).clear(cx);
                })
                .unwrap();
            }
        };
        draw(&mut app);

        let file_info = |app: &mut gpui_kit::TestAppContext| {
            app.read_window(&window, |view, cx| view.read(cx).file_info(cx))
                .unwrap()
        };

        // File Info reports the RenderSize-floored layout size (763x1080), not the 32768 ceiling,
        // and Detail refinement (2048px) completes through DecodeService without tripping the byte lease.
        let info = file_info(&mut app);
        assert_eq!(info.len(), 1);
        assert_eq!((info[0].width, info[0].height), (763, 1080));
        assert_eq!(info[0].name, "001.png");
        assert!(
            scaled.lock().unwrap().contains(&(0, 2048)),
            "A4 page must complete its 2048px Quality::Detail decode through DecodeService: {:?}",
            scaled.lock().unwrap()
        );
        assert!(
            views.lock().unwrap().is_empty(),
            "unzoomed A4 view must not fire View tiles: {:?}",
            views.lock().unwrap()
        );

        // Zooming in triggers crisp PageTarget::View tile renders past the 2048px base image.
        for _ in 0..8 {
            app.simulate_keystrokes(window.into(), "=");
            draw(&mut app);
        }
        let max_zoom_edge = views
            .lock()
            .unwrap()
            .iter()
            .map(|view| view.edge)
            .max()
            .unwrap_or(0);
        assert!(
            max_zoom_edge >= 4096,
            "zooming a PDF page in the reader must request high-DPI View tiles, saw max edge {max_zoom_edge}"
        );

        // A rotated view is composited on the CPU. Zoomed further, it asks the
        // worker for View tiles at the finer displayed size once it rests.
        views.lock().unwrap().clear();
        app.simulate_keystrokes(window.into(), "] = = = =");
        let rotated_edge = |views: &Mutex<Vec<PageView>>| {
            views
                .lock()
                .unwrap()
                .iter()
                .map(|view| view.edge)
                .max()
                .unwrap_or(0)
        };
        // The worker renders on its own threads, in real time.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while rotated_edge(&views) <= max_zoom_edge && std::time::Instant::now() < deadline {
            app.executor()
                .advance_clock(std::time::Duration::from_millis(50));
            draw(&mut app);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let rotated_edge = rotated_edge(&views);
        assert!(
            rotated_edge > max_zoom_edge,
            "a rotated zoomed PDF page must request View tiles at its displayed size, saw max edge {rotated_edge} after {max_zoom_edge}"
        );

        // Page navigation advances to 002.png (US Letter 612x792: >3 MiB preview + 1 MiB seed tile).
        app.simulate_keystrokes(window.into(), "pagedown");
        draw(&mut app);
        let after_turn = file_info(&mut app);
        assert_eq!(after_turn[0].name, "002.png");
        assert_eq!((after_turn[0].width, after_turn[0].height), (835, 1080));
        assert!(
            scaled.lock().unwrap().contains(&(1, 2048)),
            "US Letter page must pass preview and detail leases: {:?}",
            scaled.lock().unwrap()
        );

        // Page list shows the PDF outline and jumps to Chapter 2 (003.png).
        app.simulate_keystrokes(window.into(), "p right down enter");
        draw(&mut app);
        let after_outline = file_info(&mut app);
        assert_eq!(after_outline[0].name, "003.png");

        // Settings control PDF support: live SettingsModel toggle, adjacent-book listing,
        // SupportFileTypes, load dispatch, and folder-named-.pdf safety.
        let settings_path = dir.path().join("settings.toml");
        let mut settings = NativeSettings::default();
        lt_settings::native::SettingsFile::new(&settings_path)
            .save(&settings)
            .unwrap();
        let args = crate::arguments()
            .try_get_matches_from([
                "lt-app".as_ref(),
                "--settings".as_ref(),
                settings_path.as_os_str(),
                "sample.pdf".as_ref(),
            ])
            .unwrap();
        let enabled_launch = crate::ReaderLaunch::from_args(&args).unwrap();
        assert!(enabled_launch.supports(&path));
        // This metadata-only fixture must reach PDF dispatch even when no pack is installed.
        let error = enabled_launch.load(&path, None, None).err().unwrap();
        assert!(
            error.starts_with("Could not open PDF")
                || error.contains("the PDF pack")
                || error == unsupported_platform_error(),
            "{error}"
        );

        // Adjacent-book listing includes sibling PDFs while enabled, and skips them after a live
        // SettingsModel toggle of Archive.Pdf.IsEnabled to false.
        let peer_folder = dir.path().join("000_folder");
        std::fs::create_dir(&peer_folder).unwrap();
        let list_adjacent = |app: &mut gpui_kit::TestAppContext,
                             launch: crate::ReaderLaunch,
                             active: std::path::PathBuf| {
            let slot = Arc::new(Mutex::new(None));
            let writer = Arc::clone(&slot);
            app.background_executor
                .spawn(async move {
                    *writer.lock().unwrap() = Some(launch.listing(active).await);
                })
                .detach();
            app.run_until_parked();
            slot.lock().unwrap().take().unwrap().unwrap()
        };
        let enabled_adjacent = list_adjacent(&mut app, enabled_launch.clone(), peer_folder.clone());
        assert!(
            enabled_adjacent
                .books()
                .iter()
                .any(|entry| entry.name() == std::ffi::OsStr::new("sample.pdf")),
            "enabled PDF should appear in adjacent-book listing"
        );
        let live_disabled_launch = app.update(|cx| {
            let model = lt_ui::reader::settings::SettingsModel::install(settings.clone(), None, cx);
            let toggle = lt_settings::native::catalog::find("Archive.Pdf.IsEnabled").unwrap();
            model.update(cx, |model, cx| {
                model
                    .edit(
                        toggle,
                        lt_settings::native::catalog::SettingValue::Bool(false),
                        cx,
                    )
                    .unwrap();
            });
            enabled_launch.clone().edited(cx)
        });
        assert!(!live_disabled_launch.supports(&path));
        let disabled_adjacent = list_adjacent(&mut app, live_disabled_launch, peer_folder);
        assert!(
            disabled_adjacent
                .books()
                .iter()
                .all(|entry| entry.name() != std::ffi::OsStr::new("sample.pdf")),
            "disabled PDF must be excluded from adjacent-book listing"
        );

        settings.pdf.is_enabled = false;
        lt_settings::native::SettingsFile::new(&settings_path)
            .save(&settings)
            .unwrap();
        let disabled_launch = crate::ReaderLaunch::from_args(&args).unwrap();
        assert!(!disabled_launch.supports(&path));

        settings.pdf.is_enabled = true;
        settings.pdf.support_file_types = vec![".xpdf".into()];
        lt_settings::native::SettingsFile::new(&settings_path)
            .save(&settings)
            .unwrap();
        let custom_launch = crate::ReaderLaunch::from_args(&args).unwrap();
        assert!(!custom_launch.supports(&path));
        assert!(custom_launch.supports(&dir.path().join("scan.XPDF")));
        let folder_named_pdf = dir.path().join("chapters.pdf");
        std::fs::create_dir(&folder_named_pdf).unwrap();
        assert!(custom_launch.supports(&folder_named_pdf));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn pdf_pack_discovery_uses_the_override_or_reader_sibling() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("leafturn");
        let worker = dir.path().join("lt-pdf-worker");
        assert!(
            pack::program(None, Ok(exe.clone()))
                .unwrap_err()
                .contains("lt-pdf-worker")
        );
        std::fs::write(&worker, []).unwrap();
        assert_eq!(
            pack::program(None, Ok(exe)),
            Ok(worker.canonicalize().unwrap())
        );
        assert_eq!(
            pack::program(
                Some(worker.clone().into_os_string()),
                Ok(std::path::PathBuf::new())
            ),
            Ok(worker.canonicalize().unwrap())
        );
        assert!(pack::program(None, Err(std::io::Error::other("no exe"))).is_err());
        assert!(
            pack::shared_worker(
                &worker,
                Some(Path::new("/nonexistent/libpdfium.so")),
                Some(std::ffi::OsStr::new("hayro")),
            )
            .unwrap_err()
            .contains("Could not start the PDF pack")
        );
        assert!(unsupported_platform_error().contains("Linux"));
    }
}
