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

use gpui_kit::{Context, Task, Window};
use lt_format_api::vector_size;
use lt_raster::source::SpriteSource;

use super::ReaderView;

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

    /// Renders the vector page at longest edge `edge`, within `allowance` bytes
    /// of working memory; `cancelled` stops the render.
    ///
    /// # Errors
    ///
    /// Why the re-render did not complete; the previous sprites stay on screen.
    fn render(
        &self,
        edge: u32,
        allowance: u64,
        cancelled: &Arc<AtomicBool>,
    ) -> Result<Arc<dyn SpriteSource>, String>;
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

/// One debounced vector re-render in flight; dropping it cancels it.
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
        slot: usize,
        page_index: usize,
        edge: u32,
        source: Arc<dyn PageVector>,
        allowance: u64,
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
            let rendering = Arc::clone(&stopped);
            let result = executor
                .spawn(async move { source.render(edge, allowance, &rendering) })
                .await;
            if stopped.load(Ordering::Relaxed) {
                return;
            }
            let _ = view.update_in(cx, |view, window, cx| match result {
                Ok(sprites) => {
                    view.install_vector_sprites(slot, page_index, edge, sprites, window, cx);
                }
                Err(_) => {
                    view.clear_vector_render(slot, page_index, edge);
                }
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
mod tests {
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

    #[test]
    fn zoomed_vector_page_rerenders_sharply_and_keeps_intrinsic_layout() {
        use std::sync::Mutex;

        use gpui_kit::TestApp;
        use lt_command::CommandId;
        use lt_core::pyramid::{Pyramid, TileGrid};
        use lt_raster::source::{Pattern, TestCard};

        use crate::reader::LoadedPage;

        struct FakeVector {
            intrinsic: (u32, u32),
            requested: Arc<Mutex<Vec<u32>>>,
        }

        impl PageVector for FakeVector {
            fn intrinsic_size(&self) -> (u32, u32) {
                self.intrinsic
            }

            fn render(
                &self,
                edge: u32,
                _allowance: u64,
                _cancelled: &Arc<AtomicBool>,
            ) -> Result<Arc<dyn SpriteSource>, String> {
                self.requested.lock().unwrap().push(edge);
                let (w, h) = vector_size(self.intrinsic.0, self.intrinsic.1, edge);
                Ok(Arc::new(TestCard::new(
                    Pyramid::new(w, h, TileGrid::DEFAULT),
                    Pattern::Scene,
                    Duration::ZERO,
                )))
            }
        }

        let requested = Arc::new(Mutex::new(Vec::new()));
        let fake = Arc::new(FakeVector {
            intrinsic: (64, 64),
            requested: Arc::clone(&requested),
        });
        let mut app = TestApp::new();
        app.update(|cx| cx.set_reduce_motion(true));
        let mut window = app.open_window(|window, cx| {
            ReaderView::new(
                "Svg".into(),
                move || {
                    let fake = Arc::clone(&fake);
                    Ok((1.try_into().unwrap(), move |index| {
                        Ok(LoadedPage {
                            pixel_aspect: 1.0,
                            name: format!("svg {index}"),
                            sprites: Arc::new(TestCard::new(
                                Pyramid::new(64, 64, TileGrid::DEFAULT),
                                Pattern::Scene,
                                Duration::ZERO,
                            )),
                            animation: None,
                            vector: Some(Arc::clone(&fake) as _),
                        })
                    }))
                },
                window,
                cx,
            )
        });
        app.run_until_parked();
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
