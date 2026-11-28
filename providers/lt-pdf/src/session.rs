//! One open document: geometry, rendering and the outline, within bounds.

use lt_format_api::{
    AlphaMode, DecodeModes, DecodeRequest, DecodeTarget, Description, FrameShape, FrameSink, Limit,
    MAX_OUTLINE_PAGE, OutlineEntry, OutlinePage, PageGeometry, PageView, PixelFormat,
    ProviderError, Region, Session, clamp_title,
};

use crate::backend::{BackendDocument, RenderJob};
use crate::config::PdfConfig;

/// Bytes of rows handed to the sink per call.
const WRITE_BATCH: usize = 256 << 10;

/// The size of a page that declares none, or an impossible one, in points.
const FALLBACK_POINTS: (f32, f32) = (595.0, 842.0);

/// How a page of `width` × `height` points renders: one point is one pixel
/// at source size, as in NeeView, shrunk to fit `max_edge` when larger.
#[must_use]
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "the value is rounded and clamped into 1..=max_edge before the cast"
)]
pub(crate) fn page_geometry(width: f32, height: f32, max_edge: u32) -> PageGeometry {
    let usable = |value: f32| value.is_finite() && value > 0.0;
    let (width, height) = if usable(width) && usable(height) {
        (width, height)
    } else {
        FALLBACK_POINTS
    };
    let (width, height) = (f64::from(width), f64::from(height));
    let ceiling = f64::from(max_edge.max(1));
    let fit = (ceiling / width.max(height)).min(1.0);
    let pixels = |side: f64| (side * fit).round().clamp(1.0, ceiling) as u32;
    PageGeometry {
        width: pixels(width),
        height: pixels(height),
        max_edge: max_edge.max(1),
    }
}

pub(crate) struct PdfSession {
    document: Box<dyn BackendDocument>,
    config: PdfConfig,
    pages: u32,
    geometry: Vec<Option<PageGeometry>>,
    outline: Option<Vec<OutlineEntry>>,
}

impl PdfSession {
    pub(crate) fn new(
        document: Box<dyn BackendDocument>,
        config: PdfConfig,
    ) -> Result<Self, ProviderError> {
        let pages = document.page_count();
        if pages == 0 {
            return Err(ProviderError::Corrupt("the document has no pages".into()));
        }
        if pages > config.max_pages {
            return Err(ProviderError::LimitExceeded(Limit::Entries));
        }
        let mut geometry = Vec::new();
        geometry
            .try_reserve_exact(pages as usize)
            .map_err(|_| ProviderError::LimitExceeded(Limit::Memory))?;
        geometry.resize(pages as usize, None);
        Ok(Self {
            document,
            config,
            pages,
            geometry,
            outline: None,
        })
    }

    fn geometry(&mut self, index: u32) -> Result<PageGeometry, ProviderError> {
        if index >= self.pages {
            return Err(ProviderError::OutputRejected(format!(
                "page {index} outside {} pages",
                self.pages
            )));
        }
        if let Some(Some(known)) = self.geometry.get(index as usize) {
            return Ok(*known);
        }
        let (width, height) = self.document.page_points(index)?;
        let found = page_geometry(width, height, self.config.max_edge);
        self.geometry[index as usize] = Some(found);
        Ok(found)
    }

    fn render(
        &mut self,
        index: u32,
        geometry: &PageGeometry,
        edge: u32,
        window: Region,
        sink: &mut dyn FrameSink,
    ) -> Result<(), ProviderError> {
        let page = geometry.scaled(edge);
        let inside = window.width >= 1
            && window.height >= 1
            && window
                .x
                .checked_add(window.width)
                .is_some_and(|right| right <= page.0)
            && window
                .y
                .checked_add(window.height)
                .is_some_and(|bottom| bottom <= page.1);
        if !inside {
            return Err(ProviderError::OutputRejected(format!(
                "window {window:?} outside the {}x{} page",
                page.0, page.1
            )));
        }
        let pixels = u64::from(window.width) * u64::from(window.height);
        if pixels > self.config.max_pixels {
            return Err(ProviderError::LimitExceeded(Limit::OutputBytes));
        }
        let shape = FrameShape {
            width: window.width,
            height: window.height,
            format: PixelFormat::Rgba8,
            alpha: AlphaMode::Opaque,
        };
        // Refuse an output over the host's budget before spending time on it.
        sink.reserve(shape)?;
        let job = RenderJob {
            index,
            page,
            window,
        };
        self.document
            .render(&job, &mut |rgba| write_rows(sink, shape, rgba))
    }

    fn outline_entries(&mut self) -> Result<&[OutlineEntry], ProviderError> {
        if self.outline.is_none() {
            let found = self.document.outline(&self.config)?;
            let depth = self.config.outline_depth();
            let entries = found
                .into_iter()
                .filter(|item| item.depth <= depth)
                .take(self.config.max_outline_entries as usize)
                .map(|item| OutlineEntry {
                    title: clamp_title(item.title),
                    depth: item.depth,
                    page: item.page.filter(|&page| page < self.pages),
                })
                .collect();
            self.outline = Some(entries);
        }
        Ok(self.outline.as_deref().unwrap_or_default())
    }
}

fn write_rows(
    sink: &mut dyn FrameSink,
    shape: FrameShape,
    rgba: &[u8],
) -> Result<(), ProviderError> {
    let row_bytes = shape
        .row_bytes()
        .and_then(|bytes| usize::try_from(bytes).ok())
        .ok_or(ProviderError::LimitExceeded(Limit::OutputBytes))?;
    if rgba.len() != row_bytes.saturating_mul(shape.height as usize) {
        return Err(ProviderError::Corrupt(format!(
            "the renderer produced {} bytes for a {}x{} window",
            rgba.len(),
            shape.width,
            shape.height
        )));
    }
    let batch_rows = (WRITE_BATCH / row_bytes).max(1);
    for (batch, rows) in rgba.chunks(batch_rows * row_bytes).enumerate() {
        let first = u32::try_from(batch * batch_rows)
            .map_err(|_| ProviderError::LimitExceeded(Limit::OutputBytes))?;
        sink.write_rows(first, rows)?;
    }
    sink.commit()
}

impl Session for PdfSession {
    fn describe(&mut self) -> Result<Description, ProviderError> {
        // A damaged first page must not hide the rest of the book.
        let first = self.geometry(0).unwrap_or_else(|_| {
            page_geometry(FALLBACK_POINTS.0, FALLBACK_POINTS.1, self.config.max_edge)
        });
        Ok(Description {
            width: first.width,
            height: first.height,
            format: PixelFormat::Rgba8,
            alpha: AlphaMode::Opaque,
            frames: Vec::new(),
            plays: lt_format_api::PlayCount::ONCE,
            page_count: self.pages,
            orientation: 0,
            icc_profile: None,
            color: lt_format_api::ColorInfo::default(),
            modes: DecodeModes {
                full: true,
                scaled: true,
                region: true,
            },
            vector: false,
            peak_working_set: u64::from(first.width)
                .saturating_mul(u64::from(first.height))
                .saturating_mul(8),
        })
    }

    fn page_geometry(&mut self, index: u32) -> Result<PageGeometry, ProviderError> {
        self.geometry(index)
    }

    fn decode(
        &mut self,
        request: &DecodeRequest,
        sink: &mut dyn FrameSink,
    ) -> Result<(), ProviderError> {
        let geometry = self.geometry(request.index)?;
        let whole = |edge| {
            let (width, height) = geometry.scaled(edge);
            (
                edge,
                Region {
                    x: 0,
                    y: 0,
                    width,
                    height,
                },
            )
        };
        let (edge, window) = match request.target {
            DecodeTarget::Full => whole(geometry.width.max(geometry.height)),
            DecodeTarget::Scaled(0) => {
                return Err(ProviderError::OutputRejected("scaled edge of 0".into()));
            }
            DecodeTarget::Scaled(edge) => whole(
                edge.min(geometry.max_edge)
                    .min(self.config.edge_for_pixels(geometry.width, geometry.height)),
            ),
            DecodeTarget::Region(region) => (geometry.width.max(geometry.height), region),
        };
        self.render(request.index, &geometry, edge, window, sink)
    }

    fn decode_view(
        &mut self,
        view: &PageView,
        sink: &mut dyn FrameSink,
    ) -> Result<(), ProviderError> {
        let geometry = self.geometry(view.index)?;
        if view.edge == 0 || view.edge > geometry.max_edge {
            return Err(ProviderError::OutputRejected(format!(
                "view edge {} outside 1..={}",
                view.edge, geometry.max_edge
            )));
        }
        self.render(view.index, &geometry, view.edge, view.window, sink)
    }

    fn outline(&mut self, cursor: u64, limit: u32) -> Result<OutlinePage, ProviderError> {
        if limit == 0 {
            return Err(ProviderError::OutputRejected(
                "an outline page of 0 entries".into(),
            ));
        }
        let take = limit.min(MAX_OUTLINE_PAGE) as usize;
        let all = self.outline_entries()?;
        let start = usize::try_from(cursor).map_or(all.len(), |at| at.min(all.len()));
        let end = start.saturating_add(take).min(all.len());
        Ok(OutlinePage {
            entries: all[start..end].to_vec(),
            next: (end < all.len() && end > start).then_some(end as u64),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn points_become_pixels_one_to_one_and_shrink_only_past_the_ceiling() {
        assert_eq!(
            page_geometry(595.0, 842.0, 32_768),
            PageGeometry {
                width: 595,
                height: 842,
                max_edge: 32_768
            }
        );
        assert_eq!(
            page_geometry(1.0e9, 5.0e8, 32_768),
            PageGeometry {
                width: 32_768,
                height: 16_384,
                max_edge: 32_768
            }
        );
        assert_eq!(page_geometry(0.2, 100_000.0, 1000).width, 1, "never zero");
    }

    #[test]
    fn impossible_sizes_become_a_blank_a4_page() {
        let a4 = page_geometry(595.0, 842.0, 4096);
        for (width, height) in [
            (f32::NAN, 10.0),
            (10.0, f32::INFINITY),
            (0.0, 0.0),
            (-5.0, 100.0),
            (f32::NEG_INFINITY, f32::NAN),
        ] {
            assert_eq!(page_geometry(width, height, 4096), a4, "{width}x{height}");
        }
    }
}
