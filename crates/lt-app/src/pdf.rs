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

use lt_catalog::thumbnails::{ThumbnailCache, ThumbnailId};
use lt_core::{
    locator::{DecodeMember, PageLocator, PageSelector, Resolution},
    page_order::{PageHandle, PageOrder},
    pyramid::{Pyramid, TileGrid, TileKey},
};
use lt_format_api::{ColorInfo, Frame, PageGeometry, ProviderError, Region};
use lt_format_host::{
    document::{
        Document, DocumentBook, DocumentListing, DocumentMetadata, DocumentOptions, PageTarget,
    },
    registry::Registry,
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
/// Poll step while waiting for a killed worker to finish its restart backoff.
const RESTART_POLL: Duration = Duration::from_millis(25);
/// Maximum wait before retrying once after `ProviderError::WorkerGone`.
const RESTART_WAIT: Duration = Duration::from_millis(250);

static NEXT_OPEN_ID: AtomicU64 = AtomicU64::new(1);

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
    document: Arc<Mutex<Document>>,
    meta: DocumentMetadata,
    options: DocumentOptions,
    provider_key: Arc<str>,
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
        register: impl FnOnce(&mut Registry) -> Result<(), String>,
    ) -> Result<Self, String> {
        let mut documents = Registry::default();
        register(&mut documents)?;
        let book = DocumentBook::open(path, &mut documents, options)
            .map_err(|error| format!("Could not open PDF — {error}"))?;
        let (document, meta) = book.split();
        let open_id = NEXT_OPEN_ID.fetch_add(1, Ordering::Relaxed);
        let provider_key: Arc<str> = format!(
            "{}@{:?}:{:?}:#{open_id}",
            meta.provider(),
            options.render_size,
            options.maximum_size
        )
        .into();
        Ok(Self {
            document: Arc::new(Mutex::new(document)),
            meta,
            options,
            provider_key,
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

    pub(crate) fn thumbnails(
        &self,
        cache: Option<Arc<ThumbnailCache>>,
    ) -> Arc<dyn ThumbnailSource> {
        Arc::new(PdfThumbnails {
            document: Arc::downgrade(&self.document),
            meta: self.meta.clone(),
            provider_key: Arc::clone(&self.provider_key),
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
        let output = match quality {
            Quality::Preview => (4 * MIB).min(limits.decoded),
            Quality::Detail => detail
                .map_or(DETAIL_FRAME_BYTES, |hint| hint.peak_output)
                .min(limits.decoded),
        };
        let scratch = PDF_SCRATCH_CREDIT.min(limits.scratch);
        let input = PDF_INPUT_CREDIT.min(limits.input);
        let mut service = DefaultHasher::new();
        self.meta.provider().hash(&mut service);
        quality.hash(&mut service);
        let [a, b, c, d, ..] = service.finish().to_le_bytes();
        let service = u32::from_le_bytes([a, b, c, d]);

        let document = Arc::downgrade(&self.document);
        let options = self.options;
        let data = Arc::new(move |cancelled: Arc<AtomicBool>| {
            if cancelled.load(Ordering::Relaxed) {
                return Err(DecodeFailure::Page("cancelled".into()));
            }
            let geometry = geometry_with_restart_retry(&document, page_index, &cancelled)
                .map_err(DecodeFailure::Page)?;
            let plan = PageRenderPlan::new(geometry, options);
            let target_edge = match quality {
                Quality::Preview => plan.preview_edge,
                Quality::Detail => plan.detail_edge,
            };
            let frame = render_with_restart_retry(
                &document,
                page_index,
                PageTarget::Fit(target_edge),
                &cancelled,
            )
            .map_err(DecodeFailure::Page)?;
            let base = rgba_frame_to_bgra(frame)?;
            let bytes = base.as_bytes().len() as u64;
            let detail_hint = (quality == Quality::Preview && plan.detail_edge > plan.preview_edge)
                .then(|| {
                    let (dw, dh) = geometry.scaled(plan.detail_edge);
                    let detail_bytes = u64::from(dw) * u64::from(dh) * 4;
                    DetailHint {
                        input,
                        oriented_size: plan.layout_size,
                        frame_bytes: detail_bytes,
                        peak_output: detail_bytes,
                        scratch,
                    }
                });
            let sprites = DocumentSprites::new(
                document.clone(),
                page_index,
                geometry,
                plan.layout_size,
                plan.ceiling_edge,
                base,
                volume,
            );
            Ok(DecodeOutput {
                page: LoadedPage {
                    name: name.clone(),
                    pixel_aspect: 1.0,
                    sprites: Arc::new(sprites),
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
    let long = u64::from(geometry.width.max(geometry.height)).max(1);
    let short = u64::from(geometry.width.min(geometry.height)).max(1);
    let squared = max_pixels.saturating_mul(long) / short;
    let mut edge = squared
        .isqrt()
        .min(u64::from(geometry.max_edge.max(1)))
        .max(1);
    while edge > 1 {
        let candidate = u32::try_from(edge).unwrap_or(u32::MAX);
        let (w, h) = geometry.scaled(candidate);
        if u64::from(w) * u64::from(h) <= max_pixels {
            break;
        }
        edge -= 1;
    }
    u32::try_from(edge).unwrap_or(u32::MAX)
}

/// Converts an RGBA8 worker [`Frame`] into a [`Bgra8Image`].
fn rgba_frame_to_bgra(frame: Frame) -> Result<Bgra8Image, DecodeFailure> {
    let (width, height) = (frame.shape.width, frame.shape.height);
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or_else(|| DecodeFailure::Page("frame size overflow".into()))?;
    if frame.pixels.len() != expected {
        return Err(DecodeFailure::Page("frame pixel length mismatch".into()));
    }
    let mut bgra = frame.pixels;
    for px in bgra.as_chunks_mut::<4>().0 {
        px.swap(0, 2);
        px[3] = 255;
    }
    Ok(Bgra8Image::from_raw(width, height, bgra))
}

/// Lazy zoom-responsive pyramid backed by a confined PDF document worker.
struct DocumentSprites {
    document: Weak<Mutex<Document>>,
    page_index: u32,
    geometry: PageGeometry,
    layout_size: (u32, u32),
    pyramid: Pyramid,
    base: Bgra8Image,
    read: TileRead,
}

impl DocumentSprites {
    fn new(
        document: Weak<Mutex<Document>>,
        page_index: u32,
        geometry: PageGeometry,
        layout_size: (u32, u32),
        ceiling_edge: u32,
        base: Bgra8Image,
        volume: u64,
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
        }
    }

    fn preview_covers(&self, key: TileKey) -> bool {
        if key.level == self.pyramid.top_level() {
            return true;
        }
        let level = self.pyramid.level(key.level);
        level.width <= self.base.width() && level.height <= self.base.height()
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
        if cancelled.load(Ordering::Relaxed) {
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

/// Copies an RGBA8 `window` frame into a gutter-padded `sprite_edge²` BGRA8
/// sprite, replicating the nearest edge pixel outside `[x0..x1) × [y0..y1)`.
fn assemble_sprite(
    frame: &Frame,
    tile_x: u32,
    tile_y: u32,
    gutter: u32,
    sprite_edge: u32,
    window: Region,
) -> Result<Bgra8Image, String> {
    if frame.shape.width != window.width || frame.shape.height != window.height {
        return Err(format!(
            "PDF view frame {}x{} did not match requested {}x{}",
            frame.shape.width, frame.shape.height, window.width, window.height
        ));
    }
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
            out[dst] = frame.pixels[src + 2];
            out[dst + 1] = frame.pixels[src + 1];
            out[dst + 2] = frame.pixels[src];
            out[dst + 3] = 255;
        }
    }
    Ok(Bgra8Image::from_raw(sprite_edge, sprite_edge, out))
}

/// Private thumbnails for PDF pages (filmstrip and page-slider preview).
struct PdfThumbnails {
    document: Weak<Mutex<Document>>,
    meta: DocumentMetadata,
    provider_key: Arc<str>,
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
        let scratch = (2 * MIB).min(limits.scratch).min(
            limits
                .prefetch
                .saturating_sub(input + output + scale.scratch + scale.output),
        );
        let source = Source::<()>::Decode(DecodeCost {
            input,
            scratch,
            output,
        });

        let document = self.document.clone();
        let stored = self.cache.clone().and_then(|cache| {
            let locator = self.meta.locator(page)?;
            Some((cache, ThumbnailId::of(&locator, policy.generation())))
        });
        let data: ThumbnailWork = Arc::new(move |cancelled: Arc<AtomicBool>| {
            if let Some((cache, id)) = &stored
                && let Some(image) = crate::thumbnails::recall(cache, id)
            {
                return Ok(image);
            }
            if cancelled.load(Ordering::Relaxed) {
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

/// Calls `op` on the locked [`Document`], retrying once after a short backoff
/// if the worker died and is restarting (`ProviderError::WorkerGone`).
fn call_with_restart_retry<T>(
    document: &Weak<Mutex<Document>>,
    cancelled: &Arc<AtomicBool>,
    mut op: impl FnMut(&mut Document) -> Result<T, ProviderError>,
) -> Result<T, String> {
    for attempt in 0..2 {
        if cancelled.load(Ordering::Relaxed) {
            return Err("cancelled".into());
        }
        let result = {
            let Some(doc) = document.upgrade() else {
                return Err("The PDF document was closed".into());
            };
            let mut guard = doc
                .lock()
                .expect("PDF document lock is never held across a panic");
            op(&mut guard)
        };
        match result {
            Ok(value) => return Ok(value),
            Err(ProviderError::WorkerGone) if attempt == 0 => {
                let mut waited = Duration::ZERO;
                while waited < RESTART_WAIT {
                    if cancelled.load(Ordering::Relaxed) {
                        return Err("cancelled".into());
                    }
                    std::thread::sleep(RESTART_POLL);
                    waited += RESTART_POLL;
                }
            }
            Err(error) => return Err(error.to_string()),
        }
    }
    unreachable!("loop returns on attempt 1")
}

fn geometry_with_restart_retry(
    document: &Weak<Mutex<Document>>,
    page_index: u32,
    cancelled: &Arc<AtomicBool>,
) -> Result<PageGeometry, String> {
    call_with_restart_retry(document, cancelled, |doc| doc.geometry(page_index))
}

fn render_with_restart_retry(
    document: &Weak<Mutex<Document>>,
    page_index: u32,
    target: PageTarget,
    cancelled: &Arc<AtomicBool>,
) -> Result<Frame, String> {
    call_with_restart_retry(document, cancelled, |doc| doc.render(page_index, target))
}

#[cfg(not(target_os = "linux"))]
mod pack {
    use lt_format_host::registry::Registry;

    pub(super) fn register(_documents: &mut Registry) -> Result<(), String> {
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

    static SHARED: Mutex<Option<(PathBuf, Option<PathBuf>, WorkerProvider)>> = Mutex::new(None);

    pub(super) fn register(documents: &mut Registry) -> Result<(), String> {
        let program = program(
            std::env::var_os("LEAFTURN_PDF_WORKER"),
            std::env::current_exe(),
        )?;
        let library = std::env::var_os("LT_PDFIUM_LIBRARY").map(PathBuf::from);
        let worker = shared_worker(&program, library.as_deref())?;
        documents
            .register(Registration {
                provider: Box::new(worker),
                executor: Executor::Worker,
                priority: 0,
            })
            .map_err(|error| error.to_string())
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
    ) -> Result<WorkerProvider, String> {
        let mut cache = SHARED
            .lock()
            .expect("PDF worker cache lock is never held across a panic");
        if let Some((cached_path, cached_lib, worker)) = cache.as_ref()
            && cached_path == program
            && cached_lib.as_deref() == library
        {
            return Ok(worker.clone());
        }
        let mut spec = WorkerSpec::new(program.to_owned());
        spec.arena_bytes = WORKER_ARENA_BYTES;
        if let Some(library) = library {
            spec.env.push(("LT_PDFIUM_LIBRARY".into(), library.into()));
        }
        let worker = WorkerProvider::start(spec).map_err(|error| {
            format!(
                "Could not start the PDF pack at {} — {error}",
                program.display()
            )
        })?;
        *cache = Some((
            program.to_owned(),
            library.map(Path::to_owned),
            worker.clone(),
        ));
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
        ) -> (
            Self,
            Arc<Mutex<Vec<PageView>>>,
            Arc<Mutex<Vec<(u32, u32)>>>,
            Arc<AtomicUsize>,
        ) {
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
                views,
                scaled,
                gone,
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
                page_count: u32::try_from(self.pages.len()).unwrap(),
                orientation: 0,
                icc_profile: None,
                color: ColorInfo::default(),
                modes: DecodeModes {
                    full: true,
                    scaled: true,
                    region: true,
                },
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
        let (provider, views, scaled, gone) = FakePdfProvider::new(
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
        let options = document_options(&PdfArchiveSettings::default(), None);
        let book = PdfBook::open_with(&path, options, |registry| {
            registry
                .register(Registration {
                    provider: Box::new(provider),
                    executor: Executor::Builtin,
                    priority: 0,
                })
                .map_err(|e| e.to_string())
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
        let preview = (preview_job.work.data)(Arc::new(AtomicBool::new(false))).unwrap();
        assert_eq!(preview.display_size, (763.0, 1080.0));
        assert_eq!(preview.page.sprites.layout_size(), Some((763, 1080)));
        let hint = preview.detail.expect("preview asks for 2048px base detail");
        assert_eq!(hint.oriented_size, (763, 1080));

        // Detail renders ONE whole-page base image; coarse levels cover without calling decode_view.
        let detail_job = book
            .job(
                0,
                Quality::Detail,
                Some(hint),
                DecodeUrgency::Visible,
                Limits::low_memory(),
            )
            .unwrap();
        let detail = (detail_job.work.data)(Arc::new(AtomicBool::new(false))).unwrap();
        assert!(detail.detail.is_none());
        let pyramid = detail.page.sprites.pyramid();
        assert_eq!(pyramid.height(), 32_768);
        let top = TileKey {
            level: pyramid.top_level(),
            col: 0,
            row: 0,
        };
        assert!(detail.page.sprites.tile_read(top).is_none());
        let _ = detail
            .page
            .sprites
            .decode_sprite(top, &Arc::new(AtomicBool::new(false)))
            .unwrap();
        assert!(views.lock().unwrap().is_empty());

        // Zooming into Level 2 (8192px) triggers PageTarget::View, and retries cleanly after WorkerGone.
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
                Quality::Preview,
                None,
                DecodeUrgency::Visible,
                Limits::default(),
            )
            .unwrap();
        let narrow = (narrow_job.work.data)(Arc::new(AtomicBool::new(false))).unwrap();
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
        drop(book);
        assert!(
            sprites
                .decode_sprite(zoom_key, &Arc::new(AtomicBool::new(false)))
                .unwrap_err()
                .contains("closed")
        );
        assert!(unsupported_platform_error().contains("Linux"));
    }

    #[test]
    fn pdf_book_opens_in_reader_with_navigation_zoom_tiles_outline_and_settings() {
        use gpui_kit::{AppContext as _, Bounds, WindowBounds, WindowOptions, point, px, size};
        use lt_core::book_setting::{BookSetting, BookSettingPolicy};
        use lt_settings::native::NativeSettings;
        use lt_ui::reader::{ReaderOptions, ReaderView};

        let dir = tempfile::tempdir().unwrap();
        let path = write_sample_pdf(dir.path());
        let (provider, views, _, _) = FakePdfProvider::new(
            vec![(595, 842), (842, 595), (595, 842)],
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
        let options = document_options(&PdfArchiveSettings::default(), None);
        let book = PdfBook::open_with(&path, options, |registry| {
            registry
                .register(Registration {
                    provider: Box::new(provider),
                    executor: Executor::Builtin,
                    priority: 0,
                })
                .map_err(|e| e.to_string())
        })
        .unwrap();

        // Reading memory records and resumes PDF pages by entry name and locator.
        let mut opened = crate::OpenedBook::Pdf(Box::new(book));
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
        assert_eq!(resumed.map(|s| s.index), Some(2));

        let count = std::num::NonZeroUsize::new(opened.count()).unwrap();
        let reader_book = crate::ReaderBook {
            book: opened,
            policy: lt_format_host::still::StillPolicy::default(),
            provider: Arc::from("test.fake-pdf"),
            initial: None,
            start: None,
            journal: None,
            position: std::sync::Arc::default(),
            thumbnails: None,
            title: None,
        };

        let mut app = gpui_kit::TestAppContext::single();
        let window = app.update(|cx| {
            gpui_kit::init(cx);
            cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                        point(px(0.0), px(0.0)),
                        size(px(900.0), px(720.0)),
                    ))),
                    ..Default::default()
                },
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

        // File Info reports the RenderSize-floored layout size (763x1080), not the 32768 ceiling.
        let info = file_info(&mut app);
        assert_eq!(info.len(), 1);
        assert_eq!((info[0].width, info[0].height), (763, 1080));
        assert_eq!(info[0].name, "001.png");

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

        // Page navigation advances to 002.png.
        app.simulate_keystrokes(window.into(), "pagedown");
        draw(&mut app);
        let after_turn = file_info(&mut app);
        assert_eq!(after_turn[0].name, "002.png");

        // Page list shows the PDF outline and jumps to Chapter 2 (003.png).
        app.simulate_keystrokes(window.into(), "p right down enter");
        draw(&mut app);
        let after_outline = file_info(&mut app);
        assert_eq!(after_outline[0].name, "003.png");

        // Settings control PDF support: IsEnabled, SupportFileTypes, and folder-named-.pdf safety.
        let settings_path = dir.path().join("settings.toml");
        let mut settings = NativeSettings::default();
        settings.pdf.is_enabled = false;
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
            pack::shared_worker(&worker, Some(Path::new("/nonexistent/libpdfium.so")))
                .unwrap_err()
                .contains("Could not start the PDF pack")
        );
        assert!(unsupported_platform_error().contains("Linux"));
    }
}
