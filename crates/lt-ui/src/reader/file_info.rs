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
use lt_command::{Argument, CommandId, Invocation, ToggleMode};
use lt_raster::color::ColorDiagnostics;

use super::{ReaderView, theme::alpha};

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
        toolbar_height: f32,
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
                .occlude()
                .role(Role::Region)
                .aria_label("File info")
                .track_focus(&self.focus)
                .on_key_down(cx.listener(ReaderView::file_info_key))
                .absolute()
                .top(px(toolbar_height))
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

pub(super) fn toggle(mode: ToggleMode) -> Invocation {
    CommandId::ToggleFileInfo
        .spec()
        .invocation(Some(Argument::Toggle(mode)))
        .expect("the file info panel accepts a toggle")
}

impl ReaderView {
    /// Shows, hides or toggles the file info panel through the registered
    /// `panel.file-info.toggle` (`ToggleVisibleFileInfo`) command.
    pub fn dispatch_file_info(
        &mut self,
        command: Invocation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let (CommandId::ToggleFileInfo, Some(Argument::Toggle(mode))) =
            (command.id(), command.argument())
        else {
            return false;
        };
        let open = match mode {
            ToggleMode::Toggle => !self.file_info.open,
            ToggleMode::On => true,
            ToggleMode::Off => false,
        };
        if open == self.file_info.open {
            return true;
        }
        self.file_info.open = open;
        if open {
            self.file_info.focus(window, cx);
        } else if self.file_info.focus.contains_focused(window, cx) {
            self.focus.focus(window, cx);
        }
        cx.notify();
        true
    }

    /// Structured file info and colour diagnostics for every visible page.
    #[must_use]
    pub fn file_info(&self, cx: &App) -> Vec<PageFileInfo> {
        if self.strip.enabled {
            return self.strip_file_info(cx);
        }
        self.visible
            .iter()
            .flatten()
            .map(|page| {
                let model = page.model.read(cx);
                let source = model.source();
                let pyramid = source.pyramid();
                let (width, height) = page
                    .detail_size
                    .or_else(|| source.layout_size())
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
        self.dispatch_file_info(toggle(ToggleMode::Toggle), window, cx);
    }

    /// The panel's own keys. Navigation keys never leak to the viewer behind
    /// the panel; other keys, such as panel toggles, still run their commands.
    fn file_info_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.modifiers.modified() {
            return;
        }
        match event.keystroke.key.as_str() {
            "escape" => {
                self.dispatch_file_info(toggle(ToggleMode::Off), window, cx);
            }
            "left" | "right" | "up" | "down" | "home" | "end" | "pageup" | "pagedown" | "space"
            | "enter" => {}
            _ => return,
        }
        cx.stop_propagation();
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
            animation: None,
            video: None,
            vector: None,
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
                icc_cap_bytes: None,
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
                icc_cap_bytes: None,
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

    #[test]
    fn toggle_file_info_command_and_neeview_alias_control_panel() {
        let mut cx = TestAppContext::single();
        let pipeline = ColorPipeline::sdr_srgb(ColorMetadata::untagged_srgb(AlphaMode::Opaque));
        let (view, vcx) = open_single_page(
            &mut cx,
            "page-1.png",
            &pipeline,
            PixelFormat::Rgba8,
            [100, 120, 140, 255].repeat(4),
        );

        let legacy = |arg| {
            lt_command::resolve_neeview("ToggleVisibleFileInfo")
                .unwrap()
                .invocation(arg)
                .unwrap()
                .unwrap()
        };
        let legacy_toggle = legacy(None);
        let legacy_on = legacy(Some(lt_command::Argument::Toggle(
            lt_command::ToggleMode::On,
        )));
        let legacy_off = legacy(Some(lt_command::Argument::Toggle(
            lt_command::ToggleMode::Off,
        )));
        assert_eq!(legacy_toggle.id(), CommandId::ToggleFileInfo);

        view.update_in(vcx, |view, window, cx| {
            assert!(!view.file_info_open());
            assert!(!view.window_state().file_info_visible);
            assert!(view.dispatch_registered(legacy_on, window, cx));
            assert!(view.file_info_open());
            assert!(view.dispatch_registered(legacy_on, window, cx));
            assert!(view.file_info_open());
            assert!(view.dispatch_registered(legacy_off, window, cx));
            assert!(!view.file_info_open());
            assert!(view.dispatch_registered(legacy_off, window, cx));
            assert!(!view.file_info_open());
            assert!(view.dispatch_registered(legacy_toggle, window, cx));
            assert!(view.file_info_open());
            assert!(view.window_state().file_info_visible);
            let state = view.command_state(window, cx);
            assert_eq!(CommandId::ToggleFileInfo.spec().checked(&state), Some(true));
        });
        vcx.run_until_parked();
        vcx.refresh().unwrap();

        // The I shortcut toggles it closed again.
        vcx.simulate_keystrokes("i");
        vcx.run_until_parked();
        let open = view.read_with(vcx, |view, _| view.file_info_open());
        assert!(!open);
    }

    #[gpui_kit::test]
    fn file_info_participates_in_f6_ring_and_isolates_viewer_navigation_keys(
        cx: &mut TestAppContext,
    ) {
        use crate::reader::accessibility::Region;
        use crate::reader::tests::{indices, picture};

        let (view, vcx) = cx.add_window_view(|window, cx| {
            ReaderView::new(
                "Multi".into(),
                || Ok((4.try_into().unwrap(), |i| Ok(picture(i, 64, 64)))),
                window,
                cx,
            )
        });
        vcx.run_until_parked();

        // Open file info via registered command; focus moves to Region::FileInfo.
        view.update_in(vcx, |view, window, cx| {
            assert!(view.dispatch_registered(toggle(ToggleMode::On), window, cx));
            assert_eq!(view.focused_region(window), Some(Region::FileInfo));
        });
        vcx.run_until_parked();
        vcx.refresh().unwrap();

        // Pressing viewer navigation keys while FileInfo has focus must not turn pages.
        let before = view.read_with(vcx, |view, _| indices(view));
        for key in [
            "pagedown", "pageup", "left", "right", "up", "down", "home", "end", "space", "enter",
        ] {
            vcx.simulate_keystrokes(key);
            vcx.run_until_parked();
            let after = view.read_with(vcx, |view, _| indices(view));
            assert_eq!(after, before, "key {key} leaked to viewer");
        }

        // F6 wraps from FileInfo -> Toolbar -> Page -> Slider -> FileInfo.
        vcx.simulate_keystrokes("f6");
        vcx.run_until_parked();
        view.update_in(vcx, |view, window, _| {
            assert_eq!(view.focused_region(window), Some(Region::Toolbar));
        });
        vcx.simulate_keystrokes("shift-f6");
        vcx.run_until_parked();
        view.update_in(vcx, |view, window, _| {
            assert_eq!(view.focused_region(window), Some(Region::FileInfo));
        });

        // Escape closes FileInfo and returns focus to the page without turning.
        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        view.update_in(vcx, |view, window, _| {
            assert!(!view.file_info_open());
            assert_eq!(view.focused_region(window), Some(Region::Page));
            assert_eq!(indices(view), before);
        });
    }

    #[gpui_kit::test]
    fn narrow_viewport_with_three_open_docks_clamps_canvas_width_non_negative(
        cx: &mut TestAppContext,
    ) {
        use crate::reader::clamped_panel_inset;

        // Direct unit check: 3 open docks (~860 px) on a 600 px window never go negative.
        let (panel, canvas) = clamped_panel_inset(600.0, 560.0, WIDTH);
        assert_eq!(panel, 600.0);
        assert_eq!(canvas, 0.0);
        let (panel_wide, canvas_wide) = clamped_panel_inset(1400.0, 560.0, WIDTH);
        assert_eq!(panel_wide, 560.0 + WIDTH);
        assert_eq!(canvas_wide, 1400.0 - 560.0 - WIDTH);

        // Render with all three right-side docks open on a narrow viewport without panicking.
        let pipeline = ColorPipeline::sdr_srgb(ColorMetadata::untagged_srgb(AlphaMode::Opaque));
        let (view, vcx) = open_single_page(
            cx,
            "narrow.png",
            &pipeline,
            PixelFormat::Rgba8,
            [120, 120, 120, 255].repeat(4),
        );
        let handle = view.update_in(vcx, |_, window, _| window.window_handle());
        vcx.simulate_window_resize(handle, gpui_kit::size(px(500.0), px(400.0)));
        view.update_in(vcx, |view, _, cx| {
            view.page_list.open = true;
            view.history.open = true;
            view.file_info.open = true;
            cx.notify();
        });
        vcx.run_until_parked();
        vcx.refresh().unwrap();
    }

    #[test]
    fn scheduled_loader_forwards_color_diagnostics_through_pinned_sprites() {
        use crate::reader::{
            DecodeJob, DecodeKey, DecodeOutput, DecodeUrgency, DetailHint, Quality, ReaderOptions,
            ScheduledBook,
        };
        use gpui_kit::TestApp;
        use lt_core::locator::{DecodeMember, FileStamp, RootLocator};
        use lt_core::pyramid::TileGrid;
        use lt_sched::still::{Bytes, Device, Limits, Work};
        use std::time::{Duration, Instant};

        struct DiagnosticBook {
            page: LoadedPage,
        }
        impl ScheduledBook for DiagnosticBook {
            fn finish_listing(
                &mut self,
                _: usize,
            ) -> Result<Option<(NonZeroUsize, usize)>, String> {
                Ok(None)
            }

            fn job(
                &self,
                index: usize,
                quality: Quality,
                _: Option<DetailHint>,
                _: DecodeUrgency,
                _: Limits,
            ) -> Result<DecodeJob, String> {
                let page = self.page.clone();
                Ok(DecodeJob {
                    guard: None,
                    key: DecodeKey {
                        source: RootLocator {
                            path: "diagnostic-book".into(),
                            stamp: FileStamp {
                                id: None,
                                links: None,
                                size: 1,
                                modified: None,
                                changed: None,
                            },
                        },
                        member: Some(DecodeMember::ZipSlot(index as u64)),
                        provider: "test@1".into(),
                        name: page.name.clone().into(),
                        quality,
                    },
                    work: Work {
                        data: Arc::new(move |_, _| {
                            Ok(DecodeOutput {
                                page: page.clone(),
                                bytes: 0,
                                display_size: (2.0, 2.0),
                                detail: None,
                            })
                        }),
                        device: Device::Local(0),
                        service: 0,
                        cpu: 1,
                        bytes: Bytes {
                            input: 1,
                            scratch: 1,
                            output: TileGrid::DEFAULT.sprite_bytes(),
                        },
                    },
                })
            }
        }

        let pipeline = ColorPipeline::sdr_srgb(ColorMetadata {
            info: ColorInfo {
                model: ColorModel::Rgb,
                bit_depth: 10,
                cicp: Some(Cicp::DISPLAY_P3),
                icc_oversized: false,
                icc_cap_bytes: None,
            },
            alpha: AlphaMode::Opaque,
            icc_profile: None,
        });
        let sprites = Arc::new(
            pipeline
                .build_level_sprites(2, 2, PixelFormat::Rgba8, [180, 90, 70, 255].repeat(4), 0)
                .unwrap(),
        );
        let page = LoadedPage {
            animation: None,
            video: None,
            vector: None,
            name: "scheduled-p3.avif".into(),
            pixel_aspect: 1.0,
            sprites,
        };
        let mut app = TestApp::new();
        let mut window = app.open_window(|window, cx| {
            ReaderView::with_scheduled_loader(
                "Scheduled".into(),
                ReaderOptions::default(),
                lt_sched::still::Limits::default(),
                move || Ok((NonZeroUsize::MIN, DiagnosticBook { page: page.clone() })),
                window,
                cx,
            )
        });
        let deadline = Instant::now() + Duration::from_secs(10);
        let info = loop {
            app.run_until_parked();
            window.draw();
            let info = window.update(|view, _, cx| view.file_info(cx));
            if !info.is_empty() {
                break info;
            }
            assert!(Instant::now() < deadline, "scheduled page did not arrive");
            app.advance_clock(Duration::from_millis(10));
            std::thread::sleep(Duration::from_millis(1));
        };
        assert_eq!(info.len(), 1);
        assert_eq!(info[0].name, "scheduled-p3.avif");
        let diag = info[0]
            .color
            .as_ref()
            .expect("PinnedSprites forwarded color_diagnostics");
        assert_eq!(diag.cicp, Some(Cicp::DISPLAY_P3));
        assert_eq!(diag.bit_depth, 10);
    }
}
