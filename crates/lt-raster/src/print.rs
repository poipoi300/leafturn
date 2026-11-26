//! Print-page layout planning and raster payload rendering.
//!
//! Computes physical paper geometry (paper size, orientation, margins, DPI,
//! fit-to-paper) and renders pages onto an opaque white sheet through the
//! shared CPU compositor [`crate::compose::compose`], producing print-ready
//! PNG or self-contained single-page PDF 1.4 payloads.

use std::{fmt, io::Write as _, num::NonZeroUsize};

use lt_core::{
    geom::{Affine, Rect},
    view_transform::rotation,
};

use crate::{
    compose::{Composition, Filter, compose},
    export::{ExportError, ExportFormat, PixelEffect, encode_image},
    image::Bgra8Image,
};

/// Millimetres per inch.
const MM_PER_INCH: f64 = 25.4;

/// PDF points per inch.
const POINTS_PER_INCH: f64 = 72.0;

/// Minimum allowed print DPI.
pub const MIN_PRINT_DPI: u32 = 72;

/// Maximum allowed print DPI.
pub const MAX_PRINT_DPI: u32 = 1200;

/// Default print DPI.
pub const DEFAULT_PRINT_DPI: u32 = 300;

/// Maximum composited BGRA8 print sheet buffer size (256 MiB = 64 Mpx).
pub const MAX_PRINT_BYTES: usize = 256 * 1024 * 1024;

/// Standard or custom physical sheet dimensions.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum PaperSize {
    /// ISO A4 (`210 × 297 mm`).
    #[default]
    A4,
    /// US Letter (`215.9 × 279.4 mm`).
    Letter,
    /// US Legal (`215.9 × 355.6 mm`).
    Legal,
    /// ISO A3 (`297 × 420 mm`).
    A3,
    /// ISO A5 (`148 × 210 mm`).
    A5,
    /// Custom sheet dimensions in millimetres.
    CustomMm {
        /// Portrait width in millimetres.
        width_mm: f64,
        /// Portrait height in millimetres.
        height_mm: f64,
    },
}

impl PaperSize {
    /// Portrait dimensions `(width_mm, height_mm)` in millimetres.
    #[must_use]
    pub const fn portrait_mm(self) -> (f64, f64) {
        match self {
            Self::A4 => (210.0, 297.0),
            Self::Letter => (215.9, 279.4),
            Self::Legal => (215.9, 355.6),
            Self::A3 => (297.0, 420.0),
            Self::A5 => (148.0, 210.0),
            Self::CustomMm {
                width_mm,
                height_mm,
            } => (width_mm, height_mm),
        }
    }

    /// Standard IPP / CUPS media name when one exists.
    #[must_use]
    pub const fn ipp_media_name(self) -> Option<&'static str> {
        match self {
            Self::A4 => Some("iso_a4_210x297mm"),
            Self::Letter => Some("na_letter_8.5x11in"),
            Self::Legal => Some("na_legal_8.5x14in"),
            Self::A3 => Some("iso_a3_297x420mm"),
            Self::A5 => Some("iso_a5_148x210mm"),
            Self::CustomMm { .. } => None,
        }
    }
}

/// Requested sheet orientation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PrintOrientation {
    /// Upright sheet (`width <= height`).
    Portrait,
    /// Wide sheet (`width >= height`).
    Landscape,
    /// Pick landscape when the oriented content is wider than tall, else portrait.
    #[default]
    Auto,
}

/// Resolved concrete orientation after applying [`PrintOrientation::Auto`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResolvedOrientation {
    /// Upright sheet.
    Portrait,
    /// Wide sheet.
    Landscape,
}

/// Physical page margins in millimetres.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PrintMarginsMm {
    /// Top margin in millimetres.
    pub top: f64,
    /// Right margin in millimetres.
    pub right: f64,
    /// Bottom margin in millimetres.
    pub bottom: f64,
    /// Left margin in millimetres.
    pub left: f64,
}

impl Default for PrintMarginsMm {
    fn default() -> Self {
        Self::uniform(10.0)
    }
}

impl PrintMarginsMm {
    /// Equal margin on all four edges.
    #[must_use]
    pub const fn uniform(mm: f64) -> Self {
        Self {
            top: mm,
            right: mm,
            bottom: mm,
            left: mm,
        }
    }
}

/// How the page image scales into the printable area.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PrintFit {
    /// Scale uniformly to fit inside the printable area without cropping.
    #[default]
    FitToPrintableArea,
    /// Scale uniformly to cover the printable area, centring and cropping excess.
    FillPrintableArea,
    /// Keep 1 source pixel = 1 output pixel, centred in the printable area.
    ActualSize,
}

/// Layout and rasterisation parameters for printing one page.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PrintLayoutConfig {
    /// Sheet size.
    pub paper: PaperSize,
    /// Sheet orientation policy.
    pub orientation: PrintOrientation,
    /// Margins inside the sheet edges.
    pub margins: PrintMarginsMm,
    /// Target print resolution in dots per inch (`72..=1200`).
    pub dpi: u32,
    /// Fit mode inside the printable box.
    pub fit: PrintFit,
    /// Additional page rotation in clockwise degrees before fitting.
    pub page_rotation_degrees: f64,
    /// Mirror horizontally before rotation.
    pub flip_horizontal: bool,
    /// Mirror vertically before rotation.
    pub flip_vertical: bool,
    /// Reconstruction filter.
    pub filter: Filter,
}

impl Default for PrintLayoutConfig {
    fn default() -> Self {
        Self {
            paper: PaperSize::A4,
            orientation: PrintOrientation::Auto,
            margins: PrintMarginsMm::default(),
            dpi: DEFAULT_PRINT_DPI,
            fit: PrintFit::FitToPrintableArea,
            page_rotation_degrees: 0.0,
            flip_horizontal: false,
            flip_vertical: false,
            filter: Filter::Bilinear,
        }
    }
}

/// Computed sheet dimensions and transform for one print page.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PrintPagePlan {
    /// Resolved concrete sheet orientation.
    pub orientation: ResolvedOrientation,
    /// Sheet width in millimetres after orientation.
    pub sheet_width_mm: f64,
    /// Sheet height in millimetres after orientation.
    pub sheet_height_mm: f64,
    /// Raster width in pixels at the configured DPI.
    pub canvas_width_px: u32,
    /// Raster height in pixels at the configured DPI.
    pub canvas_height_px: u32,
    /// Printable box inside the canvas, in pixels.
    pub printable_rect_px: Rect,
    /// Placed content bounds inside the canvas, in pixels.
    pub content_rect_px: Rect,
    /// Output pixel to source pixel inverse transform for [`compose`].
    pub device_to_source: Affine,
}

/// A composited print-ready page on an opaque white sheet.
#[derive(Clone, Debug, PartialEq)]
pub struct RenderedPrintPage {
    /// Opaque BGRA8 pixels matching the shared CPU compositor output.
    pub image: Bgra8Image,
    /// Computed geometry for this sheet.
    pub plan: PrintPagePlan,
}

/// Why print layout or payload preparation failed.
#[derive(Debug)]
pub enum PrintRenderError {
    /// Source image has zero width or height.
    EmptyImage,
    /// Invalid paper size, margins, DPI, or transform.
    InvalidLayout(&'static str),
    /// Requested sheet size and DPI exceed [`MAX_PRINT_BYTES`].
    SheetTooLarge {
        /// Requested sheet width in pixels.
        width: u32,
        /// Requested sheet height in pixels.
        height: u32,
        /// Required BGRA8 bytes (`u64::MAX` on overflow).
        bytes: u64,
        /// Configured byte ceiling.
        limit: usize,
    },
    /// Image encoding failed while building the print payload.
    Encode(ExportError),
}

impl fmt::Display for PrintRenderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyImage => f.write_str("cannot print an empty image"),
            Self::InvalidLayout(reason) => write!(f, "invalid print layout: {reason}"),
            Self::SheetTooLarge {
                width,
                height,
                bytes,
                limit,
            } => write!(
                f,
                "print sheet {width}x{height} needs {bytes} bytes, over the {limit}-byte limit"
            ),
            Self::Encode(err) => write!(f, "print payload encoding failed: {err}"),
        }
    }
}

impl std::error::Error for PrintRenderError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Encode(err) => Some(err),
            _ => None,
        }
    }
}

/// Plans sheet pixels, printable bounds and compositor affine transform for a
/// `(source_width, source_height)` image.
///
/// # Errors
///
/// Fails on zero image size, out-of-range DPI, negative/oversized margins, or
/// non-finite dimensions.
pub fn plan_print_page(
    source_width: u32,
    source_height: u32,
    config: &PrintLayoutConfig,
) -> Result<PrintPagePlan, PrintRenderError> {
    if source_width == 0 || source_height == 0 {
        return Err(PrintRenderError::EmptyImage);
    }
    if !(MIN_PRINT_DPI..=MAX_PRINT_DPI).contains(&config.dpi) {
        return Err(PrintRenderError::InvalidLayout(
            "DPI must be between 72 and 1200",
        ));
    }
    if !config.page_rotation_degrees.is_finite() {
        return Err(PrintRenderError::InvalidLayout(
            "page rotation must be finite",
        ));
    }
    let (raw_w_mm, raw_h_mm) = config.paper.portrait_mm();
    if !raw_w_mm.is_finite() || !raw_h_mm.is_finite() || raw_w_mm <= 0.0 || raw_h_mm <= 0.0 {
        return Err(PrintRenderError::InvalidLayout(
            "paper dimensions must be finite and positive",
        ));
    }
    let m = config.margins;
    if ![m.top, m.right, m.bottom, m.left]
        .into_iter()
        .all(|v| v.is_finite() && v >= 0.0)
    {
        return Err(PrintRenderError::InvalidLayout(
            "margins must be finite and non-negative",
        ));
    }

    let sw = f64::from(source_width);
    let sh = f64::from(source_height);
    let sx = if config.flip_horizontal { -1.0 } else { 1.0 };
    let sy = if config.flip_vertical { -1.0 } else { 1.0 };
    let oriented_linear = Affine::scale(sx, sy).then(rotation(config.page_rotation_degrees));
    let centered_source = Affine::translate(-sw * 0.5, -sh * 0.5).then(oriented_linear);
    let oriented_bounds = centered_source.map_rect_bounds(&Rect::from_size(sw, sh));
    let content_w = oriented_bounds.width();
    let content_h = oriented_bounds.height();

    let orientation = match config.orientation {
        PrintOrientation::Portrait => ResolvedOrientation::Portrait,
        PrintOrientation::Landscape => ResolvedOrientation::Landscape,
        PrintOrientation::Auto => {
            if content_w > content_h {
                ResolvedOrientation::Landscape
            } else {
                ResolvedOrientation::Portrait
            }
        }
    };
    let (sheet_width_mm, sheet_height_mm) = match orientation {
        ResolvedOrientation::Portrait => (raw_w_mm.min(raw_h_mm), raw_w_mm.max(raw_h_mm)),
        ResolvedOrientation::Landscape => (raw_w_mm.max(raw_h_mm), raw_w_mm.min(raw_h_mm)),
    };

    let printable_w_mm = sheet_width_mm - m.left - m.right;
    let printable_h_mm = sheet_height_mm - m.top - m.bottom;
    if printable_w_mm <= 0.0 || printable_h_mm <= 0.0 {
        return Err(PrintRenderError::InvalidLayout(
            "margins leave no printable area on the sheet",
        ));
    }

    let px_per_mm = f64::from(config.dpi) / MM_PER_INCH;
    let canvas_width_px = mm_to_px(sheet_width_mm, px_per_mm)?;
    let canvas_height_px = mm_to_px(sheet_height_mm, px_per_mm)?;
    check_print_buffer_budget(canvas_width_px, canvas_height_px)?;

    let printable_rect_px = Rect::new(
        m.left * px_per_mm,
        m.top * px_per_mm,
        (sheet_width_mm - m.right) * px_per_mm,
        (sheet_height_mm - m.bottom) * px_per_mm,
    );

    let scale = match config.fit {
        PrintFit::FitToPrintableArea => {
            (printable_rect_px.width() / content_w).min(printable_rect_px.height() / content_h)
        }
        PrintFit::FillPrintableArea => {
            (printable_rect_px.width() / content_w).max(printable_rect_px.height() / content_h)
        }
        PrintFit::ActualSize => 1.0,
    };

    let center = printable_rect_px.center();
    let source_to_device = centered_source
        .then(Affine::scale(scale, scale))
        .then(Affine::translate(center.x, center.y));
    let device_to_source = source_to_device
        .invert()
        .ok_or(PrintRenderError::InvalidLayout(
            "print transform is not invertible",
        ))?;

    let content_rect_px = source_to_device.map_rect_bounds(&Rect::from_size(sw, sh));

    Ok(PrintPagePlan {
        orientation,
        sheet_width_mm,
        sheet_height_mm,
        canvas_width_px,
        canvas_height_px,
        printable_rect_px,
        content_rect_px,
        device_to_source,
    })
}

/// Renders `source` onto an opaque white print sheet via [`compose`], then
/// applies any active `effect`.
///
/// # Errors
///
/// Fails with [`PrintRenderError`] when layout parameters are invalid.
pub fn render_print_page(
    source: &Bgra8Image,
    config: &PrintLayoutConfig,
    effect: Option<&dyn PixelEffect>,
    threads: NonZeroUsize,
) -> Result<RenderedPrintPage, PrintRenderError> {
    let plan = plan_print_page(source.width(), source.height(), config)?;
    let white = [255, 255, 255, 255];
    let mut sheet = Bgra8Image::filled(plan.canvas_width_px, plan.canvas_height_px, white);
    let job = Composition {
        device_to_level: plan.device_to_source,
        filter: config.filter,
        background: white,
    };
    compose(&mut sheet, source, &job, threads);

    // Clip outside the printable box back to white so FillPrintableArea respects margins.
    clip_to_printable(&mut sheet, plan.printable_rect_px, white);

    if let Some(effect) = effect {
        effect.apply(&mut sheet);
    }
    Ok(RenderedPrintPage { image: sheet, plan })
}

impl RenderedPrintPage {
    /// Encodes the rendered print sheet as a lossless PNG payload.
    ///
    /// # Errors
    ///
    /// Fails if PNG encoding fails.
    pub fn to_png(&self) -> Result<Vec<u8>, PrintRenderError> {
        encode_image(&self.image, ExportFormat::Png, [255, 255, 255, 255])
            .map_err(PrintRenderError::Encode)
    }

    /// Encodes the rendered print sheet as a self-contained single-page PDF 1.4
    /// document whose `MediaBox` matches the physical sheet size in points.
    ///
    /// # Errors
    ///
    /// Fails if embedding the sheet raster fails.
    pub fn to_pdf(&self, jpeg_quality: u8) -> Result<Vec<u8>, PrintRenderError> {
        let jpeg = encode_image(
            &self.image,
            ExportFormat::jpeg(jpeg_quality.clamp(1, 100)),
            [255, 255, 255, 255],
        )
        .map_err(PrintRenderError::Encode)?;
        let width_pt = self.plan.sheet_width_mm * POINTS_PER_INCH / MM_PER_INCH;
        let height_pt = self.plan.sheet_height_mm * POINTS_PER_INCH / MM_PER_INCH;
        Ok(build_single_page_pdf(
            &jpeg,
            self.image.width(),
            self.image.height(),
            width_pt,
            height_pt,
        ))
    }
}

fn clip_to_printable(sheet: &mut Bgra8Image, printable: Rect, white: [u8; 4]) {
    let min_x = clamp_u32(printable.min.x.floor(), sheet.width());
    let min_y = clamp_u32(printable.min.y.floor(), sheet.height());
    let max_x = clamp_u32(printable.max.x.ceil(), sheet.width());
    let max_y = clamp_u32(printable.max.y.ceil(), sheet.height());
    let width = sheet.width();
    let height = sheet.height();
    for y in 0..height {
        if y < min_y || y >= max_y {
            for x in 0..width {
                sheet.set_pixel(x, y, white);
            }
            continue;
        }
        for x in 0..min_x {
            sheet.set_pixel(x, y, white);
        }
        for x in max_x..width {
            sheet.set_pixel(x, y, white);
        }
    }
}

fn clamp_u32(value: f64, max: u32) -> u32 {
    if value <= 0.0 {
        return 0;
    }
    if value >= f64::from(max) {
        return max;
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    {
        value as u32
    }
}

fn mm_to_px(mm: f64, px_per_mm: f64) -> Result<u32, PrintRenderError> {
    let raw = (mm * px_per_mm).round();
    if !raw.is_finite() || raw < 1.0 || raw > f64::from(u32::MAX) {
        return Err(PrintRenderError::InvalidLayout(
            "sheet pixel dimensions are out of range",
        ));
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    Ok(raw as u32)
}

fn check_print_buffer_budget(width: u32, height: u32) -> Result<(), PrintRenderError> {
    let bytes = u64::from(width)
        .checked_mul(u64::from(height))
        .and_then(|pixels| pixels.checked_mul(4))
        .unwrap_or(u64::MAX);
    if bytes > MAX_PRINT_BYTES as u64 {
        return Err(PrintRenderError::SheetTooLarge {
            width,
            height,
            bytes,
            limit: MAX_PRINT_BYTES,
        });
    }
    Ok(())
}

/// Builds a minimal standards-compliant PDF 1.4 containing one page with a
/// `/DCTDecode` RGB image XObject spanning the full `MediaBox`.
fn build_single_page_pdf(
    jpeg: &[u8],
    pixel_w: u32,
    pixel_h: u32,
    width_pt: f64,
    height_pt: f64,
) -> Vec<u8> {
    let mut pdf = Vec::with_capacity(jpeg.len() + 1024);
    pdf.extend_from_slice(b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n");

    let mut offsets = Vec::with_capacity(6);
    offsets.push(0usize);

    // 1: Catalog
    offsets.push(pdf.len());
    pdf.extend_from_slice(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");

    // 2: Pages
    offsets.push(pdf.len());
    pdf.extend_from_slice(b"2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n");

    // 3: Page
    offsets.push(pdf.len());
    let _ = write!(
        pdf,
        "3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {width_pt:.2} {height_pt:.2}] \
         /Resources << /XObject << /Im0 4 0 R >> >> /Contents 5 0 R >>\nendobj\n"
    );

    // 4: Image XObject (DCTDecode RGB)
    offsets.push(pdf.len());
    let _ = write!(
        pdf,
        "4 0 obj\n<< /Type /XObject /Subtype /Image /Width {pixel_w} /Height {pixel_h} \
         /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /DCTDecode /Length {} >>\nstream\n",
        jpeg.len()
    );
    pdf.extend_from_slice(jpeg);
    pdf.extend_from_slice(b"\nendstream\nendobj\n");

    // 5: Page content stream
    let content = format!("q {width_pt:.2} 0 0 {height_pt:.2} 0 0 cm /Im0 Do Q\n");
    offsets.push(pdf.len());
    let _ = write!(
        pdf,
        "5 0 obj\n<< /Length {} >>\nstream\n{content}endstream\nendobj\n",
        content.len()
    );

    // Cross-reference table
    let xref_offset = pdf.len();
    let _ = writeln!(pdf, "xref\n0 {}", offsets.len());
    pdf.extend_from_slice(b"0000000000 65535 f \n");
    for &offset in &offsets[1..] {
        let _ = writeln!(pdf, "{offset:010} 00000 n ");
    }
    let _ = write!(
        pdf,
        "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n",
        offsets.len()
    );
    pdf
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use image::codecs::png::PngDecoder;

    use super::*;

    #[test]
    fn auto_orientation_matches_content_aspect_and_respects_margins() {
        let wide = Bgra8Image::filled(200, 100, [20, 40, 200, 255]);
        let config = PrintLayoutConfig {
            paper: PaperSize::A4,
            orientation: PrintOrientation::Auto,
            margins: PrintMarginsMm::uniform(15.0),
            dpi: 72,
            ..PrintLayoutConfig::default()
        };
        let rendered = render_print_page(&wide, &config, None, NonZeroUsize::MIN).unwrap();
        assert_eq!(rendered.plan.orientation, ResolvedOrientation::Landscape);
        assert!(rendered.plan.canvas_width_px > rendered.plan.canvas_height_px);
        // Corner inside margin stays pure white paper.
        assert_eq!(rendered.image.pixel(0, 0), [255, 255, 255, 255]);
        // Center pixel holds the page colour.
        let cx = rendered.image.width() / 2;
        let cy = rendered.image.height() / 2;
        assert_eq!(rendered.image.pixel(cx, cy), [20, 40, 200, 255]);
    }

    #[test]
    fn rendered_print_page_encodes_valid_png_and_pdf_payloads() {
        let page = Bgra8Image::from_fn(40, 60, |x, y| {
            [
                u8::try_from((x * 6).min(255)).unwrap(),
                u8::try_from((y * 4).min(255)).unwrap(),
                180,
                255,
            ]
        });
        let config = PrintLayoutConfig {
            paper: PaperSize::Letter,
            orientation: PrintOrientation::Portrait,
            margins: PrintMarginsMm::uniform(12.7),
            dpi: 72,
            ..PrintLayoutConfig::default()
        };
        let rendered = render_print_page(&page, &config, None, NonZeroUsize::MIN).unwrap();
        assert_eq!(rendered.plan.orientation, ResolvedOrientation::Portrait);
        assert_eq!(
            (rendered.image.width(), rendered.image.height()),
            (612, 792)
        );

        let png = rendered.to_png().unwrap();
        let dec = PngDecoder::new(Cursor::new(&png)).unwrap();
        let decoded = image::DynamicImage::from_decoder(dec).unwrap().into_rgba8();
        assert_eq!(decoded.dimensions(), (612, 792));

        let pdf = rendered.to_pdf(90).unwrap();
        assert!(pdf.starts_with(b"%PDF-1.4\n"));
        assert!(pdf.ends_with(b"%%EOF\n"));
        let text = String::from_utf8_lossy(&pdf);
        assert!(text.contains("/MediaBox [0 0 612.00 792.00]"));
        assert!(text.contains("/Subtype /Image /Width 612 /Height 792"));
        assert!(text.contains("/Filter /DCTDecode"));
    }

    #[test]
    fn fill_fit_clips_content_strictly_to_printable_margins() {
        let square = Bgra8Image::filled(100, 100, [0, 0, 0, 255]);
        let config = PrintLayoutConfig {
            paper: PaperSize::A5,
            orientation: PrintOrientation::Portrait,
            margins: PrintMarginsMm::uniform(20.0),
            dpi: 72,
            fit: PrintFit::FillPrintableArea,
            ..PrintLayoutConfig::default()
        };
        let rendered = render_print_page(&square, &config, None, NonZeroUsize::MIN).unwrap();
        // Top/bottom/left/right margins remain white even though fill scale overshoots.
        assert_eq!(rendered.image.pixel(5, 5), [255, 255, 255, 255]);
        assert_eq!(
            rendered
                .image
                .pixel(rendered.image.width() - 5, rendered.image.height() - 5),
            [255, 255, 255, 255]
        );
        // Interior is black.
        assert_eq!(
            rendered
                .image
                .pixel(rendered.image.width() / 2, rendered.image.height() / 2),
            [0, 0, 0, 255]
        );
    }

    #[test]
    fn invalid_print_layouts_are_refused() {
        let img = Bgra8Image::filled(10, 10, [0; 4]);
        assert!(matches!(
            plan_print_page(0, 10, &PrintLayoutConfig::default()),
            Err(PrintRenderError::EmptyImage)
        ));
        assert!(matches!(
            plan_print_page(
                10,
                10,
                &PrintLayoutConfig {
                    dpi: 10,
                    ..PrintLayoutConfig::default()
                }
            ),
            Err(PrintRenderError::InvalidLayout(_))
        ));
        assert!(matches!(
            render_print_page(
                &img,
                &PrintLayoutConfig {
                    margins: PrintMarginsMm::uniform(500.0),
                    ..PrintLayoutConfig::default()
                },
                None,
                NonZeroUsize::MIN,
            ),
            Err(PrintRenderError::InvalidLayout(_))
        ));
        assert!(matches!(
            plan_print_page(
                10,
                10,
                &PrintLayoutConfig {
                    page_rotation_degrees: f64::INFINITY,
                    ..PrintLayoutConfig::default()
                }
            ),
            Err(PrintRenderError::InvalidLayout(_))
        ));
        assert!(matches!(
            plan_print_page(
                10,
                10,
                &PrintLayoutConfig {
                    paper: PaperSize::CustomMm {
                        width_mm: -10.0,
                        height_mm: 100.0,
                    },
                    ..PrintLayoutConfig::default()
                }
            ),
            Err(PrintRenderError::InvalidLayout(_))
        ));
        assert!(matches!(
            plan_print_page(
                10,
                10,
                &PrintLayoutConfig {
                    margins: PrintMarginsMm::uniform(-1.0),
                    ..PrintLayoutConfig::default()
                }
            ),
            Err(PrintRenderError::InvalidLayout(_))
        ));
    }

    #[test]
    fn paper_sizes_actual_size_effect_and_errors_work_cleanly() {
        for paper in [
            PaperSize::A4,
            PaperSize::Letter,
            PaperSize::Legal,
            PaperSize::A3,
            PaperSize::A5,
        ] {
            assert!(paper.ipp_media_name().is_some());
            let (w, h) = paper.portrait_mm();
            assert!(w > 0.0 && h > w);
        }
        let custom = PaperSize::CustomMm {
            width_mm: 100.0,
            height_mm: 150.0,
        };
        assert!(custom.ipp_media_name().is_none());

        let img = Bgra8Image::filled(20, 30, [10, 20, 30, 255]);
        let invert = |buf: &mut Bgra8Image| {
            for px in buf.as_bytes_mut().as_chunks_mut::<4>().0 {
                px[0] = 255 - px[0];
            }
        };
        let rendered = render_print_page(
            &img,
            &PrintLayoutConfig {
                paper: custom,
                orientation: PrintOrientation::Landscape,
                fit: PrintFit::ActualSize,
                dpi: 72,
                flip_horizontal: true,
                flip_vertical: true,
                ..PrintLayoutConfig::default()
            },
            Some(&invert),
            NonZeroUsize::MIN,
        )
        .unwrap();
        assert_eq!(rendered.plan.orientation, ResolvedOrientation::Landscape);
        assert_eq!(rendered.image.pixel(0, 0)[0], 0); // Inverted white margin.

        let errs = [
            PrintRenderError::EmptyImage,
            PrintRenderError::InvalidLayout("bad"),
            PrintRenderError::SheetTooLarge {
                width: 94_488,
                height: 94_488,
                bytes: 35_711_928_576,
                limit: MAX_PRINT_BYTES,
            },
            PrintRenderError::Encode(ExportError::EmptyImage),
        ];
        for err in &errs {
            assert!(!err.to_string().is_empty());
        }
        assert!(std::error::Error::source(&errs[3]).is_some());
        assert!(std::error::Error::source(&errs[0]).is_none());

        // Oversized custom sheet at 1200 DPI is rejected cleanly before allocation.
        let huge = render_print_page(
            &img,
            &PrintLayoutConfig {
                paper: PaperSize::CustomMm {
                    width_mm: 2000.0,
                    height_mm: 2000.0,
                },
                dpi: 1200,
                ..PrintLayoutConfig::default()
            },
            None,
            NonZeroUsize::MIN,
        )
        .unwrap_err();
        assert!(matches!(huge, PrintRenderError::SheetTooLarge { .. }));
    }
}
