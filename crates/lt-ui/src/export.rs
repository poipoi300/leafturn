//! Reader-side façade for page image export, OS printing and external apps.
//!
//! Bridges `lt-raster::{export, print}` and `lt-platform::{print, external_app}`
//! so reader commands can export composited pages, submit print jobs through
//! any [`PrintBackend`], and launch external applications on local or
//! archive-backed pages without touching a shell.

use std::{
    fmt,
    num::NonZeroUsize,
    path::{Path, PathBuf},
};

use lt_core::view_transform::{FlipAxis, ViewTransform};
use lt_platform::{
    external_app::{
        ExternalAppError, ExternalAppRule, ExtractedTempFile, LaunchContext, LaunchRunner,
        ResolvedLaunch, launch_archive_page,
    },
    print::{
        PrintBackend, PrintDocumentFormat, PrintError, PrintJobOrientation, PrintJobRequest,
        PrintReceipt,
    },
};
use lt_raster::{
    compose::Filter,
    export::{
        ExportError, ExportFormat, ExportNameContext, ExportOptions, ExportTemplate,
        ExportTransform, ExportedImage, PixelEffect, encode_image, export_bgra_to_dir,
        write_selected_file_atomic,
    },
    image::Bgra8Image,
    print::{PrintLayoutConfig, PrintRenderError, ResolvedOrientation, render_print_page},
};

/// Builds an [`ExportTransform`] mirroring the reader's active view transform.
#[must_use]
pub fn export_transform_from_view(
    view: ViewTransform,
    automatic_angle: f64,
    filter: Filter,
    background: [u8; 4],
) -> ExportTransform {
    ExportTransform {
        rotation_degrees: automatic_angle + view.angle(),
        flip_horizontal: view.flipped(FlipAxis::Horizontal),
        flip_vertical: view.flipped(FlipAxis::Vertical),
        scale: 1.0,
        filter,
        background,
    }
}

/// Exports `page` into `directory` using the reader's export options, filename
/// template and optional active pixel effect.
///
/// # Errors
///
/// Returns any rendering, template, encoding or atomic-write [`ExportError`].
pub fn export_reader_page(
    page: &Bgra8Image,
    directory: &Path,
    template: &ExportTemplate,
    name_ctx: &ExportNameContext<'_>,
    options: &ExportOptions,
    effect: Option<&dyn PixelEffect>,
) -> Result<(PathBuf, ExportedImage), ExportError> {
    export_bgra_to_dir(page, directory, template, name_ctx, options, effect)
}

/// Encodes a composited reader image and saves it to the path the user
/// confirmed in the file picker.
pub(crate) fn save_reader_image(
    pixels: &Bgra8Image,
    path: PathBuf,
    format: ExportFormat,
) -> Result<PathBuf, ExportError> {
    let bytes = encode_image(pixels, format, [0; 4])?;
    write_selected_file_atomic(path, &bytes)
}

/// Why printing a reader page failed.
#[derive(Debug)]
pub enum ReaderPrintError {
    /// Rendering or encoding the print sheet failed.
    Render(PrintRenderError),
    /// Submitting the print job to the OS backend failed.
    Dispatch(PrintError),
}

impl fmt::Display for ReaderPrintError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Render(err) => err.fmt(f),
            Self::Dispatch(err) => err.fmt(f),
        }
    }
}

impl std::error::Error for ReaderPrintError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Render(err) => Some(err),
            Self::Dispatch(err) => Some(err),
        }
    }
}

/// High-level request to print one reader page through the shared compositor.
#[derive(Clone, Debug)]
pub struct ReaderPrintOptions {
    /// Spooler job title.
    pub title: String,
    /// Optional printer queue name.
    pub printer: Option<String>,
    /// Number of copies (`1..=999`).
    pub copies: u16,
    /// Sheet layout and rasterisation configuration.
    pub layout: PrintLayoutConfig,
    /// Document encoding submitted to the OS print backend.
    pub format: PrintDocumentFormat,
    /// JPEG quality used when `format == PrintDocumentFormat::Pdf`.
    pub pdf_jpeg_quality: u8,
    /// Worker thread count for CPU composition.
    pub threads: NonZeroUsize,
}

impl Default for ReaderPrintOptions {
    fn default() -> Self {
        Self {
            title: "Leafturn".to_owned(),
            printer: None,
            copies: 1,
            layout: PrintLayoutConfig::default(),
            format: PrintDocumentFormat::Pdf,
            pdf_jpeg_quality: 90,
            threads: NonZeroUsize::MIN,
        }
    }
}

/// Renders `page` through the shared CPU compositor and submits the print job
/// to `backend`.
///
/// # Errors
///
/// Returns [`ReaderPrintError::Render`] or [`ReaderPrintError::Dispatch`].
pub fn print_reader_page(
    page: &Bgra8Image,
    options: &ReaderPrintOptions,
    effect: Option<&dyn PixelEffect>,
    backend: &impl PrintBackend,
) -> Result<PrintReceipt, ReaderPrintError> {
    let rendered = render_print_page(page, &options.layout, effect, options.threads)
        .map_err(ReaderPrintError::Render)?;
    let payload = match options.format {
        PrintDocumentFormat::Pdf => rendered
            .to_pdf(options.pdf_jpeg_quality)
            .map_err(ReaderPrintError::Render)?,
        PrintDocumentFormat::Png => rendered.to_png().map_err(ReaderPrintError::Render)?,
    };
    let orientation = match rendered.plan.orientation {
        ResolvedOrientation::Portrait => PrintJobOrientation::Portrait,
        ResolvedOrientation::Landscape => PrintJobOrientation::Landscape,
    };
    let request = PrintJobRequest {
        title: options.title.clone(),
        printer: options.printer.clone(),
        copies: options.copies,
        orientation,
        media: options.layout.paper.ipp_media_name().map(ToOwned::to_owned),
        format: options.format,
        payload,
    };
    backend.submit(&request).map_err(ReaderPrintError::Dispatch)
}

/// Where a reader page's backing file lives when launching an external app.
#[derive(Clone, Debug)]
pub enum ExternalPageSource<'a> {
    /// A direct filesystem file on disk.
    LocalFile {
        /// Path to the existing page file.
        path: &'a Path,
        /// Book display name.
        book: &'a str,
        /// Page display name.
        page: &'a str,
    },
    /// A page stored inside an archive that must be safely extracted first.
    ArchiveMember {
        /// Archive member ordinal.
        ordinal: u64,
        /// Member name inside the archive.
        member_name: &'a str,
        /// Book display name.
        book: &'a str,
        /// Uncompressed member bytes.
        bytes: &'a [u8],
    },
}

/// Result of launching an external application on a reader page.
#[derive(Debug)]
pub struct ExternalLaunchOutcome {
    /// Exact direct-exec launch plan invoked.
    pub resolved: ResolvedLaunch,
    /// Spawned PID when available.
    pub pid: Option<u32>,
    /// Temp-extraction lifetime guard when launched from an archive member.
    pub extracted: Option<ExtractedTempFile>,
}

/// Launches `rule` on `source` via `runner`, safely extracting archive-backed
/// pages into a private read-only temp directory when needed.
///
/// # Errors
///
/// Returns any [`ExternalAppError`] from rule resolution, extraction or launch.
pub fn launch_external_app_for_page(
    rule: &ExternalAppRule,
    source: ExternalPageSource<'_>,
    runner: &impl LaunchRunner,
) -> Result<ExternalLaunchOutcome, ExternalAppError> {
    match source {
        ExternalPageSource::LocalFile { path, book, page } => {
            let ctx = LaunchContext {
                file: path.to_path_buf(),
                dir: None,
                book: book.to_owned(),
                page: page.to_owned(),
                working_dir: None,
            };
            let resolved = rule.resolve_argv(&ctx)?;
            let pid = runner.launch(&resolved)?;
            Ok(ExternalLaunchOutcome {
                resolved,
                pid,
                extracted: None,
            })
        }
        ExternalPageSource::ArchiveMember {
            ordinal,
            member_name,
            book,
            bytes,
        } => {
            let (extracted, resolved, pid) =
                launch_archive_page(rule, ordinal, member_name, book, bytes, runner)?;
            Ok(ExternalLaunchOutcome {
                resolved,
                pid,
                extracted: Some(extracted),
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use lt_core::geom::Point;
    use lt_platform::{external_app::MockLaunchRunner, print::MockPrintBackend};
    use lt_raster::export::ExportFormat;

    use super::*;

    #[test]
    fn reader_export_print_and_external_app_workflows_integrate_end_to_end() {
        let page = Bgra8Image::from_fn(24, 16, |x, y| {
            [
                u8::try_from(x * 10).unwrap(),
                u8::try_from(y * 12).unwrap(),
                200,
                255,
            ]
        });

        // 1. Export respecting ViewTransform rotation & flip.
        let mut view = ViewTransform::default();
        view.rotate(90.0, 0.0, Point::new(0.0, 0.0), Point::new(0.0, 0.0));
        view.flip(
            FlipAxis::Horizontal,
            true,
            Point::new(0.0, 0.0),
            Point::new(0.0, 0.0),
        );
        let transform = export_transform_from_view(view, 0.0, Filter::Nearest, [0, 0, 0, 0]);
        let dir = tempfile::tempdir().unwrap();
        let (path, exported) = export_reader_page(
            &page,
            dir.path(),
            &ExportTemplate::default(),
            &ExportNameContext {
                book: "Comic Vol 1",
                page: "001",
                index: 1,
                format: ExportFormat::WebP {
                    lossless: true,
                    quality: 100,
                },
            },
            &ExportOptions {
                format: ExportFormat::webp_lossless(),
                transform,
                ..ExportOptions::default()
            },
            None,
        )
        .unwrap();
        assert!(path.exists());
        assert_eq!(
            (exported.pixels.width(), exported.pixels.height()),
            (16, 24)
        );

        // 2. Print through shared compositor into MockPrintBackend (never touches a printer).
        let mock_printer = MockPrintBackend::new();
        let receipt = print_reader_page(
            &page,
            &ReaderPrintOptions {
                title: "Comic Vol 1 - p1".to_owned(),
                copies: 1,
                layout: PrintLayoutConfig {
                    dpi: 72,
                    ..PrintLayoutConfig::default()
                },
                ..ReaderPrintOptions::default()
            },
            None,
            &mock_printer,
        )
        .unwrap();
        assert_eq!(receipt.backend, "mock");
        let jobs = mock_printer.recorded();
        assert_eq!(jobs.len(), 1);
        assert!(jobs[0].request.payload.starts_with(b"%PDF-1.4\n"));
        assert_eq!(jobs[0].request.orientation, PrintJobOrientation::Landscape);

        // 3. External app launch on archive-backed page with safe extraction & cleanup.
        let mock_launcher = MockLaunchRunner::new();
        let rule = ExternalAppRule::new(
            "Editor",
            "/usr/bin/editor",
            vec!["--open".to_owned(), "{file}".to_owned()],
        );
        let outcome = launch_external_app_for_page(
            &rule,
            ExternalPageSource::ArchiveMember {
                ordinal: 3,
                member_name: "ch1/page; $(rm -rf /).webp",
                book: "Comic Vol 1.cbz",
                bytes: &exported.bytes,
            },
            &mock_launcher,
        )
        .unwrap();
        let temp_path = outcome.extracted.as_ref().unwrap().path().to_path_buf();
        assert!(temp_path.exists());
        assert_eq!(mock_launcher.recorded().len(), 1);
        drop(outcome);
        assert!(!temp_path.exists());

        // 4. Local-file external launch and PNG print format plus error formatting.
        let local_outcome = launch_external_app_for_page(
            &rule,
            ExternalPageSource::LocalFile {
                path: &path,
                book: "Comic Vol 1",
                page: "001",
            },
            &mock_launcher,
        )
        .unwrap();
        assert!(local_outcome.extracted.is_none());

        let png_receipt = print_reader_page(
            &page,
            &ReaderPrintOptions {
                format: PrintDocumentFormat::Png,
                layout: PrintLayoutConfig {
                    dpi: 72,
                    ..PrintLayoutConfig::default()
                },
                ..ReaderPrintOptions::default()
            },
            None,
            &mock_printer,
        )
        .unwrap();
        assert_eq!(png_receipt.backend, "mock");

        let render_err = ReaderPrintError::Render(PrintRenderError::EmptyImage);
        let dispatch_err = ReaderPrintError::Dispatch(PrintError::InvalidRequest("bad"));
        assert!(!render_err.to_string().is_empty());
        assert!(!dispatch_err.to_string().is_empty());
        assert!(std::error::Error::source(&render_err).is_some());
        assert!(std::error::Error::source(&dispatch_err).is_some());
    }
}
