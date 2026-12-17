//! Document pages in the CPU compositor: a rotated, nearest-neighbour or
//! effected view of a PDF-like page composites from tiles its worker renders
//! at the displayed resolution, not from an upscaled whole-page raster.

use std::{
    collections::HashSet,
    num::NonZeroUsize,
    sync::{Arc, Mutex, atomic::AtomicBool},
    thread,
    time::{Duration, Instant},
};

use gpui_kit::{TestApp, TestAppWindow};
use lt_core::{
    book_setting::BookSetting,
    effect::{EffectLayer, EffectProfile, EffectProfiles, EffectStack, EffectType},
    locator::{DecodeMember, FileStamp, RootLocator},
    pyramid::{Pyramid, TileGrid, TileKey},
};
use lt_raster::{
    image::Bgra8Image,
    source::{SpriteSource, TileRead},
};
use lt_sched::still::{Bytes, Device, Limits, Work};
use lt_settings::native::NativeSettings;

use super::{
    LoadedPage, ReaderOptions, ReaderStretch, ReaderView, StretchMode, StretchPolicy,
    decode::{DecodeJob, DecodeKey, DecodeOutput, DecodeUrgency, DetailHint, ScheduledBook},
};
use crate::reader::{Quality, settings::SettingsModel};

/// Level 0 is 4096 px square and the page's 100% size 1024 px, so level 2
/// is the page at actual size.
const CEILING: u32 = 4096;
const LAYOUT: u32 = 1024;
/// The resident whole-page raster covers level 3 and coarser.
const BASE_LEVEL: u8 = 3;
const GREY: [u8; 4] = [128, 128, 128, 255];
const MIB: u64 = 1 << 20;

/// The fine tiles the worker was asked for.
type Asked = Arc<Mutex<HashSet<TileKey>>>;

/// A page in the shape of the PDF reader's `DocumentSprites`: `sprite`
/// resamples a flat grey whole-page raster at every level, finer levels need
/// a worker read, and only that read draws the page's four-pixel black and
/// white stripes.
struct StripedDocument {
    pyramid: Pyramid,
    asked: Asked,
    /// Whether the worker fails every read.
    broken: bool,
}

impl SpriteSource for StripedDocument {
    fn pyramid(&self) -> &Pyramid {
        &self.pyramid
    }

    fn layout_size(&self) -> Option<(u32, u32)> {
        Some((LAYOUT, LAYOUT))
    }

    fn sprite(&self, _: TileKey) -> Bgra8Image {
        let edge = self.pyramid.grid().sprite_edge();
        Bgra8Image::filled(edge, edge, GREY)
    }

    fn tile_read(&self, key: TileKey) -> Option<TileRead> {
        (key.level < BASE_LEVEL).then_some(TileRead {
            input: 1,
            scratch: 1,
            volume: 7,
            serial: true,
        })
    }

    fn decode_sprite(&self, key: TileKey, _: &Arc<AtomicBool>) -> Result<Bgra8Image, String> {
        if key.level >= BASE_LEVEL {
            return Ok(self.sprite(key));
        }
        self.asked.lock().unwrap().insert(key);
        if self.broken {
            return Err("the worker stopped".into());
        }
        let grid = self.pyramid.grid();
        let edge = grid.sprite_edge();
        let tile = self.pyramid.tile_rect(key);
        Ok(Bgra8Image::from_fn(edge, edge, |x, _| {
            let column = (tile.x + x).saturating_sub(grid.gutter());
            let ink = if (column / 4).is_multiple_of(2) {
                0
            } else {
                255
            };
            [ink, ink, ink, 255]
        }))
    }
}

/// A one-page book of [`StripedDocument`], decoded through the scheduler.
struct Book {
    asked: Asked,
    broken: bool,
}

impl ScheduledBook for Book {
    fn finish_listing(&mut self, _: usize) -> Result<Option<(NonZeroUsize, usize)>, String> {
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
        let asked = Arc::clone(&self.asked);
        let broken = self.broken;
        Ok(DecodeJob {
            key: DecodeKey {
                source: RootLocator {
                    path: "document".into(),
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
                name: format!("page {index}").into(),
                quality,
            },
            guard: None,
            work: Work {
                device: Device::Local(1),
                data: Arc::new(move |_, _| {
                    Ok(DecodeOutput {
                        page: LoadedPage {
                            animation: None,
                            video: None,
                            vector: None,
                            pixel_aspect: 1.0,
                            name: format!("page {index}"),
                            sprites: Arc::new(StripedDocument {
                                pyramid: Pyramid::new(CEILING, CEILING, TileGrid::DEFAULT),
                                asked: Arc::clone(&asked),
                                broken,
                            }),
                        },
                        bytes: MIB,
                        display_size: (f64::from(LAYOUT), f64::from(LAYOUT)),
                        detail: None,
                    })
                }),
                service: 0,
                cpu: 1,
                bytes: Bytes {
                    input: MIB,
                    scratch: MIB,
                    output: 2 * MIB,
                },
            },
        })
    }
}

/// Effect profile 1 turns the view monochrome, which keeps the page's
/// stripes.
fn monochrome() -> NativeSettings {
    NativeSettings {
        effect_profiles: EffectProfiles {
            id_counter: 1,
            profiles: vec![
                EffectProfile::default(),
                EffectProfile {
                    id: 1,
                    name: "Mono".into(),
                    effects: EffectStack {
                        enabled: true,
                        layers: vec![EffectLayer {
                            enabled: true,
                            effect: Some(EffectType::Monochrome.default_effect()),
                        }],
                    },
                },
            ],
        },
        ..NativeSettings::default()
    }
}

fn open(app: &mut TestApp, broken: bool, profile: i32) -> (TestAppWindow<ReaderView>, Asked) {
    app.update(|cx| {
        cx.set_reduce_motion(true);
        SettingsModel::install(monochrome(), None, cx);
    });
    let asked = Asked::default();
    let book = Book {
        asked: Arc::clone(&asked),
        broken,
    };
    let mut window = app.open_window(move |window, cx| {
        ReaderView::with_scheduled_loader(
            "Document".into(),
            ReaderOptions {
                book: BookSetting {
                    effect_profile_id: profile,
                    ..BookSetting::default()
                },
                stretch: ReaderStretch {
                    policy: StretchPolicy {
                        mode: StretchMode::ActualSize,
                        ..StretchPolicy::default()
                    },
                    ..ReaderStretch::default()
                },
                ..ReaderOptions::default()
            },
            Limits::default(),
            move || Ok((1.try_into().unwrap(), book)),
            window,
            cx,
        )
    });
    // A small window keeps each debug-build composite quick.
    window.simulate_resize(gpui_kit::size(gpui_kit::px(360.0), gpui_kit::px(280.0)));
    window.update(|_, window, cx| window.bounds_changed(cx));
    // Let the opening view rest and finish its tiles, so none of them is
    // asked for after a test starts counting. A composited view asks for its
    // tiles only once it has rested, so it must have settled too, and stay
    // idle across two runs so a request made as it settled is counted.
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut idle_runs = 0;
    while idle_runs < 2 {
        run(app, &mut window, Duration::from_millis(20));
        let idle = window.read(|view, cx| {
            let compositor = &view.transforms.compositor;
            let rested = compositor.scene_source().is_none() || compositor.presented().1;
            rested
                && view
                    .visible_page(0)
                    .is_some_and(|page| page.model.read(cx).in_flight() == 0)
        });
        idle_runs = if idle { idle_runs + 1 } else { 0 };
        assert!(
            Instant::now() < deadline,
            "the opening view never rested with its tiles"
        );
    }
    (window, asked)
}

/// Runs the reader, its decode service and the compositor for `time` of
/// test clock, in real time too: the decode service works on threads of its
/// own.
fn run(app: &mut TestApp, window: &mut TestAppWindow<ReaderView>, time: Duration) {
    let end = Instant::now() + time;
    loop {
        app.advance_clock(Duration::from_millis(5));
        app.run_until_parked();
        window.draw();
        if Instant::now() >= end {
            break;
        }
        thread::sleep(Duration::from_millis(1));
    }
}

/// The darkest and lightest grey in the opaque part of the composite on
/// screen, and whether it is at full resolution.
fn contrast(window: &TestAppWindow<ReaderView>) -> (u8, u8, bool) {
    window.read(|view, _| {
        let compositor = &view.transforms.compositor;
        let image = compositor.shown().expect("a composite is on screen");
        let (low, high) = image
            .as_bytes(0)
            .unwrap()
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|pixel| pixel[3] == 255)
            .fold((u8::MAX, u8::MIN), |(low, high), pixel| {
                (low.min(pixel[1]), high.max(pixel[1]))
            });
        (low, high, compositor.presented().1)
    })
}

/// Runs until the settled composite shows the page's stripes.
fn wait_until_sharp(app: &mut TestApp, window: &mut TestAppWindow<ReaderView>, view: &str) {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        run(app, window, Duration::from_millis(20));
        let (low, high, settled) = contrast(window);
        if settled && low < 40 && high > 215 {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "{view:?}: the composite shows {low}..={high} (settled: {settled}), not the page's stripes"
        );
    }
}

/// Zooms in one step about the view's centre.
fn zoom_in(window: &mut TestAppWindow<ReaderView>) {
    let command = lt_command::resolve_neeview("ViewScaleUp")
        .unwrap()
        .invocation(None)
        .unwrap()
        .unwrap();
    assert!(window.update(|view, window, cx| view.dispatch_view(command, window, cx)));
    window.draw();
}

/// Opens the page at actual size, applies `keys`, then zooms in so it is
/// shown finer than at first. The composite first samples the resident
/// raster, and tiles are only asked for once the view rests. Then they
/// sharpen it, and the worker is asked for the displayed level's tiles and
/// no others.
fn composites_from_display_resolution_tiles(keys: &str, profile: i32) {
    let mut app = TestApp::new();
    let (mut window, asked) = open(&mut app, false, profile);
    asked.lock().unwrap().clear();
    if !keys.is_empty() {
        window.simulate_keystroke(keys);
    }
    zoom_in(&mut window);
    let (low, high, settled) = contrast(&window);
    assert_eq!((low, high, settled), (128, 128, false), "{keys:?}");
    wait_until_sharp(&mut app, &mut window, keys);
    let asked = asked.lock().unwrap();
    let level = asked
        .iter()
        .next()
        .expect("the worker was asked for tiles")
        .level;
    assert!(level < BASE_LEVEL);
    assert!(asked.iter().all(|key| key.level == level), "{asked:?}");
}

#[test]
fn rotated_document_composites_from_display_resolution_tiles() {
    composites_from_display_resolution_tiles("]", 0);
}

#[test]
fn nearest_neighbour_document_composites_from_display_resolution_tiles() {
    composites_from_display_resolution_tiles("n", 0);
}

#[test]
fn effected_document_composites_from_display_resolution_tiles() {
    composites_from_display_resolution_tiles("", 1);
}

#[test]
fn a_document_whose_worker_fails_still_composites_its_resident_raster() {
    let mut app = TestApp::new();
    let (mut window, asked) = open(&mut app, true, 0);
    asked.lock().unwrap().clear();
    window.simulate_keystroke("]");
    zoom_in(&mut window);
    let deadline = Instant::now() + Duration::from_secs(20);
    while !(contrast(&window).2 && !asked.lock().unwrap().is_empty()) {
        assert!(Instant::now() < deadline, "the view never rested");
        run(&mut app, &mut window, Duration::from_millis(20));
    }
    // Every tile fails, and the settled view keeps the resident raster.
    run(&mut app, &mut window, Duration::from_millis(100));
    assert_eq!(contrast(&window), (128, 128, true));
}
