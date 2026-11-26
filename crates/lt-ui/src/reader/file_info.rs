//! File info panel and data model surfacing page geometry and colour diagnostics.
//!
//! Displays the active page's dimensions, source colour model, bit depth, alpha
//! mode, embedded ICC / CICP metadata, active SDR sRGB pipeline transform,
//! presentation surface contract, and any fallback or conflict diagnostics.

use gpui_kit::{
    App, Context, FocusHandle, FontWeight, Hsla, InteractiveElement as _, IntoElement,
    KeyDownEvent, ParentElement as _, Role, SharedString, StatefulInteractiveElement as _,
    Styled as _, Window, div, px,
};
use lt_raster::color::ColorDiagnostics;

use super::{ReaderView, TOOLBAR_HEIGHT, theme::alpha};

pub(super) const WIDTH: f32 = 296.0;

/// Structured file and colour information for one visible page.
#[derive(Clone, Debug, PartialEq)]
pub struct PageFileInfo {
    /// Entry or file display name.
    pub name: String,
    /// Oriented page width in pixels.
    pub width: u32,
    /// Oriented page height in pixels.
    pub height: u32,
    /// Physical pixel aspect ratio (`width / height`).
    pub pixel_aspect: f64,
    /// Colour management diagnostics recorded during decode, if available.
    pub color: Option<ColorDiagnostics>,
}

impl PageFileInfo {
    /// Ordered key-value metadata rows for display in the file info panel.
    #[must_use]
    pub fn rows(&self) -> Vec<(&'static str, String)> {
        let mut rows = Vec::with_capacity(10);
        rows.push(("File", self.name.replace(char::is_control, "")));
        rows.push(("Dimensions", format!("{} × {} px", self.width, self.height)));
        if (self.pixel_aspect - 1.0).abs() > 1e-4 {
            rows.push(("Pixel aspect", format!("{:.3}", self.pixel_aspect)));
        }
        if let Some(color) = &self.color {
            rows.extend(color.summary_rows());
        }
        rows
    }

    /// Colour fallback, conflict, or validation warnings for this page.
    #[must_use]
    pub fn warnings(&self) -> Vec<String> {
        self.color
            .as_ref()
            .map(|color| color.warnings.iter().map(|w| w.message()).collect())
            .unwrap_or_default()
    }
}

/// Right-docked file info panel showing metadata and colour diagnostics for the
/// currently visible page(s).
pub(super) struct FileInfoPanel {
    pub open: bool,
    pub focus: FocusHandle,
}

impl FileInfoPanel {
    pub fn new(cx: &mut Context<ReaderView>) -> Self {
        Self {
            open: false,
            focus: cx.focus_handle().tab_stop(true),
        }
    }

    pub const fn width(&self) -> f32 {
        if self.open { WIDTH } else { 0.0 }
    }

    pub fn focus(&self, window: &mut Window, cx: &mut Context<ReaderView>) {
        self.focus.focus(window, cx);
    }

    pub fn render(
        &self,
        pages: &[PageFileInfo],
        ink: Hsla,
        surface: Hsla,
        right_offset: f32,
        cx: &Context<ReaderView>,
    ) -> Option<impl IntoElement> {
        if !self.open {
            return None;
        }
        let mut body = div().flex().flex_col().gap_3().p_3();
        if pages.is_empty() {
            body = body.child(
                div()
                    .text_size(px(12.0))
                    .text_color(ink.opacity(alpha::MUTED_TEXT))
                    .child("No page loaded"),
            );
        } else {
            for (index, page) in pages.iter().enumerate() {
                let mut section = div()
                    .id(("file-info-page", index))
                    .flex()
                    .flex_col()
                    .gap_1()
                    .pb_2()
                    .border_b_1()
                    .border_color(ink.opacity(alpha::RULE));
                for (label, value) in page.rows() {
                    section = section.child(
                        div()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(ink.opacity(alpha::MUTED_TEXT))
                                    .child(label),
                            )
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .text_color(ink)
                                    .child(SharedString::from(value)),
                            ),
                    );
                }
                for (w_idx, warning) in page.warnings().into_iter().enumerate() {
                    let text = SharedString::from(warning);
                    section = section.child(
                        div()
                            .id(("file-info-warning", index * 16 + w_idx))
                            .role(Role::Alert)
                            .aria_label(text.clone())
                            .mt_1()
                            .rounded_md()
                            .border_1()
                            .border_color(ink.opacity(alpha::DIAGNOSTIC_BORDER))
                            .px_2()
                            .py_1()
                            .text_size(px(12.0))
                            .text_color(ink)
                            .child(text),
                    );
                }
                body = body.child(section);
            }
        }
        Some(
            div()
                .id("file-info-panel")
                .role(Role::Region)
                .aria_label("File info")
                .track_focus(&self.focus)
                .on_key_down(cx.listener(ReaderView::file_info_key))
                .absolute()
                .top(px(TOOLBAR_HEIGHT))
                .right(px(right_offset))
                .bottom_0()
                .w(px(WIDTH))
                .bg(surface)
                .border_l_1()
                .border_color(ink.opacity(alpha::RULE))
                .overflow_y_scroll()
                .child(
                    div()
                        .px_3()
                        .py_2()
                        .border_b_1()
                        .border_color(ink.opacity(alpha::RULE))
                        .text_size(px(13.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child("File info"),
                )
                .child(body),
        )
    }
}

impl ReaderView {
    /// Structured file info and colour diagnostics for every visible page.
    #[must_use]
    pub fn file_info(&self, cx: &App) -> Vec<PageFileInfo> {
        self.visible
            .iter()
            .flatten()
            .map(|page| {
                let model = page.model.read(cx);
                let source = model.source();
                let pyramid = source.pyramid();
                let (width, height) = page
                    .detail_size
                    .unwrap_or((pyramid.width(), pyramid.height()));
                PageFileInfo {
                    name: page.name.clone(),
                    width,
                    height,
                    pixel_aspect: model.settings().pixel_aspect,
                    color: source.color_diagnostics().cloned(),
                }
            })
            .collect()
    }

    /// Whether the file info panel is currently open.
    #[must_use]
    pub const fn file_info_open(&self) -> bool {
        self.file_info.open
    }

    /// Opens or closes the file info panel.
    pub fn set_file_info_open(&mut self, open: bool, cx: &mut Context<Self>) {
        if self.file_info.open != open {
            self.file_info.open = open;
            cx.notify();
        }
    }

    /// Toggles the file info panel and moves focus appropriately.
    pub fn toggle_file_info(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.file_info.open = !self.file_info.open;
        if self.file_info.open {
            self.file_info.focus(window, cx);
        } else if self.file_info.focus.contains_focused(window, cx) {
            self.focus.focus(window, cx);
        }
        cx.notify();
    }

    fn file_info_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.key == "escape" {
            self.file_info.open = false;
            self.focus.focus(window, cx);
            cx.stop_propagation();
            cx.notify();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroUsize;
    use std::sync::Arc;

    use gpui_kit::{TestAppContext, VisualTestContext};
    use lt_format_api::{AlphaMode, Cicp, ColorInfo, ColorModel, PixelFormat};
    use lt_raster::color::{
        ColorMetadata, ColorPipeline, ColorWarning, ConflictResolution, PresentationSurface,
    };

    use super::*;
    use crate::reader::LoadedPage;

    fn open_single_page<'a>(
        cx: &'a mut TestAppContext,
        name: &str,
        pipeline: &ColorPipeline,
        format: PixelFormat,
        pixels: Vec<u8>,
    ) -> (gpui_kit::Entity<ReaderView>, &'a mut VisualTestContext) {
        let sprites = Arc::new(
            pipeline
                .build_level_sprites(2, 2, format, pixels, 0)
                .unwrap(),
        );
        let page = LoadedPage {
            name: name.to_owned(),
            pixel_aspect: 1.0,
            sprites,
        };
        let (view, cx) = cx.add_window_view(|window, cx| {
            ReaderView::new(
                "Test".into(),
                move || Ok((NonZeroUsize::MIN, move |_: usize| Ok(page.clone()))),
                window,
                cx,
            )
        });
        cx.run_until_parked();
        (view, cx)
    }

    #[gpui_kit::test]
    fn file_info_surfaces_colour_diagnostics_and_fallback_warnings(cx: &mut TestAppContext) {
        // 1. Untagged CMYK fallback page
        let cmyk_pipeline = ColorPipeline::sdr_srgb(ColorMetadata {
            info: ColorInfo {
                model: ColorModel::Cmyk,
                bit_depth: 8,
                cicp: None,
                icc_oversized: false,
            },
            alpha: AlphaMode::Opaque,
            icc_profile: None,
        });
        let (view, vcx) = open_single_page(
            cx,
            "print-plate.tif",
            &cmyk_pipeline,
            PixelFormat::Cmyk8,
            [255, 0, 0, 0].repeat(4),
        );
        let info = view.read_with(vcx, |view, cx| view.file_info(cx));
        assert_eq!(info.len(), 1);
        assert_eq!(info[0].name, "print-plate.tif");
        assert_eq!((info[0].width, info[0].height), (2, 2));
        let diag = info[0].color.as_ref().expect("colour diagnostics present");
        assert_eq!(diag.source_model, ColorModel::Cmyk);
        assert_eq!(
            diag.presentation_surface,
            PresentationSurface::CompositorManagedSrgb
        );
        assert_eq!(diag.warnings, vec![ColorWarning::UntaggedCmykFallback]);
        assert!(
            info[0]
                .warnings()
                .iter()
                .any(|msg| msg.contains("Untagged CMYK"))
        );

        // Open and render the FileInfoPanel without panicking.
        view.update_in(vcx, |view, window, cx| {
            assert!(!view.file_info_open());
            view.toggle_file_info(window, cx);
            assert!(view.file_info_open());
        });
        vcx.run_until_parked();
        vcx.refresh().unwrap();

        // Close it cleanly.
        view.update_in(vcx, |view, _, cx| {
            view.set_file_info_open(false, cx);
            assert!(!view.file_info_open());
        });
    }

    #[gpui_kit::test]
    fn file_info_reports_icc_cicp_conflict_resolution(cx: &mut TestAppContext) {
        let corrupt_or_conflict = ColorPipeline::sdr_srgb(ColorMetadata {
            info: ColorInfo {
                model: ColorModel::Rgb,
                bit_depth: 16,
                cicp: Some(Cicp::DISPLAY_P3),
                icc_oversized: false,
            },
            alpha: AlphaMode::Straight,
            icc_profile: Some(b"corrupt-icc"),
        });
        let (view, vcx) = open_single_page(
            cx,
            "wide-gamut.png",
            &corrupt_or_conflict,
            PixelFormat::Rgba8,
            [180, 90, 70, 255].repeat(4),
        );
        let info = view.read_with(vcx, |view, cx| view.file_info(cx));
        let rows = info[0].rows();
        assert!(
            rows.iter()
                .any(|(k, v)| *k == "CICP" && v.contains("Display P3"))
        );
        assert!(
            rows.iter()
                .any(|(k, v)| *k == "Colour format" && v.contains("16-bit"))
        );
        assert!(
            info[0]
                .warnings()
                .iter()
                .any(|msg| msg.contains("Corrupt ICC"))
        );
        let _ = ConflictResolution::Cicp;
    }
}
