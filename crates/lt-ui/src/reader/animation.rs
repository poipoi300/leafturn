//! Animated pages (RFC 0163). A page whose first bytes show it animates
//! carries a [`PageAnimation`] beside its still. While the page is on screen
//! in page or spread mode, its container's `Image.Standard` switch is on and
//! the system asks for no reduced motion, an actor plays it. The actor opens
//! the page once, decodes each frame off the UI thread as the clock reaches
//! it, and hands the frame to the page's atlas, which draws it over the
//! still. Stopping drops the actor and restores the still image.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gpui_kit::{BackgroundExecutor, Context, RenderImage, Task, Window};
use lt_format_api::Description;
use lt_format_host::animation::{
    AnimationSettings, Clock, Container, FrameBytes, Playback, Player, RING_SLOTS, Residency,
};
use lt_raster::image::Bgra8Image;
use lt_sched::still::{Bytes, Device, Work};
use lt_settings::native::ImageStandardSettings;

use super::ReaderView;
use super::decode::{DecodeFailure, DecodeService, MotionLease, MotionWork};
use crate::page::{AtlasState, render_image};

/// One page's frames, decoded in turn from one open session.
pub trait AnimationFrames: Send {
    /// The frames' size, timing and play count.
    fn description(&self) -> &Description;

    /// Frame `index`, composited and presented with the still's orientation
    /// and colour transform.
    ///
    /// # Errors
    ///
    /// The provider's failure, as text for the page.
    fn frame(&mut self, index: usize) -> Result<Bgra8Image, String>;

    /// Temporary host conversion bytes beyond what the provider needs.
    fn conversion_workspace(&self) -> u64 {
        0
    }
}

/// What a scheduled animation open reads and keeps.
#[derive(Clone)]
pub struct AnimationInput {
    /// Device that supplies bytes to the decoder.
    pub device: Device,
    /// Bytes needed to open the encoded source.
    pub input: u64,
    /// Encoded archive bytes kept by the open session.
    pub retained: u64,
    /// Read guard used to quarantine a stuck serial mount.
    pub guard: Option<Arc<dyn lt_core::read_guard::ReadGuard>>,
}

impl Default for AnimationInput {
    fn default() -> Self {
        Self {
            device: Device::Memory,
            input: 0,
            retained: 0,
            guard: None,
        }
    }
}

/// A page that may animate, opened for playback off the UI thread.
pub trait PageAnimation: Send + Sync {
    /// The container its first bytes show, which a setting may forbid.
    fn container(&self) -> Container;

    /// Source credit and device for admission through the reader.
    fn input(&self) -> AnimationInput {
        AnimationInput::default()
    }

    /// Measures the decoder and frames without allocating a playback canvas.
    ///
    /// # Errors
    ///
    /// The source error or reason it cannot play inside the workspace.
    fn measure(&self, allowance: u64, cancelled: &Arc<AtomicBool>) -> Result<Description, String>;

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
    if description.width.max(description.height) > MAX_EDGE {
        return None;
    }
    // Frames reach the atlas as BGRA at the page's size, whatever the
    // provider's own format.
    let frame_bytes = u64::from(description.width) * u64::from(description.height) * 4;
    let left = allowance.saturating_sub(description.peak_working_set);
    Residency::plan_within(description.frames.len(), frame_bytes, left)
}

fn frame_bytes(description: &Description) -> u64 {
    u64::from(description.width) * u64::from(description.height) * 4
}

fn leased_residency(description: &Description, bytes: u64) -> Option<(Residency, u64)> {
    let frame = frame_bytes(description);
    let count = description.frames.len();
    let residency = Residency::plan_within(count, frame, bytes)?;
    // The player fills the new ring before forgetting the old one. After
    // a clock jump the two batches can have no indices in common.
    let held = match residency {
        Residency::Indexed => count,
        Residency::Ring => count.min(2 * RING_SLOTS),
    } as u64
        * frame;
    (held <= bytes).then_some((residency, held))
}

/// Maximum frame edge eligible for single-image animation playback.
pub(super) const MAX_EDGE: u32 = 4096;

pub(super) fn system_reduced_motion(cx: &mut gpui_kit::App) -> bool {
    if cfg!(any(target_os = "macos", target_os = "windows")) {
        // GPUI follows Linux portal changes. On these platforms it reads
        // the system setting when asked.
        gpui_kit::base::apply_system_reduce_motion(cx);
    }
    cx.reduce_motion()
}

/// One page's playback, which stops when dropped.
pub(super) struct Animation {
    cancelled: Arc<AtomicBool>,
    _task: Task<()>,
    finished: async_channel::Receiver<()>,
}

impl Drop for Animation {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Release);
    }
}

pub(super) enum MotionPixels {
    Size(u64),
    Session(Arc<Mutex<PlaybackState>>),
    Tick {
        tick: PlaybackTick,
        _session: Arc<MotionLease>,
    },
}

pub(super) struct PlaybackState {
    frames: Box<dyn AnimationFrames>,
    player: Player<FrameImage, ExecutorClock>,
    shown: Option<usize>,
    clock: ExecutorClock,
}

#[derive(Clone)]
pub(super) struct PlaybackTick {
    released: Vec<FrameImage>,
    fresh: Option<Arc<RenderImage>>,
    next: Option<Instant>,
}

impl PlaybackState {
    fn step(&mut self, stopped: &AtomicBool) -> PlaybackTick {
        let fresh = self
            .player
            .frame(|index| {
                if stopped.load(Ordering::Acquire) {
                    return Err("Animation cancelled".to_owned());
                }
                let image = self.frames.frame(index)?;
                Ok(FrameImage(Arc::new(render_image(image))))
            })
            .ok()
            .and_then(|(index, frame)| {
                if self.shown == Some(index) {
                    return None;
                }
                self.shown = Some(index);
                Some(Arc::clone(&frame.0))
            });
        PlaybackTick {
            released: self.player.take_released(),
            fresh,
            next: self
                .player
                .next_change()
                .and_then(|due| self.clock.origin.checked_add(due)),
        }
    }
}

struct RunningPlayback {
    state: Arc<Mutex<PlaybackState>>,
    lease: Option<Arc<MotionLease>>,
    conversion: u64,
}

fn open_playback(
    source: &dyn PageAnimation,
    executor: &BackgroundExecutor,
    allowance: u64,
    retained: u64,
    scheduled: bool,
    stopped: &Arc<AtomicBool>,
) -> Result<(PlaybackState, u64), DecodeFailure> {
    let refused = || DecodeFailure::Page("Animation exceeds the playback budget".into());
    let workspace = allowance.checked_sub(retained).ok_or_else(refused)?;
    let frames = source
        .open(workspace, stopped)
        .map_err(DecodeFailure::Page)?;
    let description = frames.description();
    if description.width.max(description.height) > MAX_EDGE {
        return Err(refused());
    }
    let (residency, resident) = if scheduled {
        playback_charge(description, retained, allowance).ok_or_else(refused)?
    } else {
        (residency(description, allowance).ok_or_else(refused)?, 0)
    };
    let clock = ExecutorClock {
        executor: executor.clone(),
        origin: executor.now(),
    };
    let player = Player::with_residency(description, Playback::Playing, clock.clone(), residency);
    Ok((
        PlaybackState {
            frames,
            player,
            shown: None,
            clock,
        },
        resident,
    ))
}

fn playback_charge(
    description: &Description,
    retained: u64,
    allowance: u64,
) -> Option<(Residency, u64)> {
    if description.width.max(description.height) > MAX_EDGE {
        return None;
    }
    let timeline = (description.frames.len() * size_of::<Duration>()) as u64;
    let session = retained
        .saturating_add(description.peak_working_set)
        .saturating_add(timeline);
    let (residency, pixels) = leased_residency(description, allowance.checked_sub(session)?)?;
    Some((residency, session + pixels))
}

async fn start_playback(
    source: Arc<dyn PageAnimation>,
    executor: &BackgroundExecutor,
    allowance: u64,
    service: Option<&DecodeService>,
    stopped: &Arc<AtomicBool>,
) -> Result<RunningPlayback, DecodeFailure> {
    let opening = Arc::clone(stopped);
    let background = executor.clone();
    let (state, lease) = if let Some(service) = service {
        let input = source.input();
        let allowance = allowance.min(service.limits.decoded);
        let measured_source = Arc::clone(&source);
        let measuring = Arc::clone(stopped);
        let measure: MotionWork = Arc::new(move |cancelled| {
            if cancelled.load(Ordering::Acquire) || measuring.load(Ordering::Acquire) {
                return Err(DecodeFailure::Page("Animation cancelled".into()));
            }
            let workspace = allowance.checked_sub(input.retained).ok_or_else(|| {
                DecodeFailure::Page("Animation exceeds the playback budget".into())
            })?;
            let description = measured_source
                .measure(workspace, &measuring)
                .map_err(DecodeFailure::Page)?;
            let (_, resident) = playback_charge(&description, input.retained, allowance)
                .ok_or_else(|| {
                    DecodeFailure::Page("Animation exceeds the playback budget".into())
                })?;
            Ok((MotionPixels::Size(resident), 0))
        });
        let estimation = service
            .motion(
                Work {
                    data: measure,
                    device: input.device,
                    service: 0,
                    cpu: 1,
                    bytes: Bytes {
                        input: input.input,
                        scratch: allowance,
                        output: 0,
                    },
                },
                input.guard.clone(),
                Arc::clone(stopped),
            )
            .await?;
        let MotionPixels::Size(output) = *estimation.pixels() else {
            unreachable!("animation sizing returns a charge");
        };
        drop(estimation);

        let work: MotionWork = Arc::new(move |cancelled| {
            if cancelled.load(Ordering::Acquire) || opening.load(Ordering::Acquire) {
                return Err(DecodeFailure::Page("Animation cancelled".into()));
            }
            let (state, resident) = open_playback(
                source.as_ref(),
                &background,
                allowance,
                input.retained,
                true,
                &opening,
            )?;
            Ok((MotionPixels::Session(Arc::new(Mutex::new(state))), resident))
        });
        let lease = service
            .motion(
                Work {
                    data: work,
                    device: input.device,
                    service: 0,
                    cpu: 1,
                    bytes: Bytes {
                        input: input.input,
                        scratch: allowance,
                        output,
                    },
                },
                input.guard,
                Arc::clone(stopped),
            )
            .await?;
        let MotionPixels::Session(state) = lease.pixels() else {
            unreachable!("animation open returns a session");
        };
        (Arc::clone(state), Some(lease))
    } else {
        let (state, _) = executor
            .spawn(async move {
                open_playback(source.as_ref(), &background, allowance, 0, false, &opening)
            })
            .await?;
        (Arc::new(Mutex::new(state)), None)
    };
    let conversion = state
        .lock()
        .expect("animation worker panicked")
        .frames
        .conversion_workspace();
    Ok(RunningPlayback {
        state,
        lease,
        conversion,
    })
}

impl RunningPlayback {
    async fn step(
        &self,
        executor: &BackgroundExecutor,
        service: Option<&DecodeService>,
        source: &AnimationInput,
        stopped: &Arc<AtomicBool>,
    ) -> Result<PlaybackTick, DecodeFailure> {
        let state = Arc::clone(&self.state);
        let decoding = Arc::clone(stopped);
        if let (Some(service), Some(lease)) = (service, &self.lease) {
            let lease = Arc::clone(lease);
            let work: MotionWork = Arc::new(move |cancelled| {
                if cancelled.load(Ordering::Acquire) || decoding.load(Ordering::Acquire) {
                    return Err(DecodeFailure::Page("Animation cancelled".into()));
                }
                let tick = state
                    .lock()
                    .expect("animation worker panicked")
                    .step(&decoding);
                Ok((
                    MotionPixels::Tick {
                        tick,
                        _session: Arc::clone(&lease),
                    },
                    0,
                ))
            });
            let reply = service
                .motion(
                    Work {
                        data: work,
                        device: source.device,
                        service: 1,
                        cpu: 1,
                        bytes: Bytes {
                            input: 0,
                            scratch: self.conversion,
                            output: 0,
                        },
                    },
                    source.guard.clone(),
                    Arc::clone(stopped),
                )
                .await?;
            let MotionPixels::Tick { tick, .. } = reply.pixels() else {
                unreachable!("animation step returns a tick");
            };
            Ok(tick.clone())
        } else {
            Ok(executor
                .spawn(async move {
                    state
                        .lock()
                        .expect("animation worker panicked")
                        .step(&decoding)
                })
                .await)
        }
    }
}

impl Animation {
    /// Cancels playback. The channel closes when its task drops its leases.
    pub(super) fn stop(self) -> async_channel::Receiver<()> {
        self.finished.clone()
    }

    /// Opens `source` within `allowance` bytes and plays it into `atlas`.
    /// A page that does not open, or whose frames do not fit, keeps its
    /// still; an animation that ends rests on its last frame.
    pub(super) fn start(
        source: Arc<dyn PageAnimation>,
        allowance: u64,
        service: Option<DecodeService>,
        atlas: Rc<RefCell<AtlasState>>,
        window: &mut Window,
        cx: &mut Context<ReaderView>,
    ) -> Self {
        let cancelled = Arc::new(AtomicBool::new(false));
        let stopped = Arc::clone(&cancelled);
        let executor = cx.background_executor().clone();
        let (finished_tx, finished) = async_channel::bounded(1);
        let task = cx.spawn_in(window, async move |view, cx| {
            // Keep the sender until all playback state has been dropped.
            let _finished = finished_tx;
            let input = source.input();
            let Ok(playback) =
                start_playback(source, &executor, allowance, service.as_ref(), &stopped).await
            else {
                return;
            };
            loop {
                let Ok(PlaybackTick {
                    released,
                    fresh,
                    next,
                }) = playback
                    .step(&executor, service.as_ref(), &input, &stopped)
                    .await
                else {
                    return;
                };
                if stopped.load(Ordering::Relaxed) {
                    return;
                }
                let updated = view.update_in(cx, |view, window, cx| {
                    if system_reduced_motion(cx) {
                        view.stop_disallowed_animations(window, cx);
                        cx.notify();
                        return false;
                    }
                    let mut atlas = atlas.borrow_mut();
                    atlas.forget_frames(released.iter().map(|frame| &frame.0), window);
                    if let Some(image) = fresh {
                        atlas.offer_frame(image, playback.lease.clone());
                        cx.notify();
                    }
                    true
                });
                if !matches!(updated, Ok(true)) {
                    return;
                }
                let Some(due) = next else {
                    // Native systems without a live preference listener
                    // still need to drop a finished animation on a switch.
                    if cfg!(any(target_os = "macos", target_os = "windows")) {
                        while !stopped.load(Ordering::Acquire) {
                            executor.timer(Duration::from_millis(250)).await;
                            let keep = view.update_in(cx, |view, window, cx| {
                                if system_reduced_motion(cx) {
                                    view.stop_disallowed_animations(window, cx);
                                    cx.notify();
                                    return false;
                                }
                                true
                            });
                            if !matches!(keep, Ok(true)) {
                                break;
                            }
                        }
                    }
                    return;
                };
                executor
                    .timer(due.saturating_duration_since(executor.now()))
                    .await;
            }
        });
        Self {
            cancelled,
            _task: task,
            finished,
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
        // A still may be resized by policy, but playback uses native frames.
        assert_eq!(residency(&description(MAX_EDGE + 1, 1, 2, 0), mib), None);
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

        fn measure(&self, _: u64, _: &Arc<AtomicBool>) -> Result<Description, String> {
            Ok(self.description.clone())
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

    #[test]
    fn a_delayed_ring_batch_fits_only_with_both_batches_charged() {
        let fake = fake_animation(
            Container::Gif,
            16,
            16,
            vec![[40, 80, 120, 255]; 65],
            PlayCount::Forever,
            8192,
        );
        let frame = frame_bytes(&fake.source.description);
        let timeline = (fake.source.description.frames.len() * size_of::<Duration>()) as u64;
        assert_eq!(leased_residency(&fake.source.description, 5 * frame), None);
        let app = TestApp::new();
        let stopped = Arc::new(AtomicBool::new(false));
        let retained = 2048;
        let allowance = retained + 8192 + timeline + 6 * frame;
        assert!(playback_charge(&fake.source.description, retained, allowance - 1).is_none());
        let (mut playback, charged) = open_playback(
            fake.source.as_ref(),
            app.background_executor(),
            allowance,
            retained,
            true,
            &stopped,
        )
        .unwrap();
        assert_eq!(charged, allowance);
        assert!(playback.step(&stopped).fresh.is_some());
        app.background_executor()
            .advance_clock(Duration::from_millis(400));
        let update = playback.step(&stopped);
        assert_eq!(update.released.len(), RING_SLOTS);
        assert_eq!(playback.player.store().len(), RING_SLOTS);
        assert!(update.fresh.is_some());
    }

    #[test]
    fn shared_animation_admission_waits_for_the_other_windows_worker_and_releases_on_drop() {
        use std::sync::mpsc;

        use lt_core::read_guard::ReadGuard;
        use lt_sched::still::{Demand, Group, Limits};

        use crate::reader::Quality;
        use crate::reader::decode::Fetch;
        use crate::reader::vector::fake_vector_job;

        #[derive(Debug)]
        struct SerialGuard;
        impl ReadGuard for SerialGuard {
            fn stalled_for(&self, _: Instant) -> Option<Duration> {
                None
            }
            fn abandon(&self) {}
        }

        let mut app = TestApp::new();
        let service = app.update(|cx| {
            DecodeService::shared(
                cx,
                Limits {
                    workers: 1,
                    ..Limits::default()
                },
            )
        });
        let still_window = service.client();
        let (entered, running) = mpsc::sync_channel(1);
        let (unblock, wait) = mpsc::sync_channel(1);
        let wait = Mutex::new(wait);
        let mut still = fake_vector_job(64, move || {
            entered.send(()).unwrap();
            wait.lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(5))
                .unwrap();
            Ok(Arc::new(TestCard::new(
                Pyramid::new(64, 64, TileGrid::DEFAULT),
                Pattern::Scene,
                Duration::ZERO,
            )))
        });
        still.key.quality = Quality::Preview;
        still.work.device = Device::Serial(7);
        still.guard = Some(Arc::new(SerialGuard));
        still_window.submit(
            0,
            true,
            vec![Fetch {
                job: still,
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
        running.recv_timeout(Duration::from_secs(2)).unwrap();

        let source = fake_animation(
            Container::Gif,
            16,
            16,
            vec![[40, 80, 120, 255]; 2],
            PlayCount::Forever,
            1024,
        );
        let launch = |app: &mut TestApp| {
            let source: Arc<dyn PageAnimation> = source.source.clone();
            let service = service.clone();
            let executor = app.background_executor().clone();
            let stopped = Arc::new(AtomicBool::new(false));
            let request_cancel = Arc::clone(&stopped);
            let (reply, response) = async_channel::bounded(1);
            let task = app.update(|cx| {
                cx.spawn(async move |_| {
                    let result =
                        start_playback(source, &executor, 4 << 20, Some(&service), &request_cancel)
                            .await;
                    let _ = reply.try_send(result);
                })
            });
            (task, stopped, response)
        };
        let (cancelled, flag, no_result) = launch(&mut app);
        let (_waiting, _, result) = launch(&mut app);
        app.run_until_parked();
        assert!(result.is_empty());
        assert_eq!(*source.opens.lock().unwrap(), 0);
        drop(cancelled);
        app.run_until_parked();
        assert!(flag.load(Ordering::Acquire));
        assert!(no_result.is_closed());

        unblock.send(()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        let playback = loop {
            app.run_until_parked();
            if let Ok(result) = result.try_recv() {
                break result.unwrap();
            }
            assert!(
                Instant::now() < deadline,
                "the queued animation never acquired the worker"
            );
            std::thread::sleep(Duration::from_millis(2));
        };
        assert_eq!(*source.opens.lock().unwrap(), 1);
        let _ = service.take_charged_peak();
        let before = service.take_charged_peak();
        drop(playback);
        app.run_until_parked();
        let _ = service.take_charged_peak();
        let after = service.take_charged_peak();
        assert!(
            before > after,
            "{before} bytes did not drop after animation release"
        );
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
            video: None,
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
        window.update(|reader, window, cx| {
            for id in [
                lt_command::CommandId::ExportImageAs,
                lt_command::CommandId::ExportViewAs,
            ] {
                let invocation = id.spec().invocation(None).unwrap();
                assert!(!reader.dispatch_registered(invocation, window, cx));
            }
        });
        assert!(!app.did_prompt_for_new_path());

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
        window.read(|reader, _| {
            assert!(reader.visible_page(0).unwrap().animation_source.is_some());
            assert!(reader.can_save_image(lt_command::CommandId::ExportImageAs));
            assert!(reader.can_save_image(lt_command::CommandId::ExportViewAs));
        });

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

        app.update(|cx| cx.set_reduce_motion(false));
        window.draw();
        app.run_until_parked();
        window.draw();
        window.update(|reader, window, cx| {
            assert!(drawn_first_pixel(reader).is_some());
            reader.image_standard.is_animated_webp_enabled = false;
            reader.stop_disallowed_animations(window, cx);
            assert!(drawn_first_pixel(reader).is_none());
            assert!(!reader.can_save_image(lt_command::CommandId::ExportImageAs));
            assert!(!reader.can_save_image(lt_command::CommandId::ExportViewAs));
        });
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
            assert_eq!(
                resident, 1,
                "painting the replacement releases the old frame"
            );
            app.background_executor()
                .advance_clock(Duration::from_millis(55));
            app.run_until_parked();
            window.draw();
        }
    }

    #[test]
    fn scheduled_loader_preserves_animation_and_vector_handles_through_decode_service() {
        check_scheduled_animation_turn(false);
    }

    #[test]
    fn a_scheduled_turn_preserves_the_drawn_animation_through_preview_downgrade() {
        check_scheduled_animation_turn(true);
    }

    fn check_scheduled_animation_turn(refine_animation: bool) {
        use std::convert::Infallible;
        use std::path::PathBuf;
        use std::sync::mpsc;

        use lt_core::locator::{FileStamp, RootLocator};
        use lt_format_host::animation::ManualClock;
        use lt_sched::still::{Bytes, Device, Limits, Work};

        use crate::reader::decode::{
            DecodeJob, DecodeKey, DecodeOutput, DecodeUrgency, DetailHint, Quality, ScheduledBook,
        };
        use crate::reader::vector::{PageVector, fake_vector_job};

        const DETAIL_EDGE: u32 = 768;

        struct StubVector;
        impl PageVector for StubVector {
            fn intrinsic_size(&self) -> (u32, u32) {
                (64, 64)
            }
            fn job(
                &self,
                edge: u32,
                _credit: Option<crate::reader::DecodeCredit>,
                _limits: Limits,
            ) -> Result<DecodeJob, String> {
                Ok(fake_vector_job(edge, move || {
                    Ok(Arc::new(TestCard::new(
                        Pyramid::new(edge, edge, TileGrid::DEFAULT),
                        Pattern::Scene,
                        Duration::ZERO,
                    )))
                }))
            }
        }

        #[derive(Debug)]
        struct StillGate {
            entered: mpsc::SyncSender<()>,
            release: Mutex<mpsc::Receiver<()>>,
        }

        impl lt_core::read_guard::ReadGuard for StillGate {
            fn stalled_for(&self, _: Instant) -> Option<Duration> {
                None
            }

            fn abandon(&self) {}
        }

        struct StubBook {
            anim: Option<Arc<FakeAnimation>>,
            gate: Option<Arc<StillGate>>,
            refine_animation: bool,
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
                let anim = self
                    .anim
                    .as_ref()
                    .filter(|_| index == 0)
                    .map(|anim| Arc::clone(anim) as Arc<dyn PageAnimation>);
                let vector = (index == 1).then(|| Arc::new(StubVector) as Arc<dyn PageVector>);
                let edge = match (anim.is_some(), quality) {
                    (true, Quality::Detail) => DETAIL_EDGE,
                    (true, _) => 256,
                    (false, _) => 64,
                };
                let panel_bytes = u64::from(edge) * u64::from(edge) * 4;
                let detail =
                    (anim.is_some() && self.refine_animation && quality == Quality::Preview)
                        .then_some(DetailHint {
                            input: 1024,
                            oriented_size: (DETAIL_EDGE, DETAIL_EDGE),
                            frame_bytes: u64::from(DETAIL_EDGE).pow(2) * 4,
                            frame_limit: u64::MAX,
                            peak_output: 4 << 20,
                            scratch: 1024,
                            narrowed: None,
                        });
                let gate = self.gate.clone();
                let device = if gate.is_some() {
                    Device::Serial(5)
                } else {
                    Device::Local(0)
                };
                let book = if gate.is_some() { "still" } else { "animated" };
                Ok(DecodeJob {
                    guard: gate.as_ref().map(|gate| Arc::clone(gate) as _),
                    key: DecodeKey {
                        source: RootLocator {
                            path: PathBuf::from(format!("/stub/{book}/{index}")),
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
                        device,
                        service: 0,
                        cpu: 1,
                        bytes: Bytes {
                            input: 1024,
                            scratch: 1024,
                            output: if index == 1 {
                                8 << 20
                            } else {
                                panel_bytes + TileGrid::DEFAULT.sprite_bytes()
                            },
                        },
                        data: Arc::new(move |_, _| {
                            if let Some(gate) = &gate {
                                gate.entered.send(()).unwrap();
                                gate.release
                                    .lock()
                                    .unwrap()
                                    .recv_timeout(Duration::from_secs(5))
                                    .unwrap();
                            }
                            Ok(DecodeOutput {
                                page: LoadedPage {
                                    pixel_aspect: 1.0,
                                    name: format!("page-{index}"),
                                    sprites: Arc::new(TestCard::new(
                                        Pyramid::new(edge, edge, TileGrid::DEFAULT),
                                        Pattern::Scene,
                                        Duration::ZERO,
                                    )),
                                    animation: anim.clone(),
                                    video: None,
                                    vector: vector.clone(),
                                },
                                bytes: panel_bytes,
                                display_size: if index == 0 && anim.is_some() {
                                    (f64::from(DETAIL_EDGE), f64::from(DETAIL_EDGE))
                                } else {
                                    (64.0, 64.0)
                                },
                                detail,
                            })
                        }),
                    },
                })
            }
        }

        let colors = if refine_animation {
            // This fixture plays from a ring while its still has detail.
            (0..65).map(|value| [value, 0, 255 - value, 255]).collect()
        } else {
            vec![[0, 0, 255, 255], [0, 255, 0, 255]]
        };
        let edge = if refine_animation { DETAIL_EDGE } else { 1024 };
        let FakeFixture {
            source: fake,
            cancelled_flags,
            ..
        } = fake_animation(
            Container::Gif,
            edge,
            edge,
            colors.clone(),
            PlayCount::Forever,
            if refine_animation { 1024 } else { 17 << 20 },
        );
        let mut app = TestApp::new();
        app.update(|cx| cx.set_reduce_motion(refine_animation));
        let limits = Limits {
            bytes: 92 << 20,
            decoded: 32 << 20,
            prefetch: 0,
            workers: 1,
            ..Limits::low_memory()
        };
        let mut window = app.open_window(|window, cx| {
            ReaderView::with_scheduled_loader(
                "Scheduled".into(),
                ReaderOptions {
                    transforms: lt_core::view_transform::TransformPreferences {
                        page_move_duration: 0.15,
                        ..Default::default()
                    },
                    ..ReaderOptions::default()
                },
                limits,
                move || {
                    Ok((
                        2.try_into().unwrap(),
                        StubBook {
                            anim: Some(fake),
                            gate: None,
                            refine_animation,
                        },
                    ))
                },
                window,
                cx,
            )
        });
        if refine_animation {
            let deadline = Instant::now() + Duration::from_secs(4);
            while !window.read(|v, _| v.detailed) {
                app.run_until_parked();
                window.draw();
                assert!(Instant::now() < deadline, "page did not refine");
                std::thread::sleep(Duration::from_millis(2));
            }
            app.update(|cx| cx.set_reduce_motion(false));
        }
        let deadline = Instant::now() + Duration::from_secs(2);
        while !window
            .read(|v, _| v.detailed == refine_animation && drawn_first_pixel(v) == Some(colors[0]))
        {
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

        let (entered, reading) = mpsc::sync_channel(1);
        let (unblock, release) = mpsc::sync_channel(1);
        let mut still_window = app.open_window(|window, cx| {
            ReaderView::with_scheduled_loader(
                "Still".into(),
                ReaderOptions::default(),
                limits,
                move || {
                    Ok((
                        1.try_into().unwrap(),
                        StubBook {
                            anim: None,
                            gate: Some(Arc::new(StillGate {
                                entered,
                                release: Mutex::new(release),
                            })),
                            refine_animation: false,
                        },
                    ))
                },
                window,
                cx,
            )
        });
        let deadline = Instant::now() + Duration::from_secs(2);
        while reading.try_recv().is_err() {
            app.run_until_parked();
            assert!(
                Instant::now() < deadline,
                "the still reader never acquired the worker"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
        app.background_executor()
            .advance_clock(Duration::from_millis(55));
        app.run_until_parked();
        window.draw();
        assert_eq!(window.read(|v, _| drawn_first_pixel(v)), Some(colors[0]));
        unblock.send(()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while window.read(|v, _| drawn_first_pixel(v)) != Some(colors[1]) {
            app.run_until_parked();
            window.draw();
            assert!(
                Instant::now() < deadline,
                "playback did not acquire the released worker"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
        still_window.update(|_, window, _| window.remove_window());

        let old_frame = window.read(|v, _| {
            v.visible_page(0)
                .unwrap()
                .atlas
                .borrow()
                .drawn_frame()
                .unwrap()
                .clone()
        });
        // A turn stops the actor before the next decode, but retains the last
        // drawable animation frame until the page transition is over.
        let outgoing = window.update(|view, window, cx| {
            assert_eq!(view.detailed, refine_animation);
            if refine_animation {
                // Drive a ring tick and the turn within a single update.
                // TestApp paints automatically between window updates.
                let clock = ManualClock::default();
                let mut ring = Player::with_residency(
                    &description(1, 1, 65, 0),
                    Playback::Playing,
                    &clock,
                    Residency::Ring,
                );
                let replacement =
                    Arc::new(render_image(Bgra8Image::from_fn(1, 1, |_, _| colors[2])));
                let decode = |index| -> Result<FrameImage, Infallible> {
                    let frame = if index == 0 { &old_frame } else { &replacement };
                    Ok(FrameImage(Arc::clone(frame)))
                };
                ring.frame(decode).unwrap();
                clock.advance(Duration::from_millis(50));
                let offer = Arc::clone(&ring.frame(decode).unwrap().1.0);
                let released = ring.take_released();
                assert!(
                    released
                        .iter()
                        .any(|frame| Arc::ptr_eq(&frame.0, &old_frame))
                );
                let mut atlas = view.visible_page(0).unwrap().atlas.borrow_mut();
                atlas.forget_frames(released.iter().map(|frame| &frame.0), window);
                atlas.offer_frame(offer, None);
                assert!(
                    atlas
                        .drawn_frame()
                        .is_some_and(|frame| Arc::ptr_eq(frame, &old_frame)),
                    "ring eviction discarded the last painted frame before its replacement painted"
                );
            }
            let next = CommandId::NextPage.spec().invocation(None).unwrap();
            let _ = view.dispatch_registered(next, window, cx);
            assert!(
                cancelled_flags
                    .lock()
                    .unwrap()
                    .last()
                    .unwrap()
                    .load(Ordering::Relaxed)
            );
            let atlas = Rc::clone(&view.visible_page(0).unwrap().atlas);
            assert!(
                atlas
                    .borrow()
                    .drawn_frame()
                    .is_some_and(|frame| Arc::ptr_eq(frame, &old_frame)),
                "the preview downgrade lost the last drawn animation frame"
            );
            assert_eq!(atlas.borrow().resident_frames(), 1);
            atlas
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
            if edge.is_some_and(|edge| edge > 64) && outgoing.borrow().resident_frames() == 0 {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "cold turn failed to show and sharpen its SVG: {:?}",
                window.read(|v, _| v.status.clone())
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}
