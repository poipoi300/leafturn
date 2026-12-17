//! Animated pages (RFC 0163). A page whose first bytes show it animates
//! carries a [`PageAnimation`] beside its still. While the page is on screen
//! in page or spread mode, its container's `Image.Standard` switch is on and
//! the system asks for no reduced motion, an actor plays it. The actor opens
//! the page once, decodes each frame off the UI thread as the clock reaches
//! it, and hands the frame to the page's atlas, which draws it over the
//! still. Stopping drops the actor, and the page shows its still again: the
//! first frame.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use gpui_kit::{BackgroundExecutor, Context, RenderImage, Task, Window};
use lt_format_api::Description;
use lt_format_host::animation::{
    AnimationSettings, Clock, Container, FrameBytes, Playback, Player, Residency,
};
use lt_raster::image::Bgra8Image;
use lt_settings::native::ImageStandardSettings;

use super::ReaderView;
use crate::page::{AtlasState, render_image};

/// One page's frames, decoded in turn from one open session.
pub trait AnimationFrames: Send {
    /// The frames' size, timing and play count.
    fn description(&self) -> &Description;

    /// Frame `index`, composited, oriented and colour-managed as the page's
    /// still is, so that frame 0 matches it pixel for pixel.
    ///
    /// # Errors
    ///
    /// The provider's failure, as text for the page.
    fn frame(&mut self, index: usize) -> Result<Bgra8Image, String>;
}

/// A page that may animate, opened for playback off the UI thread.
pub trait PageAnimation: Send + Sync {
    /// The container its first bytes show, which a setting may forbid.
    fn container(&self) -> Container;

    /// Opens the page for playback. Its session must fit `allowance` bytes
    /// of working memory; `cancelled` stops its reads.
    ///
    /// # Errors
    ///
    /// Why the page does not play: the source, the budget, or a page that
    /// is not an animation after all. The still stays on screen.
    fn open(
        &self,
        allowance: u64,
        cancelled: &Arc<AtomicBool>,
    ) -> Result<Box<dyn AnimationFrames>, String>;
}

/// Which containers may animate, from the `Image.Standard` settings.
#[must_use]
pub const fn animation_settings(standard: &ImageStandardSettings) -> AnimationSettings {
    AnimationSettings {
        gif: standard.is_animated_gif_enabled,
        png: standard.is_animated_png_enabled,
        webp: standard.is_animated_webp_enabled,
    }
}

/// A frame the atlas draws: its pixels, shared with the player that keeps
/// it resident.
#[derive(Clone)]
pub(crate) struct FrameImage(pub(crate) Arc<RenderImage>);

impl FrameBytes for FrameImage {
    fn bytes(&self) -> u64 {
        image_bytes(&self.0)
    }
}

pub(crate) fn image_bytes(image: &RenderImage) -> u64 {
    image.as_bytes(0).map_or(0, |bytes| bytes.len() as u64)
}

/// The executor's clock, which tests drive by hand.
#[derive(Clone)]
struct ExecutorClock {
    executor: BackgroundExecutor,
    origin: Instant,
}

impl Clock for ExecutorClock {
    fn now(&self) -> Duration {
        self.executor.now().saturating_duration_since(self.origin)
    }
}

/// How the player keeps frames within what is left of `allowance` once the
/// session's own working set is counted, or `None` when not even a ring of
/// frames fits.
fn residency(description: &Description, allowance: u64) -> Option<Residency> {
    // Frames reach the atlas as BGRA at the page's size, whatever the
    // provider's own format.
    let frame_bytes = u64::from(description.width) * u64::from(description.height) * 4;
    let left = allowance.saturating_sub(description.peak_working_set);
    Residency::plan_within(description.frames.len(), frame_bytes, left)
}

/// Maximum frame edge eligible for single-image animation playback.
pub(super) const MAX_EDGE: u32 = 4096;

/// One page's playback, which stops when dropped.
pub(super) struct Animation {
    cancelled: Arc<AtomicBool>,
    _task: Task<()>,
}

impl Drop for Animation {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }
}

impl Animation {
    /// Opens `source` within `allowance` bytes and plays it into `atlas`.
    /// A page that does not open, or whose frames do not fit, keeps its
    /// still; an animation that ends rests on its last frame.
    pub(super) fn start(
        source: Arc<dyn PageAnimation>,
        allowance: u64,
        atlas: Rc<RefCell<AtlasState>>,
        window: &mut Window,
        cx: &mut Context<ReaderView>,
    ) -> Self {
        let cancelled = Arc::new(AtomicBool::new(false));
        let stopped = Arc::clone(&cancelled);
        let executor = cx.background_executor().clone();
        let task = cx.spawn_in(window, async move |view, cx| {
            let opening = Arc::clone(&stopped);
            let opened = executor
                .spawn(async move { source.open(allowance, &opening) })
                .await;
            let Ok(mut frames) = opened else {
                return;
            };
            let description = frames.description().clone();
            let Some(residency) = residency(&description, allowance) else {
                return;
            };
            let clock = ExecutorClock {
                executor: executor.clone(),
                origin: executor.now(),
            };
            let mut player =
                Player::with_residency(&description, Playback::Playing, clock.clone(), residency);
            let mut shown = None;
            loop {
                let decoding = Arc::clone(&stopped);
                let (back, outcome) = executor
                    .spawn(async move {
                        let outcome = player
                            .frame(|index| {
                                if decoding.load(Ordering::Relaxed) {
                                    return Err(String::from("stopped"));
                                }
                                let image = frames.frame(index)?;
                                Ok(FrameImage(Arc::new(render_image(image))))
                            })
                            .map(|(index, frame)| (index, Arc::clone(&frame.0)));
                        let released = player.take_released();
                        ((player, frames), (outcome, released))
                    })
                    .await;
                (player, frames) = back;
                if stopped.load(Ordering::Relaxed) {
                    return;
                }
                let (outcome, released) = outcome;
                // A frame that fails leaves the one before on screen; the
                // player tries it again when it is next due.
                let fresh = match outcome {
                    Ok((index, image)) if shown != Some(index) => {
                        shown = Some(index);
                        Some(image)
                    }
                    _ => None,
                };
                let updated = view.update_in(cx, |_, window, cx| {
                    let mut atlas = atlas.borrow_mut();
                    if cx.reduce_motion() {
                        atlas.clear_frames(window);
                        cx.notify();
                        return false;
                    }
                    atlas.forget_frames(released.iter().map(|frame| &frame.0), window);
                    if let Some(image) = fresh {
                        atlas.offer_frame(image);
                        cx.notify();
                    }
                    true
                });
                if !matches!(updated, Ok(true)) {
                    return;
                }
                let Some(due) = player.next_change() else {
                    return;
                };
                executor.timer(due.saturating_sub(clock.now())).await;
            }
        });
        Self {
            cancelled,
            _task: task,
        }
    }
}

#[cfg(test)]
mod tests {
    use lt_format_api::{
        AlphaMode, Blend, ColorInfo, DecodeModes, Disposal, FrameTiming, PixelFormat, PlayCount,
    };

    use super::*;

    fn description(width: u32, height: u32, frames: usize, peak: u64) -> Description {
        Description {
            width,
            height,
            format: PixelFormat::Rgba8,
            alpha: AlphaMode::Straight,
            frames: vec![
                FrameTiming {
                    delay_ms: 50,
                    disposal: Disposal::None,
                    blend: Blend::Over,
                };
                frames
            ],
            plays: PlayCount::Forever,
            page_count: 0,
            orientation: 0,
            icc_profile: None,
            color: ColorInfo::default(),
            modes: DecodeModes::default(),
            vector: false,
            peak_working_set: peak,
        }
    }

    #[test]
    fn frames_fit_what_the_session_leaves_of_the_allowance() {
        let mib = 1 << 20;
        // 512 square frames are 1 MiB each.
        let ten = description(512, 512, 10, 2 * mib);
        assert_eq!(residency(&ten, 12 * mib), Some(Residency::Indexed));
        assert_eq!(residency(&ten, 12 * mib - 1), Some(Residency::Ring));
        assert_eq!(residency(&ten, 5 * mib), Some(Residency::Ring));
        assert_eq!(residency(&ten, 5 * mib - 1), None);
        // A session larger than the allowance leaves nothing.
        assert_eq!(residency(&description(1, 1, 2, 64 * mib), mib), None);
    }

    #[test]
    fn each_switch_allows_its_own_container() {
        let standard = ImageStandardSettings {
            is_animated_gif_enabled: false,
            is_animated_png_enabled: true,
            is_animated_webp_enabled: false,
        };
        let settings = animation_settings(&standard);
        assert!(!settings.allows(Container::Gif));
        assert!(settings.allows(Container::Png));
        assert!(!settings.allows(Container::Webp));
        assert_eq!(
            animation_settings(&ImageStandardSettings::default()),
            AnimationSettings::default()
        );
    }

    use std::sync::Mutex;

    use gpui_kit::TestApp;
    use lt_command::CommandId;
    use lt_core::pyramid::{Pyramid, TileGrid};
    use lt_raster::source::{Pattern, TestCard};
    use lt_settings::native::{
        NativeSettings,
        catalog::{self, SettingValue},
    };

    use crate::reader::{LoadedPage, ReaderOptions, settings::SettingsModel};

    struct FakeAnimation {
        container: Container,
        description: Description,
        colors: Vec<[u8; 4]>,
        opens: Arc<Mutex<usize>>,
        decoded: Arc<Mutex<Vec<usize>>>,
        cancelled_flags: Arc<Mutex<Vec<Arc<AtomicBool>>>>,
    }

    struct FakeFrames {
        description: Description,
        colors: Vec<[u8; 4]>,
        decoded: Arc<Mutex<Vec<usize>>>,
    }

    impl AnimationFrames for FakeFrames {
        fn description(&self) -> &Description {
            &self.description
        }

        fn frame(&mut self, index: usize) -> Result<Bgra8Image, String> {
            self.decoded.lock().unwrap().push(index);
            let bgra = self.colors[index];
            let (w, h) = (self.description.width, self.description.height);
            Ok(Bgra8Image::from_fn(w, h, |_, _| bgra))
        }
    }

    impl PageAnimation for FakeAnimation {
        fn container(&self) -> Container {
            self.container
        }

        fn open(
            &self,
            _allowance: u64,
            cancelled: &Arc<AtomicBool>,
        ) -> Result<Box<dyn AnimationFrames>, String> {
            *self.opens.lock().unwrap() += 1;
            self.cancelled_flags
                .lock()
                .unwrap()
                .push(Arc::clone(cancelled));
            Ok(Box::new(FakeFrames {
                description: self.description.clone(),
                colors: self.colors.clone(),
                decoded: Arc::clone(&self.decoded),
            }))
        }
    }

    struct FakeFixture {
        source: Arc<FakeAnimation>,
        opens: Arc<Mutex<usize>>,
        cancelled_flags: Arc<Mutex<Vec<Arc<AtomicBool>>>>,
    }

    fn fake_animation(
        container: Container,
        width: u32,
        height: u32,
        colors: Vec<[u8; 4]>,
        plays: PlayCount,
        peak: u64,
    ) -> FakeFixture {
        let mut desc = description(width, height, colors.len(), peak);
        desc.plays = plays;
        let opens = Arc::new(Mutex::new(0));
        let decoded = Arc::new(Mutex::new(Vec::new()));
        let cancelled_flags = Arc::new(Mutex::new(Vec::new()));
        let source = Arc::new(FakeAnimation {
            container,
            description: desc,
            colors,
            opens: Arc::clone(&opens),
            decoded,
            cancelled_flags: Arc::clone(&cancelled_flags),
        });
        FakeFixture {
            source,
            opens,
            cancelled_flags,
        }
    }

    fn animated_page(
        index: usize,
        width: u32,
        height: u32,
        animation: Option<Arc<dyn PageAnimation>>,
    ) -> LoadedPage {
        LoadedPage {
            pixel_aspect: 1.0,
            name: format!("page {index}"),
            sprites: Arc::new(TestCard::new(
                Pyramid::new(width, height, TileGrid::DEFAULT),
                Pattern::Scene,
                Duration::ZERO,
            )),
            animation,
            vector: None,
        }
    }

    fn drawn_first_pixel(view: &ReaderView) -> Option<[u8; 4]> {
        let atlas = view.visible_page(0)?.atlas.borrow();
        let img = atlas.drawn_frame()?;
        let bytes = img.as_bytes(0)?;
        Some([bytes[0], bytes[1], bytes[2], bytes[3]])
    }

    #[test]
    fn animated_page_plays_frames_on_schedule_and_rests_on_last_frame() {
        let colors = vec![[0, 0, 255, 255], [0, 255, 0, 255], [255, 0, 0, 255]];
        let FakeFixture {
            source: fake,
            opens,
            ..
        } = fake_animation(
            Container::Gif,
            16,
            16,
            colors.clone(),
            PlayCount::Times(1),
            1024,
        );
        let mut app = TestApp::new();
        app.update(|cx| cx.set_reduce_motion(false));
        let mut window = app.open_window(|window, cx| {
            ReaderView::new(
                "Anim".into(),
                move || {
                    let fake = Arc::clone(&fake);
                    Ok((1.try_into().unwrap(), move |index| {
                        Ok(animated_page(index, 16, 16, Some(Arc::clone(&fake) as _)))
                    }))
                },
                window,
                cx,
            )
        });
        app.run_until_parked();
        window.draw();
        app.run_until_parked();
        window.draw();
        assert_eq!(*opens.lock().unwrap(), 1);
        assert_eq!(window.read(|v, _| drawn_first_pixel(v)), Some(colors[0]));

        // Advance 55ms -> frame 1.
        app.background_executor()
            .advance_clock(Duration::from_millis(55));
        app.run_until_parked();
        window.draw();
        assert_eq!(window.read(|v, _| drawn_first_pixel(v)), Some(colors[1]));

        // Advance another 55ms -> frame 2 (final frame of 1 play).
        app.background_executor()
            .advance_clock(Duration::from_millis(55));
        app.run_until_parked();
        window.draw();
        assert_eq!(window.read(|v, _| drawn_first_pixel(v)), Some(colors[2]));

        // Advance well past end: rests on frame 2 without restarting.
        app.background_executor()
            .advance_clock(Duration::from_secs(1));
        app.run_until_parked();
        window.draw();
        assert_eq!(window.read(|v, _| drawn_first_pixel(v)), Some(colors[2]));
        assert_eq!(*opens.lock().unwrap(), 1);
    }

    #[test]
    fn disabling_container_setting_or_reduced_motion_stops_and_releases_frames() {
        let colors = vec![[0, 0, 255, 255], [0, 255, 0, 255]];
        let FakeFixture {
            source: fake,
            opens,
            cancelled_flags,
        } = fake_animation(
            Container::Webp,
            16,
            16,
            colors.clone(),
            PlayCount::Forever,
            1024,
        );
        let mut app = TestApp::new();
        app.update(|cx| cx.set_reduce_motion(false));
        let model = app.update(|cx| SettingsModel::install(NativeSettings::default(), None, cx));
        let mut window = app.open_window(|window, cx| {
            ReaderView::new(
                "Settings".into(),
                move || {
                    let fake = Arc::clone(&fake);
                    Ok((1.try_into().unwrap(), move |index| {
                        Ok(animated_page(index, 16, 16, Some(Arc::clone(&fake) as _)))
                    }))
                },
                window,
                cx,
            )
        });
        app.run_until_parked();
        window.draw();
        app.run_until_parked();
        window.draw();
        assert_eq!(window.read(|v, _| drawn_first_pixel(v)), Some(colors[0]));
        assert!(
            window.read(|v, _| v.visible_page(0).unwrap().atlas.borrow().resident_frames()) >= 1
        );

        // Toggle Image.Standard.IsAnimatedWebpEnabled off live.
        let webp_switch = catalog::find("Image.Standard.IsAnimatedWebpEnabled").unwrap();
        app.update(|cx| {
            model.update(cx, |m, cx| {
                m.edit(webp_switch, SettingValue::Bool(false), cx).unwrap();
            });
        });
        app.run_until_parked();
        window.draw();
        assert_eq!(window.read(|v, _| drawn_first_pixel(v)), None);
        assert_eq!(
            window.read(|v, _| v.visible_page(0).unwrap().atlas.borrow().resident_frames()),
            0
        );
        assert!(cancelled_flags.lock().unwrap()[0].load(Ordering::Relaxed));

        // Re-enable -> playback starts again.
        app.update(|cx| {
            model.update(cx, |m, cx| {
                m.edit(webp_switch, SettingValue::Bool(true), cx).unwrap();
            });
        });
        app.run_until_parked();
        window.draw();
        app.run_until_parked();
        window.draw();
        assert_eq!(*opens.lock().unwrap(), 2);
        assert_eq!(window.read(|v, _| drawn_first_pixel(v)), Some(colors[0]));

        // Turn OS reduced motion on -> stops and releases atlas frames.
        app.update(|cx| cx.set_reduce_motion(true));
        app.background_executor()
            .advance_clock(Duration::from_millis(60));
        app.run_until_parked();
        window.draw();
        assert_eq!(window.read(|v, _| drawn_first_pixel(v)), None);
        assert_eq!(
            window.read(|v, _| v.visible_page(0).unwrap().atlas.borrow().resident_frames()),
            0
        );
    }

    #[test]
    fn navigating_away_cancels_animation_and_releases_atlas_frames() {
        let colors = vec![[0, 0, 255, 255], [0, 255, 0, 255]];
        let FakeFixture {
            source: fake,
            cancelled_flags,
            ..
        } = fake_animation(
            Container::Png,
            16,
            16,
            colors.clone(),
            PlayCount::Forever,
            1024,
        );
        let mut app = TestApp::new();
        app.update(|cx| cx.set_reduce_motion(false));
        let mut window = app.open_window(|window, cx| {
            let options = ReaderOptions::default();
            ReaderView::with_options(
                "Nav".into(),
                options,
                move || {
                    let fake = Arc::clone(&fake);
                    Ok((2.try_into().unwrap(), move |index| {
                        let anim = (index == 0).then(|| Arc::clone(&fake) as _);
                        Ok(animated_page(index, 16, 16, anim))
                    }))
                },
                window,
                cx,
            )
        });
        app.run_until_parked();
        window.draw();
        app.run_until_parked();
        window.draw();
        let page0_atlas = window.read(|v, _| Rc::clone(&v.visible_page(0).unwrap().atlas));
        assert!(page0_atlas.borrow().resident_frames() >= 1);

        // Turn to page 1 (a still) and finish any transition.
        window.update(|view, window, cx| {
            let next = CommandId::NextPage.spec().invocation(None).unwrap();
            let _ = view.dispatch_registered(next, window, cx);
        });
        app.background_executor()
            .advance_clock(Duration::from_secs(1));
        app.run_until_parked();
        window.draw();
        assert!(cancelled_flags.lock().unwrap()[0].load(Ordering::Relaxed));
        assert_eq!(page0_atlas.borrow().resident_frames(), 0);
    }

    #[test]
    fn ring_residency_drops_evicted_frames_from_atlas() {
        // 6 frames of 64x64 BGRA = 16 KiB each (96 KiB total).
        // Allowance = 64 KiB -> cannot index all 6 frames, selects 3-slot Ring.
        let colors = vec![
            [10, 0, 0, 255],
            [20, 0, 0, 255],
            [30, 0, 0, 255],
            [40, 0, 0, 255],
            [50, 0, 0, 255],
            [60, 0, 0, 255],
        ];
        let FakeFixture { source: fake, .. } = fake_animation(
            Container::Gif,
            64,
            64,
            colors.clone(),
            PlayCount::Forever,
            0,
        );
        let mut app = TestApp::new();
        app.update(|cx| cx.set_reduce_motion(false));
        let mut window = app.open_window(|window, cx| {
            let mut view = ReaderView::new(
                "Ring".into(),
                move || {
                    let fake = Arc::clone(&fake);
                    Ok((1.try_into().unwrap(), move |index| {
                        Ok(animated_page(index, 64, 64, Some(Arc::clone(&fake) as _)))
                    }))
                },
                window,
                cx,
            );
            view.animation_allowance = 64 * 1024;
            view
        });
        app.run_until_parked();
        window.draw();
        app.run_until_parked();
        window.draw();
        for expected in &colors {
            assert_eq!(window.read(|v, _| drawn_first_pixel(v)), Some(*expected));
            let resident =
                window.read(|v, _| v.visible_page(0).unwrap().atlas.borrow().resident_frames());
            assert!(
                resident <= 3,
                "ring residency must evict old frames from atlas, held {resident}"
            );
            app.background_executor()
                .advance_clock(Duration::from_millis(55));
            app.run_until_parked();
            window.draw();
        }
    }

    #[test]
    fn scheduled_loader_preserves_animation_and_vector_handles_through_decode_service() {
        use std::path::PathBuf;

        use lt_core::locator::{FileStamp, RootLocator};
        use lt_sched::still::{Bytes, Device, Limits, Work};

        use crate::reader::decode::{
            DecodeJob, DecodeKey, DecodeOutput, DecodeUrgency, DetailHint, Quality, ScheduledBook,
        };
        use crate::reader::vector::PageVector;

        struct StubVector;
        impl PageVector for StubVector {
            fn intrinsic_size(&self) -> (u32, u32) {
                (64, 64)
            }
            fn render(
                &self,
                edge: u32,
                _allowance: u64,
                _cancelled: &Arc<AtomicBool>,
            ) -> Result<Arc<dyn lt_raster::source::SpriteSource>, String> {
                Ok(Arc::new(TestCard::new(
                    Pyramid::new(edge, edge, TileGrid::DEFAULT),
                    Pattern::Scene,
                    Duration::ZERO,
                )))
            }
        }

        struct StubBook {
            anim: Arc<FakeAnimation>,
        }

        impl ScheduledBook for StubBook {
            fn finish_listing(
                &mut self,
                _anchor: usize,
            ) -> Result<Option<(std::num::NonZeroUsize, usize)>, String> {
                Ok(None)
            }

            fn job(
                &self,
                index: usize,
                quality: Quality,
                _detail: Option<DetailHint>,
                _urgency: DecodeUrgency,
                _limits: Limits,
            ) -> Result<DecodeJob, String> {
                let anim = (index == 0).then(|| Arc::clone(&self.anim) as _);
                let vector = (index == 1).then(|| Arc::new(StubVector) as Arc<dyn PageVector>);
                Ok(DecodeJob {
                    guard: None,
                    key: DecodeKey {
                        source: RootLocator {
                            path: PathBuf::from(format!("/stub/{index}")),
                            stamp: FileStamp {
                                id: None,
                                links: None,
                                size: 1,
                                modified: None,
                                changed: None,
                            },
                        },
                        member: None,
                        provider: Arc::from("stub"),
                        name: Arc::from(format!("page-{index}")),
                        quality,
                    },
                    work: Work {
                        device: Device::Local(0),
                        service: 0,
                        cpu: 1,
                        bytes: Bytes {
                            input: 1024,
                            scratch: 1024,
                            output: 2 << 20,
                        },
                        data: Arc::new(move |_| {
                            Ok(DecodeOutput {
                                page: LoadedPage {
                                    pixel_aspect: 1.0,
                                    name: format!("page-{index}"),
                                    sprites: Arc::new(TestCard::new(
                                        Pyramid::new(64, 64, TileGrid::DEFAULT),
                                        Pattern::Scene,
                                        Duration::ZERO,
                                    )),
                                    animation: anim.clone(),
                                    vector: vector.clone(),
                                },
                                bytes: 64 * 64 * 4,
                                display_size: (64.0, 64.0),
                                detail: None,
                            })
                        }),
                    },
                })
            }
        }

        let colors = vec![[0, 0, 255, 255], [0, 255, 0, 255]];
        let FakeFixture { source: fake, .. } = fake_animation(
            Container::Gif,
            64,
            64,
            colors.clone(),
            PlayCount::Forever,
            1024,
        );
        let mut app = TestApp::new();
        app.update(|cx| cx.set_reduce_motion(false));
        let mut window = app.open_window(|window, cx| {
            ReaderView::with_scheduled_loader(
                "Scheduled".into(),
                ReaderOptions::default(),
                Limits::default(),
                move || Ok((2.try_into().unwrap(), StubBook { anim: fake })),
                window,
                cx,
            )
        });
        let deadline = Instant::now() + Duration::from_secs(2);
        while window.read(|v, _| drawn_first_pixel(v)) != Some(colors[0]) {
            if Instant::now() >= deadline {
                let diag = window.read(|v, _| {
                    format!(
                        "loading={} status={:?} visible={} p0={:?}",
                        v.loading,
                        v.status,
                        v.visible.len(),
                        v.visible_page(0).map(|p| (
                            p.placement.index,
                            p.animation_source.is_some(),
                            p.animation.is_some(),
                            p.drawn.is_some(),
                            drawn_first_pixel(v),
                        ))
                    )
                });
                panic!("scheduled animation did not start: {diag}");
            }
            app.run_until_parked();
            window.draw();
            std::thread::sleep(Duration::from_millis(2));
        }
        app.background_executor()
            .advance_clock(Duration::from_millis(55));
        app.run_until_parked();
        window.draw();
        assert_eq!(window.read(|v, _| drawn_first_pixel(v)), Some(colors[1]));

        // Turn to page 1 (vector) and verify it keeps its vector source and sharpens.
        window.update(|view, window, cx| {
            let next = CommandId::NextPage.spec().invocation(None).unwrap();
            let _ = view.dispatch_registered(next, window, cx);
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            app.background_executor()
                .advance_clock(Duration::from_millis(50));
            app.run_until_parked();
            window.draw();
            let edge = window.read(|v, cx| {
                let page = v.visible_page(0)?;
                if page.placement.index != 1 || page.vector_source.is_none() {
                    return None;
                }
                let p = page.model.read(cx).source().pyramid();
                Some(p.width().max(p.height()))
            });
            if let Some(edge) = edge
                && edge > 64
            {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "scheduled vector page did not preserve vector_source and sharpen > 64"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}
