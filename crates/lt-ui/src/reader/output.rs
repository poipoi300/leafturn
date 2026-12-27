//! Saving the current page or view through the reader's CPU compositor.

use std::path::{Path, PathBuf};

use gpui_kit::{AppContext as _, Context, Window};
use lt_command::CommandId;
use lt_core::{
    geom::{Affine, Rect},
    pyramid::TileKey,
};
use lt_raster::{
    compose::Filter,
    export::{DEFAULT_QUALITY, ExportError, ExportFormat, ExportNameContext, ExportTemplate},
    viewport::Layer,
};

use super::{
    PageGeometry, ReaderView, VisiblePage,
    compositor::{Effects, Scene},
};

#[derive(Clone)]
pub(super) struct Page {
    pub index: usize,
    name: String,
    layer: Option<(Layer, Rect)>,
}

impl Page {
    pub fn capture(
        page: &VisiblePage,
        geometry: PageGeometry,
        layer: &Layer,
        orientation: Affine,
    ) -> Self {
        let (x, y) = geometry.sample_scale;
        let size_map = Affine::scale(x, y);
        let detail_resident = if layer.source.layout_size().is_some() {
            // A document preview still waits for its detail render. Otherwise
            // the compositor samples the finest level the resident base
            // covers, so that level must cover the layout size.
            page.detail_size.is_none()
                && size_map.invert().is_some_and(|to_source| {
                    let pyramid = layer.source.pyramid();
                    let level = pyramid.select_level(to_source.mean_scale(), None, 0.0);
                    layer
                        .source
                        .tile_read(TileKey {
                            level,
                            col: 0,
                            row: 0,
                        })
                        .is_none()
                })
        } else {
            // A bitmap or vector preview may carry the native size without
            // its pixels, and region sprites synthesize previews from
            // sprite(). A vector raster re-rendered above its intrinsic size
            // samples finer than the output.
            x <= 1.0 && y <= 1.0 && !layer.source.uses_bitmap_preview()
        };
        let native = detail_resident.then(|| {
            let crop = size_map.map_rect_bounds(&geometry.source).round_edges();
            let bounds = orientation.map_rect_bounds(&crop);
            let extent = Rect::new(
                bounds.min.x.floor(),
                bounds.min.y.floor(),
                bounds.max.x.ceil(),
                bounds.max.y.ceil(),
            );
            (
                Layer {
                    source: layer.source.clone(),
                    crop: geometry.source,
                    source_to_device: size_map.then(orientation),
                },
                extent,
            )
        });
        Self {
            index: page.placement.index,
            name: page.name.clone(),
            layer: native,
        }
    }
}

#[derive(Clone)]
pub(super) struct Frame {
    pub page: Page,
    pub view: Option<Scene>,
    pub effects: Option<Effects>,
    pub filter: Filter,
    pub revision: u64,
}

impl Frame {
    fn can_save(&self, id: CommandId) -> bool {
        if id == CommandId::ExportViewAs {
            self.view.is_some()
        } else {
            self.page.layer.is_some()
        }
    }

    fn page_scene(self) -> Result<Scene, ExportError> {
        let (layer, extent) = self.page.layer.ok_or(ExportError::EmptyImage)?;
        // Page effects use the page's output scale instead of screen DPI.
        let effects = self.effects.map(|effects| Effects {
            device: 1.0,
            ..effects
        });
        Scene::new(vec![layer], extent, self.filter, effects).ok_or(ExportError::EmptyImage)
    }

    fn filename(&self, book: &str) -> Result<String, ExportError> {
        let page = Path::new(&self.page.name)
            .file_stem()
            .and_then(|name| name.to_str())
            .unwrap_or(&self.page.name);
        ExportTemplate::default().render_filename(&ExportNameContext {
            book,
            page,
            index: self.page.index + 1,
            format: ExportFormat::Png,
        })
    }
}

fn format(path: &Path) -> Result<ExportFormat, ExportError> {
    match path
        .extension()
        .map(|ext| ext.to_ascii_lowercase())
        .as_deref()
    {
        None => Ok(ExportFormat::Png),
        Some(ext) if ext == "png" => Ok(ExportFormat::Png),
        Some(ext) if ext == "jpg" || ext == "jpeg" => Ok(ExportFormat::jpeg(DEFAULT_QUALITY)),
        Some(ext) if ext == "webp" => Ok(ExportFormat::webp_lossless()),
        Some(_) => Err(ExportError::Unsupported("choose PNG, JPEG or WebP")),
    }
}

fn save(frame: Frame, path: PathBuf, view: bool) -> Result<PathBuf, ExportError> {
    let format = format(&path)?;
    let scene = if view {
        frame.view.ok_or(ExportError::EmptyImage)?
    } else {
        frame.page_scene()?
    };
    let pixels = scene.output_pixels()?;
    crate::export::save_reader_image(&pixels, path, format)
}

impl ReaderView {
    pub(super) fn can_save_image(&self, id: CommandId) -> bool {
        !self.loading
            && self.frame_drawable
            && !self.strip.enabled
            && !self.page_moving()
            && self.output.as_ref().is_some_and(|frame| {
                frame.revision == self.frame_revision
                    && frame.can_save(id)
                    && !self.visible.iter().flatten().any(|page| {
                        (id == CommandId::ExportViewAs || page.placement.index == frame.page.index)
                            && page.atlas.borrow().drawn_frame().is_some()
                    })
            })
    }

    pub(super) fn save_image_as(
        &mut self,
        id: CommandId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.can_save_image(id) {
            return false;
        }
        let frame = self
            .output
            .as_ref()
            .expect("an exportable frame is laid out");
        let revision = self.frame_revision;
        let index = frame.page.index;
        let name = frame.page.name.clone();
        let (filename, directory) = match frame
            .filename(&self.title)
            .and_then(|name| Ok((name, std::env::current_dir()?)))
        {
            Ok(suggestion) => suggestion,
            Err(error) => {
                self.post_notice(format!("Could not save image — {error}"), cx);
                return true;
            }
        };
        let picked = cx.prompt_for_new_path(&directory, Some(&filename));
        // A slideshow turn while the dialog is open would make the save
        // refuse the page it was opened for.
        self.hold_slideshow();
        cx.spawn_in(window, async move |reader, cx| {
            let picked = picked.await;
            // The frame is taken only now: one held while the dialog is open
            // would keep its pages, and the tiles they sample, in memory. A
            // view zoomed or panned meanwhile is saved as it is now.
            let taken = reader.update_in(cx, |reader, window, cx| {
                reader.release_slideshow(window, cx);
                let path = match picked {
                    Ok(Ok(Some(path))) => path,
                    Ok(Err(error)) => {
                        reader.post_notice(
                            format!("Could not choose an image destination — {error}"),
                            cx,
                        );
                        return None;
                    }
                    _ => return None,
                };
                let frame = reader.output.as_ref().filter(|_| reader.can_save_image(id));
                // The dialog suggested a name for the page shown when it
                // opened, so another page must not be saved under it. Leaving
                // strip mode can show another page without a new revision.
                let changed = "the page changed while the save dialog was open";
                let reason = match frame {
                    _ if reader.frame_revision != revision => changed,
                    Some(frame) if frame.page.index != index || frame.page.name != name => changed,
                    None => "the view can no longer be saved",
                    Some(frame) => return Some((frame.clone(), path)),
                };
                reader.post_notice(format!("Could not save image — {reason}"), cx);
                None
            });
            // Refusals are reported above; a closed reader has nowhere to
            // report.
            let Ok(Some((frame, path))) = taken else {
                return;
            };
            let result = cx
                .background_spawn(async move { save(frame, path, id == CommandId::ExportViewAs) })
                .await;
            let _ = reader.update_in(cx, |reader, _, cx| match result {
                Ok(path) => reader.post_notice(format!("Saved {}", path.display()), cx),
                Err(error) => reader.post_notice(format!("Could not save image — {error}"), cx),
            });
        })
        .detach();
        true
    }
}

#[cfg(test)]
mod tests {
    use std::{num::NonZeroUsize, sync::Arc, time::Duration};

    use gpui_kit::{TestApp, TestAppWindow};
    use lt_command::Argument;
    use lt_core::{
        effect::{EffectChain, EffectType},
        geom::{Affine, Point},
        pyramid::{Pyramid, TileGrid, TileKey},
        reading::PageEndAction,
        slideshow::SlideshowDirection,
        spread::PagePortion,
        view_transform::{FlipAxis, ViewTransform},
    };
    use lt_raster::{
        effect::{RenderScale, apply_chain},
        image::Bgra8Image,
        source::{LevelSprites, RegionSprites, SpriteSource, TileRead},
    };
    use lt_settings::native::SlideShowSettings;

    use super::*;
    use crate::reader::{LoadedPage, ReaderOptions};

    #[test]
    fn save_page_uses_document_layout_size_and_refuses_region_previews() {
        /// A document page whose base covers the levels from `resident` up.
        struct Document {
            pyramid: Pyramid,
            layout: (u32, u32),
            resident: u8,
        }

        impl SpriteSource for Document {
            fn pyramid(&self) -> &Pyramid {
                &self.pyramid
            }

            fn layout_size(&self) -> Option<(u32, u32)> {
                Some(self.layout)
            }

            fn sprite(&self, _: TileKey) -> Bgra8Image {
                let edge = self.pyramid.grid().sprite_edge();
                Bgra8Image::filled(edge, edge, [40, 70, 130, 255])
            }

            fn tile_read(&self, key: TileKey) -> Option<TileRead> {
                (key.level < self.resident).then_some(TileRead {
                    input: 1,
                    scratch: 1,
                    volume: 0,
                    serial: false,
                })
            }
        }

        let document: Arc<dyn SpriteSource> = Arc::new(Document {
            pyramid: Pyramid::new(2711, 4096, TileGrid::DEFAULT),
            layout: (73, 108),
            resident: 0,
        });
        // The detail base covers 1024 px, below the 1080 px layout.
        let preview: Arc<dyn SpriteSource> = Arc::new(Document {
            pyramid: Pyramid::new(4096, 4096, TileGrid::DEFAULT),
            layout: (1080, 1080),
            resident: 2,
        });
        let region = Arc::new(RegionSprites::new(
            (4096, 4096),
            (480, 480),
            Bgra8Image::filled(10, 10, [1, 2, 3, 255]),
            1,
            TileRead {
                input: 1,
                scratch: 1,
                volume: 0,
                serial: false,
            },
            None,
            Box::new(|x, y, _| Ok([30, 20, 10, 255].repeat(x.len() * y.len()))),
        ));
        assert_eq!(region.pyramid().top_level(), 0);
        assert!(
            region
                .tile_read(TileKey {
                    level: 0,
                    col: 0,
                    row: 0
                })
                .is_none()
        );
        let mut app = TestApp::new();
        app.update(|cx| cx.set_reduce_motion(true));
        let mut window = app.open_window(|window, cx| {
            ReaderView::new(
                "Document and region".into(),
                move || {
                    Ok((3.try_into().unwrap(), move |index| {
                        let sprites: Arc<dyn SpriteSource> = match index {
                            0 => document.clone(),
                            1 => region.clone(),
                            _ => preview.clone(),
                        };
                        Ok(LoadedPage {
                            animation: None,
                            video: None,
                            vector: None,
                            pixel_aspect: 1.0,
                            name: "fixture".into(),
                            sprites,
                        })
                    }))
                },
                window,
                cx,
            )
        });
        let command = CommandId::ExportImageAs.spec().invocation(None).unwrap();
        // A document preview names the size its detail render will have.
        window.update(|reader, _, _| {
            reader.visible[0].as_mut().unwrap().detail_size = Some((73, 108));
        });
        window.draw();
        window.update(|reader, window, cx| {
            assert!(!reader.dispatch_registered(command, window, cx));
            reader.visible[0].as_mut().unwrap().detail_size = None;
        });
        window.draw();
        window.update(|reader, window, cx| {
            assert!(reader.dispatch_registered(command, window, cx));
        });
        let directory = tempfile::tempdir().unwrap();
        let output = directory.path().join("document.png");
        app.simulate_new_path_selection(|_| Some(output.clone()));
        app.run_until_parked();
        let image = image::open(output).unwrap().into_rgba8();
        assert_eq!(image.dimensions(), (73, 108));
        assert_eq!(image.get_pixel(72, 107).0, [130, 70, 40, 255]);

        window.update(|reader, _, _| {
            reader.visible[0].as_mut().unwrap().placement.portion = PagePortion::Left;
        });
        window.draw();
        window.update(|reader, window, cx| {
            assert!(reader.dispatch_registered(command, window, cx));
        });
        let divided = directory.path().join("left.png");
        app.simulate_new_path_selection(|_| Some(divided.clone()));
        app.run_until_parked();
        let image = image::open(divided).unwrap().into_rgba8();
        assert_eq!(image.dimensions(), (37, 108));
        assert_eq!(image.get_pixel(36, 107).0, [130, 70, 40, 255]);

        window.simulate_keystroke("pagedown");
        window.draw();
        window.update(|reader, window, cx| {
            for id in [CommandId::ExportImageAs, CommandId::ExportViewAs] {
                let invocation = id.spec().invocation(None).unwrap();
                assert!(!reader.dispatch_registered(invocation, window, cx));
            }
        });

        window.simulate_keystroke("pagedown");
        window.draw();
        window.update(|reader, window, cx| {
            assert_eq!(reader.visible_page(0).unwrap().placement.index, 2);
            assert!(reader.can_save_image(CommandId::ExportViewAs));
            assert!(!reader.dispatch_registered(command, window, cx));
        });
        assert!(!app.did_prompt_for_new_path());
    }

    #[test]
    fn save_as_takes_the_frame_once_a_path_is_picked_and_refuses_one_it_cannot_save() {
        let first: Arc<dyn SpriteSource> = Arc::new(LevelSprites::from_rgba(
            2,
            1,
            [[200, 100, 50, 255]; 2].concat(),
            1,
        ));
        let first_page = first.clone();
        let mut app = TestApp::new();
        app.update(|cx| cx.set_reduce_motion(true));
        let mut window = app.open_window(|window, cx| {
            ReaderView::new(
                "Held".into(),
                move || {
                    Ok((3.try_into().unwrap(), move |index| {
                        let sprites = if index == 0 {
                            first_page.clone()
                        } else {
                            Arc::new(LevelSprites::from_rgba(
                                2,
                                1,
                                [[10, 20, 30, 255]; 2].concat(),
                                1,
                            ))
                        };
                        Ok(LoadedPage {
                            animation: None,
                            video: None,
                            vector: None,
                            pixel_aspect: 1.0,
                            name: "fixture".into(),
                            sprites,
                        })
                    }))
                },
                window,
                cx,
            )
        });
        let command = CommandId::ExportViewAs.spec().invocation(None).unwrap();
        let notice = |window: &TestAppWindow<ReaderView>| {
            window.read(|reader, _| reader.notice.as_ref().map(|notice| notice.text.to_string()))
        };
        window.draw();
        app.run_until_parked();
        window.draw();
        let on_screen = Arc::strong_count(&first);
        window.update(|reader, window, cx| {
            assert!(reader.dispatch_registered(command, window, cx));
        });
        app.run_until_parked();
        assert!(app.did_prompt_for_new_path());
        // Waiting on the dialog adds no reference to the page. A bitmap page
        // composites from its own source, so its count stands in for the
        // tile snapshots a document page's frame would pin.
        assert_eq!(Arc::strong_count(&first), on_screen);
        let directory = tempfile::tempdir().unwrap();
        let saved = directory.path().join("view.png");
        app.simulate_new_path_selection(|_| Some(saved.clone()));
        app.run_until_parked();
        assert_eq!(notice(&window), Some(format!("Saved {}", saved.display())));
        assert!(image::open(&saved).is_ok());

        // A page turned while the dialog is open is not the view it was
        // opened for, so nothing is saved under that page's name.
        window.update(|reader, window, cx| {
            assert!(reader.dispatch_registered(command, window, cx));
        });
        app.run_until_parked();
        window.simulate_keystroke("pagedown");
        window.draw();
        window.read(|reader, _| assert_eq!(reader.visible_page(0).unwrap().placement.index, 1));
        let turned = directory.path().join("turned.png");
        app.simulate_new_path_selection(|_| Some(turned.clone()));
        app.run_until_parked();
        assert!(!turned.exists());
        assert_eq!(
            notice(&window),
            Some("Could not save image — the page changed while the save dialog was open".into())
        );

        // Leaving strip mode on another page keeps the revision, but it is
        // still another page.
        let revision = window.read(|reader, _| reader.frame_revision);
        let strip = CommandId::ToggleStripMode.spec().invocation(None).unwrap();
        window.update(|reader, window, cx| {
            assert!(reader.dispatch_registered(command, window, cx));
            assert!(reader.dispatch_registered(strip, window, cx));
            let to_first = CommandId::JumpPage
                .spec()
                .invocation(Some(Argument::PageNumber(1)));
            assert!(reader.dispatch_registered(to_first.unwrap(), window, cx));
        });
        app.run_until_parked();
        window.update(|reader, window, cx| {
            assert!(reader.dispatch_registered(strip, window, cx));
        });
        app.run_until_parked();
        window.draw();
        window.read(|reader, _| {
            assert_eq!(reader.visible_page(0).unwrap().placement.index, 0);
            assert_eq!(reader.frame_revision, revision);
        });
        let stripped = directory.path().join("stripped.png");
        app.simulate_new_path_selection(|_| Some(stripped.clone()));
        app.run_until_parked();
        assert!(!stripped.exists());
        assert_eq!(
            notice(&window),
            Some("Could not save image — the page changed while the save dialog was open".into())
        );

        // A view still loading when the path comes back is refused too.
        window.update(|reader, window, cx| {
            assert!(reader.dispatch_registered(command, window, cx));
        });
        app.run_until_parked();
        window.update(|reader, _, _| reader.loading = true);
        let loading = directory.path().join("loading.png");
        app.simulate_new_path_selection(|_| Some(loading.clone()));
        app.run_until_parked();
        assert!(!loading.exists());
        assert_eq!(
            notice(&window),
            Some("Could not save image — the view can no longer be saved".into())
        );
    }

    #[test]
    fn a_save_dialog_holds_the_slideshow_until_a_path_is_picked() {
        let options = ReaderOptions {
            slide_show: SlideShowSettings {
                interval_secs: 0.5,
                page_end_action: PageEndAction::Loop,
                direction: SlideshowDirection::Forward,
                pause_on_interaction: false,
            },
            ..ReaderOptions::default()
        };
        let mut app = TestApp::new();
        app.update(|cx| cx.set_reduce_motion(true));
        let mut window = app.open_window(move |window, cx| {
            ReaderView::with_options(
                "Slides".into(),
                options,
                || {
                    Ok((3.try_into().unwrap(), |_| {
                        Ok(LoadedPage {
                            animation: None,
                            video: None,
                            vector: None,
                            pixel_aspect: 1.0,
                            name: "slide".into(),
                            sprites: Arc::new(LevelSprites::from_rgba(
                                1,
                                1,
                                vec![90, 60, 30, 255],
                                1,
                            )),
                        })
                    }))
                },
                window,
                cx,
            )
        });
        window.draw();
        let shown = |window: &TestAppWindow<ReaderView>| {
            window.read(|reader, _| reader.visible_page(0).unwrap().placement.index)
        };
        window.update(|reader, window, cx| {
            let play = CommandId::PlaySlideshow.spec().invocation(None).unwrap();
            assert!(reader.dispatch_registered(play, window, cx));
        });
        window.draw();
        window.update(|reader, window, cx| {
            let save = CommandId::ExportImageAs.spec().invocation(None).unwrap();
            assert!(reader.dispatch_registered(save, window, cx));
            assert!(reader.is_slideshow_playing());
            assert!(!reader.has_active_slideshow_timer());
        });
        app.background_executor()
            .advance_clock(Duration::from_secs(5));
        window.draw();
        assert_eq!(shown(&window), 0);

        let directory = tempfile::tempdir().unwrap();
        let saved = directory.path().join("slide.png");
        app.simulate_new_path_selection(|_| Some(saved.clone()));
        app.run_until_parked();
        assert!(image::open(&saved).is_ok());
        window.read(|reader, _| assert!(reader.has_active_slideshow_timer()));
        app.background_executor()
            .advance_clock(Duration::from_millis(550));
        window.draw();
        assert_eq!(shown(&window), 1);

        // A cancelled dialog lets playback go on too.
        window.update(|reader, window, cx| {
            let save = CommandId::ExportImageAs.spec().invocation(None).unwrap();
            assert!(reader.dispatch_registered(save, window, cx));
        });
        app.simulate_new_path_selection(|_| None);
        app.run_until_parked();
        app.background_executor()
            .advance_clock(Duration::from_millis(550));
        window.draw();
        assert_eq!(shown(&window), 2);
    }

    #[test]
    fn page_export_applies_auto_rotation_before_the_flip_and_keeps_effects() {
        let rgba = [
            [255, 0, 0, 255],
            [0, 255, 0, 255],
            [0, 0, 255, 255],
            [40, 40, 40, 255],
            [120, 120, 120, 255],
            [220, 220, 220, 255],
        ];
        let source = Arc::new(LevelSprites::from_rgba(3, 2, rgba.concat(), 1));
        let crop = Rect::from_size(3.0, 2.0);
        let mut transform = ViewTransform::default();
        let origin = Point::new(0.0, 0.0);
        transform.flip(FlipAxis::Horizontal, true, origin, origin);
        let layer = Layer {
            source,
            crop,
            source_to_device: transform.map(origin, 90.0),
        };
        let view = Scene::new(
            vec![Layer {
                source_to_device: Affine::IDENTITY,
                ..layer.clone()
            }],
            crop,
            Filter::Nearest,
            None,
        )
        .unwrap();
        let chain = EffectChain::new([EffectType::Monochrome.default_effect()]);
        let extent = layer.source_to_device.map_rect_bounds(&layer.crop);
        let frame = Frame {
            page: Page {
                name: "palette.png".into(),
                index: 0,
                layer: Some((layer, extent)),
            },
            view: Some(view),
            effects: Some(Effects {
                chain: chain.clone(),
                device: 2.0,
            }),
            filter: Filter::Nearest,
            revision: 0,
        };
        let scratch = tempfile::tempdir().unwrap();
        let path = scratch.path().join("page.png");
        save(frame, path.clone(), false).unwrap();
        let output = image::open(path).unwrap().into_rgba8();
        let transposed = Bgra8Image::from_fn(2, 3, |x, y| {
            let [r, g, b, a] = rgba[usize::try_from(x * 3 + y).unwrap()];
            [b, g, r, a]
        });
        let expected = apply_chain(&chain, &transposed, RenderScale::UNIT, NonZeroUsize::MIN);
        assert_ne!(expected, transposed);
        assert_eq!(output.dimensions(), (2, 3));
        for (x, y, pixel) in output.enumerate_pixels() {
            let [b, g, r, a] = expected.pixel(x, y);
            assert_eq!(pixel.0, [r, g, b, a]);
        }
    }
}
