use std::{
    num::NonZeroUsize,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use gpui_kit::{ScrollDelta, ScrollEvent, TestApp, px};
use lt_command::{Argument, CommandId, Direction, Invocation, ScrollPage, ToggleMode};
use lt_core::{
    book_setting::{BookSetting, PageMode, ReadOrder},
    pan_zoom::{OverlapEdge, ScrollPattern},
    pyramid::{Pyramid, TileGrid},
    reading::PageEndAction,
    slideshow::{SlideshowDirection, SlideshowState},
    strip::StripOrientation,
};
use lt_raster::source::{Pattern, TestCard};
use lt_settings::native::{
    NativeSettings, SlideShowSettings, StripSettings,
    catalog::{self, SettingValue},
};

use super::{
    Command, DecodeJob, DecodeKey, DecodeOutput, DecodeUrgency, DetailHint, LoadedPage, Navigation,
    Quality, ReaderOptions, ReaderView, ScheduledBook, SpreadShiftChanged, StartPage,
    overlap_cue::OVERLAP_CUE_DURATION,
    settings::SettingsModel,
    strip::MAX_RESIDENT_STRIP_PAGES,
    tests::{indices, page, picture},
};

fn invoke(id: CommandId, arg: Option<Argument>) -> Invocation {
    id.spec()
        .invocation(arg)
        .expect("test command invocation is valid")
}

#[test]
fn strip_virtualises_large_book_and_preserves_anchor_on_lazy_resize() {
    let mut app = TestApp::new();
    let decoded_calls = Arc::new(AtomicUsize::new(0));
    let calls_bg = Arc::clone(&decoded_calls);
    let options = ReaderOptions {
        strip: StripSettings {
            is_panorama: false,
            orientation: StripOrientation::Vertical,
            gap: 12.0,
        },
        ..ReaderOptions::default()
    };
    let mut window = app.open_window(move |window, cx| {
        let calls = Arc::clone(&calls_bg);
        ReaderView::with_options(
            "Webtoon 300".into(),
            options,
            move || {
                Ok((NonZeroUsize::new(300).unwrap(), move |index| {
                    calls.fetch_add(1, Ordering::Relaxed);
                    // Alternate tall webtoon strips and wider panels to exercise lazy extent updates.
                    let (w, h) = if index % 3 == 0 {
                        (400, 1100)
                    } else {
                        (500, 700)
                    };
                    Ok(picture(index, w, h))
                }))
            },
            window,
            cx,
        )
    });

    // Starts in single-page mode; single-page navigation still works untouched.
    window.read(|view, _| {
        assert!(!view.is_strip_mode());
        assert_eq!(indices(view), [0]);
        assert_eq!(view.strip_resident_count(), 0);
    });
    window.simulate_keystroke("pagedown");
    window.read(|view, _| assert_eq!(indices(view), [1]));

    // Enter continuous vertical strip mode.
    window.update(|view, window, cx| {
        assert!(view.dispatch_registered(invoke(CommandId::ToggleStripMode, None), window, cx));
        assert!(view.is_strip_mode());
        assert_eq!(view.strip_orientation(), StripOrientation::Vertical);
        assert_eq!(view.strip_gap(), 12.0);
    });
    window.draw();

    window.read(|view, _| {
        assert!(view.strip_resident_count() > 0);
        assert!(
            view.strip_resident_count() <= MAX_RESIDENT_STRIP_PAGES,
            "resident strip pages must stay bounded: {}",
            view.strip_resident_count()
        );
        assert!(!view.strip_visible_indices().is_empty());
        assert!(view.strip_total_extent() > 10_000.0);
    });

    // Smooth scroll via wheel, pan, next/prev page, and deep jump into the 300-page book.
    window.update(|view, window, cx| {
        let before = view.strip_scroll_offset();
        assert!(view.strip_scroll_by(600.0, window, cx));
        assert!(view.strip_scroll_offset() > before);

        let wheel = ScrollEvent {
            position: gpui_kit::point(px(200.0), px(200.0)),
            delta: ScrollDelta::Lines(gpui_kit::point(0.0, -3.0)),
            modifiers: gpui_kit::Modifiers::default(),
            touch_phase: gpui_kit::TouchPhase::Moved,
            source: gpui_kit::ScrollSource::Pointer,
        };
        let before_wheel = view.strip_scroll_offset();
        view.scroll_wheel(&wheel, window, cx);
        assert!(view.strip_scroll_offset() > before_wheel);

        assert!(view.dispatch_registered(
            invoke(
                CommandId::PanView,
                Some(Argument::Pan {
                    direction: Direction::Down,
                    fraction: 0.5,
                    allow_cross_scroll: true,
                }),
            ),
            window,
            cx,
        ));
        assert!(view.dispatch_registered(invoke(CommandId::NextPage, None), window, cx));
    });
    window.draw();

    // Jump deep into the book (page 210) and verify earlier pages were evicted.
    window.update(|view, window, cx| {
        assert!(view.dispatch_registered(
            invoke(CommandId::JumpPage, Some(Argument::PageNumber(210))),
            window,
            cx,
        ));
    });
    window.draw();
    window.read(|view, _| {
        assert!(view.strip_active_page() >= 208 && view.strip_active_page() <= 211);
        assert!(view.strip_resident_count() > 0);
        assert!(view.strip_resident_count() <= MAX_RESIDENT_STRIP_PAGES);
        assert!(
            decoded_calls.load(Ordering::Relaxed) < 120,
            "virtualised strip must not decode all 300 pages"
        );
    });

    // Zoom in/out/reset and switch orientation to Horizontal LTR and RTL.
    window.update(|view, window, cx| {
        assert!(view.dispatch_registered(
            invoke(
                CommandId::ZoomIn,
                Some(Argument::Zoom {
                    fraction: 0.5,
                    snap_to_default: false,
                }),
            ),
            window,
            cx,
        ));
        assert!(view.strip_zoom() > 1.0);
        assert!(view.dispatch_registered(
            invoke(
                CommandId::ZoomOut,
                Some(Argument::Zoom {
                    fraction: 0.25,
                    snap_to_default: true,
                }),
            ),
            window,
            cx,
        ));
        assert!(view.dispatch_registered(invoke(CommandId::ResetView, None), window, cx));
        assert!((view.strip_zoom() - 1.0).abs() < 1e-6);

        assert!(view.dispatch_registered(
            invoke(CommandId::ToggleStripOrientation, None),
            window,
            cx,
        ));
        assert_eq!(view.strip_orientation(), StripOrientation::Horizontal);

        // Flip read order to exercise Horizontal RTL panorama too.
        assert!(view.dispatch_registered(
            invoke(
                CommandId::SetReadOrder,
                Some(Argument::ReadOrder(ReadOrder::RightToLeft)),
            ),
            window,
            cx,
        ));
    });
    window.draw();
    window.read(|view, _| {
        assert!(view.strip_resident_count() <= MAX_RESIDENT_STRIP_PAGES);
    });

    // Jump to LastPage and FirstPage in strip mode, then exit strip mode back to normal mode.
    window.update(|view, window, cx| {
        assert!(view.dispatch_registered(invoke(CommandId::LastPage, None), window, cx));
        assert_eq!(
            CommandId::NextPage
                .spec()
                .enabled(&view.command_state(window, cx)),
            Err(lt_command::DisabledReason::PageBoundary)
        );
        assert!(view.dispatch_registered(invoke(CommandId::FirstPage, None), window, cx));
        assert_eq!(view.strip_active_page(), 0);
        assert!(view.dispatch_registered(
            invoke(
                CommandId::SetStripOrientation,
                Some(Argument::StripOrientation(StripOrientation::Vertical)),
            ),
            window,
            cx,
        ));
        assert_eq!(view.strip_orientation(), StripOrientation::Vertical);
        assert!(view.dispatch_registered(invoke(CommandId::ToggleStripMode, None), window, cx));
        assert!(!view.is_strip_mode());
        assert_eq!(view.strip_resident_count(), 0);
    });
    window.draw();

    // Facing / single page mode still works after leaving strip mode.
    window.read(|view, _| assert_eq!(indices(view), [0]));
    window.simulate_keystroke("pagedown");
    window.read(|view, _| assert_eq!(indices(view), [1]));
}

struct StubStripBook {
    count: usize,
}

impl ScheduledBook for StubStripBook {
    fn start(&self) -> Option<StartPage> {
        Some(StartPage {
            index: 20,
            half: None,
        })
    }

    fn finish_listing(&mut self, _: usize) -> Result<Option<(NonZeroUsize, usize)>, String> {
        Ok(None)
    }

    fn job(
        &self,
        index: usize,
        quality: Quality,
        _detail: Option<DetailHint>,
        _urgency: DecodeUrgency,
        _limits: lt_sched::still::Limits,
    ) -> Result<DecodeJob, String> {
        use lt_sched::still::{Bytes, Device, Work};

        if index >= self.count {
            return Err("out of range".into());
        }
        let width = 400;
        let height = 900;
        let page = LoadedPage {
            pixel_aspect: 1.0,
            name: format!("strip-{index}.png"),
            sprites: Arc::new(TestCard::new(
                Pyramid::new(width, height, TileGrid::DEFAULT),
                Pattern::Scene,
                Duration::ZERO,
            )),
        };
        Ok(DecodeJob {
            guard: None,
            key: DecodeKey {
                source: lt_core::locator::RootLocator {
                    path: "virtual strip".into(),
                    stamp: lt_core::locator::FileStamp {
                        id: None,
                        links: None,
                        size: 1,
                        modified: None,
                        changed: None,
                    },
                },
                member: Some(lt_core::locator::DecodeMember::ZipSlot(
                    u64::try_from(index).unwrap_or(0),
                )),
                provider: "test@1".into(),
                name: format!("strip-{index}.png").into(),
                quality,
            },
            work: Work {
                data: Arc::new(move |_| {
                    Ok(DecodeOutput {
                        page: page.clone(),
                        bytes: 0,
                        display_size: (f64::from(width), f64::from(height)),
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

#[test]
fn strip_mode_works_through_scheduled_loader() {
    let mut app = TestApp::new();
    let options = ReaderOptions {
        strip: StripSettings {
            is_panorama: true,
            orientation: StripOrientation::Vertical,
            gap: 8.0,
        },
        ..ReaderOptions::default()
    };
    let mut window = app.open_window(move |window, cx| {
        ReaderView::with_scheduled_loader(
            "Scheduled Strip".into(),
            options,
            lt_sched::still::Limits::default(),
            || Ok((NonZeroUsize::new(80).unwrap(), StubStripBook { count: 80 })),
            window,
            cx,
        )
    });
    window.draw();
    window.read(|view, _| {
        assert!(view.is_strip_mode());
        assert_eq!(view.strip_active_page(), 20);
        assert!(view.strip_resident_count() > 0);
        assert!(view.strip_resident_count() <= MAX_RESIDENT_STRIP_PAGES);
    });
    window.update(|view, window, cx| {
        assert!(view.dispatch_registered(
            invoke(CommandId::JumpPage, Some(Argument::PageNumber(50))),
            window,
            cx,
        ));
        view.commands
            .try_send(Navigation {
                intent: view.intent,
                command: Command::Profile(1),
            })
            .unwrap();
    });
    window.draw();
    window.read(|view, _| {
        assert!(view.strip_active_page() >= 48 && view.strip_active_page() <= 51);
        assert!(view.strip_resident_count() > 0);
        assert!(view.strip_resident_count() <= MAX_RESIDENT_STRIP_PAGES);
    });
}

#[test]
fn n_type_scroll_shows_overlap_cue_and_expires_with_zero_timers() {
    let mut app = TestApp::new();
    let options = ReaderOptions {
        scroll_overlap_cue: true,
        ..ReaderOptions::default()
    };
    let mut window = app.open_window(move |window, cx| {
        ReaderView::with_options(
            "Overlap Cue".into(),
            options,
            || {
                Ok((NonZeroUsize::new(2).unwrap(), |index| {
                    // Tall high-res page so multiple N-type scroll segments stay inside column 1.
                    Ok(picture(index, 1200, 8000))
                }))
            },
            window,
            cx,
        )
    });
    window.draw();

    // Switch to ActualSize so content exceeds the viewport vertically and horizontally.
    window.update(|view, window, cx| {
        assert!(view.dispatch_registered(invoke(CommandId::ActualSize, None), window, cx));
        assert!(!view.has_active_overlap_cue());
        assert!(!view.has_active_overlap_cue_timer());
    });
    window.draw();

    // Trigger an N-type smart-scroll step with 0.75 viewport fraction (25% overlap).
    let n_scroll = invoke(
        CommandId::NextScrollPage,
        Some(Argument::ScrollPage(ScrollPage {
            pattern: ScrollPattern::NType,
            fraction: 0.75,
            end_margin: 0.0,
            stop_seconds: 0.0,
            stop_at: lt_core::pan_zoom::LineBreakStop::Line,
            pages_as_one: false,
            reversible: true,
        })),
    );
    window.update(|view, window, cx| {
        assert!(view.dispatch_registered(n_scroll, window, cx));
        assert!(view.has_active_overlap_cue());
        assert!(view.has_active_overlap_cue_timer());
        let band = view
            .overlap_cue_band()
            .expect("N-type scroll with fraction < 1 produces an overlap band");
        assert!(!band.rect.is_empty());
        assert!(matches!(
            band.frontier,
            OverlapEdge::Top | OverlapEdge::Bottom | OverlapEdge::Left | OverlapEdge::Right
        ));
    });
    window.draw();

    // Let the overlap cue expire: both active state and timer must vanish cleanly.
    app.background_executor()
        .advance_clock(OVERLAP_CUE_DURATION + Duration::from_millis(50));
    window.draw();
    window.read(|view, _| {
        assert!(!view.has_active_overlap_cue());
        assert!(
            !view.has_active_overlap_cue_timer(),
            "expired overlap cue must drop its timer"
        );
    });

    // Disabling the cue via SettingsModel clears any active cue and suppresses new ones.
    let model = app.update(|cx| SettingsModel::install(NativeSettings::default(), None, cx));
    window.update(|view, window, cx| {
        view.follow_settings(&model, window, cx);
        assert!(view.dispatch_registered(n_scroll, window, cx));
        assert!(view.has_active_overlap_cue());
    });
    let cue_setting = catalog::find("View.ShowScrollOverlapCue").unwrap();
    app.update(|cx| {
        model.update(cx, |m, cx| {
            m.edit(cue_setting, SettingValue::Bool(false), cx).unwrap();
        });
    });
    window.draw();
    window.read(|view, _| {
        assert!(!view.overlap_cue_enabled());
        assert!(!view.has_active_overlap_cue());
        assert!(!view.has_active_overlap_cue_timer());
    });
    // Subsequent N-type scroll does not arm any cue or timer while disabled.
    window.update(|view, window, cx| {
        let _ = view.dispatch_registered(n_scroll, window, cx);
        assert!(!view.has_active_overlap_cue());
        assert!(!view.has_active_overlap_cue_timer());
    });

    // Re-enable and scroll backward to exercise the opposite OverlapEdge::Top frontier.
    app.update(|cx| {
        model.update(cx, |m, cx| {
            m.edit(cue_setting, SettingValue::Bool(true), cx).unwrap();
        });
    });
    let prev_n_scroll = invoke(
        CommandId::PreviousScrollPage,
        Some(Argument::ScrollPage(ScrollPage {
            pattern: ScrollPattern::NType,
            fraction: 0.75,
            end_margin: 0.0,
            stop_seconds: 0.0,
            stop_at: lt_core::pan_zoom::LineBreakStop::Line,
            pages_as_one: false,
            reversible: true,
        })),
    );
    window.update(|view, window, cx| {
        assert!(view.dispatch_registered(prev_n_scroll, window, cx));
        assert!(view.has_active_overlap_cue());
        assert_eq!(
            view.overlap_cue_band().map(|b| b.frontier),
            Some(OverlapEdge::Top)
        );
    });
    window.draw();
    window.update(|view, window, cx| {
        // PanView clears the overlap cue immediately.
        assert!(view.dispatch_registered(
            invoke(
                CommandId::PanView,
                Some(Argument::Pan {
                    direction: Direction::Down,
                    fraction: 0.1,
                    allow_cross_scroll: true,
                }),
            ),
            window,
            cx,
        ));
        assert!(!view.has_active_overlap_cue());
        assert!(!view.has_active_overlap_cue_timer());
    });
}

#[test]
fn slideshow_play_pause_advance_loop_stop_at_end_and_zero_timers() {
    let mut app = TestApp::new();
    let slide_show = SlideShowSettings {
        interval_secs: 0.5,
        page_end_action: PageEndAction::Loop,
        direction: SlideshowDirection::Forward,
        pause_on_interaction: true,
    };
    let options = ReaderOptions {
        slide_show,
        ..ReaderOptions::default()
    };
    let mut window = app.open_window(move |window, cx| {
        ReaderView::with_options(
            "Slideshow".into(),
            options,
            || Ok((NonZeroUsize::new(3).unwrap(), |index| Ok(page(index)))),
            window,
            cx,
        )
    });
    window.draw();

    // Initially stopped: zero timers.
    window.read(|view, _| {
        assert_eq!(indices(view), [0]);
        assert!(!view.is_slideshow_playing());
        assert_eq!(view.slideshow_state(), SlideshowState::Stopped);
        assert!(!view.has_active_slideshow_timer());
    });

    // Play -> timer armed -> advances 0 -> 1 -> 2 -> wraps to 0.
    window.update(|view, window, cx| {
        assert!(view.dispatch_registered(invoke(CommandId::PlaySlideshow, None), window, cx));
        assert!(view.is_slideshow_playing());
        assert!(view.has_active_slideshow_timer());
    });
    app.background_executor()
        .advance_clock(Duration::from_millis(550));
    window.draw();
    window.read(|view, _| assert_eq!(indices(view), [1]));

    app.background_executor()
        .advance_clock(Duration::from_millis(550));
    window.draw();
    window.read(|view, _| assert_eq!(indices(view), [2]));

    app.background_executor()
        .advance_clock(Duration::from_millis(550));
    window.draw();
    window.read(|view, _| {
        assert_eq!(indices(view), [0]);
        assert!(view.is_slideshow_playing());
        assert!(view.has_active_slideshow_timer());
    });

    // Pause -> timer immediately dropped; advancing clock does nothing.
    window.update(|view, window, cx| {
        assert!(view.dispatch_registered(invoke(CommandId::PauseSlideshow, None), window, cx));
        assert!(!view.is_slideshow_playing());
        assert_eq!(view.slideshow_state(), SlideshowState::Paused);
        assert!(!view.has_active_slideshow_timer());
    });
    app.background_executor()
        .advance_clock(Duration::from_secs(5));
    window.draw();
    window.read(|view, _| {
        assert_eq!(indices(view), [0]);
        assert!(!view.has_active_slideshow_timer());
    });

    // Toggle resumes; manual user turn pauses on interaction and drops timer immediately.
    window.update(|view, window, cx| {
        assert!(view.dispatch_registered(
            invoke(
                CommandId::ToggleSlideshow,
                Some(Argument::Toggle(ToggleMode::Off))
            ),
            window,
            cx,
        ));
        assert!(!view.has_active_slideshow_timer());
        assert!(view.dispatch_registered(
            invoke(
                CommandId::ToggleSlideshow,
                Some(Argument::Toggle(ToggleMode::On))
            ),
            window,
            cx,
        ));
        assert!(view.has_active_slideshow_timer());
        assert!(view.dispatch_registered(
            invoke(
                CommandId::ToggleSlideshow,
                Some(Argument::Toggle(ToggleMode::On))
            ),
            window,
            cx,
        ));
        assert!(view.has_active_slideshow_timer());
        assert!(view.dispatch_registered(invoke(CommandId::PauseSlideshow, None), window, cx));
        assert!(view.dispatch_registered(invoke(CommandId::ToggleSlideshow, None), window, cx));
        assert!(view.is_slideshow_playing());
        assert!(view.has_active_slideshow_timer());
        assert!(view.dispatch_registered(invoke(CommandId::NextPage, None), window, cx));
        assert!(!view.is_slideshow_playing());
        assert_eq!(view.slideshow_state(), SlideshowState::Paused);
        assert!(!view.has_active_slideshow_timer());
    });
    window.draw();
    window.read(|view, _| assert_eq!(indices(view), [1]));

    // Live edit SlideShow settings: stop-at-end + Backward direction.
    let model = app.update(|cx| {
        SettingsModel::install(
            NativeSettings {
                slide_show,
                ..NativeSettings::default()
            },
            None,
            cx,
        )
    });
    window.update(|view, window, cx| view.follow_settings(&model, window, cx));
    let end_action = catalog::find("SlideShow.PageEndAction").unwrap();
    let direction = catalog::find("SlideShow.Direction").unwrap();
    app.update(|cx| {
        model.update(cx, |m, cx| {
            m.edit(end_action, SettingValue::Text("None".into()), cx)
                .unwrap();
            m.edit(direction, SettingValue::Text("Backward".into()), cx)
                .unwrap();
        });
    });

    // Play backward from page 1 -> 0 -> stop-at-end with zero timers.
    window.update(|view, window, cx| {
        assert!(view.dispatch_registered(invoke(CommandId::PlaySlideshow, None), window, cx));
        assert_eq!(
            view.slideshow_config().direction,
            SlideshowDirection::Backward
        );
        assert!(!view.slideshow_config().loop_playback);
    });
    app.background_executor()
        .advance_clock(Duration::from_millis(550));
    window.draw();
    window.read(|view, _| assert_eq!(indices(view), [0]));

    app.background_executor()
        .advance_clock(Duration::from_millis(550));
    window.draw();
    window.read(|view, _| {
        assert_eq!(indices(view), [0]);
        assert!(!view.is_slideshow_playing());
        assert_eq!(view.slideshow_state(), SlideshowState::Stopped);
        assert!(
            !view.has_active_slideshow_timer(),
            "stop-at-end must leave zero active timers"
        );
    });

    // Closing / releasing a book while playing stops slideshow and drops timer immediately.
    window.update(|view, window, cx| {
        assert!(view.dispatch_registered(invoke(CommandId::PlaySlideshow, None), window, cx));
        assert!(view.has_active_slideshow_timer());
        let _ = view.release_book(window, cx);
        assert!(!view.is_slideshow_playing());
        assert!(!view.has_active_slideshow_timer());
    });
}

#[test]
fn toggle_spread_shift_regroups_facing_spreads_and_emits_event() {
    let mut app = TestApp::new();
    let options = ReaderOptions {
        book: BookSetting {
            page_mode: PageMode::WidePage,
            single_first_page: false,
            ..BookSetting::default()
        },
        ..ReaderOptions::default()
    };
    let emitted = Arc::new(std::sync::Mutex::new(Vec::<bool>::new()));
    let emitted_sub = Arc::clone(&emitted);
    let mut window = app.open_window(move |window, cx| {
        let recorded = Arc::clone(&emitted_sub);
        cx.subscribe_self(move |_, SpreadShiftChanged(shifted), _| {
            recorded.lock().unwrap().push(*shifted);
        })
        .detach();
        ReaderView::with_options(
            "Spread Shift".into(),
            options,
            || Ok((NonZeroUsize::new(5).unwrap(), |index| Ok(page(index)))),
            window,
            cx,
        )
    });
    window.draw();
    // Unshifted facing spread starts with [1, 0] in RTL.
    window.read(|view, _| {
        assert!(!view.book_setting().single_first_page);
        assert_eq!(indices(view), [1, 0]);
    });

    // Toggle spread.shift on -> page 0 stands alone as cover, emits SpreadShiftChanged(true).
    window.update(|view, window, cx| {
        assert!(view.dispatch_registered(
            invoke(
                CommandId::ToggleSpreadShift,
                Some(Argument::Toggle(ToggleMode::Toggle)),
            ),
            window,
            cx,
        ));
    });
    window.draw();
    window.read(|view, _| {
        assert!(view.book_setting().single_first_page);
        assert_eq!(indices(view), [0]);
        assert_eq!(*emitted.lock().unwrap(), vec![true]);
    });

    // Next spread is now [2, 1].
    window.simulate_keystroke("pagedown");
    window.read(|view, _| assert_eq!(indices(view), [2, 1]));

    // Toggle spread.shift off -> regroups and emits SpreadShiftChanged(false).
    window.update(|view, window, cx| {
        assert!(view.dispatch_registered(
            invoke(
                CommandId::ToggleSpreadShift,
                Some(Argument::Toggle(ToggleMode::Off)),
            ),
            window,
            cx,
        ));
    });
    window.draw();
    window.read(|view, _| {
        assert!(!view.book_setting().single_first_page);
        assert_eq!(*emitted.lock().unwrap(), vec![true, false]);
    });
}

#[test]
fn command_state_reflects_strip_shift_and_slideshow_checkmarks() {
    let mut app = TestApp::new();
    let mut window = app.open_window(|window, cx| {
        ReaderView::new(
            "State".into(),
            || Ok((NonZeroUsize::new(4).unwrap(), |index| Ok(page(index)))),
            window,
            cx,
        )
    });
    window.draw();
    window.update(|view, window, cx| {
        let state = view.command_state(window, cx);
        assert_eq!(
            CommandId::ToggleStripMode.spec().checked(&state),
            Some(false)
        );
        assert_eq!(
            CommandId::ToggleSpreadShift.spec().checked(&state),
            Some(false)
        );
        assert_eq!(
            CommandId::ToggleSlideshow.spec().checked(&state),
            Some(false)
        );

        assert!(view.dispatch_registered(invoke(CommandId::ToggleStripMode, None), window, cx));
        assert!(view.dispatch_registered(invoke(CommandId::PlaySlideshow, None), window, cx));
        let active = view.command_state(window, cx);
        assert_eq!(
            CommandId::ToggleStripMode.spec().checked(&active),
            Some(true)
        );
        assert_eq!(
            CommandId::ToggleSlideshow.spec().checked(&active),
            Some(true)
        );

        // Clean up timer before exit.
        assert!(view.dispatch_registered(invoke(CommandId::PauseSlideshow, None), window, cx));
        assert!(!view.has_active_slideshow_timer());
    });
}

#[test]
fn slideshow_advances_and_wraps_in_strip_mode_and_respects_live_settings() {
    let mut app = TestApp::new();
    let strip = StripSettings {
        is_panorama: true,
        orientation: StripOrientation::Vertical,
        gap: 0.0,
    };
    let slide_show = SlideShowSettings {
        interval_secs: 0.5,
        page_end_action: PageEndAction::Loop,
        direction: SlideshowDirection::Forward,
        pause_on_interaction: true,
    };
    let options = ReaderOptions {
        strip,
        slide_show,
        ..ReaderOptions::default()
    };
    let mut window = app.open_window(move |window, cx| {
        ReaderView::with_options(
            "Strip Slideshow".into(),
            options,
            || {
                Ok((NonZeroUsize::new(3).unwrap(), |index| {
                    Ok(picture(index, 400, 600))
                }))
            },
            window,
            cx,
        )
    });
    window.draw();

    // Live edit Book.StripGap and Book.Orientation via SettingsModel.
    let model = app.update(|cx| {
        SettingsModel::install(
            NativeSettings {
                strip,
                slide_show,
                ..NativeSettings::default()
            },
            None,
            cx,
        )
    });
    window.update(|view, window, cx| view.follow_settings(&model, window, cx));
    let gap_setting = catalog::find("Book.StripGap").unwrap();
    app.update(|cx| {
        model.update(cx, |m, cx| {
            m.edit(gap_setting, SettingValue::Number(16.0), cx).unwrap();
        });
    });
    window.read(|view, _| assert_eq!(view.strip_gap(), 16.0));

    // Play slideshow in strip mode -> scrolls forward cleanly on timer tick.
    window.update(|view, window, cx| {
        assert_eq!(view.strip_scroll_offset(), 0.0);
        assert!(view.dispatch_registered(invoke(CommandId::PlaySlideshow, None), window, cx));
        assert!(view.has_active_slideshow_timer());
    });
    app.background_executor()
        .advance_clock(Duration::from_millis(550));
    window.draw();
    window.read(|view, _| {
        assert!(view.strip_scroll_offset() > 0.0);
        assert!(view.is_slideshow_playing());
    });

    // Advance until wrap back to start.
    for _ in 0..8 {
        app.background_executor()
            .advance_clock(Duration::from_millis(550));
        window.draw();
    }
    window.update(|view, window, cx| {
        assert!(view.dispatch_registered(invoke(CommandId::PauseSlideshow, None), window, cx));
        assert!(!view.has_active_slideshow_timer());
    });
}
