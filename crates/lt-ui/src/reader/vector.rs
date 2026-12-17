//! Vector pages (RFC 0163). A page rendered from vectors carries a
//! [`PageVector`] beside its intrinsic-size pyramid. When the reader zooms past
//! [`RERENDER_THRESHOLD`] device pixels per rendered pixel, it schedules a
//! debounced background re-render at the needed long edge (capped at
//! [`MAX_VECTOR_EDGE`] and [`MAX_VECTOR_BYTES`]) and replaces the page's
//! sprites while keeping its intrinsic layout size.

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;

use gpui_kit::{BackgroundExecutor, Context, Task, Window};
use lt_format_api::vector_size;
use lt_raster::source::SpriteSource;
use lt_sched::still::{Demand, Group, Limits};

use super::ReaderView;
use super::decode::{
    DecodeCredit, DecodeFailure, DecodeJob, DecodeService, Fetch, SeedTile, TileClient,
};
use crate::page::render_top_sprite;

/// Maximum rendered edge in pixels (matches the host's 16,384 px cap).
pub const MAX_VECTOR_EDGE: u32 = 16_384;
/// Maximum rendered frame allocation (64 MiB RGBA8, matches `FRAME_BYTES`).
pub const MAX_VECTOR_BYTES: u64 = 64 << 20;
/// Re-render when the drawn edge exceeds the rendered edge by more than 25%.
const RERENDER_THRESHOLD: f64 = 1.25;
/// Wait for zoom steps to settle before starting a vector re-render.
const DEBOUNCE: Duration = Duration::from_millis(80);
/// Quantize requested edges so small scale nudges share one render.
const QUANTUM: u32 = 64;

/// A vector page that can re-render sharply at a larger edge off the UI thread.
pub trait PageVector: Send + Sync {
    /// Intrinsic pixel dimensions at 100% scale.
    fn intrinsic_size(&self) -> (u32, u32);

    /// The provider's dimensions used to size a raster request.
    fn raster_size(&self) -> (u32, u32) {
        self.intrinsic_size()
    }

    /// Prepares a leased decode of the vector page at longest edge `edge`.
    ///
    /// # Errors
    ///
    /// Why the re-render did not complete; the previous sprites stay on screen.
    fn job(
        &self,
        edge: u32,
        credit: Option<DecodeCredit>,
        limits: Limits,
    ) -> Result<DecodeJob, String>;
}

pub(super) struct RenderedVector {
    pub(super) sprites: Arc<dyn SpriteSource>,
    pub(super) top: SeedTile,
    pub(super) tiles: Option<TileClient>,
}

async fn render(
    source: &dyn PageVector,
    edge: u32,
    service: Option<DecodeService>,
    executor: &BackgroundExecutor,
    stopped: &Arc<AtomicBool>,
) -> Result<RenderedVector, DecodeFailure> {
    let client = service.map(|service| service.client());
    let limits = client
        .as_ref()
        .map_or_else(Limits::default, super::decode::Client::limits);
    let mut credit = None;
    loop {
        if stopped.load(Ordering::Relaxed) {
            return Err(DecodeFailure::Page("SVG render cancelled".into()));
        }
        let job = source
            .job(edge, credit, limits)
            .map_err(DecodeFailure::Page)?;
        let reserved = job.work.bytes;
        let result = if let Some(client) = &client {
            client.submit(
                0,
                true,
                vec![Fetch {
                    job,
                    demand: Demand {
                        group: Group::VisibleRefinement,
                        deadline: client.now(),
                        earliest: Duration::ZERO,
                        after: Vec::new(),
                        distance: 0,
                    },
                }],
            );
            let ready = client
                .ready
                .recv()
                .await
                .map_err(|_| DecodeFailure::Page("Decode service stopped".into()))?;
            ready.value.map(|pixels| {
                let (page, top) = client.page(&pixels);
                RenderedVector {
                    sprites: page.expect("leased vector has pixels").sprites,
                    top,
                    tiles: Some(client.tile_service().tiles(pixels.key().clone())),
                }
            })
        } else {
            let cancel = Arc::clone(stopped);
            executor
                .spawn(async move {
                    let sprites = (job.work.data)(cancel, Default::default())?.page.sprites;
                    let top = render_top_sprite(sprites.as_ref());
                    Ok(RenderedVector {
                        sprites,
                        top,
                        tiles: None,
                    })
                })
                .await
        };
        match result {
            Err(DecodeFailure::Credit { bytes, .. }) if bytes.exceeds(reserved) => {
                credit = Some(credit.map_or(bytes, |previous| previous.merge(bytes)));
            }
            other => return other,
        }
    }
}

/// Largest vector long edge up to `max_edge` whose RGBA8 raster fits
/// `max_bytes`.
#[must_use]
pub fn max_edge_within(intrinsic: (u32, u32), max_edge: u32, max_bytes: u64) -> u32 {
    if intrinsic.0 == 0 || intrinsic.1 == 0 || max_edge == 0 || max_bytes < 4 {
        return 0;
    }
    let fits = |edge: u32| {
        let (w, h) = vector_size(intrinsic.0, intrinsic.1, edge);
        u64::from(w).saturating_mul(u64::from(h)).saturating_mul(4) <= max_bytes
    };
    if fits(max_edge) {
        return max_edge;
    }
    let (mut lo, mut hi) = (1u32, max_edge);
    while lo < hi {
        let mid = lo + (hi - lo).div_ceil(2);
        if fits(mid) {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    lo
}

/// Next target edge to re-render at, or `None` when the current raster is
/// already sharp enough or at the cap. Never requests an edge smaller than
/// `current_edge`.
#[must_use]
pub(crate) fn desired_edge(
    intrinsic: (u32, u32),
    current_edge: u32,
    drawn_edge: f64,
) -> Option<u32> {
    if !drawn_edge.is_finite() || drawn_edge <= 0.0 || intrinsic.0 == 0 || intrinsic.1 == 0 {
        return None;
    }
    let cap = max_edge_within(intrinsic, MAX_VECTOR_EDGE, MAX_VECTOR_BYTES);
    if cap == 0 || current_edge >= cap {
        return None;
    }
    if drawn_edge <= f64::from(current_edge) * RERENDER_THRESHOLD {
        return None;
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let needed = (drawn_edge.ceil().min(f64::from(cap)) as u32).max(1);
    let target = needed.div_ceil(QUANTUM).saturating_mul(QUANTUM).min(cap);
    (target > current_edge).then_some(target)
}

/// One attempt at a zoom target; dropping it cancels an in-flight render.
pub(super) struct VectorRender {
    pub(super) edge: u32,
    cancelled: Arc<AtomicBool>,
    _task: Task<()>,
}

impl Drop for VectorRender {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }
}

impl VectorRender {
    pub(super) fn start(
        page_index: usize,
        edge: u32,
        source: Arc<dyn PageVector>,
        service: Option<DecodeService>,
        window: &mut Window,
        cx: &mut Context<ReaderView>,
    ) -> Self {
        let cancelled = Arc::new(AtomicBool::new(false));
        let stopped = Arc::clone(&cancelled);
        let executor = cx.background_executor().clone();
        let task = cx.spawn_in(window, async move |view, cx| {
            executor.timer(DEBOUNCE).await;
            if stopped.load(Ordering::Relaxed) {
                return;
            }
            let result = render(source.as_ref(), edge, service, &executor, &stopped).await;
            // Keep the attempt on failure until zoom selects a new target.
            let Ok(rendered) = result else {
                return;
            };
            if stopped.load(Ordering::Relaxed) {
                return;
            }
            let _ = view.update_in(cx, |view, window, cx| {
                view.install_vector_sprites(page_index, edge, rendered, window, cx);
            });
        });
        Self {
            edge,
            cancelled,
            _task: task,
        }
    }
}

#[cfg(test)]
pub(super) fn fake_vector_job(
    edge: u32,
    render: impl Fn() -> Result<Arc<dyn SpriteSource>, DecodeFailure> + Send + Sync + 'static,
) -> DecodeJob {
    use std::path::PathBuf;

    use lt_core::locator::{FileStamp, RootLocator};
    use lt_sched::still::{Bytes, Device, Work};

    use super::{DecodeKey, DecodeOutput, LoadedPage, Quality};

    let frame = u64::from(edge) * u64::from(edge) * 4;
    let data = Arc::new(move |_, _| {
        Ok(DecodeOutput {
            page: LoadedPage {
                pixel_aspect: 1.0,
                name: "SVG".into(),
                sprites: render()?,
                animation: None,
                video: None,
                vector: None,
            },
            bytes: frame * 2,
            detail: None,
            display_size: (64.0, 64.0),
        })
    });
    DecodeJob {
        key: DecodeKey {
            source: RootLocator {
                path: PathBuf::from("/test.svg"),
                stamp: FileStamp {
                    id: None,
                    links: None,
                    size: 0,
                    modified: None,
                    changed: None,
                },
            },
            member: None,
            provider: "test".into(),
            name: "SVG".into(),
            quality: Quality::Scaled(edge),
        },
        guard: None,
        work: Work {
            data,
            device: Device::Memory,
            service: 0,
            cpu: 1,
            bytes: Bytes {
                input: 0,
                scratch: 0,
                output: frame * 2 + (1 << 20),
            },
        },
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use gpui_kit::{TestApp, TestAppWindow};
    use lt_command::CommandId;
    use lt_core::pyramid::{Pyramid, TileGrid};
    use lt_raster::source::{Pattern, TestCard};

    use crate::reader::LoadedPage;

    use super::*;

    #[test]
    fn desired_edge_triggers_past_threshold_quantizes_and_respects_caps() {
        // Square 100x100 SVG caps at 4096x4096 (64 MiB RGBA8).
        assert_eq!(
            max_edge_within((100, 100), MAX_VECTOR_EDGE, MAX_VECTOR_BYTES),
            4096
        );
        // Very wide 16:1 SVG hits the 16,384 px edge cap before 64 MiB.
        assert_eq!(
            max_edge_within((1600, 100), MAX_VECTOR_EDGE, MAX_VECTOR_BYTES),
            16_384
        );
        // At or below 1.25x current edge, no re-render.
        assert_eq!(desired_edge((100, 100), 100, 100.0), None);
        assert_eq!(desired_edge((100, 100), 100, 125.0), None);
        // Above 1.25x, rounds up to 64 px quantum.
        assert_eq!(desired_edge((100, 100), 100, 126.0), Some(128));
        assert_eq!(desired_edge((100, 100), 100, 400.0), Some(448));
        // Never re-renders smaller than current edge.
        assert_eq!(desired_edge((100, 100), 512, 200.0), None);
        // Caps at 4096 for square images, then stops requesting.
        assert_eq!(desired_edge((100, 100), 512, 10_000.0), Some(4096));
        assert_eq!(desired_edge((100, 100), 4096, 10_000.0), None);
    }

    struct FakeVector {
        requested: Arc<Mutex<Vec<u32>>>,
        max_edge: u32,
    }

    impl PageVector for FakeVector {
        fn intrinsic_size(&self) -> (u32, u32) {
            (64, 64)
        }

        fn job(
            &self,
            edge: u32,
            _credit: Option<DecodeCredit>,
            _limits: Limits,
        ) -> Result<DecodeJob, String> {
            let max_edge = self.max_edge;
            let requested = Arc::clone(&self.requested);
            Ok(fake_vector_job(edge, move || {
                requested.lock().unwrap().push(edge);
                if edge > max_edge {
                    return Err(DecodeFailure::Page(
                        "test renderer exceeded its allowance".into(),
                    ));
                }
                Ok(card(edge))
            }))
        }
    }

    fn card(edge: u32) -> Arc<dyn SpriteSource> {
        Arc::new(TestCard::new(
            Pyramid::new(edge, edge, TileGrid::DEFAULT),
            Pattern::Scene,
            Duration::ZERO,
        ))
    }

    fn open_vector(
        app: &mut TestApp,
        max_edge: u32,
    ) -> (TestAppWindow<ReaderView>, Arc<Mutex<Vec<u32>>>) {
        let requested = Arc::new(Mutex::new(Vec::new()));
        let fake = Arc::new(FakeVector {
            requested: Arc::clone(&requested),
            max_edge,
        });
        app.update(|cx| cx.set_reduce_motion(true));
        let window = app.open_window(|window, cx| {
            ReaderView::new(
                "Svg".into(),
                move || {
                    let fake = Arc::clone(&fake);
                    Ok((1.try_into().unwrap(), move |index| {
                        Ok(LoadedPage {
                            pixel_aspect: 1.0,
                            name: format!("svg {index}"),
                            sprites: card(64),
                            animation: None,
                            video: None,
                            vector: Some(Arc::clone(&fake) as _),
                        })
                    }))
                },
                window,
                cx,
            )
        });
        app.run_until_parked();
        (window, requested)
    }

    fn finish_debounce(app: &mut TestApp) {
        app.background_executor().advance_clock(DEBOUNCE);
        app.run_until_parked();
    }

    #[test]
    fn obsolete_zoom_cancels_and_a_failed_edge_waits_for_a_new_target() {
        let mut app = TestApp::new();
        let (mut window, requested) = open_vector(&mut app, 320);
        let plan = |window: &mut TestAppWindow<ReaderView>, edge| {
            window.update(|view, window, cx| view.sync_vectors(&[Some(edge), None], window, cx));
        };
        plan(&mut window, 400.0);
        plan(&mut window, 64.0);
        finish_debounce(&mut app);
        assert!(
            requested.lock().unwrap().is_empty(),
            "zoom out cancelled the queued render"
        );

        for _ in 0..3 {
            plan(&mut window, 400.0);
            finish_debounce(&mut app);
        }
        assert_eq!(
            *requested.lock().unwrap(),
            [448],
            "a redraw repeated the failed target"
        );
        assert_eq!(
            window.read(|view, _| view.visible_page(0).unwrap().vector_edge),
            64
        );

        plan(&mut window, 300.0);
        finish_debounce(&mut app);
        assert_eq!(*requested.lock().unwrap(), [448, 320]);
        assert_eq!(
            window.read(|view, _| view.visible_page(0).unwrap().vector_edge),
            320
        );
    }

    #[test]
    fn an_inflight_vector_render_follows_its_page_across_slots() {
        let mut app = TestApp::new();
        let (mut window, requested) = open_vector(&mut app, MAX_VECTOR_EDGE);
        window.update(|view, window, cx| {
            view.sync_vectors(&[Some(300.0), None], window, cx);
            view.visible.push(None);
            view.visible.swap(0, 1);
        });
        finish_debounce(&mut app);
        assert_eq!(*requested.lock().unwrap(), [320]);
        assert_eq!(
            window.read(|view, _| view.visible_page(1).unwrap().vector_edge),
            320
        );
    }

    #[test]
    fn a_scheduled_svg_refinement_respects_the_pinned_preview_budget() {
        for (megabytes, fits) in [(2, false), (4, true)] {
            let mut app = TestApp::new();
            let service = app.update(|cx| {
                DecodeService::shared(
                    cx,
                    Limits {
                        decoded: megabytes << 20,
                        ..Limits::default()
                    },
                )
            });
            let client = service.client();
            let mut job = fake_vector_job(64, || Ok(card(64)));
            job.key.quality = crate::reader::Quality::Preview;
            client.submit(
                0,
                true,
                vec![Fetch {
                    job,
                    demand: Demand {
                        group: Group::VisiblePreview,
                        deadline: Duration::ZERO,
                        earliest: Duration::ZERO,
                        after: Vec::new(),
                        distance: 0,
                    },
                }],
            );
            app.run_until_parked();
            let preview = client.ready.try_recv().unwrap().value.unwrap();
            let executor = app.background_executor().clone();
            let requested = Arc::new(Mutex::new(Vec::new()));
            let source = FakeVector {
                requested: Arc::clone(&requested),
                max_edge: 512,
            };
            let (reply, result) = async_channel::bounded(1);
            app.update(|cx| {
                cx.spawn(async move |_| {
                    let stopped = Arc::new(AtomicBool::new(false));
                    let value = render(&source, 320, Some(service), &executor, &stopped).await;
                    let _ = reply.try_send(value);
                })
                .detach()
            });
            app.run_until_parked();
            let result = result.try_recv().unwrap();
            if fits {
                let rendered = result.unwrap();
                assert_eq!(rendered.sprites.pyramid().width(), 320);
                assert!(rendered.tiles.is_some());
                assert_eq!(*requested.lock().unwrap(), [320]);
            } else {
                assert!(matches!(result, Err(DecodeFailure::Page(_))));
                assert!(requested.lock().unwrap().is_empty());
            }
            let (old, _) = client.page(&preview);
            assert_eq!(old.unwrap().sprites.pyramid().width(), 64);
        }
    }

    #[test]
    fn zoomed_vector_page_rerenders_sharply_and_keeps_intrinsic_layout() {
        let mut app = TestApp::new();
        let (mut window, requested) = open_vector(&mut app, MAX_VECTOR_EDGE);
        window.draw();
        // Default Fit scales a 64x64 SVG up to fill the window (> 1.25x 64).
        app.background_executor()
            .advance_clock(DEBOUNCE + Duration::from_millis(20));
        app.run_until_parked();
        window.draw();
        let (first_edge, detail_size) = window.read(|v, cx| {
            let page = v.visible_page(0).unwrap();
            let pyramid = page.model.read(cx).source().pyramid();
            (pyramid.width().max(pyramid.height()), page.detail_size)
        });
        assert!(
            first_edge > 64,
            "expected zoomed vector edge > 64, got {first_edge}"
        );
        assert_eq!(detail_size, Some((64, 64)));

        // Zoom in further -> triggers an even sharper render.
        window.update(|view, window, cx| {
            let zoom_in = CommandId::ZoomIn.spec().invocation(None).unwrap();
            for _ in 0..4 {
                let _ = view.dispatch_registered(zoom_in, window, cx);
            }
        });
        window.draw();
        app.background_executor()
            .advance_clock(DEBOUNCE + Duration::from_millis(20));
        app.run_until_parked();
        window.draw();
        let zoomed_edge = window.read(|v, cx| {
            let pyramid = v.visible_page(0).unwrap().model.read(cx).source().pyramid();
            pyramid.width().max(pyramid.height())
        });
        assert!(zoomed_edge > first_edge, "{zoomed_edge} <= {first_edge}");
        let count_after_zoom_in = requested.lock().unwrap().len();

        // Zooming back out must not re-render smaller.
        window.update(|view, window, cx| {
            let zoom_out = CommandId::ZoomOut.spec().invocation(None).unwrap();
            for _ in 0..6 {
                let _ = view.dispatch_registered(zoom_out, window, cx);
            }
        });
        window.draw();
        app.background_executor()
            .advance_clock(DEBOUNCE + Duration::from_millis(20));
        app.run_until_parked();
        window.draw();
        assert_eq!(requested.lock().unwrap().len(), count_after_zoom_in);
    }
}
